//! Rules on top of a 9-max network's move probabilities: purify, the three-way fold, the pro's preflop set, the
//! reads of over-shovers, calling stations and over-bluffers, and mined rules. A port of `core/src/play_rules.cpp`;
//! the evidence for each rule is in its header (`play_rules.hpp`) and research/.

use crate::core::table::{Table, BB};

pub const PURIFY: f64 = 0.05;

pub const SHOVE_PRIOR: f64 = 0.075;
pub const SHOVE_PRIOR_HANDS: f64 = 30.0;
pub const SHOVE_MIN_HANDS: i64 = 15;
pub const AGG_PRIOR: f64 = 0.5;
pub const AGG_PRIOR_ACTS: f64 = 20.0;
pub const AGG_MIN_ACTS: i64 = 30;
pub const STATION_AGGRESSION: f64 = 0.20;
pub const STATION_BLUFF: f64 = 0.50;
pub const STATION_VALUE: f64 = 0.60;
pub const OPEN_PRIOR: f64 = 0.37;
pub const OPEN_PRIOR_CHANCES: f64 = 20.0;
pub const OPEN_MIN_CHANCES: i64 = 30;
pub const BLUFF_OPEN_BET: f64 = 0.48;
pub const BLUFF_CALL: f64 = 0.50;

pub const MINED_FEATURES: [&str; 21] = [
    "street",
    "blind",
    "to_button",
    "stack_bb",
    "to_call_bb",
    "pot_bb",
    "odds",
    "spr",
    "raises",
    "pre_raises",
    "live",
    "others_in",
    "first_in",
    "facing_allin",
    "aggressor_me",
    "hi",
    "lo",
    "pair",
    "suited",
    "gap",
    "strength",
];
pub const MINED_MOVES: [&str; 5] = ["fold", "call", "raise_min", "raise_max", "allin"];

#[derive(Clone, Debug)]
pub struct MinedCond {
    pub feature: usize,
    /// 0 "<=", 1 ">", 2 "=="
    pub op: u8,
    pub value: f32,
}

#[derive(Clone, Debug)]
pub struct MinedRule {
    pub id: String,
    pub when: Vec<MinedCond>,
    pub mv: usize,
    /// 0 only, 1 never, 2 mix
    pub mode: u8,
    pub w: f32,
}

/// every move goes to slot
fn only(p: &mut [f32], slot: usize) {
    p.iter_mut().for_each(|x| *x = 0.0);
    p[slot] = 1.0;
}

/// never play slot: its probability goes to `to` (or, with None, is spread over the others in proportion);
/// unchanged if nothing would be left
fn never(p: &mut [f32], slot: usize, to: Option<usize>) {
    let mut q = p.to_vec();
    let moved = q[slot];
    q[slot] = 0.0;
    if let Some(t) = to {
        q[t] += moved;
    }
    let mut s = 0.0f64;
    for &x in &q {
        s += x as f64;
    }
    if s <= 0.0 {
        return;
    }
    for a in 0..q.len() {
        p[a] = (q[a] as f64 / s) as f32;
    }
}

/// the seat that sits last among the seated (the button)
fn button(t: &Table) -> usize {
    (0..t.folded.len())
        .rev()
        .find(|&j| t.seated[j])
        .unwrap_or(0)
}

/// the pro's five rules before fold_3way_pro, in research pro_rules.py's order
fn pro_rules(t: &Table, me: usize, hi: i32, lo: i32, p: &mut [f32]) {
    let (l, tg) = t.legal();
    let a = p.len();
    let s = t.menu().s;
    let pair = hi == lo;
    let live = (0..t.folded.len())
        .filter(|&j| t.seated[j] && !t.folded[j])
        .count();
    let btn = button(t);
    let any_raise = (0..s).any(|k| l[2 + k]);
    let first_in = t.pre_raises == 0 && t.bet == BB && me >= 2;
    let stack_bb = (t.avail[me] + t.contrib[me]) as f64 / BB as f64; // as pro_rules.py measures it
    if me == 1 && t.pre_raises == 1 && live == 2 && t.bet <= BB * 5 / 2 && l[0] {
        never(p, 0, Some(1)); // bb_defend
    }
    if first_in && me + 1 < btn && any_raise && ((pair && hi >= 6) || (hi == 12 && lo >= 10)) {
        never(p, 0, None); // mp_open
    }
    if first_in && me == btn && any_raise {
        // btn_steal: the raise nearest 2bb
        let two = 2.0f32 * BB as f32;
        let mut best: Option<usize> = None;
        for k in 0..s {
            if l[2 + k] && best.is_none_or(|b| (tg[k] - two).abs() < (tg[b] - two).abs()) {
                best = Some(k);
            }
        }
        only(p, 2 + best.unwrap());
    }
    if t.pre_raises >= 1
        && t.bet <= 3 * BB
        && pair
        && (3..=8).contains(&hi)
        && stack_bb >= 20.0
        && l[1]
    {
        only(p, 1); // set_mine
    }
    if me == 1 && t.pre_raises >= 1 && stack_bb >= 15.0 && l[1] {
        never(p, a - 1, Some(1)); // bb_no_shove
    }
}

/// purify, the pro's set when `pro`, then the three-way fold; p: seat me's move probabilities, rewritten in place
pub fn apply_play_rules(t: &Table, me: usize, hole0: i32, hole1: i32, p: &mut [f32], pro: bool) {
    // purify: drop moves under PURIFY and renormalise (unless that would drop every move)
    let mut kept = 0.0f64;
    for &x in p.iter() {
        if x as f64 >= PURIFY {
            kept += x as f64;
        }
    }
    if kept > 0.0 {
        for x in p.iter_mut() {
            *x = if *x as f64 >= PURIFY {
                (*x as f64 / kept) as f32
            } else {
                0.0
            };
        }
    }
    let (hi, lo) = (hole0.max(hole1) >> 2, hole0.min(hole1) >> 2);
    if pro && t.street() == 0 {
        pro_rules(t, me, hi, lo, p);
    }
    // fold_3way: a raised pot before the flop that two or more others are already in: fold unless premium
    if t.street() != 0 || t.pre_raises < 1 || t.bet <= t.contrib[me] {
        return;
    }
    let others = (0..t.folded.len())
        .filter(|&j| j != me && t.seated[j] && !t.folded[j] && t.contrib[j] == t.bet)
        .count();
    if others < 2 {
        return;
    }
    let premium = (hi == lo && hi >= if pro { 10 } else { 9 }) || (hi == 12 && lo == 11); // JJ+ (pro: QQ+), AK
    if premium {
        return;
    }
    only(p, 0);
}

/// a player's estimated pre-flop shove rate, or -1 with too few hands
pub fn shove_rate(shoves: i64, hands: i64) -> f64 {
    if hands < SHOVE_MIN_HANDS {
        return -1.0;
    }
    (shoves as f64 + SHOVE_PRIOR * SHOVE_PRIOR_HANDS) / (hands as f64 + SHOVE_PRIOR_HANDS)
}

/// the pre-flop strength to call that player's all-in with, or 0 to leave the network alone
pub fn shove_call_threshold(rate: f64) -> f64 {
    if rate < 0.25 {
        return 0.0;
    }
    if rate >= 0.75 {
        0.50
    } else {
        0.55
    }
}

pub fn apply_shove_read(t: &Table, me: usize, strength0: f64, rate: f64, p: &mut [f32]) -> bool {
    let c = shove_call_threshold(rate);
    let a = t.aggressor;
    if c <= 0.0
        || t.street() != 0
        || a < 0
        || a as usize == me
        || !t.allin[a as usize]
        || t.bet <= t.contrib[me]
    {
        return false;
    }
    only(p, if strength0 >= c { 1 } else { 0 });
    true
}

pub fn postflop_aggression(aggressive: i64, passive: i64) -> f64 {
    let n = aggressive + passive;
    if n < AGG_MIN_ACTS {
        return -1.0;
    }
    (aggressive as f64 + AGG_PRIOR * AGG_PRIOR_ACTS) / (n as f64 + AGG_PRIOR_ACTS)
}

pub fn is_station(aggression: f64) -> bool {
    aggression >= 0.0 && aggression < STATION_AGGRESSION
}

pub fn open_bet_rate(bets: i64, chances: i64) -> f64 {
    if chances < OPEN_MIN_CHANCES {
        return -1.0;
    }
    (bets as f64 + OPEN_PRIOR * OPEN_PRIOR_CHANCES) / (chances as f64 + OPEN_PRIOR_CHANCES)
}

pub fn is_bluffer(open_bet: f64) -> bool {
    open_bet >= BLUFF_OPEN_BET
}

pub fn apply_bluffer_read(
    t: &Table,
    me: usize,
    strength: f64,
    bluffer: &[bool],
    p: &mut [f32],
) -> bool {
    let a = t.aggressor;
    if t.street() == 0
        || a < 0
        || a as usize == me
        || a as usize >= bluffer.len()
        || !bluffer[a as usize]
        || t.bet <= t.contrib[me]
    {
        return false;
    }
    if strength < BLUFF_CALL || p.len() < 2 || p[0] <= 0.0 {
        return false;
    }
    p[1] += p[0];
    p[0] = 0.0;
    true
}

pub fn apply_station_read(
    t: &Table,
    me: usize,
    strength: f64,
    station: &[bool],
    p: &mut [f32],
) -> bool {
    if t.street() == 0 {
        return false;
    }
    let on = (0..station.len().min(t.folded.len()))
        .any(|j| j != me && station[j] && t.seated[j] && !t.folded[j] && !t.allin[j]);
    if !on {
        return false;
    }
    let a = p.len();
    if strength >= STATION_VALUE {
        let (l, _) = t.legal();
        let mut big = (2..=a - 2).rev().find(|&k| l[k]);
        if big.is_none() && l[a - 1] {
            big = Some(a - 1);
        }
        let Some(b) = big else { return false }; // nothing to bet or raise
        only(p, b);
        return true;
    }
    if strength >= STATION_BLUFF {
        return false;
    }
    let mut kept = 0.0f64;
    for &x in &p[..2] {
        kept += x as f64;
    }
    for x in p[2..].iter_mut() {
        *x = 0.0;
    }
    if kept > 0.0 {
        for x in p[..2].iter_mut() {
            *x = (*x as f64 / kept) as f32;
        }
    } else {
        p[1] = 1.0; // every move was a bet or raise: check or call
    }
    true
}

fn index_of(names: &[&str], x: &str, what: &str) -> Result<usize, String> {
    names
        .iter()
        .position(|n| *n == x)
        .ok_or(format!("net.json mined_rules: unknown {what} {x}"))
}

/// net.json's "mined_rules" array
pub fn parse_mined_rules(j: &serde_json::Value) -> Result<Vec<MinedRule>, String> {
    let bad = || "net.json mined_rules: malformed".to_string();
    let mut out = Vec::new();
    for r in j.as_array().ok_or_else(bad)? {
        let mut when = Vec::new();
        for c in r["when"].as_array().ok_or_else(bad)? {
            let feature = index_of(
                &MINED_FEATURES,
                c[0].as_str().ok_or_else(bad)?,
                "descriptor",
            )?;
            let op = match c[1].as_str().ok_or_else(bad)? {
                "<=" => 0,
                ">" => 1,
                "==" => 2,
                o => return Err(format!("net.json mined_rules: unknown operator {o}")),
            };
            when.push(MinedCond {
                feature,
                op,
                value: c[2].as_f64().ok_or_else(bad)? as f32,
            });
        }
        let mv = index_of(&MINED_MOVES, r["do"].as_str().ok_or_else(bad)?, "move")?;
        let mode = match r["mode"].as_str().ok_or_else(bad)? {
            "only" => 0,
            "never" => 1,
            "mix" => 2,
            m => return Err(format!("net.json mined_rules: unknown mode {m}")),
        };
        let w = if mode == 2 {
            r["w"].as_f64().ok_or_else(bad)? as f32
        } else {
            1.0
        };
        out.push(MinedRule {
            id: r
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            when,
            mv,
            mode,
            w,
        });
    }
    Ok(out)
}

/// the descriptors of seat me's decision at T, as research mined_rules.describe computes them
pub fn mined_descriptors(t: &Table, me: usize, hole0: i32, hole1: i32, strength: f64) -> Vec<f32> {
    let (hi, lo) = (hole0.max(hole1) >> 2, hole0.min(hole1) >> 2);
    let to_call = (t.bet - t.contrib[me]).max(0);
    let mut pot = t.dead;
    let (mut live, mut others_in, mut btn) = (0i32, 0i32, 0usize);
    let mut allin_live = false;
    for j in 0..t.folded.len() {
        pot += t.contrib[j];
        if !t.seated[j] {
            continue;
        }
        btn = j; // the button sits last
        if t.folded[j] {
            continue;
        }
        live += 1;
        allin_live |= t.allin[j];
        others_in += (j != me && t.contrib[j] == t.bet) as i32;
    }
    let st = t.street();
    let (potf, callf) = (pot as f32, to_call as f32);
    let bbf = BB as f32;
    vec![
        st as f32,
        (if me == 0 {
            1
        } else if me == 1 {
            2
        } else {
            0
        }) as f32,
        (if me >= 2 { btn as i32 - me as i32 } else { -1 }) as f32,
        (t.avail[me] + t.contrib[me]) as f32 / bbf,
        callf / bbf,
        potf / bbf,
        callf / (potf + callf).max(1.0),
        t.avail[me] as f32 / potf.max(1.0),
        t.raises as f32,
        t.pre_raises as f32,
        live as f32,
        others_in as f32,
        (st == 0 && t.pre_raises == 0 && t.bet == BB && me >= 2) as i32 as f32,
        (allin_live && to_call > 0) as i32 as f32,
        (t.aggressor == me as i32) as i32 as f32,
        hi as f32,
        lo as f32,
        (hi == lo) as i32 as f32,
        ((hole0 & 3) == (hole1 & 3)) as i32 as f32,
        (hi - lo) as f32,
        strength as f32,
    ]
}

/// the slot of each move class for the actor: fold, call, the smallest and largest raise, all-in
pub fn mined_slots(t: &Table) -> [Option<usize>; 5] {
    let (l, _) = t.legal();
    let a = l.len();
    let mut s = [
        l[0].then_some(0),
        l[1].then_some(1),
        None,
        None,
        l[a - 1].then_some(a - 1),
    ];
    for (k, &on) in l.iter().enumerate().take(a - 1).skip(2) {
        if on {
            if s[2].is_none() {
                s[2] = Some(k);
            }
            s[3] = Some(k);
        }
    }
    s
}

/// applies the rules in order; returns how many matched this decision
pub fn apply_mined_rules(
    t: &Table,
    me: usize,
    hole0: i32,
    hole1: i32,
    strength: f64,
    rules: &[MinedRule],
    p: &mut [f32],
) -> usize {
    if rules.is_empty() {
        return 0;
    }
    let x = mined_descriptors(t, me, hole0, hole1, strength);
    let sl = mined_slots(t);
    let mut matched = 0;
    for r in rules {
        let on = r.when.iter().all(|c| {
            let v = x[c.feature];
            match c.op {
                0 => v <= c.value,
                1 => v > c.value,
                _ => v == c.value,
            }
        });
        if !on {
            continue;
        }
        matched += 1;
        let Some(s) = sl[r.mv] else { continue };
        if r.mode == 1 {
            never(p, s, None);
            continue;
        }
        let w = if r.mode == 0 { 1.0f32 } else { r.w };
        for (a, q) in p.iter_mut().enumerate() {
            *q = (1.0 - w) * *q + if a == s { w } else { 0.0 };
        }
    }
    matched
}
