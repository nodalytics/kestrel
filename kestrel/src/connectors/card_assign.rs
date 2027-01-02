//! Assigns detected cards to table slots (hero hand, board) for the neural card reader.
//!
//! A wrong card in a slot costs money and an empty slot does not, so everything doubtful abstains.

use super::card_detect::{iou, Detection};
use super::card_vision::RecognizedCard;

/// A screen rect `[x, y, w, h]` in frame pixels, as connector specs write them.
pub type Rect = [i32; 4];

/// Where the two card groups sit on the frame, and their slot names from left to right. A band is cut
/// into one equal-width column per slot, so its x extent must match the slots' positions.
#[derive(Debug, Clone)]
pub struct BandCfg {
    pub hole_band: Rect,
    pub board_band: Rect,
    pub hole_slots: Vec<String>,
    pub board_slots: Vec<String>,
}

/// The narrowest column a band may be cut into, in pixels: about the width of a card index.
const MIN_COLUMN: i32 = 24;

/// How close to a column edge, as a fraction of the column's width, a box's centre may come before
/// its column is a guess. A card index sits mid-column, half a column from either edge, so this
/// leaves a band 35% of a column of play (about 29 px on an 84 px pitch) and abstains beyond it, on
/// the way to reading the neighbour.
const EDGE_MARGIN: f32 = 0.15;

/// Refuses bands that could only misplace cards. Whether they are inside the frame on their far
/// sides is only known with a frame: see [`BandCfg::fits`].
pub fn check_bands(cfg: &BandCfg) -> Result<(), String> {
    for (key, [x, y, w, h], slots) in [
        ("hole_band", cfg.hole_band, &cfg.hole_slots),
        ("board_band", cfg.board_band, &cfg.board_slots),
    ] {
        if x < 0 || y < 0 || w <= 0 || h <= 0 {
            return Err(format!(
                "cards.{key} must be inside the frame, with w and h above 0"
            ));
        }
        if slots.is_empty() || i64::from(w) < i64::from(MIN_COLUMN) * slots.len() as i64 {
            return Err(format!(
                "cards.{key} is {w} px wide: each of its {} slots needs at least {MIN_COLUMN}",
                slots.len()
            ));
        }
    }
    let [ax, ay, aw, ah] = cfg.hole_band.map(i64::from);
    let [bx, by, bw, bh] = cfg.board_band.map(i64::from);
    if ax < bx + bw && bx < ax + aw && ay < by + bh && by < ay + ah {
        return Err("cards.hole_band and cards.board_band overlap".into());
    }
    Ok(())
}

impl BandCfg {
    /// Whether both bands lie within a frame of this size.
    pub fn fits(&self, width: u32, height: u32) -> bool {
        [self.hole_band, self.board_band].iter().all(|band| {
            let [x, y, w, h] = band.map(i64::from);
            x >= 0 && y >= 0 && x + w <= i64::from(width) && y + h <= i64::from(height)
        })
    }
}

/// Boxes overlapping by more than this are sightings of one physical card.
const SAME_CARD_IOU: f32 = 0.5;

/// A class name (`10C`, `AH`; `T` also means ten) as the rank and suit strings of
/// [`RecognizedCard`].
fn parse_label(label: &str) -> Option<(&str, &'static str)> {
    let mut chars = label.chars();
    let suit = match chars.next_back()? {
        'C' => "clubs",
        'D' => "diamonds",
        'H' => "hearts",
        'S' => "spades",
        _ => return None,
    };
    match chars.as_str() {
        "T" => Some(("10", suit)),
        rank @ ("A" | "K" | "Q" | "J" | "10" | "9" | "8" | "7" | "6" | "5" | "4" | "3" | "2") => {
            Some((rank, suit))
        }
        _ => None,
    }
}

/// One physical card on the frame, from every detection that overlaps it.
struct Spot<'a> {
    /// The most confident detection.
    best: &'a Detection,
    /// All the detections, `best` included.
    seen: Vec<&'a Detection>,
    /// `None` when the detections name different cards, or one has a label that is not a card.
    card: Option<(&'a str, &'static str)>,
}

impl Spot<'_> {
    /// Whether the spot's card can be placed: its best detection is clear of every column edge.
    fn clear(&self, band: Rect, n: usize) -> bool {
        position(self.best, band, n).is_none_or(|p| {
            let within = p.fract();
            (EDGE_MARGIN..=1.0 - EDGE_MARGIN).contains(&within)
        })
    }

    /// Whether the spot counts towards column `i` of `n` in `band`. A card sits where its best
    /// detection is. One that is disputed, or too close to an edge to place, counts in every column
    /// any of its detections is in or near, so that it leaves all of those unread.
    fn occupies(&self, band: Rect, n: usize, i: usize) -> bool {
        if self.card.is_some() && self.clear(band, n) {
            return column(self.best, band, n) == Some(i);
        }
        let near = (i as f32 - EDGE_MARGIN)..=(i as f32 + 1.0 + EDGE_MARGIN);
        self.seen
            .iter()
            .any(|d| position(d, band, n).is_some_and(|p| near.contains(&p)))
    }
}

/// Where the centre of the box is across the band, in columns from its left, if it is in the band.
fn position(d: &Detection, [x, y, w, h]: Rect, n: usize) -> Option<f32> {
    let [x1, y1, x2, y2] = d.bbox;
    let (dx, dy) = ((x1 + x2) / 2.0 - x as f32, (y1 + y2) / 2.0 - y as f32);
    let inside = dx >= 0.0 && dx < w as f32 && dy >= 0.0 && dy < h as f32;
    (inside && n > 0).then_some(dx * n as f32 / w as f32)
}

/// Which of `n` equal columns of the band holds the centre of the box, if it is in the band.
fn column(d: &Detection, band: Rect, n: usize) -> Option<usize> {
    position(d, band, n).map(|p| (p as usize).min(n - 1))
}

/// Groups overlapping detections (chains of overlaps included) into one [`Spot`] each.
fn collapse(dets: &[Detection]) -> Vec<Spot<'_>> {
    let mut groups: Vec<Vec<&Detection>> = Vec::new();
    for d in dets {
        let (touching, mut apart): (Vec<_>, Vec<_>) = groups.into_iter().partition(|group| {
            group
                .iter()
                .any(|other| iou(other.bbox, d.bbox) > SAME_CARD_IOU)
        });
        let mut merged = touching.concat();
        merged.push(d);
        apart.push(merged);
        groups = apart;
    }
    groups
        .into_iter()
        .filter_map(|group| {
            let best = *group.iter().max_by(|a, b| a.conf.total_cmp(&b.conf))?;
            let card = parse_label(&best.label)
                .filter(|&card| group.iter().all(|d| parse_label(&d.label) == Some(card)));
            Some(Spot {
                best,
                seen: group,
                card,
            })
        })
        .collect()
}

/// What [`assign`] made of a frame's detections. A slot in neither list had none.
#[derive(Default)]
pub struct Assigned {
    /// The confidently read cards as `(slot, card)`, hole slots first.
    pub read: Vec<(String, RecognizedCard)>,
    /// Slots that something was detected in, or near, and that were deliberately left unread.
    pub abstained: Vec<String>,
    /// The board shows more than one row of cards, as on a run-it-twice hand. None of it is read,
    /// every board slot is in `abstained`, and nothing else may fill them.
    pub mixed_board: bool,
}

/// Whether the cards over the board's columns are not all in one row. A run-it-twice hand stacks
/// the two runouts above and below the flop, about a card index apart, and one of them falls inside
/// the board band, where it would be read as the board.
///
/// Every detection counts, however weak, that lies across the band's width and no more than a band's
/// height above or below it, hero's cards apart. Any of them outside the band, or two of them out of
/// line by more than half a card index, makes the board mixed.
fn mixed_board(dets: &[Detection], cfg: &BandCfg) -> bool {
    let [x, y, w, h] = cfg.board_band.map(|v| v as f32);
    let (mut top, mut bottom, mut index) = (f32::MAX, f32::MIN, f32::MAX);
    for d in dets {
        let [x1, y1, x2, y2] = d.bbox;
        let (cx, cy) = ((x1 + x2) / 2.0, (y1 + y2) / 2.0);
        let near = (x..x + w).contains(&cx) && (y - h..y + 2.0 * h).contains(&cy);
        if !near || position(d, cfg.hole_band, 1).is_some() {
            continue;
        }
        if !(y..y + h).contains(&cy) {
            return true;
        }
        (top, bottom, index) = (top.min(cy), bottom.max(cy), index.min(y2 - y1));
    }
    bottom - top > index / 2.0
}

/// Puts each detected card in its slot, or abstains.
///
/// A card goes to the slot whose column holds its centre, so a missed card never moves another into
/// its slot; a centre near a column edge leaves the slots on both sides unread. A slot with detections of different cards is left unread, however unsure some are. A
/// card seen in two places is kept only where it is more confident. Pass detections from below
/// `conf_accept` too, so that a weak second opinion can still veto a slot. An empty result means
/// nothing was read, not that there are no cards. A board in two rows ([`Assigned::mixed_board`])
/// is not read at all.
pub fn assign(dets: &[Detection], cfg: &BandCfg, conf_accept: f32) -> Assigned {
    let spots = collapse(dets);
    let mut abstained = Vec::new();
    let mut read: Vec<(&String, (&str, &str), f32)> = Vec::new();
    for (band, slots) in [
        (cfg.hole_band, &cfg.hole_slots),
        (cfg.board_band, &cfg.board_slots),
    ] {
        for (i, slot) in slots.iter().enumerate() {
            let here: Vec<&Spot> = spots
                .iter()
                .filter(|s| s.occupies(band, slots.len(), i))
                .collect();
            let Some(best) = here
                .iter()
                .map(|s| s.best)
                .max_by(|a, b| a.conf.total_cmp(&b.conf))
            else {
                continue;
            };
            let card = here[0].card.filter(|&card| {
                here.iter()
                    .all(|s| s.card == Some(card) && s.clear(band, slots.len()))
            });
            match card.filter(|_| best.conf >= conf_accept) {
                Some(card) => read.push((slot, card, best.conf)),
                None => abstained.push(slot.clone()),
            }
        }
    }
    let mut cards = Vec::new();
    for (i, &(slot, (rank, suit), conf)) in read.iter().enumerate() {
        // on an exact tie there is no telling which is right, so both go
        let beaten = read
            .iter()
            .enumerate()
            .any(|(j, other)| i != j && other.1 == (rank, suit) && other.2 >= conf);
        if beaten {
            abstained.push(slot.clone());
            continue;
        }
        let card = RecognizedCard {
            rank: Some(rank.to_string()),
            suit: Some(suit.to_string()),
            rank_confidence: f64::from(conf),
            suit_confidence: f64::from(conf),
        };
        cards.push((slot.clone(), card));
    }
    // last, so that it only ever takes reads away
    let mixed_board = mixed_board(dets, cfg);
    if mixed_board {
        cards.retain(|(slot, _)| !cfg.board_slots.contains(slot));
        abstained.retain(|slot| !cfg.board_slots.contains(slot));
        abstained.extend_from_slice(&cfg.board_slots);
    }
    Assigned {
        read: cards,
        abstained,
        mixed_board,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACCEPT: f32 = 0.5;
    const HOLE_Y: f32 = 560.0;
    const BOARD_Y: f32 = 300.0;

    fn cfg() -> BandCfg {
        let names = |prefix: &str, n: usize| (1..=n).map(|i| format!("{prefix}{i}")).collect();
        BandCfg {
            hole_band: [500, 540, 280, 90],
            board_band: [400, 280, 480, 90],
            hole_slots: names("hole", 2),
            board_slots: names("board", 5),
        }
    }

    /// A card corner box, 22x46, with its top left at `(x, y)`.
    fn det(label: &str, conf: f32, x: f32, y: f32) -> Detection {
        Detection {
            label: label.into(),
            bbox: [x, y, x + 22.0, y + 46.0],
            conf,
        }
    }

    fn codes(dets: &[Detection]) -> Vec<(String, String)> {
        assign(dets, &cfg(), ACCEPT)
            .read
            .into_iter()
            .map(|(slot, card)| (slot, card.code().expect("an emitted card has a code")))
            .collect()
    }

    fn want(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|&(slot, code)| (slot.to_string(), code.to_string()))
            .collect()
    }

    #[test]
    fn assigns_hole_left_to_right() {
        let dets = [
            det("7D", 0.78, 658.0, HOLE_Y),
            det("JH", 0.80, 595.0, HOLE_Y),
        ];
        assert_eq!(codes(&dets), want(&[("hole1", "Jh"), ("hole2", "7d")]));
        let (_, first) = &assign(&dets, &cfg(), ACCEPT).read[0];
        assert_eq!(first.rank_confidence, f64::from(0.80f32));
        assert_eq!(first.suit_confidence, f64::from(0.80f32));
    }

    #[test]
    fn assigns_full_board_by_x() {
        let dets = [
            det("5S", 0.9, 640.0, BOARD_Y),
            det("AH", 0.9, 440.0, BOARD_Y),
            det("9C", 0.9, 830.0, BOARD_Y),
            det("KD", 0.9, 540.0, BOARD_Y),
            det("10C", 0.9, 740.0, BOARD_Y),
        ];
        assert_eq!(
            codes(&dets),
            want(&[
                ("board1", "Ah"),
                ("board2", "Kd"),
                ("board3", "5s"),
                ("board4", "10c"),
                ("board5", "9c"),
            ])
        );
    }

    #[test]
    fn a_lone_card_keeps_the_slot_of_its_position() {
        let dets = [det("7D", 0.8, 658.0, HOLE_Y)];
        assert_eq!(codes(&dets), want(&[("hole2", "7d")]));
        let dets = [det("5S", 0.9, 640.0, BOARD_Y)];
        assert_eq!(codes(&dets), want(&[("board3", "5s")]));
    }

    #[test]
    fn a_card_sits_in_the_column_of_its_centre_not_its_corner() {
        // a wide box: left edge 620 is in hole1's column, centre 670 is in hole2's
        let mut d = det("7D", 0.8, 620.0, HOLE_Y);
        d.bbox[2] = 720.0;
        assert_eq!(codes(&[d]), want(&[("hole2", "7d")]));
    }

    #[test]
    fn abstains_on_a_card_too_close_to_a_column_edge_to_call() {
        // the hole columns are 140 wide and meet at 640: centres 620..660 are too close
        for x in [610.0, 628.0, 630.0, 648.0] {
            assert!(codes(&[det("7D", 0.9, x, HOLE_Y)]).is_empty(), "{x}");
        }
        assert_eq!(
            codes(&[det("7D", 0.9, 605.0, HOLE_Y)]),
            want(&[("hole1", "7d")])
        );
        assert_eq!(
            codes(&[det("7D", 0.9, 653.0, HOLE_Y)]),
            want(&[("hole2", "7d")])
        );
        // the outer edges of a band too: a card there says the band is off
        assert!(codes(&[det("7D", 0.9, 492.0, HOLE_Y)]).is_empty());
        assert!(codes(&[det("7D", 0.9, 757.0, HOLE_Y)]).is_empty());
        // it may belong to either side, so it vetoes a clean card in either
        for x in [520.0, 700.0] {
            let dets = [det("7D", 0.9, 628.0, HOLE_Y), det("JH", 0.9, x, HOLE_Y)];
            assert!(codes(&dets).is_empty(), "{x}");
        }
    }

    #[test]
    fn every_abstention_is_reported() {
        let abstained = |dets: &[Detection]| assign(dets, &cfg(), ACCEPT).abstained;
        assert!(abstained(&[]).is_empty());
        assert!(abstained(&[det("JH", 0.9, 595.0, HOLE_Y)]).is_empty());
        // too weak, too close to an edge, and two places claiming one card
        assert_eq!(abstained(&[det("JH", 0.3, 595.0, HOLE_Y)]), ["hole1"]);
        assert_eq!(
            abstained(&[det("JH", 0.9, 628.0, HOLE_Y)]),
            ["hole1", "hole2"]
        );
        let twice = [
            det("JH", 0.7, 595.0, HOLE_Y),
            det("JH", 0.9, 440.0, BOARD_Y),
        ];
        assert_eq!(abstained(&twice), ["hole1"]);
    }

    #[test]
    fn insane_bands_are_refused() {
        assert_eq!(check_bands(&cfg()), Ok(()));
        for hole in [
            [-1, 540, 280, 90],
            [500, -1, 280, 90],
            [500, 540, 0, 90],
            [500, 540, 280, 0],
            [500, 540, 2 * MIN_COLUMN - 1, 90],
            [500, 300, 280, 90], // across the board band
        ] {
            let bad = BandCfg {
                hole_band: hole,
                ..cfg()
            };
            assert!(check_bands(&bad).is_err(), "{hole:?}");
        }
        let no_slots = BandCfg {
            board_slots: vec![],
            ..cfg()
        };
        assert!(check_bands(&no_slots).is_err());
    }

    #[test]
    fn bands_must_lie_inside_the_frame() {
        assert!(cfg().fits(1280, 800));
        assert!(cfg().fits(880, 630));
        assert!(!cfg().fits(879, 800));
        assert!(!cfg().fits(1280, 629));
    }

    #[test]
    fn abstains_below_threshold() {
        let dets = [det("JH", 0.3, 595.0, HOLE_Y), det("7D", 0.8, 658.0, HOLE_Y)];
        assert_eq!(codes(&dets), want(&[("hole2", "7d")]));
    }

    #[test]
    fn ignores_detection_outside_bands() {
        let dets = [det("AS", 0.99, 100.0, 100.0), det("JH", 0.8, 595.0, HOLE_Y)];
        assert_eq!(codes(&dets), want(&[("hole1", "Jh")]));
    }

    #[test]
    fn dedups_duplicate_code() {
        // two places
        let dets = [
            det("JH", 0.7, 595.0, HOLE_Y),
            det("JH", 0.9, 440.0, BOARD_Y),
        ];
        assert_eq!(codes(&dets), want(&[("board1", "Jh")]));
        // one place seen twice: one card, not two slots
        let dets = [
            det("JH", 0.7, 596.0, HOLE_Y),
            det("JH", 0.9, 595.0, HOLE_Y),
            det("7D", 0.8, 658.0, HOLE_Y),
        ];
        assert_eq!(codes(&dets), want(&[("hole1", "Jh"), ("hole2", "7d")]));
        assert_eq!(
            assign(&dets, &cfg(), ACCEPT).read[0].1.rank_confidence,
            f64::from(0.9f32)
        );
    }

    #[test]
    fn abstains_on_both_of_an_equally_confident_duplicate() {
        let dets = [det("JH", 0.8, 595.0, HOLE_Y), det("JH", 0.8, 658.0, HOLE_Y)];
        assert!(codes(&dets).is_empty());
    }

    #[test]
    fn abstains_on_overlapping_conflicting_labels() {
        let dets = [det("JH", 0.9, 595.0, HOLE_Y), det("JD", 0.6, 596.0, HOLE_Y)];
        assert!(codes(&dets).is_empty());
        let dets = [
            det("JH", 0.9, 595.0, HOLE_Y),
            det("JD", 0.6, 596.0, HOLE_Y),
            det("7D", 0.8, 658.0, HOLE_Y),
        ];
        assert_eq!(codes(&dets), want(&[("hole2", "7d")]));
    }

    #[test]
    fn abstains_on_both_slots_when_a_conflict_straddles_their_columns() {
        // centres 639 and 641, either side of the hole columns' edge at 640
        let dets = [det("JH", 0.9, 628.0, HOLE_Y), det("JD", 0.6, 630.0, HOLE_Y)];
        assert!(codes(&dets).is_empty());
        // the same card seen on both sides: which column it is in is still a guess
        let dets = [det("JH", 0.9, 628.0, HOLE_Y), det("JH", 0.6, 630.0, HOLE_Y)];
        assert!(codes(&dets).is_empty());
    }

    #[test]
    fn more_dets_than_slots() {
        // two different cards in hole1's column, however far apart and however weak one is
        let dets = [
            det("2C", 0.3, 520.0, HOLE_Y),
            det("JH", 0.8, 595.0, HOLE_Y),
            det("7D", 0.78, 658.0, HOLE_Y),
        ];
        assert_eq!(codes(&dets), want(&[("hole2", "7d")]));
    }

    /// The ACR board as measured on a run-it-twice hand: the shared flop stays in the board row
    /// (index centres at y 343) and the two turns and rivers are stacked above (284) and below
    /// (404) it. The lower ones fall inside the board band.
    fn rit_cfg() -> BandCfg {
        BandCfg {
            hole_band: [594, 548, 134, 72],
            board_band: [428, 312, 425, 120],
            ..cfg()
        }
    }

    /// A card index box of the measured size around `(x, y)`.
    fn index(label: &str, x: f32, y: f32) -> Detection {
        Detection {
            label: label.into(),
            bbox: [x - 14.0, y - 29.0, x + 14.0, y + 29.0],
            conf: 0.96,
        }
    }

    fn flop() -> Vec<Detection> {
        vec![
            index("7H", 442.0, 343.0),
            index("4S", 527.0, 344.0),
            index("9H", 612.0, 343.0),
        ]
    }

    /// Nothing on the board is read and all its slots are reported unread.
    fn assert_board_abstains(dets: &[Detection]) {
        let got = assign(dets, &rit_cfg(), ACCEPT);
        assert!(got.mixed_board);
        assert!(got.read.iter().all(|(slot, _)| slot.starts_with("hole")));
        for slot in &rit_cfg().board_slots {
            let n = got.abstained.iter().filter(|s| *s == slot).count();
            assert_eq!(n, 1, "{slot}");
        }
    }

    #[test]
    fn a_second_runout_abstains_the_whole_board() {
        let (two, eight) = (index("2H", 697.0, 284.0), index("8S", 782.0, 286.0));
        let (five, seven) = (index("5C", 697.0, 404.0), index("7C", 782.0, 404.0));
        // the hand as it was dealt: first turn, first river, second turn, second river
        let mut dets = flop();
        for card in [&two, &eight, &five, &seven] {
            dets.push(card.clone());
            assert_board_abstains(&dets);
        }
        // the lower row is out of line with the flop, whether or not the upper one is seen
        let mut dets = flop();
        dets.push(five.clone());
        assert_board_abstains(&dets);
        // two whole rows, neither shared, and the upper one is above the band
        assert_board_abstains(&[index("2H", 442.0, 284.0), index("5C", 442.0, 404.0)]);
        // the hero's cards are still read
        let mut dets = flop();
        dets.extend([five, two, index("AS", 627.0, 575.0)]);
        let got = assign(&dets, &rit_cfg(), ACCEPT);
        assert_eq!(got.read.len(), 1);
        assert_eq!(got.read[0].0, "hole1");
    }

    #[test]
    fn a_second_row_seen_only_weakly_still_abstains() {
        let mut dets = flop();
        dets.push(Detection {
            conf: 0.3,
            ..index("2H", 697.0, 284.0)
        });
        assert_board_abstains(&dets);
    }

    #[test]
    fn one_row_is_not_taken_for_two_runouts() {
        let mut dets = flop();
        dets.extend([index("2H", 697.0, 345.0), index("8S", 782.0, 341.0)]);
        // other players' shown cards, beside and below the board, and the hero's
        dets.extend([
            index("10H", 308.0, 536.0),
            index("QD", 865.0, 536.0),
            index("KD", 700.0, 120.0),
            index("AS", 627.0, 575.0),
        ]);
        for n in [3, 4, 5] {
            let mut board = dets[..n].to_vec();
            board.extend_from_slice(&dets[5..]);
            let got = assign(&board, &rit_cfg(), ACCEPT);
            assert!(!got.mixed_board, "{n}");
            let on_board = got.read.iter().filter(|r| r.0.starts_with("board"));
            assert_eq!(on_board.count(), n);
        }
    }

    #[test]
    fn zero_detections_empty() {
        assert!(codes(&[]).is_empty());
    }

    #[test]
    fn label_parse() {
        assert_eq!(parse_label("10C"), Some(("10", "clubs")));
        assert_eq!(parse_label("AH"), Some(("A", "hearts")));
        assert_eq!(parse_label("TD"), Some(("10", "diamonds")));
        assert_eq!(parse_label("2S"), Some(("2", "spades")));
        for bad in ["", "A", "1H", "11H", "AX", "AHH", "ah", "A♥"] {
            assert_eq!(parse_label(bad), None, "{bad:?}");
        }
    }
}
