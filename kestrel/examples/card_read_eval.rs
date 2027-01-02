//! Acceptance gate for the neural card reader under the rank gate.
//!
//! Reads saved frames with the neural engine and with the template engine, and grades the neural
//! read of the hero cards and boards stated in [`LABELLED`]; everything else is printed as UNGRADED.
//! It fails (exit 1) on
//!   - any wrong card, or a card read where there is none;
//!   - a stated card left unread that is not listed as expected to be (the floor: a reader that
//!     reads nothing does not pass);
//!   - a hero card the detector itself no longer finds, whatever the rank gate then makes of it.
//!
//! It exits 2 when it cannot run, so a missing graded frame cannot pass it.
//!
//! Run from the repository root (the spec's template paths are relative to it):
//!   ORT_DYLIB_PATH=.. cargo run --release -p kestrel-poker --features neural-reader \
//!     --example card_read_eval -- <model.onnx> <frames-dir> [spec.yaml]
//!
//! Frames hold other players' data and the model is not ours to ship: commit neither.

use std::path::Path;
use std::process::exit;

use kestrel::connectors::card_assign::{assign, BandCfg};
use kestrel::connectors::card_detect::{CardDetector, Device};
use kestrel::connectors::desktop::StateReader;
use kestrel::connectors::yaml::from_yaml;
use serde_json::{json, Map, Value};

const DEFAULT_SPEC: &str = "connectors/acr-desktop/spin3max-vnc.yaml";
/// The reader's own detect floor and accept threshold, for the detector-only column.
const DETECT_FLOOR: f32 = 0.25;
const CONF_ACCEPT: f32 = 0.5;

/// What a frame is known to show. A group that is `None` is not graded; in a graded group a `None`
/// slot has no card.
struct Frame {
    name: &'static str,
    hole: Option<[Option<&'static str>; 2]>,
    board: Option<[Option<&'static str>; 5]>,
    /// stated cards the rank gate leaves unread today
    unread: &'static [&'static str],
}

const LABELLED: [Frame; 6] = [
    // the template reads neither hero rank well enough to confirm, and the 7d sits on the edge of
    // the hole columns, which leaves both slots unread by the detector's own placing
    Frame {
        name: "live_3h_Jh7d_herobtn.png",
        hole: Some([Some("Jh"), Some("7d")]),
        board: None,
        unread: &["hole1", "hole2"],
    },
    Frame {
        name: "heroturn_3c9c_headsup.png",
        hole: Some([Some("3c"), Some("9c")]),
        board: None,
        unread: &[],
    },
    // the hero sat out: any hole card read here is made up
    Frame {
        name: "live_3h_sitout_1530.png",
        hole: Some([None, None]),
        board: None,
        unread: &[],
    },
    // the detector reads the Qh as 8h, and the template reads no rank off the Jc
    Frame {
        name: "board_Qh3h6d10dJc.png",
        hole: None,
        board: Some([Some("Qh"), Some("3h"), Some("6d"), Some("10d"), Some("Jc")]),
        unread: &["board1", "board5"],
    },
    // the detector reads the 3c as 8c
    Frame {
        name: "board_7c7sQc3c6d.png",
        hole: None,
        board: Some([Some("7c"), Some("7s"), Some("Qc"), Some("3c"), Some("6d")]),
        unread: &["board4"],
    },
    // the 8c is still being dealt, and the detector reads it as 10c
    Frame {
        name: "board_10s2h7c8c_dealing.png",
        hole: None,
        board: Some([Some("10s"), Some("2h"), Some("7c"), Some("8c"), None]),
        unread: &["board4"],
    },
];

fn fail(msg: String) -> ! {
    eprintln!("{msg}");
    exit(2);
}

fn slot_names(tr: &Map<String, Value>, group: &str) -> Vec<String> {
    let names = tr.get(group).and_then(Value::as_array);
    names
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}

/// `cards.<key>` of the spec, else the band calibrated for the spin3max table. A box around the card
/// slots is too tight for this: the leftmost card sits too near its edge to be placed.
fn band(tr: &Map<String, Value>, key: &str, spin3max: [i32; 4]) -> [i32; 4] {
    let Some(rect) = tr["cards"].get(key) else {
        return spin3max;
    };
    std::array::from_fn(|i| {
        rect[i]
            .as_i64()
            .unwrap_or_else(|| fail(format!("cards.{key}: bad rect"))) as i32
    })
}

/// The code a read doc holds for a slot, if it emitted a card there.
fn code<'a>(doc: &'a Value, slot: &str) -> Option<&'a str> {
    doc["cards"][slot]["code"].as_str()
}

/// What a read doc holds for a slot: the card, or for a rejected one whichever half was read
/// (`?` for the other) with the rank / suit scores, to show how far off it was.
fn shown(doc: &Value, slot: &str) -> String {
    if let Some(code) = code(doc, slot) {
        return code.to_string();
    }
    let card = &doc["cards"][slot];
    let score = |key: &str| card[key].as_f64().unwrap_or(0.0);
    format!(
        "-({}|{} {:.2}/{:.2})",
        card["rank"].as_str().unwrap_or("?"),
        card["suit"].as_str().unwrap_or("?"),
        score("rank_confidence"),
        score("suit_confidence"),
    )
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if !(3..=4).contains(&args.len()) {
        fail("usage: card_read_eval <model.onnx> <frames-dir> [spec.yaml]".into());
    }
    let (model, dir) = (&args[1], Path::new(&args[2]));
    let spec = args.get(3).map_or(DEFAULT_SPEC, String::as_str);
    let text = std::fs::read_to_string(spec).unwrap_or_else(|e| fail(format!("{spec}: {e}")));
    let raw = from_yaml(&text).unwrap_or_else(|e| fail(format!("{spec}: {e}")));
    let mut tr = raw["transport"]
        .as_object()
        .cloned()
        .unwrap_or_else(|| fail(format!("{spec}: no transport object")));

    let (hole_slots, board_slots) = (slot_names(&tr, "hole"), slot_names(&tr, "board"));
    if hole_slots.len() != 2 || board_slots.len() != 5 {
        fail(format!("{spec}: expected 2 hole and 5 board slots"));
    }
    let bands = BandCfg {
        hole_band: band(&tr, "hole_band", [594, 548, 134, 72]),
        board_band: band(&tr, "board_band", [428, 312, 425, 120]),
        hole_slots: hole_slots.clone(),
        board_slots: board_slots.clone(),
    };
    println!(
        "spec {spec}: hole_band {:?} board_band {:?}",
        bands.hole_band, bands.board_band
    );

    let reader = |tr: &Map<String, Value>| {
        StateReader::from_transport(tr, "card_read_eval").unwrap_or_else(|e| fail(e))
    };
    let template = reader(&tr);
    let cards = tr["cards"]
        .as_object_mut()
        .unwrap_or_else(|| fail(format!("{spec}: no cards section")));
    cards.insert("engine".into(), json!("neural"));
    // the gate grades this mode, whatever the spec says
    cards.insert("corroboration".into(), json!("rank_gate"));
    cards.insert("model".into(), json!(model));
    cards.insert("hole_band".into(), json!(bands.hole_band));
    cards.insert("board_band".into(), json!(bands.board_band));
    let neural = reader(&tr);
    let detector = CardDetector::load(Path::new(model), Device::Cpu).unwrap_or_else(|e| fail(e));

    let mut pngs: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| fail(format!("frames: {e}")))
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "png"))
        .collect();
    pngs.sort();
    for Frame { name, .. } in &LABELLED {
        if !dir.join(name).is_file() {
            fail(format!("graded frame {name} is not in {}", dir.display()));
        }
    }

    let (mut wrong, mut abstained, mut correct, mut empty_ok) = (0, 0, 0, 0);
    let mut failures = Vec::new();
    for png in &pngs {
        let name = png.file_name().unwrap_or_default().to_string_lossy();
        let frame = image::open(png)
            .unwrap_or_else(|e| fail(format!("{name}: {e}")))
            .to_rgb8();
        let doc = neural.read_from_rgb(&frame);
        let base = template.read_from_rgb(&frame);
        let dets = detector.detect(&frame, DETECT_FLOOR);
        let detector_only = assign(&dets, &bands, CONF_ACCEPT).read;
        let truth = LABELLED.iter().find(|f| f.name == name);

        println!(
            "\n== {name} ({}x{}) {}",
            frame.width(),
            frame.height(),
            match truth {
                Some(Frame { board: None, .. }) => "hole GRADED, board UNGRADED",
                Some(Frame { hole: None, .. }) => "board GRADED, hole UNGRADED",
                Some(_) => "GRADED",
                None => "UNGRADED",
            }
        );
        for d in &dets {
            println!(
                "   detection {:>3} conf {:.3} box [{:.1}, {:.1}, {:.1}, {:.1}]",
                d.label, d.conf, d.bbox[0], d.bbox[1], d.bbox[2], d.bbox[3]
            );
        }
        println!(
            "   {:<7} {:<7} {:<9} {:<9} {:<26} verdict",
            "slot", "truth", "neural", "detector", "template"
        );
        for (i, slot) in hole_slots.iter().chain(&board_slots).enumerate() {
            let got = code(&doc, slot);
            let alone = detector_only
                .iter()
                .find(|(s, _)| s == slot)
                .and_then(|(_, card)| card.code());
            let want = truth.and_then(|f| match i.checked_sub(hole_slots.len()) {
                None => f.hole.map(|h| h[i]),
                Some(j) => f.board.map(|b| b[j]),
            });
            let verdict = match want {
                None => "UNGRADED",
                Some(want) => match (got, want) {
                    (Some(g), Some(w)) if g == w => {
                        correct += 1;
                        "correct"
                    }
                    (Some(g), _) => {
                        wrong += 1;
                        failures.push(format!("{name} {slot}: WRONG read {g}"));
                        "WRONG"
                    }
                    (None, Some(w)) => {
                        abstained += 1;
                        if truth.is_some_and(|f| f.unread.contains(&slot.as_str())) {
                            "abstained (expected)"
                        } else {
                            failures.push(format!("{name} {slot}: {w} left unread"));
                            "UNREAD"
                        }
                    }
                    (None, None) => {
                        empty_ok += 1;
                        "correct (empty)"
                    }
                },
            };
            println!(
                "   {slot:<7} {:<7} {:<9} {:<9} {:<26} {verdict}",
                want.map_or("?", |w| w.unwrap_or("none")),
                got.unwrap_or("-"),
                alone.as_deref().unwrap_or("-"),
                shown(&base, slot),
            );
        }
        // the detector on its own, before any placing or corroboration: every stated hero card
        let [hx, hy, hw, hh] = bands.hole_band.map(|v| v as f32);
        for want in truth.and_then(|f| f.hole).into_iter().flatten().flatten() {
            let found = dets.iter().any(|d| {
                let (x, y) = ((d.bbox[0] + d.bbox[2]) / 2.0, (d.bbox[1] + d.bbox[3]) / 2.0);
                d.label.eq_ignore_ascii_case(want)
                    && d.conf >= CONF_ACCEPT
                    && (hx..hx + hw).contains(&x)
                    && (hy..hy + hh).contains(&y)
            });
            if !found {
                failures.push(format!(
                    "{name}: the detector does not find the hero's {want}"
                ));
            }
        }
        println!(
            "   emitted neural   hole {} board {}",
            doc["hole"], doc["board"]
        );
        println!(
            "   emitted template hole {} board {}",
            base["hole"], base["board"]
        );
    }

    println!(
        "\n--- {} frames; graded cards: WRONG={wrong} ABSTAINED={abstained} CORRECT={correct} \
         (plus {empty_ok} correctly empty slots) ---",
        pngs.len()
    );
    if !failures.is_empty() {
        for failure in &failures {
            eprintln!("GATE FAILED: {failure}");
        }
        exit(1);
    }
    println!("GATE PASSED (zero wrong, every card not expected unread was read)");
}
