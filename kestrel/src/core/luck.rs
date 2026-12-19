//! Luck-adjusted results for heads-up sessions where both hands are shown at the end (`luck.cpp`): AIVAT's chance-node
//! corrections in the unbiased form of research/scripts/aivat_lite.py, with exact equities.
//!   all-in      both all-in before the river: the result becomes its expectation, equity x pot - our chips
//!   pre-flop    a control variate on our pre-flop equity against their actual hand (mean exactly 0.5 whatever anyone
//!               plays), slope per position fitted on the other half of the hands
//!   board       for each flop, turn and river reached: pot at that street x (equity after - equity before), a
//!               martingale over the cards; its weight cross-fitted the same way

use serde_json::{json, Value};

use super::headsup::card_from;
use super::random::Mt64;
use crate::cards::eval::evaluate_7cards;
use crate::connectors::codec_acpc::tokens;

fn rank(h: [i32; 2], b: &[i32; 5]) -> u32 {
    evaluate_7cards(
        h[0] as u8, h[1] as u8, b[0] as u8, b[1] as u8, b[2] as u8, b[3] as u8, b[4] as u8,
    )
}

/// our equity (win 1, tie 1/2) against their hand on a partial board: every runout after the flop, 20,000 sampled
/// boards before it (it only feeds the control variate, where sampling noise cannot bias the estimate)
pub fn equity(h: [i32; 2], v: [i32; 2], board: &[i32]) -> f64 {
    let mut used = [false; 52];
    for c in [h[0], h[1], v[0], v[1]] {
        used[c as usize] = true;
    }
    for &c in board {
        used[c as usize] = true;
    }
    let mut deck: Vec<i32> = (0..52).filter(|&c| !used[c as usize]).collect();
    let mut b = [0i32; 5];
    b[..board.len()].copy_from_slice(board);
    let need = 5 - board.len();
    let n = deck.len();
    let mut win = 0.0f64;
    let score = |b: &[i32; 5]| {
        let (me, op) = (rank(h, b), rank(v, b));
        if me < op {
            1.0
        } else if me == op {
            0.5
        } else {
            0.0
        }
    };
    if need == 5 {
        // pre-flop: 20,000 random boards (sd of the estimate ~0.0035), seeded by the hands
        let seed = (h[0] as u64)
            .wrapping_mul(1000003)
            .wrapping_add((h[1] as u64).wrapping_mul(10007))
            .wrapping_add((v[0] as u64).wrapping_mul(101))
            .wrapping_add(v[1] as u64);
        let mut rng = Mt64::new(seed);
        for _ in 0..20000 {
            for k in 0..5 {
                // std::uniform_int_distribution<int>(k, n - 1)
                let j = k + rng.uniform_int((n - 1 - k) as u64) as usize;
                deck.swap(k, j);
                b[k] = deck[k];
            }
            win += score(&b);
        }
        return win / 20000.0;
    }
    if need == 0 {
        return score(&b);
    }
    // every runout: choose `need` cards from the deck in increasing order
    let mut idx: Vec<usize> = (0..need).collect();
    let mut count = 0u64;
    loop {
        for k in 0..need {
            b[5 - need + k] = deck[idx[k]];
        }
        win += score(&b);
        count += 1;
        let mut k = need as isize - 1;
        while k >= 0 && idx[k as usize] == n - need + k as usize {
            k -= 1;
        }
        if k < 0 {
            break;
        }
        let k = k as usize;
        idx[k] += 1;
        for j in k + 1..need {
            idx[j] = idx[j - 1] + 1;
        }
    }
    win / count as f64
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LuckHand {
    /// result in big blinds
    pub raw: f64,
    /// after the all-in correction
    pub adjusted: f64,
    /// pre-flop equity
    pub pre: f64,
    /// board-card luck term (big blinds)
    pub board: f64,
    pub pos: i32,
    pub allin: bool,
}

fn card(v: &Value) -> Result<i32, String> {
    card_from(
        v.as_str()
            .ok_or_else(|| format!("a card must be a string: {v}"))?,
    )
}

/// one hand from a log line (Kestrel: result_bb, their_hole; the Python Slumbot client: winnings_chips, slumbot_hole),
/// in an ACPC heads-up game: Ok(None) when their cards are not shown or the line does not hold together; Err where the
/// C++ throws (a malformed card, result or action)
pub fn luck_hand(r: &Value, big: i64, stack: i64) -> Result<Option<LuckHand>, String> {
    if big <= 0 {
        return Ok(None);
    }
    let theirs = if r.get("their_hole").is_some() {
        &r["their_hole"]
    } else {
        r.get("slumbot_hole").unwrap_or(&Value::Null)
    };
    let (Some(theirs), Some(hole)) = (theirs.as_array(), r.get("hole").and_then(Value::as_array))
    else {
        return Ok(None);
    };
    if theirs.len() != 2 {
        return Ok(None);
    }
    let me = [
        card(hole.first().unwrap_or(&Value::Null))?,
        card(hole.get(1).unwrap_or(&Value::Null))?,
    ];
    let op = [card(&theirs[0])?, card(&theirs[1])?];
    let mut board = vec![];
    if let Some(b) = r.get("board").and_then(Value::as_array) {
        for c in b {
            board.push(card(c)?);
        }
    }
    let Some(pos) = r
        .get("pos")
        .filter(|p| p.is_i64() || p.is_u64())
        .and_then(Value::as_i64)
    else {
        return Ok(None);
    };
    if board.len() > 5 {
        return Ok(None);
    }
    if pos != 0 && pos != 1 {
        return Ok(None);
    }
    let mut seen = [false; 52];
    for &c in me.iter().chain(op.iter()).chain(board.iter()) {
        if seen[c as usize] {
            return Ok(None);
        }
        seen[c as usize] = true;
    }
    let num = |k: &str| {
        r.get(k)
            .and_then(Value::as_f64)
            .ok_or_else(|| format!("{k} is not a number"))
    };
    let raw = if r.get("result_bb").is_some() {
        num("result_bb")?
    } else {
        num("winnings_chips")? / big as f64
    };
    let mut out = LuckHand {
        raw,
        adjusted: raw,
        pre: equity(me, op, &[]),
        board: 0.0,
        pos: pos as i32,
        allin: false,
    };
    // chips in per position and the street betting ended on (ACPC positions: 0 big blind, 1 small blind)
    let action = match r.get("action") {
        None => "",
        Some(a) => a.as_str().ok_or("action is not a string")?,
    };
    let st = tokens(action)?;
    if st.len() > 4 {
        return Ok(None);
    }
    let mut total = [0i64; 2];
    let mut pots = vec![];
    for (si, toks) in st.iter().enumerate() {
        pots.push(total[0] + total[1]);
        let mut street = if si == 0 { [big, big / 2] } else { [0, 0] };
        let mut last = if si == 0 { big } else { 0 };
        let mut actor = if si == 0 { 1 } else { 0 };
        for t in toks {
            if t.kind == b'b' {
                last = t.to;
                street[actor] = t.to;
            } else if t.kind == b'c' {
                street[actor] = last;
            }
            actor = 1 - actor;
        }
        total[0] += street[0];
        total[1] += street[1];
    }
    let last_street = st.iter().rposition(|s| !s.is_empty()).unwrap_or(0);
    const AT_STREET: [usize; 4] = [0, 3, 4, 5];
    if total[0] >= stack && total[1] >= stack {
        let nb = board.len().min(AT_STREET[last_street]);
        if nb < 5 {
            let eq = equity(me, op, &board[..nb]);
            out.adjusted =
                (eq * (total[0] + total[1]) as f64 - total[out.pos as usize] as f64) / big as f64;
            out.allin = true;
        }
    }
    if !out.allin {
        let mut prev = out.pre;
        for si in 1..=3 {
            let n = AT_STREET[si];
            if board.len() < n || si >= pots.len() {
                break;
            }
            let eq = equity(me, op, &board[..n]);
            out.board += pots[si] as f64 * (eq - prev) / big as f64;
            prev = eq;
        }
    }
    Ok(Some(out))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LuckEstimate {
    pub hands: i32,
    pub allin: i32,
    /// bb/100 and its standard error
    pub raw: f64,
    pub raw_se: f64,
    /// all three corrections
    pub adjusted: f64,
    pub adjusted_se: f64,
    pub variance_reduction: f64,
}

impl Default for LuckEstimate {
    fn default() -> Self {
        LuckEstimate {
            hands: 0,
            allin: 0,
            raw: 0.0,
            raw_se: 0.0,
            adjusted: 0.0,
            adjusted_se: 0.0,
            variance_reduction: 1.0,
        }
    }
}

impl LuckEstimate {
    pub fn to_json(&self) -> Value {
        let iv = |m: f64, se: f64| json!([m - 1.96 * se, m + 1.96 * se]);
        json!({
            "hands": self.hands,
            "allin_hands": self.allin,
            "raw_bb100": self.raw,
            "raw_ci95": iv(self.raw, self.raw_se),
            "adjusted_bb100": self.adjusted,
            "adjusted_ci95": iv(self.adjusted, self.adjusted_se),
            "variance_reduction": self.variance_reduction,
        })
    }
}

fn mean(x: &[f64]) -> f64 {
    let mut s = 0.0;
    for v in x {
        s += v;
    }
    if x.is_empty() {
        0.0
    } else {
        s / x.len() as f64
    }
}

fn var(x: &[f64]) -> f64 {
    if x.len() < 2 {
        return 0.0;
    }
    let m = mean(x);
    let mut s = 0.0;
    for v in x {
        s += (v - m) * (v - m);
    }
    s / (x.len() - 1) as f64
}

// y - b*x, with b fitted on the other fold (by group, if groups are given): x has mean zero by construction, so the
// estimate stays unbiased
fn cross_fit(y: &[f64], x: &[f64], fold: &[i32], group: &[i32]) -> Vec<f64> {
    let mut out = y.to_vec();
    for f in 0..2 {
        for g in 0..2 {
            let (mut ym, mut n) = (0.0, 0.0);
            for k in 0..y.len() {
                if fold[k] != f && group[k] == g {
                    ym += y[k];
                    n += 1.0;
                }
            }
            ym = if n > 0.0 { ym / n } else { 0.0 };
            let (mut sxy, mut sxx) = (0.0, 0.0);
            for k in 0..y.len() {
                if fold[k] != f && group[k] == g {
                    sxy += x[k] * (y[k] - ym);
                    sxx += x[k] * x[k];
                }
            }
            let b = sxy / f64::max(sxx, 1e-9);
            for k in 0..y.len() {
                if fold[k] == f && group[k] == g {
                    out[k] = y[k] - b * x[k];
                }
            }
        }
    }
    out
}

pub fn luck_estimate(hands: &[LuckHand], seed: u64) -> LuckEstimate {
    let mut e = LuckEstimate::default();
    let n = hands.len();
    e.hands = n as i32;
    if n < 2 {
        return e;
    }
    let mut rng = Mt64::new(seed);
    let (mut fold, mut pos, one) = (vec![0i32; n], vec![0i32; n], vec![0i32; n]);
    let (mut raw, mut adj, mut pre, mut board) =
        (vec![0.0; n], vec![0.0; n], vec![0.0; n], vec![0.0; n]);
    for (k, h) in hands.iter().enumerate() {
        fold[k] = (rng.next_u64() & 1) as i32;
        pos[k] = h.pos & 1;
        raw[k] = h.raw;
        adj[k] = h.adjusted;
        pre[k] = h.pre - 0.5;
        board[k] = h.board;
        e.allin += h.allin as i32;
    }
    let cards = cross_fit(&adj, &pre, &fold, &pos);
    let full = cross_fit(&cards, &board, &fold, &one);
    e.raw = 100.0 * mean(&raw);
    e.raw_se = 100.0 * (var(&raw) / n as f64).sqrt();
    e.adjusted = 100.0 * mean(&full);
    e.adjusted_se = 100.0 * (var(&full) / n as f64).sqrt();
    e.variance_reduction = if var(&full) > 0.0 {
        var(&raw) / var(&full)
    } else {
        1.0
    };
    e
}
