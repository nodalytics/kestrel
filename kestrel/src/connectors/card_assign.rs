//! Assigns detected cards to table slots (hero hand, board) for the neural card reader.
//!
//! A wrong card in a slot costs money and an empty slot does not, so everything doubtful abstains.

use super::card_detect::{iou, Detection};
use super::card_vision::RecognizedCard;

/// A screen rect `[x, y, w, h]` in frame pixels, as connector specs write them.
pub type Rect = [i32; 4];

/// Where the two card groups sit on the frame, and the slot names each fills from left to right.
#[derive(Debug, Clone)]
pub struct BandCfg {
    pub hole_band: Rect,
    pub board_band: Rect,
    pub hole_slots: Vec<String>,
    pub board_slots: Vec<String>,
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
    /// `None` when the detections name different cards, or one has a label that is not a card. The
    /// spot still takes its place in the row, so the cards right of it do not shift left.
    card: Option<(&'a str, &'static str)>,
}

impl Spot<'_> {
    fn centre(&self) -> (f32, f32) {
        let [x1, y1, x2, y2] = self.best.bbox;
        ((x1 + x2) / 2.0, (y1 + y2) / 2.0)
    }

    fn is_in(&self, [x, y, w, h]: Rect) -> bool {
        let (cx, cy) = self.centre();
        let within = |v: f32, from: i32, len: i32| v >= from as f32 && v < (from + len) as f32;
        within(cx, x, w) && within(cy, y, h)
    }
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
            Some(Spot { best, card })
        })
        .collect()
}

/// The confidently read cards as `(slot, card)`, hole slots first. A slot left out is unread.
///
/// Within a band the cards fill the slots from left to right; if there are more cards than slots the
/// least confident are dropped first. A card seen in two places is kept only where it is more
/// confident. Pass detections from below `conf_accept` too: a weak card keeps its place in the row,
/// whereas one missing altogether lets the cards right of it move left. An empty result means
/// nothing was read, not that there are no cards.
pub fn assign(
    dets: &[Detection],
    cfg: &BandCfg,
    conf_accept: f32,
) -> Vec<(String, RecognizedCard)> {
    let spots = collapse(dets);
    let mut read: Vec<(&String, (&str, &str), f32)> = Vec::new();
    for (band, slots) in [
        (cfg.hole_band, &cfg.hole_slots),
        (cfg.board_band, &cfg.board_slots),
    ] {
        let mut row: Vec<&Spot> = spots.iter().filter(|s| s.is_in(band)).collect();
        row.sort_by(|a, b| b.best.conf.total_cmp(&a.best.conf));
        row.truncate(slots.len());
        row.sort_by(|a, b| a.centre().0.total_cmp(&b.centre().0));
        read.extend(slots.iter().zip(row).filter_map(|(slot, spot)| {
            let card = spot.card.filter(|_| spot.best.conf >= conf_accept)?;
            Some((slot, card, spot.best.conf))
        }));
    }
    read.iter()
        .enumerate()
        .filter(|&(i, &(_, card, conf))| {
            // on an exact tie there is no telling which is right, so both go
            read.iter()
                .enumerate()
                .all(|(j, other)| i == j || other.1 != card || other.2 < conf)
        })
        .map(|(_, &(slot, (rank, suit), conf))| {
            let card = RecognizedCard {
                rank: Some(rank.to_string()),
                suit: Some(suit.to_string()),
                rank_confidence: f64::from(conf),
                suit_confidence: f64::from(conf),
            };
            (slot.clone(), card)
        })
        .collect()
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
        let (_, first) = &assign(&dets, &cfg(), ACCEPT)[0];
        assert_eq!(first.rank_confidence, f64::from(0.80f32));
        assert_eq!(first.suit_confidence, f64::from(0.80f32));
    }

    #[test]
    fn assigns_full_board_by_x() {
        let dets = [
            det("5S", 0.9, 640.0, BOARD_Y),
            det("AH", 0.9, 440.0, BOARD_Y),
            det("9C", 0.9, 740.0, BOARD_Y),
            det("KD", 0.9, 540.0, BOARD_Y),
            det("10C", 0.9, 690.0, BOARD_Y),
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
    fn abstains_below_threshold() {
        // the weak card keeps its place: the one right of it must not move into hole1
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
            det("JH", 0.9, 540.0, BOARD_Y),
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
            assign(&dets, &cfg(), ACCEPT)[0].1.rank_confidence,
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
        // the doubtful card keeps its place: the one right of it stays hole2
        let dets = [
            det("JH", 0.9, 595.0, HOLE_Y),
            det("JD", 0.6, 596.0, HOLE_Y),
            det("7D", 0.8, 658.0, HOLE_Y),
        ];
        assert_eq!(codes(&dets), want(&[("hole2", "7d")]));
    }

    #[test]
    fn more_dets_than_slots() {
        // a weak stray box left of the hand must not push the real cards along
        let dets = [
            det("2C", 0.3, 520.0, HOLE_Y),
            det("JH", 0.8, 595.0, HOLE_Y),
            det("7D", 0.78, 658.0, HOLE_Y),
        ];
        assert_eq!(codes(&dets), want(&[("hole1", "Jh"), ("hole2", "7d")]));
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
