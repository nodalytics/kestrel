//! Harvest VM-skin card templates (rank + suit) from labelled ACR frames, using the desktop
//! connector's OWN normalization (card_vision::harvest_*), so the templates match what the
//! recognizer produces at read time. Also runs a leave-one-frame-out check to show cross-frame
//! accuracy of what was harvested.
//!
//! Run:
//!   cargo run -p kestrel-poker --example harvest_cards -- <poker-apis-dir> <out-dir>
//!
//! Frames are read from <poker-apis-dir>/.secrets/vm_captures (not committed — they hold other
//! players' account data). Templates are written to <out-dir>/ranks and <out-dir>/suits.

use std::collections::BTreeSet;
use std::path::Path;

use image::{imageops, GrayImage};
use kestrel::connectors::card_vision::{
    harvest_rank, harvest_suit, CardConfig, CardRecognizer, SuitProfile,
};

type Slot = (u32, u32, u32, u32); // x, y, w, h

const BOARD1: Slot = (428, 314, 86, 116);
const BOARD2: Slot = (518, 314, 88, 116);
const BOARD3: Slot = (600, 314, 100, 116); // x0 shifted 610->600 (board3 rect clips otherwise)
const BOARD4: Slot = (683, 314, 84, 116);
const MY1: Slot = (594, 550, 66, 70);
const MY2: Slot = (656, 548, 72, 72);

// Maximized 9-max observe layout (bigger cards than the 6-max frames above).
// Board cards from observing a full Hold'em table; same client skin, so the
// normalized glyphs match the 6-max set. Fills the 5/6/7 gap.
const CB1: Slot = (420, 322, 78, 118);
const CB2: Slot = (500, 322, 78, 118);
// board slots 3-5 of the 9-max layout — kept as layout reference for future gap-fills
#[allow(dead_code)]
const CB3: Slot = (580, 322, 78, 118);
#[allow(dead_code)]
const CB4: Slot = (660, 322, 78, 118);

// (frame, frame-tag, slot-name, rect, rank, suit)
const ENTRIES: &[(&str, &str, &str, Slot, &str, &str)] = &[
    (
        "6max_flop_8c9h3h_1280x800.png",
        "f1",
        "board1",
        BOARD1,
        "8",
        "clubs",
    ),
    (
        "6max_flop_8c9h3h_1280x800.png",
        "f1",
        "board2",
        BOARD2,
        "9",
        "hearts",
    ),
    (
        "6max_flop_8c9h3h_1280x800.png",
        "f1",
        "board3",
        BOARD3,
        "3",
        "hearts",
    ),
    (
        "6max_flop_Tc8d8s_1280x800.png",
        "f2",
        "board1",
        BOARD1,
        "10",
        "clubs",
    ),
    (
        "6max_flop_Tc8d8s_1280x800.png",
        "f2",
        "board2",
        BOARD2,
        "8",
        "diamonds",
    ),
    (
        "6max_flop_Tc8d8s_1280x800.png",
        "f2",
        "board3",
        BOARD3,
        "8",
        "spades",
    ),
    (
        "6max_flop_1280x800.png",
        "f3",
        "board1",
        BOARD1,
        "J",
        "clubs",
    ),
    (
        "6max_flop_1280x800.png",
        "f3",
        "board2",
        BOARD2,
        "A",
        "spades",
    ),
    (
        "6max_flop_1280x800.png",
        "f3",
        "board3",
        BOARD3,
        "4",
        "spades",
    ),
    (
        "6max_turn_6seats_1280x800.png",
        "f4",
        "board1",
        BOARD1,
        "2",
        "clubs",
    ),
    (
        "6max_turn_6seats_1280x800.png",
        "f4",
        "board2",
        BOARD2,
        "K",
        "diamonds",
    ),
    (
        "6max_turn_6seats_1280x800.png",
        "f4",
        "board3",
        BOARD3,
        "A",
        "clubs",
    ),
    (
        "6max_turn_6seats_1280x800.png",
        "f4",
        "board4",
        BOARD4,
        "K",
        "clubs",
    ),
    (
        "maximized_flop_board_1280x800.png",
        "f5",
        "board1",
        BOARD1,
        "3",
        "hearts",
    ),
    (
        "maximized_flop_board_1280x800.png",
        "f5",
        "board2",
        BOARD2,
        "K",
        "clubs",
    ),
    (
        "maximized_flop_board_1280x800.png",
        "f5",
        "board3",
        BOARD3,
        "Q",
        "clubs",
    ),
    ("ov_hero.png", "f6", "my1", MY1, "4", "hearts"),
    ("ov_hero.png", "f6", "my2", MY2, "A", "diamonds"),
    // Calhan 9-max observe frames (big cards) — fill the 5/6/7 gap only. The other
    // ranks on these boards already have 6-max templates; adding big-card copies of
    // them caused 8<->9 cross-size confusion, so only 5/6/7 are taken here.
    ("calhan_5s6dkd8d.png", "c2", "board1", CB1, "5", ""),
    ("calhan_5s6dkd8d.png", "c2", "board2", CB2, "6", ""),
    ("calhan_8h7d10h9h.png", "c1", "board2", CB2, "7", ""),
    ("calhan_4c7cjsjc.png", "c3", "board2", CB2, "7", ""),
];

// --- SUIT harvesting (ACR spin/VM skin, simulator profile) ---------------------------------
//
// Suits are cut from maximized spin frames with the `simulator` suit crops, so the saved
// templates match exactly what the recognizer reads at play time (ranks above stay on the full
// 6/9-max set: rank normalization is size-robust, and the spin frames alone cover only 7 ranks).
//
// COVERAGE: all four suits now covered from maximized spin BOARD captures. hearts/clubs come from
// the 3h/Kc/Qc flop (s1); diamonds + spades from two live SPINZ 3-max showdown boards (s2: 3s 4c
// 6h 6d Js, s3: As 8c 6d 5d Ts), captured 2026-12-21. Clean suit pips are cut only from BOARD
// slots (full card, corner pip isolated); the HERO pip merges with the card's centre graphic in
// grayscale (glance separates by COLOUR, which this port lacks), so hero cards yield the rank
// glyph, not the suit — hence board captures. Frames live in .secrets/vm_captures (never committed).
const BRD1: Slot = (432, 320, 76, 110);
const BRD2: Slot = (516, 320, 76, 110);
const BRD3: Slot = (600, 320, 76, 110);
const BRD4: Slot = (684, 320, 76, 110);
const BRD5: Slot = (768, 320, 76, 110);

// (frame, frame-tag, slot-name, rect, suit)
const SUIT_ENTRIES: &[(&str, &str, &str, Slot, &str)] = &[
    // flop board: 3h Kc Qc — the only clean spin suit pips available.
    (
        "maximized_flop_board_1280x800.png",
        "s1",
        "board1",
        BRD1,
        "hearts",
    ),
    (
        "maximized_flop_board_1280x800.png",
        "s1",
        "board2",
        BRD2,
        "clubs",
    ),
    (
        "maximized_flop_board_1280x800.png",
        "s1",
        "board3",
        BRD3,
        "clubs",
    ),
    // Live SPINZ 3-max showdown boards (maximized), captured 2026-12-21 — close the
    // diamonds/spades gap. board1..5 = BRD1..BRD5; same client skin, simulator profile.
    //   s2 board: 3s 4c 6h 6d Js
    (
        "spin3max_showdown_3s4c6h6dJs.png",
        "s2",
        "board1",
        BRD1,
        "spades",
    ),
    (
        "spin3max_showdown_3s4c6h6dJs.png",
        "s2",
        "board2",
        BRD2,
        "clubs",
    ),
    (
        "spin3max_showdown_3s4c6h6dJs.png",
        "s2",
        "board3",
        BRD3,
        "hearts",
    ),
    (
        "spin3max_showdown_3s4c6h6dJs.png",
        "s2",
        "board4",
        BRD4,
        "diamonds",
    ),
    (
        "spin3max_showdown_3s4c6h6dJs.png",
        "s2",
        "board5",
        BRD5,
        "spades",
    ),
    //   s3 board: As 8c 6d 5d Ts
    (
        "spin3max_showdown_As8c6d5dTs.png",
        "s3",
        "board1",
        BRD1,
        "spades",
    ),
    (
        "spin3max_showdown_As8c6d5dTs.png",
        "s3",
        "board2",
        BRD2,
        "clubs",
    ),
    (
        "spin3max_showdown_As8c6d5dTs.png",
        "s3",
        "board3",
        BRD3,
        "diamonds",
    ),
    (
        "spin3max_showdown_As8c6d5dTs.png",
        "s3",
        "board4",
        BRD4,
        "diamonds",
    ),
    (
        "spin3max_showdown_As8c6d5dTs.png",
        "s3",
        "board5",
        BRD5,
        "spades",
    ),
];

fn load_card(frames_dir: &Path, frame: &str, rect: Slot) -> Option<GrayImage> {
    let img = image::open(frames_dir.join(frame)).ok()?.to_luma8();
    if rect.0 + rect.2 > img.width() || rect.1 + rect.3 > img.height() {
        return None;
    }
    Some(imageops::crop_imm(&img, rect.0, rect.1, rect.2, rect.3).to_image())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: harvest_cards <poker-apis-dir> <out-dir>");
        std::process::exit(2);
    }
    let frames_dir = Path::new(&args[1]).join(".secrets/vm_captures");
    let out = Path::new(&args[2]);
    std::fs::create_dir_all(out.join("ranks")).unwrap();
    std::fs::create_dir_all(out.join("suits")).unwrap();

    // harvested glyphs kept in memory for the LOO check: (label, frame-tag, glyph)
    let mut ranks: Vec<(String, String, GrayImage)> = Vec::new();
    let mut suits: Vec<(String, String, GrayImage)> = Vec::new();

    // ranks: full 6/9-max + spin set (size-robust normalization; keeps all 13 ranks).
    for (frame, tag, slot, rect, rank, _suit) in ENTRIES {
        let card = match load_card(&frames_dir, frame, *rect) {
            Some(c) => c,
            None => {
                eprintln!("skip (missing/out-of-bounds): {frame} {slot}");
                continue;
            }
        };
        match harvest_rank(&card) {
            Some(g) => {
                g.save(out.join("ranks").join(format!("{rank}_{tag}_{slot}.png")))
                    .unwrap();
                ranks.push((rank.to_string(), tag.to_string(), g));
            }
            None => eprintln!("rank harvest FAILED: {frame} {slot} {rank}"),
        }
    }

    // suits: spin skin only, cut with the simulator profile so templates match the reader.
    for (frame, tag, slot, rect, suit) in SUIT_ENTRIES {
        let card = match load_card(&frames_dir, frame, *rect) {
            Some(c) => c,
            None => {
                eprintln!("skip suit (missing/out-of-bounds): {frame} {slot}");
                continue;
            }
        };
        match harvest_suit(&card, SuitProfile::Simulator) {
            Some(s) => {
                s.save(out.join("suits").join(format!("{suit}_{tag}_{slot}.png")))
                    .unwrap();
                suits.push((suit.to_string(), tag.to_string(), s));
            }
            None => eprintln!("suit harvest FAILED: {frame} {slot} {suit}"),
        }
    }

    let rank_set: BTreeSet<&str> = ranks.iter().map(|r| r.0.as_str()).collect();
    let suit_set: BTreeSet<&str> = suits.iter().map(|s| s.0.as_str()).collect();
    println!(
        "harvested {} rank glyphs, {} suit glyphs -> {}",
        ranks.len(),
        suits.len(),
        out.display()
    );
    println!("rank coverage ({}/13): {:?}", rank_set.len(), rank_set);
    println!("suit coverage ({}/4):  {:?}", suit_set.len(), suit_set);

    // leave-one-frame-out: recognise each card using templates from OTHER frames only.
    println!("\n=== RANK leave-one-frame-out (cross-frame) ===");
    let (mut rok, mut rtot, mut rwrong) = (0, 0, 0);
    for (frame, tag, slot, rect, rank, _suit) in ENTRIES {
        let card = match load_card(&frames_dir, frame, *rect) {
            Some(c) => c,
            None => continue,
        };
        let r: Vec<(String, GrayImage)> = ranks
            .iter()
            .filter(|t| &t.1 != tag)
            .map(|t| (t.0.clone(), t.2.clone()))
            .collect();
        let have_rank = r.iter().any(|t| &t.0 == rank);
        let rec = CardRecognizer::from_templates(
            r,
            Vec::new(),
            CardConfig {
                rank_floor: 0.80,
                ..Default::default()
            },
        );
        let res = rec.recognize(&card);
        if have_rank {
            rtot += 1;
            match res.rank.as_deref() {
                Some(x) if x == *rank => rok += 1,
                Some(_) => rwrong += 1,
                None => {}
            }
        }
        let rflag = if have_rank { "" } else { " (only-sample)" };
        println!(
            "  {tag} {slot:<6} truth={rank:>2}  ->  rank={:?}{rflag}",
            res.rank
        );
    }

    // suits read with the simulator profile, templates from OTHER frames only.
    println!("\n=== SUIT leave-one-frame-out (simulator, cross-frame) ===");
    let (mut sok, mut stot, mut swrong) = (0, 0, 0);
    for (frame, tag, slot, rect, suit) in SUIT_ENTRIES {
        let card = match load_card(&frames_dir, frame, *rect) {
            Some(c) => c,
            None => continue,
        };
        let s: Vec<(String, GrayImage)> = suits
            .iter()
            .filter(|t| &t.1 != tag)
            .map(|t| (t.0.clone(), t.2.clone()))
            .collect();
        let have_suit = s.iter().any(|t| &t.0 == suit);
        let rec = CardRecognizer::from_templates(
            Vec::new(),
            s,
            CardConfig {
                profile: SuitProfile::Simulator,
                ..Default::default()
            },
        );
        let res = rec.recognize(&card);
        if have_suit {
            stot += 1;
            match res.suit.as_deref() {
                Some(x) if x == *suit => sok += 1,
                Some(_) => swrong += 1,
                None => {}
            }
        }
        let sflag = if have_suit { "" } else { " (only-sample)" };
        println!(
            "  {tag} {slot:<6} truth={suit:<8}  ->  suit={:?}{sflag}",
            res.suit
        );
    }
    println!("\nRANK cross-frame: {rok}/{rtot} correct, {rwrong} WRONG");
    println!("SUIT cross-frame: {sok}/{stot} correct, {swrong} WRONG");
    println!("(ranks/suits with only one sample are harvested but not cross-checked here)");
}
