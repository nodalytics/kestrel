//! Desktop scraping transport (`desktop.rs`): a connector transport that reads and
//! controls the desktop instead of talking over HTTP or WebSocket. Uses rustautogui
//! for screen capture, template matching, mouse and keyboard control.
//!
//! A desktop connector's transport block looks like:
//!
//! ```yaml
//! transport:
//!   type: desktop
//!   monitor: 0
//!   templates:
//!     fold_button:
//!       file: "templates/fold.png"
//!       match_mode: Segmented
//!       precision: 0.9
//!   regions:
//!     hole_cards: [700, 800, 200, 100]
//!   actions:
//!     fold: {template: fold_button, button: left}
//!   control:                       # geometry-only click targets for the `act` op (OPERATE)
//!     hero: "1"                    # hero seat id (defaults to the first `seats` entry)
//!     verify_tol: 0.5              # chip tolerance when confirming a raise landed
//!     targets:
//!       fold:      [718, 699, 187, 45]   # [x, y, w, h]; the CENTRE of each rect is clicked
//!       check:     [910, 699, 178, 45]
//!       call:      [908, 699, 180, 45]
//!       raise:     [1096, 699, 180, 45]
//!       bet_field: [1176, 666, 90, 28]
//!   cards:
//!     ranks_dir: "templates/ranks"   # 64x64 grayscale rank glyph templates
//!     suits_dir: "templates/suits"   # 64x64 grayscale suit symbol templates
//!     rank_floor: 0.80               # optional threshold overrides
//!     slots:
//!       board1: [428, 314, 86, 116]  # [x, y, w, h] of each card on screen
//!       hole1:  [700, 800, 86, 116]
//!     engine: template               # or `neural` (needs the `neural-reader` build); default template
//!     model: "cards.onnx"            # neural only: the YOLOv8 card detector, a local path, or
//!                                    #   {url: "https://...", sha256: "..."}: fetched once, checked;
//!                                    #   a public address and no redirects
//!                                    # KESTREL_CARDS_ENGINE and KESTREL_CARDS_MODEL (a path),
//!                                    #   when set, override `engine` and `model`
//!     hole_band: [580, 540, 160, 90] # neural only: [x, y, w, h], cut into one equal column per
//!     board_band: [430, 310, 420, 90]#   `hole` / `board` slot; each card index sits mid-column
//!                                    #   (one near a column edge is not read); bands must not
//!                                    #   overlap or leave the frame, 24 px a column or more
//!                                    #   Cards in a second row above or below the board's (run
//!                                    #   it twice) leave the whole board unknown, so no band
//!                                    #   should reach another player's shown cards
//!                                    #   The template engine does the same when a card face
//!                                    #   shows about half a card above or below a `board` slot
//!     corroboration: rank_gate       # neural only. `rank_gate` (default): a card is read only if
//!                                    #   the template reads the same rank; the suit is the
//!                                    #   detector's, if it has the colour of the pip on screen.
//!                                    #   `full_agree`: rank and suit must match.
//!                                    #   `off`: the detector alone, templates fill what it leaves
//!                                    #   (it makes confident rank errors; not for live play)
//!     stability: 2                   # a card slot is read only once it has read the same card on
//!                                    #   this many frames running (1 to 10; `off` is 1: each frame
//!                                    #   alone). Default 2 with the neural engine, 1 without
//!   numbers:
//!     digits_dir: "templates/digits" # 64x64 grayscale 0-9 (+ $) glyph templates
//!     margin: 0.08                   # optional threshold/margin overrides
//!     engine: template               # or `neural` (needs the `neural-reader` build); default
//!                                    #   template. A `neural` spec on a build WITHOUT the feature
//!                                    #   REFUSES to load at ANY trust (no silent template fallback).
//!     trust: shadow                  # neural only: shadow | agree | solo (default shadow).
//!                                    #   shadow = emit the template value (neural logged only);
//!                                    #   agree  = emit only when neural == template (neural may
//!                                    #            veto to null, never add); solo = neural value when
//!                                    #            L0-L3 pass and no reliable template disagrees (a
//!                                    #            neural abstain → null, never the template value).
//!     model: "numbers.onnx"          # neural only: the PP-OCR line recognizer, a local path or
//!                                    #   {url, sha256}. KESTREL_NUMBERS_ENGINE / KESTREL_NUMBERS_MODEL
//!                                    #   override `engine` / `model` when set.
//!     table_chips: p_total           # optional conservation anchor (slot name); Phase-2 cross-check
//!     conservation_tol: 0            # optional; must be finite and >= 0
//!     # optional white-italic (pot) path: own italic template set + colour-frame white isolation.
//!     italic_digits_dir: "templates/pot_digits"
//!     italic_white_min: 240          # min(R,G,B) floor; isolates near-white glyph cores
//!     italic_spread_max: 45          # max channel spread; drops the orange drop-shadow
//!     slots:
//!       p1_stack: [188, 436, 94, 23] # [x, y, w, h], default `bright` style (white-on-dark)
//!       pot:                         # the spin pot: white italic on a dark pill
//!         rect: [658, 290, 32, 19]
//!         style: white_italic        # reads via italic_digits_dir + the white test
//!         format: chips              # neural only: chips | money | bb (default chips)
//!         empty_is_zero: false       # accepted but INACTIVE until Phase-2 (needs blind-status +
//!                                    # ink-floor calibration): the neural path currently reads a
//!                                    # positively-empty slot as null, never 0, whatever this is set to
//! ```
//!
//! Routes use an `op` field:
//! - `{op: state}` — capture the table state from screen (regions + templates + recognised
//!   `cards`, each `{rank, suit, code, rank_confidence, suit_confidence}`, + read `numbers`,
//!   each `{value, text, reliable}`; `value` is null when the read is not reliable. The neural
//!   engine adds `precision` to a value it emits (0.0 = exact; >0 = an abbreviated read a consumer
//!   must not size a raise off); the template engine never adds it)
//! - `{op: find, template: name}` — find a template on screen
//! - `{op: click, template: name}` — click the best match of a template
//! - `{op: click, action: name}` — click a named action (looked up in `actions`)
//! - `{op: type, text: "..."}` — type text
//! - `{op: act, move: fold|check|call|raise, size: N}` — OPERATE a poker move: translate the move
//!   into clicks (and, for a raise, typing the size into the bet field) on the `control` targets,
//!   then RE-READ and confirm the table advanced as intended. A move that cannot be positively
//!   confirmed returns an error — never a silent success (money-safety: a bad/uncertain read is
//!   null, never a guess).
//! - `{op: capture, region: name}` — save a screenshot into the transport's private tempdir
//!
//! Observe mode (set when the transport is built with `observe = true`, e.g. `kestreld play …
//! --observe on`): the MUTATING ops (`click`, `type`, and future navigation ops) are NOT
//! performed — each returns `{simulated: true, would: {op, route}}` so nothing touches the real
//! mouse/keyboard. This covers poker moves AND navigation. Read ops (`state`, `find`, `capture`)
//! are unchanged.

use std::collections::HashMap;
#[cfg(any(feature = "neural-reader", test))]
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::Duration;

use image::{imageops, DynamicImage, GrayImage, RgbImage};
use serde_json::{json, Value};

#[cfg(feature = "neural-reader")]
use super::card_assign::check_bands;
#[cfg(any(feature = "neural-reader", test))]
use super::card_assign::{assign, BandCfg};
use super::card_assign::{Assigned, Rect};
#[cfg(feature = "neural-reader")]
use super::card_detect::{CardDetector, Device};
use super::card_vision::{suit_color_of, CardConfig, CardRecognizer, RecognizedCard};
use super::connector::{render, CallError, ConnectorSpec, Transport, Vars};
#[cfg(feature = "vlm-reader")]
use super::desktop_vlm;
#[cfg(any(feature = "neural-reader", test))]
use super::digit_vision::segmented_glyph_kinds;
use super::digit_vision::{DigitConfig, DigitReader, ItalicPrep, NumberReading};
use super::hand_tracker::{FrameOutcome, FrameState, HandTracker, SeatFrame, SynthAction};
use super::json_util::{get_int, value_str};
use super::model_fetch::check_transport_paths;
#[cfg(any(feature = "neural-reader", test))]
use super::model_fetch::{check_local_path, ensure_model};
#[cfg(any(feature = "neural-reader", test))]
use super::number_read;
use super::ui_vision::UiMatcher;
#[cfg(feature = "neural-reader")]
use crate::core::models::default_models_dir;

/// a named template image, loaded from disk and searched for on screen
struct TemplateInfo {
    region: Option<(u32, u32, u32, u32)>,
    match_mode: MatchMode,
    precision: f64,
    alias: String,
}

/// a named screen region
#[derive(Clone, Copy, Debug)]
pub(crate) struct RegionInfo {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

/// How a number slot is preprocessed before digit recognition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum NumStyle {
    /// upright white-on-dark font (stacks/bets): bright-Otsu threshold on the grayscale crop.
    #[default]
    Bright,
    /// white italic font with an orange drop-shadow on a dark pill (the ACR spin "Total : N" pot):
    /// isolated from the COLOUR crop by the per-pixel white test (see [`DigitReader::read_white_italic`]).
    WhiteItalic,
    /// white UPRIGHT font on a dark chip/pill (the ACR spin per-seat bet pills): isolated from the
    /// COLOUR crop by the SAME per-pixel white test as [`WhiteItalic`](Self::WhiteItalic) — the
    /// white-isolation segmenter (`segment_white_italic`) is slant-agnostic — but classified against a
    /// SEPARATE UPRIGHT template set (`numbers.upright_white_digits_dir`). The italic pot templates
    /// reject these upright glyphs, and the `Bright` grayscale-Otsu path cannot cleanly threshold
    /// white-on-chip, so the bet pills need their own style. Shares `italic_prep` with `WhiteItalic`.
    WhiteUpright,
}

/// one configured lobby row for the `list` op: a static game label plus optional
/// number cells (buy-in / field) read by the number reader.
#[derive(Clone)]
struct LobbyRowCfg {
    name: String,
    buyin: Option<RegionInfo>,
    field: Option<RegionInfo>,
}

/// geometry-only click targets for the OPERATE (`act`) op. Each is a screen rect `[x, y, w, h]`
/// whose CENTRE the move clicks (ported from glance's proven maximised-1280×800 action geometry).
/// A target that is not configured makes the move that needs it an error (never a wild click).
#[derive(Clone, Debug, Default)]
struct ControlTargets {
    fold: Option<RegionInfo>,
    check: Option<RegionInfo>,
    call: Option<RegionInfo>,
    raise: Option<RegionInfo>,
    bet_field: Option<RegionInfo>,
}

/// a named action: click a template or type text
#[derive(Clone)]
enum ActionInfo {
    Click {
        template: String,
        button: MouseButton,
    },
    Type {
        text: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy, PartialEq)]
#[allow(clippy::upper_case_acronyms)]
pub(crate) enum MatchMode {
    Segmented,
    FFT,
}

/// a scroll direction for the navigate (`scroll`) op.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum ScrollDir {
    Up,
    Down,
    Left,
    Right,
}

/// The input/capture backend the desktop transport drives. The default
/// [`RustAutoGuiBackend`] captures the screen and injects input *inside* the guest; the
/// [`VncBackend`](super::vnc::VncBackend) does it from *outside* over RFB (ScreenShield-immune).
/// Everything above this trait — op routing, the `StateReader`, the recognizers and the
/// calibrated 1280×800 geometry — is backend-independent.
pub(crate) trait GuiBackend: Send {
    /// capture the whole screen as a colour frame. The reader derives luma from this for ranks and
    /// UI matching, and uses the colour directly to classify suit-pip colour (red vs black).
    fn capture_rgb(&mut self) -> Result<RgbImage, String>;
    /// capture the whole screen as a grayscale frame; defaults to the luma of
    /// [`capture_rgb`](GuiBackend::capture_rgb).
    fn capture_gray(&mut self) -> Result<GrayImage, String> {
        Ok(DynamicImage::ImageRgb8(self.capture_rgb()?).to_luma8())
    }
    /// save a debug capture to the backend's own private temp dir; returns the saved path.
    fn save_debug_capture(&mut self) -> Result<String, String>;
    /// move the pointer to (x, y) and click `button` there.
    fn click_at(&mut self, x: u32, y: u32, button: MouseButton) -> Result<(), String>;
    /// type `text` at the current focus.
    fn type_text(&mut self, text: &str) -> Result<(), String>;
    /// scroll `amount` notches in `dir`.
    fn scroll(&mut self, dir: ScrollDir, amount: u32) -> Result<(), String>;
    /// prepare a stored template (under `alias`) for later
    /// [`find_template`](GuiBackend::find_template). The VNC backend keeps it in its own store and
    /// matches it on the captured frame; the rustautogui backend hands it to the live-screen matcher.
    fn prepare_template(
        &mut self,
        alias: &str,
        file: &str,
        region: Option<(u32, u32, u32, u32)>,
        mode: MatchMode,
    ) -> Result<(), String>;
    /// find a prepared template on screen; `(x, y, confidence)` of the best match, or `None`.
    fn find_template(
        &mut self,
        precision: f32,
        alias: &str,
    ) -> Result<Option<(u32, u32, f32)>, String>;
}

/// The default backend: rustautogui captures the screen and injects mouse/keyboard input inside
/// the guest, and matches templates against the live screen.
struct RustAutoGuiBackend {
    gui: rustautogui::RustAutoGui,
    /// private, owner-only (0700) dir for the screenshot round-trip and debug captures.
    capture_dir: tempfile::TempDir,
    /// per-keystroke delay when typing, so a fast synthetic burst does not overrun
    /// the target app and drop characters; env-tunable.
    key_delay: Duration,
    /// settle pause after the mouse move, before the click fires.
    click_delay: Duration,
    /// mouse-move duration in seconds passed to rustautogui.
    move_secs: f32,
}

// The transport is only ever used from a single session thread, so the non-`Send` RustAutoGui
// handle inside is safe to move across the (single) session boundary.
unsafe impl Send for RustAutoGuiBackend {}

/// read a u64 env tunable, or `default` if unset or unparseable.
fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// read an f32 env tunable, or `default` if unset or unparseable.
fn env_f32(name: &str, default: f32) -> f32 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

impl RustAutoGuiBackend {
    fn new() -> Result<RustAutoGuiBackend, String> {
        let gui = rustautogui::RustAutoGui::new(false)
            .map_err(|e| format!("cannot initialise rustautogui: {e}"))?;
        let capture_dir = tempfile::Builder::new()
            .prefix("kestrel-desktop-")
            .tempdir()
            .map_err(|e| format!("cannot create capture dir: {e}"))?;
        Ok(RustAutoGuiBackend {
            gui,
            capture_dir,
            // Pace synthetic input so a fast burst cannot overrun the target app and
            // silently drop characters (see AGENTS.md); all three are env-tunable.
            key_delay: Duration::from_millis(env_u64("KESTREL_DESKTOP_KEY_DELAY_MS", 110)),
            click_delay: Duration::from_millis(env_u64("KESTREL_DESKTOP_CLICK_DELAY_MS", 120)),
            move_secs: env_f32("KESTREL_DESKTOP_MOVE_SECS", 0.5),
        })
    }
}

impl GuiBackend for RustAutoGuiBackend {
    fn capture_rgb(&mut self) -> Result<RgbImage, String> {
        // The screenshot (which can hold sensitive table/account content) is written into a
        // private owner-only temp dir under a non-predictable path and deleted immediately.
        let path = self.capture_dir.path().join("capture.png");
        let path_str = path.to_string_lossy().to_string();
        self.gui
            .save_screenshot(&path_str)
            .map_err(|e| format!("screen capture failed: {e}"))?;
        let img = image::open(&path)
            .map_err(|e| format!("cannot load capture {}: {e}", path.display()))?;
        let _ = std::fs::remove_file(&path); // best-effort: don't leave the frame on disk
        Ok(img.to_rgb8())
    }

    fn save_debug_capture(&mut self) -> Result<String, String> {
        // Write into the private, owner-only (0700) tempdir whose path is non-predictable, not a
        // fixed /tmp path a symlink could hijack or others could read.
        let path = self.capture_dir.path().join("debug-capture.png");
        let path_str = path.to_string_lossy().to_string();
        self.gui
            .save_screenshot(&path_str)
            .map(|_| path_str)
            .map_err(|e| format!("cannot capture screen: {e}"))
    }

    fn click_at(&mut self, x: u32, y: u32, button: MouseButton) -> Result<(), String> {
        self.gui
            .move_mouse_to_pos(x, y, self.move_secs)
            .map_err(|e| format!("cannot move mouse: {e}"))?;
        // let the pointer settle before clicking so the target registers it
        sleep(self.click_delay);
        match button {
            MouseButton::Left => self.gui.left_click(),
            MouseButton::Right => self.gui.right_click(),
            MouseButton::Middle => self.gui.middle_click(),
        }
        .map_err(|e| format!("cannot click: {e}"))
    }

    fn type_text(&mut self, text: &str) -> Result<(), String> {
        // Type one character at a time, pausing between keystrokes: a fast synthetic
        // burst overruns some targets and silently drops characters (see AGENTS.md).
        // Intended for printable text such as bet amounts. Tunable via
        // KESTREL_DESKTOP_KEY_DELAY_MS.
        for ch in text.chars() {
            self.gui
                .keyboard_input(&ch.to_string())
                .map_err(|e| format!("cannot type: {e}"))?;
            sleep(self.key_delay);
        }
        Ok(())
    }

    fn scroll(&mut self, dir: ScrollDir, amount: u32) -> Result<(), String> {
        match dir {
            ScrollDir::Up => self.gui.scroll_up(amount),
            ScrollDir::Down => self.gui.scroll_down(amount),
            ScrollDir::Left => self.gui.scroll_left(amount),
            ScrollDir::Right => self.gui.scroll_right(amount),
        }
        .map_err(|e| e.to_string())
    }

    fn prepare_template(
        &mut self,
        _alias: &str,
        file: &str,
        region: Option<(u32, u32, u32, u32)>,
        mode: MatchMode,
    ) -> Result<(), String> {
        // rustautogui matches against the live screen; it keeps its own (single) prepared template,
        // so the alias is unused here (find_stored_image_on_screen uses rustautogui's own alias).
        let mm = match mode {
            MatchMode::Segmented => rustautogui::MatchMode::Segmented,
            MatchMode::FFT => rustautogui::MatchMode::FFT,
        };
        self.gui
            .prepare_template_from_file(file, region, mm)
            .map_err(|e| format!("cannot load template from {file}: {e}"))
    }

    fn find_template(
        &mut self,
        precision: f32,
        alias: &str,
    ) -> Result<Option<(u32, u32, f32)>, String> {
        let found = self
            .gui
            .find_stored_image_on_screen(precision, alias)
            .map_err(|e| format!("template search failed: {e}"))?;
        Ok(found.and_then(|locs| locs.into_iter().next()))
    }
}

/// Build the VNC/RFB backend from a `type: vnc` transport block (behind the `vnc` cargo feature).
#[cfg(feature = "vnc")]
fn build_vnc_backend(
    tr: &serde_json::Map<String, Value>,
    name: &str,
) -> Result<Box<dyn GuiBackend>, String> {
    let (host, port, password) = vnc_fields(tr, name)?;
    Ok(Box::new(
        super::vnc::VncBackend::connect(&host, port, password.as_deref())
            .map_err(|e| format!("{name}: {e}"))?,
    ))
}

/// Resolve the VNC transport's connection fields, first rendering any `${env:KESTREL_*}`
/// placeholders in the block from the environment (via the connector's `render`), so
/// host/port/password/insecure can be supplied from the environment rather than written into the
/// committed connector YAML — the weak, cleartext VNC password in particular is then kept out of
/// the repo. Pure (opens no socket) so the field resolution AND the cleartext gate are unit-tested
/// without a live server. A literal (placeholder-free) transport is unchanged; a non-`KESTREL_*`
/// env reference is rejected by `render`; and an unset placeholder renders empty, which `render`
/// drops from the object — so an unset `password` placeholder means no-auth, exactly as if
/// `password` had been omitted.
#[cfg(feature = "vnc")]
fn vnc_fields(
    tr: &serde_json::Map<String, Value>,
    name: &str,
) -> Result<(String, u16, Option<String>), String> {
    let rendered = render(&Value::Object(tr.clone()), &Vars::new())?;
    let tr = rendered
        .as_object()
        .expect("an object renders to an object");

    let host = tr
        .get("host")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{name}: vnc transport needs a host"))?
        .to_string();
    let port = tr
        .get("port")
        .and_then(vnc_port)
        .ok_or_else(|| format!("{name}: vnc transport needs a port"))?;
    if !(1..=65535).contains(&port) {
        return Err(format!("{name}: vnc port {port} out of range"));
    }
    // RFB here is CLEARTEXT (framebuffer + input travel unencrypted). Refuse a non-local host by
    // default — only a loopback / private-range link is safe — unless `insecure: true` opts in
    // (e.g. behind an SSH/WireGuard tunnel). The lab's VNC is on 127.0.0.1 / a private 172.x bridge,
    // so real use passes; a public host is rejected rather than silently sent in the clear.
    let insecure = tr.get("insecure").and_then(vnc_bool).unwrap_or(false);
    if !insecure && !host_is_trusted_local(&host) {
        return Err(format!(
            "{name}: refusing a cleartext VNC connection to non-local host {host:?} — the RFB link \
             is unencrypted. Use a loopback/private-range host, tunnel it (SSH/WireGuard), or set \
             `insecure: true` to override."
        ));
    }
    let password = tr
        .get("password")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Ok((host, port as u16, password))
}

/// A VNC port from the transport block: a JSON number, or a numeric string (e.g. a rendered
/// `${env:KESTREL_VNC_PORT}`).
#[cfg(feature = "vnc")]
fn vnc_port(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

/// A VNC boolean flag from the transport block: a JSON bool, or the string `"true"`/`"false"`
/// (e.g. a rendered `${env:KESTREL_VNC_INSECURE}`).
#[cfg(feature = "vnc")]
fn vnc_bool(v: &Value) -> Option<bool> {
    v.as_bool().or_else(|| match v.as_str()?.trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    })
}

/// Whether a VNC host is a trusted-local address, safe for a cleartext RFB link: loopback, a
/// private IPv4 range (10/8, 172.16/12, 192.168/16), IPv4 link-local (169.254/16), or the IPv6
/// equivalents (::1, fc00::/7 unique-local, fe80::/10 link-local), plus the literal "localhost". A
/// hostname we cannot classify as local is treated as NOT trusted (it needs `insecure: true`).
#[cfg(feature = "vnc")]
fn host_is_trusted_local(host: &str) -> bool {
    use std::net::IpAddr;
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let h = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    match h.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        Ok(IpAddr::V6(v6)) => {
            let s0 = v6.segments()[0];
            v6.is_loopback() || (s0 & 0xfe00) == 0xfc00 || (s0 & 0xffc0) == 0xfe80
        }
        Err(_) => false,
    }
}

/// Without the `vnc` feature, selecting `type: vnc` is a clear error (never a silent fall-back to
/// the in-guest rustautogui backend, which ScreenShield can see).
#[cfg(not(feature = "vnc"))]
fn build_vnc_backend(
    _tr: &serde_json::Map<String, Value>,
    name: &str,
) -> Result<Box<dyn GuiBackend>, String> {
    Err(format!(
        "{name}: the `vnc` transport needs the `vnc` cargo feature (it is on by default; this \
         build was made with it off)"
    ))
}

/// the desktop transport: screen capture, template matching, mouse and keyboard
/// Where the `state` op's doc comes from (`transport.reader.source`).
///
/// `Template` (default): the gui-free [`StateReader`] (regions + card/number recognition).
/// `Vlm` (needs the `vlm-reader` build): the whole frame is read through a loopback Qwen3-VL
/// sidecar (see [`super::desktop_vlm`]). Parsing a `source: vlm` spec on a build WITHOUT the
/// feature REFUSES to load — there is no `Vlm` variant to construct, so the error is raised at
/// parse time with no silent template fallback.
#[derive(Clone, Debug)]
enum ReaderSource {
    Template,
    #[cfg(feature = "vlm-reader")]
    Vlm {
        endpoint: String,
        calibration: String,
        timeout: std::time::Duration,
        token: Option<String>,
        /// chip tolerance for the money corroboration gate: a reliable template money read farther
        /// than this from the VLM's aborts the state op. Also the conservation tolerance.
        money_tol: f64,
        /// known total chips in play, for the money-conservation gate on the VLM doc. `None` ⇒ the
        /// conservation sub-gate is skipped (a per-frame total is not generally known; the tracker
        /// reconciles dynamic per-hand conservation downstream).
        table_chips: Option<f64>,
    },
}

/// How the `act` op finds its click targets (`transport.control.source`).
///
/// `Geometry` (default): the fixed `control.targets` rects (via [`plan_actions`]). `Vlm` (needs the
/// `vlm-reader` build): each named target is located on the live frame by the loopback sidecar's
/// `/ground` (see [`super::desktop_vlm::ground_point`]); the geometry `targets`, if present, are the
/// per-target fallback. Parsing `source: vlm` on a build WITHOUT the feature REFUSES to load.
#[derive(Clone, Debug)]
enum ControlSource {
    Geometry,
    #[cfg(feature = "vlm-reader")]
    Vlm {
        endpoint: String,
        timeout: std::time::Duration,
        token: Option<String>,
    },
}

/// Whether `endpoint` is a loopback `http://` URL safe to send a captured frame + the sidecar token
/// to. The frame carries live hole cards and stacks; refusing anything but loopback stops a crafted
/// connector from exfiltrating it. Stricter than [`host_is_trusted_local`] (which also allows
/// private / link-local addresses): the sidecar is strictly same-host.
pub(crate) fn vlm_endpoint_is_loopback(endpoint: &str) -> bool {
    let uri: ureq::http::Uri = match endpoint.parse() {
        Ok(u) => u,
        Err(_) => return false,
    };
    if uri.scheme_str() != Some("http") {
        return false; // plaintext loopback is the sidecar contract; reject https/other schemes
    }
    let authority = match uri.authority() {
        Some(a) => a,
        None => return false,
    };
    if authority.as_str().contains('@') {
        return false; // no userinfo — `user:pass@evil#@127.0.0.1` tricks must not pass
    }
    let host = uri.host().unwrap_or("");
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<std::net::IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

/// Parse `transport.reader.source`. Absent or `template` ⇒ [`ReaderSource::Template`]. `vlm` ⇒ the
/// VLM sidecar, but only on a `vlm-reader` build: without the feature this REFUSES to load, naming
/// the feature, so a money read can never silently come from the template reader on a build that
/// was meant to use the VLM. The optional token falls back to the `VLM_SIDECAR_TOKEN` env var so a
/// launcher that sets it for the sidecar sets it for the client too.
fn parse_reader_source(
    tr: &serde_json::Map<String, Value>,
    name: &str,
) -> Result<ReaderSource, String> {
    let reader = match tr.get("reader") {
        None => return Ok(ReaderSource::Template),
        Some(r) => r
            .as_object()
            .ok_or_else(|| format!("{name}: transport.reader must be an object"))?,
    };
    match reader
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or("template")
    {
        "template" => Ok(ReaderSource::Template),
        "vlm" => {
            #[cfg(feature = "vlm-reader")]
            {
                let endpoint = reader
                    .get("endpoint")
                    .and_then(Value::as_str)
                    .unwrap_or("http://127.0.0.1:8807")
                    .to_string();
                // the captured frame (live hole cards + stacks) and the token are POSTed here, so
                // the endpoint MUST be loopback — refuse anything else rather than exfiltrate.
                if !vlm_endpoint_is_loopback(&endpoint) {
                    return Err(format!(
                        "{name}: transport.reader.endpoint must be a loopback http URL \
                         (e.g. http://127.0.0.1:8807), got {endpoint:?} — the captured frame and \
                         token are never sent off this machine"
                    ));
                }
                let calibration = reader
                    .get("calibration")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        format!("{name}: transport.reader.calibration is required for source: vlm")
                    })?
                    .to_string();
                let timeout_ms = reader
                    .get("timeout_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(8000);
                let token = reader
                    .get("token")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| std::env::var("VLM_SIDECAR_TOKEN").ok());
                // a non-finite or negative tolerance would defeat the gate (`|a-b| > NaN` is always
                // false ⇒ nothing ever vetoes) — reject at load, exactly like the tracker's chip_tol.
                let money_tol = match reader.get("money_tol") {
                    // default: half a cent — below poker's 1-cent chip granularity (so a real ≥1¢
                    // discrepancy still vetoes) but enough to absorb float-sum rounding in the
                    // conservation check, which exact 0.0 made fragile. A connector can still pin 0.0.
                    None => 0.005,
                    Some(v) => v
                        .as_f64()
                        .filter(|x| x.is_finite() && *x >= 0.0)
                        .ok_or_else(|| {
                            format!("{name}: transport.reader.money_tol must be a finite, non-negative number")
                        })?,
                };
                let table_chips = match reader.get("table_chips") {
                    None => None,
                    Some(v) => Some(v.as_f64().filter(|x| x.is_finite() && *x >= 0.0).ok_or_else(
                        || {
                            format!("{name}: transport.reader.table_chips must be a finite, non-negative number")
                        },
                    )?),
                };
                Ok(ReaderSource::Vlm {
                    endpoint,
                    calibration,
                    timeout: std::time::Duration::from_millis(timeout_ms),
                    token,
                    money_tol,
                    table_chips,
                })
            }
            #[cfg(not(feature = "vlm-reader"))]
            {
                let _ = reader;
                Err(format!(
                    "{name}: transport.reader.source is vlm but this build has no vlm-reader; \
                     rebuild with --features vlm-reader (there is no silent template fallback)"
                ))
            }
        }
        other => Err(format!("{name}: unknown transport.reader.source {other:?}")),
    }
}

/// The VLM corroboration gate (money-safety). Cross-checks the VLM read against the deterministic
/// template read of the SAME frame (when one is available) and the money-conservation invariant, and
/// returns `Err` (the `state` op abstains) on any disagreement or violation. Reuses the neural seam's
/// consensus shape (a RELIABLE template vetoes; a template that abstained does not) and
/// `number_read::conservation_ok`.
///
/// - Money (`pot`; each seat's `stack`, `bet`): STRICT (finding-1). Where the template read a value,
///   the VLM must agree within `money_tol`. Where only one side read a value: a template value the VLM
///   dropped always abstains; a VLM value the template did not read abstains UNLESS a `table_chips`
///   total is set (then conservation is the backstop). So a VLM money read is never emitted with
///   nothing checking it.
/// - Cards (`board`/`hole` by slot): checked where the template read a card — the VLM must match it
///   exactly, and a card the template read but the VLM dropped abstains (partial boards are not
///   trusted). A card only the VLM read is allowed (the VLM is primary for cards).
/// - Conservation: checked whenever `table_chips` is known, WITH OR WITHOUT a template — it is a
///   property of the VLM doc alone (`sum(stack + bet) + pot` must equal the total within `money_tol`).
///   This is why it is independent of the template: a connector with no template regions still gets
///   the conservation cross-check. (A `vlm` reader with NEITHER a template nor `table_chips` is
///   refused at load — see [`vlm_reader_corroboration_ok`] — so a money read never runs unchecked.)
#[cfg(feature = "vlm-reader")]
fn corroborate_vlm(
    vlm: &Value,
    template: Option<&Value>,
    money_tol: f64,
    table_chips: Option<f64>,
) -> Result<(), String> {
    let v = FrameState::parse(vlm);
    // STRICT money gate (finding-1): every VLM money value must be cross-checked — by a template value
    // that agrees, or by the conservation invariant when a `table_chips` total is configured. With no
    // conservation backstop, a VLM money value the template could not corroborate this frame is
    // abstained on, not trusted.
    let conserved = table_chips.is_some();

    if let Some(template) = template {
        let t = FrameState::parse(template);
        // `vlm` = a, `template` = b. Fail-closed every way (security review + finding-1):
        //   (Some, Some) beyond tol → disagreement.
        //   (None, Some) → the template read a value the VLM dropped → abstain.
        //   (Some, None) with no conservation total → the VLM read money nothing can check → abstain.
        let money_ok = |what: &str, a: Option<f64>, b: Option<f64>| -> Result<(), String> {
            match (a, b) {
                (Some(a), Some(b)) if (a - b).abs() > money_tol => Err(format!(
                    "vlm corroboration: {what} {a} disagrees with template {b} (tol {money_tol})"
                )),
                (None, Some(b)) => Err(format!(
                    "vlm corroboration: {what} did not read but the template read {b} — abstaining"
                )),
                (Some(a), None) if !conserved => Err(format!(
                    "vlm corroboration: {what} {a} has no template value and no table_chips total to \
                     check it against — abstaining"
                )),
                _ => Ok(()),
            }
        };
        money_ok("pot", v.pot, t.pot)?;
        for ts in &t.seats {
            match v.seats.iter().find(|s| s.id == ts.id) {
                Some(vs) => {
                    money_ok(&format!("seat {} stack", ts.id), vs.stack, ts.stack)?;
                    money_ok(&format!("seat {} bet", ts.id), vs.bet, ts.bet)?;
                }
                // the template read a seat the VLM does not report: abstain if it read money there.
                None if ts.stack.is_some() || ts.bet.is_some() => {
                    return Err(format!(
                        "vlm corroboration: template read money for seat {} but the VLM did not report it",
                        ts.id
                    ));
                }
                None => {}
            }
        }
        // the loop above only visits TEMPLATE seats; a VLM seat carrying money with NO matching
        // template seat is not covered. With no conservation total (which would sum it in) such a
        // value is uncorroborated → abstain (security review, money-gate bypass).
        if !conserved {
            for vs in &v.seats {
                if (vs.stack.is_some() || vs.bet.is_some())
                    && !t.seats.iter().any(|ts| ts.id == vs.id)
                {
                    return Err(format!(
                        "vlm corroboration: seat {} has money the template did not read and no \
                         table_chips total to check it — abstaining",
                        vs.id
                    ));
                }
            }
        }

        let cards_ok = |what: &str, vc: &[String], tc: &[String]| -> Result<(), String> {
            for (i, t_card) in tc.iter().enumerate() {
                if t_card.is_empty() {
                    continue; // the template did not read this slot — nothing to corroborate against
                }
                match vc.get(i) {
                    Some(v_card) if v_card == t_card => {}
                    Some(v_card) => {
                        return Err(format!(
                            "vlm corroboration: {what}[{i}] {v_card} disagrees with template {t_card}"
                        ))
                    }
                    // the template read a card the VLM did not — abstain (never trust a partial board).
                    None => {
                        return Err(format!(
                            "vlm corroboration: {what}[{i}] not read by the VLM but the template read {t_card} — abstaining"
                        ))
                    }
                }
            }
            Ok(())
        };
        cards_ok("board", &v.board, &t.board)?;
        cards_ok("hole", &v.hole, &t.hole)?;

        // Turn-state corroboration (security review, fail-open-state-drift): the VLM's `to_act` /
        // `finished` govern whether the act path fires, yet they are not money/card values checked
        // above. When BOTH the VLM and the template read a flag, they must agree — a contradiction
        // (e.g. the VLM says it's hero's turn while the template's action-bar probe says it is not)
        // abstains, rather than letting a hallucinated turn drive an out-of-turn act.
        let flag_ok = |what: &str, a: Option<bool>, b: Option<bool>| -> Result<(), String> {
            match (a, b) {
                (Some(a), Some(b)) if a != b => Err(format!(
                    "vlm corroboration: {what} {a} disagrees with template {b} — abstaining"
                )),
                _ => Ok(()),
            }
        };
        flag_ok("to_act", to_act_flag(vlm), to_act_flag(template))?;
        flag_ok("finished", finished_flag(vlm), finished_flag(template))?;
    }

    if let Some(total) = table_chips {
        let stacks_plus_bets: Vec<Option<f64>> = v
            .seats
            .iter()
            .map(|s| s.stack.map(|st| st + s.bet.unwrap_or(0.0)))
            .collect();
        if !super::number_read::conservation_ok(&stacks_plus_bets, v.pot, Some(total), money_tol) {
            return Err(format!(
                "vlm corroboration: money conservation failed \
                 (sum(stack+bet)+pot != {total} within {money_tol})"
            ));
        }
    }
    Ok(())
}

/// Money-safety load guard for a `reader.source: vlm` connector (finding-1): a VLM money read must be
/// cross-checkable — either the template can read money (`has_money_template`, so [`corroborate_vlm`]
/// compares it field-by-field) or a `table_chips` total is set (so the conservation sub-gate applies).
/// Card- or UI-only template config does NOT corroborate money, so a `vlm` reader with neither money
/// slots nor a total would emit the VLM's stacks/bets/pot wholly unchecked — the design's rejected
/// "VLM-solo" anti-goal — and is refused at load.
#[cfg(feature = "vlm-reader")]
fn vlm_reader_corroboration_ok(
    name: &str,
    has_money_template: bool,
    table_chips: Option<f64>,
) -> Result<(), String> {
    if has_money_template || table_chips.is_some() {
        return Ok(());
    }
    Err(format!(
        "{name}: a `reader.source: vlm` connector needs either template money slots (pot/stacks/bets, \
         for the money corroboration gate) or a `reader.table_chips` total (for the money-conservation \
         gate) — a VLM money read must not run with nothing to cross-check it"
    ))
}

pub struct DesktopTransport {
    backend: Box<dyn GuiBackend>,
    templates: HashMap<String, TemplateInfo>,
    actions: HashMap<String, ActionInfo>,
    /// the gui-free frame reader: regions + card/number recognition + semantic shaping
    reader: StateReader,
    /// where the `state` op's doc comes from (`transport.reader.source`): the template `reader`
    /// above, or (with the `vlm-reader` build) the VLM sidecar. Only read on a `vlm-reader` build;
    /// without the feature a `vlm` spec refuses to load, so the field is always `Template` and unread.
    #[cfg_attr(not(feature = "vlm-reader"), allow(dead_code))]
    reader_source: ReaderSource,
    /// what each card slot read on the frames before this one (`cards.stability`)
    card_history: CardHistory,
    /// optional dealer-puck template name whose position picks the button seat
    button_puck: Option<String>,
    /// seat anchors (seat id -> (x,y)) the button puck is matched against
    seat_anchors: Vec<(String, (i64, i64))>,
    /// how close (pixels) the puck must be to an anchor to pick that seat
    button_max_dist: i64,
    /// how this transport runs: Live performs every op; DryRun allows reads + scroll but suppresses
    /// commits; Observe allows reads only. A suppressed op returns a `{simulated:…}` marker so
    /// nothing touches the real desktop.
    mode: RunMode,
    /// optional lobby rows (game label + number cells) read by the `list` op
    lobby_rows: Vec<LobbyRowCfg>,
    /// optional OPERATE click targets (fold/check/call/raise/bet_field) for the `act` op. In
    /// `control.source: vlm` mode these are the per-target geometry FALLBACK for grounding.
    control: Option<ControlTargets>,
    /// how the `act` op finds its targets (`transport.control.source`): fixed geometry, or (with the
    /// `vlm-reader` build) the VLM grounder. Without the feature a `vlm` spec refuses to load, so the
    /// field is always `Geometry` and unread.
    #[cfg_attr(not(feature = "vlm-reader"), allow(dead_code))]
    control_source: ControlSource,
    /// hero seat id, for the verify-after-act check (defaults to the first `seats` entry, else "1")
    hero: String,
    /// chip tolerance when confirming a raise landed (the read bet must be within this of the ask)
    verify_tol: f64,
    /// optional action-log synthesizer (Phase 1b-ii, M2). `Some` only when the spec has a
    /// `transport.tracker` section; then every `state` op additively emits the synthesized
    /// `hand`/`actions` and rewrites `players[].stack` to the frozen pre-blind value. `None` ⇒ the
    /// state doc is byte-identical to M1 (other desktop specs are unaffected).
    tracker: Option<HandTracker>,
}

/// The neural detector is asked for cards from this confidence up, below the emit threshold, so a
/// weak sighting still holds its position and vetoes a conflicting neural read. The veto is among
/// neural detections only: with `corroboration: off`, a slot left unread for a conflict does not
/// stop the template fallback.
#[cfg(any(feature = "neural-reader", test))]
const NEURAL_DETECT_FLOOR: f32 = 0.25;
/// A neural card read is emitted from this confidence up.
#[cfg(any(feature = "neural-reader", test))]
const NEURAL_CONF_ACCEPT: f32 = 0.5;

/// What finds the cards on a frame for the neural engine: the model, or a stub in tests.
#[cfg(any(feature = "neural-reader", test))]
trait CardFinder: Send {
    fn find(&self, frame: &RgbImage, conf_floor: f32) -> Vec<super::card_detect::Detection>;
}

#[cfg(feature = "neural-reader")]
impl CardFinder for CardDetector {
    fn find(&self, frame: &RgbImage, conf_floor: f32) -> Vec<super::card_detect::Detection> {
        self.detect(frame, conf_floor)
    }
}

/// How cards are read (`cards.engine`).
enum CardsEngine {
    /// each card slot's crop is matched against glyph templates
    Template,
    /// a detector finds the cards on the whole colour frame, and [`Corroboration`] says what the
    /// template must confirm before a card is emitted
    #[cfg(any(feature = "neural-reader", test))]
    Neural {
        bands: BandCfg,
        model: Box<dyn CardFinder>,
        corroboration: Corroboration,
    },
}

/// `cards.corroboration`: what the template must say about a slot before a neural read of it is
/// emitted.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Corroboration {
    /// the template reads the same rank; the suit is the detector's, of the pip's colour
    #[default]
    RankGate,
    /// the template reads the same rank and suit
    FullAgree,
    /// nothing: the detector's read stands, and the template fills the slots it left
    Off,
}

fn parse_corroboration(
    cards: &serde_json::Map<String, Value>,
    name: &str,
) -> Result<Corroboration, String> {
    match cards.get("corroboration").map(Value::as_str) {
        None | Some(Some("rank_gate")) => Ok(Corroboration::RankGate),
        Some(Some("full_agree")) => Ok(Corroboration::FullAgree),
        Some(Some("off")) => Ok(Corroboration::Off),
        Some(_) => Err(format!(
            "{name}: cards.corroboration must be `rank_gate`, `full_agree` or `off`"
        )),
    }
}

/// `cards.engine` and, for `neural`, the `(hole_band, board_band)` rects. `None` is the template
/// engine.
fn parse_neural_bands(
    cards: &serde_json::Map<String, Value>,
    name: &str,
) -> Result<Option<(Rect, Rect)>, String> {
    match cards.get("engine").map(Value::as_str) {
        None | Some(Some("template")) => return Ok(None),
        Some(Some("neural")) => {}
        Some(_) => {
            return Err(format!(
                "{name}: cards.engine must be `template` or `neural`"
            ))
        }
    }
    let band = |key: &str| -> Result<Rect, String> {
        let bad = || format!("{name}: cards.{key} must be [x, y, w, h] with w and h above 0");
        let a = cards.get(key).and_then(Value::as_array).ok_or_else(bad)?;
        let mut rect = [0; 4];
        if a.len() != rect.len() {
            return Err(bad());
        }
        for (out, v) in rect.iter_mut().zip(a) {
            *out = get_int(v)?;
        }
        if rect[2] <= 0 || rect[3] <= 0 {
            return Err(bad());
        }
        Ok(rect)
    };
    Ok(Some((band("hole_band")?, band("board_band")?)))
}

/// The `cards` section with `KESTREL_CARDS_ENGINE` and `KESTREL_CARDS_MODEL` put over its `engine`
/// and `model`. An unset or empty variable leaves the file's value.
fn cards_with_env(
    cards: &serde_json::Map<String, Value>,
    var: impl Fn(&str) -> Option<String>,
) -> serde_json::Map<String, Value> {
    let mut cards = cards.clone();
    for (key, name) in [
        ("engine", "KESTREL_CARDS_ENGINE"),
        ("model", "KESTREL_CARDS_MODEL"),
    ] {
        if let Some(value) = var(name).filter(|v| !v.is_empty()) {
            cards.insert(key.into(), Value::String(value));
        }
    }
    cards
}

// ---- numbers engine (parallel to the cards engine) -----------------------

/// The `numbers` section with `KESTREL_NUMBERS_ENGINE` and `KESTREL_NUMBERS_MODEL` put over its
/// `engine` and `model`. An unset or empty variable leaves the file's value (mirrors
/// [`cards_with_env`]).
fn numbers_with_env(
    nums: &serde_json::Map<String, Value>,
    var: impl Fn(&str) -> Option<String>,
) -> serde_json::Map<String, Value> {
    let mut nums = nums.clone();
    for (key, name) in [
        ("engine", "KESTREL_NUMBERS_ENGINE"),
        ("model", "KESTREL_NUMBERS_MODEL"),
    ] {
        if let Some(value) = var(name).filter(|v| !v.is_empty()) {
            nums.insert(key.into(), Value::String(value));
        }
    }
    nums
}

/// Whether `numbers.engine` asks for the neural reader. A build WITHOUT the `neural-reader` feature
/// REFUSES a neural spec at ANY trust level: a wrong amount is direct EV loss, so there is no silent
/// degrade to the template reader (mirrors the card path's hard refuse). `template` or absent is the
/// template engine.
fn numbers_engine_requested(
    nums: &serde_json::Map<String, Value>,
    name: &str,
) -> Result<bool, String> {
    match nums.get("engine").map(Value::as_str) {
        None | Some(Some("template")) => Ok(false),
        Some(Some("neural")) => {
            #[cfg(feature = "neural-reader")]
            {
                Ok(true)
            }
            #[cfg(not(feature = "neural-reader"))]
            {
                Err(format!(
                    "{name}: numbers.engine is neural but this build has no neural-reader; \
                     rebuild with --features neural-reader (there is no silent template fallback — \
                     a wrong amount costs money)"
                ))
            }
        }
        Some(_) => Err(format!(
            "{name}: numbers.engine must be `template` or `neural`"
        )),
    }
}

/// `numbers.conservation_tol`, validated finite and non-negative. A bad tolerance is a config error
/// caught at load, even though the conservation cross-check that consumes it is a Phase-2 act-loop
/// concern (the per-slot read gate is L0-L3 only).
fn parse_conservation_tol(
    nums: &serde_json::Map<String, Value>,
    name: &str,
) -> Result<f64, String> {
    match nums.get("conservation_tol") {
        None => Ok(0.0),
        Some(v) => {
            let tol = v
                .as_f64()
                .ok_or_else(|| format!("{name}: numbers.conservation_tol must be a number"))?;
            if !tol.is_finite() || tol < 0.0 {
                return Err(format!(
                    "{name}: numbers.conservation_tol must be finite and >= 0"
                ));
            }
            Ok(tol)
        }
    }
}

/// `numbers.trust`: how a neural read combines with the template read for each slot (design §3.4).
#[cfg(any(feature = "neural-reader", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trust {
    /// emit the TEMPLATE value; the neural read runs only for logging (never changes the output)
    Shadow,
    /// emit only when the neural string equals the template text; neural may veto to null, never add
    Agree,
    /// emit the neural value when L0-L3 pass and no reliable template disagrees; a neural abstain or
    /// a disagreeing template forces null — there is NO silent fallback to the template value
    Solo,
}

/// Per number slot, its declared amount `format`. Only consulted on the neural path; the template
/// reader is format-agnostic. (`empty_is_zero` is deliberately NOT carried here: until Phase-2 threads
/// blind status and calibrates the ink floor, the neural path fails closed and never fabricates a 0.)
#[cfg(any(feature = "neural-reader", test))]
#[derive(Clone, Copy, Debug)]
struct SlotNum {
    format: number_read::NumberFormat,
}

#[cfg(any(feature = "neural-reader", test))]
impl Default for SlotNum {
    fn default() -> Self {
        SlotNum {
            format: number_read::NumberFormat::Chips,
        }
    }
}

/// How numbers are read (`numbers.engine`), parallel to [`CardsEngine`].
enum NumbersEngine {
    /// each number slot's crop is matched against digit glyph templates (the default, unchanged)
    Template,
    /// a line recognizer reads each slot; [`Trust`] says how its read combines with the template's
    #[cfg(any(feature = "neural-reader", test))]
    Neural {
        model: Box<dyn number_read::NumberFinder + Send>,
        trust: Trust,
        /// per-slot format + empty_is_zero, keyed by slot name
        slots: HashMap<String, SlotNum>,
    },
}

/// L2 confidence floor and best-vs-runner-up margin for a solo neural number read. Placeholders for
/// the Foundation increment; Phase 2 calibrates them per font style on real frames.
#[cfg(any(feature = "neural-reader", test))]
const NEURAL_NUM_CONF_FLOOR: f64 = 0.5;
#[cfg(any(feature = "neural-reader", test))]
const NEURAL_NUM_MARGIN_FLOOR: f64 = 0.1;

/// The template reader's `{value, text, reliable}` entry — the exact shape the state doc has always
/// had. The template engine and the `shadow` trust level both emit through this, so their `numbers`
/// JSON stays byte-identical to `main` (no `precision` or engine field is added on this path).
fn template_number_json(reading: Option<&NumberReading>) -> Value {
    match reading {
        Some(r) => json!({ "value": r.value, "text": r.text, "reliable": r.reliable }),
        None => json!({ "value": Value::Null, "text": "", "reliable": false }),
    }
}

/// A rejected neural read: null value, never a guess. Carries the recognizer text for the Phase-2
/// shadow-run review; no `precision` (there is no value to mis-size).
#[cfg(any(feature = "neural-reader", test))]
fn null_number_json(text: &str) -> Value {
    json!({ "value": Value::Null, "text": text, "reliable": false })
}

/// A neural amount, carrying `precision`: an abbreviated read (`precision > 0`, e.g. `1.25M`) is
/// `reliable` but NOT exact, so a consumer must not size a raise off it (the act-loop guard is
/// Phase 2). This is the only new field the neural path adds; the template path never carries it.
#[cfg(any(feature = "neural-reader", test))]
fn neural_amount_json(amount: number_read::Amount, text: &str) -> Value {
    json!({
        "value": amount.value,
        "text": text,
        "reliable": true,
        "precision": amount.precision,
    })
}

/// The glyph-kind sequence of a predicted string, matching [`segmented_glyph_kinds`]: `true` = a tall
/// glyph (digit, `$`, `K`/`M`/`B`), `false` = a separator (`.`/`,`). Fed to
/// [`structure_witness`](number_read::structure_witness) so a dropped or added glyph OR a
/// moved/missing separator shows up as a mismatch (a bare tall-count would miss a lost decimal point).
#[cfg(any(feature = "neural-reader", test))]
fn predicted_glyph_kinds(text: &str) -> Vec<bool> {
    text.chars().map(|c| c != '.' && c != ',').collect()
}

/// Combine a neural read with the template read for one slot, per the trust level.
#[cfg(any(feature = "neural-reader", test))]
fn combine_neural(
    crop: &GrayImage,
    template: Option<&NumberReading>,
    model: &(dyn number_read::NumberFinder + Send),
    trust: Trust,
    cfg: SlotNum,
) -> Value {
    let read = model.recognize(crop);
    match trust {
        // the neural read runs for logging only; the emitted value is the template's, unchanged
        Trust::Shadow => {
            if let Some(t) = template {
                if t.reliable && t.text != read.text {
                    eprintln!(
                        "number reader (shadow): neural {:?} disagrees with template {:?}",
                        read.text, t.text
                    );
                }
            }
            template_number_json(template)
        }
        Trust::Agree => agree_number_json(&read, crop, template, cfg.format),
        Trust::Solo => solo_number_json(&read, crop, template, cfg),
    }
}

/// `agree`: emit only when the neural string equals the template text (and the template read a
/// value). Neural may veto to null; it may NEVER add a value the template did not have.
#[cfg(any(feature = "neural-reader", test))]
fn agree_number_json(
    read: &number_read::LineRead,
    crop: &GrayImage,
    template: Option<&NumberReading>,
    fmt: number_read::NumberFormat,
) -> Value {
    // L1: a clipped crop may have lost a digit — both readers can truncate it to the SAME wrong
    // string and satisfy the match below, so abstain up front (as `solo` does). Fail-closed.
    if number_read::crop_is_clipped(crop) {
        return null_number_json(&read.text);
    }
    let Some(t) = template.filter(|t| t.reliable && t.value.is_some()) else {
        return null_number_json(&read.text); // template silent → neural may not add
    };
    if read.text != t.text {
        return null_number_json(&read.text); // disagree / veto
    }
    match number_read::classify_slot(&read.text, fmt) {
        number_read::SlotState::Amount(a) => neural_amount_json(a, &read.text),
        _ => null_number_json(&read.text),
    }
}

/// `solo`: the neural value when layers L0-L3 pass and no reliable template disagrees. A neural
/// abstain, a gate failure, or a disagreeing template all force null — there is NO fallback to the
/// template value (that would make the accepted-wrong rate the sum of both readers').
#[cfg(any(feature = "neural-reader", test))]
fn solo_number_json(
    read: &number_read::LineRead,
    crop: &GrayImage,
    template: Option<&NumberReading>,
    cfg: SlotNum,
) -> Value {
    // L1: a clipped crop may have lost a digit → Obscured
    let state = if number_read::crop_is_clipped(crop) {
        number_read::SlotState::Obscured
    } else {
        // L0 + the positive-empty rule: an empty read on an INKED crop is Unreadable, never Empty→0
        let s = number_read::classify_slot(&read.text, cfg.format);
        if s == number_read::SlotState::Empty && number_read::crop_has_ink(crop) {
            number_read::SlotState::Unreadable
        } else {
            s
        }
    };
    // a reliable template that disagrees forces null (never the template's own value)
    if let Some(t) = template {
        if t.reliable && t.value.is_some() && t.text != read.text {
            return null_number_json(&read.text);
        }
    }
    match state {
        number_read::SlotState::Amount(amount) => {
            // L2: every char confident enough and its margin wide enough
            if !number_read::confidence_ok(read, NEURAL_NUM_CONF_FLOOR, NEURAL_NUM_MARGIN_FLOOR) {
                return null_number_json(&read.text);
            }
            // L3: an independent glyph-kind sequence (incl. separator positions) must AGREE;
            // Unavailable is "no corroboration", not a pass.
            let predicted = predicted_glyph_kinds(&read.text);
            let seg = segmented_glyph_kinds(crop, &DigitConfig::default());
            if number_read::structure_witness(&predicted, seg.as_deref())
                != number_read::Witness::Pass
            {
                return null_number_json(&read.text);
            }
            neural_amount_json(amount, &read.text)
        }
        // FAIL CLOSED: an empty/unreadable/obscured/status slot resolves to null. `empty_is_zero` is
        // forced off on the neural path — a positively-empty slot does NOT become 0 until Phase-2
        // threads blind status (gap 1) and calibrates the ink floor (a dim real amount must not read
        // as blank). So this never fabricates a 0 over a posted blind or a dim stack.
        other => match number_read::resolve_slot_value(&other, false, false) {
            (Some(v), reliable) => {
                json!({ "value": v, "text": read.text, "reliable": reliable, "precision": 0.0 })
            }
            (None, _) => null_number_json(&read.text),
        },
    }
}

/// Per number slot, its declared `format` (`chips`|`money`|`bb`, default `chips`). A slot given as a
/// bare `[x,y,w,h]` takes the default; the object form may add `format`. (`empty_is_zero` is accepted
/// in the spec but NOT consumed yet — see [`SlotNum`]: the neural path fails closed until Phase-2.)
#[cfg(feature = "neural-reader")]
fn parse_number_slot_cfg(
    nums: &serde_json::Map<String, Value>,
    name: &str,
) -> Result<HashMap<String, SlotNum>, String> {
    let mut out = HashMap::new();
    let Some(slots) = nums.get("slots").and_then(Value::as_object) else {
        return Ok(out);
    };
    for (sname, v) in slots {
        let mut cfg = SlotNum::default();
        if let Value::Object(o) = v {
            cfg.format = match o.get("format").and_then(Value::as_str) {
                None | Some("chips") => number_read::NumberFormat::Chips,
                Some("money") => number_read::NumberFormat::Money,
                Some("bb") => number_read::NumberFormat::Bb,
                Some(other) => {
                    return Err(format!(
                        "{name}: number slot {sname} unknown format {other:?} (chips|money|bb)"
                    ))
                }
            };
        }
        out.insert(sname.clone(), cfg);
    }
    Ok(out)
}

/// The file `numbers.model` names: a local path, or `{url, sha256}` fetched + hash-checked (mirrors
/// [`card_model_path`]).
#[cfg(feature = "neural-reader")]
fn number_model_path(
    nums: &serde_json::Map<String, Value>,
    cache_dir: &Path,
    name: &str,
) -> Result<PathBuf, String> {
    let bad = || format!("{name}: numbers.model must be a path or {{url, sha256}}");
    match nums.get("model") {
        None => Err(format!(
            "{name}: numbers.model missing (the neural reader needs a model)"
        )),
        Some(Value::String(path)) => {
            check_local_path("numbers.model", path).map_err(|e| format!("{name}: {e}"))?;
            Ok(PathBuf::from(path))
        }
        Some(model) => {
            let field = |key| model.get(key).and_then(Value::as_str).ok_or_else(bad);
            ensure_model(field("url")?, field("sha256")?, cache_dir, false)
                .map_err(|e| format!("{name}: {e}"))
        }
    }
}

/// Build the neural numbers engine: load the model, check its charset covers every configured
/// format, and parse the trust level + per-slot config.
#[cfg(feature = "neural-reader")]
fn build_neural_numbers(
    nums: &serde_json::Map<String, Value>,
    name: &str,
) -> Result<NumbersEngine, String> {
    let trust = match nums.get("trust").map(Value::as_str) {
        None | Some(Some("shadow")) => Trust::Shadow,
        Some(Some("agree")) => Trust::Agree,
        Some(Some("solo")) => Trust::Solo,
        Some(_) => {
            return Err(format!(
                "{name}: numbers.trust must be `shadow`, `agree` or `solo`"
            ))
        }
    };
    let slots = parse_number_slot_cfg(nums, name)?;
    // beside the installed models, not among them (mirrors the card path)
    let cache_dir = Path::new(&default_models_dir()).with_file_name("number-models");
    let path = number_model_path(nums, &cache_dir, name)?;
    let model = number_read::OrtLineReader::load(&path, Device::default())
        .map_err(|e| format!("{name}: {e}"))?;
    // completeness: the model must be able to emit every glyph each configured format needs.
    let mut formats: Vec<number_read::NumberFormat> = Vec::new();
    for cfg in slots.values() {
        if !formats.contains(&cfg.format) {
            formats.push(cfg.format);
        }
    }
    number_read::check_charset(&model, &formats).map_err(|e| format!("{name}: {e}"))?;
    Ok(NumbersEngine::Neural {
        model: Box::new(model),
        trust,
        slots,
    })
}

/// The file `cards.model` names: a local path ([`check_local_path`]), or `{url, sha256}`, fetched into
/// `cache_dir` and checked against the hash.
#[cfg(any(feature = "neural-reader", test))]
fn card_model_path(
    cards: &serde_json::Map<String, Value>,
    cache_dir: &Path,
    name: &str,
) -> Result<PathBuf, String> {
    let bad = || format!("{name}: cards.model must be a path or {{url, sha256}}");
    match cards.get("model") {
        None => Err(format!("{name}: cards.model missing")),
        Some(Value::String(path)) => {
            check_local_path("cards.model", path).map_err(|e| format!("{name}: {e}"))?;
            Ok(PathBuf::from(path))
        }
        Some(model) => {
            let field = |key| model.get(key).and_then(Value::as_str).ok_or_else(bad);
            ensure_model(field("url")?, field("sha256")?, cache_dir, false)
                .map_err(|e| format!("{name}: {e}"))
        }
    }
}

/// The neural engine for a spec that asks for it, with its model loaded.
#[cfg(feature = "neural-reader")]
fn neural_engine(
    cards: &serde_json::Map<String, Value>,
    (hole_band, board_band): (Rect, Rect),
    corroboration: Corroboration,
    hole_slots: &[String],
    board_slots: &[String],
    name: &str,
) -> Result<CardsEngine, String> {
    if hole_slots.is_empty() || board_slots.is_empty() {
        return Err(format!(
            "{name}: the neural card engine needs `hole` and `board` slot lists"
        ));
    }
    let bands = BandCfg {
        hole_band,
        board_band,
        hole_slots: hole_slots.to_vec(),
        board_slots: board_slots.to_vec(),
    };
    check_bands(&bands).map_err(|e| format!("{name}: {e}"))?;
    // beside the installed models, not among them
    let cache_dir = Path::new(&default_models_dir()).with_file_name("card-models");
    let path = card_model_path(cards, &cache_dir, name)?;
    let model = CardDetector::load(&path, Device::default()).map_err(|e| format!("{name}: {e}"))?;
    Ok(CardsEngine::Neural {
        bands,
        model: Box::new(model),
        corroboration,
    })
}

/// a card read as its `cards.<slot>` entry
fn card_json(card: &RecognizedCard) -> Value {
    json!({
        "rank": card.rank,
        "suit": card.suit,
        "code": card.code(),
        "rank_confidence": card.rank_confidence,
        "suit_confidence": card.suit_confidence,
    })
}

/// The `cards.<slot>` entry under corroboration: the detector's card if the template confirms it,
/// otherwise unread. `off_colour` says the pip on screen is not of the detector's suit colour, which
/// rejects the card too: under the rank gate nothing else checks the suit. The template's own card is never emitted. A slot that either reader saw
/// something in is marked `abstained`, so that it is not taken for an empty place.
fn corroborated_json(
    mode: Corroboration,
    neural: Option<&RecognizedCard>,
    template: &RecognizedCard,
    off_colour: bool,
) -> Value {
    let color = |card: &RecognizedCard| card.suit.as_deref().and_then(suit_color_of);
    let confirmed = neural.filter(|card| match mode {
        Corroboration::RankGate => {
            template.rank.is_some()
                && template.rank == card.rank
                && !off_colour
                && (template.suit.is_none() || color(template) == color(card))
        }
        Corroboration::FullAgree => template.code().is_some() && template.code() == card.code(),
        Corroboration::Off => true,
    });
    if let Some(card) = confirmed {
        return card_json(card);
    }
    let mut unread = card_json(&RecognizedCard {
        rank: None,
        suit: None,
        ..template.clone()
    });
    if neural.is_some() || template.rank.is_some() || template.suit.is_some() {
        unread["abstained"] = json!(true);
    }
    unread
}

/// A card is in one place only: where `slots` hold the same code, unread all but the best. A
/// neural read beats a template fallback whatever their scores (they are on different scales, and
/// the fallback never overrules); within one reader the more confident wins, and a tie drops both.
#[cfg(any(feature = "neural-reader", test))]
fn unread_duplicate_cards(doc: &mut Value, slots: &[String], neural: &[String]) {
    let reads: Vec<(&String, String, (bool, f64))> = slots
        .iter()
        .filter_map(|slot| {
            let card = doc.get("cards")?.get(slot)?;
            let code = card.get("code")?.as_str()?.to_string();
            let conf = |key: &str| card.get(key).and_then(Value::as_f64).unwrap_or(0.0);
            let sure = conf("rank_confidence").min(conf("suit_confidence"));
            Some((slot, code, (neural.contains(slot), sure)))
        })
        .collect();
    let beaten: Vec<&String> = reads
        .iter()
        .filter(|(slot, code, sure)| {
            reads
                .iter()
                .any(|other| other.0 != *slot && other.1 == *code && other.2 >= *sure)
        })
        .map(|read| read.0)
        .collect();
    for slot in beaten {
        unread_card(doc, slot);
    }
}

/// The most frames `cards.stability` may ask for: more would hold a card back for seconds.
const MAX_STABILITY: u64 = 10;

/// `cards.stability`: how many frames running a card slot must read the same card. A detector can
/// be sure of a wrong card on a frame caught mid-flip, which this holds back.
fn parse_stability(
    cards: &serde_json::Map<String, Value>,
    neural: bool,
    name: &str,
) -> Result<u32, String> {
    let bad = || {
        format!("{name}: cards.stability must be `off` or a whole number from 1 to {MAX_STABILITY}")
    };
    match cards.get("stability") {
        None => Ok(if neural { 2 } else { 1 }),
        Some(Value::String(s)) if s == "off" => Ok(1),
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=MAX_STABILITY).contains(n))
            .map(|n| n as u32)
            .ok_or_else(bad),
    }
}

/// The card each slot read on the last frame, and on how many frames running. A slot that read no
/// card has no entry.
#[derive(Debug, Default)]
pub(crate) struct CardHistory(HashMap<String, (String, u32)>);

impl CardHistory {
    /// Take in one frame's card slots, and unread those that have not read the same card on the
    /// last `frames` frames. It only ever takes a card away, and does nothing at all for one frame.
    fn hold_unstable(&mut self, doc: &mut Value, frames: u32) {
        // `off`: not even a partial read, which has no code to count, is touched
        if frames <= 1 {
            return;
        }
        let mut last = std::mem::take(&mut self.0);
        let mut held = Vec::new();
        for (slot, card) in doc
            .get("cards")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            let code = card.get("code").and_then(Value::as_str);
            let run = code.map_or(0, |code| match last.remove(slot) {
                Some((prev, run)) if prev == code => run.saturating_add(1),
                _ => 1,
            });
            if let Some(code) = code {
                self.0.insert(slot.clone(), (code.to_string(), run));
            }
            // a partial read is held too; a slot that shows nothing stays an empty place
            let seen = ["rank", "suit"]
                .iter()
                .any(|key| card.get(key).is_some_and(|v| !v.is_null()));
            if seen && run < frames {
                held.push(slot.clone());
            }
        }
        for slot in held {
            unread_card(doc, &slot);
        }
    }
}

/// Take back `slot`'s card: something is there, but it did not read.
fn unread_card(doc: &mut Value, slot: &str) {
    for key in ["rank", "suit", "code"] {
        doc["cards"][slot][key] = Value::Null;
    }
    doc["cards"][slot]["abstained"] = json!(true);
}

/// The gui-free part of the desktop transport. It holds the recognizers, the named screen
/// slots and the semantic-shaping config, and turns a captured frame into the state doc
/// (regions + cards + numbers + players/hole/board). It owns no screen handle, so it runs
/// against a frame loaded from disk (the offline accuracy gate) and can be built headless in
/// tests. Template matching and the button-seat puck stay on `DesktopTransport` because they
/// are matched against the live screen, not a frame.
pub struct StateReader {
    regions: HashMap<String, RegionInfo>,
    card_recognizer: Option<CardRecognizer>,
    card_slots: Vec<(String, RegionInfo)>,
    cards_engine: CardsEngine,
    /// how numbers are read: template (default, unchanged) or the feature-gated neural reader
    numbers_engine: NumbersEngine,
    number_reader: Option<DigitReader>,
    /// number slots, each with the preprocessing style selecting which reader reads it. A
    /// `WhiteItalic` slot (the pot) reads through `italic_number_reader`; all others through
    /// `number_reader`.
    number_slots: Vec<(String, RegionInfo, NumStyle)>,
    /// reader for `WhiteItalic` number slots (italic pot digits). `None` ⇒ no `italic_digits_dir`
    /// configured, so any `WhiteItalic` slot reads null (a safe reject).
    italic_number_reader: Option<DigitReader>,
    /// reader for `WhiteUpright` number slots (upright white bet pills). Differs from
    /// `italic_number_reader` only in its (upright) template set; it shares `italic_prep` for the
    /// white-isolation. `None` ⇒ no `upright_white_digits_dir`, so any `WhiteUpright` slot reads null.
    upright_number_reader: Option<DigitReader>,
    /// white-isolation preprocessing shared by the `WhiteItalic` and `WhiteUpright` paths.
    italic_prep: ItalicPrep,
    /// per-seat number slots assembled into the `players` array (empty ⇒ no `players` key)
    seats: Vec<SeatCfg>,
    /// card slots emitted as the `hole` code array (empty ⇒ no `hole` key)
    hole_slots: Vec<String>,
    /// card slots emitted as the `board` code array (empty ⇒ no `board` key)
    board_slots: Vec<String>,
    /// card slots that read as HERO hole cards — the suit comes from the clean top-corner pip via
    /// [`CardRecognizer::recognize_color_hero`], not the board/centre pip. Empty ⇒ every card slot
    /// reads the board way (unchanged behaviour for specs without `cards.hero_slots`).
    hero_card_slots: std::collections::HashSet<String>,
    /// how many frames running a card slot must read the same before the card is emitted
    stability: u32,
    /// optional frame-based UI matching for the `button`/`to_act`/`finished` keys. Produced off the
    /// SAME static frame as cards/numbers (so the offline gate grades them), unlike the live
    /// rustautogui template search. `None` ⇒ no UI section ⇒ those keys are never emitted.
    ui: Option<UiConfig>,
}

/// How a transport runs, and which op tiers it may perform:
/// - `Live`: every op.
/// - `DryRun`: reads + navigation (`scroll`) only — the selection dry-run, which scans the lobby
///   but commits nothing.
/// - `Observe`: reads only (navigation and commits suppressed) — paper-trading, unchanged.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RunMode {
    Live,
    DryRun,
    Observe,
}

/// op tiers, by how much they touch the desktop.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OpTier {
    /// never changes the desktop: `state`, `find`, `capture`, `list`
    Read,
    /// moves the view to read more, but commits nothing: `scroll`
    Navigate,
    /// commits a real action: `click`, `type`, and anything added later
    Commit,
}

/// classify an op. FAIL-CLOSED: only the known read and navigate ops are named; everything else
/// (click, type, drag, buy-in, and any op added later) is a `Commit`, so a new op can never be
/// silently performed in a restricted mode.
fn op_tier(op: &str) -> OpTier {
    match op {
        "state" | "find" | "capture" | "list" => OpTier::Read,
        "scroll" => OpTier::Navigate,
        _ => OpTier::Commit,
    }
}

/// whether an op of `tier` may run in `mode`.
fn allowed(tier: OpTier, mode: RunMode) -> bool {
    match mode {
        RunMode::Live => true,
        RunMode::DryRun => matches!(tier, OpTier::Read | OpTier::Navigate),
        RunMode::Observe => matches!(tier, OpTier::Read),
    }
}

/// A connector that pins itself to reads only (`observe_only: true`) is forced to Observe no matter
/// which mode is requested, so a mis-set `--observe off` can never make it commit a click/act. This is
/// the fail-closed enforcement behind the spec's observe-only note; drop it once the act path binds
/// each decision to its hand id / action count and refuses a stale click.
fn effective_mode(observe_only: bool, requested: RunMode) -> RunMode {
    if observe_only {
        RunMode::Observe
    } else {
        requested
    }
}

/// Read the `observe_only` safety flag, failing CLOSED. Absent or `false` → not pinned; `true` →
/// pinned; any malformed value (a string like `"yes"`, a number) → pinned, never silently ignored.
/// `load_connector` rejects a malformed value outright so a user gets a clear error; this keeps the
/// transport safe even when built directly from a spec that skipped that check — the read-only
/// capture example, or the dry-run path.
pub(super) fn observe_only_flag(raw: &Value) -> bool {
    match raw.get("observe_only") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => true,
    }
}

/// the result a suppressed op returns in observe mode: a marker plus what it would have done.
fn simulated_response(op: &str, route: &Value) -> Value {
    json!({"simulated": true, "would": {"op": op, "route": route.clone()}})
}

impl DesktopTransport {
    /// build in the mode derived from `observe` (Observe when true, else Live).
    pub fn new(spec: &ConnectorSpec, observe: bool) -> Result<DesktopTransport, String> {
        Self::build(
            spec,
            if observe {
                RunMode::Observe
            } else {
                RunMode::Live
            },
        )
    }

    /// build in an explicit run mode (e.g. `DryRun` for the selection dry-run).
    pub fn new_with_mode(spec: &ConnectorSpec, mode: RunMode) -> Result<DesktopTransport, String> {
        Self::build(spec, mode)
    }

    fn build(spec: &ConnectorSpec, mode: RunMode) -> Result<DesktopTransport, String> {
        // Fail-closed: a spec marked `observe_only` can never commit, whatever mode was requested.
        let mode = effective_mode(observe_only_flag(&spec.raw), mode);
        let tr = super::json_util::at(&spec.raw, "transport")?;
        let tr = tr
            .as_object()
            .ok_or_else(|| format!("{}: desktop transport must be an object", spec.name))?;
        // where the state doc comes from (template reader vs VLM sidecar). Parsed BEFORE the backend
        // is built so a `source: vlm` spec on a non-vlm-reader build refuses to load immediately,
        // regardless of whether a display/backend is even available.
        let reader_source = parse_reader_source(tr, &spec.name)?;
        // optional OPERATE config: the `act` op's click targets, the hero seat id (for the
        // verify-after-act check), the raise-confirm chip tolerance, and how targets are found
        // (geometry or the VLM grounder). Parsed BEFORE the backend too, so a `control.source: vlm`
        // on a non-vlm-reader build, or a non-loopback endpoint, is refused immediately (money-safety
        // + headless-consistent with the reader source).
        let (control, hero, verify_tol, control_source) = parse_control(tr, &spec.name)?;
        // before a template is loaded or a host connected to
        check_transport_paths(&Value::Object(tr.clone()))
            .map_err(|e| format!("{}: {e}", spec.name))?;

        // choose the backend: `type: vnc` captures/injects over RFB from outside the guest
        // (ScreenShield-immune, behind the optional `vnc` cargo feature); anything else is the
        // default in-guest rustautogui backend.
        let mut backend: Box<dyn GuiBackend> =
            match tr.get("type").and_then(Value::as_str).unwrap_or("desktop") {
                "vnc" => build_vnc_backend(tr, &spec.name)?,
                _ => {
                    Box::new(RustAutoGuiBackend::new().map_err(|e| format!("{}: {e}", spec.name))?)
                }
            };

        let mut templates = HashMap::new();
        if let Some(tmpls) = tr.get("templates").and_then(Value::as_object) {
            for (name, t) in tmpls.iter() {
                let name = name.clone();
                let t = t
                    .as_object()
                    .ok_or_else(|| format!("{}: template {name} must be an object", spec.name))?;
                let file = t
                    .get("file")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .ok_or_else(|| format!("{}: template {name} has no file", spec.name))?;
                let alias = t
                    .get("alias")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .unwrap_or_else(|| name.clone());
                let mode = match t.get("match_mode").and_then(Value::as_str) {
                    Some("Segmented") => MatchMode::Segmented,
                    Some("FFT") => MatchMode::FFT,
                    Some(other) => {
                        return Err(format!("{}: unknown match_mode {}", spec.name, other))
                    }
                    None => MatchMode::Segmented,
                };
                let precision = t.get("precision").and_then(Value::as_f64).unwrap_or(0.9);
                let region = t.get("region").and_then(|r| {
                    let a = r.as_array()?;
                    if a.len() != 4 {
                        return None;
                    }
                    Some((
                        get_int(&a[0]).ok()? as u32,
                        get_int(&a[1]).ok()? as u32,
                        get_int(&a[2]).ok()? as u32,
                        get_int(&a[3]).ok()? as u32,
                    ))
                });
                let info = TemplateInfo {
                    region,
                    match_mode: mode,
                    precision,
                    alias,
                };
                backend
                    .prepare_template(&info.alias, &file, info.region, info.match_mode)
                    .map_err(|e| format!("{}: template {name}: {e}", spec.name))?;
                templates.insert(name, info);
            }
        }

        let mut actions = HashMap::new();
        if let Some(acts) = tr.get("actions").and_then(Value::as_object) {
            for (name, a) in acts.iter() {
                let name = name.clone();
                let a = a
                    .as_object()
                    .ok_or_else(|| format!("{}: action {name} must be an object", spec.name))?;
                if let Some(template) = a.get("template").and_then(Value::as_str) {
                    let button = match a.get("button").and_then(Value::as_str) {
                        Some("left") => MouseButton::Left,
                        Some("right") => MouseButton::Right,
                        Some("middle") => MouseButton::Middle,
                        Some(other) => {
                            return Err(format!("{}: unknown button {}", spec.name, other))
                        }
                        None => MouseButton::Left,
                    };
                    actions.insert(
                        name,
                        ActionInfo::Click {
                            template: template.to_string(),
                            button,
                        },
                    );
                } else if let Some(text) = a.get("type").and_then(Value::as_str) {
                    actions.insert(
                        name,
                        ActionInfo::Type {
                            text: text.to_string(),
                        },
                    );
                } else {
                    return Err(format!(
                        "{}: action {name} needs a template or type",
                        spec.name
                    ));
                }
            }
        }

        // optional lobby rows for the `list` op (selection scan): a static game label plus
        // number cells (buy-in / field) read by the number reader.
        let mut lobby_rows = Vec::new();
        if let Some(lob) = tr.get("lobby").and_then(Value::as_object) {
            if let Some(rows) = lob.get("rows").and_then(Value::as_array) {
                for (i, row) in rows.iter().enumerate() {
                    let o = row.as_object().ok_or_else(|| {
                        format!("{}: lobby.rows[{i}] must be an object", spec.name)
                    })?;
                    let name = o
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let reg = |key: &str| -> Result<Option<RegionInfo>, String> {
                        match o.get(key) {
                            None => Ok(None),
                            Some(v) => {
                                let a = v.as_array().ok_or_else(|| {
                                    format!(
                                        "{}: lobby.rows[{i}].{key} must be [x,y,w,h]",
                                        spec.name
                                    )
                                })?;
                                if a.len() != 4 {
                                    return Err(format!(
                                        "{}: lobby.rows[{i}].{key} must have 4 values",
                                        spec.name
                                    ));
                                }
                                Ok(Some(RegionInfo {
                                    x: get_int(&a[0])? as u32,
                                    y: get_int(&a[1])? as u32,
                                    w: get_int(&a[2])? as u32,
                                    h: get_int(&a[3])? as u32,
                                }))
                            }
                        }
                    };
                    lobby_rows.push(LobbyRowCfg {
                        name,
                        buyin: reg("buyin")?,
                        field: reg("field")?,
                    });
                }
            }
        }

        // the gui-free reader (regions + recognizers + seats/hole/board groups)
        let reader = StateReader::from_transport(tr, &spec.name)?;
        // money-safety (finding-1): a `reader.source: vlm` connector must be able to cross-check a VLM
        // money read — template MONEY slots (not merely card/UI config) or a `table_chips` total —
        // else refuse to load.
        #[cfg(feature = "vlm-reader")]
        if let ReaderSource::Vlm { table_chips, .. } = &reader_source {
            vlm_reader_corroboration_ok(&spec.name, reader.has_money_slots(), *table_chips)?;
        }

        // optional dealer-puck template -> button seat (matched against the live screen, so it
        // stays on the transport rather than the gui-free reader).
        let button_puck = tr
            .get("button_puck")
            .and_then(Value::as_str)
            .map(str::to_string);
        let mut seat_anchors: Vec<(String, (i64, i64))> = Vec::new();
        if let Some(o) = tr.get("seat_anchors").and_then(Value::as_object) {
            for (id, v) in o {
                let a = v
                    .as_array()
                    .ok_or_else(|| format!("{}: seat_anchors.{id} must be [x,y]", spec.name))?;
                if a.len() != 2 {
                    return Err(format!(
                        "{}: seat_anchors.{id} must have 2 values",
                        spec.name
                    ));
                }
                seat_anchors.push((id.clone(), (get_int(&a[0])? as i64, get_int(&a[1])? as i64)));
            }
        }
        let button_max_dist = tr
            .get("button_max_dist")
            .and_then(Value::as_i64)
            .unwrap_or(120);

        // optional action-log synthesizer: enabled by a `transport.tracker` section. An optional
        // `chip_tol` overrides the reconciliation gate's default tolerance. Absent ⇒ no tracker ⇒
        // the state doc stays M1-identical.
        let tracker = match tr.get("tracker") {
            None => None,
            Some(t) => {
                let base = match t.get("chip_tol") {
                    None => HandTracker::default(),
                    // validate the tolerance at LOAD: a non-finite or negative chip_tol would defeat
                    // the reconciliation comparisons (NaN compares false ⇒ nothing ever Fails) — reject.
                    Some(v) => {
                        let tol = v
                            .as_f64()
                            .filter(|x| x.is_finite() && *x >= 0.0)
                            .ok_or_else(|| {
                                format!(
                                    "transport.tracker.chip_tol must be a finite, non-negative number, got {v}"
                                )
                            })?;
                        HandTracker::with_chip_tol(tol)
                    }
                };
                // optional: derive the blinds from the clean-start bet pattern when the client never
                // displays them (e.g. ACR spins). Off by default — fail-closed to a blind read.
                let derive = match t.get("derive_blinds_from_bets") {
                    None => false,
                    Some(v) => v.as_bool().ok_or_else(|| {
                        format!(
                            "transport.tracker.derive_blinds_from_bets must be a boolean, got {v}"
                        )
                    })?,
                };
                Some(base.derive_blinds_from_bets(derive))
            }
        };

        Ok(DesktopTransport {
            backend,
            templates,
            actions,
            reader,
            reader_source,
            card_history: CardHistory::default(),
            button_puck,
            seat_anchors,
            button_max_dist,
            mode,
            lobby_rows,
            control,
            control_source,
            hero,
            verify_tol,
            tracker,
        })
    }

    /// capture the whole screen and return it as a colour frame (delegated to the backend).
    fn capture_rgb(&mut self) -> Result<RgbImage, String> {
        self.backend.capture_rgb()
    }

    /// find a stored template on screen, return the best match location
    fn find_template(&mut self, name: &str) -> Result<Option<(u32, u32, f32)>, String> {
        let info = self
            .templates
            .get(name)
            .ok_or_else(|| format!("no template {name}"))?;
        let precision = info.precision as f32;
        let alias = info.alias.clone();
        self.backend
            .find_template(precision, &alias)
            .map_err(|e| format!("template search for {name} failed: {e}"))
    }

    /// click at the best match of a template
    fn click_template(&mut self, name: &str, button: MouseButton) -> Result<(), String> {
        let (x, y, _) = self
            .find_template(name)?
            .ok_or_else(|| format!("template {name} not found on screen"))?;
        self.backend.click_at(x, y, button)
    }

    /// perform a named action from the connector's `actions` map
    fn do_action(&mut self, name: &str) -> Result<(), String> {
        let action = self
            .actions
            .get(name)
            .ok_or_else(|| format!("no action {name}"))?
            .clone();
        match action {
            ActionInfo::Click { template, button } => self.click_template(&template, button),
            ActionInfo::Type { text } => self.backend.type_text(&text),
        }
    }

    /// read all configured regions and templates, build a JSON document for the session
    fn read_state(&mut self) -> Result<Value, String> {
        // put back only after a read: frames either side of a failed capture are not consecutive
        let mut history = std::mem::take(&mut self.card_history);
        // frame-driven part. With `reader.source: vlm` the whole frame is read through the sidecar
        // (fail-closed: any sidecar error is an Err that aborts the state op, never a template read).
        // Otherwise the gui-free reader does regions + cards + numbers + shaping; one capture serves
        // it, and a spec with no card/number slots needs no frame (templates only).
        let mut doc = match self.try_vlm_read()? {
            Some(d) => d,
            None => {
                if self.reader.needs_frame() {
                    let frame = self.capture_rgb()?;
                    self.reader.read_next_from_rgb(&frame, &mut history)
                } else {
                    let mut d = json!({});
                    self.reader.read_regions_into(&mut d);
                    d
                }
            }
        };
        self.card_history = history;
        // template matching runs against the live screen (rustautogui), so it stays here.
        // clone template names so we can borrow self mutably for find_template
        let names: Vec<String> = self.templates.keys().cloned().collect();
        for name in &names {
            match self.find_template(name)? {
                Some((x, y, conf)) => {
                    doc["templates"][name] = json!({
                        "found": true,
                        "x": x,
                        "y": y,
                        "confidence": conf,
                    });
                }
                None => {
                    doc["templates"][name] = json!({"found": false});
                }
            }
        }
        // button seat from the dealer-puck template position (needs templates → transport-side)
        if let Some(puck) = &self.button_puck {
            if let Some(seat) = button_seat(
                &doc["templates"],
                puck,
                &self.seat_anchors,
                self.button_max_dist,
            ) {
                doc["button"] = json!(seat);
            }
        }
        // action-log synthesis (M2): parse the shaped doc, advance the tracker, and write the
        // synthesized hand/actions/pre-blind stacks back ADDITIVELY. Only when a tracker is
        // configured — otherwise the doc is byte-identical to M1.
        if let Some(tracker) = self.tracker.as_mut() {
            emit_tracker(&mut doc, tracker);
        }
        Ok(doc)
    }

    /// When `reader.source` is the VLM sidecar, capture the frame and read the whole state doc
    /// through it; return `Some(doc)`. Otherwise `None`, so `read_state` runs the template reader.
    /// Any sidecar failure is an `Err` (the `state` op fails closed — never a silent template read).
    fn try_vlm_read(&mut self) -> Result<Option<Value>, String> {
        #[cfg(feature = "vlm-reader")]
        if matches!(self.reader_source, ReaderSource::Vlm { .. }) {
            return self.vlm_read_doc().map(Some);
        }
        Ok(None)
    }

    /// Capture one colour frame, read the whole state through the VLM sidecar, and gate the result
    /// against the deterministic template reader on the SAME frame (money + card corroboration +
    /// money-conservation). Returns the sidecar's M1 doc only when the gate passes; a disagreement
    /// or a conservation violation is an `Err` → the `state` op abstains, never a guessed read.
    #[cfg(feature = "vlm-reader")]
    fn vlm_read_doc(&mut self) -> Result<Value, String> {
        let (endpoint, calibration, timeout, token, money_tol, table_chips) = match &self
            .reader_source
        {
            ReaderSource::Vlm {
                endpoint,
                calibration,
                timeout,
                token,
                money_tol,
                table_chips,
            } => (
                endpoint.clone(),
                calibration.clone(),
                *timeout,
                token.clone(),
                *money_tol,
                *table_chips,
            ),
            ReaderSource::Template => return Err("vlm_read_doc called without a vlm source".into()),
        };
        let frame = self.capture_rgb()?;
        // The sidecar reads the frame from disk (same-machine contract). A per-call temp PNG is
        // removed when `tmp` drops, after the blocking POST has returned.
        let tmp = tempfile::Builder::new()
            .prefix("kestrel-vlm-")
            .suffix(".png")
            .tempfile()
            .map_err(|e| format!("vlm: temp frame: {e}"))?;
        frame
            .save(tmp.path())
            .map_err(|e| format!("vlm: save frame: {e}"))?;
        let vlm_doc = desktop_vlm::read_doc(
            &endpoint,
            &tmp.path().to_string_lossy(),
            &calibration,
            timeout,
            token.as_deref(),
        )?;
        // Corroboration gate. When the connector has template frame config, read the SAME frame with
        // the template reader and require money + cards to agree. Use `read_from_rgb` (NOT
        // `read_next_from_rgb` with a fresh history): a fresh history makes every card run=1, so with
        // `stability >= 2` the stability hold would unread every card slot and card corroboration
        // would silently pass on nothing. `read_from_rgb` reads the single frame with no stability
        // hold, so the template's cards are actually present to veto a VLM misread.
        //
        // The conservation sub-gate (inside `corroborate_vlm`, keyed on `table_chips`) runs REGARDLESS
        // of a template — it checks the VLM doc alone. A `vlm` reader with neither template config nor
        // `table_chips` is refused at load (`vlm_reader_corroboration_ok`), so this never runs a money
        // read with nothing to cross-check.
        let template_doc = if self.reader.needs_frame() {
            Some(self.reader.read_from_rgb(&frame))
        } else {
            None
        };
        corroborate_vlm(&vlm_doc, template_doc.as_ref(), money_tol, table_chips)?;
        // state-drift guard (security review): `to_act`/`finished` drive the act gate but are not the
        // money/card values corroborated above. Where the template read these deterministic UI signals
        // on the same frame, let them WIN over the VLM's self-report in the returned doc, so
        // `can_act_now` / `vlm_turn_ok` gate on the template's authoritative turn state. (A direct
        // contradiction already abstained in `corroborate_vlm`; this handles the template-read /
        // VLM-silent case.)
        let mut vlm_doc = vlm_doc;
        if let Some(t) = template_doc.as_ref() {
            for key in ["to_act", "finished"] {
                if let Some(b) = t.get(key).and_then(Value::as_bool) {
                    vlm_doc[key] = Value::Bool(b);
                }
            }
        }
        Ok(vlm_doc)
    }

    /// read the configured lobby rows for the selection scan. Returns
    /// `{rows:[{name, buyin, field}]}`; a cell reads `null` when the slot is unconfigured, out of
    /// frame, or an unreliable number (money-safe — a wrong number is never emitted). Rows come
    /// from the transport's optional `lobby.rows`.
    /// Capture one screen frame (colour). Public for the capture harness, which saves the frame
    /// and reads it through [`DesktopTransport::reader`] so the saved PNG and the read doc match.
    /// Colour is preserved so the saved fixture carries the suit-pip colour the reader needs.
    pub fn capture_frame(&mut self) -> Result<RgbImage, String> {
        self.capture_rgb()
    }

    /// The gui-free reader, so a captured frame can be turned into the state doc off the gui.
    pub fn reader(&self) -> &StateReader {
        &self.reader
    }

    fn read_lobby(&mut self) -> Result<Value, String> {
        if self.lobby_rows.is_empty() {
            return Ok(json!({"rows": []}));
        }
        if self.reader.number_reader.is_none() {
            return Err("lobby list needs a number reader".into());
        }
        let frame = self.backend.capture_gray()?;
        let reader = self.reader.number_reader.as_ref().unwrap();
        let read_cell = |slot: &Option<RegionInfo>| -> Value {
            match slot {
                None => Value::Null,
                Some(s) => {
                    if s.x + s.w > frame.width() || s.y + s.h > frame.height() {
                        return Value::Null;
                    }
                    let crop = imageops::crop_imm(&frame, s.x, s.y, s.w, s.h).to_image();
                    let r = reader.read(&crop);
                    if r.reliable {
                        json!(r.value)
                    } else {
                        Value::Null
                    }
                }
            }
        };
        let rows: Vec<Value> = self
            .lobby_rows
            .iter()
            .map(|row| {
                json!({
                    "name": row.name,
                    "buyin": read_cell(&row.buyin),
                    "field": read_cell(&row.field),
                })
            })
            .collect();
        Ok(json!({"rows": rows}))
    }

    /// run a planned action sequence against the backend, in order (clicks and typing).
    fn exec_actions(&mut self, actions: &[PlannedAction]) -> Result<(), String> {
        for a in actions {
            match a {
                PlannedAction::Click { x, y, button } => self.backend.click_at(*x, *y, *button)?,
                PlannedAction::Type { text } => self.backend.type_text(text)?,
            }
        }
        Ok(())
    }

    /// OPERATE a poker move (the `act` op). Reads the table, translates the move into clicks /
    /// typing on the `control` targets, then RE-READS and confirms the table advanced as the move
    /// intended. Money-safe: a size that cannot be typed cleanly, a move with no target, or an
    /// after-read that cannot confirm the move landed is an ERROR — never a silent success. The
    /// route carries `{move: fold|check|call|raise, size: N}`, rendered with `vars` first so a full
    /// connector can template `move: "${action}"` / `size: "${num:amount}"`.
    fn do_act(&mut self, route: &Value, vars: &Vars) -> Result<Value, String> {
        let targets = self.control.clone().ok_or(
            "this connector has no `control` section — it can read a table but not act on it",
        )?;
        let route = render(route, vars)?;
        let mv = parse_move(&route)?;

        // re-read the table now, so the move is planned and confirmed against a fresh frame.
        let before = self.read_state()?;
        // fail-closed (security review #2/#3): with the action-log synthesizer active, act ONLY on a
        // POSITIVELY reconciled frame of a hand in play (NewHand/Reconciled) — never on an
        // Inconclusive (felt reads incomplete), Failed (contradicted the felt) or NoHand frame, and
        // never merely because the emitted hand id is non-null. Refuse BEFORE planning any GUI action.
        //
        // TOCTOU binding: also refuse when the fresh frame is no longer the hand id + action count
        // the DECISION was computed on (a new hand dealt, or another seat acted in the gap). The
        // session stamps the decided markers into `vars` at the decision point; here they are
        // compared against the tracker after the fresh re-read. Inert when the session supplies no
        // markers (older/other codecs); fails closed when they are present but the hand is unknown.
        if let Some(tracker) = self.tracker.as_ref() {
            let outcome = tracker.last_outcome();
            if !act_outcome_ok(outcome) {
                return Err(format!(
                    "refusing to act: this frame is not a positively reconciled hand in play ({outcome:?})"
                ));
            }
            act_binding_check(
                vars.get("decided_hand").map(String::as_str),
                vars.get("decided_actions").map(String::as_str),
                vars.get("decided_board").map(String::as_str),
                tracker.hand_id().as_deref(),
                tracker.actions().len(),
                arr_len(&before, "board"),
            )?;
        }
        can_act_now(&before)?;

        // `control.source: vlm`: locate the target on the live frame with the grounder and click
        // there (the geometry targets, if any, are the per-target fallback), then verify-after-act.
        // The shared pre-flight above (tracker/binding/can_act) still gated this path.
        #[cfg(feature = "vlm-reader")]
        if matches!(self.control_source, ControlSource::Vlm { .. }) {
            return self.do_act_vlm(&mv, &before, &targets);
        }

        // plan: a raise formats + validates the size against the hero's stack BEFORE any click, so
        // a bad size fails the whole op rather than half-typing the bet field.
        let bet_text = match mv {
            Move::RaiseTo(size) => {
                // a raise-TO is sized against the all-in street total (chips in front + stack
                // behind). Both must be read — refuse to type a bet we cannot size (security #1).
                let current_bet = hero_num(&before, &self.hero, "bet").ok_or(
                    "raise needs the hero's current bet to size against, which did not read",
                )?;
                let stack_behind = hero_num(&before, &self.hero, "stack").ok_or(
                    "raise needs the hero's live stack to size against, which did not read",
                )?;
                Some(format_bet_size(size, current_bet, stack_behind)?)
            }
            _ => None,
        };
        let actions = plan_actions(&mv, &targets, bet_text.as_deref())?;
        let label = move_label(&mv, bet_text.as_deref());

        // commit the clicks/typing, then confirm.
        self.exec_actions(&actions)?;
        let after = self.read_state()?;
        match verify_advanced(&before, &after, &mv, &self.hero, self.verify_tol) {
            VerifyOutcome::Advanced => {
                Ok(json!({"ok": true, "verified": true, "move": label, "after": after}))
            }
            VerifyOutcome::NotAdvanced(why) => {
                Err(format!("act `{label}` dispatched but NOT verified: {why}"))
            }
        }
    }

    /// OPERATE a move in `control.source: vlm` mode: ground the target on the live frame, click it
    /// (or the geometry fallback, or abstain), then verify-after-act with [`verify_vlm_act`]. A
    /// raise maps its size to the nearest bet-size preset ([`nearest_preset`]) and grounds that
    /// button — no bet-field typing. `before` is the fresh pre-act read the caller already gated.
    #[cfg(feature = "vlm-reader")]
    fn do_act_vlm(
        &mut self,
        mv: &Move,
        before: &Value,
        targets: &ControlTargets,
    ) -> Result<Value, String> {
        let (endpoint, timeout, token) = match &self.control_source {
            ControlSource::Vlm {
                endpoint,
                timeout,
                token,
            } => (endpoint.clone(), *timeout, token.clone()),
            ControlSource::Geometry => {
                return Err("do_act_vlm called without a vlm control source".into())
            }
        };

        // fail-closed turn gate: only ground+click on a frame that POSITIVELY shows hero's turn
        // (the deterministic template `to_act` when merged in, else the VLM's own). `can_act_now` in
        // the caller only blocks a positively-false flag; this blocks a null/absent one too.
        vlm_turn_ok(before)?;

        // the target phrase to ground, its geometry fallback, and a human label. A raise picks the
        // nearest preset from the pot + the hero's committable ceiling (stack + chips in front).
        let (target_phrase, fallback, label): (String, Option<&RegionInfo>, String) = match mv {
            Move::Fold => (
                "the Fold button".into(),
                targets.fold.as_ref(),
                "fold".into(),
            ),
            // distinct phrases per move (security review, ambiguous-action-target): Check (free) and
            // Call (commits chips) are different money outcomes, so they are grounded with their own
            // exact label and never a shared "Call or Check" phrase. NO geometry fallback either: the
            // Check and Call buttons occupy the same region (only one shows at a time), so a blind
            // fallback click on a grounding miss could hit the wrong one and commit chips — a miss
            // abstains (ground_to_action → Err), like RaiseTo. Fold keeps its fallback (unambiguous,
            // and folding commits nothing).
            Move::Check => ("the Check button".into(), None, "check".into()),
            Move::Call => ("the Call button".into(), None, "call".into()),
            Move::RaiseTo(size) => {
                // fail-closed: abstain if the sizing inputs did not read, rather than defaulting to a
                // Min-sized bet (the geometry path refuses here too).
                let preset = vlm_raise_preset(before, &self.hero, *size)?;
                // NO geometry fallback for a sized raise: `targets.raise` is the generic raise button
                // and does not encode the chosen preset, so a grounding miss clicking it would commit a
                // wrong-sized bet. Pass None → `ground_to_action` abstains if the preset button is not
                // grounded (security review: fail-open-fallback).
                (
                    preset.phrase().to_string(),
                    None,
                    format!("raise→{preset:?}"),
                )
            }
        };

        // ground on a fresh frame: save a per-call temp PNG (the sidecar reads it from disk), POST
        // to /ground. A transport/protocol failure is an Err (fail-closed); a null point → fall back
        // to geometry or abstain, decided by `ground_to_action`.
        let frame = self.capture_rgb()?;
        let tmp = tempfile::Builder::new()
            .prefix("kestrel-vlm-")
            .suffix(".png")
            .tempfile()
            .map_err(|e| format!("vlm: temp frame: {e}"))?;
        frame
            .save(tmp.path())
            .map_err(|e| format!("vlm: save frame: {e}"))?;
        let grounded = desktop_vlm::ground_point(
            &endpoint,
            &tmp.path().to_string_lossy(),
            &target_phrase,
            timeout,
            token.as_deref(),
        )?;
        // defensive frame-bounds clamp: the sidecar already rescales 0-1000 → pixels and clamps to the
        // frame, so this only guards against any future drift — a grounded click can never land
        // off-screen.
        let grounded = grounded.map(|[x, y]| {
            let w = frame.width().saturating_sub(1) as f64;
            let h = frame.height().saturating_sub(1) as f64;
            [x.clamp(0.0, w), y.clamp(0.0, h)]
        });
        let action = ground_to_action(grounded, fallback, &target_phrase)?;

        // TOCTOU guard: deterministically re-read the grounding frame and abstain if the table drifted
        // from the pre-act read (turn passed, hand finished, or street advanced) before we click.
        // Only when the connector has a template reader; a conservation-only connector relies on the
        // pre-act gates.
        if self.reader.needs_frame() {
            let reval = self.reader.read_from_rgb(&frame);
            frame_still_actionable(before, &reval)?;
        }

        self.exec_actions(&[action])?;
        let after = self.read_state()?;
        match verify_vlm_act(before, &after, mv, &self.hero) {
            VerifyOutcome::Advanced => Ok(json!({
                "ok": true,
                "verified": true,
                "move": label,
                "grounded": grounded.is_some(),
                "after": after,
            })),
            VerifyOutcome::NotAdvanced(why) => Err(format!(
                "vlm act `{label}` dispatched but NOT verified: {why}"
            )),
        }
    }
}

impl Transport for DesktopTransport {
    fn call(&mut self, route: &Value, vars: &Vars) -> Result<Value, CallError> {
        let op = value_str(route, "op", "state")?;
        // restricted modes never perform a disallowed op; report what it would have done instead.
        if !allowed(op_tier(&op), self.mode) {
            return Ok(simulated_response(&op, route));
        }
        match op.as_str() {
            "state" => self.read_state().map_err(CallError::Other),
            "act" => self.do_act(route, vars).map_err(CallError::Other),
            "find" => {
                let template = route
                    .get("template")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CallError::Other("route.find needs a template".into()))?;
                match self.find_template(template)? {
                    Some((x, y, conf)) => Ok(json!({
                        "found": true,
                        "x": x,
                        "y": y,
                        "confidence": conf,
                    })),
                    None => Ok(json!({"found": false})),
                }
            }
            "click" => {
                // either a named action or an inline template
                if let Some(action) = route.get("action").and_then(Value::as_str) {
                    self.do_action(action)
                        .map(|_| json!({"ok": true}))
                        .map_err(CallError::Other)?;
                } else {
                    let template = route
                        .get("template")
                        .and_then(Value::as_str)
                        .ok_or_else(|| CallError::Other("route.click needs a template".into()))?;
                    let button = match value_str(route, "button", "left")?.as_str() {
                        "right" => MouseButton::Right,
                        "middle" => MouseButton::Middle,
                        _ => MouseButton::Left,
                    };
                    self.click_template(template, button)
                        .map(|_| json!({"ok": true}))
                        .map_err(CallError::Other)?;
                }
                Ok(json!({"ok": true}))
            }
            "type" => {
                let text = route
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CallError::Other("route.type needs text".into()))?;
                self.backend
                    .type_text(text)
                    .map(|_| json!({"ok": true}))
                    .map_err(CallError::Other)
            }
            "capture" => {
                let region_name = route
                    .get("region")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CallError::Other("route.capture needs a region".into()))?;
                let _region = self
                    .reader
                    .regions
                    .get(region_name)
                    .ok_or_else(|| CallError::Other(format!("no region {region_name}")))?;
                // The backend writes into its own private, owner-only (0700) tempdir whose path is
                // non-predictable, not a fixed /tmp path a symlink could hijack or others read.
                self.backend
                    .save_debug_capture()
                    .map(|path_str| {
                        json!({
                            "region": region_name,
                            "saved": path_str,
                        })
                    })
                    .map_err(CallError::Other)
            }
            "scroll" => {
                let amount = route
                    .get("amount")
                    .and_then(Value::as_i64)
                    .unwrap_or(3)
                    .max(0) as u32;
                let dir = value_str(route, "dir", "down")?;
                let dir = match dir.as_str() {
                    "up" => ScrollDir::Up,
                    "down" => ScrollDir::Down,
                    "left" => ScrollDir::Left,
                    "right" => ScrollDir::Right,
                    other => {
                        return Err(CallError::Other(format!(
                            "scroll dir {other} not up/down/left/right"
                        )))
                    }
                };
                self.backend
                    .scroll(dir, amount)
                    .map(|_| json!({"ok": true}))
                    .map_err(CallError::Other)
            }
            "list" => self.read_lobby().map_err(CallError::Other),
            other => Err(CallError::Other(format!("unknown desktop op {other}"))),
        }
    }

    fn streaming(&self) -> bool {
        false
    }
}

impl StateReader {
    /// Parse the gui-free reader from a desktop `transport` object: regions, the card/number
    /// recognizers + their screen slots, and the semantic-shaping config (seats, hole/board
    /// groups). Owns no screen handle, so the offline accuracy gate builds one headless.
    pub fn from_transport(
        tr: &serde_json::Map<String, Value>,
        name: &str,
    ) -> Result<StateReader, String> {
        // before anything is opened: covers the card, digit and UI template folders
        check_transport_paths(&Value::Object(tr.clone())).map_err(|e| format!("{name}: {e}"))?;
        let mut regions = HashMap::new();
        if let Some(regs) = tr.get("regions").and_then(Value::as_object) {
            for (rname, r) in regs.iter() {
                let rname = rname.clone();
                let a = r
                    .as_array()
                    .ok_or_else(|| format!("{name}: region {rname} must be [x, y, w, h]"))?;
                if a.len() != 4 {
                    return Err(format!("{name}: region {rname} must have 4 values"));
                }
                regions.insert(
                    rname,
                    RegionInfo {
                        x: get_int(&a[0])? as u32,
                        y: get_int(&a[1])? as u32,
                        w: get_int(&a[2])? as u32,
                        h: get_int(&a[3])? as u32,
                    },
                );
            }
        }

        // optional card recognition: template dirs + named card slots on screen
        let mut card_recognizer = None;
        let mut card_slots = Vec::new();
        let mut hero_card_slots = std::collections::HashSet::new();
        let mut neural_bands = None;
        let mut corroboration = Corroboration::default();
        let mut stability = 1;
        // the card engine and model may come from the environment
        let cards_cfg = tr.get("cards").and_then(Value::as_object).map(|cards| {
            cards_with_env(cards, |key| {
                std::env::var_os(key).map(|v| v.to_string_lossy().into_owned())
            })
        });
        if let Some(cards) = cards_cfg.as_ref() {
            neural_bands = parse_neural_bands(cards, name)?;
            corroboration = parse_corroboration(cards, name)?;
            // a build without the neural engine reads with the templates, and defaults as they do
            let neural = cfg!(feature = "neural-reader") && neural_bands.is_some();
            stability = parse_stability(cards, neural, name)?;
            let ranks_dir = cards
                .get("ranks_dir")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{name}: cards.ranks_dir missing"))?;
            let suits_dir = cards
                .get("suits_dir")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{name}: cards.suits_dir missing"))?;
            let mut cfg = CardConfig::default();
            if let Some(v) = cards.get("rank_floor").and_then(Value::as_f64) {
                cfg.rank_floor = v;
            }
            if let Some(v) = cards.get("rank_threshold").and_then(Value::as_f64) {
                cfg.rank_threshold = v;
            }
            if let Some(v) = cards.get("suit_threshold").and_then(Value::as_f64) {
                cfg.suit_threshold = v;
            }
            cfg.profile = super::card_vision::SuitProfile::from_str_opt(
                cards.get("profile").and_then(Value::as_str),
            );
            let mut rec = CardRecognizer::load(
                std::path::Path::new(ranks_dir),
                std::path::Path::new(suits_dir),
                cfg,
            )
            .map_err(|e| format!("{name}: {e}"))?;
            // optional HERO suit template set (top-corner pip) + the slots that read with it.
            if let Some(hdir) = cards.get("hero_suits_dir").and_then(Value::as_str) {
                rec.load_hero_suits(std::path::Path::new(hdir))
                    .map_err(|e| format!("{name}: {e}"))?;
            }
            if let Some(hs) = cards.get("hero_slots").and_then(Value::as_array) {
                for v in hs {
                    if let Some(s) = v.as_str() {
                        hero_card_slots.insert(s.to_string());
                    }
                }
            }
            card_recognizer = Some(rec);
            if let Some(slots) = cards.get("slots").and_then(Value::as_object) {
                for (sname, r) in slots.iter() {
                    let a = r
                        .as_array()
                        .ok_or_else(|| format!("{name}: card slot {sname} must be [x, y, w, h]"))?;
                    if a.len() != 4 {
                        return Err(format!("{name}: card slot {sname} must have 4 values"));
                    }
                    card_slots.push((
                        sname.clone(),
                        RegionInfo {
                            x: get_int(&a[0])? as u32,
                            y: get_int(&a[1])? as u32,
                            w: get_int(&a[2])? as u32,
                            h: get_int(&a[3])? as u32,
                        },
                    ));
                }
                card_slots.sort_by(|a, b| a.0.cmp(&b.0));
            }
        }

        // optional number recognition: a digit template dir + named number slots (stacks/pot/bets).
        // A slot is `[x,y,w,h]` (the default `bright` style), or `{rect: [x,y,w,h], style: ...}` to
        // select a preprocessing style. `white_italic` (the ACR spin pot) reads through a SEPARATE
        // `italic_digits_dir` template set + the colour-frame white test.
        let mut number_reader = None;
        let mut number_slots: Vec<(String, RegionInfo, NumStyle)> = Vec::new();
        let mut italic_number_reader = None;
        let mut upright_number_reader = None;
        let mut italic_prep = ItalicPrep::default();
        // only the feature-on build reassigns this (to the neural engine); feature-off stays Template.
        #[cfg_attr(not(feature = "neural-reader"), allow(unused_mut))]
        let mut numbers_engine = NumbersEngine::Template;
        if let Some(nums) = tr.get("numbers").and_then(Value::as_object) {
            // engine/model may come from the environment; decide the engine FIRST so a feature-off
            // `neural` spec refuses to load before any template folder is opened.
            let nums_env = numbers_with_env(nums, |key| {
                std::env::var_os(key).map(|v| v.to_string_lossy().into_owned())
            });
            let neural_requested = numbers_engine_requested(&nums_env, name)?;
            // ACT GUARD (feature-on reachable; feature-off already refused above): at `solo`/`agree`
            // the neural reader sets the money value a consumer could size a bet from, and a `control`
            // section lets this connector COMMIT that bet — with no act-level re-read/confirm yet
            // (Phase-2). Refuse the pairing up front, before any folder is opened. `shadow` emits the
            // TEMPLATE value (neural logged only), so it is always safe to pair with control.
            #[cfg(feature = "neural-reader")]
            if neural_requested {
                let trust = nums_env
                    .get("trust")
                    .and_then(Value::as_str)
                    .unwrap_or("shadow");
                if matches!(trust, "solo" | "agree") && tr.get("control").is_some() {
                    return Err(format!(
                        "{name}: numbers.trust {trust:?} lets the neural reader set a money value, \
                         but this connector has a `control` section and could act on it — a neural \
                         number must not drive an action until there is an act-level confirm; use \
                         trust: shadow, or remove the control section"
                    ));
                }
            }
            // a bad conservation tolerance is a config error, caught at load (the cross-check is Phase-2).
            parse_conservation_tol(&nums_env, name)?;
            // the conservation anchor, when given, is a slot name (consumed in Phase 2).
            if nums_env
                .get("table_chips")
                .is_some_and(|tc| tc.as_str().is_none())
            {
                return Err(format!("{name}: numbers.table_chips must be a slot name"));
            }
            let digits_dir = nums
                .get("digits_dir")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{name}: numbers.digits_dir missing"))?;
            let mut cfg = DigitConfig::default();
            if let Some(v) = nums.get("threshold").and_then(Value::as_f64) {
                cfg.threshold = v;
            }
            if let Some(v) = nums.get("margin").and_then(Value::as_f64) {
                cfg.margin = v;
            }
            let reader = DigitReader::load(std::path::Path::new(digits_dir), cfg)
                .map_err(|e| format!("{name}: {e}"))?;
            number_reader = Some(reader);

            // optional white-italic (pot) reader: its own italic template set + acceptance, and the
            // colour-frame white-isolation params.
            if let Some(idir) = nums.get("italic_digits_dir").and_then(Value::as_str) {
                let mut icfg = DigitConfig::default();
                if let Some(v) = nums.get("italic_threshold").and_then(Value::as_f64) {
                    icfg.threshold = v;
                }
                if let Some(v) = nums.get("italic_margin").and_then(Value::as_f64) {
                    icfg.margin = v;
                }
                // opt out of the complete-0-9 requirement: the spin pot set is incomplete on purpose
                // and made safe by the raised italic_threshold (see DigitConfig::allow_incomplete).
                if let Some(v) = nums.get("italic_allow_incomplete").and_then(Value::as_bool) {
                    icfg.allow_incomplete = v;
                }
                italic_number_reader = Some(
                    DigitReader::load(std::path::Path::new(idir), icfg)
                        .map_err(|e| format!("{name}: {e}"))?,
                );
            }

            // optional white-UPRIGHT (bet-pill) reader: its own upright template set + acceptance,
            // reusing the SAME colour-frame white-isolation params as the italic path below.
            if let Some(udir) = nums.get("upright_white_digits_dir").and_then(Value::as_str) {
                let mut ucfg = DigitConfig::default();
                if let Some(v) = nums.get("upright_threshold").and_then(Value::as_f64) {
                    ucfg.threshold = v;
                }
                if let Some(v) = nums.get("upright_margin").and_then(Value::as_f64) {
                    ucfg.margin = v;
                }
                // opt out of the complete-0-9 requirement: the spin bet set is incomplete on purpose
                // and made safe by the raised upright_threshold (see DigitConfig::allow_incomplete).
                if let Some(v) = nums
                    .get("upright_allow_incomplete")
                    .and_then(Value::as_bool)
                {
                    ucfg.allow_incomplete = v;
                }
                upright_number_reader = Some(
                    DigitReader::load(std::path::Path::new(udir), ucfg)
                        .map_err(|e| format!("{name}: {e}"))?,
                );
            }
            if let Some(v) = nums.get("italic_white_min").and_then(Value::as_u64) {
                italic_prep.white_min = v.min(255) as u8;
            }
            if let Some(v) = nums.get("italic_spread_max").and_then(Value::as_u64) {
                italic_prep.spread_max = v.min(255) as u8;
            }

            if let Some(slots) = nums.get("slots").and_then(Value::as_object) {
                for (sname, r) in slots.iter() {
                    // accept `[x,y,w,h]` (bright) or `{rect: [x,y,w,h], style: "white_italic"}`.
                    let (rect_val, style) = match r {
                        Value::Object(o) => {
                            let style = match o.get("style").and_then(Value::as_str) {
                                None | Some("bright") => NumStyle::Bright,
                                Some("white_italic") => NumStyle::WhiteItalic,
                                Some("white_upright") => NumStyle::WhiteUpright,
                                Some(other) => {
                                    return Err(format!(
                                        "{name}: number slot {sname} unknown style {other:?}"
                                    ))
                                }
                            };
                            let rect = o.get("rect").ok_or_else(|| {
                                format!("{name}: number slot {sname} object needs a `rect`")
                            })?;
                            (rect.clone(), style)
                        }
                        other => (other.clone(), NumStyle::Bright),
                    };
                    let a = rect_val.as_array().ok_or_else(|| {
                        format!("{name}: number slot {sname} must be [x, y, w, h]")
                    })?;
                    if a.len() != 4 {
                        return Err(format!("{name}: number slot {sname} must have 4 values"));
                    }
                    number_slots.push((
                        sname.clone(),
                        RegionInfo {
                            x: get_int(&a[0])? as u32,
                            y: get_int(&a[1])? as u32,
                            w: get_int(&a[2])? as u32,
                            h: get_int(&a[3])? as u32,
                        },
                        style,
                    ));
                }
                number_slots.sort_by(|a, b| a.0.cmp(&b.0));
            }
            // a white_italic slot needs the italic template set — fail fast rather than read a
            // permanent null.
            if number_slots.iter().any(|s| s.2 == NumStyle::WhiteItalic)
                && italic_number_reader.is_none()
            {
                return Err(format!(
                    "{name}: a white_italic number slot needs numbers.italic_digits_dir"
                ));
            }
            // a white_upright slot needs the upright template set — fail fast rather than read a
            // permanent null.
            if number_slots.iter().any(|s| s.2 == NumStyle::WhiteUpright)
                && upright_number_reader.is_none()
            {
                return Err(format!(
                    "{name}: a white_upright number slot needs numbers.upright_white_digits_dir"
                ));
            }
            // build the neural engine (feature-on only; a feature-off `neural` spec already errored
            // above). The template reader loaded above stays as the `shadow`/`agree`/`solo` witness.
            #[cfg(feature = "neural-reader")]
            if neural_requested {
                numbers_engine = build_neural_numbers(&nums_env, name)?;
            }
            #[cfg(not(feature = "neural-reader"))]
            let _ = neural_requested;
        }

        // optional semantic-shaping config: per-seat number slots -> players[], card-slot groups
        // -> hole/board code arrays.
        let mut seats = Vec::new();
        if let Some(arr) = tr.get("seats").and_then(Value::as_array) {
            for (i, s) in arr.iter().enumerate() {
                let o = s
                    .as_object()
                    .ok_or_else(|| format!("{name}: seats[{i}] must be an object"))?;
                let id = o
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("{name}: seats[{i}].id missing"))?
                    .to_string();
                let stack_slot = o
                    .get("stack")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("{name}: seats[{i}].stack missing"))?
                    .to_string();
                let bet_slot = o.get("bet").and_then(Value::as_str).map(str::to_string);
                // optional `active: [x,y,w,h]` — the seat's hole-card region for the in-hand read.
                let active_slot = match o.get("active") {
                    None => None,
                    Some(v) => {
                        let a = v.as_array().filter(|a| a.len() == 4).ok_or_else(|| {
                            format!("{name}: seats[{i}].active must be [x,y,w,h]")
                        })?;
                        Some(RegionInfo {
                            x: get_int(&a[0])? as u32,
                            y: get_int(&a[1])? as u32,
                            w: get_int(&a[2])? as u32,
                            h: get_int(&a[3])? as u32,
                        })
                    }
                };
                seats.push(SeatCfg {
                    id,
                    stack_slot,
                    bet_slot,
                    active_slot,
                });
            }
        }
        let str_list = |key: &str| -> Vec<String> {
            tr.get(key)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        };
        let hole_slots = str_list("hole");
        let board_slots = str_list("board");

        let cards_engine = match (neural_bands, cards_cfg.as_ref()) {
            #[cfg(feature = "neural-reader")]
            (Some(bands), Some(cards)) => {
                neural_engine(cards, bands, corroboration, &hole_slots, &board_slots, name)?
            }
            #[cfg(not(feature = "neural-reader"))]
            (Some(_), _) => {
                // Refuse, do NOT fall back. The template reader has none of the neural path's
                // corroboration/stability guards and is the reader with known confident-wrong
                // board reads; silently serving it to a connector that asked for `neural` would
                // put the unguarded reader on real money behind a single stderr line. Fail loud.
                let _ = corroboration;
                return Err(format!(
                    "{name}: cards.engine is `neural` but this build has no neural-reader feature; \
                     refusing to fall back to the unguarded template reader \
                     (rebuild with --features neural-reader, or set cards.engine: template)"
                ));
            }
            _ => CardsEngine::Template,
        };

        // optional frame-based UI matching (button/to_act/finished).
        let ui = parse_ui(tr, name)?;

        Ok(StateReader {
            regions,
            card_recognizer,
            card_slots,
            cards_engine,
            numbers_engine,
            number_reader,
            number_slots,
            italic_number_reader,
            upright_number_reader,
            italic_prep,
            seats,
            hole_slots,
            board_slots,
            hero_card_slots,
            stability,
            ui,
        })
    }

    /// true when a captured frame is needed (there are card, number, or UI slots to read).
    fn needs_frame(&self) -> bool {
        (self.card_recognizer.is_some() && !self.card_slots.is_empty())
            || !matches!(self.cards_engine, CardsEngine::Template)
            || self.has_money_slots()
            || self.ui.as_ref().is_some_and(UiConfig::has_probe)
    }

    /// Whether the template reader can read money (pot/stacks/bets) from the frame — the only thing
    /// that can CORROBORATE a VLM money read field-by-field. Card or UI config does not count; a VLM
    /// money read with neither this nor a conservation total would run unchecked (see
    /// [`vlm_reader_corroboration_ok`]).
    #[cfg_attr(not(feature = "vlm-reader"), allow(dead_code))]
    fn has_money_slots(&self) -> bool {
        self.number_reader.is_some() && !self.number_slots.is_empty()
    }

    /// emit the geometry-only `regions` (no frame content needed).
    fn read_regions_into(&self, doc: &mut Value) {
        for (name, region) in &self.regions {
            doc["regions"][name] = json!({
                "x": region.x,
                "y": region.y,
                "w": region.w,
                "h": region.h,
            });
        }
    }

    /// turn a grayscale frame into the state doc (regions + cards/numbers + shaped
    /// `players`/`hole`/`board`). Suits are matched on shape alone — no colour gating; use
    /// [`read_from_rgb`](Self::read_from_rgb) when the colour frame is available.
    pub fn read_from(&self, frame: &GrayImage) -> Value {
        self.read_impl(frame, None, None)
    }

    /// colour-aware read: suits are classified red vs black from `color` (the colour frame) and the
    /// shape match is restricted to that colour class (money-safe — a suit can never read the wrong
    /// colour). The grayscale frame the rest of the pipeline uses is derived from `color`, so the
    /// card/number/UI reads are otherwise identical to [`read_from`](Self::read_from). The offline
    /// accuracy gate reads through this, and grades each frame alone: `cards.stability` needs a
    /// run of frames, which [`read_next_from_rgb`](Self::read_next_from_rgb) takes.
    pub fn read_from_rgb(&self, color: &RgbImage) -> Value {
        let gray = DynamicImage::ImageRgb8(color.clone()).to_luma8();
        self.read_impl(&gray, Some(color), None)
    }

    /// [`read_from_rgb`](Self::read_from_rgb) for the next frame of a live table: a card is emitted
    /// only once `history` shows it on `cards.stability` frames running.
    pub(crate) fn read_next_from_rgb(&self, color: &RgbImage, history: &mut CardHistory) -> Value {
        let gray = DynamicImage::ImageRgb8(color.clone()).to_luma8();
        self.read_impl(&gray, Some(color), Some(history))
    }

    /// With the neural engine and a colour frame, what the detector's cards make of the slots.
    fn read_cards_neural(&self, color: Option<&RgbImage>) -> Assigned {
        match (&self.cards_engine, color) {
            #[cfg(any(feature = "neural-reader", test))]
            // bands that do not fit were not measured on this screen: the detector cannot read it
            (CardsEngine::Neural { bands, model, .. }, Some(color))
                if bands.fits(color.width(), color.height()) =>
            {
                let dets = model.find(color, NEURAL_DETECT_FLOOR);
                assign(&dets, bands, NEURAL_CONF_ACCEPT)
            }
            _ => {
                #[cfg(any(feature = "neural-reader", test))]
                if matches!(self.cards_engine, CardsEngine::Neural { .. }) && color.is_some() {
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        eprintln!(
                            "kestrel: cards.hole_band/board_band do not fit inside the frame; \
                             the card detector cannot read it"
                        );
                    });
                }
                // only the neural engine uses this
                let _ = color;
                Assigned::default()
            }
        }
    }

    /// What the template must confirm, when the neural engine is active and asks for it.
    fn corroboration(&self) -> Option<Corroboration> {
        match &self.cards_engine {
            #[cfg(any(feature = "neural-reader", test))]
            CardsEngine::Neural { corroboration, .. } if *corroboration != Corroboration::Off => {
                Some(*corroboration)
            }
            _ => None,
        }
    }

    /// Whether a card face shows just above or below a board slot, as when a run-it-twice hand
    /// stacks a second row of cards about half a card from the board's. The strips are measured
    /// in slot heights and keep clear of a single row: above, from 0.45 to 0.15 of a slot over
    /// it; below, from 0.02 to 0.14 under it.
    fn second_runout(&self, frame: &GrayImage, color: Option<&RgbImage>) -> bool {
        let slots = self.card_slots.iter();
        slots
            .filter(|(name, _)| self.board_slots.contains(name))
            .any(|(_, slot)| {
                let part = |percent: u32| slot.h * percent / 100;
                let above = (
                    slot.y.saturating_sub(part(45)),
                    slot.y.saturating_sub(part(15)),
                );
                let below = (slot.y + slot.h + part(2), slot.y + slot.h + part(14));
                [above, below]
                    .iter()
                    .any(|&rows| shows_card_face(frame, color, (slot.x, slot.x + slot.w), rows))
            })
    }

    /// turn a captured frame into the state doc. `frame` is grayscale (ranks, numbers, UI); `color`,
    /// when present, is the SAME frame in colour and gates the suit read by pip colour. A slot
    /// outside the frame reads `{error}`; an unreliable read stays `null` — a wrong value is never
    /// emitted. Gui-free, so the offline accuracy gate calls it on a frame loaded from disk.
    fn read_impl(
        &self,
        frame: &GrayImage,
        color: Option<&RgbImage>,
        history: Option<&mut CardHistory>,
    ) -> Value {
        let mut doc = json!({});
        self.read_regions_into(&mut doc);
        // under corroboration the templates read every card slot and only confirm; otherwise a
        // neural read stands and the other slots go to the templates. No neural read means
        // "unknown", never "no card there".
        let Assigned {
            read: neural,
            abstained,
            mixed_board,
        } = self.read_cards_neural(color);
        let gate = self.corroboration();
        if gate.is_none() {
            for (slot, card) in &neural {
                doc["cards"][slot] = card_json(card);
            }
        }
        if let Some(rec) = self.card_recognizer.as_ref() {
            for (name, slot) in &self.card_slots {
                let seen = neural.iter().find(|read| &read.0 == name).map(|r| &r.1);
                if gate.is_none() && seen.is_some() {
                    continue;
                }
                if slot.x + slot.w > frame.width() || slot.y + slot.h > frame.height() {
                    doc["cards"][name] = json!({"error": "slot out of frame bounds"});
                    continue;
                }
                let crop = imageops::crop_imm(frame, slot.x, slot.y, slot.w, slot.h).to_image();
                // the SAME slot in colour, for the suit-pip colour classifier.
                let color_crop =
                    color.map(|c| imageops::crop_imm(c, slot.x, slot.y, slot.w, slot.h).to_image());
                // hero hole slots read the suit from the clean top-corner pip; all others read the
                // board/centre pip. Rank reading is identical either way.
                let card = if self.hero_card_slots.contains(name) {
                    rec.recognize_color_hero(&crop, color_crop.as_ref())
                } else {
                    rec.recognize_color(&crop, color_crop.as_ref())
                };
                doc["cards"][name] = match gate {
                    Some(mode) => {
                        let hero = self.hero_card_slots.contains(name);
                        let off_colour = seen.and_then(|n| n.suit.as_deref()).is_some_and(|suit| {
                            color_crop
                                .as_ref()
                                .is_some_and(|c| rec.contradicts_suit_color(c, hero, suit))
                        });
                        corroborated_json(mode, seen, &card, off_colour)
                    }
                    None => card_json(&card),
                };
            }
        }
        // on a run-it-twice hand a board slot's template can read either runout. The detector sees
        // the second row for itself; the templates only look where the slots are
        if mixed_board
            || (matches!(self.cards_engine, CardsEngine::Template)
                && self.second_runout(frame, color))
        {
            for slot in &self.board_slots {
                unread_card(&mut doc, slot);
            }
        }
        // a slot the detector saw something in and nothing was emitted for is not an empty one
        for slot in abstained.iter().chain(neural.iter().map(|read| &read.0)) {
            if slot_code(&doc["cards"], slot).is_none() {
                doc["cards"][slot]["abstained"] = json!(true);
            }
        }
        // the two readers have not seen each other's cards; templates alone stay as they were.
        #[cfg(any(feature = "neural-reader", test))]
        if color.is_some() && matches!(self.cards_engine, CardsEngine::Neural { .. }) {
            let slots = [self.hole_slots.as_slice(), self.board_slots.as_slice()].concat();
            let detected: Vec<String> = neural.iter().map(|read| read.0.clone()).collect();
            unread_duplicate_cards(&mut doc, &slots, &detected);
        }
        // last of the card guards, so it counts only what they let through, and before the
        // shaping, so `hole` and `board` see what it holds back
        if let Some(history) = history {
            history.hold_unstable(&mut doc, self.stability);
        }
        for (name, slot, style) in &self.number_slots {
            if slot.x + slot.w > frame.width() || slot.y + slot.h > frame.height() {
                doc["numbers"][name] = json!({"error": "slot out of frame bounds"});
                continue;
            }
            // dispatch on preprocessing style. `Bright` reads the grayscale crop; `WhiteItalic` (the
            // pot) reads the COLOUR crop through the italic reader. A `WhiteItalic` slot with no colour
            // frame (the grayscale-only read path) or no italic reader yields null — a safe reject,
            // never a fabricated value.
            // the template read: the default engine's output, and the witness the neural engine's
            // `shadow`/`agree`/`solo` levels compare against.
            let template = match style {
                NumStyle::Bright => self.number_reader.as_ref().map(|rd| {
                    rd.read(&imageops::crop_imm(frame, slot.x, slot.y, slot.w, slot.h).to_image())
                }),
                NumStyle::WhiteItalic => match (self.italic_number_reader.as_ref(), color) {
                    (Some(rd), Some(c)) => {
                        let crop = imageops::crop_imm(c, slot.x, slot.y, slot.w, slot.h).to_image();
                        Some(rd.read_white_italic(&crop, self.italic_prep))
                    }
                    _ => None,
                },
                NumStyle::WhiteUpright => match (self.upright_number_reader.as_ref(), color) {
                    (Some(rd), Some(c)) => {
                        let crop = imageops::crop_imm(c, slot.x, slot.y, slot.w, slot.h).to_image();
                        // the white-isolation segmenter is slant-agnostic; the upright reader's own
                        // (upright) template set is what differs from the WhiteItalic path.
                        Some(rd.read_white_italic(&crop, self.italic_prep))
                    }
                    _ => None,
                },
            };
            doc["numbers"][name] = match &self.numbers_engine {
                // byte-identical to the pre-neural output
                NumbersEngine::Template => template_number_json(template.as_ref()),
                #[cfg(any(feature = "neural-reader", test))]
                NumbersEngine::Neural {
                    model,
                    trust,
                    slots,
                } => {
                    let slot_cfg = slots.get(name).copied().unwrap_or_default();
                    // the line recognizer always reads the grayscale crop (style selects only the
                    // template witness's preprocessing)
                    let crop = imageops::crop_imm(frame, slot.x, slot.y, slot.w, slot.h).to_image();
                    combine_neural(&crop, template.as_ref(), model.as_ref(), *trust, slot_cfg)
                }
            };
        }
        // semantic shaping: each key is omitted when its config is empty (keeps non-poker specs
        // unchanged), so a key is present only when the spec asked for it.
        let null = Value::Null;
        if !self.seats.is_empty() {
            let mut players = shape_players(doc.get("numbers").unwrap_or(&null), &self.seats);
            // per-seat in-hand/folded read (M2): only for seats with an `active` hole-card region;
            // seats without one stay M1-identical (no `in_hand` key). An out-of-frame or ambiguous
            // read is `null` (withheld), never a confident wrong flag — money-safe (design §7).
            if let Some(arr) = players.as_array_mut() {
                for (entry, seat) in arr.iter_mut().zip(self.seats.iter()) {
                    let Some(slot) = &seat.active_slot else {
                        continue;
                    };
                    let v = if slot.x + slot.w > frame.width() || slot.y + slot.h > frame.height() {
                        Value::Null
                    } else {
                        let crop =
                            imageops::crop_imm(frame, slot.x, slot.y, slot.w, slot.h).to_image();
                        shape_seat_active(&crop).map_or(Value::Null, Value::Bool)
                    };
                    if let Some(o) = entry.as_object_mut() {
                        o.insert("in_hand".into(), v);
                    }
                }
            }
            doc["players"] = players;
        }
        // tells verify-after-act that an empty hole may only be an unread one
        let unsure = |slot: &String| doc["cards"][slot].get("abstained").is_some();
        if self.hole_slots.iter().any(unsure) {
            doc["hole_abstained"] = json!(true);
        }
        if !self.hole_slots.is_empty() {
            let hole = shape_card_group(doc.get("cards").unwrap_or(&null), &self.hole_slots);
            doc["hole"] = hole;
        }
        if !self.board_slots.is_empty() {
            let board = shape_board(doc.get("cards").unwrap_or(&null), &self.board_slots);
            doc["board"] = board;
        }
        // frame-based UI state (button/to_act/finished): emitted ONLY for a spec with a `ui:`
        // section, and a configured-but-unread probe emits null (a safe reject), never a fabricated
        // value — the same money-safe contract as the number reader.
        if let Some(ui) = self.ui.as_ref() {
            if let Some(p) = ui.to_act.as_ref() {
                doc["to_act"] = read_presence(frame, ui, p).map_or(Value::Null, Value::from);
            }
            if let Some(p) = ui.finished.as_ref() {
                doc["finished"] = read_presence(frame, ui, p).map_or(Value::Null, Value::from);
            }
            if let Some(bp) = ui.button.as_ref() {
                doc["button"] = read_button_seat(frame, ui, bp).map_or(Value::Null, Value::from);
            }
        }
        doc
    }
}

/// every channel of a card face's white is above this; felt and table furniture are not
const CARD_FACE_LEVEL: u8 = 200;
/// The share of a probe strip that must be card face. On a recorded run-it-twice hand a card
/// covers 0.6 of a strip or more; anything else seen over 30 minutes of play, 0.3 at most.
const CARD_FACE_SHARE: f64 = 0.5;

/// Whether the part of the strip `x0..x1` by `y0..y1` inside the frame is mostly card-face white.
fn shows_card_face(
    frame: &GrayImage,
    color: Option<&RgbImage>,
    (x0, x1): (u32, u32),
    (y0, y1): (u32, u32),
) -> bool {
    let xs = x0.min(frame.width())..x1.min(frame.width());
    let ys = y0.min(frame.height())..y1.min(frame.height());
    let area = xs.len() * ys.len();
    let white = ys
        .flat_map(|y| xs.clone().map(move |x| (x, y)))
        .filter(|&(x, y)| match color {
            Some(c) => c.get_pixel(x, y).0.iter().all(|&v| v > CARD_FACE_LEVEL),
            None => frame.get_pixel(x, y).0[0] > CARD_FACE_LEVEL,
        })
        .count();
    area > 0 && white as f64 >= CARD_FACE_SHARE * area as f64
}

// ---- semantic shaping of the raw state doc (Phase 1b-ii, M1) --------------
// The structured session wants a `players` array, `hole`/`board` code arrays
// and a scalar `button` seat; the raw `state` doc has only flat `numbers`/
// `cards`/`templates` slots. These pure, config-driven helpers add the shaped
// keys — keeping the shared `at()` mapper untouched.

/// one table seat's number slots, for assembling the `players` array.
#[derive(Clone, Debug)]
pub struct SeatCfg {
    pub id: String,
    pub stack_slot: String,
    pub bet_slot: Option<String>,
    /// optional hole-card region (`[x,y,w,h]`) read for the per-seat in-hand/folded signal
    /// (`seats[].active` in the spec). `None` ⇒ no in-hand read for this seat (M1-unchanged).
    pub(crate) active_slot: Option<RegionInfo>,
}

/// a number slot's `value` (`numbers.<slot>.value`), or Null when missing/unreliable.
fn slot_value(numbers: &Value, slot: &str) -> Value {
    numbers
        .get(slot)
        .and_then(|s| s.get("value"))
        .cloned()
        .unwrap_or(Value::Null)
}

/// assemble the `players` array from flat per-seat number slots. A missing /
/// unreliable stack maps to `null` (the session drops `stack > 0`), never a
/// fabricated value.
fn shape_players(numbers: &Value, seats: &[SeatCfg]) -> Value {
    let arr: Vec<Value> = seats
        .iter()
        .map(|s| {
            let mut o = serde_json::Map::new();
            o.insert("id".into(), json!(s.id));
            o.insert("stack".into(), slot_value(numbers, &s.stack_slot));
            let bet = s
                .bet_slot
                .as_deref()
                .map(|b| slot_value(numbers, b))
                .unwrap_or(Value::Null);
            o.insert("bet".into(), bet);
            Value::Object(o)
        })
        .collect();
    Value::Array(arr)
}

/// assemble an array of card codes from the named card slots, taking a slot's
/// `code` ONLY when both rank and suit were read (skip `{error}`/partial — a
/// code is never emitted for an unread slot).
fn shape_card_group(cards: &Value, slots: &[String]) -> Value {
    let arr: Vec<Value> = slots
        .iter()
        .filter_map(|slot| slot_code(cards, slot))
        .collect();
    Value::Array(arr)
}

/// A slot's card code, when both rank and suit were read.
fn slot_code(cards: &Value, slot: &str) -> Option<Value> {
    let c = cards.get(slot)?;
    let read = |key: &str| c.get(key).is_some_and(|v| !v.is_null());
    if read("rank") && read("suit") {
        c.get("code").filter(|v| v.is_string()).cloned()
    } else {
        None
    }
}

/// The board's codes, or `null` (unknown) when the street on the table cannot be told: a slot after
/// the fully read ones shows a card (a partial read, an error, an abstention), or only one or two
/// read, which no street has. Cards are dealt left to right, so anything less than that would report
/// an earlier street than the real one.
fn shape_board(cards: &Value, slots: &[String]) -> Value {
    let prefix: Vec<Value> = slots
        .iter()
        .map_while(|slot| slot_code(cards, slot))
        .collect();
    let occupied = |slot: &String| {
        cards.get(slot).is_some_and(|c| {
            let set = |key: &str| c.get(key).is_some_and(|v| !v.is_null());
            set("rank") || set("suit") || set("error") || set("abstained")
        })
    };
    if matches!(prefix.len(), 1 | 2) || slots[prefix.len()..].iter().any(occupied) {
        Value::Null
    } else {
        Value::Array(prefix)
    }
}

// ---- action-log synthesis bridge (Phase 1b-ii, M2) -----------------------
// Parse the M1-shaped doc into the pure tracker's `FrameState`, advance the tracker, and write
// its synthesized outputs back into the doc additively. The tracker itself (hand_tracker.rs) is
// pure over `FrameState` (no serde, no image); this is the only place the doc shape is coupled to
// it, so the tracker stays unit-testable with synthetic sequences.

impl FrameState {
    /// Parse the M1-shaped state doc into the tracker's typed view. Reads the `players` array
    /// (`id`/`stack`/`bet`/`in_hand`), the `hole`/`board` code arrays, the conventional number
    /// slots (`pot`/`sb`/`bb`/`ante`) and the scalar `button`. A missing or null field becomes
    /// `None`/empty — the tracker's guards and the reconciliation gate treat unread inputs as
    /// inconclusive, never as a value.
    pub(crate) fn parse(doc: &Value) -> FrameState {
        let seats = doc
            .get("players")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|p| SeatFrame {
                        id: p
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        stack: p.get("stack").and_then(Value::as_f64),
                        bet: p.get("bet").and_then(Value::as_f64),
                        in_hand: p.get("in_hand").and_then(Value::as_bool),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let num = |name: &str| {
            doc.get("numbers")
                .and_then(|n| n.get(name))
                .and_then(|s| s.get("value"))
                .and_then(Value::as_f64)
        };
        FrameState {
            seats,
            board: code_array(doc.get("board")),
            hole: code_array(doc.get("hole")),
            pot: num("pot"),
            button: doc
                .get("button")
                .and_then(Value::as_str)
                .map(str::to_string),
            sb: num("sb"),
            bb: num("bb"),
            ante: num("ante"),
        }
    }
}

/// a doc array of card-code strings → `Vec<String>` (non-strings dropped).
fn code_array(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|c| c.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// serialize the tracker's actions into the structured codec's shape: `{player, street, kind, to?,
/// left?}`. `to`/`left` are emitted only when present (never fabricated as 0).
fn actions_to_json(actions: &[SynthAction]) -> Value {
    Value::Array(
        actions
            .iter()
            .map(|a| {
                let mut o = serde_json::Map::new();
                o.insert("player".into(), json!(a.player));
                o.insert("street".into(), json!(a.street));
                o.insert("kind".into(), json!(a.kind.as_str()));
                if let Some(to) = a.to {
                    o.insert("to".into(), json!(to));
                }
                if let Some(left) = a.left {
                    o.insert("left".into(), json!(left));
                }
                Value::Object(o)
            })
            .collect(),
    )
}

/// advance the tracker with this frame and write its outputs back into the doc ADDITIVELY: `hand`
/// (string|null), `actions` (array), `tracker_blinds` (`{sb, bb}`|null), `tracker` (its verdict, for the advisory output), and each `players[i].start_stack` set to the frozen pre-blind
/// value (null until a clean hand). Nothing else in the doc changes.
///
/// Two money-safety invariants (security review):
/// 1. **Live stack preserved.** The frozen pre-blind value is written under a SEPARATE `start_stack`
///    key; `players[i].stack` keeps the M1 LIVE read. `do_act` caps a raise against the live stack
///    (`hero_num(doc, "stack")`), so a bet is never sized against the pre-blind ceiling — which would
///    over-bet beyond the chips the hero has left after committing on earlier streets. The codec maps
///    its pre-blind `players[].stack` field to `/start_stack`.
/// 2. **Fail-closed on a non-reconciling frame.** When `observe` reports the frame did not reconcile
///    with the felt, the hand/actions are WITHHELD (null `hand`, empty `actions`) so the session
///    idles instead of acting on a log that contradicts the chips on the table.
fn emit_tracker(doc: &mut Value, tracker: &mut HandTracker) {
    // an unknown board would parse as an empty one, i.e. pre-flop: the tracker does not see it
    let unknown = board_unknown(doc);
    let outcome = if unknown {
        tracker.skip_frame()
    } else {
        tracker.observe(&FrameState::parse(doc))
    };
    // why there is or is not a hand, for the advisory output
    doc["tracker"] = json!(match outcome {
        _ if unknown => "board_unread",
        FrameOutcome::NewHand => "new_hand",
        FrameOutcome::Reconciled => "reconciled",
        FrameOutcome::Inconclusive => "inconclusive",
        FrameOutcome::Failed => "failed",
        FrameOutcome::NoHand => "no_hand",
    });
    if matches!(outcome, FrameOutcome::NewHand | FrameOutcome::Reconciled) {
        // ONLY a positively reconciled frame (everything needed was read AND checked) surfaces a
        // hand/actions the session may act on.
        doc["hand"] = tracker.hand_id().map_or(Value::Null, |h| json!(h));
        doc["actions"] = actions_to_json(tracker.actions());
        // the hand's blinds, read or derived: a client that never shows them has no other source
        doc["tracker_blinds"] = tracker
            .blinds()
            .map_or(Value::Null, |(sb, bb)| json!({"sb": sb, "bb": bb}));
    } else {
        // Inconclusive (a felt read missing/partial — unverified), Failed (contradicts the felt) or
        // NoHand: withhold the decision inputs so the session idles on a null hand rather than
        // acting on a log that was not positively reconciled (three-state money-safety invariant).
        doc["hand"] = Value::Null;
        doc["actions"] = json!([]);
        doc["tracker_blinds"] = Value::Null;
    }
    if let Some(arr) = doc.get_mut("players").and_then(Value::as_array_mut) {
        for entry in arr.iter_mut() {
            let id = entry.get("id").and_then(Value::as_str).map(str::to_string);
            if let (Some(id), Some(o)) = (id, entry.as_object_mut()) {
                let s = tracker.start_stack(&id);
                o.insert("start_stack".into(), s.map_or(Value::Null, |v| json!(v)));
            }
        }
    }
}

// ---- per-seat in-hand / folded read (Phase 1b-ii, M2, action-log synthesizer) ----
// The action-log synthesizer (hand_tracker.rs) needs to know whether each seat is still IN the
// hand, so it can record a fold the moment a seat drops out. glance's `TableState::Seat` carried an
// `in_hand` bool; the M1 reader did not produce one. This is the one new recognition signal M2 adds
// (design §7). It reads card-back PRESENCE on the seat's hole-card region: a dealt-in seat shows two
// face-down cards (a solid, card-bright fill covering most of the region); a folded/mucked seat's
// cards are gone, leaving the dark, near-uniform felt.
//
// Money-safety (design §7, A1): the read is confident-or-null. A crop whose card-bright coverage
// lands in the ambiguous dead-zone returns None — the tracker then treats the seat as UNCHANGED
// rather than flipping it to folded on a weak read (a false fold drops a live player from the tree).
// A fold is recorded only on a confident in-hand → out transition.
//
// The thresholds below are a calibratable first cut (card backs read brighter than the dark felt in
// grayscale). They are NOT yet tuned against real spin captures — that is Task 9/VM (design A1, the
// milestone's riskiest reading dependency); the reconciliation gate (hand_tracker §8.6) is the
// backstop for a missed or phantom fold until they are.

/// luma above which a pixel counts as "card material" (card backs are brighter than the dark felt).
const CARD_BACK_LEVEL: u8 = 110;
/// card-bright coverage at/above which the hole-card region is confidently a dealt-in (two-card) seat.
const DEALT_IN_MIN: f64 = 0.55;
/// card-bright coverage at/below which the region is confidently empty felt (folded/mucked).
const FOLDED_MAX: f64 = 0.20;

/// Read one seat's in-hand state from its hole-card crop: `Some(true)` dealt in, `Some(false)`
/// folded/mucked, `None` when the card-bright coverage is ambiguous (money-safe: withheld, never a
/// confident wrong flag). Pure over the crop, so it is unit-testable with synthetic images.
pub(crate) fn shape_seat_active(crop: &GrayImage) -> Option<bool> {
    let total = (crop.width() as u64) * (crop.height() as u64);
    if total == 0 {
        return None; // nothing to read → withheld
    }
    let bright = crop.pixels().filter(|p| p[0] > CARD_BACK_LEVEL).count() as f64;
    let coverage = bright / total as f64;
    if coverage >= DEALT_IN_MIN {
        Some(true) // two card backs cover the region → dealt in
    } else if coverage <= FOLDED_MAX {
        Some(false) // only felt → folded/mucked
    } else {
        None // ambiguous → withheld (money-safe)
    }
}

/// the seat whose anchor is nearest the dealer puck, or `None` when the puck is
/// absent, too far from any anchor, or ambiguous (two anchors nearly tied).
fn button_seat(
    templates: &Value,
    puck: &str,
    anchors: &[(String, (i64, i64))],
    max_dist: i64,
) -> Option<String> {
    let t = templates.get(puck)?;
    if t.get("found").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let x = t.get("x").and_then(Value::as_i64)?;
    let y = t.get("y").and_then(Value::as_i64)?;
    let d2 = |a: &(i64, i64)| (a.0 - x).pow(2) + (a.1 - y).pow(2);
    let mut best: Option<(&String, i64)> = None;
    let mut second: Option<i64> = None;
    for (id, a) in anchors {
        let dd = d2(a);
        match best {
            Some((_, bd)) if dd < bd => {
                second = Some(bd);
                best = Some((id, dd));
            }
            Some(_) => {
                if second.is_none_or(|s| dd < s) {
                    second = Some(dd);
                }
            }
            None => best = Some((id, dd)),
        }
    }
    let (id, bd) = best?;
    if bd > max_dist * max_dist {
        return None; // nearest anchor too far — puck not where we expect
    }
    if let Some(sd) = second {
        // ambiguous: nearest within ~80% (squared) of the runner-up
        if (bd as f64) >= 0.8 * (sd as f64) {
            return None;
        }
    }
    Some(id.clone())
}

// ---- frame-based UI matching: button / to_act / finished (Phase 1b-ii, M1 follow-up) -------
// The live rustautogui matcher searches the whole SCREEN for these UI templates (needs a display),
// so `read_from(frame)` could not emit them and the offline gate could not grade them. These
// helpers close that gap by matching a template at FIXED, calibrated slots on the SAME static frame
// the cards/numbers are read from — the card/digit pattern, not a full-screen search. `to_act` /
// `finished` are a presence check at one slot; `button` scores the puck template at each seat's slot
// and takes the clear winner. Money-safe: a slot out of frame, or no clear match, reads NULL (which
// grades as a safe reject) — never a fabricated boolean or seat.

/// default NCC acceptance threshold for a UI template match (calibrate per skin via `ui.threshold`).
const DEFAULT_UI_THRESHOLD: f64 = 0.6;
/// how far the best button-seat score must beat the runner-up to be unambiguous (`ui.button_margin`).
const DEFAULT_BUTTON_MARGIN: f64 = 0.05;

/// a fixed-slot UI presence probe: match `template` at `slot`, emit a boolean.
#[derive(Clone)]
struct UiProbe {
    template: String,
    slot: RegionInfo,
}

/// the dealer-button probe: match `template` at each seat's slot, pick the clear best seat.
#[derive(Clone)]
struct ButtonProbe {
    template: String,
    seats: Vec<(String, RegionInfo)>,
}

/// frame-based UI matching for the offline-gradeable `button`/`to_act`/`finished` fields.
struct UiConfig {
    matcher: UiMatcher,
    threshold: f64,
    button_margin: f64,
    to_act: Option<UiProbe>,
    finished: Option<UiProbe>,
    button: Option<ButtonProbe>,
}

impl UiConfig {
    /// whether any UI key is configured (so a frame is worth capturing on the live path).
    fn has_probe(&self) -> bool {
        self.to_act.is_some() || self.finished.is_some() || self.button.is_some()
    }
}

/// parse the optional `ui:` block of a desktop `transport`: a template dir, the NCC threshold /
/// button margin, and the `to_act`/`finished`/`button` probes. No `ui:` ⇒ `None` (the keys are
/// never emitted, so a non-poker spec is unchanged).
fn parse_ui(tr: &serde_json::Map<String, Value>, name: &str) -> Result<Option<UiConfig>, String> {
    let Some(ui) = tr.get("ui").and_then(Value::as_object) else {
        return Ok(None);
    };
    let dir = ui
        .get("dir")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{name}: ui.dir missing"))?;
    let matcher = UiMatcher::load(std::path::Path::new(dir)).map_err(|e| format!("{name}: {e}"))?;
    let threshold = ui
        .get("threshold")
        .and_then(Value::as_f64)
        .unwrap_or(DEFAULT_UI_THRESHOLD);
    let button_margin = ui
        .get("button_margin")
        .and_then(Value::as_f64)
        .unwrap_or(DEFAULT_BUTTON_MARGIN);

    let probe = |key: &str| -> Result<Option<UiProbe>, String> {
        let Some(o) = ui.get(key).and_then(Value::as_object) else {
            return Ok(None);
        };
        let template = o
            .get("template")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{name}: ui.{key}.template missing"))?
            .to_string();
        let slot = o
            .get("slot")
            .and_then(rect_from_value)
            .ok_or_else(|| format!("{name}: ui.{key}.slot must be [x, y, w, h]"))?;
        Ok(Some(UiProbe { template, slot }))
    };
    let to_act = probe("to_act")?;
    let finished = probe("finished")?;

    let button = match ui.get("button").and_then(Value::as_object) {
        None => None,
        Some(o) => {
            let template = o
                .get("template")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{name}: ui.button.template missing"))?
                .to_string();
            let seats_obj = o
                .get("seats")
                .and_then(Value::as_object)
                .ok_or_else(|| format!("{name}: ui.button.seats missing"))?;
            let mut seats = Vec::new();
            for (id, v) in seats_obj {
                let slot = rect_from_value(v)
                    .ok_or_else(|| format!("{name}: ui.button.seats.{id} must be [x, y, w, h]"))?;
                seats.push((id.clone(), slot));
            }
            seats.sort_by(|a, b| a.0.cmp(&b.0));
            Some(ButtonProbe { template, seats })
        }
    };

    Ok(Some(UiConfig {
        matcher,
        threshold,
        button_margin,
        to_act,
        finished,
        button,
    }))
}

/// crop a slot from the frame, or `None` when it falls outside the frame — never a wrong crop.
fn crop_in_bounds(frame: &GrayImage, s: &RegionInfo) -> Option<GrayImage> {
    if s.w == 0 || s.h == 0 || s.x + s.w > frame.width() || s.y + s.h > frame.height() {
        return None;
    }
    Some(imageops::crop_imm(frame, s.x, s.y, s.w, s.h).to_image())
}

/// read a presence probe (`to_act`/`finished`): `Some(bool)` when the slot is in-frame and the
/// template is loaded, else `None` (unknown — the caller emits null, never a fabricated `false`).
fn read_presence(frame: &GrayImage, ui: &UiConfig, p: &UiProbe) -> Option<bool> {
    let crop = crop_in_bounds(frame, &p.slot)?;
    ui.matcher.matches(&p.template, &crop, ui.threshold)
}

/// read the button seat: the seat whose slot best matches the puck template, if it clears the
/// threshold AND beats the runner-up by `button_margin`; else `None` (unknown / ambiguous puck).
fn read_button_seat(frame: &GrayImage, ui: &UiConfig, bp: &ButtonProbe) -> Option<String> {
    let mut scored: Vec<(&str, f64)> = Vec::new();
    for (id, slot) in &bp.seats {
        if let Some(crop) = crop_in_bounds(frame, slot) {
            if let Some(s) = ui.matcher.score(&bp.template, &crop) {
                scored.push((id.as_str(), s));
            }
        }
    }
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let (id, best) = *scored.first()?;
    if best < ui.threshold {
        return None; // the puck is not clearly at any seat
    }
    if let Some((_, second)) = scored.get(1) {
        if best - *second < ui.button_margin {
            return None; // two seats are too close — ambiguous, don't guess
        }
    }
    Some(id.to_string())
}

// ---- OPERATE: translate a move into GUI actions + verify-after-act (Phase 1b-ii) ----------
// The write half of the desktop connector. These pure, config-driven helpers turn a chosen poker
// move into a click/type sequence over the `control` targets and, after dispatch, decide whether
// a re-read confirms the table advanced. They touch no backend, so they are unit-tested directly.

/// a poker move to OPERATE. `RaiseTo` carries the raise-to amount (the total to have in front).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Move {
    Fold,
    Check,
    Call,
    RaiseTo(f64),
}

/// one GUI step of a move: click a point, or type text.
#[derive(Clone, Debug, PartialEq)]
enum PlannedAction {
    Click { x: u32, y: u32, button: MouseButton },
    Type { text: String },
}

/// the outcome of the verify-after-act re-read.
#[derive(Clone, Debug, PartialEq)]
enum VerifyOutcome {
    Advanced,
    NotAdvanced(String),
}

/// parse the optional OPERATE config from a desktop `transport` object: the `control` click
/// targets, the hero seat id (defaults to the first `seats` entry, else "1"), the raise-confirm
/// chip tolerance (`verify_tol`, default 0.5), and how targets are found (`source`, default
/// `geometry`). No `control` section ⇒ the connector can read but not act (and geometry source).
fn parse_control(
    tr: &serde_json::Map<String, Value>,
    name: &str,
) -> Result<(Option<ControlTargets>, String, f64, ControlSource), String> {
    let default_hero = tr
        .get("seats")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|s| s.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("1")
        .to_string();
    let Some(ctl) = tr.get("control").and_then(Value::as_object) else {
        return Ok((None, default_hero, 0.5, ControlSource::Geometry));
    };
    let hero = ctl
        .get("hero")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or(default_hero);
    let verify_tol = ctl.get("verify_tol").and_then(Value::as_f64).unwrap_or(0.5);
    let control_source = parse_control_source(ctl, name)?;
    let mut targets = ControlTargets::default();
    if let Some(t) = ctl.get("targets").and_then(Value::as_object) {
        let rect = |key: &str| -> Result<Option<RegionInfo>, String> {
            match t.get(key) {
                None => Ok(None),
                Some(v) => rect_from_value(v)
                    .ok_or_else(|| format!("{name}: control.targets.{key} must be [x, y, w, h]"))
                    .map(Some),
            }
        };
        targets.fold = rect("fold")?;
        targets.check = rect("check")?;
        targets.call = rect("call")?;
        targets.raise = rect("raise")?;
        targets.bet_field = rect("bet_field")?;
    }
    Ok((Some(targets), hero, verify_tol, control_source))
}

/// Parse `control.source`. `geometry`/absent ⇒ [`ControlSource::Geometry`]. `vlm` (feature on) reads
/// the loopback grounder endpoint (default `http://127.0.0.1:8807`, loopback-ENFORCED — the frame
/// carries live table state), `timeout_ms` (default 8000) and the optional token (`control.token`
/// or `$VLM_SIDECAR_TOKEN`). `vlm` on a build WITHOUT the feature, or an unknown source, is an
/// `Err` — refused at load, no silent geometry fallback.
fn parse_control_source(
    ctl: &serde_json::Map<String, Value>,
    name: &str,
) -> Result<ControlSource, String> {
    match ctl.get("source").and_then(Value::as_str) {
        None | Some("geometry") => Ok(ControlSource::Geometry),
        #[cfg(feature = "vlm-reader")]
        Some("vlm") => {
            let endpoint = ctl
                .get("endpoint")
                .and_then(Value::as_str)
                .unwrap_or("http://127.0.0.1:8807")
                .to_string();
            if !vlm_endpoint_is_loopback(&endpoint) {
                return Err(format!(
                    "{name}: control.endpoint must be a loopback http URL (the grounder is same-host), got {endpoint}"
                ));
            }
            let timeout_ms = ctl
                .get("timeout_ms")
                .and_then(Value::as_u64)
                .unwrap_or(8000);
            let token = ctl
                .get("token")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| std::env::var("VLM_SIDECAR_TOKEN").ok());
            Ok(ControlSource::Vlm {
                endpoint,
                timeout: std::time::Duration::from_millis(timeout_ms),
                token,
            })
        }
        #[cfg(not(feature = "vlm-reader"))]
        Some("vlm") => Err(format!(
            "{name}: control.source `vlm` needs a build with the `vlm-reader` feature"
        )),
        Some(other) => Err(format!("{name}: unknown control.source `{other}`")),
    }
}

/// a `[x, y, w, h]` JSON array into a RegionInfo (None when it is not 4 ints).
fn rect_from_value(v: &Value) -> Option<RegionInfo> {
    let a = v.as_array()?;
    if a.len() != 4 {
        return None;
    }
    Some(RegionInfo {
        x: get_int(&a[0]).ok()? as u32,
        y: get_int(&a[1]).ok()? as u32,
        w: get_int(&a[2]).ok()? as u32,
        h: get_int(&a[3]).ok()? as u32,
    })
}

/// parse a `{move, size}` route into a Move. A bet/raise/allin needs a numeric `size` (a number,
/// or a numeric string from a rendered `${num:amount}`).
fn parse_move(route: &Value) -> Result<Move, String> {
    let word = route
        .get("move")
        .and_then(Value::as_str)
        .ok_or("act route needs a `move` (fold|check|call|raise)")?;
    match word {
        "fold" => Ok(Move::Fold),
        "check" => Ok(Move::Check),
        "call" => Ok(Move::Call),
        "bet" | "raise" | "raise_to" | "allin" => {
            let size = route
                .get("size")
                .and_then(|v| {
                    v.as_f64()
                        .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
                })
                .ok_or_else(|| format!("move `{word}` needs a numeric `size`"))?;
            Ok(Move::RaiseTo(size))
        }
        other => Err(format!("unknown move `{other}`")),
    }
}

/// clamp a size DOWN to the hero stack when known (never wager more than held); else unchanged.
/// the all-in ceiling for a raise-TO this street: the chips the hero can have in front at most =
/// the live stack BEHIND plus what is already IN FRONT this street (`stack + bet`). `None` when
/// either read is missing — the caller must then refuse to size a raise (never cap against a
/// missing read). A raise-TO is a street TOTAL, so the stack alone is the wrong unit: it omits the
/// chips already committed this street.
fn raise_ceiling(doc: &Value, hero: &str) -> Option<f64> {
    Some(hero_num(doc, hero, "stack")? + hero_num(doc, hero, "bet")?)
}

/// Whether the act path may proceed on a frame with this tracker verdict (security review): only a
/// POSITIVELY reconciled hand in play, or a cleanly-started deal — never an inconclusive, failed, or
/// no-hand frame, and never inferred merely from a non-null hand id.
fn act_outcome_ok(o: FrameOutcome) -> bool {
    matches!(o, FrameOutcome::Reconciled | FrameOutcome::NewHand)
}

/// Money-safety (TOCTOU): bind the executed action to the hand the DECISION was computed on. The act
/// path re-reads a FRESH frame before clicking; this refuses the click when that frame is no longer
/// the same hand id + action count the session decided against (a new hand dealt, or another seat
/// acted in the gap). `decided_*` are stamped into `vars` by the session at the decision point;
/// `cur_*` come from the tracker after the fresh re-read. When the session supplies no decided
/// markers (older/other codecs), the check is inert (back-compat). Fails closed: decided markers
/// present but the current hand id is unknown ⇒ refuse.
fn act_binding_check(
    decided_hand: Option<&str>,
    decided_actions: Option<&str>,
    decided_board: Option<&str>,
    cur_hand: Option<&str>,
    cur_actions: usize,
    cur_board: usize,
) -> Result<(), String> {
    // Not bound (the session supplied no decided markers — older/other codecs) ⇒ inert.
    let (dh, da, db) = match (decided_hand, decided_actions, decided_board) {
        (Some(h), Some(a), Some(b)) => (h, a, b),
        _ => return Ok(()),
    };
    // A decided marker that cannot be parsed is itself a fault ⇒ refuse (fail closed).
    let da: usize = da
        .parse()
        .map_err(|_| format!("refusing to act: unparsable decided action count {da:?}"))?;
    let db: usize = db
        .parse()
        .map_err(|_| format!("refusing to act: unparsable decided board length {db:?}"))?;
    // Bind the hand id, the action count AND the street (board length): a street that advanced with
    // a coincidentally-equal action count (the tracker missed the street-closing action) is still
    // refused.
    match cur_hand {
        Some(ch) if ch == dh && cur_actions == da && cur_board == db => Ok(()),
        _ => Err(format!(
            "refusing to act: hand state advanced since the decision (decided {dh}/{da}a/{db}b, now {}/{cur_actions}a/{cur_board}b)",
            cur_hand.unwrap_or("none")
        )),
    }
}

/// format a raise-TO size for typing, money-safely. `current_bet` = chips the hero already has in
/// front this street; `stack_behind` = the live stack still behind. A raise-TO is a street TOTAL,
/// capped at the all-in ceiling (`current_bet + stack_behind`) and clamped DOWN to it (never up).
///
/// Money-safety (security review, validation-BEFORE-clamp bug): the "above the current bet" test is
/// applied to the FINAL, clamped-and-rounded amount — not the raw size — so a raise-to that clamps
/// DOWN to ≤ the current bet is rejected rather than submitted as a bogus "raise" (e.g. a call, or a
/// no-op). The hero must also have a finite, positive stack behind to raise at all. Returns only
/// digits and at most one dot so the bet field is never half-typed with a stray character.
fn format_bet_size(size: f64, current_bet: f64, stack_behind: f64) -> Result<String, String> {
    if !size.is_finite() {
        return Err(format!("raise size {size} is not a finite number"));
    }
    if !(stack_behind.is_finite() && stack_behind > 0.0) {
        return Err(format!(
            "cannot raise: the hero has no chips behind (stack {stack_behind})"
        ));
    }
    // clamp DOWN to the all-in street total (never up), then round to whole cents.
    let ceiling = current_bet + stack_behind;
    let amount = size.min(ceiling);
    let cents = (amount * 100.0).round();
    if cents <= 0.0 {
        return Err(format!("raise size {amount} must be a positive amount"));
    }
    // validate AFTER clamp+round: the final amount must be STRICTLY above the current bet in cents,
    // or the "raise" did not actually raise.
    if cents <= (current_bet * 100.0).round() {
        return Err(format!(
            "raise-to clamps to {} chips, which is not above the current bet {current_bet}",
            cents / 100.0
        ));
    }
    let mut s = format!("{:.2}", cents / 100.0);
    while s.contains('.') && s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return Err(format!(
            "raise size {size} does not format to a typeable amount"
        ));
    }
    Ok(s)
}

/// the centre point of a rect (the click target).
fn center(r: &RegionInfo) -> (u32, u32) {
    (r.x + r.w / 2, r.y + r.h / 2)
}

/// translate a move into the GUI action sequence over the control targets. fold/check/call are one
/// click; a raise clicks the bet field, types the (already validated) size, then clicks raise. A
/// move whose target is not configured is an error — never a wild click at (0,0).
fn plan_actions(
    mv: &Move,
    targets: &ControlTargets,
    bet_text: Option<&str>,
) -> Result<Vec<PlannedAction>, String> {
    let click = |r: &Option<RegionInfo>, which: &str| -> Result<PlannedAction, String> {
        let r = r
            .as_ref()
            .ok_or_else(|| format!("control.targets.{which} is not configured"))?;
        let (x, y) = center(r);
        Ok(PlannedAction::Click {
            x,
            y,
            button: MouseButton::Left,
        })
    };
    match mv {
        Move::Fold => Ok(vec![click(&targets.fold, "fold")?]),
        Move::Check => Ok(vec![click(&targets.check, "check")?]),
        Move::Call => Ok(vec![click(&targets.call, "call")?]),
        Move::RaiseTo(_) => {
            let text = bet_text.ok_or("a raise needs a formatted bet size")?;
            Ok(vec![
                click(&targets.bet_field, "bet_field")?,
                PlannedAction::Type {
                    text: text.to_string(),
                },
                click(&targets.raise, "raise")?,
            ])
        }
    }
}

/// a human / telemetry label for a move (e.g. "raise 60").
fn move_label(mv: &Move, bet_text: Option<&str>) -> String {
    match mv {
        Move::Fold => "fold".into(),
        Move::Check => "check".into(),
        Move::Call => "call".into(),
        Move::RaiseTo(_) => match bet_text {
            Some(t) => format!("raise {t}"),
            None => "raise".into(),
        },
    }
}

/// the hero's entry in the shaped `players` array, by seat id.
fn hero_player<'a>(doc: &'a Value, hero: &str) -> Option<&'a Value> {
    doc.get("players")?
        .as_array()?
        .iter()
        .find(|p| p.get("id").and_then(Value::as_str) == Some(hero))
}

/// a numeric field of the hero's player entry (`stack`/`bet`), or None when missing/unreadable.
fn hero_num(doc: &Value, hero: &str, key: &str) -> Option<f64> {
    hero_player(doc, hero)?.get(key)?.as_f64()
}

/// the number of entries in an array field (`board`/`hole`).
fn arr_len(doc: &Value, key: &str) -> usize {
    doc.get(key).and_then(Value::as_array).map_or(0, Vec::len)
}

/// the live "it is hero's turn" signal, if the spec reads it (the action-bar template); None when
/// the spec does not read it yet (templates not captured) — then the turn is simply unknown.
fn to_act_flag(doc: &Value) -> Option<bool> {
    doc.get("to_act").and_then(Value::as_bool)
}

/// the live "hand finished" signal, if the spec reads it.
fn finished_flag(doc: &Value) -> Option<bool> {
    doc.get("finished").and_then(Value::as_bool)
}

/// the reader could not tell which street is on the table ([`shape_board`]).
fn board_unknown(doc: &Value) -> bool {
    doc.get("board").is_some_and(Value::is_null)
}

/// refuse to act when we can SEE it is not hero's turn. When the turn signal is absent (the spec
/// does not read it yet) we cannot tell, so we proceed — the verify-after-act still gates success.
fn can_act_now(before: &Value) -> Result<(), String> {
    if board_unknown(before) {
        Err("the board did not read in full, so the street is unknown".into())
    } else if to_act_flag(before) == Some(false) {
        Err("not hero's turn (the action bar is not shown)".into())
    } else {
        Ok(())
    }
}

/// Stricter turn gate for the VLM CONTROL path (security review, fail-open-state-drift): acting
/// requires a POSITIVE `to_act == true`, not merely "not false". Where the template reads a `to_act`
/// probe, `vlm_read_doc` merges it in, so this gates on the deterministic signal; where it does not,
/// the VLM must still positively report hero's turn. A null/absent flag fails closed — a grounded
/// click only fires on a frame that affirmatively shows it is hero's turn.
#[cfg(feature = "vlm-reader")]
fn vlm_turn_ok(before: &Value) -> Result<(), String> {
    if to_act_flag(before) == Some(true) {
        Ok(())
    } else {
        Err(
            "refusing to act (vlm control): the frame does not positively show it is hero's turn \
             (to_act != true)"
                .into(),
        )
    }
}

/// TOCTOU guard for the VLM act path (security review): a deterministic re-read of the grounding
/// frame must still be actionable and consistent with the pre-act read `before` — the hand has not
/// finished, it is not positively someone else's turn, and the board has not advanced — between the
/// pre-act read and the click. Abstains on any drift so a click never lands on a hand/street that
/// moved under it.
#[cfg(feature = "vlm-reader")]
fn frame_still_actionable(before: &Value, reval: &Value) -> Result<(), String> {
    if finished_flag(reval) == Some(true) {
        Err("refusing to act (vlm): the hand finished between the read and the click".into())
    } else if to_act_flag(reval) == Some(false) {
        Err("refusing to act (vlm): it is no longer hero's turn on the grounding frame".into())
    } else if arr_len(reval, "board") != arr_len(before, "board") {
        Err("refusing to act (vlm): the board changed between the read and the click".into())
    } else {
        Ok(())
    }
}

/// Confirm, by comparing the table BEFORE and AFTER the move, that it advanced as intended. The
/// money-safety contract: success requires a POSITIVE, move-consistent signal; an unreadable or
/// unchanged after-state is NotAdvanced (a failure), never a guess.
///
/// - a finished hand is always "advanced".
/// - raise: the hero's committed bet must read (reliably) at the raise-to amount (within `tol`),
///   or at least have grown toward it — an unreadable bet is NotAdvanced.
/// - call: the hero's bet grew, or the street advanced (a board card appeared), or the turn passed.
/// - check: the turn passed or the street advanced.
/// - fold: the turn passed, the hand finished, or the hero's hole cards left the table (with no hole
///   slot abstained, which would make an empty hole just an unread one).
///
/// The turn/finished signals come from UI templates the spin spec does not read yet (frame-blocked),
/// so until those land, check/fold fall back to the board/hole signals and otherwise fail closed.
fn verify_advanced(
    before: &Value,
    after: &Value,
    mv: &Move,
    hero: &str,
    tol: f64,
) -> VerifyOutcome {
    use VerifyOutcome::{Advanced, NotAdvanced};
    if finished_flag(after) == Some(true) {
        return Advanced;
    }
    let turn_passed = to_act_flag(after) == Some(false);
    let board_grew = arr_len(after, "board") > arr_len(before, "board");
    match mv {
        Move::RaiseTo(target) => match hero_num(after, hero, "bet") {
            None => NotAdvanced(
                "hero bet is unreadable after the raise — cannot confirm the chips moved".into(),
            ),
            Some(got) => {
                // ONE invariant closes the "did the raise land?" class (security review): a raise
                // verifies IFF the hero's bet both (a) ROSE above the prior bet at CENT granularity
                // — not the OCR match tolerance, so a true but tiny increase is not masked — AND
                // (b) MATCHES the clamped/rounded amount actually typed, within `tol`. Any other
                // observed bet (unchanged, or increased-but-wrong) is NotAdvanced, never a guess.
                let want = match raise_ceiling(before, hero) {
                    Some(c) if *target > c => c,
                    _ => *target,
                };
                let b0 = hero_num(before, hero, "bet").unwrap_or(0.0);
                let rose = (got * 100.0).round() > (b0 * 100.0).round();
                let matches_typed = (got - want).abs() <= tol;
                if rose && matches_typed {
                    Advanced
                } else {
                    NotAdvanced(format!(
                        "raise not confirmed: hero bet {got} (prior {b0}, raise-to {want}) did not both rise and match the typed amount"
                    ))
                }
            }
        },
        Move::Call => {
            if turn_passed || board_grew {
                return Advanced;
            }
            match (hero_num(before, hero, "bet"), hero_num(after, hero, "bet")) {
                (Some(b0), Some(b1)) if b1 > b0 + tol => Advanced,
                _ => NotAdvanced(
                    "could not confirm the call committed chips or advanced the street".into(),
                ),
            }
        }
        Move::Check => {
            if turn_passed || board_grew {
                Advanced
            } else {
                NotAdvanced(
                    "could not confirm the check passed the action (needs the turn/board signal)"
                        .into(),
                )
            }
        }
        Move::Fold => {
            let hole_gone = arr_len(before, "hole") > 0
                && arr_len(after, "hole") == 0
                && after.get("hole_abstained").is_none();
            if turn_passed || hole_gone {
                Advanced
            } else {
                NotAdvanced(
                    "could not confirm the fold left the hand (needs the turn/hole signal)".into(),
                )
            }
        }
    }
}

// ---- OPERATE via the VLM grounder (`control.source: vlm`, feature `vlm-reader`) ----------------
// The control-path analogue of the read-path VLM gate: instead of fixed geometry clicks, the named
// target (fold / call-check / a bet-size preset) is located on the live frame by the sidecar's
// `/ground` and clicked there. Pure, backend-free decision helpers (preset mapping, abstain policy,
// verify-after-act) so they are unit-tested directly like `plan_actions` / `verify_advanced`.

/// a bet-size preset the VLM grounder can click (ACR's bet-sizing buttons). `control.source: vlm`
/// maps a requested raise-TO amount to the nearest preset rather than typing a bet field.
#[cfg(feature = "vlm-reader")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Preset {
    Min,
    Half,
    ThreeQuarter,
    Pot,
    AllIn,
}

#[cfg(feature = "vlm-reader")]
impl Preset {
    /// the `/ground` target phrase — must match `connectors/acr-desktop/vlm/prompts/ground.md`.
    fn phrase(self) -> &'static str {
        match self {
            Preset::Min => "the Min button",
            Preset::Half => "the 1/2 pot button",
            Preset::ThreeQuarter => "the 3/4 pot button",
            Preset::Pot => "the Pot button",
            Preset::AllIn => "the All-In button",
        }
    }
}

/// Map a requested raise-TO amount to the nearest bet-size preset by pot fraction. All-in once the
/// amount reaches the hero's committable ceiling (`stack + bet`). With no pot to size against, the
/// smallest preset (Min). Buckets at the midpoints of {½, ¾, Pot} as fractions of the pot; below
/// the ½ bucket is Min.
#[cfg(feature = "vlm-reader")]
fn nearest_preset(pot: f64, to: f64, stack: Option<f64>) -> Preset {
    if let Some(s) = stack {
        if s.is_finite() && to >= s {
            return Preset::AllIn;
        }
    }
    if !pot.is_finite() || pot <= 0.0 {
        return Preset::Min;
    }
    let frac = to / pot;
    if frac >= 0.875 {
        Preset::Pot
    } else if frac >= 0.625 {
        Preset::ThreeQuarter
    } else if frac >= 0.375 {
        Preset::Half
    } else {
        Preset::Min
    }
}

/// Pick the bet-size preset for a VLM-grounded raise, or abstain. Fail-closed (money-safety): the
/// pot AND the hero's committable ceiling (`stack + bet`) must read — the pot sizes the preset and
/// the ceiling detects an all-in. When either is unreadable this is an `Err` (the geometry path
/// refuses the same way), never a silent default to the smallest bet.
#[cfg(feature = "vlm-reader")]
fn vlm_raise_preset(before: &Value, hero: &str, size: f64) -> Result<Preset, String> {
    let pot = FrameState::parse(before)
        .pot
        .ok_or("vlm raise needs the pot to size against, which did not read")?;
    let ceiling = raise_ceiling(before, hero).ok_or(
        "vlm raise needs the hero's stack + current bet to detect all-in, which did not read",
    )?;
    Ok(nearest_preset(pot, size, Some(ceiling)))
}

/// Turn a grounding result into the click, or abstain. `grounded` is the sidecar's pixel point (when
/// it found the target); `fallback` is the connector's optional geometry target for this action. A
/// found point clicks there (the sidecar already rescaled to px); otherwise the geometry fallback
/// clicks its centre; with NEITHER this is an `Err` — the act op abstains (money-safety: never a
/// wild or guessed click).
#[cfg(feature = "vlm-reader")]
fn ground_to_action(
    grounded: Option<[f64; 2]>,
    fallback: Option<&RegionInfo>,
    which: &str,
) -> Result<PlannedAction, String> {
    if let Some([x, y]) = grounded {
        return Ok(PlannedAction::Click {
            x: x.round() as u32,
            y: y.round() as u32,
            button: MouseButton::Left,
        });
    }
    if let Some(r) = fallback {
        let (x, y) = center(r);
        return Ok(PlannedAction::Click {
            x,
            y,
            button: MouseButton::Left,
        });
    }
    Err(format!(
        "vlm could not ground `{which}` and no geometry fallback is configured — abstaining"
    ))
}

/// Verify-after-act for `control.source: vlm`. The primary signal is the action bar clearing (it is
/// no longer hero's turn); a finished hand also confirms. When the turn signal is not read, fall
/// back to a positive, move-consistent change (chips committed, street advanced, hole cards gone) —
/// as [`verify_advanced`] but WITHOUT the exact-chip match: a preset raise commits the client's
/// preset amount, not the requested size, so only a rise is assertable. An unchanged, still-hero's-
/// turn re-read is NotAdvanced → the op halts, never assumes success.
#[cfg(feature = "vlm-reader")]
fn verify_vlm_act(before: &Value, after: &Value, mv: &Move, hero: &str) -> VerifyOutcome {
    use VerifyOutcome::{Advanced, NotAdvanced};
    let board_grew = arr_len(after, "board") > arr_len(before, "board");
    let bet_rose = match (hero_num(before, hero, "bet"), hero_num(after, hero, "bet")) {
        (Some(b0), Some(b1)) => (b1 * 100.0).round() > (b0 * 100.0).round(),
        _ => false,
    };
    let stack_fell = match (
        hero_num(before, hero, "stack"),
        hero_num(after, hero, "stack"),
    ) {
        (Some(s0), Some(s1)) => (s1 * 100.0).round() < (s0 * 100.0).round(),
        _ => false,
    };
    // A CHECK must be FREE (security review): if the hero's chips moved — bet rose or stack fell —
    // the click committed money (an accidental Call on the shared Check/Call region), so fail even if
    // the turn then passed. Checked BEFORE the turn-passed shortcut below, which an accidental call
    // would also trip.
    if matches!(mv, Move::Check) && (bet_rose || stack_fell) {
        return NotAdvanced(
            "vlm check NOT confirmed: the hero's chips moved — the click committed money, not a free check"
                .into(),
        );
    }
    if finished_flag(after) == Some(true) || to_act_flag(after) == Some(false) {
        return Advanced;
    }
    match mv {
        // A RAISE must move the hero's own chips (security review, insufficient-action-verification):
        // `board_grew` alone is NOT proof a raise committed — the top guard already accepts the
        // turn passing / hand finishing, so the remaining positive signal for a raise is the hero's
        // committed bet actually rising. Accepting a street change alone could pass a mis-sized or
        // no-op click as a confirmed raise.
        Move::RaiseTo(_) => {
            if bet_rose {
                Advanced
            } else {
                NotAdvanced(
                    "vlm raise not confirmed: still hero's turn and the hero's committed bet did not rise"
                        .into(),
                )
            }
        }
        Move::Call => {
            if bet_rose || board_grew {
                Advanced
            } else {
                NotAdvanced(
                    "vlm call not confirmed: still hero's turn, no chips committed or street change"
                        .into(),
                )
            }
        }
        Move::Check => {
            if board_grew {
                Advanced
            } else {
                NotAdvanced("vlm check not confirmed: still hero's turn".into())
            }
        }
        Move::Fold => {
            let hole_gone = arr_len(before, "hole") > 0
                && arr_len(after, "hole") == 0
                && after.get("hole_abstained").is_none();
            if hole_gone {
                Advanced
            } else {
                NotAdvanced("vlm fold not confirmed: still in the hand".into())
            }
        }
    }
}

#[cfg(test)]
mod shape_tests {
    use super::*;

    #[test]
    fn from_transport_honors_the_per_reader_incomplete_opt_in() {
        // Wiring regression (PR #110): the optional italic/upright readers must pass the connector's
        // `*_allow_incomplete` flag through to DigitReader::load. The ACR spin pot dir is incomplete,
        // so from_transport must FAIL to build the italic reader without the opt-in and SUCCEED with
        // it — proving the YAML flag reaches icfg.allow_incomplete (the live spin connectors depend
        // on this, and nothing else in the suite loads a reader through from_transport).
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crate dir has a parent (the repo root)");
        let digits = root.join("connectors/acr-desktop/templates/digits");
        let pot = root.join("connectors/acr-desktop/templates/pot_digits");
        if !digits.is_dir() || !pot.is_dir() {
            return; // templates not present in this build tree — don't false-fail
        }
        let make = |opt_in: bool| {
            let m = json!({
                "numbers": {
                    "digits_dir": digits.to_str().unwrap(),
                    "italic_digits_dir": pot.to_str().unwrap(),
                    "italic_threshold": 0.85,
                    "italic_allow_incomplete": opt_in,
                }
            });
            StateReader::from_transport(m.as_object().unwrap(), "spin-test")
        };
        let without = make(false);
        assert!(
            without.is_err(),
            "the incomplete pot reader must be refused without the opt-in"
        );
        let with = make(true);
        assert!(
            with.is_ok(),
            "the opt-in must let the incomplete pot reader build: {:?}",
            with.err()
        );
    }

    #[test]
    #[cfg(not(feature = "neural-reader"))]
    fn from_transport_refuses_neural_engine_without_the_feature() {
        // A build without `neural-reader` that is handed `cards.engine: neural` must REFUSE to
        // load, not silently fall back to the bare template reader. The template reader has no
        // corroboration or stability safety and is exactly the reader with known confident-wrong
        // board reads; an operator who chose `neural` for its guards would otherwise get the
        // unguarded reader on real money with only a stderr line to warn them. The default and
        // release builds have no `neural-reader` feature, so this is the live-path case.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crate dir has a parent (the repo root)");
        let ranks = root.join("connectors/acr-desktop/templates/ranks");
        let suits = root.join("connectors/acr-desktop/templates/suits");
        if !ranks.is_dir() || !suits.is_dir() {
            return; // templates not present in this build tree — don't false-fail
        }
        let m = json!({
            "cards": {
                "engine": "neural",
                "model": "cards.onnx",
                "ranks_dir": ranks.to_str().unwrap(),
                "suits_dir": suits.to_str().unwrap(),
                "hole_band": [594, 548, 134, 72],
                "board_band": [432, 320, 412, 110],
            },
            "hole": ["hole1", "hole2"],
            "board": ["board1", "board2", "board3", "board4", "board5"],
        });
        let got = StateReader::from_transport(m.as_object().unwrap(), "t");
        let refused = matches!(&got, Err(e) if e.contains("neural-reader"));
        assert!(
            refused,
            "a feature-off build must refuse cards.engine: neural, not fall back (err: {:?})",
            got.err()
        );
    }

    #[test]
    fn shape_players_maps_seats_and_nulls() {
        let numbers = json!({
            "p1_stack": {"value": 20.0, "reliable": true},
            "p2_stack": {"value": null, "reliable": false}
        });
        let seats = vec![
            SeatCfg {
                id: "1".into(),
                stack_slot: "p1_stack".into(),
                bet_slot: None,
                active_slot: None,
            },
            SeatCfg {
                id: "2".into(),
                stack_slot: "p2_stack".into(),
                bet_slot: None,
                active_slot: None,
            },
        ];
        assert_eq!(
            shape_players(&numbers, &seats),
            json!([
                {"id": "1", "stack": 20.0, "bet": null},
                {"id": "2", "stack": null, "bet": null}
            ])
        );
    }

    #[test]
    fn shape_card_group_skips_unread() {
        let cards = json!({
            "hole1": {"rank": "4", "suit": "h", "code": "4h"},
            "hole2": {"error": "slot out of frame bounds"}
        });
        assert_eq!(
            shape_card_group(&cards, &["hole1".into(), "hole2".into()]),
            json!(["4h"])
        );
    }

    /// a seat crop where the top `bright_rows` of `h` rows are card-bright and the rest felt-dark.
    fn seat_crop(w: u32, h: u32, bright_rows: u32) -> GrayImage {
        let mut c = GrayImage::from_pixel(w, h, image::Luma([40u8]));
        for y in 0..bright_rows.min(h) {
            for x in 0..w {
                c.put_pixel(x, y, image::Luma([200u8]));
            }
        }
        c
    }

    #[test]
    fn shape_seat_active_reads_dealt_in() {
        // two face-down cards cover the whole hole-card region → card-bright throughout.
        let crop = GrayImage::from_pixel(60, 40, image::Luma([200u8]));
        assert_eq!(shape_seat_active(&crop), Some(true));
    }

    #[test]
    fn shape_seat_active_reads_folded() {
        // mucked/empty seat → only the dark felt remains.
        let crop = GrayImage::from_pixel(60, 40, image::Luma([40u8]));
        assert_eq!(shape_seat_active(&crop), Some(false));
    }

    #[test]
    fn shape_seat_active_ambiguous_is_null() {
        // ~35% card-bright coverage sits in the dead-zone → withheld (never a confident wrong flag).
        let crop = seat_crop(60, 40, 14);
        assert_eq!(shape_seat_active(&crop), None);
    }

    #[test]
    fn button_seat_nearest_anchor() {
        let t = json!({"dealer": {"found": true, "x": 100, "y": 100}});
        let anchors = vec![("1".into(), (100, 90)), ("2".into(), (500, 500))];
        assert_eq!(button_seat(&t, "dealer", &anchors, 1000), Some("1".into()));
    }

    #[test]
    fn button_seat_ambiguous_is_none() {
        let t = json!({"dealer": {"found": true, "x": 300, "y": 100}});
        let anchors = vec![("1".into(), (100, 100)), ("2".into(), (500, 100))];
        assert_eq!(button_seat(&t, "dealer", &anchors, 1000), None);
    }

    #[test]
    fn button_seat_absent_is_none() {
        let t = json!({"dealer": {"found": false}});
        let anchors = vec![("1".into(), (100, 90))];
        assert_eq!(button_seat(&t, "dealer", &anchors, 1000), None);
    }

    #[test]
    fn read_from_emits_in_hand_only_for_active_seats() {
        // seat 1 has an `active` hole-card region (bright in the frame → dealt in); seat 2 has none
        // (stays M1-identical, no `in_hand` key).
        let reader = StateReader {
            regions: HashMap::new(),
            card_recognizer: None,
            card_slots: vec![],
            cards_engine: CardsEngine::Template,
            numbers_engine: NumbersEngine::Template,
            number_reader: None,
            number_slots: vec![],
            italic_number_reader: None,
            upright_number_reader: None,
            italic_prep: ItalicPrep::default(),
            seats: vec![
                SeatCfg {
                    id: "1".into(),
                    stack_slot: "p1_stack".into(),
                    bet_slot: None,
                    active_slot: Some(RegionInfo {
                        x: 0,
                        y: 0,
                        w: 10,
                        h: 10,
                    }),
                },
                SeatCfg {
                    id: "2".into(),
                    stack_slot: "p2_stack".into(),
                    bet_slot: None,
                    active_slot: None,
                },
            ],
            hole_slots: vec![],
            board_slots: vec![],
            ui: None,
            hero_card_slots: std::collections::HashSet::new(),
            stability: 1,
        };
        let frame = GrayImage::from_pixel(20, 20, image::Luma([200u8])); // card-bright
        let doc = reader.read_from(&frame);
        assert_eq!(doc["players"][0]["in_hand"], json!(true));
        // seat 2 has no active slot → no in_hand key at all (M1-identical).
        assert!(doc["players"][1].get("in_hand").is_none());
    }

    #[test]
    fn read_from_adds_shaped_keys_without_recognizers() {
        // a gui-free reader built headless: seats + hole group configured, no recognizers.
        let reader = StateReader {
            regions: HashMap::new(),
            card_recognizer: None,
            card_slots: vec![],
            cards_engine: CardsEngine::Template,
            numbers_engine: NumbersEngine::Template,
            number_reader: None,
            number_slots: vec![],
            italic_number_reader: None,
            upright_number_reader: None,
            italic_prep: ItalicPrep::default(),
            seats: vec![
                SeatCfg {
                    id: "1".into(),
                    stack_slot: "p1_stack".into(),
                    bet_slot: None,
                    active_slot: None,
                },
                SeatCfg {
                    id: "2".into(),
                    stack_slot: "p2_stack".into(),
                    bet_slot: None,
                    active_slot: None,
                },
            ],
            hole_slots: vec!["hole1".into(), "hole2".into()],
            board_slots: vec![],
            hero_card_slots: std::collections::HashSet::new(),
            stability: 1,
            ui: None,
        };
        let doc = reader.read_from(&GrayImage::new(1, 1));
        // players assembled from (absent) numbers -> null stacks, never fabricated
        assert_eq!(
            doc["players"],
            json!([
                {"id": "1", "stack": null, "bet": null},
                {"id": "2", "stack": null, "bet": null}
            ])
        );
        // hole group over (absent) cards -> empty, never a bogus code
        assert_eq!(doc["hole"], json!([]));
        // board not configured -> key omitted
        assert!(doc.get("board").is_none());
    }
}

#[cfg(test)]
mod ui_tests {
    use super::*;
    use image::Luma;
    use std::collections::HashMap;

    fn r(x: u32, y: u32, w: u32, h: u32) -> RegionInfo {
        RegionInfo { x, y, w, h }
    }

    /// action-bar template: dark field, bright lower half.
    fn bar() -> GrayImage {
        let mut t = GrayImage::from_pixel(10, 10, Luma([20]));
        for y in 5..10 {
            for x in 0..10 {
                t.put_pixel(x, y, Luma([235]));
            }
        }
        t
    }

    /// finished-banner template: dark field, bright TOP half (distinct from the action bar).
    fn banner() -> GrayImage {
        let mut t = GrayImage::from_pixel(10, 10, Luma([20]));
        for y in 0..5 {
            for x in 0..10 {
                t.put_pixel(x, y, Luma([235]));
            }
        }
        t
    }

    /// dealer-puck template: dark field, bright centre block.
    fn puck() -> GrayImage {
        let mut t = GrayImage::from_pixel(10, 10, Luma([20]));
        for y in 3..7 {
            for x in 3..7 {
                t.put_pixel(x, y, Luma([235]));
            }
        }
        t
    }

    /// paint a 10x10 template into the frame at (ox, oy).
    fn stamp(frame: &mut GrayImage, ox: u32, oy: u32, t: &GrayImage) {
        for yy in 0..t.height() {
            for xx in 0..t.width() {
                frame.put_pixel(ox + xx, oy + yy, *t.get_pixel(xx, yy));
            }
        }
    }

    fn matcher() -> UiMatcher {
        UiMatcher::from_templates(HashMap::from([
            ("action_bar".to_string(), bar()),
            ("finished".to_string(), banner()),
            ("dealer".to_string(), puck()),
        ]))
    }

    fn ui_reader(ui: UiConfig) -> StateReader {
        StateReader {
            regions: HashMap::new(),
            card_recognizer: None,
            card_slots: vec![],
            cards_engine: CardsEngine::Template,
            numbers_engine: NumbersEngine::Template,
            number_reader: None,
            number_slots: vec![],
            italic_number_reader: None,
            upright_number_reader: None,
            italic_prep: ItalicPrep::default(),
            seats: vec![],
            hole_slots: vec![],
            board_slots: vec![],
            hero_card_slots: std::collections::HashSet::new(),
            stability: 1,
            ui: Some(ui),
        }
    }

    /// the three slot probes with the spin seat ids; slots laid out non-overlapping on a 100x100
    /// frame (to_act @10,10; finished @30,10; seats on the y=40 row).
    fn ui_config() -> UiConfig {
        UiConfig {
            matcher: matcher(),
            threshold: DEFAULT_UI_THRESHOLD,
            button_margin: DEFAULT_BUTTON_MARGIN,
            to_act: Some(UiProbe {
                template: "action_bar".into(),
                slot: r(10, 10, 10, 10),
            }),
            finished: Some(UiProbe {
                template: "finished".into(),
                slot: r(30, 10, 10, 10),
            }),
            button: Some(ButtonProbe {
                template: "dealer".into(),
                seats: vec![
                    ("1".into(), r(10, 40, 10, 10)),
                    ("2".into(), r(30, 40, 10, 10)),
                    ("3".into(), r(50, 40, 10, 10)),
                ],
            }),
        }
    }

    #[test]
    fn read_from_emits_button_to_act_finished() {
        // the action bar is shown (to_act=true), the finished banner is NOT (finished=false,
        // the slot is featureless felt), and the dealer puck sits at seat 2 (button="2").
        let mut frame = GrayImage::from_pixel(100, 100, Luma([20]));
        stamp(&mut frame, 10, 10, &bar()); // action bar present at the to_act slot
        stamp(&mut frame, 30, 40, &puck()); // puck at seat 2 only
        let doc = ui_reader(ui_config()).read_from(&frame);
        assert_eq!(doc["to_act"], json!(true), "action bar present => to_act");
        assert_eq!(
            doc["finished"],
            json!(false),
            "no banner at the finished slot => finished:false (a real read, not null)"
        );
        assert_eq!(doc["button"], json!("2"), "puck at seat 2 => button 2");
    }

    #[test]
    fn ambiguous_button_reads_null_not_a_guess() {
        // the puck pattern appears at BOTH seat 1 and seat 2 — the reader must not guess a seat.
        let mut frame = GrayImage::from_pixel(100, 100, Luma([20]));
        stamp(&mut frame, 10, 40, &puck());
        stamp(&mut frame, 30, 40, &puck());
        let doc = ui_reader(ui_config()).read_from(&frame);
        assert_eq!(
            doc["button"],
            Value::Null,
            "two tied seats => null, never a guess"
        );
    }

    #[test]
    fn out_of_frame_slot_reads_null_not_false() {
        // the to_act slot lies off the frame: we cannot see the action bar, so to_act is NULL
        // (a safe reject), never a fabricated false.
        let mut ui = ui_config();
        ui.to_act = Some(UiProbe {
            template: "action_bar".into(),
            slot: r(95, 95, 20, 20), // 95+20 > 100 => out of bounds
        });
        let frame = GrayImage::from_pixel(100, 100, Luma([20]));
        let doc = ui_reader(ui).read_from(&frame);
        assert_eq!(doc["to_act"], Value::Null, "unseen slot => null, not false");
    }

    #[test]
    fn no_ui_section_emits_no_keys() {
        // a non-poker / card-only spec (ui: None) must be unchanged: the three keys are absent.
        let reader = StateReader {
            regions: HashMap::new(),
            card_recognizer: None,
            card_slots: vec![],
            cards_engine: CardsEngine::Template,
            numbers_engine: NumbersEngine::Template,
            number_reader: None,
            number_slots: vec![],
            italic_number_reader: None,
            upright_number_reader: None,
            italic_prep: ItalicPrep::default(),
            seats: vec![],
            hole_slots: vec![],
            board_slots: vec![],
            hero_card_slots: std::collections::HashSet::new(),
            stability: 1,
            ui: None,
        };
        let doc = reader.read_from(&GrayImage::new(4, 4));
        assert!(doc.get("to_act").is_none());
        assert!(doc.get("finished").is_none());
        assert!(doc.get("button").is_none());
    }

    /// `WhiteUpright` number slot: the white-isolation segmenter is slant-agnostic, so an upright
    /// white-on-dark number reads through a SEPARATE upright template set. Proves the dispatch plumbs
    /// `WhiteUpright` -> `upright_number_reader` (not the italic reader), and that a slot with no
    /// upright reader safe-rejects to null — never a fabricated value.
    #[test]
    fn white_upright_slot_reads_via_upright_reader() {
        use crate::connectors::digit_vision::harvest_number_white_italic;
        use image::{Rgb, RgbImage};
        // two distinct UPRIGHT white glyphs on dark felt, labelled "12": harvest and read use the same
        // templates, so this isolates the WIRING (glyph accuracy is the read_eval gate's job).
        let white = Rgb([252, 252, 252]);
        let mut c = RgbImage::from_pixel(60, 30, Rgb([8, 40, 30]));
        for y in 4..26 {
            for x in 8..11 {
                c.put_pixel(x, y, white); // thin bar -> '1'
            }
            for x in 34..50 {
                c.put_pixel(x, y, white); // wide block -> '2'
            }
        }
        let prep = ItalicPrep::default();
        let mut tmpl = Vec::new();
        harvest_number_white_italic(&c, "12", prep, &mut tmpl);
        assert!(!tmpl.is_empty(), "harvested upright glyphs");

        let slot = ("bet".to_string(), r(0, 0, 60, 30), NumStyle::WhiteUpright);
        let reader = StateReader {
            regions: HashMap::new(),
            card_recognizer: None,
            card_slots: vec![],
            cards_engine: CardsEngine::Template,
            numbers_engine: NumbersEngine::Template,
            number_reader: None,
            number_slots: vec![slot.clone()],
            italic_number_reader: None,
            upright_number_reader: Some(DigitReader::from_templates(tmpl, DigitConfig::default())),
            italic_prep: prep,
            seats: vec![],
            hole_slots: vec![],
            board_slots: vec![],
            hero_card_slots: std::collections::HashSet::new(),
            stability: 1,
            ui: None,
        };
        let doc = reader.read_from_rgb(&c);
        assert_eq!(
            doc["numbers"]["bet"]["value"],
            json!(12.0),
            "upright bet reads"
        );
        assert_eq!(doc["numbers"]["bet"]["reliable"], json!(true));

        // no upright reader configured => the SAME slot reads null (safe reject), not a wrong value.
        let no_reader = StateReader {
            regions: HashMap::new(),
            card_recognizer: None,
            card_slots: vec![],
            cards_engine: CardsEngine::Template,
            numbers_engine: NumbersEngine::Template,
            number_reader: None,
            number_slots: vec![slot],
            italic_number_reader: None,
            upright_number_reader: None,
            italic_prep: prep,
            seats: vec![],
            hole_slots: vec![],
            board_slots: vec![],
            hero_card_slots: std::collections::HashSet::new(),
            stability: 1,
            ui: None,
        };
        let doc = no_reader.read_from_rgb(&c);
        assert_eq!(
            doc["numbers"]["bet"]["value"],
            Value::Null,
            "no upright reader => null"
        );
        assert_eq!(doc["numbers"]["bet"]["reliable"], json!(false));
    }
}

#[cfg(test)]
mod observe_tests {
    use super::*;

    #[test]
    fn op_tier_is_fail_closed() {
        assert_eq!(op_tier("click"), OpTier::Commit);
        assert_eq!(op_tier("type"), OpTier::Commit);
        assert_eq!(op_tier("state"), OpTier::Read);
        assert_eq!(op_tier("find"), OpTier::Read);
        assert_eq!(op_tier("capture"), OpTier::Read);
        assert_eq!(op_tier("list"), OpTier::Read);
        assert_eq!(op_tier("scroll"), OpTier::Navigate);
        // fail-CLOSED: an unknown / future op (e.g. drag, buy_in) is a Commit, so it is
        // suppressed in restricted modes by default rather than silently executed.
        assert_eq!(op_tier("drag"), OpTier::Commit);
        assert_eq!(op_tier("buy_in"), OpTier::Commit);
        // OPERATE: `act` is a commit, so observe/dry-run suppress it (never a live move).
        assert_eq!(op_tier("act"), OpTier::Commit);
    }

    #[test]
    fn observe_only_forces_observe_over_any_mode() {
        // `observe_only: true` pins the transport to reads even if Live/DryRun is requested.
        assert_eq!(effective_mode(true, RunMode::Live), RunMode::Observe);
        assert_eq!(effective_mode(true, RunMode::DryRun), RunMode::Observe);
        // without it, the requested mode is honoured unchanged.
        assert_eq!(effective_mode(false, RunMode::Live), RunMode::Live);
        assert_eq!(effective_mode(false, RunMode::DryRun), RunMode::DryRun);
    }

    #[test]
    fn the_tracker_verdict_is_recorded_in_the_doc() {
        // advisory mode says WHY there is no hand, so the doc has to carry the verdict
        let mut tracker = HandTracker::default();
        let mut doc = json!({});
        emit_tracker(&mut doc, &mut tracker);
        assert_eq!(doc["hand"], Value::Null);
        assert!(
            matches!(
                doc["tracker"].as_str(),
                Some("no_hand" | "inconclusive" | "failed")
            ),
            "{doc}"
        );
        let mut doc = json!({"board": null});
        emit_tracker(&mut doc, &mut tracker);
        assert_eq!(doc["tracker"], json!("board_unread"));
    }

    #[test]
    fn observe_only_flag_fails_closed() {
        assert!(!observe_only_flag(&json!({}))); // absent
        assert!(!observe_only_flag(&json!({ "observe_only": false })));
        assert!(observe_only_flag(&json!({ "observe_only": true })));
        // malformed values (string, number) are treated as PINNED, never silently ignored.
        assert!(observe_only_flag(&json!({ "observe_only": "true" })));
        assert!(observe_only_flag(&json!({ "observe_only": "yes" })));
        assert!(observe_only_flag(&json!({ "observe_only": 1 })));
    }

    #[test]
    fn simulated_response_marks_simulated() {
        let r = simulated_response("click", &json!({"action": "fold"}));
        assert_eq!(r["simulated"], json!(true));
        assert_eq!(r["would"]["op"], json!("click"));
        assert_eq!(r["would"]["route"]["action"], json!("fold"));
    }

    #[test]
    fn op_tiers_gate_by_mode() {
        assert!(allowed(op_tier("state"), RunMode::Observe));
        assert!(!allowed(op_tier("scroll"), RunMode::Observe)); // observe suppresses scroll (unchanged)
        assert!(allowed(op_tier("scroll"), RunMode::DryRun)); // dry-run ALLOWS scroll-to-scan
        assert!(!allowed(op_tier("click"), RunMode::DryRun)); // dry-run suppresses commits
        assert!(allowed(op_tier("click"), RunMode::Live));
        assert!(allowed(op_tier("list"), RunMode::DryRun));
        // OPERATE: an `act` move runs only live; observe + dry-run suppress it.
        assert!(!allowed(op_tier("act"), RunMode::Observe));
        assert!(!allowed(op_tier("act"), RunMode::DryRun));
        assert!(allowed(op_tier("act"), RunMode::Live));
    }
}

#[cfg(test)]
mod operate_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    // --- pure logic: move → GUI action sequence ---------------------------------------

    fn targets() -> ControlTargets {
        // the spin3max control geometry (glance [x0,y0,x1,y1] → [x,y,w,h]).
        ControlTargets {
            fold: Some(RegionInfo {
                x: 718,
                y: 699,
                w: 187,
                h: 45,
            }),
            check: Some(RegionInfo {
                x: 910,
                y: 699,
                w: 178,
                h: 45,
            }),
            call: Some(RegionInfo {
                x: 908,
                y: 699,
                w: 180,
                h: 45,
            }),
            raise: Some(RegionInfo {
                x: 1096,
                y: 699,
                w: 180,
                h: 45,
            }),
            bet_field: Some(RegionInfo {
                x: 1176,
                y: 666,
                w: 90,
                h: 28,
            }),
        }
    }

    #[test]
    fn parse_move_reads_each_kind() {
        assert_eq!(parse_move(&json!({"move": "fold"})).unwrap(), Move::Fold);
        assert_eq!(parse_move(&json!({"move": "check"})).unwrap(), Move::Check);
        assert_eq!(parse_move(&json!({"move": "call"})).unwrap(), Move::Call);
        assert_eq!(
            parse_move(&json!({"move": "raise", "size": 60})).unwrap(),
            Move::RaiseTo(60.0)
        );
        // allin/bet map to a raise-to; a numeric string size (rendered ${num:}) is accepted.
        assert_eq!(
            parse_move(&json!({"move": "allin", "size": "40"})).unwrap(),
            Move::RaiseTo(40.0)
        );
        // a raise with no size, and an unknown move, are errors.
        assert!(parse_move(&json!({"move": "raise"})).is_err());
        assert!(parse_move(&json!({"move": "wiggle"})).is_err());
        assert!(parse_move(&json!({})).is_err());
    }

    #[test]
    fn format_bet_size_is_money_safe() {
        // signature is (raise_to, current_bet, stack_behind). The all-in ceiling = current+behind.
        // 60 in front + 40 behind ⇒ ceiling 100, so a raise-to-80 is legal and types "80".
        assert_eq!(format_bet_size(80.0, 60.0, 40.0).unwrap(), "80");
        // clamp DOWN to the all-in ceiling, never up (a larger raise-to caps at 100).
        assert_eq!(format_bet_size(120.0, 60.0, 40.0).unwrap(), "100");
        // fractional sizes format cleanly (no current bet, 10 behind).
        assert_eq!(format_bet_size(0.5, 0.0, 10.0).unwrap(), "0.5");
        assert_eq!(format_bet_size(1.25, 0.0, 10.0).unwrap(), "1.25");
        // reject a raise-to that is NOT strictly above the hero's current bet.
        assert!(format_bet_size(60.0, 60.0, 40.0).is_err());
        assert!(format_bet_size(50.0, 60.0, 40.0).is_err());
        // validation-AFTER-clamp: a raise-to that clamps DOWN to ≤ the current bet is rejected, not
        // submitted as a bogus raise (0.004 behind ⇒ ceiling 60.004 ⇒ rounds to the 60 already in).
        assert!(format_bet_size(100.0, 60.0, 0.004).is_err());
        // refuse to raise with no finite, positive stack behind.
        assert!(format_bet_size(100.0, 60.0, 0.0).is_err());
        assert!(format_bet_size(100.0, 60.0, -5.0).is_err());
        assert!(format_bet_size(100.0, 60.0, f64::INFINITY).is_err());
        // reject: NaN, infinity, and a sub-cent size that rounds to zero chips.
        assert!(format_bet_size(f64::NAN, 0.0, 100.0).is_err());
        assert!(format_bet_size(f64::INFINITY, 0.0, 100.0).is_err());
        assert!(format_bet_size(0.004, 0.0, 100.0).is_err());
    }

    #[test]
    fn plan_actions_builds_the_right_sequence() {
        // a single click at the CENTRE of each button.
        assert_eq!(
            plan_actions(&Move::Fold, &targets(), None).unwrap(),
            vec![PlannedAction::Click {
                x: 811,
                y: 721,
                button: MouseButton::Left
            }]
        );
        assert_eq!(
            plan_actions(&Move::Call, &targets(), None).unwrap(),
            vec![PlannedAction::Click {
                x: 998,
                y: 721,
                button: MouseButton::Left
            }]
        );
        // a raise = click bet_field centre → type the size → click raise centre.
        assert_eq!(
            plan_actions(&Move::RaiseTo(60.0), &targets(), Some("60")).unwrap(),
            vec![
                PlannedAction::Click {
                    x: 1221,
                    y: 680,
                    button: MouseButton::Left
                },
                PlannedAction::Type { text: "60".into() },
                PlannedAction::Click {
                    x: 1186,
                    y: 721,
                    button: MouseButton::Left
                },
            ]
        );
        // an unconfigured target is an error (no wild click).
        let bare = ControlTargets::default();
        assert!(plan_actions(&Move::Fold, &bare, None).is_err());
        assert!(plan_actions(&Move::RaiseTo(60.0), &bare, Some("60")).is_err());
    }

    // --- verify-after-act -------------------------------------------------------------

    fn na(o: &VerifyOutcome) -> bool {
        matches!(o, VerifyOutcome::NotAdvanced(_))
    }

    #[test]
    fn verify_raise_confirms_only_when_the_bet_lands() {
        let before = json!({"players": [{"id": "1", "stack": 100.0, "bet": 0.0}]});
        let landed = json!({"players": [{"id": "1", "stack": 40.0, "bet": 60.0}]});
        assert_eq!(
            verify_advanced(&before, &landed, &Move::RaiseTo(60.0), "1", 0.5),
            VerifyOutcome::Advanced
        );
        // an UNREADABLE bet after the raise cannot confirm → failure, never a guess.
        let unreadable = json!({"players": [{"id": "1", "stack": null, "bet": null}]});
        assert!(na(&verify_advanced(
            &before,
            &unreadable,
            &Move::RaiseTo(60.0),
            "1",
            0.5
        )));
        // the click did not land (bet unchanged, far from the ask) → failure.
        assert!(na(&verify_advanced(
            &before,
            &before,
            &Move::RaiseTo(60.0),
            "1",
            0.5
        )));
        // an INCREASED but WRONG amount (bet rose to 40, but the raise-to was 60) must NOT verify —
        // a rise alone is not enough; it must match the typed amount within tol (security review).
        let wrong = json!({"players": [{"id": "1", "stack": 60.0, "bet": 40.0}]});
        assert!(na(&verify_advanced(
            &before,
            &wrong,
            &Move::RaiseTo(60.0),
            "1",
            0.5
        )));
    }

    #[test]
    fn verify_call_check_fold_signals() {
        let p0 = json!({"players": [{"id": "1", "stack": 100.0, "bet": 10.0}], "board": [], "hole": ["Ah", "Kd"]});
        // call: hero bet grew.
        let called = json!({"players": [{"id": "1", "stack": 50.0, "bet": 60.0}], "board": []});
        assert_eq!(
            verify_advanced(&p0, &called, &Move::Call, "1", 0.5),
            VerifyOutcome::Advanced
        );
        // call: the street advanced (a board card appeared).
        let street = json!({"players": [{"id": "1", "stack": 50.0, "bet": 0.0}], "board": ["2c", "7d", "9h"]});
        assert_eq!(
            verify_advanced(&p0, &street, &Move::Call, "1", 0.5),
            VerifyOutcome::Advanced
        );
        // call: nothing changed → failure.
        assert!(na(&verify_advanced(&p0, &p0, &Move::Call, "1", 0.5)));

        // check: the turn passed (action-bar template, once captured).
        let passed = json!({"to_act": false, "players": [{"id": "1", "stack": 100.0, "bet": 10.0}], "board": []});
        assert_eq!(
            verify_advanced(&p0, &passed, &Move::Check, "1", 0.5),
            VerifyOutcome::Advanced
        );
        // check: no signal → failure (fail-closed until the turn template lands).
        assert!(na(&verify_advanced(&p0, &p0, &Move::Check, "1", 0.5)));

        // fold: the hero's hole cards left the table.
        let folded =
            json!({"players": [{"id": "1", "stack": 100.0, "bet": 10.0}], "board": [], "hole": []});
        assert_eq!(
            verify_advanced(&p0, &folded, &Move::Fold, "1", 0.5),
            VerifyOutcome::Advanced
        );
        assert!(na(&verify_advanced(&p0, &p0, &Move::Fold, "1", 0.5)));

        // a finished hand is always "advanced", for any move.
        let done = json!({"finished": true});
        assert_eq!(
            verify_advanced(&p0, &done, &Move::Fold, "1", 0.5),
            VerifyOutcome::Advanced
        );
    }

    #[test]
    fn an_unknown_board_is_never_acted_on_or_tracked() {
        assert!(can_act_now(&json!({"to_act": true, "board": null})).is_err());
        assert!(can_act_now(&json!({"to_act": true, "board": []})).is_ok());
        let mut tracker = HandTracker::default();
        let preflop = shaped_preflop(100.0, 0.0, 95.0, 5.0, 90.0, 10.0, 15.0);
        let mut first = preflop.clone();
        emit_tracker(&mut first, &mut tracker);
        assert_eq!(first["hand"], json!("1"));
        let mut gapped = preflop.clone();
        gapped["board"] = Value::Null;
        emit_tracker(&mut gapped, &mut tracker);
        assert_eq!(gapped["hand"], Value::Null);
        assert_eq!(gapped["actions"], json!([]));
        assert!(!act_outcome_ok(tracker.last_outcome()));
        // the hand is still there once the board reads again
        let mut again = preflop.clone();
        emit_tracker(&mut again, &mut tracker);
        assert_eq!(again["hand"], json!("1"));
    }

    #[test]
    fn can_act_now_refuses_only_a_visible_not_our_turn() {
        assert!(can_act_now(&json!({"to_act": false})).is_err());
        assert!(can_act_now(&json!({"to_act": true})).is_ok());
        assert!(can_act_now(&json!({})).is_ok()); // unknown turn → proceed (verify still gates)
    }

    #[test]
    fn parse_control_reads_targets_hero_and_tol() {
        let tr = json!({
            "seats": [{"id": "1"}, {"id": "2"}],
            "control": {
                "verify_tol": 1.0,
                "targets": {"fold": [718, 699, 187, 45], "bet_field": [1176, 666, 90, 28]}
            }
        });
        let (ctl, hero, tol, source) = parse_control(tr.as_object().unwrap(), "t").unwrap();
        let ctl = ctl.unwrap();
        assert_eq!(center(ctl.fold.as_ref().unwrap()), (811, 721));
        assert!(ctl.check.is_none());
        assert_eq!(hero, "1"); // default = first seat
        assert_eq!(tol, 1.0);
        assert!(matches!(source, ControlSource::Geometry)); // default source
                                                            // no control section ⇒ read-only (None), hero defaults to the first seat.
        let (none, hero2, _, _) =
            parse_control(json!({"seats": [{"id": "3"}]}).as_object().unwrap(), "t").unwrap();
        assert!(none.is_none());
        assert_eq!(hero2, "3");
    }

    #[cfg(feature = "vnc")]
    #[test]
    fn host_is_trusted_local_gates_cleartext_vnc() {
        // loopback / private / link-local (incl. the lab's docker bridge) are safe for cleartext.
        for h in [
            "localhost",
            "127.0.0.1",
            "10.1.2.3",
            "172.19.0.3",
            "192.168.1.5",
            "169.254.0.1",
            "::1",
            "[::1]",
            "fe80::1",
            "fc00::1",
        ] {
            assert!(host_is_trusted_local(h), "{h} should be trusted-local");
        }
        // public / unclassifiable hosts are NOT trusted — they need `insecure: true`.
        for h in ["8.8.8.8", "203.0.113.5", "vnc.example.com"] {
            assert!(!host_is_trusted_local(h), "{h} must not be trusted-local");
        }
    }

    // --- integration: the `act` op drives the backend AND fails closed when unverifiable ----

    #[derive(Default)]
    struct Record {
        clicks: Vec<(u32, u32)>,
        typed: Vec<String>,
    }

    struct RecordingBackend {
        rec: Arc<Mutex<Record>>,
    }

    impl GuiBackend for RecordingBackend {
        fn capture_rgb(&mut self) -> Result<RgbImage, String> {
            Ok(RgbImage::new(2, 2))
        }
        fn save_debug_capture(&mut self) -> Result<String, String> {
            Ok("test".into())
        }
        fn click_at(&mut self, x: u32, y: u32, _b: MouseButton) -> Result<(), String> {
            self.rec.lock().unwrap().clicks.push((x, y));
            Ok(())
        }
        fn type_text(&mut self, text: &str) -> Result<(), String> {
            self.rec.lock().unwrap().typed.push(text.to_string());
            Ok(())
        }
        fn scroll(&mut self, _d: ScrollDir, _a: u32) -> Result<(), String> {
            Ok(())
        }
        fn prepare_template(
            &mut self,
            _alias: &str,
            _file: &str,
            _region: Option<(u32, u32, u32, u32)>,
            _mode: MatchMode,
        ) -> Result<(), String> {
            Ok(())
        }
        fn find_template(&mut self, _p: f32, _a: &str) -> Result<Option<(u32, u32, f32)>, String> {
            Ok(None)
        }
    }

    fn headless_reader() -> StateReader {
        StateReader {
            regions: HashMap::new(),
            card_recognizer: None,
            card_slots: vec![],
            cards_engine: CardsEngine::Template,
            numbers_engine: NumbersEngine::Template,
            number_reader: None,
            number_slots: vec![],
            italic_number_reader: None,
            upright_number_reader: None,
            italic_prep: ItalicPrep::default(),
            seats: vec![SeatCfg {
                id: "1".into(),
                stack_slot: "p1_stack".into(),
                bet_slot: Some("p1_bet".into()),
                active_slot: None,
            }],
            hole_slots: vec![],
            board_slots: vec![],
            hero_card_slots: std::collections::HashSet::new(),
            stability: 1,
            ui: None,
        }
    }

    // --- reader.source: vlm (Task 3) ------------------------------------------------------

    #[cfg(not(feature = "vlm-reader"))]
    #[test]
    fn vlm_source_without_feature_refuses_to_load() {
        // A `reader.source: vlm` spec on a build without the feature must refuse to load and name
        // the feature — never silently fall back to the template reader for a money read.
        let spec = ConnectorSpec {
            name: "t".into(),
            raw: json!({"transport": {"reader": {"source": "vlm", "calibration": "x"}}}),
            ..Default::default()
        };
        let err = DesktopTransport::build(&spec, RunMode::Observe)
            .err()
            .expect("source: vlm without the feature must refuse to load");
        assert!(
            err.contains("vlm-reader"),
            "refusal must name the feature, got: {err}"
        );
    }

    #[cfg(feature = "vlm-reader")]
    const KNOWN_POT: f64 = 1.5;

    #[cfg(feature = "vlm-reader")]
    fn known_doc() -> Value {
        json!({
            "players": [{"id": "1", "stack": 10.0, "bet": 0.5, "in_hand": true}],
            "board": ["3h", "Kc", "Qc"],
            "hole": ["Ah", "Ad"],
            "numbers": {"pot": {"value": KNOWN_POT}},
            "button": "1"
        })
    }

    #[cfg(feature = "vlm-reader")]
    #[derive(Clone, Debug)]
    enum StubResp {
        Ok(String),
        Status(u16),
        Timeout,
        ConnRefused,
    }

    /// A one-shot loopback HTTP stub standing in for the sidecar; returns the base URL the client
    /// POSTs `/read` to. `ConnRefused` binds a port then frees it so the connect is refused.
    #[cfg(feature = "vlm-reader")]
    fn stub_sidecar(resp: StubResp) -> String {
        use std::io::{Read, Write};
        if let StubResp::ConnRefused = resp {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = l.local_addr().unwrap();
            drop(l);
            return format!("http://{addr}");
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf); // drain the request (small body)
                match resp {
                    StubResp::Ok(doc) => {
                        let body = format!("{{\"doc\":{doc}}}");
                        let out = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                             Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(out.as_bytes());
                    }
                    StubResp::Status(code) => {
                        let out = format!(
                            "HTTP/1.1 {code} ERR\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                        let _ = stream.write_all(out.as_bytes());
                    }
                    // never answer within the client's timeout
                    StubResp::Timeout => std::thread::sleep(std::time::Duration::from_secs(3)),
                    StubResp::ConnRefused => unreachable!(),
                }
            }
        });
        format!("http://{addr}")
    }

    #[cfg(feature = "vlm-reader")]
    fn vlm_transport(endpoint: String, timeout: std::time::Duration) -> DesktopTransport {
        let rec = Arc::new(Mutex::new(Record::default()));
        let backend = Box::new(RecordingBackend { rec });
        DesktopTransport::for_test_vlm(backend, headless_reader(), endpoint, "x".into(), timeout)
    }

    #[cfg(feature = "vlm-reader")]
    #[test]
    fn vlm_read_feeds_frame_state() {
        // the sidecar's canned M1 doc flows through the state op into FrameState::parse unchanged.
        let addr = stub_sidecar(StubResp::Ok(known_doc().to_string()));
        let mut t = vlm_transport(addr, std::time::Duration::from_secs(2));
        let doc = t.call(&json!({"op": "state"}), &Vars::new()).unwrap();
        let st = FrameState::parse(&doc);
        assert_eq!(st.pot, Some(KNOWN_POT));
        assert_eq!(st.board.len(), 3);
    }

    #[cfg(feature = "vlm-reader")]
    #[test]
    fn vlm_sidecar_down_abstains() {
        // a down / erroring / slow sidecar fails the state op closed — never a template-derived doc.
        for resp in [
            StubResp::ConnRefused,
            StubResp::Status(503),
            StubResp::Timeout,
        ] {
            let addr = stub_sidecar(resp.clone());
            let mut t = vlm_transport(addr, std::time::Duration::from_millis(400));
            let r = t.call(&json!({"op": "state"}), &Vars::new());
            assert!(r.is_err(), "sidecar {resp:?} must fail closed, got {r:?}");
        }
    }

    #[cfg(feature = "vlm-reader")]
    #[test]
    fn vlm_endpoint_must_be_loopback() {
        // the frame (hole cards + stacks) and the token go to this endpoint — a non-loopback,
        // non-http, or userinfo-bearing URL must refuse to load, never exfiltrate.
        for bad in [
            "http://evil.example.com:8807",
            "http://10.0.0.5:8807",
            "https://127.0.0.1:8807",
            "http://user:pass@127.0.0.1:8807",
        ] {
            let spec = ConnectorSpec {
                name: "t".into(),
                raw: json!({"transport": {"reader":
                    {"source": "vlm", "calibration": "x", "endpoint": bad}}}),
                ..Default::default()
            };
            let err = DesktopTransport::build(&spec, RunMode::Observe)
                .err()
                .unwrap_or_else(|| panic!("endpoint {bad} must be refused"));
            assert!(err.contains("loopback"), "{bad}: {err}");
        }
    }

    #[test]
    fn act_raise_fails_closed_when_the_stack_is_unreadable() {
        let rec = Arc::new(Mutex::new(Record::default()));
        let backend = Box::new(RecordingBackend { rec: rec.clone() });
        let mut t = DesktopTransport::for_test(
            backend,
            headless_reader(),
            Some(targets()),
            "1".into(),
            0.5,
        );

        let r = t.call(
            &json!({"op": "act", "move": "raise", "size": 60}),
            &Vars::new(),
        );

        // the headless reader cannot read the hero's stack/bet, so the raise cannot be sized against
        // the chips in front/behind — it fails BEFORE any GUI action (never half-type a bet we could
        // not size). The click sequence itself is covered by `plan_actions_builds_the_right_sequence`.
        assert!(
            r.is_err(),
            "a raise with an unreadable stack must fail, got {r:?}"
        );
        let g = rec.lock().unwrap();
        assert!(
            g.clicks.is_empty(),
            "no click before a sizeable stack is read"
        );
        assert!(
            g.typed.is_empty(),
            "no bet typed before a sizeable stack is read"
        );
    }

    #[test]
    fn act_without_a_control_section_is_an_error() {
        let rec = Arc::new(Mutex::new(Record::default()));
        let backend = Box::new(RecordingBackend { rec: rec.clone() });
        let mut t = DesktopTransport::for_test(backend, headless_reader(), None, "1".into(), 0.5);
        let r = t.call(&json!({"op": "act", "move": "fold"}), &Vars::new());
        assert!(r.is_err());
        // nothing was clicked — a read-only connector never operates.
        assert!(rec.lock().unwrap().clicks.is_empty());
    }

    #[test]
    fn act_is_suppressed_in_observe_mode() {
        let rec = Arc::new(Mutex::new(Record::default()));
        let backend = Box::new(RecordingBackend { rec: rec.clone() });
        let mut t = DesktopTransport::for_test(
            backend,
            headless_reader(),
            Some(targets()),
            "1".into(),
            0.5,
        );
        t.mode = RunMode::Observe;
        let r = t
            .call(&json!({"op": "act", "move": "fold"}), &Vars::new())
            .unwrap();
        assert_eq!(r["simulated"], json!(true));
        // observe mode never touches the backend.
        assert!(rec.lock().unwrap().clicks.is_empty());
    }

    /// Fail-closed (security review #2): with the action-log synthesizer active, `do_act` must not
    /// operate on a frame whose `hand` is null — a null hand means the frame did not reconcile with
    /// the felt (or no clean hand is tracked), so acting on it would act on a stale/contradicted log.
    #[test]
    fn act_refuses_on_null_hand_with_tracker() {
        let rec = Arc::new(Mutex::new(Record::default()));
        let backend = Box::new(RecordingBackend { rec: rec.clone() });
        // tracker configured + a headless reader (no hole cards) ⇒ emit_tracker sets hand = null.
        let mut t = DesktopTransport::for_test_tracked(
            backend,
            headless_reader(),
            Some(targets()),
            "1".into(),
            0.5,
            Some(HandTracker::default()),
        );
        let r = t.call(&json!({"op": "act", "move": "fold"}), &Vars::new());
        assert!(r.is_err(), "acting on a null (unreconciled) hand must fail");
        // and NOTHING was clicked — fail-closed before any GUI action.
        assert!(rec.lock().unwrap().clicks.is_empty());
    }

    /// The act path proceeds ONLY on a positively reconciled hand in play (NewHand/Reconciled) —
    /// never on an inconclusive/failed/no-hand frame (security review #2/#3).
    #[test]
    fn act_outcome_policy_is_positive_reconciliation_only() {
        assert!(act_outcome_ok(FrameOutcome::Reconciled));
        assert!(act_outcome_ok(FrameOutcome::NewHand));
        assert!(!act_outcome_ok(FrameOutcome::Inconclusive));
        assert!(!act_outcome_ok(FrameOutcome::Failed));
        assert!(!act_outcome_ok(FrameOutcome::NoHand));
    }

    // ---- TOCTOU act-binding (bind the click to the decided hand/action count) ----

    // args: decided_hand, decided_actions, decided_board(len) | cur_hand, cur_actions, cur_board(len)
    #[test]
    fn act_binding_refuses_when_the_hand_advanced() {
        // decided on hand 5 at 3 actions preflop; the fresh frame is a NEW hand ⇒ refuse (no click).
        assert!(act_binding_check(Some("5"), Some("3"), Some("0"), Some("6"), 3, 0).is_err());
    }

    #[test]
    fn act_binding_refuses_when_an_action_intervened() {
        // same hand/street, but another seat acted in the gap (count 3 → 4) ⇒ refuse.
        assert!(act_binding_check(Some("5"), Some("3"), Some("0"), Some("5"), 4, 0).is_err());
    }

    #[test]
    fn act_binding_refuses_when_the_street_advanced() {
        // the reviewer's TOCTOU: decided preflop (board 0) at 3 actions; the fresh frame is the
        // FLOP (board 3) with the SAME hand id AND the SAME action count (a missed street-closing
        // action) ⇒ the action-count check alone would pass, so the board/street binding must
        // refuse.
        assert!(act_binding_check(Some("5"), Some("3"), Some("0"), Some("5"), 3, 3).is_err());
    }

    #[test]
    fn act_binding_allows_the_exact_decided_spot() {
        assert!(act_binding_check(Some("5"), Some("3"), Some("0"), Some("5"), 3, 0).is_ok());
    }

    #[test]
    fn act_binding_fails_closed_without_a_clean_start_hand() {
        // decided markers present but the fresh frame has no reconciled hand id ⇒ refuse.
        assert!(act_binding_check(Some("5"), Some("3"), Some("0"), None, 0, 0).is_err());
    }

    #[test]
    fn act_binding_fails_closed_on_an_unparsable_decided_count() {
        assert!(act_binding_check(Some("5"), Some("x"), Some("0"), Some("5"), 3, 0).is_err());
    }

    #[test]
    fn act_binding_fails_closed_on_an_unparsable_decided_board() {
        assert!(act_binding_check(Some("5"), Some("3"), Some("x"), Some("5"), 3, 0).is_err());
    }

    #[test]
    fn act_binding_is_inert_without_decided_markers() {
        // older/other codecs don't stamp the markers ⇒ the gate must not change behaviour.
        assert!(act_binding_check(None, None, None, Some("5"), 3, 0).is_ok());
        assert!(act_binding_check(None, None, None, None, 0, 0).is_ok());
    }

    // ---- M2 action-log synthesis wiring (state op) ----

    /// one shaped preflop doc in exactly the shape `read_from` produces (players + hole + board +
    /// numbers + button), so the parse path is tested against the real M1 contract.
    fn shaped_preflop(s1: f64, b1: f64, s2: f64, b2: f64, s3: f64, b3: f64, pot: f64) -> Value {
        json!({
            "players": [
                {"id": "1", "stack": s1, "bet": b1, "in_hand": true},
                {"id": "2", "stack": s2, "bet": b2, "in_hand": true},
                {"id": "3", "stack": s3, "bet": b3, "in_hand": true},
            ],
            "hole": ["Ah", "Kd"],
            "board": [],
            "numbers": {
                "pot": {"value": pot, "text": "", "reliable": true},
                "sb": {"value": 5.0, "text": "", "reliable": true},
                "bb": {"value": 10.0, "text": "", "reliable": true},
            },
            "button": "1",
        })
    }

    #[test]
    fn frame_state_parse_reads_the_shaped_doc() {
        let doc = json!({
            "players": [
                {"id": "1", "stack": 200.0, "bet": 0.0, "in_hand": true},
                {"id": "2", "stack": 95.0, "bet": 5.0},
            ],
            "hole": ["Ah", "Kd"],
            "board": ["2c", "7d", "9h"],
            "numbers": {
                "pot": {"value": 15.0, "reliable": true},
                "sb": {"value": 5.0, "reliable": true},
                "bb": {"value": 10.0, "reliable": true},
            },
            "button": "1",
        });
        let fs = FrameState::parse(&doc);
        assert_eq!(fs.seats.len(), 2);
        assert_eq!(fs.seats[0].id, "1");
        assert_eq!(fs.seats[0].stack, Some(200.0));
        assert_eq!(fs.seats[0].bet, Some(0.0));
        assert_eq!(fs.seats[0].in_hand, Some(true));
        // seat 2 has no in_hand key → None (unknown), never a fabricated flag.
        assert_eq!(fs.seats[1].in_hand, None);
        assert_eq!(fs.hole, vec!["Ah".to_string(), "Kd".to_string()]);
        assert_eq!(
            fs.board,
            vec!["2c".to_string(), "7d".to_string(), "9h".to_string()]
        );
        assert_eq!(fs.pot, Some(15.0));
        assert_eq!(fs.sb, Some(5.0));
        assert_eq!(fs.bb, Some(10.0));
        assert_eq!(fs.ante, None); // unconfigured slot → None
        assert_eq!(fs.button.as_deref(), Some("1"));
    }

    #[test]
    fn emit_tracker_completes_a_hand_over_a_frame_sequence() {
        let mut tracker = HandTracker::default();
        // frame 1: a clean preflop (start stacks 200 / 100 / 100) begins the hand.
        let mut d1 = shaped_preflop(200.0, 0.0, 95.0, 5.0, 90.0, 10.0, 15.0);
        emit_tracker(&mut d1, &mut tracker);
        assert_eq!(d1["hand"], json!("1"));
        assert_eq!(d1["actions"], json!([]));
        // frame 2: seat 3 opens to 60 (stack 90→40, pot 65) — chip-consistent, so the gate advances.
        let mut d2 = shaped_preflop(200.0, 0.0, 95.0, 5.0, 40.0, 60.0, 65.0);
        emit_tracker(&mut d2, &mut tracker);
        assert_eq!(d2["hand"], json!("1"));
        assert_eq!(
            d2["actions"],
            json!([{"player": "3", "street": 0, "kind": "raise", "to": 60.0}])
        );
        // Pre-blind stacks go under `start_stack` (the key the codec maps); the LIVE `stack` read is
        // PRESERVED so the act path caps a raise against the chips the hero actually has left.
        assert_eq!(d2["players"][0]["start_stack"], json!(200.0));
        assert_eq!(d2["players"][1]["start_stack"], json!(100.0));
        assert_eq!(d2["players"][2]["start_stack"], json!(100.0));
        assert_eq!(d2["players"][0]["stack"], json!(200.0)); // live (seat 1 uncommitted)
        assert_eq!(d2["players"][1]["stack"], json!(95.0)); // live
        assert_eq!(d2["players"][2]["stack"], json!(40.0)); // live (committed 60)
    }

    /// Regression (money-safety, security review #1): `emit_tracker` must NOT clobber
    /// `players[].stack` with the frozen pre-blind value, AND the raise-TO cap must be the all-in
    /// street total (live stack behind + chips already in front), not the frozen pre-blind nor the
    /// live stack alone. A raise-TO is a street total; sizing it against the stack alone under-caps
    /// a legal raise, and sizing it against the frozen pre-blind over-caps beyond the chips the hero
    /// has left. The pre-blind value belongs under `start_stack` (consumed by the codec).
    #[test]
    fn act_cap_uses_live_stack_not_frozen() {
        let mut tracker = HandTracker::default();
        // clean preflop: hero = seat 1, pre-blind 100 each; blinds 5/10.
        let mut d1 = shaped_preflop(100.0, 0.0, 95.0, 5.0, 90.0, 10.0, 15.0);
        emit_tracker(&mut d1, &mut tracker);
        // hero (seat 1) has 60 in front and 40 behind (pre-blind 100). pot = 60+5+10 = 75 (reconciles).
        let mut d2 = shaped_preflop(40.0, 60.0, 95.0, 5.0, 90.0, 10.0, 75.0);
        emit_tracker(&mut d2, &mut tracker);
        // the frozen pre-blind (100) is available under start_stack for the codec,
        assert_eq!(d2["players"][0]["start_stack"], json!(100.0));
        // but the LIVE stack read survives on players[].stack (40 behind), and the raise ceiling is
        // the all-in street total stack+bet = 40+60 = 100.
        assert_eq!(hero_num(&d2, "1", "stack"), Some(40.0));
        assert_eq!(raise_ceiling(&d2, "1"), Some(100.0)); // stack+bet, used by verify_advanced
        let current_bet = hero_num(&d2, "1", "bet").unwrap(); // 60 in front
        let stack_behind = hero_num(&d2, "1", "stack").unwrap(); // 40 behind
                                                                 // a raise-to-80 is legal (80 ≤ 100 all-in): types "80", not under-capped to the 40 behind.
        assert_eq!(
            format_bet_size(80.0, current_bet, stack_behind).unwrap(),
            "80"
        );
        // a larger raise-to caps at the 100 all-in, never above the hero's actual chips.
        assert_eq!(
            format_bet_size(140.0, current_bet, stack_behind).unwrap(),
            "100"
        );
    }

    /// Regression (money-safety, security review #2): a frame that FAILS the reconciliation gate must
    /// not surface a hand the session would act on. The gate withholds the action internally (rolls
    /// back), but the emitted doc must also drop the decision inputs — a null `hand` makes the
    /// session idle (it only builds a spot for a non-empty hand), so play never advances on a log that
    /// contradicts the felt.
    #[test]
    fn emit_tracker_withholds_hand_on_reconciliation_failure() {
        let mut tracker = HandTracker::default();
        let mut d1 = shaped_preflop(200.0, 0.0, 95.0, 5.0, 90.0, 10.0, 15.0);
        emit_tracker(&mut d1, &mut tracker);
        assert_eq!(d1["hand"], json!("1"));
        // seat 3 opens to 60 but the pot reads 999 — the chips on the felt cannot be reconciled with
        // the synthesized log, so the frame is withheld.
        let mut d2 = shaped_preflop(200.0, 0.0, 95.0, 5.0, 40.0, 60.0, 999.0);
        emit_tracker(&mut d2, &mut tracker);
        assert_eq!(
            d2["hand"],
            Value::Null,
            "an unreconciled frame emits no hand"
        );
        assert_eq!(d2["actions"], json!([]), "and no actions to act on");
    }

    /// a fresh 3-max deal whose blinds the client never shows: button seat 1, seats 2 and 3 posting
    fn blindless_deal(sb_stack: f64, sb: f64, bb_stack: f64, bb: f64) -> Value {
        let mut d = shaped_preflop(200.0, 0.0, sb_stack, sb, bb_stack, bb, sb + bb);
        let n = d["numbers"].as_object_mut().unwrap();
        n.remove("sb");
        n.remove("bb");
        d
    }

    #[test]
    fn emit_tracker_reports_the_derived_blinds_of_an_actionable_hand_only() {
        let mut tracker = HandTracker::default().derive_blinds_from_bets(true);
        let mut d1 = blindless_deal(95.0, 5.0, 90.0, 10.0);
        emit_tracker(&mut d1, &mut tracker);
        assert_eq!(d1["hand"], json!("1"));
        assert_eq!(d1["tracker_blinds"], json!({"sb": 5.0, "bb": 10.0}));
        // a raise: the bets in front change, the hand's blinds do not
        let mut d2 = blindless_deal(95.0, 5.0, 90.0, 10.0);
        d2["players"][2]["stack"] = json!(40.0);
        d2["players"][2]["bet"] = json!(60.0);
        d2["numbers"]["pot"]["value"] = json!(65.0);
        emit_tracker(&mut d2, &mut tracker);
        assert_eq!(d2["hand"], json!("1"));
        assert_eq!(d2["tracker_blinds"], json!({"sb": 5.0, "bb": 10.0}));
        // an unverified frame carries none
        let mut d3 = d2.clone();
        d3["players"][1]["stack"] = Value::Null;
        emit_tracker(&mut d3, &mut tracker);
        assert_eq!(d3["hand"], Value::Null);
        assert_eq!(d3["tracker_blinds"], Value::Null);
    }

    #[test]
    fn emit_tracker_reports_no_derived_blinds_when_a_blind_seat_is_all_in() {
        // an all-in post may be short of the level, so the bet in front is not the blind
        for mut d in [
            blindless_deal(95.0, 5.0, 0.0, 8.0),
            blindless_deal(0.0, 3.0, 90.0, 10.0),
        ] {
            let mut tracker = HandTracker::default().derive_blinds_from_bets(true);
            emit_tracker(&mut d, &mut tracker);
            assert_eq!(d["hand"], json!("1"), "the hand is still tracked");
            assert_eq!(d["tracker_blinds"], Value::Null, "{d}");
        }
    }

    #[test]
    fn emit_tracker_withholds_hand_on_inconclusive_frame() {
        // only a POSITIVELY reconciled frame surfaces a hand: a frame with a seat's stack unread is
        // Inconclusive (unverified), so the emitted hand is null and the session idles.
        let mut tracker = HandTracker::default();
        let mut d1 = shaped_preflop(200.0, 0.0, 95.0, 5.0, 90.0, 10.0, 15.0);
        emit_tracker(&mut d1, &mut tracker);
        assert_eq!(d1["hand"], json!("1"));
        let mut d2 = shaped_preflop(200.0, 0.0, 95.0, 5.0, 40.0, 60.0, 75.0);
        d2["players"][1]["stack"] = Value::Null; // seat 2's stack did not read this frame
        emit_tracker(&mut d2, &mut tracker);
        assert_eq!(
            d2["hand"],
            Value::Null,
            "an inconclusive (partially-read) frame emits no hand"
        );
        assert_eq!(d2["actions"], json!([]));
    }

    #[test]
    fn read_state_emits_tracker_keys_only_when_configured() {
        // with a tracker configured, the state op additively emits hand/actions (null/empty here,
        // since the headless reader reads no hole cards → no clean hand).
        let rec = Arc::new(Mutex::new(Record::default()));
        let backend = Box::new(RecordingBackend { rec: rec.clone() });
        let mut tracked = DesktopTransport::for_test_tracked(
            backend,
            headless_reader(),
            None,
            "1".into(),
            0.5,
            Some(HandTracker::default()),
        );
        let doc = tracked.call(&json!({"op": "state"}), &Vars::new()).unwrap();
        assert_eq!(doc.get("hand"), Some(&Value::Null));
        assert_eq!(doc.get("actions"), Some(&json!([])));

        // without a tracker, the doc is M1-identical: neither key is present.
        let rec2 = Arc::new(Mutex::new(Record::default()));
        let backend2 = Box::new(RecordingBackend { rec: rec2 });
        let mut plain =
            DesktopTransport::for_test(backend2, headless_reader(), None, "1".into(), 0.5);
        let doc2 = plain.call(&json!({"op": "state"}), &Vars::new()).unwrap();
        assert!(doc2.get("hand").is_none());
        assert!(doc2.get("actions").is_none());
    }
}

#[cfg(test)]
impl DesktopTransport {
    /// build a transport around a test backend + a headless reader, bypassing the live GUI, so the
    /// `act` dispatch/verify path can be exercised off a VM.
    fn for_test(
        backend: Box<dyn GuiBackend>,
        reader: StateReader,
        control: Option<ControlTargets>,
        hero: String,
        verify_tol: f64,
    ) -> DesktopTransport {
        Self::for_test_tracked(backend, reader, control, hero, verify_tol, None)
    }

    /// as [`for_test`], with an optional action-log tracker so the M2 `state`-op wiring can be
    /// exercised off a VM.
    fn for_test_tracked(
        backend: Box<dyn GuiBackend>,
        reader: StateReader,
        control: Option<ControlTargets>,
        hero: String,
        verify_tol: f64,
        tracker: Option<HandTracker>,
    ) -> DesktopTransport {
        DesktopTransport {
            backend,
            templates: HashMap::new(),
            actions: HashMap::new(),
            reader,
            reader_source: ReaderSource::Template,
            card_history: CardHistory::default(),
            button_puck: None,
            seat_anchors: vec![],
            button_max_dist: 120,
            mode: RunMode::Live,
            lobby_rows: vec![],
            control,
            control_source: ControlSource::Geometry,
            hero,
            verify_tol,
            tracker,
        }
    }

    #[cfg(feature = "vlm-reader")]
    fn for_test_vlm(
        backend: Box<dyn GuiBackend>,
        reader: StateReader,
        endpoint: String,
        calibration: String,
        timeout: std::time::Duration,
    ) -> DesktopTransport {
        DesktopTransport {
            backend,
            templates: HashMap::new(),
            actions: HashMap::new(),
            reader,
            reader_source: ReaderSource::Vlm {
                endpoint,
                calibration,
                timeout,
                token: None,
                money_tol: 0.0,
                table_chips: None,
            },
            card_history: CardHistory::default(),
            button_puck: None,
            seat_anchors: vec![],
            button_max_dist: 120,
            mode: RunMode::Live,
            lobby_rows: vec![],
            control: None,
            control_source: ControlSource::Geometry,
            hero: "1".into(),
            verify_tol: 0.5,
            tracker: None,
        }
    }
}

#[cfg(all(test, feature = "vnc"))]
mod vnc_env_tests {
    use super::*;
    use serde_json::json;

    fn fields(tr: serde_json::Value, name: &str) -> Result<(String, u16, Option<String>), String> {
        vnc_fields(tr.as_object().unwrap(), name)
    }

    #[test]
    fn resolves_host_and_password_from_env() {
        std::env::set_var("KESTREL_VNCENVTEST_HOST_A", "172.17.0.5");
        std::env::set_var("KESTREL_VNCENVTEST_PW_A", "s3cret");
        let (h, p, pw) = fields(
            json!({"host": "${env:KESTREL_VNCENVTEST_HOST_A}", "port": 5900,
                   "password": "${env:KESTREL_VNCENVTEST_PW_A}"}),
            "t",
        )
        .unwrap();
        assert_eq!(h, "172.17.0.5");
        assert_eq!(p, 5900);
        assert_eq!(pw.as_deref(), Some("s3cret"));
    }

    #[test]
    fn literal_transport_unchanged() {
        let (h, p, pw) = fields(json!({"host": "127.0.0.1", "port": 5900}), "t").unwrap();
        assert_eq!(h, "127.0.0.1");
        assert_eq!(p, 5900);
        assert!(pw.is_none());
    }

    #[test]
    fn port_from_env_string() {
        std::env::set_var("KESTREL_VNCENVTEST_PORT_B", "5901");
        let (_, p, _) = fields(
            json!({"host": "10.0.0.2", "port": "${env:KESTREL_VNCENVTEST_PORT_B}"}),
            "t",
        )
        .unwrap();
        assert_eq!(p, 5901);
    }

    #[test]
    fn non_kestrel_env_rejected() {
        let err = fields(json!({"host": "${env:SECRET_HOST}", "port": 5900}), "t").unwrap_err();
        assert!(err.contains("KESTREL_"), "got: {err}");
    }

    #[test]
    fn unset_password_placeholder_is_none() {
        let (_, _, pw) = fields(
            json!({"host": "127.0.0.1", "port": 5900,
                   "password": "${env:KESTREL_VNCENVTEST_UNSET_C}"}),
            "t",
        )
        .unwrap();
        assert!(pw.is_none());
    }

    #[test]
    fn env_host_still_gated_for_cleartext_nonlocal() {
        std::env::set_var("KESTREL_VNCENVTEST_HOST_D", "203.0.113.5");
        let err = fields(
            json!({"host": "${env:KESTREL_VNCENVTEST_HOST_D}", "port": 5900}),
            "t",
        )
        .unwrap_err();
        assert!(err.contains("cleartext"), "got: {err}");
    }
}

#[cfg(test)]
mod neural_engine_tests {
    use super::*;
    use crate::connectors::card_detect::Detection;
    use crate::connectors::card_vision::fit_to_canvas;
    use std::sync::{Arc, Mutex};

    /// A detector that returns fixed detections (as the real one does, only those at or above the
    /// floor) and records the floors it was asked for.
    struct Stub {
        dets: Vec<Detection>,
        floors: Arc<Mutex<Vec<f32>>>,
    }

    impl CardFinder for Stub {
        fn find(&self, _: &RgbImage, conf_floor: f32) -> Vec<Detection> {
            self.floors.lock().unwrap().push(conf_floor);
            let seen = self.dets.iter().filter(|d| d.conf >= conf_floor);
            seen.cloned().collect()
        }
    }

    const SLOTS: [(&str, u32, u32); 4] = [
        ("hole1", 0, 200),
        ("hole2", 100, 200),
        ("board1", 0, 0),
        ("board2", 100, 0),
    ];
    const RED: [u8; 3] = [200, 20, 20];
    const BLACK: [u8; 3] = [10, 10, 10];

    /// A reader whose template recognizer accepts anything inked: a red card reads `Ah`, a black
    /// one `Ac`, a blank one nothing.
    fn reader(engine: CardsEngine) -> StateReader {
        let glyph = fit_to_canvas(&GrayImage::from_pixel(20, 20, image::Luma([255])));
        let cfg = CardConfig {
            rank_threshold: 0.0,
            rank_margin: 0.0,
            rank_floor: 0.0,
            rank_clear_margin: 0.0,
            suit_threshold: 0.0,
            suit_margin: 0.0,
            profile: crate::connectors::card_vision::SuitProfile::Simulator,
        };
        let m = json!({"hole": ["hole1", "hole2"], "board": ["board1", "board2"]});
        let mut r = StateReader::from_transport(m.as_object().unwrap(), "t").unwrap();
        r.card_recognizer = Some(CardRecognizer::from_templates(
            vec![("A".into(), glyph.clone())],
            vec![("hearts".into(), glyph.clone()), ("clubs".into(), glyph)],
            cfg,
        ));
        r.card_slots = SLOTS
            .iter()
            .map(|&(n, x, y)| {
                (
                    n.to_string(),
                    RegionInfo {
                        x,
                        y,
                        w: 80,
                        h: 100,
                    },
                )
            })
            .collect();
        r.cards_engine = engine;
        r
    }

    fn neural(dets: Vec<Detection>) -> (StateReader, Arc<Mutex<Vec<f32>>>) {
        neural_with(dets, Corroboration::RankGate)
    }

    /// The reader that fills what the detector leaves from the templates.
    fn uncorroborated(dets: Vec<Detection>) -> (StateReader, Arc<Mutex<Vec<f32>>>) {
        neural_with(dets, Corroboration::Off)
    }

    fn neural_with(
        dets: Vec<Detection>,
        corroboration: Corroboration,
    ) -> (StateReader, Arc<Mutex<Vec<f32>>>) {
        let floors = Arc::new(Mutex::new(Vec::new()));
        let bands = BandCfg {
            hole_band: [0, 200, 200, 100],
            board_band: [0, 0, 200, 100],
            hole_slots: vec!["hole1".into(), "hole2".into()],
            board_slots: vec!["board1".into(), "board2".into()],
        };
        let model = Box::new(Stub {
            dets,
            floors: floors.clone(),
        });
        let engine = CardsEngine::Neural {
            bands,
            model,
            corroboration,
        };
        (reader(engine), floors)
    }

    /// A white frame with a card (rank and suit ink) drawn in each named slot.
    fn frame(cards: &[(&str, [u8; 3])]) -> RgbImage {
        let mut f = RgbImage::from_pixel(200, 300, image::Rgb([255, 255, 255]));
        // felt between the board slots and hero's: white there would be a second row of cards
        for (x, y) in (0..200).flat_map(|x| (100..200).map(move |y| (x, y))) {
            f.put_pixel(x, y, image::Rgb([30, 90, 50]));
        }
        for &(name, ink) in cards {
            let &(_, x, y) = SLOTS.iter().find(|s| s.0 == name).unwrap();
            for (dx, dy, w, h) in [(6, 4, 10, 18), (8, 28, 18, 18)] {
                for px in x + dx..x + dx + w {
                    for py in y + dy..y + dy + h {
                        f.put_pixel(px, py, image::Rgb(ink));
                    }
                }
            }
        }
        f
    }

    /// A detection centred in a slot.
    fn det(slot: &str, label: &str, conf: f32) -> Detection {
        let &(_, x, y) = SLOTS.iter().find(|s| s.0 == slot).unwrap();
        let (x, y) = (x as f32 + 10.0, y as f32 + 10.0);
        Detection {
            label: label.into(),
            bbox: [x, y, x + 20.0, y + 40.0],
            conf,
        }
    }

    fn keys(v: &Value) -> Vec<String> {
        v.as_object().unwrap().keys().cloned().collect()
    }

    /// `slot` in the doc: nothing emitted, and marked as not an empty place.
    fn assert_unread(doc: &Value, slot: &str) {
        for key in ["rank", "suit", "code"] {
            assert_eq!(doc["cards"][slot][key], Value::Null, "{slot} {key}");
        }
        assert_eq!(doc["cards"][slot]["abstained"], json!(true), "{slot}");
    }

    #[test]
    fn rank_gate_emits_the_neural_suit_when_the_template_rank_agrees() {
        // the template reads Ah off the red card and Ac off the black one
        let f = frame(&[("hole1", RED), ("hole2", BLACK)]);
        let dets = vec![det("hole1", "AD", 0.8), det("hole2", "AS", 0.9)];
        let doc = neural(dets).0.read_from_rgb(&f);
        assert_eq!(doc["hole"], json!(["Ad", "As"]));
        assert_eq!(
            doc["cards"]["hole1"]["suit_confidence"],
            json!(0.8f32 as f64)
        );
        assert_eq!(doc["cards"]["hole1"].get("abstained"), None);
    }

    #[test]
    fn rank_gate_abstains_when_the_template_rank_disagrees() {
        // the detector's confident 8h where the template reads a queen
        let glyph = fit_to_canvas(&GrayImage::from_pixel(20, 20, image::Luma([255])));
        let (mut r, _) = neural(vec![det("hole1", "8H", 0.99), det("board1", "8C", 0.99)]);
        r.card_recognizer = Some(CardRecognizer::from_templates(
            vec![("Q".into(), glyph.clone())],
            vec![("hearts".into(), glyph.clone()), ("clubs".into(), glyph)],
            CardConfig {
                rank_threshold: 0.0,
                rank_margin: 0.0,
                rank_floor: 0.0,
                rank_clear_margin: 0.0,
                suit_threshold: 0.0,
                suit_margin: 0.0,
                profile: crate::connectors::card_vision::SuitProfile::Simulator,
            },
        ));
        let doc = r.read_from_rgb(&frame(&[("hole1", RED), ("board1", BLACK)]));
        assert_unread(&doc, "hole1");
        assert_unread(&doc, "board1");
        assert_eq!(doc["hole"], json!([]));
        assert_eq!(doc["board"], Value::Null);
    }

    #[test]
    fn rank_gate_abstains_when_the_template_reads_no_rank() {
        // blank slots: the template has nothing to confirm with
        let doc = neural(vec![det("hole1", "AH", 0.99), det("board1", "AC", 0.99)])
            .0
            .read_from_rgb(&frame(&[]));
        assert_unread(&doc, "hole1");
        assert_unread(&doc, "board1");
        assert_eq!(doc["board"], Value::Null);
    }

    #[test]
    fn rank_gate_abstains_on_a_neural_card_with_no_usable_template_slot() {
        let f = frame(&[("hole1", RED)]);
        // no template rect for the slot, then a rect off the frame
        let (mut r, _) = neural(vec![det("hole1", "AH", 0.99)]);
        r.card_slots.retain(|(name, _)| name != "hole1");
        assert_unread(&r.read_from_rgb(&f), "hole1");
        let (mut r, _) = neural(vec![det("hole1", "AH", 0.99)]);
        for (_, slot) in &mut r.card_slots {
            slot.x += 500;
        }
        let doc = r.read_from_rgb(&f);
        assert_eq!(doc["cards"]["hole1"]["code"], Value::Null);
        assert_eq!(doc["cards"]["hole1"]["abstained"], json!(true));
    }

    #[test]
    fn rank_gate_never_fills_a_slot_from_the_template_alone() {
        let f = frame(&[("hole1", RED), ("board1", BLACK)]);
        // nothing detected, then a sighting too weak to emit
        for dets in [vec![], vec![det("hole1", "AH", 0.3)]] {
            let doc = neural(dets).0.read_from_rgb(&f);
            assert_unread(&doc, "hole1");
            assert_unread(&doc, "board1");
            assert_eq!(doc["hole"], json!([]));
            assert_eq!(doc["board"], Value::Null);
        }
        // the same where the detector cannot run: a grayscale frame, or bands that do not fit
        let gray = DynamicImage::ImageRgb8(f.clone()).to_luma8();
        let (mut r, _) = neural(vec![det("hole1", "AH", 0.99)]);
        assert_unread(&r.read_from(&gray), "hole1");
        if let CardsEngine::Neural { bands, .. } = &mut r.cards_engine {
            bands.board_band = [0, 0, 500, 100];
        }
        assert_unread(&r.read_from_rgb(&f), "hole1");
    }

    #[test]
    fn rank_gate_leaves_an_empty_slot_empty() {
        let doc = neural(vec![]).0.read_from_rgb(&frame(&[]));
        for slot in ["hole1", "board1"] {
            assert_eq!(doc["cards"][slot]["code"], Value::Null);
            assert_eq!(doc["cards"][slot].get("abstained"), None, "{slot}");
        }
        assert_eq!(doc["board"], json!([]));
    }

    /// A second row of board cards, under the first: a run-it-twice hand.
    fn second_runout() -> Vec<Detection> {
        let mut low = det("board2", "AS", 0.9);
        low.bbox[1] += 45.0;
        low.bbox[3] += 45.0;
        vec![det("board1", "AH", 0.9), low]
    }

    #[test]
    fn a_second_runout_leaves_the_board_unknown_whatever_the_templates_read() {
        let f = frame(&[("hole1", RED), ("board1", RED), ("board2", BLACK)]);
        for mode in [
            Corroboration::RankGate,
            Corroboration::FullAgree,
            Corroboration::Off,
        ] {
            let mut dets = second_runout();
            dets.push(det("hole1", "AD", 0.9));
            let doc = neural_with(dets, mode).0.read_from_rgb(&f);
            assert_unread(&doc, "board1");
            assert_unread(&doc, "board2");
            assert_eq!(doc["board"], Value::Null, "{mode:?}");
        }
        // the hole cards are read as before
        let mut dets = second_runout();
        dets.push(det("hole1", "AD", 0.9));
        assert_eq!(neural(dets).0.read_from_rgb(&f)["hole"], json!(["Ad"]));
    }

    #[test]
    fn a_second_runout_restarts_the_stability_count() {
        let f = frame(&[("board1", RED)]);
        let (mut one, _) = neural(vec![det("board1", "AH", 0.9)]);
        let (mut two, _) = neural(second_runout());
        one.stability = 2;
        two.stability = 2;
        // one clean read since the second row: not yet two running
        let mut history = CardHistory::default();
        one.read_next_from_rgb(&f, &mut history);
        two.read_next_from_rgb(&f, &mut history);
        let doc = one.read_next_from_rgb(&f, &mut history);
        assert_unread(&doc, "board1");
    }

    #[test]
    fn full_agree_needs_the_template_suit_too() {
        let f = frame(&[("hole1", RED), ("hole2", BLACK)]);
        let dets = vec![det("hole1", "AS", 0.8), det("hole2", "AC", 0.9)];
        let doc = neural_with(dets, Corroboration::FullAgree)
            .0
            .read_from_rgb(&f);
        assert_unread(&doc, "hole1");
        assert_eq!(doc["hole"], json!(["Ac"]));
    }

    #[test]
    fn corroboration_defaults_to_the_rank_gate_and_refuses_typos() {
        let parse = |v: Value| parse_corroboration(v.as_object().unwrap(), "t");
        assert_eq!(parse(json!({})), Ok(Corroboration::RankGate));
        for (text, mode) in [
            ("rank_gate", Corroboration::RankGate),
            ("full_agree", Corroboration::FullAgree),
            ("off", Corroboration::Off),
        ] {
            assert_eq!(parse(json!({ "corroboration": text })), Ok(mode));
        }
        for bad in [json!("rankgate"), json!(""), json!(false), Value::Null] {
            assert!(parse(json!({ "corroboration": bad })).is_err(), "{bad}");
        }
    }

    #[test]
    fn rank_gate_abstains_on_a_suit_of_the_wrong_colour() {
        // a black suit on the red card and a red one on the black card
        let f = frame(&[("hole1", RED), ("hole2", BLACK)]);
        let dets = vec![det("hole1", "AS", 0.99), det("hole2", "AH", 0.99)];
        let doc = neural(dets).0.read_from_rgb(&f);
        assert_unread(&doc, "hole1");
        assert_unread(&doc, "hole2");
        assert_eq!(doc["hole"], json!([]));
    }

    /// The template often reads no suit at all, so the colour has to come from the pip itself.
    #[test]
    fn rank_gate_takes_the_pip_colour_when_the_template_reads_no_suit() {
        let f = frame(&[("hole1", RED), ("board1", BLACK)]);
        let dets = vec![det("hole1", "AC", 0.99), det("board1", "AD", 0.99)];
        let (mut r, _) = neural(dets);
        let glyph = fit_to_canvas(&GrayImage::from_pixel(20, 20, image::Luma([255])));
        r.card_recognizer = Some(CardRecognizer::from_templates(
            vec![("A".into(), glyph.clone())],
            vec![("hearts".into(), glyph.clone()), ("clubs".into(), glyph)],
            CardConfig {
                rank_threshold: 0.0,
                rank_margin: 0.0,
                rank_floor: 0.0,
                rank_clear_margin: 0.0,
                // no suit ever scores this well
                suit_threshold: 2.0,
                ..CardConfig::default()
            },
        ));
        let doc = r.read_from_rgb(&f);
        assert_unread(&doc, "hole1");
        assert_unread(&doc, "board1");
    }

    /// Hole cards the reader would not vouch for have not left the table. The board says nothing
    /// about them.
    #[test]
    fn only_an_abstained_hole_slot_blocks_the_empty_hole_fold_signal() {
        let before = json!({"hole": ["As", "Ad"]});
        let fold = |after: Value| verify_advanced(&before, &after, &Move::Fold, "1", 0.5);
        // a card too weak to emit, in a hole slot and then on the board
        let unsure_hole = neural(vec![det("hole1", "AS", 0.3)])
            .0
            .read_from_rgb(&frame(&[]));
        assert_eq!(unsure_hole["hole"], json!([]));
        assert!(matches!(fold(unsure_hole), VerifyOutcome::NotAdvanced(_)));
        let unsure_board = neural(vec![det("board1", "QS", 0.3)])
            .0
            .read_from_rgb(&frame(&[]));
        assert_eq!(unsure_board["cards"]["board1"]["abstained"], json!(true));
        assert!(matches!(fold(unsure_board), VerifyOutcome::Advanced));
    }

    fn set_dets(r: &mut StateReader, dets: Vec<Detection>) {
        if let CardsEngine::Neural { model, .. } = &mut r.cards_engine {
            *model = Box::new(Stub {
                dets,
                floors: Default::default(),
            });
        }
    }

    /// A rank-gate reader that wants a card on `n` frames running, and a frame with one red card.
    fn stable(n: u32, label: &str) -> (StateReader, RgbImage) {
        let mut r = neural(vec![det("hole1", label, 0.9)]).0;
        r.stability = n;
        (r, frame(&[("hole1", RED)]))
    }

    #[test]
    fn a_card_is_emitted_once_it_has_read_the_same_on_n_frames() {
        for n in [2, 3] {
            let (r, f) = stable(n, "AD");
            let mut seen = CardHistory::default();
            for _ in 1..n {
                let doc = r.read_next_from_rgb(&f, &mut seen);
                assert_unread(&doc, "hole1");
                assert_eq!(doc["hole"], json!([]));
                assert_eq!(doc["hole_abstained"], json!(true));
            }
            // and it stays emitted while it keeps reading the same
            for _ in 0..3 {
                let doc = r.read_next_from_rgb(&f, &mut seen);
                assert_eq!(doc["hole"], json!(["Ad"]));
                assert!(doc.get("hole_abstained").is_none());
            }
        }
    }

    #[test]
    fn a_changing_card_abstains_until_it_settles() {
        let (mut r, f) = stable(2, "AD");
        let mut seen = CardHistory::default();
        r.read_next_from_rgb(&f, &mut seen);
        assert_eq!(r.read_next_from_rgb(&f, &mut seen)["hole"], json!(["Ad"]));
        set_dets(&mut r, vec![det("hole1", "AH", 0.9)]);
        assert_unread(&r.read_next_from_rgb(&f, &mut seen), "hole1");
        set_dets(&mut r, vec![det("hole1", "AD", 0.9)]);
        assert_unread(&r.read_next_from_rgb(&f, &mut seen), "hole1");
        assert_eq!(r.read_next_from_rgb(&f, &mut seen)["hole"], json!(["Ad"]));
    }

    #[test]
    fn an_abstained_or_empty_frame_restarts_the_count() {
        let (mut r, f) = stable(2, "AD");
        for (dets, gap) in [
            // the detector reads nothing, though the slot is inked
            (vec![], frame(&[("hole1", RED)])),
            // and an empty place
            (vec![], frame(&[])),
        ] {
            let mut seen = CardHistory::default();
            set_dets(&mut r, vec![det("hole1", "AD", 0.9)]);
            r.read_next_from_rgb(&f, &mut seen);
            set_dets(&mut r, dets);
            r.read_next_from_rgb(&gap, &mut seen);
            set_dets(&mut r, vec![det("hole1", "AD", 0.9)]);
            assert_unread(&r.read_next_from_rgb(&f, &mut seen), "hole1");
        }
    }

    #[test]
    fn stability_never_overrides_the_rank_gate_or_a_guard() {
        // a wrong-colour suit, however often it repeats
        let (r, f) = stable(2, "AS");
        let mut seen = CardHistory::default();
        for _ in 0..4 {
            assert_unread(&r.read_next_from_rgb(&f, &mut seen), "hole1");
        }
        // and the template finds no rank on a blank slot
        let (r, _) = stable(2, "AD");
        let mut seen = CardHistory::default();
        for _ in 0..4 {
            assert_unread(&r.read_next_from_rgb(&frame(&[]), &mut seen), "hole1");
        }
    }

    #[test]
    fn an_unconfirmed_board_card_leaves_the_street_unknown_not_preflop() {
        let mut r = neural(vec![det("board1", "AS", 0.9)]).0;
        r.stability = 2;
        let f = frame(&[("board1", BLACK)]);
        let doc = r.read_next_from_rgb(&f, &mut CardHistory::default());
        assert_eq!(doc["board"], Value::Null);
    }

    #[test]
    fn a_stability_of_one_reads_each_frame_alone() {
        let (r, f) = stable(1, "AD");
        let doc = r.read_next_from_rgb(&f, &mut CardHistory::default());
        assert_eq!(doc, r.read_from_rgb(&f));
        assert_eq!(doc["hole"], json!(["Ad"]));
    }

    #[test]
    fn a_stability_of_one_leaves_partial_reads_as_they_were() {
        let glyph = fit_to_canvas(&GrayImage::from_pixel(20, 20, image::Luma([255])));
        let cfg = CardConfig {
            rank_threshold: 0.0,
            rank_margin: 0.0,
            rank_floor: 0.0,
            rank_clear_margin: 0.0,
            suit_threshold: 0.0,
            suit_margin: 0.0,
            profile: crate::connectors::card_vision::SuitProfile::Simulator,
        };
        let rank = vec![("A".into(), glyph.clone())];
        let suit = vec![("hearts".into(), glyph)];
        // with no templates for one half of the card, only the other half reads
        for (ranks, suits, read, unread) in [
            (rank, Vec::new(), "rank", "suit"),
            (Vec::new(), suit, "suit", "rank"),
        ] {
            let mut r = reader(CardsEngine::Template);
            r.card_recognizer = Some(CardRecognizer::from_templates(ranks, suits, cfg));
            r.stability = 1;
            let f = frame(&[("hole1", RED)]);
            let ungated = r.read_from_rgb(&f);
            assert!(!ungated["cards"]["hole1"][read].is_null(), "{read}");
            assert!(ungated["cards"]["hole1"][unread].is_null(), "{unread}");
            let mut seen = CardHistory::default();
            for _ in 0..2 {
                assert_eq!(r.read_next_from_rgb(&f, &mut seen), ungated, "{read} only");
            }
        }
    }

    #[test]
    fn stability_defaults_by_engine_and_refuses_typos() {
        let parse = |v: Value, neural| parse_stability(v.as_object().unwrap(), neural, "t");
        assert_eq!(parse(json!({}), true), Ok(2));
        assert_eq!(parse(json!({}), false), Ok(1));
        for neural in [true, false] {
            assert_eq!(parse(json!({"stability": "off"}), neural), Ok(1));
            assert_eq!(parse(json!({"stability": 1}), neural), Ok(1));
            assert_eq!(parse(json!({"stability": 3}), neural), Ok(3));
        }
        for bad in [
            json!(0),
            json!(-1),
            json!(2.5),
            json!("2"),
            json!("of"),
            json!(false),
            json!(11),
            Value::Null,
        ] {
            assert!(parse(json!({"stability": bad}), true).is_err(), "{bad}");
        }
    }

    /// A screen that always shows the same frame.
    struct Still(RgbImage);

    impl GuiBackend for Still {
        fn capture_rgb(&mut self) -> Result<RgbImage, String> {
            Ok(self.0.clone())
        }
        fn save_debug_capture(&mut self) -> Result<String, String> {
            unimplemented!()
        }
        fn click_at(&mut self, _: u32, _: u32, _: MouseButton) -> Result<(), String> {
            unimplemented!()
        }
        fn type_text(&mut self, _: &str) -> Result<(), String> {
            unimplemented!()
        }
        fn scroll(&mut self, _: ScrollDir, _: u32) -> Result<(), String> {
            unimplemented!()
        }
        fn prepare_template(
            &mut self,
            _: &str,
            _: &str,
            _: Option<(u32, u32, u32, u32)>,
            _: MatchMode,
        ) -> Result<(), String> {
            unimplemented!()
        }
        fn find_template(&mut self, _: f32, _: &str) -> Result<Option<(u32, u32, f32)>, String> {
            unimplemented!()
        }
    }

    #[test]
    fn the_state_op_carries_the_card_history_from_poll_to_poll() {
        let (r, f) = stable(2, "AD");
        let mut t = DesktopTransport::for_test(Box::new(Still(f)), r, None, "1".into(), 0.5);
        let mut read = || t.call(&json!({"op": "state"}), &Vars::new()).unwrap();
        assert_eq!(read()["hole"], json!([]));
        assert_eq!(read()["hole"], json!(["Ad"]));
    }

    #[test]
    fn neural_engine_emits_same_cards_shape() {
        let f = frame(&[("hole1", RED), ("board1", BLACK)]);
        let template = reader(CardsEngine::Template).read_from_rgb(&f);
        assert_eq!(template["hole"], json!(["Ah"]));
        // the card reads, but one card is no street
        assert_eq!(template["cards"]["board1"]["code"], json!("Ac"));
        assert_eq!(template["board"], Value::Null);
        let (r, floors) = neural(vec![det("hole1", "AH", 0.8), det("board1", "AC", 0.9)]);
        let doc = r.read_from_rgb(&f);
        assert_eq!(keys(&doc), keys(&template));
        assert_eq!(keys(&doc["cards"]), keys(&template["cards"]));
        for slot in ["hole1", "board1"] {
            assert_eq!(keys(&doc["cards"][slot]), keys(&template["cards"][slot]));
            for field in ["rank", "suit", "code"] {
                assert_eq!(doc["cards"][slot][field], template["cards"][slot][field]);
            }
        }
        assert_eq!(
            doc["cards"]["hole1"]["rank_confidence"],
            json!(0.8f32 as f64)
        );
        assert_eq!(doc["hole"], template["hole"]);
        assert_eq!(doc["board"], template["board"]);
        // weak cards are still seen: the detector is asked below the emit threshold
        assert_eq!(*floors.lock().unwrap(), vec![NEURAL_DETECT_FLOOR]);
        const { assert!(NEURAL_DETECT_FLOOR < NEURAL_CONF_ACCEPT) };
    }

    #[test]
    fn an_abstained_slot_falls_back_to_the_template() {
        let f = frame(&[("hole1", RED), ("hole2", BLACK)]);
        // nothing at all for hole2, then only a sighting too weak to emit
        for dets in [
            vec![det("hole1", "KD", 0.8)],
            vec![det("hole1", "KD", 0.8), det("hole2", "QS", 0.3)],
        ] {
            let doc = uncorroborated(dets).0.read_from_rgb(&f);
            // the neural read stands over what the template would say
            assert_eq!(doc["hole"], json!(["Kd", "Ac"]));
        }
    }

    #[test]
    fn an_empty_neural_result_is_the_template_read_not_an_absence() {
        let f = frame(&[("hole1", RED), ("board1", BLACK)]);
        let doc = uncorroborated(vec![]).0.read_from_rgb(&f);
        assert_eq!(doc, reader(CardsEngine::Template).read_from_rgb(&f));
        assert_eq!(doc["hole"], json!(["Ah"]));
    }

    #[test]
    fn a_template_fallback_never_duplicates_a_neural_card() {
        // the template scores higher than the neural read, and still does not displace it
        let f = frame(&[("hole2", RED)]);
        let doc = uncorroborated(vec![det("hole1", "AH", 0.6)])
            .0
            .read_from_rgb(&f);
        assert_eq!(doc["hole"], json!(["Ah"]));
        assert_eq!(doc["cards"]["hole1"]["code"], json!("Ah"));
        assert_eq!(doc["cards"]["hole2"]["code"], Value::Null);
        assert_eq!(doc["cards"]["hole2"]["rank"], Value::Null);
        assert_eq!(doc["cards"]["hole2"]["suit"], Value::Null);
        // the same across the hole cards and the board
        let f = frame(&[("board1", RED)]);
        let doc = uncorroborated(vec![det("hole1", "AH", 0.6)])
            .0
            .read_from_rgb(&f);
        assert_eq!(doc["hole"], json!(["Ah"]));
        assert_eq!(doc["cards"]["board1"]["abstained"], json!(true));
        assert_eq!(doc["board"], Value::Null);
    }

    /// Any read after a gap: compacting it would report an earlier street than the one on the
    /// table, so the board is unknown.
    #[test]
    fn a_board_with_a_gap_is_unknown_not_a_shorter_street() {
        let slots: Vec<String> = (1..=5).map(|i| format!("board{i}")).collect();
        let board = |codes: [Option<&str>; 5]| {
            let mut cards = json!({});
            for (slot, code) in slots.iter().zip(codes) {
                if let Some(code) = code {
                    cards[slot] = json!({"rank": "A", "suit": "s", "code": code});
                }
            }
            shape_board(&cards, &slots)
        };
        let (a, b, c, d) = (Some("2c"), Some("7d"), Some("9h"), Some("Ks"));
        for gap in [
            [a, None, c, d, None],
            [None, b, c, d, None],
            [a, b, c, None, d],
            [None, None, None, None, d],
        ] {
            assert_eq!(board(gap), Value::Null, "{gap:?}");
        }
        assert_eq!(board([None; 5]), json!([]));
        // no street has one or two board cards
        assert_eq!(board([a, None, None, None, None]), Value::Null);
        assert_eq!(board([a, b, None, None, None]), Value::Null);
        assert_eq!(board([a, b, c, d, a]).as_array().map(Vec::len), Some(5));
        assert_eq!(board([a, b, c, None, None]), json!(["2c", "7d", "9h"]));
        assert_eq!(board([a, b, c, d, None]), json!(["2c", "7d", "9h", "Ks"]));
    }

    /// A slot after the flop that shows any sign of a card is a card that did not read, not an
    /// empty place on the felt.
    #[test]
    fn a_later_slot_with_a_partial_read_or_an_abstention_is_unknown() {
        let slots: Vec<String> = (1..=5).map(|i| format!("board{i}")).collect();
        let flop = json!({"rank": "A", "suit": "s", "code": "As"});
        let board = |later: &str, slot: Value| {
            let mut cards = json!({"board1": flop, "board2": flop, "board3": flop});
            cards[later] = slot;
            shape_board(&cards, &slots)
        };
        let empty = json!({"rank": null, "suit": null, "code": null});
        assert_eq!(board("board4", empty).as_array().map(Vec::len), Some(3));
        for later in ["board4", "board5"] {
            for sign in [
                json!({"rank": "K", "suit": null, "code": null}),
                json!({"rank": null, "suit": "hearts", "code": null}),
                json!({"error": "slot out of frame bounds"}),
                json!({"rank": null, "suit": null, "code": null, "abstained": true}),
            ] {
                assert_eq!(board(later, sign.clone()), Value::Null, "{later} {sign}");
            }
        }
        // the same in the flop itself
        assert_eq!(board("board2", json!({"abstained": true})), Value::Null);
    }

    #[cfg(any(feature = "neural-reader", test))]
    #[test]
    fn a_neural_abstention_is_recorded_in_the_slot() {
        // too weak to emit, and nothing for the template to read
        let doc = neural(vec![det("board1", "QS", 0.3)])
            .0
            .read_from_rgb(&frame(&[]));
        assert_eq!(doc["cards"]["board1"]["abstained"], json!(true));
        assert_eq!(doc["board"], Value::Null);
        // a card centred on the edge between the hole columns
        let mut edge = det("hole1", "QS", 0.9);
        edge.bbox = [90.0, 210.0, 110.0, 250.0];
        let doc = neural(vec![edge]).0.read_from_rgb(&frame(&[]));
        for slot in ["hole1", "hole2"] {
            assert_eq!(doc["cards"][slot]["abstained"], json!(true), "{slot}");
        }
    }

    #[test]
    fn a_gapped_board_read_off_a_frame_is_null() {
        let f = frame(&[("board2", BLACK)]);
        let doc = reader(CardsEngine::Template).read_from_rgb(&f);
        assert_eq!(doc["board"], Value::Null);
    }

    #[cfg(feature = "neural-reader")]
    #[test]
    fn an_insane_band_fails_when_the_engine_is_loaded() {
        let slots = ["a".to_string(), "b".to_string()];
        let cards = json!({"model": "no/such.onnx"});
        let why = neural_engine(
            cards.as_object().unwrap(),
            ([0, 200, 10, 100], [0, 0, 200, 100]),
            Corroboration::RankGate,
            &slots,
            &slots,
            "t",
        )
        .err()
        .unwrap_or_default();
        assert!(why.contains("hole_band"), "{why}");
    }

    /// A frame the bands do not fit in is not the screen they were measured on.
    #[test]
    fn a_frame_smaller_than_the_bands_is_not_read_by_the_neural_engine() {
        let (r, floors) = neural(vec![det("hole1", "KD", 0.9)]);
        let doc = r.read_from_rgb(&RgbImage::new(150, 300));
        assert_eq!(doc["cards"]["hole1"]["code"], Value::Null);
        assert!(floors.lock().unwrap().is_empty());
    }

    #[test]
    fn two_equally_sure_fallbacks_of_one_card_both_abstain() {
        let f = frame(&[("hole1", RED), ("hole2", RED)]);
        let doc = uncorroborated(vec![]).0.read_from_rgb(&f);
        assert_eq!(doc["hole"], json!([]));
    }

    #[test]
    fn the_grayscale_read_stays_on_the_template() {
        let f = DynamicImage::ImageRgb8(frame(&[("hole1", RED)])).to_luma8();
        let (r, floors) = uncorroborated(vec![det("hole1", "KD", 0.9)]);
        assert_eq!(r.read_from(&f), reader(CardsEngine::Template).read_from(&f));
        assert!(floors.lock().unwrap().is_empty());
    }

    #[test]
    fn cards_model_is_a_local_path_or_a_checked_download() {
        // SHA-256 of `abc`, seeded into the cache so that nothing is downloaded
        let sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let dir = tempfile::tempdir().unwrap();
        let cached = dir.path().join(format!("{sha}.onnx"));
        std::fs::write(&cached, b"abc").unwrap();
        let path = |v: Value| card_model_path(v.as_object().unwrap(), dir.path(), "t");

        assert_eq!(
            path(json!({"model": "a/cards.onnx"})),
            Ok("a/cards.onnx".into())
        );
        let fetched = json!({"model": {"url": "https://models.example/m", "sha256": sha}});
        assert_eq!(path(fetched.clone()), Ok(cached.clone()));
        for bad in [
            json!({}),
            json!({"model": 1}),
            json!({"model": {"url": "https://models.example/m"}}),
            json!({"model": {"sha256": sha}}),
        ] {
            assert!(path(bad.clone()).is_err(), "{bad}");
        }
        std::fs::write(&cached, b"tampered").unwrap();
        assert!(path(fetched).unwrap_err().contains("sha256"));
    }

    const UNSAFE_PATHS: [&str; 10] = [
        "",
        r"\\attacker\share\x",
        r"\\?\C:\x",
        r"\\?\UNC\attacker\share\x",
        r"\\.\pipe\x",
        r"\??\UNC\attacker\share\x",
        r"/\attacker\share\x",
        "//attacker/share/x",
        "smb://attacker/x",
        "file:///etc/x",
    ];

    /// Every field of a desktop transport that names a file or folder, with a transport holding
    /// `path` in just that field.
    fn transports_naming(path: &str) -> Vec<(&'static str, Value)> {
        vec![
            ("cards.model", json!({"cards": {"model": path}})),
            ("cards.ranks_dir", json!({"cards": {"ranks_dir": path}})),
            ("cards.suits_dir", json!({"cards": {"suits_dir": path}})),
            (
                "cards.hero_suits_dir",
                json!({"cards": {"hero_suits_dir": path}}),
            ),
            (
                "numbers.digits_dir",
                json!({"numbers": {"digits_dir": path}}),
            ),
            (
                "numbers.italic_digits_dir",
                json!({"numbers": {"italic_digits_dir": path}}),
            ),
            (
                "numbers.upright_white_digits_dir",
                json!({"numbers": {"upright_white_digits_dir": path}}),
            ),
            ("ui.dir", json!({"ui": {"dir": path}})),
            (
                "templates.fold.file",
                json!({"templates": {"fold": {"file": path}}}),
            ),
        ]
    }

    /// A desktop connector with `transport`, as `load_connector` reads it.
    fn load_transport(kind: &str, mut transport: Value) -> Result<ConnectorSpec, String> {
        transport["type"] = json!(kind);
        let spec = json!({
            "name": "t", "codec": "structured",
            "transport": transport,
            "routes": {"state": {"op": "state"}, "act": {"op": "act"}},
            "flow": {"start": "state", "act": "act"},
            "fields": {},
        });
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("c.json");
        std::fs::write(&file, spec.to_string()).unwrap();
        crate::connectors::connector::load_connector(file.to_str().unwrap())
    }

    /// Refused when the connector is checked or installed, and again where the path is used: a
    /// spec can reach the reader or the transport without having been through `load_connector`.
    #[test]
    fn no_desktop_path_field_may_leave_this_machine() {
        const REFUSED: &str = "must be a file or folder on this machine";
        for bad in UNSAFE_PATHS {
            for (field, transport) in transports_naming(bad) {
                for kind in ["desktop", "vnc"] {
                    let why = load_transport(kind, transport.clone())
                        .err()
                        .unwrap_or_default();
                    assert!(
                        why.contains(field) && why.contains(REFUSED),
                        "{kind} {field} {bad}: {why}"
                    );
                }
                let why = StateReader::from_transport(transport.as_object().unwrap(), "t")
                    .err()
                    .unwrap_or_default();
                assert!(
                    why.contains(field) && why.contains(REFUSED),
                    "reader {field} {bad}: {why}"
                );
                let spec = ConnectorSpec {
                    name: "t".into(),
                    raw: json!({"transport": transport}),
                    ..Default::default()
                };
                let why = DesktopTransport::build(&spec, RunMode::Observe)
                    .err()
                    .unwrap_or_default();
                assert!(
                    why.contains(field) && why.contains(REFUSED),
                    "transport {field} {bad}: {why}"
                );
            }
        }
    }

    #[test]
    fn ordinary_local_paths_stay_allowed() {
        for good in [
            "connectors/acr-desktop/templates/ranks",
            "../shared/templates",
            "/opt/kestrel/templates",
            r"C:\kestrel\templates",
        ] {
            for (field, transport) in transports_naming(good) {
                let r = load_transport("desktop", transport);
                assert!(r.is_ok(), "{field} {good}: {:?}", r.err());
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let cards = json!({"model": "/opt/kestrel/cards.onnx"});
        assert_eq!(
            card_model_path(cards.as_object().unwrap(), dir.path(), "t"),
            Ok("/opt/kestrel/cards.onnx".into())
        );
        for bad in UNSAFE_PATHS {
            let cards = json!({"model": bad});
            assert!(
                card_model_path(cards.as_object().unwrap(), dir.path(), "t").is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn vlm_endpoint_refused_and_disclosed_at_load_time() {
        // load_connector (kestreld check / install) refuses a non-loopback vlm endpoint, not just
        // play, and discloses the loopback sidecar host in the connector's `hosts` list.
        let bad = load_transport(
            "desktop",
            json!({"reader":
                {"source": "vlm", "calibration": "x", "endpoint": "http://evil.example.com:8807"}}),
        )
        .err()
        .unwrap_or_default();
        assert!(
            bad.contains("loopback"),
            "non-loopback vlm endpoint must be refused at load: {bad}"
        );

        let ok = load_transport(
            "desktop",
            json!({"reader":
                {"source": "vlm", "calibration": "x", "endpoint": "http://127.0.0.1:8807"}}),
        )
        .expect("a loopback vlm endpoint loads");
        assert!(
            ok.hosts.iter().any(|h| h.contains("127.0.0.1")),
            "the sidecar host is disclosed in hosts: {:?}",
            ok.hosts
        );
    }

    #[test]
    fn the_environment_supplies_the_cards_engine_and_model() {
        let spec = json!({"hole_band": [1, 2, 300, 4], "board_band": [5, 6, 700, 8]});
        let with = |spec: &Value, vars: &[(&str, &str)]| {
            cards_with_env(spec.as_object().unwrap(), |key| {
                vars.iter().find(|v| v.0 == key).map(|v| v.1.to_string())
            })
        };
        let neural = with(&spec, &[("KESTREL_CARDS_ENGINE", "neural")]);
        assert!(parse_neural_bands(&neural, "t").unwrap().is_some());
        // it overrides the file, both ways
        let mut yaml = spec.clone();
        yaml["engine"] = json!("neural");
        yaml["model"] = json!({"url": "https://models.example/m", "sha256": "0"});
        let off = with(&yaml, &[("KESTREL_CARDS_ENGINE", "template")]);
        assert_eq!(parse_neural_bands(&off, "t"), Ok(None));
        let dir = tempfile::tempdir().unwrap();
        let path = |model| {
            let cards = with(&yaml, &[("KESTREL_CARDS_MODEL", model)]);
            card_model_path(&cards, dir.path(), "t")
        };
        assert_eq!(path("mine.onnx"), Ok("mine.onnx".into()));
        // the same rule as for a path in the file
        assert!(path(r"\\attacker\share\model.onnx").is_err());
        // unset or empty: the file stands
        for vars in [&[][..], &[("KESTREL_CARDS_ENGINE", "")][..]] {
            assert_eq!(Value::Object(with(&yaml, vars)), yaml);
        }
    }

    #[test]
    fn cards_engine_config_parses() {
        let parse = |v: Value| parse_neural_bands(v.as_object().unwrap(), "t");
        assert_eq!(parse(json!({})), Ok(None));
        assert_eq!(parse(json!({"engine": "template"})), Ok(None));
        let ok = json!({"engine": "neural", "hole_band": [1, 2, 3, 4], "board_band": [5, 6, 7, 8]});
        assert_eq!(parse(ok), Ok(Some(([1, 2, 3, 4], [5, 6, 7, 8]))));
        for bad in [
            json!({"engine": "nueral"}),
            json!({"engine": 1}),
            json!({"engine": "neural", "hole_band": [1, 2, 3, 4]}),
            json!({"engine": "neural", "hole_band": [1, 2, 0, 4], "board_band": [5, 6, 7, 8]}),
            json!({"engine": "neural", "hole_band": [1, 2, 3], "board_band": [5, 6, 7, 8]}),
        ] {
            assert!(parse(bad.clone()).is_err(), "{bad}");
        }
    }
}

#[cfg(test)]
mod numbers_trust_tests {
    use super::*;
    use crate::connectors::digit_vision::harvest_number;
    use crate::connectors::number_read::{required_charset, LineRead, NumberFormat, StubFinder};
    use image::Rgb;

    /// An RGB frame with `n` separated tall bright bars on dark felt (upright white-on-dark digits):
    /// `digit_vision::segment` finds `n` tall, non-wide glyphs, none touching a side edge.
    fn bars(n: u32) -> RgbImage {
        let w = 20 * n + 20;
        let mut f = RgbImage::from_pixel(w, 30, Rgb([30, 30, 30]));
        for i in 0..n {
            let x0 = 14 + 20 * i;
            for x in x0..x0 + 5 {
                for y in 5..25 {
                    f.put_pixel(x, y, Rgb([240, 240, 240]));
                }
            }
        }
        f
    }

    /// A positively-blank dark frame (no ink), the size of `bars(3)`.
    fn blank() -> RgbImage {
        RgbImage::from_pixel(80, 30, Rgb([30, 30, 30]))
    }

    /// A frame with one over-wide bright block: `segment` sees a tall-but-WIDE glyph, so
    /// `segmented_glyph_kinds` returns `None` — an Unavailable structure witness.
    fn wide_block() -> RgbImage {
        let mut f = RgbImage::from_pixel(80, 30, Rgb([30, 30, 30]));
        for x in 10..60 {
            for y in 6..24 {
                f.put_pixel(x, y, Rgb([240, 240, 240]));
            }
        }
        f
    }

    /// A frame laid out to match `pattern`, left to right: each `.`/`,` is a short baseline dot,
    /// every other char a tall bar. So `segmented_glyph_kinds` reproduces the pattern's tall/separator
    /// sequence — lets a test corroborate separator POSITION, not just the tall count.
    fn layout_crop(pattern: &str) -> RgbImage {
        let n = pattern.chars().count() as u32;
        let mut f = RgbImage::from_pixel(20 * n + 20, 30, Rgb([30, 30, 30]));
        for (i, ch) in pattern.chars().enumerate() {
            let x0 = 14 + 20 * i as u32;
            let (w, ys) = if ch == '.' || ch == ',' {
                (4, 20..24) // short dot, sitting on the baseline
            } else {
                (5, 5..25) // tall glyph
            };
            for x in x0..x0 + w {
                for y in ys.clone() {
                    f.put_pixel(x, y, Rgb([240, 240, 240]));
                }
            }
        }
        f
    }

    fn gray_of(f: &RgbImage) -> GrayImage {
        DynamicImage::ImageRgb8(f.clone()).to_luma8()
    }

    /// A dark gray crop with bright ink on the LEFT edge column, so a digit may be cut off:
    /// `crop_is_clipped` is true.
    fn clipped_gray() -> GrayImage {
        let mut g = GrayImage::from_pixel(40, 20, image::Luma([30]));
        for y in 0..20 {
            g.put_pixel(0, y, image::Luma([255]));
        }
        g
    }

    /// Read `frame`'s `numbers.n` with a reader sized to it.
    fn read_on(engine: NumbersEngine, template: Option<DigitReader>, frame: &RgbImage) -> Value {
        read_n(
            &reader(engine, template, frame.width(), frame.height()),
            frame,
        )
    }

    /// A template `DigitReader` that reads every tall bar of `f` as a `1` (so `bars(n)` → "11..1").
    fn ones_reader(f: &RgbImage) -> DigitReader {
        let gray = gray_of(f);
        let n = segmented_glyph_kinds(&gray, &DigitConfig::default())
            .map_or(0, |k| k.iter().filter(|&&tall| tall).count());
        let mut tmpl = Vec::new();
        harvest_number(&gray, &"1".repeat(n), &mut tmpl);
        DigitReader::from_templates(tmpl, DigitConfig::default())
    }

    /// A stub line recognizer that always returns `text` with uniform per-char confidence and margin.
    fn stub(text: &str, conf: f64, margin: f64) -> StubFinder {
        let n = text.chars().count();
        StubFinder {
            read: LineRead {
                text: text.to_string(),
                char_conf: vec![conf; n],
                char_margin: vec![margin; n],
            },
            charset: required_charset(&[
                NumberFormat::Chips,
                NumberFormat::Money,
                NumberFormat::Bb,
            ]),
        }
    }

    /// A reader with one `Bright` number slot `n` covering the whole `w`×`h` frame.
    fn reader(engine: NumbersEngine, template: Option<DigitReader>, w: u32, h: u32) -> StateReader {
        StateReader {
            regions: HashMap::new(),
            card_recognizer: None,
            card_slots: vec![],
            cards_engine: CardsEngine::Template,
            numbers_engine: engine,
            number_reader: template,
            number_slots: vec![(
                "n".to_string(),
                RegionInfo { x: 0, y: 0, w, h },
                NumStyle::Bright,
            )],
            italic_number_reader: None,
            upright_number_reader: None,
            italic_prep: ItalicPrep::default(),
            seats: vec![],
            hole_slots: vec![],
            board_slots: vec![],
            hero_card_slots: std::collections::HashSet::new(),
            stability: 1,
            ui: None,
        }
    }

    fn slot(format: NumberFormat) -> SlotNum {
        SlotNum { format }
    }

    fn neural(trust: Trust, model: StubFinder, slot: SlotNum) -> NumbersEngine {
        let mut slots = HashMap::new();
        slots.insert("n".to_string(), slot);
        NumbersEngine::Neural {
            model: Box::new(model),
            trust,
            slots,
        }
    }

    /// The `numbers.n` entry of a read of `frame`.
    fn read_n(r: &StateReader, frame: &RgbImage) -> Value {
        r.read_from_rgb(frame)["numbers"]["n"].clone()
    }

    // ---- contract: the template engine is byte-identical --------------------

    #[test]
    fn the_template_engine_numbers_json_is_unchanged() {
        let f = bars(3);
        let r = reader(NumbersEngine::Template, Some(ones_reader(&f)), 80, 30);
        let got = read_n(&r, &f);
        // exact shape/value, with NO `precision` or engine field added on the template path
        assert_eq!(
            got,
            json!({"value": 111.0, "text": "111", "reliable": true})
        );
        assert!(got.get("precision").is_none(), "{got}");
    }

    // ---- shadow: emit the template value, never the neural one --------------

    #[test]
    fn shadow_emits_the_template_value_despite_a_disagreeing_neural() {
        let f = bars(3);
        let template = read_n(
            &reader(NumbersEngine::Template, Some(ones_reader(&f)), 80, 30),
            &f,
        );
        // the neural read says something else, but shadow must emit the template value byte-for-byte
        let engine = neural(
            Trust::Shadow,
            stub("999", 0.9, 0.9),
            slot(NumberFormat::Chips),
        );
        let shadow = read_n(&reader(engine, Some(ones_reader(&f)), 80, 30), &f);
        assert_eq!(shadow, template);
        assert_eq!(shadow["value"], json!(111.0));
        assert!(shadow.get("precision").is_none(), "{shadow}");
    }

    // ---- agree: value only on a match; veto, never add ----------------------

    #[test]
    fn agree_emits_only_when_the_readers_match() {
        let f = bars(3);
        // agree → the shared value
        let engine = neural(
            Trust::Agree,
            stub("111", 0.9, 0.9),
            slot(NumberFormat::Chips),
        );
        let got = read_n(&reader(engine, Some(ones_reader(&f)), 80, 30), &f);
        assert_eq!(got["value"], json!(111.0));
        assert_eq!(got["reliable"], json!(true));

        // disagree → null (neural vetoes)
        let engine = neural(
            Trust::Agree,
            stub("205", 0.9, 0.9),
            slot(NumberFormat::Chips),
        );
        let got = read_n(&reader(engine, Some(ones_reader(&f)), 80, 30), &f);
        assert_eq!(got["value"], Value::Null);

        // template silent → null (neural may never ADD a value the template did not have)
        let engine = neural(
            Trust::Agree,
            stub("111", 0.9, 0.9),
            slot(NumberFormat::Chips),
        );
        let got = read_n(&reader(engine, None, 80, 30), &f);
        assert_eq!(got["value"], Value::Null);
    }

    /// final-review fix: `agree` must also reject a CLIPPED crop (L1), like `solo`. A clipped number
    /// can read as a confident wrong one, and both readers can truncate it to the SAME wrong string —
    /// which would otherwise satisfy `agree`. The clip check makes `agree` abstain → null. Strictly
    /// fail-closed: it only ever WITHHOLDS a value, never adds one.
    #[test]
    fn agree_abstains_on_a_clipped_crop_even_when_the_readers_match() {
        let read = number_read::LineRead {
            text: "99".to_string(),
            char_conf: vec![0.9, 0.9],
            char_margin: vec![0.5, 0.5],
        };
        let template = NumberReading {
            value: Some(99.0),
            text: "99".to_string(),
            reliable: true,
        };
        // clipped crop → abstain, though neural and template agree on "99"
        let clipped = clipped_gray();
        assert!(number_read::crop_is_clipped(&clipped));
        let got = agree_number_json(&read, &clipped, Some(&template), NumberFormat::Chips);
        assert_eq!(got["value"], Value::Null, "clipped must abstain: {got}");
        // control: the SAME matching readers on a CLEAN crop do agree → the clip is what withholds
        let clean = gray_of(&blank());
        assert!(!number_read::crop_is_clipped(&clean));
        let got = agree_number_json(&read, &clean, Some(&template), NumberFormat::Chips);
        assert_eq!(got["value"], json!(99.0), "clean must agree: {got}");
    }

    // ---- solo: neural value on a clean read; no silent template fallback -----

    #[test]
    fn solo_emits_the_neural_value_when_the_gate_passes() {
        let f = bars(3);
        let engine = neural(
            Trust::Solo,
            stub("205", 0.9, 0.5),
            slot(NumberFormat::Chips),
        );
        // template silent: the solo value rests on L0-L3 alone
        let got = read_n(&reader(engine, None, 80, 30), &f);
        assert_eq!(got["value"], json!(205.0));
        assert_eq!(got["reliable"], json!(true));
        assert_eq!(got["precision"], json!(0.0));
    }

    #[test]
    fn solo_a_disagreeing_template_forces_null_with_no_fallback() {
        let f = bars(3);
        // the neural read is clean (and would pass the gate), but the template disagrees → null,
        // and NOT the template's own 111 (no fallback).
        let engine = neural(
            Trust::Solo,
            stub("205", 0.9, 0.5),
            slot(NumberFormat::Chips),
        );
        let got = read_n(&reader(engine, Some(ones_reader(&f)), 80, 30), &f);
        assert_eq!(got["value"], Value::Null);
        assert_ne!(got["value"], json!(111.0));
    }

    #[test]
    fn solo_a_neural_abstain_is_null_never_the_template() {
        let f = bars(3);
        // neural text matches the template (so the disagree-veto does NOT fire), but its confidence is
        // below the floor → L2 abstain. The result is null, never the template's 111 (no fallback).
        let engine = neural(
            Trust::Solo,
            stub("111", 0.1, 0.5),
            slot(NumberFormat::Chips),
        );
        let got = read_n(&reader(engine, Some(ones_reader(&f)), 80, 30), &f);
        assert_eq!(got["value"], Value::Null, "{got}");
        assert_ne!(got["value"], json!(111.0));
    }

    // ---- fix #4+5 (carry #1): an empty slot NEVER fabricates a 0 on the neural path --

    #[test]
    fn solo_never_fabricates_a_zero_for_an_empty_slot() {
        // FAIL CLOSED: `empty_is_zero` is NOT honored on the neural path (Phase-2 must first thread
        // blind status and calibrate the ink floor) — a positively-blank read resolves to null, not 0.
        let engine = neural(Trust::Solo, stub("", 0.9, 0.9), slot(NumberFormat::Chips));
        let got = read_n(&reader(engine, None, 80, 30), &blank());
        assert_eq!(got["value"], Value::Null, "{got}");

        // an empty read on an INKED crop is also null (a failed read, Unreadable) — never a 0
        let engine = neural(Trust::Solo, stub("", 0.9, 0.9), slot(NumberFormat::Chips));
        let got = read_n(&reader(engine, None, 80, 30), &bars(3));
        assert_eq!(got["value"], Value::Null, "{got}");
    }

    // ---- carry #2: an abbreviated amount keeps its precision on the neural path

    #[test]
    fn solo_carries_precision_for_an_abbreviated_amount() {
        // "1.2M" segments to tall, separator, tall, tall — the layout matches the predicted kinds
        let f = layout_crop("1.2M");
        let engine = neural(
            Trust::Solo,
            stub("1.2M", 0.9, 0.5),
            slot(NumberFormat::Money),
        );
        let got = read_on(engine, None, &f);
        assert_eq!(got["value"], json!(1_200_000.0));
        assert_eq!(got["reliable"], json!(true));
        // the imprecision is visible, so a consumer cannot size a raise off it
        assert_eq!(got["precision"], json!(50_000.0));
    }

    // ---- fix #1: a dropped/added decimal separator must not pass the gate ----

    #[test]
    fn solo_rejects_a_dropped_decimal_separator() {
        // screen shows "12.50"; the neural read lost the point → "1250", a 100x error. The tall-glyph
        // count matches (4 vs 4), so only a SEPARATOR-aware witness catches it.
        let f = layout_crop("12.50");
        let engine = neural(
            Trust::Solo,
            stub("1250", 0.9, 0.5),
            slot(NumberFormat::Money),
        );
        let got = read_on(engine, None, &f);
        assert_eq!(got["value"], Value::Null, "{got}");
    }

    #[test]
    fn solo_accepts_a_matching_decimal_separator() {
        // the same crop, read correctly as "12.50" → the separator position agrees → emit
        let f = layout_crop("12.50");
        let engine = neural(
            Trust::Solo,
            stub("12.50", 0.9, 0.5),
            slot(NumberFormat::Money),
        );
        let got = read_on(engine, None, &f);
        assert_eq!(got["value"], json!(12.50), "{got}");
        assert_eq!(got["reliable"], json!(true));
    }

    // ---- carry #5: an Unavailable structure witness is not a pass -----------

    #[test]
    fn solo_an_unavailable_structure_witness_does_not_pass() {
        // L0-L2 pass, but the crop will not segment cleanly → L3 Unavailable (NOT a pass) → null
        let engine = neural(
            Trust::Solo,
            stub("205", 0.9, 0.5),
            slot(NumberFormat::Chips),
        );
        let got = read_n(&reader(engine, None, 80, 30), &wide_block());
        assert_eq!(got["value"], Value::Null, "{got}");
    }

    // ---- parsing: env override, conservation tol, table_chips ---------------

    #[test]
    fn the_environment_supplies_the_numbers_engine_and_model() {
        let spec = json!({"digits_dir": "d"});
        let with = |spec: &Value, vars: &[(&str, &str)]| {
            numbers_with_env(spec.as_object().unwrap(), |k| {
                vars.iter().find(|v| v.0 == k).map(|v| v.1.to_string())
            })
        };
        let neural = with(&spec, &[("KESTREL_NUMBERS_ENGINE", "neural")]);
        assert_eq!(neural.get("engine").and_then(Value::as_str), Some("neural"));
        // it overrides the file, both ways
        let mut yaml = spec.clone();
        yaml["engine"] = json!("neural");
        yaml["model"] = json!("m.onnx");
        let off = with(&yaml, &[("KESTREL_NUMBERS_ENGINE", "template")]);
        assert_eq!(off.get("engine").and_then(Value::as_str), Some("template"));
        let m = with(&yaml, &[("KESTREL_NUMBERS_MODEL", "mine.onnx")]);
        assert_eq!(m.get("model").and_then(Value::as_str), Some("mine.onnx"));
        // unset or empty: the file stands
        for vars in [&[][..], &[("KESTREL_NUMBERS_ENGINE", "")][..]] {
            assert_eq!(Value::Object(with(&yaml, vars)), yaml);
        }
    }

    #[test]
    fn a_bad_conservation_tol_is_refused_at_load() {
        let m = json!({"numbers": {"conservation_tol": -0.5}});
        let why = StateReader::from_transport(m.as_object().unwrap(), "t")
            .err()
            .unwrap_or_default();
        assert!(why.contains("conservation_tol"), "{why}");
        let m = json!({"numbers": {"conservation_tol": "x"}});
        assert!(StateReader::from_transport(m.as_object().unwrap(), "t").is_err());
    }

    #[test]
    fn table_chips_must_be_a_slot_name() {
        let m = json!({"numbers": {"table_chips": 5}});
        let why = StateReader::from_transport(m.as_object().unwrap(), "t")
            .err()
            .unwrap_or_default();
        assert!(why.contains("table_chips"), "{why}");
    }

    /// fix #3 (act guard): a neural reader at solo/agree trust sets the money value a consumer could
    /// size a bet from; a connector that can ACT on it (a `control` section) must not pair with that
    /// until there is an act-level confirm (Phase-2). Refused at LOAD, naming the conflict. shadow
    /// emits the TEMPLATE value, so it may always pair with a control section.
    #[cfg(feature = "neural-reader")]
    #[test]
    fn a_neural_reader_that_can_act_is_refused_at_load() {
        let control = json!({"targets": {"fold": [0, 0, 1, 1]}});
        let why = |trust: &str, with_control: bool| {
            let mut m = json!({"numbers": {"engine": "neural", "trust": trust}});
            if with_control {
                m["control"] = control.clone();
            }
            StateReader::from_transport(m.as_object().unwrap(), "t")
                .err()
                .unwrap_or_default()
        };
        // solo/agree + a control section → refused up front, naming the act conflict
        for trust in ["solo", "agree"] {
            assert!(
                why(trust, true).contains("must not drive an action"),
                "{trust} + control should be refused, got {:?}",
                why(trust, true)
            );
        }
        // the SAME trust with no control section passes the guard (next error is the missing dir)
        assert!(!why("solo", false).contains("must not drive an action"));
        // shadow emits the template value, so it may pair with a control section
        assert!(!why("shadow", true).contains("must not drive an action"));
    }

    /// Feature-off: a `neural` numbers spec refuses to load at EVERY trust level (no silent degrade
    /// to the template reader — a wrong amount is direct EV loss). Mirrors the card-path hard refuse.
    #[cfg(not(feature = "neural-reader"))]
    #[test]
    fn a_feature_off_build_refuses_a_neural_numbers_spec() {
        for trust in ["shadow", "agree", "solo"] {
            let m = json!({"numbers": {"engine": "neural", "trust": trust}});
            let why = StateReader::from_transport(m.as_object().unwrap(), "t")
                .err()
                .unwrap_or_default();
            assert!(why.contains("neural-reader"), "{trust}: {why}");
        }
    }
}

#[cfg(test)]
mod template_runout_tests {
    use super::*;
    use crate::connectors::card_vision::{fit_to_canvas, SuitProfile};

    const FELT: image::Rgb<u8> = image::Rgb([30, 90, 50]);
    const WHITE: image::Rgb<u8> = image::Rgb([250, 250, 250]);

    /// The board slots of the spin and of the 6-max connectors, as (x, y, w, h).
    const SPIN: [[u32; 4]; 5] = [
        [432, 320, 76, 110],
        [516, 320, 76, 110],
        [600, 320, 76, 110],
        [684, 320, 76, 110],
        [768, 320, 76, 110],
    ];
    const SIX_MAX: [[u32; 4]; 5] = [
        [428, 314, 86, 116],
        [518, 314, 88, 116],
        [610, 314, 90, 116],
        [683, 314, 84, 116],
        [768, 314, 84, 116],
    ];
    const HOLE: [u32; 4] = [594, 550, 66, 70];

    /// Card tops as recorded on a run-it-twice hand: the board's row, and the two runouts.
    const ROW: u32 = 314;
    const UPPER: u32 = 255;
    const LOWER: u32 = 373;

    /// A reader whose templates accept anything inked, so only a guard can hold a slot back.
    fn reader(slots: [[u32; 4]; 5]) -> StateReader {
        let glyph = fit_to_canvas(&GrayImage::from_pixel(20, 20, image::Luma([255])));
        let cfg = CardConfig {
            rank_threshold: 0.0,
            rank_margin: 0.0,
            rank_floor: 0.0,
            rank_clear_margin: 0.0,
            suit_threshold: 0.0,
            suit_margin: 0.0,
            profile: SuitProfile::Simulator,
        };
        let board = ["board1", "board2", "board3", "board4", "board5"];
        let m = json!({"hole": ["hole1"], "board": board});
        let mut r = StateReader::from_transport(m.as_object().unwrap(), "t").unwrap();
        r.card_recognizer = Some(CardRecognizer::from_templates(
            vec![("A".into(), glyph.clone())],
            vec![("hearts".into(), glyph.clone()), ("clubs".into(), glyph)],
            cfg,
        ));
        r.card_slots = board
            .iter()
            .zip(slots)
            .chain([(&"hole1", HOLE)])
            .map(|(name, [x, y, w, h])| (name.to_string(), RegionInfo { x, y, w, h }))
            .collect();
        r
    }

    /// A card face 115 tall with red rank and suit ink, its left edge at column `col` of the board.
    fn card(f: &mut RgbImage, x: u32, y: u32) {
        let fill = |f: &mut RgbImage, x, y, w, h, ink| {
            for px in x..x + w {
                for py in y..y + h {
                    f.put_pixel(px, py, ink);
                }
            }
        };
        fill(f, x, y, 76, 115, WHITE);
        let red = image::Rgb([200, 20, 20]);
        fill(f, x + 8, y + 10, 10, 18, red);
        fill(f, x + 8, y + 36, 18, 18, red);
    }

    /// A felt table with hero's card and a card at each (board column, top).
    fn table(cards: &[(usize, u32)]) -> RgbImage {
        let mut f = RgbImage::from_pixel(1280, 800, FELT);
        card(&mut f, HOLE[0], HOLE[1]);
        for &(col, top) in cards {
            card(&mut f, SPIN[col][0], top);
        }
        f
    }

    /// The flop, with the given further cards.
    fn flop_and(more: &[(usize, u32)]) -> RgbImage {
        let mut cards = vec![(0, ROW), (1, ROW), (2, ROW)];
        cards.extend_from_slice(more);
        table(&cards)
    }

    fn assert_board_unknown(f: &RgbImage, what: &str) {
        for slots in [SPIN, SIX_MAX] {
            let r = reader(slots);
            let gray = DynamicImage::ImageRgb8(f.clone()).to_luma8();
            for doc in [r.read_from_rgb(f), r.read_from(&gray)] {
                assert_eq!(doc["board"], Value::Null, "{what}");
                for n in 1..=5 {
                    let card = &doc["cards"][format!("board{n}")];
                    assert_eq!(card["code"], Value::Null, "{what} board{n}");
                    assert_eq!(card["abstained"], json!(true), "{what} board{n}");
                }
                assert_eq!(doc["hole"].as_array().map(Vec::len), Some(1), "{what}");
            }
        }
    }

    #[test]
    fn both_runouts_leave_the_board_unknown() {
        let f = flop_and(&[(3, UPPER), (3, LOWER), (4, UPPER), (4, LOWER)]);
        assert_board_unknown(&f, "both runouts");
    }

    #[test]
    fn the_first_runout_alone_is_not_read_as_the_flop() {
        assert_board_unknown(&flop_and(&[(3, UPPER)]), "upper row");
    }

    #[test]
    fn a_lower_row_alone_is_not_read_as_the_board() {
        let f = table(&[(0, LOWER), (1, LOWER), (2, LOWER), (3, LOWER), (4, LOWER)]);
        assert_board_unknown(&f, "lower row");
    }

    #[test]
    fn a_single_row_board_still_reads() {
        for slots in [SPIN, SIX_MAX] {
            for n in [0, 3, 4, 5] {
                let cards: Vec<_> = (0..n).map(|col| (col, ROW)).collect();
                let doc = reader(slots).read_from_rgb(&table(&cards));
                assert_eq!(doc["board"].as_array().map(Vec::len), Some(n), "{n} cards");
            }
        }
    }

    #[test]
    fn a_shown_hand_well_under_the_board_does_not_hide_it() {
        // where another seat's shown card was recorded
        let doc = reader(SPIN).read_from_rgb(&flop_and(&[(0, 444)]));
        assert_eq!(doc["board"].as_array().map(Vec::len), Some(3));
    }
}

#[cfg(all(test, feature = "vlm-reader"))]
mod vlm_gate_tests {
    use super::*;
    use serde_json::json;

    // a one-seat M1 doc: pot, seat "1" stack/bet, board, hole.
    fn doc(pot: f64, stack: f64, bet: f64, board: &[&str], hole: &[&str]) -> Value {
        json!({
            "players": [{"id": "1", "stack": stack, "bet": bet, "in_hand": true}],
            "board": board,
            "hole": hole,
            "numbers": {"pot": {"value": pot}},
        })
    }

    #[test]
    fn vlm_template_agree_emits() {
        // vlm and template agree on cards + money → the gate passes (caller emits the vlm doc).
        let vlm = doc(0.50, 98.0, 2.0, &["3h", "Kc", "Qc"], &["Ah", "Ad"]);
        let tmpl = doc(0.50, 98.0, 2.0, &["3h", "Kc", "Qc"], &["Ah", "Ad"]);
        assert!(corroborate_vlm(&vlm, Some(&tmpl), 0.0, None).is_ok());
    }

    #[test]
    fn vlm_template_money_disagree_abstains() {
        // vlm pot 0.05, template pot 0.50 → abstain (NEITHER value is emitted).
        let vlm = doc(0.05, 98.0, 2.0, &["3h", "Kc", "Qc"], &[]);
        let tmpl = doc(0.50, 98.0, 2.0, &["3h", "Kc", "Qc"], &[]);
        let err = corroborate_vlm(&vlm, Some(&tmpl), 0.0, None).unwrap_err();
        assert!(err.contains("pot"), "{err}");
    }

    #[test]
    fn vlm_card_disagree_abstains() {
        // a board card the template read differently from the vlm → abstain (rank-gate).
        let vlm = doc(0.50, 98.0, 2.0, &["3h", "Kc", "Qc"], &[]);
        let tmpl = doc(0.50, 98.0, 2.0, &["3h", "Kc", "Jd"], &[]);
        assert!(corroborate_vlm(&vlm, Some(&tmpl), 0.0, None).is_err());
    }

    #[test]
    fn vlm_money_conservation_violation_abstains() {
        // sum(stack+bet)+pot inconsistent with table_chips beyond tol → abstain.
        // stacks+bets = 98 + 2 = 100; pot 0.50 → 100.50, so a claimed total of 1000 violates it.
        let vlm = doc(0.50, 98.0, 2.0, &["3h"], &[]);
        let tmpl = doc(0.50, 98.0, 2.0, &["3h"], &[]);
        let err = corroborate_vlm(&vlm, Some(&tmpl), 0.0, Some(1000.0)).unwrap_err();
        assert!(err.contains("conservation"), "{err}");
        // …and it holds when the total matches (100 + 0.50).
        assert!(corroborate_vlm(&vlm, Some(&tmpl), 0.0, Some(100.5)).is_ok());
    }

    #[test]
    fn vlm_conservation_runs_without_a_template() {
        // C1: the conservation sub-gate must apply even with NO template (no frame config) — it is a
        // property of the VLM doc alone. A connector that sets table_chips but reads no templates
        // must still have its VLM money read conservation-checked.
        let vlm = doc(0.50, 98.0, 2.0, &["3h"], &[]); // sum(stack+bet)+pot = 100.50
        let err = corroborate_vlm(&vlm, None, 0.0, Some(1000.0)).unwrap_err();
        assert!(err.contains("conservation"), "{err}");
        assert!(corroborate_vlm(&vlm, None, 0.0, Some(100.5)).is_ok());
    }

    #[test]
    fn vlm_reader_needs_something_to_corroborate_against() {
        // C1 + finding-1 load guard: a vlm reader must be able to CROSS-CHECK its money read — either
        // the template reads money (arg 1) or a table_chips total is set. Card/UI-only config (arg 1
        // false) with no total means money would run unchecked → refused.
        assert!(vlm_reader_corroboration_ok("t", false, None).is_err()); // nothing checks money
        assert!(vlm_reader_corroboration_ok("t", true, None).is_ok()); // template money slots
        assert!(vlm_reader_corroboration_ok("t", false, Some(100.0)).is_ok()); // conservation total
    }

    #[test]
    fn vlm_missing_value_is_disagreement() {
        // security review (fail-open-corroboration): a value the template read RELIABLY but the VLM
        // DID NOT report must count as a disagreement (abstain), not a silent pass — otherwise the
        // VLM could drop a money field or a board card the template saw and slip the gate.

        // (a) the VLM omits the pot the template read.
        let v_no_pot = json!({
            "players": [{"id": "1", "stack": 98.0, "bet": 2.0, "in_hand": true}],
            "board": ["3h"], "hole": [], "numbers": {},
        });
        let tmpl = doc(0.50, 98.0, 2.0, &["3h"], &[]);
        let err = corroborate_vlm(&v_no_pot, Some(&tmpl), 0.0, None).unwrap_err();
        assert!(err.contains("pot"), "{err}");

        // (b) the VLM board is SHORTER than the template's (it missed a card the template read).
        let v_short = doc(0.50, 98.0, 2.0, &["3h", "Kc"], &[]);
        let t_full = doc(0.50, 98.0, 2.0, &["3h", "Kc", "Qc"], &[]);
        assert!(corroborate_vlm(&v_short, Some(&t_full), 0.0, None).is_err());

        // (c) the template read money for a seat the VLM does not report at all.
        let v_one = json!({
            "players": [{"id": "1", "stack": 98.0, "bet": 2.0, "in_hand": true}],
            "board": [], "hole": [], "numbers": {"pot": {"value": 0.50}},
        });
        let t_two = json!({
            "players": [
                {"id": "1", "stack": 98.0, "bet": 2.0, "in_hand": true},
                {"id": "2", "stack": 50.0, "bet": 0.0, "in_hand": true},
            ],
            "board": [], "hole": [], "numbers": {"pot": {"value": 0.50}},
        });
        let err = corroborate_vlm(&v_one, Some(&t_two), 0.0, None).unwrap_err();
        assert!(err.contains("seat 2"), "{err}");
    }

    #[test]
    fn vlm_uncorroborated_money_abstains_without_conservation() {
        // finding-1 STRICT: a VLM money value the template could NOT read this frame, with no
        // table_chips total to conservation-check it, has nothing cross-checking it → abstain.
        // vlm reads pot 0.50 + seat money; the template read the cards but NOT the pot.
        let vlm = doc(0.50, 98.0, 2.0, &["3h"], &[]);
        let t_no_pot = json!({
            "players": [{"id": "1", "stack": 98.0, "bet": 2.0, "in_hand": true}],
            "board": ["3h"], "hole": [], "numbers": {},
        });
        let err = corroborate_vlm(&vlm, Some(&t_no_pot), 0.0, None).unwrap_err();
        assert!(err.contains("pot") && err.contains("table_chips"), "{err}");

        // a table_chips total IS the backstop: with conservation available, the same read is accepted
        // (pot 0.50 + stack 98 + bet 2 = 100.50).
        assert!(corroborate_vlm(&vlm, Some(&t_no_pot), 0.0, Some(100.5)).is_ok());
    }

    #[test]
    fn vlm_to_act_disagreement_abstains() {
        // state-drift: when the template's action-bar probe contradicts the VLM's turn signal, the
        // read abstains rather than letting a hallucinated turn drive an out-of-turn act.
        let vlm = json!({
            "players": [{"id": "1", "stack": 98.0, "bet": 2.0, "in_hand": true}],
            "board": ["3h"], "hole": [], "numbers": {"pot": {"value": 0.50}}, "to_act": true,
        });
        let tmpl = json!({
            "players": [{"id": "1", "stack": 98.0, "bet": 2.0, "in_hand": true}],
            "board": ["3h"], "hole": [], "numbers": {"pot": {"value": 0.50}}, "to_act": false,
        });
        let err = corroborate_vlm(&vlm, Some(&tmpl), 0.0, None).unwrap_err();
        assert!(err.contains("to_act"), "{err}");
        // agreement is fine.
        let tmpl_ok = json!({
            "players": [{"id": "1", "stack": 98.0, "bet": 2.0, "in_hand": true}],
            "board": ["3h"], "hole": [], "numbers": {"pot": {"value": 0.50}}, "to_act": true,
        });
        assert!(corroborate_vlm(&vlm, Some(&tmpl_ok), 0.0, None).is_ok());
    }

    #[test]
    fn vlm_invented_money_seat_abstains_without_conservation() {
        // security review (money-gate bypass): the template-seat loop does not visit a VLM seat that
        // has no template counterpart. A VLM seat carrying money the template never read, with no
        // conservation total to sum it in, is uncorroborated → abstain.
        let vlm = json!({
            "players": [
                {"id": "1", "stack": 98.0, "bet": 2.0, "in_hand": true},
                {"id": "2", "stack": 50.0, "bet": 0.0, "in_hand": true},
            ],
            "board": ["3h"], "hole": [], "numbers": {"pot": {"value": 0.50}},
        });
        let tmpl = json!({
            "players": [{"id": "1", "stack": 98.0, "bet": 2.0, "in_hand": true}],
            "board": ["3h"], "hole": [], "numbers": {"pot": {"value": 0.50}},
        });
        let err = corroborate_vlm(&vlm, Some(&tmpl), 0.0, None).unwrap_err();
        assert!(err.contains("seat 2"), "{err}");
        // with a conservation total the invented seat IS summed in (98+2 + 50+0 + 0.50 = 150.50).
        assert!(corroborate_vlm(&vlm, Some(&tmpl), 0.0, Some(150.5)).is_ok());
    }
}

#[cfg(all(test, feature = "vlm-reader"))]
mod vlm_control_tests {
    use super::*;
    use serde_json::json;
    use std::io::{Read, Write};

    // ---- pure decision helpers (the money-safety surface), tested directly like plan_actions ----

    #[test]
    fn raise_size_maps_to_nearest_preset() {
        assert_eq!(nearest_preset(100.0, 100.0, None), Preset::Pot); // pot-sized -> Pot
        assert_eq!(nearest_preset(100.0, 52.0, None), Preset::Half); // ~half -> 1/2
        assert_eq!(nearest_preset(100.0, 75.0, None), Preset::ThreeQuarter); // ~3/4
        assert_eq!(nearest_preset(100.0, 20.0, None), Preset::Min); // tiny -> Min
        assert_eq!(nearest_preset(100.0, 1000.0, Some(1000.0)), Preset::AllIn); // shove -> All-In
        assert_eq!(nearest_preset(0.0, 50.0, None), Preset::Min); // no pot to size against -> Min
    }

    #[test]
    fn vlm_raise_abstains_on_unreadable_sizing() {
        // I2: fail-closed — an unreadable pot or hero stack/bet must abstain (Err), not min-bet.
        // deep stack (ceiling 900) so a raise-to of 100 is pot-sized, not all-in.
        let full = json!({
            "players": [{"id": "1", "stack": 900.0, "bet": 0.0}],
            "numbers": {"pot": {"value": 100.0}},
        });
        assert_eq!(vlm_raise_preset(&full, "1", 100.0).unwrap(), Preset::Pot);
        // pot missing -> abstain
        let no_pot = json!({"players": [{"id": "1", "stack": 900.0, "bet": 0.0}]});
        assert!(vlm_raise_preset(&no_pot, "1", 100.0).is_err());
        // hero stack missing -> abstain (cannot detect all-in)
        let no_stack = json!({
            "players": [{"id": "1", "bet": 0.0}],
            "numbers": {"pot": {"value": 100.0}},
        });
        assert!(vlm_raise_preset(&no_stack, "1", 100.0).is_err());
    }

    #[test]
    fn vlm_ground_fold_clicks_point() {
        // a grounded pixel point becomes a left-click there (the sidecar already rescaled to px).
        let a = ground_to_action(Some([806.0, 719.0]), None, "the Fold button").unwrap();
        assert_eq!(
            a,
            PlannedAction::Click {
                x: 806,
                y: 719,
                button: MouseButton::Left
            }
        );
    }

    #[test]
    fn vlm_ground_fail_money_act_abstains() {
        // /ground returned null AND no geometry fallback configured -> abstain (Err), no click.
        assert!(ground_to_action(None, None, "the Call or Check button").is_err());
        // but a configured geometry fallback is used when grounding fails.
        let rect = RegionInfo {
            x: 900,
            y: 700,
            w: 100,
            h: 40,
        };
        let a = ground_to_action(None, Some(&rect), "the Call or Check button").unwrap();
        assert_eq!(
            a,
            PlannedAction::Click {
                x: 950,
                y: 720,
                button: MouseButton::Left
            }
        );
    }

    #[test]
    fn vlm_act_verify_mismatch_halts() {
        // post-click re-read STILL shows hero-to-act with no chips/board change -> NotAdvanced (halt).
        let before = json!({"players": [{"id": "1", "bet": 0.0}], "board": ["3h"], "to_act": true});
        let after = before.clone();
        assert!(matches!(
            verify_vlm_act(&before, &after, &Move::Call, "1"),
            VerifyOutcome::NotAdvanced(_)
        ));
        // …and the action registering (turn passed) verifies.
        let passed =
            json!({"players": [{"id": "1", "bet": 0.0}], "board": ["3h"], "to_act": false});
        assert!(matches!(
            verify_vlm_act(&before, &passed, &Move::Call, "1"),
            VerifyOutcome::Advanced
        ));
    }

    #[test]
    fn vlm_turn_ok_requires_positive_to_act() {
        // state-drift gate: the vlm act path fires only on a frame that POSITIVELY shows hero's turn.
        assert!(vlm_turn_ok(&json!({"to_act": true})).is_ok());
        assert!(vlm_turn_ok(&json!({"to_act": false})).is_err());
        assert!(vlm_turn_ok(&json!({})).is_err()); // absent/null → fail closed
    }

    #[test]
    fn vlm_raise_needs_hero_bet_to_rise() {
        // insufficient-action-verification: a RAISE is confirmed only when the hero's committed bet
        // actually rises — a street change alone (board grew) while it is still hero's turn is NOT
        // proof the raise committed.
        let before = json!({"players": [{"id": "1", "bet": 2.0}], "board": ["3h"], "to_act": true});
        let board_only = json!({
            "players": [{"id": "1", "bet": 2.0}], "board": ["3h", "Kc", "Qc"], "to_act": true,
        });
        assert!(matches!(
            verify_vlm_act(&before, &board_only, &Move::RaiseTo(20.0), "1"),
            VerifyOutcome::NotAdvanced(_)
        ));
        // the hero's bet rising IS proof.
        let bet_rose =
            json!({"players": [{"id": "1", "bet": 20.0}], "board": ["3h"], "to_act": true});
        assert!(matches!(
            verify_vlm_act(&before, &bet_rose, &Move::RaiseTo(20.0), "1"),
            VerifyOutcome::Advanced
        ));
    }

    #[test]
    fn vlm_check_that_commits_chips_fails() {
        // security review: a "check" that moved the hero's chips is an accidental Call — fail even if
        // the turn then passed (the turn-passed shortcut must NOT rescue it).
        let before = json!({
            "players": [{"id": "1", "bet": 0.0, "stack": 100.0}], "board": ["3h"], "to_act": true,
        });
        // bet rose AND turn passed (to_act false) — an accidental call on the Check/Call region.
        let committed = json!({
            "players": [{"id": "1", "bet": 5.0, "stack": 95.0}], "board": ["3h"], "to_act": false,
        });
        assert!(matches!(
            verify_vlm_act(&before, &committed, &Move::Check, "1"),
            VerifyOutcome::NotAdvanced(_)
        ));
        // a genuine free check that advances the street is fine.
        let free = json!({
            "players": [{"id": "1", "bet": 0.0, "stack": 100.0}],
            "board": ["3h", "Kc", "Qc"], "to_act": true,
        });
        assert!(matches!(
            verify_vlm_act(&before, &free, &Move::Check, "1"),
            VerifyOutcome::Advanced
        ));
    }

    #[test]
    fn vlm_toctou_abstains_on_drift() {
        // security review: a deterministic re-read of the grounding frame must match the pre-act read
        // or the click abstains — the hand/street/turn moving between read and click is a drift.
        let before = json!({"board": ["3h", "Kc"], "to_act": true});
        assert!(
            frame_still_actionable(&before, &json!({"board": ["3h", "Kc"], "to_act": true}))
                .is_ok()
        );
        assert!(
            frame_still_actionable(&before, &json!({"board": ["3h", "Kc"], "to_act": false}))
                .is_err()
        );
        assert!(
            frame_still_actionable(&before, &json!({"board": ["3h", "Kc"], "finished": true}))
                .is_err()
        );
        assert!(frame_still_actionable(
            &before,
            &json!({"board": ["3h", "Kc", "Qc"], "to_act": true})
        )
        .is_err());
    }

    // ---- the /ground HTTP client (desktop_vlm::ground_point), against a one-shot stub ------------

    /// Bind a loopback TcpListener, answer ONE request with `200 {"point": <point>}`, return the URL.
    fn stub_ground(point: &str) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let body = format!("{{\"point\": {point}}}");
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    #[test]
    fn ground_point_parses_pixel() {
        let url = stub_ground("[806, 719]");
        let got = desktop_vlm::ground_point(
            &url,
            "/tmp/frame.png",
            "the Fold button",
            std::time::Duration::from_secs(5),
            None,
        )
        .unwrap();
        assert_eq!(got, Some([806.0, 719.0]));
    }

    #[test]
    fn ground_point_null_is_none() {
        let url = stub_ground("null");
        let got = desktop_vlm::ground_point(
            &url,
            "/tmp/frame.png",
            "the All-In button",
            std::time::Duration::from_secs(5),
            None,
        )
        .unwrap();
        assert_eq!(got, None);
    }

    // ---- loopback enforcement on the control endpoint (SSRF / frame-exfil guard) -----------------

    #[test]
    fn control_vlm_endpoint_must_be_loopback() {
        let ok = json!({"source": "vlm", "endpoint": "http://127.0.0.1:8807"});
        assert!(parse_control_source(ok.as_object().unwrap(), "t").is_ok());
        let bad = json!({"source": "vlm", "endpoint": "http://10.0.0.5:8807"});
        assert!(parse_control_source(bad.as_object().unwrap(), "t").is_err());
    }
}

#[cfg(all(test, not(feature = "vlm-reader")))]
mod vlm_control_nofeature_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn control_source_vlm_refuses_without_feature() {
        let ctl = json!({"source": "vlm"});
        let err = parse_control_source(ctl.as_object().unwrap(), "t")
            .expect_err("vlm control source must refuse to parse without the vlm-reader feature");
        assert!(err.contains("vlm-reader"), "{err}");
    }
}
