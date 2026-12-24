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
    /// Whether the spot counts towards column `i` of `n` in `band`. A card sits where its best
    /// detection is; a disputed one counts wherever any of its detections is, so a dispute across
    /// a column edge leaves both slots unread.
    fn occupies(&self, band: Rect, n: usize, i: usize) -> bool {
        match self.card {
            Some(_) => column(self.best, band, n) == Some(i),
            None => self.seen.iter().any(|d| column(d, band, n) == Some(i)),
        }
    }
}

/// Which of `n` equal columns of the band holds the centre of the box, if it is in the band.
fn column(d: &Detection, [x, y, w, h]: Rect, n: usize) -> Option<usize> {
    let [x1, y1, x2, y2] = d.bbox;
    let (dx, dy) = ((x1 + x2) / 2.0 - x as f32, (y1 + y2) / 2.0 - y as f32);
    let inside = dx >= 0.0 && dx < w as f32 && dy >= 0.0 && dy < h as f32;
    (inside && n > 0).then(|| ((dx * n as f32 / w as f32) as usize).min(n - 1))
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

/// The confidently read cards as `(slot, card)`, hole slots first. A slot left out is unread.
///
/// A card goes to the slot whose column holds its centre, so a missed card never moves another into
/// its slot. A slot with detections of different cards is left unread, however unsure some are. A
/// card seen in two places is kept only where it is more confident. Pass detections from below
/// `conf_accept` too, so that a weak second opinion can still veto a slot. An empty result means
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
            let card = here[0]
                .card
                .filter(|&card| here.iter().all(|s| s.card == Some(card)));
            if let Some(card) = card.filter(|_| best.conf >= conf_accept) {
                read.push((slot, card, best.conf));
            }
        }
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
        // left edge 632 is in hole1's column, centre 643 is in hole2's; the columns meet at 640
        let dets = [det("7D", 0.8, 632.0, HOLE_Y)];
        assert_eq!(codes(&dets), want(&[("hole2", "7d")]));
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
        // the same card seen on both sides is still one card
        let dets = [det("JH", 0.9, 628.0, HOLE_Y), det("JH", 0.6, 630.0, HOLE_Y)];
        assert_eq!(codes(&dets), want(&[("hole1", "Jh")]));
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
