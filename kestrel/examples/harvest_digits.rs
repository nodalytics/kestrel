//! Harvest VM-skin digit templates (`0-9` and `$`) from labelled ACR stack regions, using the
//! desktop connector's OWN normalization (`digit_vision::harvest_number`), so the templates match
//! what the reader produces at read time. A leave-one-frame-out check reads each frame's stacks
//! with templates from the OTHER frames only — a confident-but-wrong number read is a
//! money-safety failure (reported; rejects are safe).
//!
//! Run:
//!   cargo run -p kestrel-poker --example harvest_digits -- <poker-apis-dir> <out-dir>
//!
//! Frames are read from <poker-apis-dir>/.secrets/vm_captures (not committed — they hold other
//! players' account data). Templates are written to <out-dir>/digits.

use std::collections::BTreeSet;
use std::path::Path;

use image::{imageops, GrayImage};
use kestrel::connectors::digit_vision::{harvest_number, DigitConfig, DigitReader};

type Region = (u32, u32, u32, u32); // x0, y0, x1, y1

// Stacks/bets from three hands at the same 9-max table (`f1`/`f2`/`f3`), same seat positions
// (`s1`..`s9`, generic — never other players' names), different amounts. Together they cover
// every digit 0-9 (+ the leading $) with multiple samples each.
// (frame, frame_tag, slot, region, value)
const ENTRIES: &[(&str, &str, &str, Region, &str)] = &[
    (
        "calhan_8h7d10h9h.png",
        "f1",
        "s1",
        (468, 180, 588, 203),
        "207.23",
    ),
    (
        "calhan_8h7d10h9h.png",
        "f1",
        "s2",
        (205, 236, 325, 259),
        "569.33",
    ),
    (
        "calhan_8h7d10h9h.png",
        "f1",
        "s3",
        (958, 229, 1068, 252),
        "69.87",
    ),
    (
        "calhan_8h7d10h9h.png",
        "f1",
        "s4",
        (693, 180, 812, 203),
        "390.52",
    ),
    (
        "calhan_8h7d10h9h.png",
        "f1",
        "s5",
        (188, 436, 282, 459),
        "200",
    ),
    (
        "calhan_8h7d10h9h.png",
        "f1",
        "s6",
        (988, 428, 1098, 451),
        "431.28",
    ),
    (
        "calhan_8h7d10h9h.png",
        "f1",
        "s7",
        (333, 593, 422, 616),
        "86",
    ),
    (
        "calhan_8h7d10h9h.png",
        "f1",
        "s8",
        (853, 593, 952, 616),
        "200",
    ),
    (
        "calhan_8h7d10h9h.png",
        "f1",
        "s9",
        (602, 652, 718, 675),
        "215.45",
    ),
    (
        "calhan_5s6dkd8d.png",
        "f2",
        "s1",
        (468, 180, 588, 203),
        "200",
    ),
    (
        "calhan_5s6dkd8d.png",
        "f2",
        "s2",
        (205, 236, 325, 259),
        "565.90",
    ),
    (
        "calhan_5s6dkd8d.png",
        "f2",
        "s4",
        (693, 180, 812, 203),
        "404.50",
    ),
    (
        "calhan_5s6dkd8d.png",
        "f2",
        "s5",
        (188, 436, 282, 459),
        "203",
    ),
    (
        "calhan_5s6dkd8d.png",
        "f2",
        "s6",
        (988, 428, 1098, 451),
        "435.28",
    ),
    (
        "calhan_5s6dkd8d.png",
        "f2",
        "s7",
        (333, 593, 422, 616),
        "80",
    ),
    (
        "calhan_5s6dkd8d.png",
        "f2",
        "s8",
        (853, 593, 952, 616),
        "195.50",
    ),
    (
        "calhan_5s6dkd8d.png",
        "f2",
        "s9",
        (602, 652, 718, 675),
        "215.45",
    ),
    (
        "calhan_4c7cjsjc.png",
        "f3",
        "s1",
        (468, 180, 588, 203),
        "207.23",
    ),
    (
        "calhan_4c7cjsjc.png",
        "f3",
        "s2",
        (205, 236, 325, 259),
        "569.33",
    ),
    (
        "calhan_4c7cjsjc.png",
        "f3",
        "s3",
        (958, 229, 1068, 252),
        "62.11",
    ),
    (
        "calhan_4c7cjsjc.png",
        "f3",
        "s4",
        (693, 180, 812, 203),
        "395.29",
    ),
    (
        "calhan_4c7cjsjc.png",
        "f3",
        "s5",
        (188, 436, 282, 459),
        "200",
    ),
    (
        "calhan_4c7cjsjc.png",
        "f3",
        "s6",
        (988, 428, 1098, 451),
        "260.39",
    ),
    (
        "calhan_4c7cjsjc.png",
        "f3",
        "s7",
        (333, 593, 422, 616),
        "86",
    ),
    (
        "calhan_4c7cjsjc.png",
        "f3",
        "s8",
        (853, 593, 952, 616),
        "200",
    ),
    (
        "calhan_4c7cjsjc.png",
        "f3",
        "s9",
        (602, 652, 718, 675),
        "215.45",
    ),
];

fn load_region(frames_dir: &Path, frame: &str, r: Region) -> Option<GrayImage> {
    let img = image::open(frames_dir.join(frame)).ok()?.to_luma8();
    if r.2 > img.width() || r.3 > img.height() || r.2 <= r.0 || r.3 <= r.1 {
        return None;
    }
    Some(imageops::crop_imm(&img, r.0, r.1, r.2 - r.0, r.3 - r.1).to_image())
}

fn name_of(ch: char) -> String {
    if ch == '$' {
        "dollar".to_string()
    } else {
        ch.to_string()
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: harvest_digits <poker-apis-dir> <out-dir>");
        std::process::exit(2);
    }
    let frames_dir = Path::new(&args[1]).join(".secrets/vm_captures");
    let out = Path::new(&args[2]).join("digits");
    std::fs::create_dir_all(&out).unwrap();

    // harvest all entries; keep each glyph tagged with its source frame for the LOO check.
    let mut tagged: Vec<(char, &str, GrayImage)> = Vec::new();
    let mut counts: std::collections::BTreeMap<char, u32> = std::collections::BTreeMap::new();
    for (frame, ftag, slot, region, value) in ENTRIES {
        let reg = match load_region(&frames_dir, frame, *region) {
            Some(r) => r,
            None => {
                eprintln!("skip (missing/out-of-bounds): {ftag} {slot}");
                continue;
            }
        };
        let mut tmp: Vec<(char, GrayImage)> = Vec::new();
        harvest_number(&reg, value, &mut tmp);
        if tmp.is_empty() {
            eprintln!("harvest FAILED (segmentation): {ftag} {slot} {value}");
            continue;
        }
        for (ch, g) in tmp {
            let i = counts.entry(ch).or_insert(0);
            g.save(out.join(format!("{}_{ftag}_{slot}_{i}.png", name_of(ch))))
                .unwrap();
            *i += 1;
            tagged.push((ch, frame, g));
        }
    }

    let cov: BTreeSet<char> = tagged
        .iter()
        .map(|t| t.0)
        .filter(|c| c.is_ascii_digit())
        .collect();
    let has_dollar = tagged.iter().any(|t| t.0 == '$');
    println!("harvested {} glyphs -> {}", tagged.len(), out.display());
    println!(
        "digit coverage ({}/10): {:?}  dollar={}",
        cov.len(),
        cov,
        has_dollar
    );

    // leave-one-frame-out: read each frame's stacks with templates from the OTHER frames only.
    println!("\n=== leave-one-frame-out (cross-frame read) ===");
    let (mut ok, mut rejected, mut wrong) = (0, 0, 0);
    for (frame, ftag, slot, region, value) in ENTRIES {
        let reg = match load_region(&frames_dir, frame, *region) {
            Some(r) => r,
            None => continue,
        };
        let templ: Vec<(char, GrayImage)> = tagged
            .iter()
            .filter(|t| t.1 != *frame)
            .map(|t| (t.0, t.2.clone()))
            .collect();
        let reader = DigitReader::from_templates(templ, DigitConfig::default());
        let res = reader.read(&reg);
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
            "  {ftag} {slot}  truth={value:>8}  read={:>8}  [{status}]",
            res.text
        );
    }
    println!("\n{ok} OK, {rejected} rejected, {wrong} WRONG (confident-but-incorrect)");
}
