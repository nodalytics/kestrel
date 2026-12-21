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
//!   cards:
//!     ranks_dir: "templates/ranks"   # 64x64 grayscale rank glyph templates
//!     suits_dir: "templates/suits"   # 64x64 grayscale suit symbol templates
//!     rank_floor: 0.80               # optional threshold overrides
//!     slots:
//!       board1: [428, 314, 86, 116]  # [x, y, w, h] of each card on screen
//!       hole1:  [700, 800, 86, 116]
//!   numbers:
//!     digits_dir: "templates/digits" # 64x64 grayscale 0-9 (+ $) glyph templates
//!     margin: 0.08                   # optional threshold/margin overrides
//!     slots:
//!       pot:     [600, 300, 120, 24] # [x, y, w, h] of each amount on screen
//!       p1_stack: [188, 436, 94, 23]
//! ```
//!
//! Routes use an `op` field:
//! - `{op: state}` — capture the table state from screen (regions + templates + recognised
//!   `cards`, each `{rank, suit, code, rank_confidence, suit_confidence}`, + read `numbers`,
//!   each `{value, text, reliable}`; `value` is null when the read is not reliable)
//! - `{op: find, template: name}` — find a template on screen
//! - `{op: click, template: name}` — click the best match of a template
//! - `{op: click, action: name}` — click a named action (looked up in `actions`)
//! - `{op: type, text: "..."}` — type text
//! - `{op: capture, region: name}` — save a screenshot into the transport's private tempdir
//!
//! Observe mode (set when the transport is built with `observe = true`, e.g. `kestreld play …
//! --observe on`): the MUTATING ops (`click`, `type`, and future navigation ops) are NOT
//! performed — each returns `{simulated: true, would: {op, route}}` so nothing touches the real
//! mouse/keyboard. This covers poker moves AND navigation. Read ops (`state`, `find`, `capture`)
//! are unchanged.

use std::collections::HashMap;

use image::{imageops, GrayImage};
use serde_json::{json, Value};

use super::card_vision::{CardConfig, CardRecognizer};
use super::connector::{CallError, ConnectorSpec, Transport, Vars};
use super::digit_vision::{DigitConfig, DigitReader};
use super::json_util::{get_int, value_str};

/// a named template image, loaded from disk and searched for on screen
struct TemplateInfo {
    region: Option<(u32, u32, u32, u32)>,
    match_mode: MatchMode,
    precision: f64,
    alias: String,
}

/// a named screen region
#[derive(Clone, Copy)]
struct RegionInfo {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

/// one configured lobby row for the `list` op: a static game label plus optional
/// number cells (buy-in / field) read by the number reader.
#[derive(Clone)]
struct LobbyRowCfg {
    name: String,
    buyin: Option<RegionInfo>,
    field: Option<RegionInfo>,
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

#[derive(Clone, Copy, PartialEq)]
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
    /// capture the whole screen as a grayscale frame (what the reader consumes).
    fn capture_gray(&mut self) -> Result<GrayImage, String>;
    /// save a debug capture to the backend's own private temp dir; returns the saved path.
    fn save_debug_capture(&mut self) -> Result<String, String>;
    /// move the pointer to (x, y) and click `button` there.
    fn click_at(&mut self, x: u32, y: u32, button: MouseButton) -> Result<(), String>;
    /// type `text` at the current focus.
    fn type_text(&mut self, text: &str) -> Result<(), String>;
    /// scroll `amount` notches in `dir`.
    fn scroll(&mut self, dir: ScrollDir, amount: u32) -> Result<(), String>;
    /// prepare a stored template for later [`find_template`](GuiBackend::find_template). Backends
    /// with no live-screen matcher (VNC) return an error so a template spec is rejected, not
    /// silently ignored.
    fn prepare_template(
        &mut self,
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
}

// The transport is only ever used from a single session thread, so the non-`Send` RustAutoGui
// handle inside is safe to move across the (single) session boundary.
unsafe impl Send for RustAutoGuiBackend {}

impl RustAutoGuiBackend {
    fn new() -> Result<RustAutoGuiBackend, String> {
        let gui = rustautogui::RustAutoGui::new(false)
            .map_err(|e| format!("cannot initialise rustautogui: {e}"))?;
        let capture_dir = tempfile::Builder::new()
            .prefix("kestrel-desktop-")
            .tempdir()
            .map_err(|e| format!("cannot create capture dir: {e}"))?;
        Ok(RustAutoGuiBackend { gui, capture_dir })
    }
}

impl GuiBackend for RustAutoGuiBackend {
    fn capture_gray(&mut self) -> Result<GrayImage, String> {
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
        Ok(img.to_luma8())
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
            .move_mouse_to_pos(x, y, 0.5)
            .map_err(|e| format!("cannot move mouse: {e}"))?;
        match button {
            MouseButton::Left => self.gui.left_click(),
            MouseButton::Right => self.gui.right_click(),
            MouseButton::Middle => self.gui.middle_click(),
        }
        .map_err(|e| format!("cannot click: {e}"))
    }

    fn type_text(&mut self, text: &str) -> Result<(), String> {
        self.gui
            .keyboard_input(text)
            .map_err(|e| format!("cannot type: {e}"))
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
        file: &str,
        region: Option<(u32, u32, u32, u32)>,
        mode: MatchMode,
    ) -> Result<(), String> {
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

/// the desktop transport: screen capture, template matching, mouse and keyboard
pub struct DesktopTransport {
    backend: Box<dyn GuiBackend>,
    templates: HashMap<String, TemplateInfo>,
    actions: HashMap<String, ActionInfo>,
    /// the gui-free frame reader: regions + card/number recognition + semantic shaping
    reader: StateReader,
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
    number_reader: Option<DigitReader>,
    number_slots: Vec<(String, RegionInfo)>,
    /// per-seat number slots assembled into the `players` array (empty ⇒ no `players` key)
    seats: Vec<SeatCfg>,
    /// card slots emitted as the `hole` code array (empty ⇒ no `hole` key)
    hole_slots: Vec<String>,
    /// card slots emitted as the `board` code array (empty ⇒ no `board` key)
    board_slots: Vec<String>,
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
        let tr = super::json_util::at(&spec.raw, "transport")?;
        let tr = tr
            .as_object()
            .ok_or_else(|| format!("{}: desktop transport must be an object", spec.name))?;

        // choose the backend: `type: vnc` captures/injects over RFB from outside the guest
        // (ScreenShield-immune); anything else is the default in-guest rustautogui backend.
        let mut backend: Box<dyn GuiBackend> =
            match tr.get("type").and_then(Value::as_str).unwrap_or("desktop") {
                "vnc" => {
                    let host = tr
                        .get("host")
                        .and_then(Value::as_str)
                        .ok_or_else(|| format!("{}: vnc transport needs a host", spec.name))?;
                    let port = tr
                        .get("port")
                        .and_then(Value::as_i64)
                        .ok_or_else(|| format!("{}: vnc transport needs a port", spec.name))?;
                    if !(1..=65535).contains(&port) {
                        return Err(format!("{}: vnc port {port} out of range", spec.name));
                    }
                    let password = tr.get("password").and_then(Value::as_str);
                    Box::new(
                        super::vnc::VncBackend::connect(host, port as u16, password)
                            .map_err(|e| format!("{}: {e}", spec.name))?,
                    )
                }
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
                    .prepare_template(&file, info.region, info.match_mode)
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

        Ok(DesktopTransport {
            backend,
            templates,
            actions,
            reader,
            button_puck,
            seat_anchors,
            button_max_dist,
            mode,
            lobby_rows,
        })
    }

    /// capture the whole screen and return it as a grayscale frame (delegated to the backend).
    fn capture_gray(&mut self) -> Result<GrayImage, String> {
        self.backend.capture_gray()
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
        // frame-driven part (regions + cards + numbers + shaping) via the gui-free reader; one
        // capture serves it. A spec with no card/number slots needs no frame (templates only).
        let mut doc = if self.reader.needs_frame() {
            let frame = self.capture_gray()?;
            self.reader.read_from(&frame)
        } else {
            let mut d = json!({});
            self.reader.read_regions_into(&mut d);
            d
        };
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
        Ok(doc)
    }

    /// read the configured lobby rows for the selection scan. Returns
    /// `{rows:[{name, buyin, field}]}`; a cell reads `null` when the slot is unconfigured, out of
    /// frame, or an unreliable number (money-safe — a wrong number is never emitted). Rows come
    /// from the transport's optional `lobby.rows`.
    /// Capture one screen frame (gray). Public for the capture harness, which saves the frame
    /// and reads it through [`DesktopTransport::reader`] so the saved PNG and the read doc match.
    pub fn capture_frame(&mut self) -> Result<GrayImage, String> {
        self.capture_gray()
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
        let frame = self.capture_gray()?;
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
}

impl Transport for DesktopTransport {
    fn call(&mut self, route: &Value, _vars: &Vars) -> Result<Value, CallError> {
        let op = value_str(route, "op", "state")?;
        // restricted modes never perform a disallowed op; report what it would have done instead.
        if !allowed(op_tier(&op), self.mode) {
            return Ok(simulated_response(&op, route));
        }
        match op.as_str() {
            "state" => self.read_state().map_err(CallError::Other),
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
        if let Some(cards) = tr.get("cards").and_then(Value::as_object) {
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
            let rec = CardRecognizer::load(
                std::path::Path::new(ranks_dir),
                std::path::Path::new(suits_dir),
                cfg,
            )
            .map_err(|e| format!("{name}: {e}"))?;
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

        // optional number recognition: a digit template dir + named number slots (stacks/pot/bets)
        let mut number_reader = None;
        let mut number_slots = Vec::new();
        if let Some(nums) = tr.get("numbers").and_then(Value::as_object) {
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
            if let Some(slots) = nums.get("slots").and_then(Value::as_object) {
                for (sname, r) in slots.iter() {
                    let a = r.as_array().ok_or_else(|| {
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
                    ));
                }
                number_slots.sort_by(|a, b| a.0.cmp(&b.0));
            }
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
                seats.push(SeatCfg {
                    id,
                    stack_slot,
                    bet_slot,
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

        Ok(StateReader {
            regions,
            card_recognizer,
            card_slots,
            number_reader,
            number_slots,
            seats,
            hole_slots,
            board_slots,
        })
    }

    /// true when a captured frame is needed (there are card or number slots to read).
    fn needs_frame(&self) -> bool {
        (self.card_recognizer.is_some() && !self.card_slots.is_empty())
            || (self.number_reader.is_some() && !self.number_slots.is_empty())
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

    /// turn a captured frame into the state doc: regions + recognised cards/numbers in the
    /// configured slots + the shaped `players`/`hole`/`board`. A slot outside the frame reads
    /// `{error}` and a number that reads unreliably stays `null` — a wrong value is never
    /// emitted. Gui-free, so the offline accuracy gate calls it on a frame loaded from disk.
    pub fn read_from(&self, frame: &GrayImage) -> Value {
        let mut doc = json!({});
        self.read_regions_into(&mut doc);
        if let Some(rec) = self.card_recognizer.as_ref() {
            for (name, slot) in &self.card_slots {
                if slot.x + slot.w > frame.width() || slot.y + slot.h > frame.height() {
                    doc["cards"][name] = json!({"error": "slot out of frame bounds"});
                    continue;
                }
                let crop = imageops::crop_imm(frame, slot.x, slot.y, slot.w, slot.h).to_image();
                let card = rec.recognize(&crop);
                doc["cards"][name] = json!({
                    "rank": card.rank,
                    "suit": card.suit,
                    "code": card.code(),
                    "rank_confidence": card.rank_confidence,
                    "suit_confidence": card.suit_confidence,
                });
            }
        }
        if let Some(reader) = self.number_reader.as_ref() {
            for (name, slot) in &self.number_slots {
                if slot.x + slot.w > frame.width() || slot.y + slot.h > frame.height() {
                    doc["numbers"][name] = json!({"error": "slot out of frame bounds"});
                    continue;
                }
                let crop = imageops::crop_imm(frame, slot.x, slot.y, slot.w, slot.h).to_image();
                let r = reader.read(&crop);
                doc["numbers"][name] = json!({
                    "value": r.value,
                    "text": r.text,
                    "reliable": r.reliable,
                });
            }
        }
        // semantic shaping: each key is omitted when its config is empty (keeps non-poker specs
        // unchanged), so a key is present only when the spec asked for it.
        let null = Value::Null;
        if !self.seats.is_empty() {
            let players = shape_players(doc.get("numbers").unwrap_or(&null), &self.seats);
            doc["players"] = players;
        }
        if !self.hole_slots.is_empty() {
            let hole = shape_card_group(doc.get("cards").unwrap_or(&null), &self.hole_slots);
            doc["hole"] = hole;
        }
        if !self.board_slots.is_empty() {
            let board = shape_card_group(doc.get("cards").unwrap_or(&null), &self.board_slots);
            doc["board"] = board;
        }
        doc
    }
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
        .filter_map(|slot| {
            let c = cards.get(slot)?;
            let rank_ok = c.get("rank").is_some_and(|v| !v.is_null());
            let suit_ok = c.get("suit").is_some_and(|v| !v.is_null());
            if rank_ok && suit_ok {
                c.get("code").filter(|v| v.is_string()).cloned()
            } else {
                None
            }
        })
        .collect();
    Value::Array(arr)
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

#[cfg(test)]
mod shape_tests {
    use super::*;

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
            },
            SeatCfg {
                id: "2".into(),
                stack_slot: "p2_stack".into(),
                bet_slot: None,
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
    fn read_from_adds_shaped_keys_without_recognizers() {
        // a gui-free reader built headless: seats + hole group configured, no recognizers.
        let reader = StateReader {
            regions: HashMap::new(),
            card_recognizer: None,
            card_slots: vec![],
            number_reader: None,
            number_slots: vec![],
            seats: vec![
                SeatCfg {
                    id: "1".into(),
                    stack_slot: "p1_stack".into(),
                    bet_slot: None,
                },
                SeatCfg {
                    id: "2".into(),
                    stack_slot: "p2_stack".into(),
                    bet_slot: None,
                },
            ],
            hole_slots: vec!["hole1".into(), "hole2".into()],
            board_slots: vec![],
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
    }
}
