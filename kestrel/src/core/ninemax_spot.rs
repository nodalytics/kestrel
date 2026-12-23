//! A spot at any 2-9 handed table, described the way a platform sees it, replayed into Kestrel's table so a 9-max
//! network can decide (`ninemax_spot.cpp`): seats placed by position from the button, chips rescaled to Kestrel's big
//! blind, every bet replayed at its own size, and the answer turned back into the platform's chips. With a search
//! config, it searches at decision time (ninemax_search.rs) before the flop and in pots of at most three players.

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde_json::{json, Value};

use super::json_util::{at, get_f64, get_str, items, type_name, value_bool, value_f64, value_int};

use super::buckets::bucket_of;
use super::headsup::card_from;
use super::icm::{field_icm, FieldIcm};
use super::net::{embed_hidden, features, start_equity, strength, Net, TourneyCtx};
use super::ninemax_search::{ninemax_search, OppDecision, OpponentTilt, SearchConfig};
use super::play_rules::{
    apply_bluffer_read, apply_mined_rules, apply_play_rules, apply_shove_read, apply_station_read,
    is_bluffer, is_station,
};
use super::practice::{bb_str, position_names};
use super::table::{Menu, Table, BB};
use crate::cards::eval::evaluate;

#[derive(Clone, Debug, Default)]
pub struct NMPlayer {
    pub id: String,
    /// chips at the start of the hand, before blinds and antes
    pub stack: f64,
    /// knockout tournaments: the bounty on this player's head, in the same money as payouts
    pub bounty: f64,
}

#[derive(Clone, Debug)]
pub struct NMAction {
    pub player: String,
    /// 0 pre-flop .. 3 river; checked against the replay when given (-1: not given)
    pub street: i32,
    /// fold, check, call, bet, raise, allin
    pub kind: String,
    /// bet, raise, allin: the player's total on this street after the action (platform chips)
    pub to: f64,
    /// or the chips the action put in; -1: not given
    pub add: f64,
    /// or the player's stack after the action; -1: not given
    pub left: f64,
}

#[derive(Clone, Debug, Default)]
pub struct NMSpot {
    /// seated players, in seat order (clockwise)
    pub players: Vec<NMPlayer>,
    pub button: String,
    pub me: String,
    pub sb: f64,
    pub bb: f64,
    /// a big-blind ante (posted by the big blind), or with ante_each one posted by every player
    pub ante: f64,
    pub ante_each: bool,
    pub hole: [String; 2],
    pub board: Vec<String>,
    /// the hand so far, in order
    pub actions: Vec<NMAction>,
    /// prize shares for places 1..; empty: chips (winner takes all)
    pub payouts: Vec<f64>,
    /// a multi-table tournament: every remaining player's stack, or how many are left with their average stack
    pub players_left: i32,
    pub field_stacks: Vec<f64>,
    pub average_stack: f64,
    /// by player id: how each opponent plays (for search), and the reads (play_rules.rs)
    pub tilts: BTreeMap<String, OpponentTilt>,
    pub shove_rates: BTreeMap<String, f64>,
    pub aggression: BTreeMap<String, f64>,
    pub open_bet: BTreeMap<String, f64>,
    /// the hole cards a co-seated Kestrel published in play (player id -> the two cards, as the
    /// platform names them); the search deals them to that seat in every deal and stops reading it
    pub known: BTreeMap<String, [String; 2]>,
}

#[derive(Clone, Debug, Default)]
pub struct NMOption {
    /// fold, check, call, raise, allin
    pub action: String,
    /// the player's street total after the move (platform chips)
    pub to: f64,
    /// the chips it puts in now
    pub add: f64,
    pub prob: f64,
    pub slot: usize,
    /// "raise to 6", in big blinds
    pub label: String,
    /// searched: the move's value in big blinds (NaN: not searched)
    pub q: f64,
}

#[derive(Clone, Debug, Default)]
pub struct NMAdvice {
    pub options: Vec<NMOption>,
    pub value_bb: f64,
    /// bets and raises replayed at a size the network's menu does not have
    pub translated: i32,
    pub station_read: bool,
    pub bluffer_read: bool,
    /// a multi-table tournament: the players left in the field (else 0), and each seat's expected prize over it
    pub field_players: i32,
    pub field_equity: Vec<f64>,
    pub mined_rules: usize,
    pub shove_read: bool,
    pub searched: bool,
    /// the concede model forced this move (the hand is behind a pinned co-seat's)
    pub conceded: bool,
    /// how re-solving changed the decision vs the blueprint policy (Some only on re-solved spots)
    pub resolve_delta: Option<ResolveDelta>,
    pub samples: i32,
    pub ess: f64,
    pub ess_fallback: bool,
    /// set when the spot could not be replayed
    pub error: String,
    /// the spot as the network sees it (EMBED_DIM numbers, length 1)
    pub embedding: Vec<f32>,
    /// the table as replayed: seats, positions, stacks and the pot in big blinds, the hand's log
    pub view: Value,
}

/// How re-solving a spot changed the decision, versus the blueprint (pre-search) policy.
#[derive(Clone, Copy, Debug, Default)]
pub struct ResolveDelta {
    /// total-variation distance between the blueprint and resolved policy (½·Σ|Δ|), in 0..=1
    pub policy_shift: f64,
    /// whether the top (argmax) action changed
    pub top_changed: bool,
    /// Σ(resolved[a] − blueprint[a])·q[a]: the EV the resolved policy captures over the blueprint,
    /// both valued under the search's own per-action q (same units as value_bb)
    pub ev_delta_bb: f64,
}

/// Compute the re-solve delta from the blueprint policy and the resolved policy (both `f32`,
/// per-action) and the search's per-action values `q` (`f64`, same length).
fn resolve_delta(blueprint: &[f32], resolved: &[f32], q: &[f64]) -> ResolveDelta {
    let policy_shift = 0.5
        * resolved
            .iter()
            .zip(blueprint)
            .map(|(r, b)| (*r as f64 - *b as f64).abs())
            .sum::<f64>();
    let argmax = |v: &[f32]| -> Option<usize> {
        v.iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(i, _)| i)
    };
    let top_changed = argmax(blueprint) != argmax(resolved);
    let ev_delta_bb = resolved
        .iter()
        .zip(blueprint)
        .zip(q)
        .filter(|((_, _), qa)| qa.is_finite()) // illegal slots carry NaN q (and zero policy)
        .map(|((r, b), qa)| (*r as f64 - *b as f64) * qa)
        .sum::<f64>();
    ResolveDelta {
        policy_shift,
        top_changed,
        ev_delta_bb,
    }
}

/// get<std::vector<T>>(): an array, each element read by `one`
fn vec_of<T>(v: &Value, one: fn(&Value) -> Result<T, String>) -> Result<Vec<T>, String> {
    match v {
        Value::Array(a) => a.iter().map(one).collect(),
        x => Err(format!(
            "[json.exception.type_error.302] type must be array, but is {}",
            type_name(x)
        )),
    }
}

/// j.value(key, std::vector<T>{})
fn value_vec<T>(
    j: &Value,
    k: &str,
    one: fn(&Value) -> Result<T, String>,
) -> Result<Vec<T>, String> {
    match j.get(k) {
        None => Ok(vec![]),
        Some(v) => vec_of(v, one),
    }
}

/// {player id: rate}: numbers only, clamped to 0..1
fn rates(j: &Value, k: &str) -> BTreeMap<String, f64> {
    let mut m = BTreeMap::new();
    if let Some(o) = j.get(k).and_then(Value::as_object) {
        for (id, r) in o {
            if let Some(x) = r.as_f64() {
                m.insert(id.clone(), x.clamp(0.0, 1.0));
            }
        }
    }
    m
}

impl NMSpot {
    /// the spot from its JSON, read as the C++ reads it (nlohmann's checks and words)
    pub fn from_json(j: &Value) -> Result<NMSpot, String> {
        let mut s = NMSpot::default();
        for p in items(at(j, "players")?) {
            s.players.push(NMPlayer {
                id: get_str(at(p, "id")?)?,
                stack: get_f64(at(p, "stack")?)?,
                bounty: value_f64(p, "bounty", 0.0)?,
            });
        }
        s.button = get_str(at(j, "button")?)?;
        s.me = get_str(at(j, "me")?)?;
        s.sb = get_f64(at(j, "sb")?)?;
        s.bb = get_f64(at(j, "bb")?)?;
        s.ante = value_f64(j, "ante", 0.0)?;
        s.ante_each = value_bool(j, "ante_each", false)?;
        let h = vec_of(at(j, "hole")?, get_str)?;
        if h.len() != 2 {
            return Err("two hole cards".into());
        }
        s.hole = [h[0].clone(), h[1].clone()];
        s.board = value_vec(j, "board", get_str)?;
        if let Some(acts) = j.get("actions") {
            for a in items(acts) {
                s.actions.push(NMAction {
                    player: get_str(at(a, "player")?)?,
                    street: value_int(a, "street", -1)?,
                    kind: get_str(at(a, "kind")?)?,
                    to: value_f64(a, "to", 0.0)?,
                    add: value_f64(a, "add", -1.0)?,
                    left: value_f64(a, "left", -1.0)?,
                });
            }
        }
        s.payouts = value_vec(j, "payouts", get_f64)?;
        s.players_left = value_int(j, "players_left", 0)?;
        s.field_stacks = value_vec(j, "field_stacks", get_f64)?;
        s.average_stack = value_f64(j, "average_stack", 0.0)?;
        if let Some(o) = j.get("exploit").and_then(Value::as_object) {
            // {player id: {fold, call, raise}}
            for (id, t) in o {
                let c = |k: &str| value_f64(t, k, 1.0).map(|x| x.clamp(0.1, 10.0));
                s.tilts.insert(
                    id.clone(),
                    OpponentTilt {
                        fold: c("fold")?,
                        call: c("call")?,
                        raise: c("raise")?,
                    },
                );
            }
        }
        s.shove_rates = rates(j, "shove_rates");
        s.aggression = rates(j, "aggression");
        s.open_bet = rates(j, "open_bet");
        Ok(s)
    }
}

impl NMAdvice {
    pub fn to_json(&self) -> Value {
        let opts: Vec<Value> = self
            .options
            .iter()
            .map(|x| {
                let mut o = json!({"action": x.action, "to": x.to, "add": x.add, "prob": x.prob, "slot": x.slot,
                                   "label": x.label});
                if !x.q.is_nan() {
                    o["q_bb"] = json!(x.q);
                }
                o
            })
            .collect();
        let mut j =
            json!({"options": opts, "value_bb": self.value_bb, "translated": self.translated});
        if !self.error.is_empty() {
            j["error"] = json!(self.error);
        }
        if !self.view.is_null() {
            j["view"] = self.view.clone();
        }
        if self.searched {
            j["searched"] = json!(true);
            j["samples"] = json!(self.samples);
            j["ess"] = json!(self.ess);
            j["ess_fallback"] = json!(self.ess_fallback);
        }
        if self.shove_read {
            j["shove_read"] = json!(true);
        }
        if self.conceded {
            j["conceded"] = json!(true);
        }
        if self.mined_rules > 0 {
            j["mined_rules"] = json!(self.mined_rules);
        }
        if self.station_read {
            j["station_read"] = json!(true);
        }
        if self.bluffer_read {
            j["bluffer_read"] = json!(true);
        }
        if self.field_players > 0 {
            j["field_players"] = json!(self.field_players);
        }
        j
    }
}

/// the other players in the field (a multi-table tournament), or none: the table is the field
fn field_others(sp: &NMSpot) -> Vec<f64> {
    let n = sp.players.len();
    if !sp.field_stacks.is_empty() {
        // every stack left, this table's included: take out the nearest to each of ours
        let mut others = sp.field_stacks.clone();
        for p in &sp.players {
            if others.is_empty() {
                break;
            }
            let mut best = 0;
            for k in 1..others.len() {
                if (others[k] - p.stack).abs() < (others[best] - p.stack).abs() {
                    best = k;
                }
            }
            others.remove(best);
        }
        return others;
    }
    if sp.players_left <= n as i32 {
        return Vec::new();
    }
    let m = (sp.players_left - n as i32) as usize;
    let mut table = 0.0;
    for p in &sp.players {
        table += p.stack;
    }
    let mut each = table / n as f64;
    if sp.average_stack > 0.0 {
        each = 1e-9f64.max((sp.average_stack * sp.players_left as f64 - table) / m as f64);
    }
    vec![each; m]
}

/// field_icm takes tens of milliseconds and a hand's decisions share their starting stacks: keep the last 16
fn cached_field_icm(table: &[f64], others: &[f64], ladder: &[f64]) -> Result<FieldIcm, String> {
    type Entry = (Vec<f64>, Vec<f64>, Vec<f64>, FieldIcm);
    static CACHE: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
    if let Some(e) = CACHE
        .lock()
        .unwrap()
        .iter()
        .find(|e| e.0 == table && e.1 == others && e.2 == ladder)
    {
        return Ok(e.3.clone());
    }
    let f = field_icm(table, others, ladder, 20000, 1)?;
    let mut c = CACHE.lock().unwrap();
    if c.len() >= 16 {
        c.remove(0);
    }
    c.push((table.to_vec(), others.to_vec(), ladder.to_vec(), f.clone()));
    Ok(f)
}

/// the early-shove rule for Kestrel's own moves (Rules::early_shove_bb); opponents' replayed moves are not restricted
const EARLY_SHOVE_BB: f64 = 15.0;

/// the advice for a spot. Err where the C++ throws (a bad card, a model the table cannot take); a spot that cannot be
/// replayed is advice with `error` set, as the C++ returns it
pub fn ninemax_decide(
    net: &Net,
    sp: &NMSpot,
    search: Option<&SearchConfig>,
) -> Result<NMAdvice, String> {
    let mut adv = NMAdvice::default();
    let fail = |mut adv: NMAdvice, e: String| -> Result<NMAdvice, String> {
        adv.error = e;
        Ok(adv)
    };
    let n = sp.players.len();
    if !(2..=9).contains(&n) {
        return fail(adv, "2 to 9 players".into());
    }
    if sp.bb <= 0.0 {
        return fail(adv, "no big blind".into());
    }
    let Some(b) = (0..n).rev().find(|&k| sp.players[k].id == sp.button) else {
        return fail(adv, "the button is not a seated player".into());
    };
    // Kestrel's seats: 0 small blind, 1 big blind, then the others with the button last; early seats empty
    let mut who: [i32; 9] = [-1; 9];
    if n == 2 {
        who[0] = b as i32;
        who[1] = ((b + 1) % n) as i32;
    } else {
        who[0] = ((b + 1) % n) as i32;
        who[1] = ((b + 2) % n) as i32;
        for k in 0..n - 2 {
            who[9 - (n - 2) + k] = ((b + 3 + k) % n) as i32;
        }
    }
    let player = |s: usize| &sp.players[who[s] as usize];
    let seat_of = |id: &str| {
        (0..9)
            .find(|&s| who[s] >= 0 && sp.players[who[s] as usize].id == id)
            .map(|s| s as i32)
            .unwrap_or(-1)
    };
    let scale = BB as f64 / sp.bb;
    let mut stacks = vec![0i64; 9];
    let mut up = [0.0f64; 9]; // what rounding up added to each stack, in Kestrel's chips (under one)
    for s in 0..9 {
        // rounded up, so that a chip or two beyond a call does not round to the call and read as all in
        if who[s] >= 0 {
            let exact = player(s).stack * scale;
            stacks[s] = 1i64.max((exact - 1e-6).ceil() as i64);
            up[s] = 0.0f64.max(stacks[s] as f64 - exact);
        }
    }
    let info = net.info();
    let mut replay = info.rules.clone();
    replay.ante_bb = sp.ante / sp.bb;
    if sp.ante_each {
        // every player has paid the ante: it leaves the stacks and lies in the pot as dead money
        replay.ante_bb = 0.0;
        let ante = (sp.ante * scale).round() as i64;
        for st in stacks.iter_mut() {
            if *st > 0 {
                let paid = ante.min(*st - 1);
                *st -= paid;
                replay.extra_dead += paid;
            }
        }
    }
    replay.open_limp = true; // opponents may limp on a platform; the model's own rule is restored for its move
    replay.short_stacks = true;
    let mut ctx = TourneyCtx {
        pay: vec![0.0; 9],
        ..Default::default()
    };
    if sp.payouts.is_empty() {
        ctx.pay[0] = 1.0;
    }
    for (k, &x) in sp.payouts.iter().enumerate().take(9) {
        ctx.pay[k] = x;
    }
    let bounties: f64 = sp.players.iter().map(|p| p.bounty.max(0.0)).sum();
    let others = field_others(sp);
    if !others.is_empty() {
        // a multi-table tournament: the table's payouts from ICM over the field
        let mut table = vec![0.0f64; 9];
        for s in 0..9 {
            if who[s] >= 0 {
                table[s] = player(s).stack;
            }
        }
        let ladder = if sp.payouts.is_empty() {
            vec![1.0]
        } else {
            sp.payouts.clone()
        };
        let f = cached_field_icm(&table, &others, &ladder)?;
        ctx.pay = f.pay.clone();
        adv.field_equity = f.field[..9].to_vec();
        adv.field_players = (others.len() + n) as i32;
        if bounties > 0.0 {
            for x in ctx.pay.iter_mut() {
                *x *= f.table_scale;
            }
        }
    }
    if bounties > 0.0 {
        // knockouts: the prizes and the bounties as shares of all the money at stake
        let mut total = bounties;
        for &x in &ctx.pay {
            total += x;
        }
        for x in ctx.pay.iter_mut() {
            *x /= total;
        }
        ctx.bounty = vec![0.0; 9];
        for s in 0..9 {
            if who[s] >= 0 {
                ctx.bounty[s] = player(s).bounty.max(0.0) / total;
            }
        }
    }
    let st_f: Vec<f64> = stacks.iter().map(|&x| x as f64).collect();
    ctx.eq0 = start_equity(&st_f, &ctx)?;
    let mut t = Table::new(&stacks, &Menu::named(&info.menu)?, &replay)?;
    // the board as the platform shows it (the texture inputs); a bad card is reported by the checks below
    let board: Result<Vec<i32>, String> = sp.board.iter().map(|c| card_from(c)).collect();
    t.board = board.unwrap_or_default();
    let a_n = t.menu().a;
    let s_n = t.menu().s;
    let pos = position_names(n);
    let mut log: Vec<Value> = Vec::new();
    // the table counts chips over the whole hand; platforms say "to" per street
    let mut base = vec![0i64; 9];
    let mut cur = 0;
    let me_seat = seat_of(&sp.me);
    let mut hist: Vec<OppDecision> = Vec::new(); // the opponents' decisions as the network saw them, for search
    let record = |hist: &mut Vec<OppDecision>,
                  t: &Table,
                  s: usize,
                  slot: usize,
                  l: &[bool]|
     -> Result<(), String> {
        if search.is_some() && s as i32 != me_seat {
            hist.push(OppDecision {
                seat: s,
                street: t.street(),
                slot,
                feat: features(t, info, Some(&ctx))?,
                legal: l.to_vec(),
            });
        }
        Ok(())
    };
    for a in &sp.actions {
        if t.done() {
            return fail(
                adv,
                "the hand is over before all actions were replayed".into(),
            );
        }
        if t.street() != cur {
            base = t.contrib.clone();
            cur = t.street();
        }
        let s = seat_of(&a.player);
        if s != t.actor() {
            return fail(adv, format!("action out of turn by {}", a.player));
        }
        if a.street >= 0 && a.street != t.street() {
            return fail(
                adv,
                format!(
                    "{}'s action is on street {}, the table is on {}",
                    a.player,
                    a.street,
                    t.street()
                ),
            );
        }
        let s = s as usize;
        let said = |log: &mut Vec<Value>, t: &Table, what: String| {
            log.push(
                json!({"street": t.street(), "pos": pos[s], "name": player(s).id, "action": what}),
            );
        };
        let (l, tg) = t.legal();
        let slot;
        if a.kind == "fold" {
            slot = if l[0] { 0 } else { 1 };
            said(&mut log, &t, if l[0] { "fold" } else { "check" }.into());
        } else if a.kind == "check" || a.kind == "call" {
            slot = 1;
            let what = if t.bet > t.contrib[s] {
                format!("call {}", bb_str((t.bet.min(t.avail[s]) - base[s]) as f64))
            } else {
                "check".into()
            };
            said(&mut log, &t, what);
        } else if a.kind != "bet" && a.kind != "raise" && a.kind != "allin" {
            return fail(adv, format!("unknown action {}", a.kind));
        } else {
            // the platform's own amount: the table state the network reads is then exactly the platform's
            let target = if a.add >= 0.0 {
                t.contrib[s] as f64 + a.add * scale
            } else if a.left >= 0.0 {
                t.avail[s] as f64 - a.left * scale
            } else {
                base[s] as f64 + a.to * scale
            };
            // all-in when the platform says so, or within half a platform chip of it plus this stack's rounding up
            let allin =
                a.kind == "allin" || target >= t.avail[s] as f64 - 0.5 * scale - up[s] - 1e-6;
            let total = if allin {
                t.avail[s]
            } else {
                target.round() as i64
            };
            let mut on_menu = total == t.avail[s];
            for k in 0..s_n {
                on_menu = on_menu || (l[2 + k] && (tg[k] as f64 - total as f64).abs() <= 0.5);
            }
            adv.translated += !on_menu as i32;
            let mut near = a_n - 1; // for search's weights: the menu slot closest to the platform's size
            if total < t.avail[s] {
                let mut gap = f64::INFINITY;
                for k in 0..s_n {
                    let d = (tg[k] as f64 - total as f64).abs();
                    if l[2 + k] && d < gap {
                        gap = d;
                        near = 2 + k;
                    }
                }
            }
            record(&mut hist, &t, s, near, &l)?;
            let what = if total >= t.avail[s] {
                format!("all-in {}", bb_str((t.avail[s] - base[s]) as f64))
            } else {
                format!(
                    "{}{}",
                    if t.bet > base[s] { "raise to " } else { "bet " },
                    bb_str((total - base[s]) as f64)
                )
            };
            said(&mut log, &t, what);
            t.step_to(total)?;
            continue;
        }
        record(&mut hist, &t, s, slot, &l)?;
        t.step(slot)?;
    }
    if t.street() != cur {
        base = t.contrib.clone();
    }
    let me = seat_of(&sp.me);
    if t.done() || t.actor() != me {
        return fail(adv, format!("it is not {}'s turn", sp.me));
    }
    let me = me as usize;
    // the model's own rule for its move (e.g. no open-limping), so its legal moves are those it trained with
    let mut mine = info.rules.clone();
    mine.ante_bb = replay.ante_bb;
    mine.short_stacks = true;
    mine.extra_dead = replay.extra_dead;
    mine.early_shove_bb = EARLY_SHOVE_BB; // never shove first in from UTG/UTG+1 with a real stack
    t.set_rules(&mine);
    if sp.board.len() > 5 {
        return fail(adv, "a board has at most 5 cards".into());
    }
    let mut cards = vec![card_from(&sp.hole[0])?, card_from(&sp.hole[1])?];
    for c in &sp.board {
        cards.push(card_from(c)?);
    }
    for a in 0..cards.len() {
        for b in a + 1..cards.len() {
            if cards[a] == cards[b] {
                return fail(
                    adv,
                    "a card appears twice in the hole cards and board".into(),
                );
            }
        }
    }
    let st = t.street();
    let nb = [0usize, 3, 4, 5];
    if sp.board.len() < nb[st as usize] {
        return fail(adv, "the board is shorter than the street needs".into());
    }
    let mut bk = [0i32; 4];
    for s in 0..=st as usize {
        bk[s] = bucket_of(&cards[..2 + nb[s]]);
    }
    let (l, tg) = t.legal();
    let f = features(&t, info, Some(&ctx))?;
    let mut lg = Vec::new();
    let mut hidden = Vec::new();
    let strength_st = strength(info, st, bk[st as usize]);
    let v = net.forward(&f, &bk, st, strength_st, &mut lg, Some(&mut hidden));
    adv.embedding = embed_hidden(&hidden);
    let mut p = net.policy(&lg, &l);
    adv.value_bb = v as f64;
    let mut q = vec![f64::NAN; a_n];
    let mut live = 0;
    for s in 0..9 {
        live += (who[s] >= 0 && !t.folded[s]) as usize;
    }
    if let Some(cfg) = search {
        if cfg.samples > 0 && (st == 0 || live <= 3) {
            let bd = &cards[2..2 + nb[st as usize]]; // the street's board only
            let mut sc = cfg.clone();
            if sc.exploit_weight > 0.0 {
                // each opponent's tilt at its Kestrel seat
                sc.tilts = vec![OpponentTilt::default(); 9];
                for s in 0..9 {
                    if who[s] >= 0 {
                        if let Some(&x) = sp.tilts.get(&player(s).id) {
                            sc.tilts[s] = x;
                        }
                    }
                }
            }
            // the fleet's in-play events: a co-seated Kestrel's hand is known exactly, not ranged
            if !sp.known.is_empty() {
                let mut kn = std::collections::BTreeMap::new();
                for (id, c) in &sp.known {
                    let s = seat_of(id);
                    if s < 0 || s as usize == me {
                        return fail(
                            adv,
                            format!("a known hand for {} is not a seated opponent", id),
                        );
                    }
                    kn.insert(s as usize, [card_from(&c[0])?, card_from(&c[1])?]);
                }
                sc.known = kn;
            }
            // a spot search cannot deal: the network's own policy
            if let Ok(r) = ninemax_search(net, &t, &ctx, &hist, me, [cards[0], cards[1]], bd, &sc) {
                // keep the blueprint (pre-search) policy to measure how much re-solving moved the
                // decision; value both policies under the search's own per-action q
                let blueprint = std::mem::replace(&mut p, r.policy);
                q = r.q;
                adv.resolve_delta = Some(resolve_delta(&blueprint, &p, &q));
                adv.searched = true;
                adv.samples = r.samples;
                adv.ess = r.ess;
                adv.ess_fallback = r.fell_back;
            }
        }
    }
    if info.feat_tourney {
        // measured on tournaments (play_rules.rs)
        apply_play_rules(&t, me, cards[0], cards[1], &mut p, info.pro_rules);
        adv.mined_rules = apply_mined_rules(
            &t,
            me,
            cards[0],
            cards[1],
            strength_st as f64,
            &info.mined,
            &mut p,
        );
        if t.aggressor >= 0 && who[t.aggressor as usize] >= 0 {
            if let Some(&r) = sp.shove_rates.get(&player(t.aggressor as usize).id) {
                adv.shove_read =
                    apply_shove_read(&t, me, strength(info, 0, bk[0]) as f64, r, &mut p);
            }
        }
        let mut station = vec![false; 9];
        let mut bluffer = vec![false; 9];
        for s in 0..9 {
            if who[s] >= 0 && s != me {
                if let Some(&x) = sp.aggression.get(&player(s).id) {
                    station[s] = is_station(x);
                }
                if let Some(&x) = sp.open_bet.get(&player(s).id) {
                    bluffer[s] = is_bluffer(x);
                }
            }
        }
        adv.station_read = apply_station_read(&t, me, strength_st as f64, &station, &mut p);
        adv.bluffer_read = apply_bluffer_read(&t, me, strength_st as f64, &bluffer, &mut p);
    }
    let mut seats = Vec::new();
    for s in 0..9 {
        if who[s] < 0 {
            continue;
        }
        seats.push(json!({
            "seat": s, "pos": pos[s], "name": player(s).id,
            "stack_bb": (t.avail[s] - t.contrib[s]) as f64 / BB as f64, "in_bb": t.contrib[s] as f64 / BB as f64,
            "folded": t.folded[s], "allin": t.allin[s], "icm": ctx.eq0[s],
            "bounty": if s < ctx.bounty.len() { ctx.bounty[s] } else { 0.0 },
            "field_icm": if adv.field_equity.is_empty() { Value::Null } else { json!(adv.field_equity[s]) },
            "hole": if s == me { json!([sp.hole[0], sp.hole[1]]) } else { Value::Null }, "you": s == me,
        }));
    }
    let pot = (t.contrib.iter().sum::<i64>() + t.dead) as f64 / BB as f64;
    adv.view = json!({"seats": seats, "actor": me, "pos": pos[me], "name": sp.me, "street": st, "pot_bb": pot,
                      "board": sp.board, "log": log, "players_left": n});
    let to_call = t.bet - t.contrib[me];
    for a in 0..a_n {
        if !l[a] {
            continue; // every legal move, those the model never plays included (probability 0)
        }
        let (action, total) = if a == 0 {
            ("fold", t.contrib[me])
        } else if a == 1 {
            (
                if to_call != 0 { "call" } else { "check" },
                t.bet.min(t.avail[me]),
            )
        } else if a == a_n - 1 {
            ("allin", t.avail[me])
        } else {
            ("raise", tg[a - 2] as i64)
        };
        let label = if a == 0 {
            "fold".to_string()
        } else if a == 1 {
            if to_call != 0 {
                format!("call {}", bb_str((total - base[me]) as f64))
            } else {
                "check".into()
            }
        } else if a == a_n - 1 {
            format!("all-in {}", bb_str((total - base[me]) as f64))
        } else {
            format!(
                "{}{}",
                if t.bet > base[me] {
                    "raise to "
                } else {
                    "bet "
                },
                bb_str((total - base[me]) as f64)
            )
        };
        adv.options.push(NMOption {
            action: action.into(),
            to: (total - base[me]) as f64 / scale,
            add: (total - t.contrib[me]) as f64 / scale,
            prob: p[a] as f64,
            slot: a,
            label,
            q: q[a],
        });
    }
    Ok(adv)
}

/// the simple co-seat collusion model: our hand is strictly behind a pinned co-seat's on the cards
/// dealt so far, so we commit no more chips to this pot — check if it is free, fold otherwise.
/// Postflop that is the exact seven-card rank (made hands only: a draw does not save the
/// comparison, so a hand behind now concedes even with an outside draw). Preflop there is no
/// board to compare; "behind" is then the network's own preflop strength, both hands through
/// the same bucket. Returns the action to force, from `options`, or None when we are not behind
/// any pinned peer — or when neither check nor fold is legal, and the menu decides.
pub fn concede_action(net: &Net, sp: &NMSpot, options: &[NMOption]) -> Option<String> {
    let hole: [i32; 2] = match (card_from(&sp.hole[0]), card_from(&sp.hole[1])) {
        (Ok(a), Ok(b)) => [a, b],
        _ => return None,
    };
    let behind = if sp.board.is_empty() {
        let info = net.info();
        let ours = strength(info, 0, bucket_of(&hole));
        sp.known.values().any(|peer| {
            let (Ok(a), Ok(b)) = (card_from(&peer[0]), card_from(&peer[1])) else {
                return false;
            };
            strength(info, 0, bucket_of(&[a, b])) > ours
        })
    } else {
        let board: Vec<u8> = match sp
            .board
            .iter()
            .map(|c| card_from(c))
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(b) => b.iter().map(|&c| c as u8).collect(),
            Err(_) => return None,
        };
        let mut ours = vec![hole[0] as u8, hole[1] as u8];
        ours.extend_from_slice(&board);
        let our_rank = evaluate(&ours);
        sp.known.values().any(|peer| {
            let (Ok(a), Ok(b)) = (card_from(&peer[0]), card_from(&peer[1])) else {
                return false;
            };
            let mut theirs = vec![a as u8, b as u8];
            theirs.extend_from_slice(&board);
            our_rank > evaluate(&theirs)
        })
    };
    if !behind {
        return None;
    }
    if options.iter().any(|o| o.action == "check") {
        Some("check".into())
    } else if options.iter().any(|o| o.action == "fold") {
        Some("fold".into())
    } else {
        None
    }
}

#[cfg(test)]
mod resolve_delta_tests {
    use super::*;

    #[test]
    fn resolve_delta_math() {
        // top action moves 0->1; policy fully shifts; EV gained is the q of the gained action
        let d = resolve_delta(
            &[1.0f32, 0.0, 0.0],
            &[0.0f32, 1.0, 0.0],
            &[0.0f64, 2.0, 0.0],
        );
        assert_eq!(d.policy_shift, 1.0);
        assert!(d.top_changed);
        assert_eq!(d.ev_delta_bb, 2.0);

        // no change: zero shift, top unchanged, zero EV delta (even with non-zero q)
        let same = resolve_delta(&[0.5f32, 0.5], &[0.5f32, 0.5], &[1.0f64, -1.0]);
        assert_eq!(same.policy_shift, 0.0);
        assert!(!same.top_changed);
        assert_eq!(same.ev_delta_bb, 0.0);
    }

    #[test]
    fn resolve_delta_ignores_illegal_nan_q() {
        // illegal slots carry NaN q but zero policy on both sides — must not poison the EV delta
        let d = resolve_delta(
            &[1.0f32, 0.0, 0.0],
            &[0.0f32, 1.0, 0.0],
            &[f64::NAN, 2.0, f64::NAN],
        );
        assert!(
            d.ev_delta_bb.is_finite(),
            "NaN q on illegal slots must not poison ev_delta_bb"
        );
        assert_eq!(d.ev_delta_bb, 2.0);
    }
}
