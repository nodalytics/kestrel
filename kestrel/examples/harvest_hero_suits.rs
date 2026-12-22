//! Harvest HERO-hole suit templates from the clean top-corner pip of banner-clipped hero cards,
//! using the desktop connector's OWN normalization (`card_vision::harvest_suit` with
//! `SuitProfile::SimulatorHero`), so the templates match what the hero reader produces at read time.
//!
//! The board suit templates are harvested from the big CENTRE pip; a hero hole card is clipped at
//! the player name banner, so its centre pip is a fragment. The small suit symbol directly under
//! the rank glyph (the top-corner pip) is clean, so the hero slots read with a top-corner crop and
//! their own template set (`templates/suits_hero/`), produced here.
//!
//! Run (LOCALLY — the frames are `.secrets`, never committed / synced to the lab):
//!   cargo run -p kestrel-poker --example harvest_hero_suits -- <poker-apis-dir> <out-dir>
//!
//! Frames are read from <poker-apis-dir>/.secrets/vm_captures. Templates (abstract 64x64 suit
//! glyphs, no account data) are written to <out-dir>/ (e.g. connectors/acr-desktop/templates/suits_hero).

use std::path::Path;

use image::{imageops, GrayImage};
use kestrel::connectors::card_vision::{harvest_suit, SuitProfile};

type Slot = (u32, u32, u32, u32); // x, y, w, h

const HOLE1: Slot = (594, 550, 66, 70);
const HOLE2: Slot = (656, 548, 72, 72);

// (frame, out-name, slot, suit) — out-name's prefix up to '_' is the label the loader reads.
const ENTRIES: &[(&str, &str, Slot, &str)] = &[
    // 6♦ J♦ (3-handed my-turn) → hero diamonds
    (
        "spin3max_myturn_6dJd_3handed.png",
        "diamonds_hero_6d",
        HOLE1,
        "diamonds",
    ),
    (
        "spin3max_myturn_6dJd_3handed.png",
        "diamonds_hero_Jd",
        HOLE2,
        "diamonds",
    ),
    // 3♥ 2♣ (heads-up showdown) → hero heart + club
    (
        "spin3max_showdown_6hTc6cKcAc_headsup.png",
        "hearts_hero_3h",
        HOLE1,
        "hearts",
    ),
    (
        "spin3max_showdown_6hTc6cKcAc_headsup.png",
        "clubs_hero_2c",
        HOLE2,
        "clubs",
    ),
];

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: harvest_hero_suits <poker-apis-dir> <out-dir>");
        std::process::exit(2);
    }
    let frames = Path::new(&args[1]).join(".secrets/vm_captures");
    let out = Path::new(&args[2]);
    std::fs::create_dir_all(out).expect("create out dir");

    let mut ok = 0usize;
    for (frame, name, (x, y, w, h), suit) in ENTRIES {
        let path = frames.join(frame);
        let img = match image::open(&path) {
            Ok(i) => i.to_luma8(),
            Err(e) => {
                eprintln!("skip {name}: {} ({e})", path.display());
                continue;
            }
        };
        let crop: GrayImage = imageops::crop_imm(&img, *x, *y, *w, *h).to_image();
        match harvest_suit(&crop, SuitProfile::SimulatorHero) {
            Some(glyph) => {
                let dst = out.join(format!("{name}.png"));
                glyph.save(&dst).expect("save template");
                println!("harvested {suit:>8} -> {}", dst.display());
                ok += 1;
            }
            None => eprintln!("FAILED to isolate pip for {name} ({suit})"),
        }
    }
    println!("harvested {ok}/{} hero suit templates", ENTRIES.len());
    if ok != ENTRIES.len() {
        std::process::exit(1);
    }
}
