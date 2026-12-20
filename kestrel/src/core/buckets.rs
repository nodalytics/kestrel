//! Card buckets, ported from `buckets.cpp`: a hand's preflop class, or its flop, turn or river bucket from the data
//! pack. Suit-isomorphic indexing per street into the pack's bucket files; on the river, when the pack has no river
//! buckets, the hand's strength against every opponent hand, cut at the pack's equal-population points
//! (`river_cuts.f32`).

use std::path::Path;
use std::sync::OnceLock;

use crate::cards::eval::evaluate_7cards;
use crate::cards::index::HandIndexer;

pub struct Buckets {
    pre: HandIndexer,
    flop: HandIndexer,
    turn: HandIndexer,
    river: HandIndexer,
    fb: Vec<u16>,
    tb: Vec<u16>,
    rb: Vec<u16>,
    rcut: Vec<f32>,
}

/// a street's buckets, u16 if the pack has them, else u8; empty if neither file is there or one cannot be read
fn load(dir: &Path, street: &str) -> Vec<u16> {
    if let Ok(b) = std::fs::read(dir.join(format!("{street}_buckets.u16"))) {
        return b
            .chunks(2)
            .filter(|c| c.len() == 2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
    }
    match std::fs::read(dir.join(format!("{street}_buckets.u8"))) {
        Ok(b) => b.into_iter().map(u16::from).collect(),
        Err(_) => Vec::new(),
    }
}

impl Buckets {
    /// as buckets_init: an error if the pack has no flop or turn buckets, or neither river buckets nor cut points
    pub fn load(dir: &Path) -> Result<Buckets, String> {
        let (fb, tb, rb) = (load(dir, "flop"), load(dir, "turn"), load(dir, "river"));
        let mut rcut = Vec::new();
        if rb.is_empty() {
            if let Ok(b) = std::fs::read(dir.join("river_cuts.f32")) {
                rcut = b
                    .chunks(4)
                    .filter(|c| c.len() == 4)
                    .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                    .collect();
            }
        }
        if fb.is_empty() || tb.is_empty() || (rb.is_empty() && rcut.is_empty()) {
            return Err(format!("no blueprint buckets in {}", dir.display()));
        }
        let ix = |c: &[u8]| HandIndexer::new(c).ok_or("hand indexer init failed".to_string());
        Ok(Buckets {
            pre: ix(&[2])?,
            flop: ix(&[2, 3])?,
            turn: ix(&[2, 4])?,
            river: ix(&[2, 5])?,
            fb,
            tb,
            rb,
            rcut,
        })
    }

    /// the river bucket from hand strength: wins + half the ties against all opponent hands, as a float, cut
    /// every two-card holding's river bucket on one board, by combos() order (-1 where it uses a board card): what
    /// bucket_of gives one by one, with each holding ranked once instead of once per opponent (the same counts, so the
    /// same buckets)
    pub fn river_buckets(&self, board: &[i32; 5]) -> Vec<i32> {
        let cs = super::headsup::combos();
        let mut on = [false; 52];
        for &x in board {
            on[x as usize] = true;
        }
        let free: Vec<usize> = (0..cs.len())
            .filter(|&k| !on[cs[k][0] as usize] && !on[cs[k][1] as usize])
            .collect();
        let mut out = vec![-1i32; cs.len()];
        if !self.rb.is_empty() || free.is_empty() {
            for &k in &free {
                out[k] = self.bucket_of(&[
                    cs[k][0], cs[k][1], board[0], board[1], board[2], board[3], board[4],
                ]);
            }
            return out;
        }
        let b: Vec<u8> = board.iter().map(|&x| x as u8).collect();
        let rank: Vec<u32> = free
            .iter()
            .map(|&k| evaluate_7cards(cs[k][0] as u8, cs[k][1] as u8, b[0], b[1], b[2], b[3], b[4]))
            .collect();
        for (i, &k) in free.iter().enumerate() {
            let (h, me) = (cs[k], rank[i]);
            let mut win = 0.0f64;
            let mut n = 0u32;
            for (j, &o) in free.iter().enumerate() {
                let op = cs[o];
                if op[0] == h[0] || op[0] == h[1] || op[1] == h[0] || op[1] == h[1] {
                    continue;
                }
                let r = rank[j];
                win += if me < r {
                    1.0
                } else if me == r {
                    0.5
                } else {
                    0.0
                };
                n += 1;
            }
            let hs = (win / n as f64) as f32;
            let bk = self.rcut.partition_point(|&x| x < hs);
            out[k] = bk.min(self.rcut.len() - 1) as i32;
        }
        out
    }

    /// a river board's holdings ranked once, so each seat's bucket is a lookup (river_from_hs ranks all 990
    /// opponent holdings again for every seat); None when the pack has river buckets or the board is not five cards
    pub fn river_board(&self, board: &[i32; 5]) -> Option<RiverBoard> {
        let mut on = [false; 52];
        for &x in board {
            if !(0..52).contains(&x) || on[x as usize] || !self.rb.is_empty() {
                return None;
            }
            on[x as usize] = true;
        }
        let b = board.map(|x| x as u8);
        let free: Vec<u8> = (0..52u8).filter(|&c| !on[c as usize]).collect();
        let mut rank = vec![u32::MAX; 52 * 52];
        let mut sorted = Vec::with_capacity(free.len() * (free.len() - 1) / 2);
        for (i, &a) in free.iter().enumerate() {
            for &c in &free[i + 1..] {
                let r = evaluate_7cards(a, c, b[0], b[1], b[2], b[3], b[4]);
                rank[a as usize * 52 + c as usize] = r;
                rank[c as usize * 52 + a as usize] = r;
                sorted.push(r);
            }
        }
        sorted.sort_unstable();
        Some(RiverBoard {
            on,
            free,
            rank,
            sorted,
        })
    }

    /// as bucket_of on the hole cards and the board: the same count of wins and ties, so the same bits
    pub fn river_bucket(&self, rb: &RiverBoard, hole: [i32; 2]) -> i32 {
        let [h1, h2] = hole;
        if !(0..52).contains(&h1)
            || !(0..52).contains(&h2)
            || h1 == h2
            || rb.on[h1 as usize]
            || rb.on[h2 as usize]
        {
            return -1;
        }
        let (h1, h2) = (h1 as usize, h2 as usize);
        let me = rb.rank[h1 * 52 + h2];
        let lo = rb.sorted.partition_point(|&r| r < me);
        let hi = rb.sorted.partition_point(|&r| r <= me);
        let (mut gt, mut eq, mut n) = (rb.sorted.len() - hi, hi - lo, rb.sorted.len());
        // the holdings that share a card with ours are not opponents: (h1, c) for every c, then (h2, c) but h1
        let shared = rb
            .free
            .iter()
            .map(|&c| (h1, c as usize))
            .filter(|&(_, c)| c != h1);
        let shared = shared.chain(
            rb.free
                .iter()
                .map(|&c| (h2, c as usize))
                .filter(|&(_, c)| c != h1 && c != h2),
        );
        for (h, c) in shared {
            let r = rb.rank[h * 52 + c];
            n -= 1;
            if r > me {
                gt -= 1;
            } else if r == me {
                eq -= 1;
            }
        }
        // halves and whole numbers: exact in f64, the sum river_from_hs reaches in any order
        let win = gt as f64 + 0.5 * eq as f64;
        let hs = (win / n as f64) as f32;
        let bk = self.rcut.partition_point(|&x| x < hs);
        bk.min(self.rcut.len() - 1) as i32
    }

    fn river_from_hs(&self, c: &[u8; 7]) -> i32 {
        let mut used = [false; 52];
        for &x in c {
            used[x as usize] = true;
        }
        let me = evaluate_7cards(c[0], c[1], c[2], c[3], c[4], c[5], c[6]);
        let mut win = 0.0f64;
        let mut n = 0u32;
        for a in 0..52u8 {
            if used[a as usize] {
                continue;
            }
            for b in a + 1..52 {
                if used[b as usize] {
                    continue;
                }
                let op = evaluate_7cards(a, b, c[2], c[3], c[4], c[5], c[6]);
                win += if me < op {
                    1.0
                } else if me == op {
                    0.5
                } else {
                    0.0
                };
                n += 1;
            }
        }
        let hs = (win / n as f64) as f32;
        let bk = self.rcut.partition_point(|&x| x < hs); // std::lower_bound
        bk.min(self.rcut.len() - 1) as i32
    }

    /// as bucket_of: -1 unless the cards are 2, 5, 6 or 7 distinct cards in 0..52
    pub fn bucket_of(&self, cards: &[i32]) -> i32 {
        let n = cards.len();
        if n != 2 && n != 5 && n != 6 && n != 7 {
            return -1;
        }
        let mut c = [0u8; 7];
        let mut seen = [false; 52];
        for (i, &x) in cards.iter().enumerate() {
            if !(0..52).contains(&x) || seen[x as usize] {
                return -1;
            }
            seen[x as usize] = true;
            c[i] = x as u8;
        }
        match n {
            2 => self.pre.index_last(&c[..2]) as i32,
            5 => self.fb[self.flop.index_last(&c[..5]) as usize] as i32,
            6 => self.tb[self.turn.index_last(&c[..6]) as usize] as i32,
            _ if self.rb.is_empty() => self.river_from_hs(&c),
            _ => self.rb[self.river.index_last(&c) as usize] as i32,
        }
    }
}

/// Buckets::river_board's table
pub struct RiverBoard {
    on: [bool; 52],
    free: Vec<u8>,
    rank: Vec<u32>,
    sorted: Vec<u32>,
}

static GLOBAL: OnceLock<Buckets> = OnceLock::new();

/// load the pack's buckets once for the process, as the C++ buckets_init (later calls keep the first pack)
pub fn buckets_init(dir: &Path) -> Result<(), String> {
    if GLOBAL.get().is_some() {
        return Ok(());
    }
    let b = Buckets::load(dir)?;
    let _ = GLOBAL.set(b);
    Ok(())
}

/// the process's river buckets for every holding on one board (Buckets::river_buckets); all -1 before buckets_init
pub fn river_buckets(board: &[i32; 5]) -> Vec<i32> {
    GLOBAL
        .get()
        .map_or_else(|| vec![-1; 1326], |b| b.river_buckets(board))
}

/// the process's Buckets::river_board; None before buckets_init
pub fn river_board(board: &[i32; 5]) -> Option<RiverBoard> {
    GLOBAL.get().and_then(|b| b.river_board(board))
}

/// the process's Buckets::river_bucket: as bucket_of on the two cards and the table's board
pub fn river_bucket(rb: &RiverBoard, hole: [i32; 2]) -> i32 {
    GLOBAL.get().map_or(-1, |b| b.river_bucket(rb, hole))
}

/// the process's buckets, as the C++ bucket_of: -1 before buckets_init
pub fn bucket_of(cards: &[i32]) -> i32 {
    GLOBAL.get().map_or(-1, |b| b.bucket_of(cards))
}
