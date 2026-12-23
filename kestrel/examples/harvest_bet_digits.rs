//! Harvest WHITE-UPRIGHT per-seat bet-pill templates (the ACR spin bet chips) from labelled bet
//! regions, using the desktop connector's OWN white-isolation normalization
//! (`digit_vision::harvest_number_white_italic` — the segmenter is slant-agnostic, so it harvests
//! upright glyphs too), so the templates match what the `white_upright` reader produces at read time.
//! Two checks follow:
//!   * full-set self-read: read each bet back with the full harvested set — it MUST round-trip
//!     (reliable + correct), else the harvest/segmentation is broken.
//!   * leave-one-DIGIT-out: withhold every template for one present digit, then read each bet whose
//!     value contains that digit — the glyph MUST safe-reject (whole read null), never match a
//!     different present digit. This is the money-safety proxy for the digits with no template yet.
//!
//! Run:
//!   cargo run -p kestrel-poker --example harvest_bet_digits -- <frames-dir> <out-dir>
//!
//! Frames are read from <frames-dir> (NOT committed — they hold other players' account data).
//! Templates are written to <out-dir> (commit only the abstract glyphs).
//!
//! COVERAGE GAP: the only frame with visible bets (spin3max_myturn: 15/30/86) exposes digits
//! {0,1,3,5,6,8} — six of ten. 2,4,7,9 have NO bet template yet and need fresh captures with those
//! bet values (exactly like the incremental card-deck and pot-digit harvests). Until then a bet
//! containing a missing digit SAFE-REJECTS (reads null) rather than reading a wrong amount.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use image::{imageops, RgbImage};
use kestrel::connectors::digit_vision::{
    harvest_number_white_italic, DigitConfig, DigitReader, ItalicPrep,
};

/// a bet-pill slot rect `[x, y, w, h]`.
type Rect = (u32, u32, u32, u32);

// (frame, bet_tag, rect [x,y,w,h], value). The rects are spin3max.yaml's p{1,2,3}_bet slots.
const ENTRIES: &[(&str, &str, Rect, &str)] = &[
    (
        "spin3max_myturn_6dJd_3handed.png",
        "p1",
        (602, 491, 38, 19),
        "15",
    ),
    (
        "spin3max_myturn_6dJd_3handed.png",
        "p2",
        (395, 269, 36, 19),
        "30",
    ),
    (
        "spin3max_myturn_6dJd_3handed.png",
        "p3",
        (843, 269, 38, 19),
        "86",
    ),
];

fn load_bet(frames_dir: &Path, frame: &str, rect: Rect) -> Option<RgbImage> {
    let img = image::open(frames_dir.join(frame)).ok()?.to_rgb8();
    let (x, y, w, h) = rect;
    if x + w > img.width() || y + h > img.height() {
        return None;
    }
    Some(imageops::crop_imm(&img, x, y, w, h).to_image())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: harvest_bet_digits <frames-dir> <out-dir>");
        std::process::exit(2);
    }
    let frames_dir = Path::new(&args[1]);
    let out = Path::new(&args[2]);
    std::fs::create_dir_all(out).unwrap();
    let prep = ItalicPrep::default();
    let base = DigitConfig::default();
    // acceptance for the read-back checks; overridable (BET_THRESH/BET_MARGIN) to calibrate the
    // missing-digit safe-reject the same way harvest_pot_digits does.
    let cfg = DigitConfig {
        threshold: std::env::var("BET_THRESH")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(base.threshold),
        margin: std::env::var("BET_MARGIN")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(base.margin),
        ..base
    };
    println!(
        "acceptance: threshold={} margin={}",
        cfg.threshold, cfg.margin
    );

    // harvest every bet; keep each glyph tagged with its source bet for the leave-one-out checks.
    let mut tagged: Vec<(char, &str, image::GrayImage)> = Vec::new();
    let mut counts: BTreeMap<char, u32> = BTreeMap::new();
    for (frame, tag, rect, value) in ENTRIES {
        let Some(reg) = load_bet(frames_dir, frame, *rect) else {
            eprintln!("skip (missing/out-of-bounds): {tag}");
            continue;
        };
        let mut tmp: Vec<(char, image::GrayImage)> = Vec::new();
        harvest_number_white_italic(&reg, value, prep, &mut tmp);
        if tmp.is_empty() {
            eprintln!("harvest FAILED (segmentation): {tag} {value}");
            continue;
        }
        for (ch, g) in tmp {
            let i = counts.entry(ch).or_insert(0);
            g.save(out.join(format!("{ch}_bet_{tag}_{i}.png"))).unwrap();
            *i += 1;
            tagged.push((ch, tag, g));
        }
    }

    let cov: BTreeSet<char> = tagged.iter().map(|t| t.0).collect();
    println!("harvested {} glyphs -> {}", tagged.len(), out.display());
    println!("digit coverage ({}/10): {:?}", cov.len(), cov);
    let missing: Vec<char> = ('0'..='9').filter(|c| !cov.contains(c)).collect();
    println!("MISSING (need fresh captures, safe-reject until then): {missing:?}");

    // full-set self-read: each bet must round-trip reliably + correctly, else the harvest is broken.
    println!("\n=== full-set self-read ===");
    let full: Vec<(char, image::GrayImage)> = tagged.iter().map(|t| (t.0, t.2.clone())).collect();
    let reader = DigitReader::from_templates(full, cfg);
    let mut self_fail = 0;
    for (frame, tag, rect, value) in ENTRIES {
        let Some(reg) = load_bet(frames_dir, frame, *rect) else {
            continue;
        };
        let res = reader.read_white_italic(&reg, prep);
        let ok = res.reliable && res.text == *value;
        if !ok {
            self_fail += 1;
        }
        println!(
            "  {tag:>3} truth={value:>3} read={:>3} reliable={} [{}]",
            res.text,
            res.reliable,
            if ok { "OK" } else { "FAIL" }
        );
    }

    // leave-one-DIGIT-out: withhold all templates for one present digit, read every bet containing
    // it. The withheld glyph must SAFE-REJECT (null), never invent a different present digit.
    println!("\n=== leave-one-digit-out (missing-digit safe-reject proxy) ===");
    let mut lodo_wrong = 0;
    for &d in &cov {
        let templ: Vec<(char, image::GrayImage)> = tagged
            .iter()
            .filter(|t| t.0 != d)
            .map(|t| (t.0, t.2.clone()))
            .collect();
        let rd = DigitReader::from_templates(templ, cfg);
        for (frame, tag, rect, value) in ENTRIES {
            if !value.contains(d) {
                continue;
            }
            let Some(reg) = load_bet(frames_dir, frame, *rect) else {
                continue;
            };
            let res = rd.read_white_italic(&reg, prep);
            let invented = res.reliable && res.text != *value;
            if invented {
                lodo_wrong += 1;
            }
            println!(
                "  withhold '{d}'  {tag:>3} truth={value:>3} read={:>3} reliable={} -> {}",
                res.text,
                res.reliable,
                if invented {
                    "WRONG (invented a value!)"
                } else {
                    "safe-reject"
                }
            );
        }
    }
    println!("leave-one-digit-out WRONG (invented values): {lodo_wrong}");
    if self_fail > 0 {
        eprintln!("HARVEST FAILURE: a bet did not round-trip with the full template set");
        std::process::exit(1);
    }
    if lodo_wrong > 0 {
        eprintln!("MONEY-SAFETY FAILURE: a confident-but-incorrect bet read occurred");
        std::process::exit(1);
    }
}
