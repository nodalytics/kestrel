//! Zero-wrong acceptance gate for the neural card reader.
//!
//! Reads saved frames with the neural engine and with the template engine, and grades the neural
//! HERO cards of the frames whose file name states them. Board cards and every other frame have no
//! ground truth: they are printed as UNGRADED and never counted. Exits 1 on any wrong read or on any
//! stated hero card left unread, and 2 when the gate cannot run (so a missing graded frame cannot
//! pass it).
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

/// Hero cards by slot, as stated by the frame's file name; `None` is "no card there".
const LABELLED: [(&str, [Option<&str>; 2]); 3] = [
    ("live_3h_Jh7d_herobtn.png", [Some("Jh"), Some("7d")]),
    ("heroturn_3c9c_headsup.png", [Some("3c"), Some("9c")]),
    // the hero sat out: any hole card read here is made up
    ("live_3h_sitout_1530.png", [None, None]),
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

/// The bounding box `[x, y, w, h]` of the named card slots of the spec.
fn band(tr: &Map<String, Value>, slots: &[String]) -> [i32; 4] {
    let rects: Vec<[i64; 4]> = slots
        .iter()
        .map(|slot| {
            let rect = &tr["cards"]["slots"][slot.as_str()];
            std::array::from_fn(|i| {
                rect[i]
                    .as_i64()
                    .unwrap_or_else(|| fail(format!("slot {slot}: bad rect")))
            })
        })
        .collect();
    let edge = |f: fn(&[i64; 4]) -> i64| rects.iter().map(f);
    let x0 = edge(|r| r[0]).min().unwrap_or(0);
    let y0 = edge(|r| r[1]).min().unwrap_or(0);
    let x1 = edge(|r| r[0] + r[2]).max().unwrap_or(0);
    let y1 = edge(|r| r[1] + r[3]).max().unwrap_or(0);
    [x0, y0, x1 - x0, y1 - y0].map(|v| v as i32)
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
        hole_band: band(&tr, &hole_slots),
        board_band: band(&tr, &board_slots),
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
    for (name, _) in LABELLED {
        if !dir.join(name).is_file() {
            fail(format!("graded frame {name} is not in {}", dir.display()));
        }
    }

    let (mut wrong, mut abstained, mut correct, mut empty_ok) = (0, 0, 0, 0);
    for png in &pngs {
        let name = png.file_name().unwrap_or_default().to_string_lossy();
        let frame = image::open(png)
            .unwrap_or_else(|e| fail(format!("{name}: {e}")))
            .to_rgb8();
        let doc = neural.read_from_rgb(&frame);
        let base = template.read_from_rgb(&frame);
        let dets = detector.detect(&frame, DETECT_FLOOR);
        let detector_only = assign(&dets, &bands, CONF_ACCEPT).read;
        let truth = LABELLED.iter().find(|(n, _)| *n == name).map(|(_, t)| *t);

        println!(
            "\n== {name} ({}x{}) {}",
            frame.width(),
            frame.height(),
            if truth.is_some() {
                "hole GRADED, board UNGRADED"
            } else {
                "UNGRADED"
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
            let want = truth.and_then(|t| t.get(i).copied());
            let verdict = match want {
                None => "UNGRADED",
                Some(want) => match (got, want) {
                    (Some(g), Some(w)) if g == w => {
                        correct += 1;
                        "correct"
                    }
                    (Some(_), _) => {
                        wrong += 1;
                        "WRONG"
                    }
                    (None, Some(_)) => {
                        abstained += 1;
                        "abstained"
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
        "\n--- {} frames; graded hole cards: WRONG={wrong} ABSTAINED={abstained} CORRECT={correct} \
         (plus {empty_ok} correctly empty slots) ---",
        pngs.len()
    );
    if wrong > 0 {
        eprintln!("GATE FAILED: {wrong} wrong read(s)");
        exit(1);
    }
    // abstaining is never wrong, so a detector that reads nothing must fail here
    let expected = LABELLED.iter().flat_map(|(_, t)| t).flatten().count();
    if correct < expected {
        eprintln!("GATE FAILED: only {correct} of {expected} known hero cards read");
        exit(1);
    }
    println!("GATE PASSED (zero wrong, all {expected} known hero cards read)");
}
