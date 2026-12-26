//! One heads-up hand as the blueprint plays it: blinds 50/100, both seats `stack` deep (a pack's `depth()`: 20000 for
//! the 200bb pack, 2000 for a 20bb one), seat 0 the
//! button and small blind. The caller decides each move, so a seat can be a pack or a person; used by the duel tool
//! and the heads-up practice table.

use crate::cards::eval::evaluate;
use crate::core::headsup::{HUAction, HUSpot};

const BOARD_N: [usize; 4] = [0, 3, 4, 5];

/// a hand's end: seat 0's winnings in chips, the actions per street, the cards dealt to the board, and whether it
/// went to a showdown
pub struct HandEnd {
    pub seat0: i64,
    pub streets: Vec<Vec<HUAction>>,
    pub board_n: usize,
    pub showdown: bool,
}

/// a seat's move at a spot: (kind, to), or None to stop the hand
pub type Decide<'a> = dyn FnMut(usize, &HUSpot) -> Option<(u8, i64)> + 'a;

/// plays one hand on `cards` (four hole cards, seat 0's first, then five board cards). `decide` gets the seat to act
/// and its spot and returns (kind, to): b'f' fold, b'k' check or call, b'b' bet or raise to `to`; None stops the hand
/// (the table is stopping). `acted` sees each action once it is applied, with the spot it was chosen in
pub fn play_hand(
    cards: &[i32],
    stack: i64,
    decide: &mut Decide,
    acted: &mut dyn FnMut(usize, &HUAction, &HUSpot),
) -> Option<HandEnd> {
    let hole = [[cards[0], cards[1]], [cards[2], cards[3]]];
    let board_all = &cards[4..9];
    let mut put = [0i64; 2]; // chips in the pot from earlier streets
    let mut streets: Vec<Vec<HUAction>> = vec![];
    for (si, &nb) in BOARD_N.iter().enumerate() {
        let mut bets = if si == 0 { [50i64, 100] } else { [0, 0] };
        streets.push(vec![]);
        let all_in = (0..2).any(|p| put[p] + bets[p] >= stack); // deal the rest without betting
        let mut p = if si == 0 { 0 } else { 1 };
        let mut raise_by = 100i64;
        while !all_in && streets[si].len() < 1000 {
            let (me, them) = (p, 1 - p);
            let my_left = stack - put[me] - bets[me];
            let their_left = stack - put[them] - bets[them];
            let facing = bets[them] > bets[me];
            let max_to = bets[me] + my_left;
            let can_raise = their_left > 0 && max_to > bets[them];
            let min_to = (bets[them] + raise_by).min(max_to);
            let spot = HUSpot {
                streets: streets.clone(),
                me: me as i32,
                hole: hole[me],
                board: board_all[..nb].to_vec(),
                min_to,
                max_to,
                can_raise,
                facing,
                pot: put[0] + put[1] + bets[0] + bets[1],
                my_bet: bets[me],
                their_bet: bets[them],
                my_stack: my_left,
                their_stack: their_left,
            };
            let (mut kind, to) = decide(me, &spot)?;
            if kind == b'f' && !facing {
                kind = b'k';
            }
            if kind == b'b' && !can_raise {
                kind = b'k';
            }
            let act = match kind {
                b'f' => HUAction {
                    player: me as i32,
                    kind: b'f',
                    to: bets[me],
                },
                b'b' => {
                    let to = to.clamp(min_to, max_to);
                    raise_by = raise_by.max(to - bets[them]);
                    bets[me] = to;
                    HUAction {
                        player: me as i32,
                        kind: b'b',
                        to,
                    }
                }
                _ => {
                    bets[me] = bets[them].min(bets[me] + my_left);
                    HUAction {
                        player: me as i32,
                        kind: if facing { b'c' } else { b'k' },
                        to: bets[me],
                    }
                }
            };
            streets[si].push(act);
            acted(me, &act, &spot);
            if act.kind == b'f' {
                // the folder loses what it put in; the winner's uncalled excess comes back
                let lost = put[me] + bets[me];
                return Some(HandEnd {
                    seat0: if me == 0 { -lost } else { lost },
                    streets,
                    board_n: nb,
                    showdown: false,
                });
            }
            let n = streets[si].len();
            if (act.kind == b'k' || act.kind == b'c') && n >= 2 {
                break;
            }
            p = them;
        }
        let matched = bets[0].min(bets[1]);
        put[0] += matched;
        put[1] += matched;
    }
    Some(HandEnd {
        seat0: put[0].min(put[1]) * showdown(hole, board_all),
        streets,
        board_n: 5,
        showdown: true,
    })
}

/// +1 when seat 0's hand is stronger, -1 when seat 1's, 0 for a split. evaluate() gives the stronger hand the
/// smaller number (as luck.rs and the bucket strengths read it)
pub fn showdown(hole: [[i32; 2]; 2], board: &[i32]) -> i64 {
    let rank = |h: [i32; 2]| {
        let cs: Vec<u8> = h.iter().chain(board).map(|&c| c as u8).collect();
        evaluate(&cs)
    };
    match rank(hole[0]).cmp(&rank(hole[1])) {
        std::cmp::Ordering::Less => 1,
        std::cmp::Ordering::Greater => -1,
        std::cmp::Ordering::Equal => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::headsup::card_from;

    const STACK: i64 = 20000;

    fn cards(s: &[&str]) -> Vec<i32> {
        s.iter().map(|c| card_from(c).unwrap()).collect()
    }

    #[test]
    fn the_stronger_hand_wins_the_showdown() {
        let b = cards(&["2c", "7d", "9h", "Js", "Kd"]);
        let aces = [card_from("As").unwrap(), card_from("Ah").unwrap()];
        let junk = [card_from("3c").unwrap(), card_from("4d").unwrap()];
        assert_eq!(showdown([aces, junk], &b), 1);
        assert_eq!(showdown([junk, aces], &b), -1);
        assert_eq!(showdown([aces, aces], &b), 0);
    }

    #[test]
    fn a_hand_checked_down_pays_the_blinds_to_the_better_hand() {
        // seat 0 calls the big blind, then both check every street: 100 each in, aces win it
        let deck = cards(&["As", "Ah", "3c", "4d", "2c", "7d", "9h", "Js", "Kd"]);
        let end = play_hand(&deck, STACK, &mut |_, _| Some((b'k', 0)), &mut |_, _, _| {}).unwrap();
        assert!(end.showdown);
        assert_eq!(end.seat0, 100);
        assert_eq!(end.streets.len(), 4);
    }

    #[test]
    fn a_fold_loses_what_the_folder_put_in() {
        // the button raises to 300, the big blind folds: the button wins the big blind's 100
        let deck = cards(&["As", "Ah", "3c", "4d", "2c", "7d", "9h", "Js", "Kd"]);
        let mut first = true;
        let end = play_hand(
            &deck,
            STACK,
            &mut |_, _| {
                let a = if first { (b'b', 300) } else { (b'f', 0) };
                first = false;
                Some(a)
            },
            &mut |_, _, _| {},
        )
        .unwrap();
        assert!(!end.showdown);
        assert_eq!(end.seat0, 100);
    }
}
