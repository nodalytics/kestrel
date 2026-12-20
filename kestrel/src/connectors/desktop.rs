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
//! - `{op: capture, region: name}` — save a screenshot to /tmp/glance_capture.png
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
enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy, PartialEq)]
#[allow(clippy::upper_case_acronyms)]
enum MatchMode {
    Segmented,
    FFT,
}

/// Wrapper that makes rustautogui's RustAutoGui `Send`. The transport is only ever
/// used from a single session thread, so this is safe.
struct SendGui(rustautogui::RustAutoGui);

unsafe impl Send for SendGui {}

/// the desktop transport: screen capture, template matching, mouse and keyboard
pub struct DesktopTransport {
    gui: SendGui,
    templates: HashMap<String, TemplateInfo>,
    regions: HashMap<String, RegionInfo>,
    actions: HashMap<String, ActionInfo>,
    /// optional card recognizer (rank + suit) and the named card slots it reads
    card_recognizer: Option<CardRecognizer>,
    card_slots: Vec<(String, RegionInfo)>,
    /// optional number reader (digits + `$`) and the named number slots it reads (stacks/pot/bets)
    number_reader: Option<DigitReader>,
    number_slots: Vec<(String, RegionInfo)>,
    /// observe-only / paper-trading: when true, mutating ops (click/type/…) are NOT performed —
    /// they return a `{simulated:true, would:…}` marker so nothing touches the real desktop.
    observe: bool,
    /// private, owner-only directory for transient screen captures (0700, auto-removed)
    capture_dir: tempfile::TempDir,
}

/// ops that change the desktop (move the mouse, press keys). In observe mode these are suppressed.
/// FAIL-CLOSED: only the known READ ops (`state`, `find`, `capture`) are exempt; everything else —
/// `click`, `type`, and any op added later (scroll, drag, key combos) — counts as mutating and is
/// suppressed in observe mode by default, so a new op can never silently execute.
fn is_mutating_op(op: &str) -> bool {
    !matches!(op, "state" | "find" | "capture")
}

/// the result a suppressed op returns in observe mode: a marker plus what it would have done.
fn simulated_response(op: &str, route: &Value) -> Value {
    json!({"simulated": true, "would": {"op": op, "route": route.clone()}})
}

impl DesktopTransport {
    pub fn new(spec: &ConnectorSpec, observe: bool) -> Result<DesktopTransport, String> {
        let tr = super::json_util::at(&spec.raw, "transport")?;
        let tr = tr
            .as_object()
            .ok_or_else(|| format!("{}: desktop transport must be an object", spec.name))?;

        let mut raw_gui = rustautogui::RustAutoGui::new(false)
            .map_err(|e| format!("{}: cannot initialise rustautogui: {e}", spec.name))?;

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
                let mm = match info.match_mode {
                    MatchMode::Segmented => rustautogui::MatchMode::Segmented,
                    MatchMode::FFT => rustautogui::MatchMode::FFT,
                };
                let region_opt = info.region;
                raw_gui
                    .prepare_template_from_file(&file, region_opt, mm)
                    .map_err(|e| {
                        format!(
                            "{}: cannot load template {name} from {file}: {e}",
                            spec.name
                        )
                    })?;
                templates.insert(name, info);
            }
        }

        let mut regions = HashMap::new();
        if let Some(regs) = tr.get("regions").and_then(Value::as_object) {
            for (name, r) in regs.iter() {
                let name = name.clone();
                let a = r
                    .as_array()
                    .ok_or_else(|| format!("{}: region {name} must be [x, y, w, h]", spec.name))?;
                if a.len() != 4 {
                    return Err(format!("{}: region {name} must have 4 values", spec.name));
                }
                regions.insert(
                    name,
                    RegionInfo {
                        x: get_int(&a[0])? as u32,
                        y: get_int(&a[1])? as u32,
                        w: get_int(&a[2])? as u32,
                        h: get_int(&a[3])? as u32,
                    },
                );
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

        // optional card recognition: template dirs + named card slots on screen
        let mut card_recognizer = None;
        let mut card_slots = Vec::new();
        if let Some(cards) = tr.get("cards").and_then(Value::as_object) {
            let ranks_dir = cards
                .get("ranks_dir")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{}: cards.ranks_dir missing", spec.name))?;
            let suits_dir = cards
                .get("suits_dir")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{}: cards.suits_dir missing", spec.name))?;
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
            .map_err(|e| format!("{}: {e}", spec.name))?;
            card_recognizer = Some(rec);

            if let Some(slots) = cards.get("slots").and_then(Value::as_object) {
                for (name, r) in slots.iter() {
                    let a = r.as_array().ok_or_else(|| {
                        format!("{}: card slot {name} must be [x, y, w, h]", spec.name)
                    })?;
                    if a.len() != 4 {
                        return Err(format!(
                            "{}: card slot {name} must have 4 values",
                            spec.name
                        ));
                    }
                    card_slots.push((
                        name.clone(),
                        RegionInfo {
                            x: get_int(&a[0])? as u32,
                            y: get_int(&a[1])? as u32,
                            w: get_int(&a[2])? as u32,
                            h: get_int(&a[3])? as u32,
                        },
                    ));
                }
                // deterministic output order (HashMap/object iteration is unordered)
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
                .ok_or_else(|| format!("{}: numbers.digits_dir missing", spec.name))?;
            let mut cfg = DigitConfig::default();
            if let Some(v) = nums.get("threshold").and_then(Value::as_f64) {
                cfg.threshold = v;
            }
            if let Some(v) = nums.get("margin").and_then(Value::as_f64) {
                cfg.margin = v;
            }
            let reader = DigitReader::load(std::path::Path::new(digits_dir), cfg)
                .map_err(|e| format!("{}: {e}", spec.name))?;
            number_reader = Some(reader);

            if let Some(slots) = nums.get("slots").and_then(Value::as_object) {
                for (name, r) in slots.iter() {
                    let a = r.as_array().ok_or_else(|| {
                        format!("{}: number slot {name} must be [x, y, w, h]", spec.name)
                    })?;
                    if a.len() != 4 {
                        return Err(format!(
                            "{}: number slot {name} must have 4 values",
                            spec.name
                        ));
                    }
                    number_slots.push((
                        name.clone(),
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

        // private owner-only (0700) dir for transient captures; removed when the transport drops
        let capture_dir = tempfile::Builder::new()
            .prefix("kestrel-desktop-")
            .tempdir()
            .map_err(|e| format!("{}: cannot create capture dir: {e}", spec.name))?;

        Ok(DesktopTransport {
            gui: SendGui(raw_gui),
            templates,
            regions,
            actions,
            card_recognizer,
            card_slots,
            number_reader,
            number_slots,
            observe,
            capture_dir,
        })
    }

    /// capture the whole screen and return it as a grayscale frame. The screenshot (which can
    /// hold sensitive table/account content) is written into a private owner-only temp dir under
    /// a non-predictable path and deleted immediately after it is read.
    fn capture_gray(&mut self) -> Result<GrayImage, String> {
        let path = self.capture_dir.path().join("capture.png");
        let path_str = path.to_string_lossy().to_string();
        self.gui
            .0
            .save_screenshot(&path_str)
            .map_err(|e| format!("screen capture failed: {e}"))?;
        let img = image::open(&path)
            .map_err(|e| format!("cannot load capture {}: {e}", path.display()))?;
        let _ = std::fs::remove_file(&path); // best-effort: don't leave the frame on disk
        Ok(img.to_luma8())
    }

    /// find a stored template on screen, return the best match location
    fn find_template(&mut self, name: &str) -> Result<Option<(u32, u32, f32)>, String> {
        let info = self
            .templates
            .get(name)
            .ok_or_else(|| format!("no template {name}"))?;
        let alias = &info.alias;
        let found = self
            .gui
            .0
            .find_stored_image_on_screen(info.precision as f32, alias)
            .map_err(|e| format!("template search for {name} failed: {e}"))?;
        Ok(found.and_then(|locs| locs.into_iter().next()))
    }

    /// click at the best match of a template
    fn click_template(&mut self, name: &str, button: MouseButton) -> Result<(), String> {
        let (x, y, _) = self
            .find_template(name)?
            .ok_or_else(|| format!("template {name} not found on screen"))?;
        self.gui
            .0
            .move_mouse_to_pos(x, y, 0.5)
            .map_err(|e| format!("cannot move mouse: {e}"))?;
        match button {
            MouseButton::Left => self
                .gui
                .0
                .left_click()
                .map_err(|e| format!("cannot click: {e}"))?,
            MouseButton::Right => self
                .gui
                .0
                .right_click()
                .map_err(|e| format!("cannot click: {e}"))?,
            MouseButton::Middle => self
                .gui
                .0
                .middle_click()
                .map_err(|e| format!("cannot click: {e}"))?,
        }
        Ok(())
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
            ActionInfo::Type { text } => self
                .gui
                .0
                .keyboard_input(&text)
                .map_err(|e| format!("cannot type: {e}")),
        }
    }

    /// read all configured regions and templates, build a JSON document for the session
    fn read_state(&mut self) -> Result<Value, String> {
        let mut doc = json!({});
        for (name, region) in &self.regions {
            doc["regions"][name] = json!({
                "x": region.x,
                "y": region.y,
                "w": region.w,
                "h": region.h,
            });
        }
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
        // recognise cards and numbers in the configured slots, if a recognizer/reader is loaded.
        // one screen capture serves both (capturing is the expensive part).
        let need_cards = self.card_recognizer.is_some() && !self.card_slots.is_empty();
        let need_numbers = self.number_reader.is_some() && !self.number_slots.is_empty();
        if need_cards || need_numbers {
            let frame = self.capture_gray()?;
            if let Some(rec) = self.card_recognizer.as_ref() {
                for (name, slot) in &self.card_slots {
                    // skip a slot that falls outside the captured frame
                    if slot.x + slot.w > frame.width() || slot.y + slot.h > frame.height() {
                        doc["cards"][name] = json!({"error": "slot out of frame bounds"});
                        continue;
                    }
                    let crop =
                        imageops::crop_imm(&frame, slot.x, slot.y, slot.w, slot.h).to_image();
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
                    let crop =
                        imageops::crop_imm(&frame, slot.x, slot.y, slot.w, slot.h).to_image();
                    let r = reader.read(&crop);
                    // `value` is null when the read is unreliable — a wrong number is never emitted.
                    doc["numbers"][name] = json!({
                        "value": r.value,
                        "text": r.text,
                        "reliable": r.reliable,
                    });
                }
            }
        }
        Ok(doc)
    }
}

impl Transport for DesktopTransport {
    fn call(&mut self, route: &Value, _vars: &Vars) -> Result<Value, CallError> {
        let op = value_str(route, "op", "state")?;
        // observe-only: never perform a mutating op; report what it would have done instead.
        if self.observe && is_mutating_op(&op) {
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
                self.gui
                    .0
                    .keyboard_input(text)
                    .map(|_| json!({"ok": true}))
                    .map_err(|e| CallError::Other(e.to_string()))
            }
            "capture" => {
                let region_name = route
                    .get("region")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CallError::Other("route.capture needs a region".into()))?;
                let _region = self
                    .regions
                    .get(region_name)
                    .ok_or_else(|| CallError::Other(format!("no region {region_name}")))?;
                self.gui
                    .0
                    .save_screenshot("/tmp/glance_capture.png")
                    .map(|_| {
                        json!({
                            "region": region_name,
                            "saved": "/tmp/glance_capture.png",
                        })
                    })
                    .map_err(|e| CallError::Other(format!("cannot capture screen: {e}")))
            }
            other => Err(CallError::Other(format!("unknown desktop op {other}"))),
        }
    }

    fn streaming(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod observe_tests {
    use super::*;

    #[test]
    fn is_mutating_op_classifies_ops() {
        assert!(is_mutating_op("click"));
        assert!(is_mutating_op("type"));
        assert!(!is_mutating_op("state"));
        assert!(!is_mutating_op("find"));
        assert!(!is_mutating_op("capture"));
        // fail-CLOSED: an unknown / future op (e.g. scroll, drag) must be treated as mutating,
        // so it is suppressed in observe mode by default rather than silently executed.
        assert!(is_mutating_op("scroll"));
        assert!(is_mutating_op("drag"));
    }

    #[test]
    fn simulated_response_marks_simulated() {
        let r = simulated_response("click", &json!({"action": "fold"}));
        assert_eq!(r["simulated"], json!(true));
        assert_eq!(r["would"]["op"], json!("click"));
        assert_eq!(r["would"]["route"]["action"], json!("fold"));
    }
}
