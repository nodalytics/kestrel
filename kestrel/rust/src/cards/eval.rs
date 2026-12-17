//! Seven-card hand ranks, numbered as PokerHandEvaluator (Henry Lee) numbers them, and Cactus Kev before it: 1 is a
//! royal flush and 7462 the worst high card, one number for each of the 7462 classes of five-card hands. Kestrel only
//! compares ranks (lower is better, equal ties), but the numbers are the C library's too, so recorded ranks do not
//! change. Cards are rank * 4 + suit, rank 0 a deuce and 12 an ace.
//!
//! The classes, best first: straight flushes 1-10, four of a kind 11-166, full houses 167-322, flushes 323-1599,
//! straights 1600-1609, three of a kind 1610-2467, two pair 2468-3325, one pair 3326-6185, high cards 6186-7462; within
//! each, ordered by the ranks that decide it, highest first. Computed directly from rank counts and suit masks.

use std::sync::OnceLock;

/// C(n, k) for n < 13, k <= 5
const fn choose(n: u32, k: u32) -> u32 {
    if k > n {
        return 0;
    }
    let mut r = 1u32;
    let mut i = 0;
    while i < k {
        r = r * (n - i) / (i + 1);
        i += 1;
    }
    r
}

/// the 10 straights as rank masks, ace-high first (the wheel, five-high, last)
const STRAIGHTS: [u16; 10] = [
    0x1f00, 0x0f80, 0x07c0, 0x03e0, 0x01f0, 0x00f8, 0x007c, 0x003e, 0x001f, 0x100f,
];

/// the straight in a rank mask: 0 for ace-high ... 9 for the wheel
fn straight(mask: u16) -> Option<u32> {
    STRAIGHTS
        .iter()
        .position(|&s| mask & s == s)
        .map(|k| k as u32)
}

/// for every 5-rank mask that is not a straight, its place among them, best first (flushes and high cards)
fn five_ranks() -> &'static [u16] {
    static T: OnceLock<Vec<u16>> = OnceLock::new();
    T.get_or_init(|| {
        let mut masks: Vec<u16> = (0u16..1 << 13)
            .filter(|m| m.count_ones() == 5 && !STRAIGHTS.contains(m))
            .collect();
        masks.sort_unstable_by(|a, b| b.cmp(a)); // numeric order of a mask is the order of its ranks, top down
        let mut t = vec![u16::MAX; 1 << 13];
        for (k, &m) in masks.iter().enumerate() {
            t[m as usize] = k as u16;
        }
        t
    })
}

/// the place of a set of k kicker ranks among all k-sets of the 13 - skip.len() ranks left, best first
fn kickers(mask: u16, skip: &[u32], k: u32) -> u32 {
    let n = 13 - skip.len() as u32;
    let mut colex = 0u32; // the combinatorial number system: the set's place in ascending order
    let mut i = 0u32;
    for r in 0..13u32 {
        if mask >> r & 1 == 0 {
            continue;
        }
        let below = r - skip.iter().filter(|&&s| s < r).count() as u32; // the rank among those not skipped
        i += 1;
        colex += choose(below, i);
    }
    choose(n, k) - 1 - colex
}

/// the top n set bits of a mask
fn top(mut mask: u16, n: u32) -> u16 {
    while mask.count_ones() > n {
        mask &= mask - 1; // drop the lowest
    }
    mask
}

fn high(mask: u16) -> u32 {
    15 - mask.leading_zeros()
}

/// the rank class of seven cards (or five or six: any count from 5 to 7)
pub fn evaluate(cards: &[u8]) -> u32 {
    let mut by_suit = [0u16; 4];
    let mut count = [0u8; 13];
    for &c in cards {
        let (r, s) = (c >> 2, c & 3);
        by_suit[s as usize] |= 1 << r;
        count[r as usize] += 1;
    }
    if let Some(&fm) = by_suit.iter().find(|m| m.count_ones() >= 5) {
        // a flush rules out four of a kind and a full house with seven cards
        if let Some(s) = straight(fm) {
            return 1 + s;
        }
        return 323 + five_ranks()[top(fm, 5) as usize] as u32;
    }
    let (mut quads, mut trips, mut pairs, mut any) = (0u16, 0u16, 0u16, 0u16);
    for (r, &n) in count.iter().enumerate() {
        let bit = 1u16 << r;
        match n {
            4 => quads |= bit,
            3 => trips |= bit,
            2 => pairs |= bit,
            _ => {}
        }
        if n > 0 {
            any |= bit;
        }
    }
    if quads != 0 {
        let q = high(quads);
        let k = high(any & !(1 << q));
        return 11 + (12 - q) * 12 + kickers(1 << k, &[q], 1);
    }
    if trips != 0 && (trips.count_ones() >= 2 || pairs != 0) {
        let t = high(trips);
        let p = high((trips & !(1 << t)) | pairs);
        return 167 + (12 - t) * 12 + kickers(1 << p, &[t], 1);
    }
    if let Some(s) = straight(any) {
        return 1600 + s;
    }
    if trips != 0 {
        let t = high(trips);
        return 1610 + (12 - t) * 66 + kickers(top(any & !(1 << t), 2), &[t], 2);
    }
    if pairs.count_ones() >= 2 {
        let p1 = high(pairs);
        let p2 = high(pairs & !(1 << p1));
        let before: u32 = (p1 + 1..13).sum::<u32>() + (p1 - 1 - p2); // the pairs of pairs ranked above
        let k = high(any & !(1 << p1) & !(1 << p2));
        let (lo, hi) = (p1.min(p2), p1.max(p2));
        return 2468 + before * 11 + kickers(1 << k, &[lo, hi], 1);
    }
    if pairs != 0 {
        let p = high(pairs);
        return 3326 + (12 - p) * 220 + kickers(top(any & !(1 << p), 3), &[p], 3);
    }
    6186 + five_ranks()[top(any, 5) as usize] as u32
}

/// the rank of seven cards (lower is better), as PokerHandEvaluator's evaluate_7cards
pub fn evaluate_7cards(a: u8, b: u8, c: u8, d: u8, e: u8, f: u8, g: u8) -> u32 {
    evaluate(&[a, b, c, d, e, f, g])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(s: &str) -> u8 {
        let r = "23456789TJQKA".find(&s[..1]).unwrap() as u8;
        let u = "cdhs".find(&s[1..2]).unwrap() as u8;
        r * 4 + u
    }
    fn ev(h: &str) -> u32 {
        evaluate(&h.split(' ').map(card).collect::<Vec<_>>())
    }

    #[test]
    fn the_ends_of_each_class() {
        assert_eq!(ev("As Ks Qs Js Ts 2c 3d"), 1);
        assert_eq!(ev("5h 4h 3h 2h Ah Kc Kd"), 10);
        assert_eq!(ev("Ac Ad Ah As Kc 2d 3d"), 11);
        assert_eq!(ev("2c 2d 2h 2s 3c"), 166);
        assert_eq!(ev("Ac Ad Ah Kc Kd 2s 3s"), 167);
        assert_eq!(ev("2c 2d 2h 3c 3d 5s 7s"), 322);
        assert_eq!(ev("Ah Kh Qh Jh 9h 2c 3d"), 323);
        assert_eq!(ev("7h 5h 4h 3h 2h Kc Qd"), 1599);
        assert_eq!(ev("Ac Kd Qh Js Tc 2d 3h"), 1600);
        assert_eq!(ev("5c 4d 3h 2s Ac 9d 8h"), 1609);
        assert_eq!(ev("Ac Ad Ah Kc Qd 2s 3h"), 1610);
        assert_eq!(ev("2c 2d 2h 4c 3d"), 2467);
        assert_eq!(ev("Ac Ad Kh Kc Qd 2s 3h"), 2468);
        assert_eq!(ev("3c 3d 2h 2c 4d"), 3325);
        assert_eq!(ev("Ac Ad Kh Qc Jd 2s 3h"), 3326);
        assert_eq!(ev("2c 2d 5h 4c 3d"), 6185);
        assert_eq!(ev("Ac Kd Qh Jc 9d 2s 3h"), 6186);
        assert_eq!(ev("7c 5d 4h 3c 2d"), 7462);
    }

    #[test]
    fn every_class_once_over_every_five_cards() {
        let mut seen = vec![false; 7463];
        for a in 0..52u8 {
            for b in a + 1..52 {
                for c in b + 1..52 {
                    for d in c + 1..52 {
                        for e in d + 1..52 {
                            seen[evaluate(&[a, b, c, d, e]) as usize] = true;
                        }
                    }
                }
            }
        }
        assert_eq!(seen.iter().filter(|&&x| x).count(), 7462);
        assert!(!seen[0]);
    }
}
