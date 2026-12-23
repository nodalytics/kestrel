//! Harvest WHITE-ITALIC pot-digit templates (the ACR spin "Total : N" pot) from labelled pot
//! regions, using the desktop connector's OWN white-italic normalization
//! (`digit_vision::harvest_number_white_italic`), so the templates match what the reader produces at
//! read time. Two money-safety checks follow:
//!   * leave-one-FRAME-out: read each frame's pot with templates from the OTHER frames only — a
//!     confident-but-wrong read is a money-safety failure (reported; rejects are safe).
//!   * leave-one-DIGIT-out: withhold every template for one present digit, then read each frame whose
//!     pot contains that digit — the glyph MUST safe-reject (whole read null), not match a different
//!     present digit. This is the strongest available evidence that an ABSENT digit (6/7/9, for which
//!     we have no captures) would also safe-reject rather than read a wrong pot.
//!
//! Run:
//!   cargo run -p kestrel-poker --example harvest_pot_digits -- <frames-dir> <out-dir>
//!
//! Frames are read from <frames-dir> (not committed — they hold other players' account data).
//! Templates are written to <out-dir> (commit only the abstract glyphs).
//!
//! COVERAGE GAP: the available pot values (131/80/20/10/50/50/45/30) expose digits {0,1,2,3,4,5,8}
//! only. 6, 7 and 9 have NO template yet and need fresh captures with those pot values — exactly like
//! the incremental card-deck harvests. Until then a pot containing 6/7/9 safe-rejects (reads null).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use image::{imageops, RgbImage};
use kestrel::connectors::digit_vision::{
    harvest_number_white_italic, DigitConfig, DigitReader, ItalicPrep,
};

// pot slot [x, y, w, h] — the same rect spin3max.yaml's `pot` slot uses (just right of "Total :").
const POT: (u32, u32, u32, u32) = (658, 290, 32, 19);

// (frame, frame_tag, pot_value). The tag groups samples by source frame for the leave-one-out check.
const ENTRIES: &[(&str, &str, &str)] = &[
    ("spin3max_myturn_6dJd_3handed.png", "f_myturn", "131"),
    ("spin3max_showdown_As8c6d5dTs.png", "f_sd80", "80"),
    ("spin3max_showdown_3s4c6h6dJs.png", "f_sd20", "20"),
    ("spin3max_showdown_6hTc6cKcAc_headsup.png", "f_hu10", "10"),
    ("maximized_check_raise_1280x800.png", "f_cr50", "50"),
    ("maximized_flop_board_1280x800.png", "f_flop50", "50"),
    ("maximized_preaction_boxes_1280x800.png", "f_pre45", "45"),
    ("spin3max_rabbitboard_3handed_seats.png", "f_rb30", "30"),
];

fn load_pot(frames_dir: &Path, frame: &str) -> Option<RgbImage> {
    let img = image::open(frames_dir.join(frame)).ok()?.to_rgb8();
    let (x, y, w, h) = POT;
    if x + w > img.width() || y + h > img.height() {
        return None;
    }
    Some(imageops::crop_imm(&img, x, y, w, h).to_image())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: harvest_pot_digits <frames-dir> <out-dir>");
        std::process::exit(2);
    }
    let frames_dir = Path::new(&args[1]);
    let out = Path::new(&args[2]);
    std::fs::create_dir_all(out).unwrap();
    let prep = ItalicPrep::default();
    // acceptance for the LOFO/LODO checks, overridable to calibrate the missing-digit safe-reject:
    //   POT_THRESH / POT_MARGIN env vars (default to DigitConfig::default()).
    let base = DigitConfig::default();
    let cfg = DigitConfig {
        threshold: std::env::var("POT_THRESH")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(base.threshold),
        margin: std::env::var("POT_MARGIN")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(base.margin),
        ..base
    };
    println!(
        "acceptance: threshold={} margin={}",
        cfg.threshold, cfg.margin
    );

    // harvest every entry; keep each glyph tagged with its source frame for the leave-one-out checks.
    let mut tagged: Vec<(char, &str, image::GrayImage)> = Vec::new();
    let mut counts: BTreeMap<char, u32> = BTreeMap::new();
    for (frame, ftag, value) in ENTRIES {
        let Some(reg) = load_pot(frames_dir, frame) else {
            eprintln!("skip (missing/out-of-bounds): {ftag}");
            continue;
        };
        let mut tmp: Vec<(char, image::GrayImage)> = Vec::new();
        harvest_number_white_italic(&reg, value, prep, &mut tmp);
        if tmp.is_empty() {
            eprintln!("harvest FAILED (segmentation): {ftag} {value}");
            continue;
        }
        for (ch, g) in tmp {
            let i = counts.entry(ch).or_insert(0);
            g.save(out.join(format!("{ch}_{ftag}_{i}.png"))).unwrap();
            *i += 1;
            tagged.push((ch, ftag, g));
        }
    }

    let cov: BTreeSet<char> = tagged.iter().map(|t| t.0).collect();
    println!("harvested {} glyphs -> {}", tagged.len(), out.display());
    println!("digit coverage ({}/10): {:?}", cov.len(), cov);
    let missing: Vec<char> = ('0'..='9').filter(|c| !cov.contains(c)).collect();
    println!("MISSING (need fresh captures, safe-reject until then): {missing:?}");

    // per-glyph Dice scores with the FULL template set (calibration aid): best char + score, and the
    // runner-up score. The gap genuine-vs-impostor drives the threshold/margin choice.
    println!("\n=== per-glyph scores (full template set) ===");
    {
        let full: Vec<(char, image::GrayImage)> =
            tagged.iter().map(|t| (t.0, t.2.clone())).collect();
        let reader = DigitReader::from_templates(full, DigitConfig::default());
        for (frame, ftag, value) in ENTRIES {
            let Some(reg) = load_pot(frames_dir, frame) else {
                continue;
            };
            let s = reader.white_italic_glyph_scores(&reg, prep);
            let shown: Vec<String> = s
                .iter()
                .map(|(c, b, sec)| format!("{c}:{b:.3}(2nd {sec:.3})"))
                .collect();
            println!("  {ftag:>9} truth={value:>4}  {}", shown.join("  "));
        }
    }

    // leave-one-FRAME-out: read each frame's pot with templates from the OTHER frames only.
    println!("\n=== leave-one-frame-out (cross-frame read) ===");
    let (mut ok, mut rejected, mut wrong) = (0, 0, 0);
    for (frame, ftag, value) in ENTRIES {
        let Some(reg) = load_pot(frames_dir, frame) else {
            continue;
        };
        let templ: Vec<(char, image::GrayImage)> = tagged
            .iter()
            .filter(|t| t.1 != *ftag)
            .map(|t| (t.0, t.2.clone()))
            .collect();
        let reader = DigitReader::from_templates(templ, cfg);
        let res = reader.read_white_italic(&reg, prep);
        let status = if res.reliable && res.text == *value {
            ok += 1;
            "OK"
        } else if res.reliable {
            wrong += 1;
            "WRONG"
        } else {
            rejected += 1;
            "rejected"
        };
        println!(
            "  {ftag:>9}  truth={value:>4}  read={:>4}  [{status}]",
            res.text
        );
    }
    println!("{ok} OK, {rejected} rejected, {wrong} WRONG (confident-but-incorrect)");

    // leave-one-DIGIT-out: withhold all templates for one present digit, read every frame whose pot
    // contains it. The withheld glyph must SAFE-REJECT (null), never match another present digit.
    println!("\n=== leave-one-digit-out (missing-digit safe-reject proxy for 6/7/9) ===");
    let mut lodo_wrong = 0;
    for &d in &cov {
        let templ: Vec<(char, image::GrayImage)> = tagged
            .iter()
            .filter(|t| t.0 != d)
            .map(|t| (t.0, t.2.clone()))
            .collect();
        let reader = DigitReader::from_templates(templ, cfg);
        for (frame, ftag, value) in ENTRIES {
            if !value.contains(d) {
                continue;
            }
            let Some(reg) = load_pot(frames_dir, frame) else {
                continue;
            };
            let res = reader.read_white_italic(&reg, prep);
            // withholding digit `d` must make this read NOT a confident, correct, full read.
            let safe = !(res.reliable && res.text == *value);
            // the cardinal sin: a reliable read that INVENTS a different value for the missing digit.
            let invented = res.reliable && res.text != *value;
            if invented {
                lodo_wrong += 1;
            }
            let sc = reader.white_italic_glyph_scores(&reg, prep);
            let shown: Vec<String> = sc
                .iter()
                .map(|(c, b, sec)| format!("{c}:{b:.3}/{sec:.3}"))
                .collect();
            println!(
                "  withhold '{d}'  {ftag:>9} truth={value:>4} read={:>4} reliable={} [{}] -> {}",
                res.text,
                res.reliable,
                shown.join(" "),
                if invented {
                    "WRONG (invented a value!)"
                } else if safe {
                    "safe-reject"
                } else {
                    "ok"
                }
            );
        }
    }
    println!("leave-one-digit-out WRONG (invented values): {lodo_wrong}");
    if wrong > 0 || lodo_wrong > 0 {
        eprintln!("MONEY-SAFETY FAILURE: a confident-but-incorrect pot read occurred");
        std::process::exit(1);
    }
}
