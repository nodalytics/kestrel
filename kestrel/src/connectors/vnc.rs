//! VNC (RFB) backend for the desktop connector (`vnc.rs`).
//!
//! The default desktop backend (rustautogui) captures the screen and injects mouse/keyboard
//! input *inside* the Windows guest. ACR's ScreenShield anti-automation runs inside the guest
//! and detects in-guest automation (it blocks `python.exe` outright). This backend instead
//! captures the framebuffer and injects input over **RFB (VNC)** from **outside** the guest, so
//! Kestrel runs on Linux and drives a remote Windows VM over the network — ScreenShield-immune
//! (a hypervisor-level grab), with no Windows build of the connector.
//!
//! It implements the same [`GuiBackend`](super::desktop::GuiBackend) interface the rustautogui
//! backend does, so the transport's op routing, the `StateReader`, the card/number recognizers
//! and the calibrated 1280×800 geometry are all unchanged: the VNC framebuffer *is* a 1280×800
//! frame, so the geometry transfers 1:1.
//!
//! Selected by a connector spec's `transport.type: vnc`:
//!
//! ```yaml
//! transport:
//!   type: vnc
//!   host: 172.17.0.5
//!   port: 5900
//!   password: "..."   # optional; omit for a no-auth QEMU VNC
//!   insecure: false   # RFB is cleartext — a non-local host is refused unless this is true
//!   # ... the rest of the desktop spec (cards/numbers/regions/seats/...) is identical
//! ```
//!
//! Uses the sync `vnc` crate (v0.4), proven in the kestrel#61 PoC against the ACR VM's QEMU VNC.
//!
//! SECURITY (acknowledged): RFB here is cleartext — the framebuffer (which shows the table and
//! account) and the injected input travel unencrypted, and the DES VNC password is weak. This is
//! for a TRUSTED-LOCAL link only (the hypervisor's VNC on a lab host / private bridge), never the
//! open internet; tunnel it (SSH/WireGuard) if it must leave the host. It is behind the optional
//! `vnc` cargo feature (`--no-default-features` drops the dependency and the `type: vnc` transport).

use std::collections::HashMap;
use std::net::TcpStream;
use std::time::{Duration, Instant};

use image::{imageops, DynamicImage, GrayImage, RgbImage};
use vnc::client::{AuthChoice, AuthMethod, Event};
use vnc::{Client, Encoding, PixelFormat, Rect};

use super::desktop::{GuiBackend, MatchMode, MouseButton, ScrollDir};

/// how long to wait for one full framebuffer before giving up (a read must never hang forever).
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(5);
/// how long an INCREMENTAL update may find nothing changed before we return the (still-current)
/// last frame, so a static screen never blocks the poller for the full CAPTURE_TIMEOUT.
const INCREMENTAL_IDLE: Duration = Duration::from_millis(400);

/// a prepared template for on-frame matching: the grayscale glyph and an optional search region
/// `[x, y, w, h]` that restricts where it is matched.
type PreparedTemplate = (GrayImage, Option<(u32, u32, u32, u32)>);
/// pause between typed keystrokes. The guest silently drops keys on fast bursts over a remote
/// session (documented ACR-VM behaviour), so typing is deliberately not a tight loop. Live use
/// may need this slower still (~110 ms/char) — a calibration item, not a correctness one.
const KEY_DELAY: Duration = Duration::from_millis(40);

/// a VNC/RFB backend: one TCP connection to a VNC server, framebuffer capture, pointer and
/// keyboard injection.
pub struct VncBackend {
    client: Client,
    width: u16,
    height: u16,
    format: PixelFormat,
    /// private, owner-only (0700) dir for the debug `capture` op's PNG (auto-removed on drop).
    capture_dir: tempfile::TempDir,
    /// last pointer position, so a scroll (a wheel-button click) lands where the pointer is.
    last_pos: (u16, u16),
    /// the persisted framebuffer, reused across incremental updates (None until the first full one).
    frame: Option<RgbImage>,
    /// prepared templates for on-frame matching, keyed by alias.
    templates: HashMap<String, PreparedTemplate>,
}

impl VncBackend {
    /// Connect to a VNC server and negotiate Raw encoding. `password` is the VNC auth password
    /// (first 8 bytes used, per the RFB/DES scheme); `None` selects no-auth (QEMU's default).
    pub fn connect(host: &str, port: u16, password: Option<&str>) -> Result<VncBackend, String> {
        let addr = format!("{host}:{port}");
        let stream =
            TcpStream::connect(&addr).map_err(|e| format!("vnc: cannot connect to {addr}: {e}"))?;

        // RFB VNC auth keys are 8 bytes (the crate does the bit-reversal + DES challenge).
        let key = password.map(|p| {
            let mut k = [0u8; 8];
            let b = p.as_bytes();
            let n = b.len().min(8);
            k[..n].copy_from_slice(&b[..n]);
            k
        });

        let mut client = Client::from_tcp_stream(stream, true, move |methods: &[AuthMethod]| {
            // prefer the configured password when the server offers it, else no-auth.
            if let Some(k) = key {
                if methods.iter().any(|m| matches!(m, AuthMethod::Password)) {
                    return Some(AuthChoice::Password(k));
                }
            }
            if methods.iter().any(|m| matches!(m, AuthMethod::None)) {
                return Some(AuthChoice::None);
            }
            // nothing we recognise was offered — try what we have so the server reports the error.
            key.map(AuthChoice::Password).or(Some(AuthChoice::None))
        })
        .map_err(|e| format!("vnc: handshake with {addr} failed: {e:?}"))?;

        client
            .set_encodings(&[Encoding::Raw])
            .map_err(|e| format!("vnc: set_encodings failed: {e:?}"))?;

        let (width, height) = client.size();
        let format = client.format();
        if width == 0 || height == 0 {
            return Err(format!(
                "vnc: server reported a {width}x{height} framebuffer"
            ));
        }
        let bpp = format.bits_per_pixel / 8;
        if bpp == 0 || bpp > 4 {
            return Err(format!(
                "vnc: unsupported pixel format ({} bits per pixel)",
                format.bits_per_pixel
            ));
        }

        let capture_dir = tempfile::Builder::new()
            .prefix("kestrel-vnc-")
            .tempdir()
            .map_err(|e| format!("vnc: cannot create capture dir: {e}"))?;

        Ok(VncBackend {
            client,
            width,
            height,
            format,
            capture_dir,
            last_pos: (width / 2, height / 2),
            frame: None,
            templates: HashMap::new(),
        })
    }

    /// Bring the persisted framebuffer up to date. The FIRST call requests a full (non-incremental)
    /// update and fills the whole frame; later calls request an INCREMENTAL update and apply only
    /// the changed rectangles onto the kept frame — far less data on a mostly-static poker table.
    /// Blocks (bounded) until the update's `EndOfFrame`; an incremental update that finds nothing
    /// changed returns the current frame after a short idle so the poller never stalls.
    fn refresh(&mut self) -> Result<(), String> {
        let (w, h) = (self.width, self.height);
        let bpp = (self.format.bits_per_pixel / 8) as usize;
        let incremental = self.frame.is_some();
        let mut img = self
            .frame
            .take()
            .unwrap_or_else(|| RgbImage::new(w as u32, h as u32));
        self.client
            .request_update(
                Rect {
                    left: 0,
                    top: 0,
                    width: w,
                    height: h,
                },
                incremental,
            )
            .map_err(|e| format!("vnc: request_update failed: {e:?}"))?;

        let total = w as usize * h as usize;
        let mut got = 0usize;
        let idle_deadline = Instant::now() + INCREMENTAL_IDLE;
        let hard_deadline = Instant::now() + CAPTURE_TIMEOUT;

        loop {
            let mut progressed = false;
            for event in self.client.poll_iter() {
                match event {
                    Event::PutPixels(rect, pixels) => {
                        blit_rect(&mut img, rect, &pixels, bpp, &self.format);
                        got += rect.width as usize * rect.height as usize;
                        progressed = true;
                    }
                    Event::EndOfFrame => {
                        // a full update is complete only once every pixel has arrived; an
                        // incremental update ends at EndOfFrame (only changed rects are sent).
                        if incremental || got >= total {
                            self.frame = Some(img);
                            return Ok(());
                        }
                    }
                    Event::Resize(nw, nh) => {
                        // the framebuffer resized under us — the calibrated geometry no longer
                        // applies, so fail (and drop the stale frame) rather than mis-read it.
                        self.frame = None;
                        return Err(format!(
                            "vnc: framebuffer resized to {nw}x{nh} (expected {w}x{h})"
                        ));
                    }
                    Event::Disconnected(e) => {
                        return Err(format!("vnc: disconnected during capture: {e:?}"));
                    }
                    _ => {}
                }
            }
            if !incremental && got >= total {
                self.frame = Some(img);
                return Ok(());
            }
            let now = Instant::now();
            // incremental + nothing changed yet: the kept frame is still current, so return it
            // rather than block (RFB sends an incremental update only when something changes).
            if incremental && got == 0 && now >= idle_deadline {
                self.frame = Some(img);
                return Ok(());
            }
            if now >= hard_deadline {
                self.frame = Some(img); // keep what we have; a later call can complete it
                return Err(format!(
                    "vnc: incomplete framebuffer ({got}/{total} px) before {CAPTURE_TIMEOUT:?} timeout"
                ));
            }
            if !progressed {
                // the event channel was momentarily empty — yield instead of busy-spinning.
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }

    /// Refresh and return a copy of the current framebuffer as an RGB image.
    fn capture_rgb(&mut self) -> Result<RgbImage, String> {
        self.refresh()?;
        self.frame
            .clone()
            .ok_or_else(|| "vnc: no framebuffer available".to_string())
    }

    fn pointer(&mut self, mask: u8, x: u16, y: u16) -> Result<(), String> {
        self.client
            .send_pointer_event(mask, x, y)
            .map_err(|e| format!("vnc: pointer event failed: {e:?}"))
    }
}

impl GuiBackend for VncBackend {
    fn capture_gray(&mut self) -> Result<GrayImage, String> {
        Ok(DynamicImage::ImageRgb8(self.capture_rgb()?).to_luma8())
    }

    fn save_debug_capture(&mut self) -> Result<String, String> {
        let img = self.capture_rgb()?;
        let path = self.capture_dir.path().join("debug-capture.png");
        img.save(&path)
            .map_err(|e| format!("vnc: cannot save capture {}: {e}", path.display()))?;
        Ok(path.to_string_lossy().to_string())
    }

    fn click_at(&mut self, x: u32, y: u32, button: MouseButton) -> Result<(), String> {
        let xx = x.min(u16::MAX as u32) as u16;
        let yy = y.min(u16::MAX as u32) as u16;
        // RFB button mask bits: 1=left, 2=middle, 4=right.
        let mask = match button {
            MouseButton::Left => 1,
            MouseButton::Middle => 2,
            MouseButton::Right => 4,
        };
        self.pointer(0, xx, yy)?; // move with no button
        self.pointer(mask, xx, yy)?; // press
        self.pointer(0, xx, yy)?; // release
        self.last_pos = (xx, yy);
        Ok(())
    }

    fn type_text(&mut self, text: &str) -> Result<(), String> {
        // Validate every char FIRST: never half-type a field (a dropped char in a money/login
        // field is the documented half-typed-field bug). An unmappable char fails the whole op.
        for c in text.chars() {
            char_keysym(c).ok_or_else(|| format!("vnc: cannot type {c:?} (no keysym mapping)"))?;
        }
        for c in text.chars() {
            let k = char_keysym(c).expect("validated above");
            self.client
                .send_key_event(true, k)
                .map_err(|e| format!("vnc: key down failed: {e:?}"))?;
            self.client
                .send_key_event(false, k)
                .map_err(|e| format!("vnc: key up failed: {e:?}"))?;
            std::thread::sleep(KEY_DELAY);
        }
        Ok(())
    }

    fn scroll(&mut self, dir: ScrollDir, amount: u32) -> Result<(), String> {
        // RFB models the wheel as buttons: 4=up, 5=down (mask bits 8 and 16). Horizontal wheel is
        // non-standard across servers, so it is not supported in this first cut.
        let mask = match dir {
            ScrollDir::Up => 8u8,
            ScrollDir::Down => 16u8,
            ScrollDir::Left | ScrollDir::Right => {
                return Err("vnc: horizontal scroll is not supported".into())
            }
        };
        let (x, y) = self.last_pos;
        for _ in 0..amount {
            self.pointer(mask, x, y)?;
            self.pointer(0, x, y)?;
        }
        Ok(())
    }

    fn prepare_template(
        &mut self,
        alias: &str,
        file: &str,
        region: Option<(u32, u32, u32, u32)>,
        _mode: MatchMode,
    ) -> Result<(), String> {
        // The VNC backend matches templates against the captured framebuffer (the rustautogui
        // backend matches the live screen). `mode` is rustautogui-specific; VNC always uses
        // normalized cross-correlation.
        let img = image::open(file)
            .map_err(|e| format!("vnc: cannot load template {alias} from {file}: {e}"))?
            .to_luma8();
        if img.width() == 0 || img.height() == 0 {
            return Err(format!("vnc: template {alias} ({file}) is empty"));
        }
        self.templates.insert(alias.to_string(), (img, region));
        Ok(())
    }

    fn find_template(
        &mut self,
        precision: f32,
        alias: &str,
    ) -> Result<Option<(u32, u32, f32)>, String> {
        // clone the template + region out first, so the immutable borrow of `templates` is dropped
        // before we take a fresh (mutable) capture.
        let (template, region) = self
            .templates
            .get(alias)
            .ok_or_else(|| format!("vnc: no prepared template {alias}"))?
            .clone();
        let frame = DynamicImage::ImageRgb8(self.capture_rgb()?).to_luma8();
        Ok(match_on_frame(&frame, &template, region, precision))
    }
}

/// Match a prepared template against a captured frame, within an optional search region. Returns
/// the CENTRE of the best match and its confidence (normalized cross-correlation, 0..=1) when the
/// confidence meets `precision`, else `None`. The centre (not the top-left) is returned so a click
/// lands on the template — matching the rustautogui backend's convention. Fails safe (returns
/// `None`) for a template bigger than the search area or an out-of-bounds region, never a panic.
fn match_on_frame(
    frame: &GrayImage,
    template: &GrayImage,
    region: Option<(u32, u32, u32, u32)>,
    precision: f32,
) -> Option<(u32, u32, f32)> {
    use imageproc::template_matching::{find_extremes, match_template, MatchTemplateMethod};
    let (tw, th) = (template.width(), template.height());
    if tw == 0 || th == 0 {
        return None;
    }
    // the search area: the whole frame, or the configured region clamped inside it.
    let (ox, oy, sub) = match region {
        Some((x, y, w, h)) => {
            if w < tw || h < th || x + w > frame.width() || y + h > frame.height() {
                return None;
            }
            (x, y, imageops::crop_imm(frame, x, y, w, h).to_image())
        }
        None => (0, 0, frame.clone()),
    };
    if sub.width() < tw || sub.height() < th {
        return None;
    }
    let scores = match_template(
        &sub,
        template,
        MatchTemplateMethod::CrossCorrelationNormalized,
    );
    let ex = find_extremes(&scores);
    if !ex.max_value.is_finite() || ex.max_value < precision {
        return None;
    }
    let (mx, my) = ex.max_value_location; // top-left of the best window, within the sub-image
    Some((ox + mx + tw / 2, oy + my + th / 2, ex.max_value))
}

/// Copy one RFB `PutPixels` rectangle into the RGB image, converting each pixel from the
/// server's pixel format. Out-of-bounds pixels and short buffers are skipped (defensive).
fn blit_rect(img: &mut RgbImage, rect: Rect, pixels: &[u8], bpp: usize, fmt: &PixelFormat) {
    let (iw, ih) = (img.width(), img.height());
    for ry in 0..rect.height as usize {
        for rx in 0..rect.width as usize {
            let i = (ry * rect.width as usize + rx) * bpp;
            if i + bpp > pixels.len() {
                return;
            }
            let rgb = sample_to_rgb(read_sample(&pixels[i..i + bpp], fmt.big_endian), fmt);
            let x = rect.left as u32 + rx as u32;
            let y = rect.top as u32 + ry as u32;
            if x < iw && y < ih {
                img.put_pixel(x, y, image::Rgb(rgb));
            }
        }
    }
}

/// Assemble a pixel sample from its `bpp` bytes, honouring the server's byte order.
fn read_sample(bytes: &[u8], big_endian: bool) -> u32 {
    let mut v = 0u32;
    if big_endian {
        for &b in bytes {
            v = (v << 8) | b as u32;
        }
    } else {
        for (i, &b) in bytes.iter().enumerate().take(4) {
            v |= (b as u32) << (8 * i);
        }
    }
    v
}

/// Extract an 8-bit R,G,B from a pixel sample using the format's shifts and maxima. Components
/// are scaled from the format's range (e.g. 5/6-bit in a 16bpp 565 format) up to 0..=255, so
/// non-8-bit-per-channel formats come out correct too (identity when max == 255).
fn sample_to_rgb(sample: u32, fmt: &PixelFormat) -> [u8; 3] {
    [
        scale_component((sample >> fmt.red_shift) & fmt.red_max as u32, fmt.red_max),
        scale_component(
            (sample >> fmt.green_shift) & fmt.green_max as u32,
            fmt.green_max,
        ),
        scale_component(
            (sample >> fmt.blue_shift) & fmt.blue_max as u32,
            fmt.blue_max,
        ),
    ]
}

fn scale_component(comp: u32, max: u16) -> u8 {
    if max == 0 {
        0
    } else {
        ((comp * 255 + (max as u32) / 2) / max as u32).min(255) as u8
    }
}

// X11 keysyms for the control keys (field clear / navigation). Printable ASCII is its own code
// point. See <X11/keysymdef.h>.
pub(crate) mod keysym {
    pub const BACKSPACE: u32 = 0xFF08;
    pub const TAB: u32 = 0xFF09;
    pub const RETURN: u32 = 0xFF0D;
    pub const ESCAPE: u32 = 0xFF1B;
    pub const DELETE: u32 = 0xFFFF;
}

/// The X11 keysym for a character to type. Printable ASCII (0x20..=0x7E, which covers every digit,
/// letter and symbol a bet or text field needs, each already carrying its own shift) maps to its
/// own code point, the RFB convention; the ASCII control characters we use for editing — newline/
/// carriage-return, tab, backspace, escape and delete — map to their named keys. Anything else
/// (non-ASCII, other control bytes) returns `None`, so the caller refuses the whole string rather
/// than silently dropping a character and half-typing a field.
fn char_keysym(c: char) -> Option<u32> {
    match c {
        '\n' | '\r' => Some(keysym::RETURN),
        '\t' => Some(keysym::TAB),
        '\u{8}' => Some(keysym::BACKSPACE),
        '\u{1b}' => Some(keysym::ESCAPE),
        '\u{7f}' => Some(keysym::DELETE),
        ' '..='~' => Some(c as u32), // printable ASCII: keysym == code point
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn qemu_fmt() -> PixelFormat {
        // the ACR VM's QEMU VNC: 32bpp, depth 24, little-endian, 8 bits per channel.
        PixelFormat {
            bits_per_pixel: 32,
            depth: 24,
            big_endian: false,
            true_colour: true,
            red_max: 255,
            green_max: 255,
            blue_max: 255,
            red_shift: 16,
            green_shift: 8,
            blue_shift: 0,
        }
    }

    #[test]
    fn read_sample_little_and_big_endian() {
        // bytes 0x11 0x22 0x33 0x44
        assert_eq!(read_sample(&[0x11, 0x22, 0x33, 0x44], false), 0x44332211);
        assert_eq!(read_sample(&[0x11, 0x22, 0x33, 0x44], true), 0x11223344);
        // fewer bytes (e.g. 16bpp)
        assert_eq!(read_sample(&[0x34, 0x12], false), 0x1234);
        assert_eq!(read_sample(&[0x12, 0x34], true), 0x1234);
    }

    #[test]
    fn sample_to_rgb_qemu_32bpp() {
        let f = qemu_fmt();
        // a little-endian BGRA-in-u32: 0x00RRGGBB with R=16,G=8,B=0 shifts
        // red=0xAB, green=0xCD, blue=0xEF
        let sample = (0xAB << 16) | (0xCD << 8) | 0xEF;
        assert_eq!(sample_to_rgb(sample, &f), [0xAB, 0xCD, 0xEF]);
        // pure black and white
        assert_eq!(sample_to_rgb(0x000000, &f), [0, 0, 0]);
        assert_eq!(sample_to_rgb(0xFFFFFF, &f), [255, 255, 255]);
    }

    #[test]
    fn sample_to_rgb_16bpp_565_scales_up() {
        // a 16bpp RGB 565 format: red_max 31 (shift 11), green_max 63 (shift 5), blue_max 31
        let f = PixelFormat {
            bits_per_pixel: 16,
            depth: 16,
            big_endian: false,
            true_colour: true,
            red_max: 31,
            green_max: 63,
            blue_max: 31,
            red_shift: 11,
            green_shift: 5,
            blue_shift: 0,
        };
        // all channels at max must scale to pure white, not 31/63
        let full = (31u32 << 11) | (63u32 << 5) | 31u32;
        assert_eq!(sample_to_rgb(full, &f), [255, 255, 255]);
        // all channels zero -> black
        assert_eq!(sample_to_rgb(0, &f), [0, 0, 0]);
    }

    #[test]
    fn blit_rect_places_pixels_at_offset() {
        let f = qemu_fmt();
        let mut img = RgbImage::new(4, 4);
        // a 2x2 red block at (1,1); little-endian 32bpp: B,G,R,A bytes
        let red_px = [0x00u8, 0x00, 0xFF, 0x00]; // B=0,G=0,R=0xFF
        let mut pixels = Vec::new();
        for _ in 0..4 {
            pixels.extend_from_slice(&red_px);
        }
        let rect = Rect {
            left: 1,
            top: 1,
            width: 2,
            height: 2,
        };
        blit_rect(&mut img, rect, &pixels, 4, &f);
        assert_eq!(img.get_pixel(0, 0), &image::Rgb([0, 0, 0])); // untouched
        assert_eq!(img.get_pixel(1, 1), &image::Rgb([255, 0, 0]));
        assert_eq!(img.get_pixel(2, 2), &image::Rgb([255, 0, 0]));
        assert_eq!(img.get_pixel(3, 3), &image::Rgb([0, 0, 0])); // outside the 2x2 block
    }

    #[test]
    fn char_keysym_maps_printable_and_specials() {
        assert_eq!(char_keysym('a'), Some(0x61));
        assert_eq!(char_keysym('A'), Some(0x41));
        assert_eq!(char_keysym('0'), Some(0x30));
        assert_eq!(char_keysym('.'), Some(0x2E));
        assert_eq!(char_keysym(' '), Some(0x20));
        assert_eq!(char_keysym('~'), Some(0x7E));
        assert_eq!(char_keysym('\n'), Some(keysym::RETURN));
        assert_eq!(char_keysym('\t'), Some(keysym::TAB));
        // control keys for editing a field (clear before typing): backspace / escape / delete.
        assert_eq!(char_keysym('\u{8}'), Some(keysym::BACKSPACE));
        assert_eq!(char_keysym('\u{1b}'), Some(keysym::ESCAPE));
        assert_eq!(char_keysym('\u{7f}'), Some(keysym::DELETE));
        // non-ASCII is refused, not silently dropped
        assert_eq!(char_keysym('é'), None);
        assert_eq!(char_keysym('€'), None);
    }

    #[test]
    fn match_on_frame_finds_a_planted_template() {
        // a 40x24 dark frame with a bright 8x8 block planted at (20, 12).
        let (fw, fh) = (40u32, 24u32);
        let mut frame = GrayImage::from_pixel(fw, fh, image::Luma([20u8]));
        let mut template = GrayImage::from_pixel(8, 8, image::Luma([240u8]));
        for ty in 0..8 {
            for tx in 0..8 {
                frame.put_pixel(20 + tx, 12 + ty, image::Luma([240u8]));
                // give the template a little internal structure so NCC is well-defined.
                if (tx + ty) % 2 == 0 {
                    template.put_pixel(tx, ty, image::Luma([120u8]));
                    frame.put_pixel(20 + tx, 12 + ty, image::Luma([120u8]));
                }
            }
        }
        // whole-frame search: centre of the planted block is (20+4, 12+4) = (24, 16).
        let hit = match_on_frame(&frame, &template, None, 0.9).expect("template found");
        assert_eq!((hit.0, hit.1), (24, 16));
        assert!(hit.2 >= 0.9, "confidence {} too low", hit.2);

        // a region that cannot contain the template fails safe (None), never a panic.
        assert!(match_on_frame(&frame, &template, Some((0, 0, 4, 4)), 0.9).is_none());
        // a region out of the frame bounds fails safe too.
        assert!(match_on_frame(&frame, &template, Some((fw - 2, 0, 8, 8)), 0.9).is_none());
    }
}
