//! A practice tournament (`practice.cpp`): a final table played out by a 9-max tournament network in every seat, to
//! watch it decide, or by several networks against each other (a lineup: one network a seat, the seats named after
//! their models). Stacks carry over, the button moves, blinds rise every few hands, busted players finish in places
//! with final-table payouts, and every hand is played with the ICM features the network was trained on.

// the seat loops index several per-seat arrays at once, as the C++ does, so the two read line for line
#![allow(clippy::needless_range_loop)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::buckets::bucket_of;
use super::headsup::{card_str, HUAction, HUBlueprint, HUSpot};
use super::net::{features, start_equity, strength, Net, NetInfo, TourneyCtx};
use super::play_rules::{
    apply_bluffer_read, apply_mined_rules, apply_play_rules, apply_shove_read, apply_station_read,
    is_bluffer, is_station, open_bet_rate, postflop_aggression, shove_rate,
};
use super::random::{discrete, std_sort, Mt64};
use super::table::{Menu, Table, BB};
use crate::cards::eval::evaluate_7cards;

/// each Kestrel seat's position name at an n-handed table: 0 the small blind, 1 the big blind, the button last
pub fn position_names(n: usize) -> Vec<String> {
    const NINE: [&str; 9] = ["SB", "BB", "UTG", "UTG+1", "MP", "LJ", "HJ", "CO", "BTN"];
    let mut pos = vec![String::new(); 9];
    if n == 2 {
        pos[0] = "BTN/SB".into();
        pos[1] = "BB".into();
        return pos;
    }
    pos[0] = "SB".into();
    pos[1] = "BB".into();
    for k in 0..n.saturating_sub(2) {
        let s = 9 - (n - 2) + k;
        pos[s] = NINE[s].into();
    }
    pos
}

/// chips in big blinds, as "2" or "2.5"
pub fn bb_str(chips: f64) -> String {
    let x = chips / BB as f64;
    if (x - x.round()).abs() < 1e-9 {
        format!("{x:.0}")
    } else {
        format!("{x:.1}")
    }
}

/// a person's answer at their turn: a slot of the question's `choices`, a bet or raise to a total of their own
/// (chips, in the units of the question's `raise` range), or Stop (the session is stopping)
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Answer {
    Stop,
    Slot(usize),
    To(i64),
}

/// the sizes a person is offered beside the model's own, as (label, to) in chips: pot fractions for a first bet,
/// multiples of the bet faced and a pot raise otherwise, and all-in; clamped to [min_to, max_to] and deduplicated.
/// `open` is the street's starting total (0 on a heads-up street), `bet` the total to match, `pot` everything in
pub fn raise_sizes(
    open: i64,
    bet: i64,
    min_to: i64,
    max_to: i64,
    pot: i64,
    to_call: i64,
) -> Vec<(String, i64)> {
    if max_to <= bet || min_to > max_to {
        return vec![];
    }
    let mut want: Vec<(String, i64)> = vec![];
    if bet == open {
        let fr: [(&str, i64, i64); 7] = [
            ("⅓ pot", 1, 3),
            ("½ pot", 1, 2),
            ("⅔ pot", 2, 3),
            ("¾ pot", 3, 4),
            ("pot", 1, 1),
            ("1.5× pot", 3, 2),
            ("2× pot", 2, 1),
        ];
        for (l, a, b) in fr {
            want.push((l.into(), open + pot * a / b));
        }
    } else {
        let faced = bet - open;
        want.push(("min".into(), min_to));
        want.push(("2.5×".into(), open + faced * 5 / 2));
        want.push(("3×".into(), open + faced * 3));
        want.push(("pot".into(), bet + pot + to_call));
    }
    let mut out: Vec<(String, i64)> = vec![];
    for (l, to) in want {
        let to = to.clamp(min_to, max_to);
        if to < max_to && !out.iter().any(|x| x.1 == to) {
            out.push((l, to));
        }
    }
    out.sort_by_key(|x| x.1);
    out.push(("all-in".into(), max_to));
    out
}

/// the `raise` part of a person's question: the legal range and the offered sizes, in big blinds
pub fn raise_json(open: i64, bet: i64, min_to: i64, max_to: i64, pot: i64, to_call: i64) -> Value {
    let sizes = raise_sizes(open, bet, min_to, max_to, pot, to_call);
    if sizes.is_empty() {
        return Value::Null;
    }
    let s: Vec<Value> = sizes
        .iter()
        .map(|(l, to)| json!({"label": l, "to_bb": *to as f64 / BB as f64}))
        .collect();
    json!({"min_bb": min_to as f64 / BB as f64, "max_bb": max_to as f64 / BB as f64,
           "bet": bet == open, "sizes": s})
}

/// the heads-up model that takes the model seats when two players are left (its name, for the record)
#[derive(Clone)]
pub struct HeadsUp(pub Arc<Mutex<HUBlueprint>>, pub String);

impl std::fmt::Debug for HeadsUp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HeadsUp({})", self.1)
    }
}

#[derive(Clone, Debug)]
pub struct PracticeConfig {
    /// 2..9 at the start
    pub players: i32,
    /// starting average stack, big blinds
    pub avg_bb: f64,
    /// stacks vary log-uniformly within avg x e^(+-spread)
    pub spread: f64,
    /// blinds rise by level_factor every this many hands
    pub hands_per_level: i32,
    pub level_factor: f64,
    pub payouts: Vec<f64>,
    pub seed: u64,
    /// one model: the first player is the user ("You"); the model plays the others and hides its cards. A lineup
    /// sets it from its seats
    pub human: bool,
    /// the user's seat's name, saved with every hand
    pub human_name: String,
    /// progressive knockouts: this share of the prize money is bounties (a PKO model only)
    pub bounty: f64,
    /// off by default. Its tree is 200bb deep with no antes, so short stacks play it off its training
    pub heads_up: Option<HeadsUp>,
    /// a shallower heads-up model and the effective stack (chips) at or below which it plays instead of `heads_up`:
    /// tournaments reach two-handed play short, far from the 200bb pack's tree
    pub heads_up_short: Option<(HeadsUp, i64)>,
}

impl Default for PracticeConfig {
    fn default() -> Self {
        PracticeConfig {
            players: 9,
            avg_bb: 20.0,
            spread: 0.5,
            hands_per_level: 15,
            level_factor: 1.25,
            payouts: vec![0.30, 0.20, 0.145, 0.105, 0.08, 0.065, 0.05, 0.035, 0.02],
            seed: 1,
            human: false,
            human_name: "You".into(),
            bounty: 0.0,
            heads_up: None,
            heads_up_short: None,
        }
    }
}

/// one seat of a lineup: who plays it (the model's name, shown and scored) and with which network; no network: the
/// user's seat ("You", at most one), advised by the table's first model
#[derive(Clone)]
pub struct PracticeSeat<'a> {
    pub model: String,
    pub net: Option<&'a Net>,
}

/// why two networks cannot share a practice table ("" if they can): the same rules (ante, open limps), both
/// tournament networks, and bounties for both or neither. Bet menus may differ: each seat plays its own
pub fn practice_mismatch(a: &NetInfo, b: &NetInfo) -> String {
    if a.rules.open_limp != b.rules.open_limp {
        return "one allows open limps and the other does not".into();
    }
    if a.rules.ante_bb != b.rules.ante_bb {
        return "different antes".into();
    }
    if !a.feat_tourney || !b.feat_tourney {
        return "practice tables are tournaments: every model must be a tournament network".into();
    }
    if (a.feat_bounty > 0.0) != (b.feat_bounty > 0.0) {
        return "a bounty (PKO) model cannot share a table with a regular one".into();
    }
    String::new()
}

struct Player<'a> {
    name: String,
    model: String,
    net: &'a Net,
    /// its network's bet menu, set on the table before each of its decisions
    menu: Menu,
    human: bool,
    chips: i64,
    /// 0 while playing
    place: i32,
    /// on this player's head, as a share of the prize money
    bounty: f64,
    /// bounty cash collected
    won: f64,
    /// after the flop: bets and raises / calls (the station read)
    post_aggressive: i64,
    post_calls: i64,
    /// after the flop, no bet yet on the street: chances / bets (the bluffer read)
    open_chances: i64,
    open_bets: i64,
    /// hands it acted in before the flop / moved all in (the shove read)
    pre_hands: i64,
    pre_shoves: i64,
}

pub struct PracticeTournament<'a> {
    /// the first seat's network: its menu and rules run the table (practice_mismatch keeps them equal)
    net: &'a Net,
    cfg: PracticeConfig,
    players: Vec<Player<'a>>,
    rng: Mt64,
    button: usize,
    hands: i32,
    level: i32,
}

/// the heads-up model's move at a two-player table: the slot it fills (for the reads), the raise's hand total when
/// it is a sized bet, its label, and every option as (label, probability, chosen)
struct HuPick {
    act: usize,
    total: Option<i64>,
    label: String,
    options: Vec<(String, f64, bool)>,
}

#[allow(clippy::too_many_arguments)]
fn hu_move(
    h: &HeadsUp,
    t: &Table,
    i: usize,
    legal: &[bool],
    streets: &[Vec<HUAction>],
    base: &[i64; 9],
    hole: [i32; 2],
    board: &[i32],
    rng: &mut Mt64,
) -> Option<HuPick> {
    let (o, na) = (1 - i, legal.len());
    let to_call = t.bet - t.contrib[i];
    let sizes = (2..na - 1).any(|a| legal[a]);
    let raise = legal[na - 1] || sizes;
    let max_to = t.avail[i] - base[i];
    let spot = HUSpot {
        streets: streets.to_vec(),
        me: i as i32,
        hole,
        board: board.to_vec(),
        min_to: (t.bet + t.last_raise - base[i]).min(max_to),
        max_to,
        can_raise: raise,
        facing: to_call > 0,
        pot: t.contrib.iter().sum::<i64>() + t.dead,
        my_bet: t.contrib[i] - base[i],
        their_bet: t.contrib[o] - base[o],
        my_stack: t.avail[i] - t.contrib[i],
        their_stack: t.avail[o] - t.contrib[o],
    };
    let ans = lock_hu(&h.0).decide(&spot, false, 0);
    if ans.options.is_empty() {
        return None;
    }
    // each option as the table plays it: a fold with nothing to call checks; a bet is clamped to the legal range
    let play = |kind: u8, to: i64| -> (usize, Option<i64>, String) {
        let total = to + base[i];
        if kind == b'f' && to_call > 0 {
            (0, None, "fold".into())
        } else if kind != b'b' || !raise || total <= t.bet {
            let l = if to_call > 0 {
                format!(
                    "call {}",
                    bb_str(to_call.min(t.avail[i] - t.contrib[i]) as f64)
                )
            } else {
                "check".into()
            };
            (1, None, l)
        } else if (total >= t.avail[i] || !sizes) && legal[na - 1] {
            (
                na - 1,
                None,
                format!("all-in {}", bb_str(t.avail[i] as f64)),
            )
        } else if !sizes {
            (1, None, "call".into())
        } else {
            let total = total.max(t.bet + t.last_raise).min(t.avail[i] - 1);
            (2, Some(total), format!("raise to {}", bb_str(total as f64)))
        }
    };
    let w: Vec<f64> = ans.options.iter().map(|x| x.prob).collect();
    let k = discrete(&w, rng);
    let (act, total, label) = play(ans.options[k].kind, ans.options[k].to);
    let options = ans
        .options
        .iter()
        .enumerate()
        .map(|(j, x)| (play(x.kind, x.to).2, x.prob, j == k))
        .collect();
    Some(HuPick {
        act,
        total,
        label,
        options,
    })
}

fn lock_hu(m: &Mutex<HUBlueprint>) -> std::sync::MutexGuard<'_, HUBlueprint> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn clamp(x: f64, lo: f64, hi: f64) -> f64 {
    if x < lo {
        lo
    } else if hi < x {
        hi
    } else {
        x
    }
}

/// std::uniform_real_distribution<double>(a, b)
fn uniform(g: &mut Mt64, a: f64, b: f64) -> f64 {
    g.canonical() * (b - a) + a
}

fn new_player<'a>(
    name: String,
    model: String,
    net: &'a Net,
    human: bool,
    chips: i64,
    bounty: f64,
) -> Result<Player<'a>, String> {
    Ok(Player {
        name,
        model,
        net,
        menu: Menu::named(&net.info().menu)?,
        human,
        chips,
        place: 0,
        bounty,
        won: 0.0,
        post_aggressive: 0,
        post_calls: 0,
        open_chances: 0,
        open_bets: 0,
        pre_hands: 0,
        pre_shoves: 0,
    })
}

impl<'a> PracticeTournament<'a> {
    pub fn new(
        net: &'a Net,
        c: &PracticeConfig,
        label: &str,
    ) -> Result<PracticeTournament<'a>, String> {
        let cfg = c.clone();
        let mut rng = Mt64::new(cfg.seed);
        let n = cfg.players.clamp(2, 9) as usize;
        let mut players = vec![];
        for k in 0..n {
            let bb = f64::max(
                4.0,
                cfg.avg_bb * uniform(&mut rng, -cfg.spread, cfg.spread).exp(),
            );
            let chips = (bb * BB as f64).round() as i64;
            let bounty = clamp(cfg.bounty, 0.0, 0.9) / n as f64;
            players.push(new_player(
                format!("{label} {}", k + 1),
                label.to_string(),
                net,
                false,
                chips,
                bounty,
            )?);
        }
        if cfg.human {
            players[0].name = cfg.human_name.clone();
            players[0].model = "You".into();
            players[0].human = true;
        }
        let button = (rng.next_u64() % n as u64) as usize;
        Ok(PracticeTournament {
            net,
            cfg,
            players,
            rng,
            button,
            hands: 0,
            level: 1,
        })
    }

    /// a lineup: seat k (of cfg.players, in order round the table) is played by lineup[k % lineup.len()]. A model
    /// that holds several seats has them numbered ("nm25 #2"); standings carry each seat's model ("You" for the user)
    pub fn lineup(
        lineup: &[PracticeSeat<'a>],
        c: &PracticeConfig,
    ) -> Result<PracticeTournament<'a>, String> {
        let first = lineup
            .iter()
            .find(|s| s.net.is_some())
            .ok_or("a practice table needs at least one model")?;
        let first_net = first.net.expect("found by its network");
        let mut cfg = c.clone();
        cfg.human = false;
        let mut rng = Mt64::new(cfg.seed);
        let n = cfg.players.clamp(2, 9) as usize;
        // seat k's player: lineup[k % size]; a list cycled past the user's entry gives that seat to the first model,
        // so the user has one seat
        let mut at: Vec<PracticeSeat> = vec![];
        let mut user = false;
        for k in 0..n {
            let mut s = lineup[k % lineup.len()].clone();
            if s.net.is_none() && user {
                s = first.clone();
            }
            user = user || s.net.is_none();
            at.push(s);
        }
        let mut seats: BTreeMap<String, i32> = BTreeMap::new();
        let mut numbered: BTreeMap<String, i32> = BTreeMap::new();
        for s in &at {
            *seats.entry(s.model.clone()).or_insert(0) += 1;
        }
        let mut players = vec![];
        for s in &at {
            let bb = f64::max(
                4.0,
                cfg.avg_bb * uniform(&mut rng, -cfg.spread, cfg.spread).exp(),
            );
            let human = s.net.is_none();
            cfg.human = cfg.human || human;
            let name = if human {
                cfg.human_name.clone()
            } else if seats[&s.model] > 1 {
                let k = numbered.entry(s.model.clone()).or_insert(0);
                *k += 1;
                format!("{} #{k}", s.model)
            } else {
                s.model.clone()
            };
            let model = if human {
                "You".to_string()
            } else {
                s.model.clone()
            };
            let chips = (bb * BB as f64).round() as i64;
            let bounty = clamp(cfg.bounty, 0.0, 0.9) / n as f64;
            players.push(new_player(
                name,
                model,
                s.net.unwrap_or(first_net),
                human,
                chips,
                bounty,
            )?);
        }
        let button = (rng.next_u64() % n as u64) as usize;
        Ok(PracticeTournament {
            net: first_net,
            cfg,
            players,
            rng,
            button,
            hands: 0,
            level: 1,
        })
    }

    pub fn over(&self) -> bool {
        self.players.iter().filter(|p| p.place == 0).count() < 2
    }

    pub fn hands(&self) -> i32 {
        self.hands
    }

    pub fn standings(&self) -> Value {
        let beta = clamp(self.cfg.bounty, 0.0, 0.9);
        let a: Vec<Value> = self
            .players
            .iter()
            .map(|p| {
                let prize = if p.place > 0 {
                    (1.0 - beta) * self.cfg.payouts.get(p.place as usize - 1).copied().unwrap_or(0.0)
                } else {
                    0.0
                } + p.won;
                json!({"name": p.name, "model": p.model, "chips_bb": p.chips as f64 / BB as f64, "place": p.place,
                       "prize": prize, "bounty": p.bounty, "bounty_won": p.won})
            })
            .collect();
        Value::Array(a)
    }

    fn alive(&self) -> Vec<usize> {
        (0..self.players.len())
            .filter(|&k| self.players[k].place == 0)
            .collect()
    }

    /// plays one hand; emit sees {"type": "practice_decision" | "practice_hand", ...}. With a human seat, ask gets
    /// {"type": "practice_your_turn", ...} and returns the person's Answer
    pub fn play_hand(
        &mut self,
        emit: &mut dyn FnMut(&Value),
        mut ask: Option<&mut dyn FnMut(&Value) -> Answer>,
    ) -> Result<(), String> {
        if self.over() {
            return Ok(());
        }
        let nn = self.players.len();
        // blinds rise: the chips shrink against a fixed big blind (ICM does not care about the scale)
        if self.hands > 0
            && self.cfg.hands_per_level > 0
            && self.hands % self.cfg.hands_per_level == 0
        {
            self.level += 1;
            for p in self.players.iter_mut() {
                if p.place == 0 {
                    p.chips = i64::max(1, (p.chips as f64 / self.cfg.level_factor).round() as i64);
                }
            }
        }
        // a player below two big blinds cannot post and play here: they finish (the network never trained on it)
        {
            let short: Vec<usize> = self
                .alive()
                .into_iter()
                .filter(|&k| self.players[k].chips < 2 * BB)
                .collect();
            if !short.is_empty() {
                // a retired short stack's bounty goes to the chip leader, as a knockout would (the money stays in play)
                let mut lead: Option<usize> = None;
                for k in self.alive() {
                    if !short.contains(&k)
                        && lead.is_none_or(|l| self.players[k].chips > self.players[l].chips)
                    {
                        lead = Some(k);
                    }
                }
                for &k in &short {
                    if let Some(l) = lead {
                        let half = self.players[k].bounty / 2.0;
                        self.players[l].won += half;
                        self.players[l].bounty += half;
                        self.players[k].bounty = 0.0;
                    }
                }
                self.finish(short.clone());
                for &k in &short {
                    self.players[k].chips = 0;
                }
            }
        }
        let ring = self.alive();
        let n = ring.len();
        if n < 2 {
            if n == 1 {
                let p = &mut self.players[ring[0]];
                p.place = 1;
                p.won += p.bounty;
                p.bounty = 0.0;
            }
            return Ok(());
        }
        while self.players[self.button].place != 0 {
            self.button = (self.button + 1) % nn;
        }
        let bpos = ring.iter().position(|&k| k == self.button).unwrap_or(n);
        // seats: 0 small blind, 1 big blind, then the others in order with the button last; early seats empty
        let mut who: [Option<usize>; 9] = [None; 9];
        if n == 2 {
            who[0] = Some(ring[bpos]);
            who[1] = Some(ring[(bpos + 1) % n]);
        } else {
            who[0] = Some(ring[(bpos + 1) % n]);
            who[1] = Some(ring[(bpos + 2) % n]);
            for k in 0..n - 2 {
                who[9 - (n - 2) + k] = Some(ring[(bpos + 3 + k) % n]);
            }
        }
        let mut stacks = vec![0i64; 9];
        for s in 0..9 {
            if let Some(w) = who[s] {
                stacks[s] = self.players[w].chips;
            }
        }
        let net = self.net;
        let mut t = Table::new(&stacks, &Menu::named(&net.info().menu)?, &net.info().rules)?;
        let mut ctx = TourneyCtx {
            pay: vec![0.0; 9],
            bounty: vec![],
            eq0: vec![],
        };
        let beta = clamp(self.cfg.bounty, 0.0, 0.9);
        for k in 0..n.min(self.cfg.payouts.len()) {
            ctx.pay[k] = (1.0 - beta) * self.cfg.payouts[k];
        }
        if beta > 0.0 {
            // the prizes still to play for and the bounties, as shares of all the money at stake
            ctx.bounty = vec![0.0; 9];
            let mut total = 0.0f64;
            for &x in &ctx.pay {
                total += x;
            }
            for s in 0..9 {
                if let Some(w) = who[s] {
                    ctx.bounty[s] = self.players[w].bounty;
                    total += ctx.bounty[s];
                }
            }
            for x in ctx.pay.iter_mut() {
                *x /= total;
            }
            for x in ctx.bounty.iter_mut() {
                *x /= total;
            }
        }
        let st0: Vec<f64> = stacks.iter().map(|&x| x as f64).collect();
        ctx.eq0 = start_equity(&st0, &ctx)?;
        // the deal
        let mut deck: Vec<i32> = (0..52).collect();
        self.rng.shuffle(&mut deck);
        let mut hole = [[0i32; 2]; 9];
        let mut d = 0;
        for s in 0..9 {
            if who[s].is_some() {
                hole[s] = [deck[d], deck[d + 1]];
                d += 2;
            }
        }
        let board: Vec<i32> = deck[d..d + 5].to_vec();
        t.board = board.clone(); // the texture inputs read the cards each street shows
        let mut bk = [[0i32; 4]; 9];
        let mut rank = vec![1i32 << 30; 9];
        for s in 0..9 {
            if who[s].is_none() {
                continue;
            }
            let c = [
                hole[s][0], hole[s][1], board[0], board[1], board[2], board[3], board[4],
            ];
            bk[s] = [
                bucket_of(&c[..2]),
                bucket_of(&c[..5]),
                bucket_of(&c[..6]),
                bucket_of(&c),
            ];
            let u: Vec<u8> = c.iter().map(|&x| x as u8).collect();
            rank[s] = evaluate_7cards(u[0], u[1], u[2], u[3], u[4], u[5], u[6]) as i32;
        }
        self.hands += 1;
        let pos = position_names(n);
        const NB: [usize; 4] = [0, 3, 4, 5];
        let human_table = self.cfg.human;
        // what a seat may see: everything in a model-only table; with a human, only their own cards until the
        // showdown
        let players = &self.players;
        let visible = |s: usize, showdown: bool, t: &Table| {
            !human_table || players[who[s].expect("seated")].human || (showdown && !t.folded[s])
        };
        let hole_json = |s: usize, showdown: bool, t: &Table| {
            if visible(s, showdown, t) {
                json!([card_str(hole[s][0]), card_str(hole[s][1])])
            } else {
                Value::Null
            }
        };
        let seats_json = |t: &Table, ctx: &TourneyCtx| {
            let mut a = vec![];
            for s in 0..9 {
                let Some(w) = who[s] else { continue };
                a.push(json!({"seat": s, "pos": pos[s], "name": players[w].name,
                    "stack_bb": t.stack[s] as f64 / BB as f64, "in_bb": t.contrib[s] as f64 / BB as f64,
                    "folded": t.folded[s], "allin": t.allin[s], "hole": hole_json(s, false, t), "icm": ctx.eq0[s],
                    "you": players[w].human, "bounty": ctx.bounty.get(s).copied().unwrap_or(0.0)}));
            }
            Value::Array(a)
        };
        let board_json = |street: i32| {
            let a: Vec<Value> = board[..NB[street.clamp(0, 3) as usize]]
                .iter()
                .map(|&c| json!(card_str(c)))
                .collect();
            Value::Array(a)
        };
        let mut log: Vec<Value> = vec![];
        // the hand as the server saw it, for the record and never for the screen (the server strips "private"
        // before publishing): every decision with the network's probabilities (its advice, at the user's seat)
        let mut plog: Vec<Value> = vec![];
        let (mut pre_acted, mut pre_shoved) = ([false; 9], [false; 9]);
        // per-decision updates to the players' reads, applied after the hand's borrows end (the reads of this hand's
        // later decisions see them, as in the C++, so they are applied at once through these counters)
        let mut post_aggressive = [0i64; 9];
        let mut post_calls = [0i64; 9];
        let mut open_chances = [0i64; 9];
        let mut open_bets = [0i64; 9];
        // the betting in the heads-up model's terms: per street, each move's street total (blinds included)
        let mut hu_streets: Vec<Vec<HUAction>> = vec![vec![]];
        let mut base = [0i64; 9];
        let mut open = 0i64; // the street's starting total, for a person's pot-sized bets
        while !t.done() {
            let i = t.actor() as usize;
            let st = t.street();
            while hu_streets.len() < st as usize + 1 {
                hu_streets.push(vec![]);
                base = [t.contrib[0], t.contrib[1], 0, 0, 0, 0, 0, 0, 0];
                open = if st == 0 { 0 } else { t.bet };
            }
            let pw = who[i].expect("the actor is seated");
            t.set_menu(&players[pw].menu); // this seat's moves and sizes
            let (legal, tg) = t.legal();
            let snet = players[pw].net; // the seat's own network
            let info = snet.info();
            let f = features(&t, info, Some(&ctx))?;
            let mut lg = vec![];
            let sv = strength(info, st, bk[i][st as usize]);
            let v = snet.forward(&f, &bk[i], st, sv, &mut lg, None);
            let mut p = snet.policy(&lg, &legal);
            if info.feat_tourney {
                // the bots' moves and the advice (play_rules)
                apply_play_rules(&t, i, hole[i][0], hole[i][1], &mut p, info.pro_rules);
                apply_mined_rules(
                    &t,
                    i,
                    hole[i][0],
                    hole[i][1],
                    sv as f64,
                    &info.mined,
                    &mut p,
                );
                if t.aggressor >= 0 && t.aggressor as usize != i {
                    if let Some(aw) = who[t.aggressor as usize] {
                        // an over-shover's all-in, from this table
                        let sh = &players[aw];
                        let s0 = strength(info, 0, bk[i][0]) as f64;
                        apply_shove_read(
                            &t,
                            i,
                            s0,
                            shove_rate(sh.pre_shoves, sh.pre_hands),
                            &mut p,
                        );
                    }
                }
                let mut station = vec![false; 9]; // calling stations at this table (postflop aggression)
                for s in 0..9 {
                    if let Some(w) = who[s] {
                        if s != i {
                            station[s] = is_station(postflop_aggression(
                                players[w].post_aggressive + post_aggressive[s],
                                players[w].post_calls + post_calls[s],
                            ));
                        }
                    }
                }
                apply_station_read(&t, i, sv as f64, &station, &mut p);
                let mut bluffer = vec![false; 9]; // over-bluffers (how often they bet first after the flop)
                for s in 0..9 {
                    if let Some(w) = who[s] {
                        if s != i {
                            bluffer[s] = is_bluffer(open_bet_rate(
                                players[w].open_bets + open_bets[s],
                                players[w].open_chances + open_chances[s],
                            ));
                        }
                    }
                }
                apply_bluffer_read(&t, i, sv as f64, &bluffer, &mut p);
            }
            let to_call = t.bet - t.contrib[i];
            let na = t.menu().a;
            // two left and the switch on: a model seat plays the heads-up model's move (off its tree: the net's)
            // two-handed, the effective stack (the smaller one) picks the shallower model at or below its switch
            let hu = match (&self.cfg.heads_up, &self.cfg.heads_up_short) {
                (Some(_), Some((s, max))) if n == 2 && t.avail[i].min(t.avail[1 - i]) <= *max => {
                    Some(s)
                }
                (h, _) => h.as_ref(),
            };
            let hu_pick = match hu {
                Some(h) if n == 2 && !players[pw].human => hu_move(
                    h,
                    &t,
                    i,
                    &legal,
                    &hu_streets,
                    &base,
                    hole[i],
                    &board[..NB[st as usize]],
                    &mut self.rng,
                ),
                _ => None,
            };
            let label = |a: usize| -> String {
                if a == 0 {
                    "fold".into()
                } else if a == 1 {
                    if to_call != 0 {
                        format!(
                            "call {}",
                            bb_str(to_call.min(t.avail[i] - t.contrib[i]) as f64)
                        )
                    } else {
                        "check".into()
                    }
                } else if a == na - 1 {
                    format!("all-in {}", bb_str(t.avail[i] as f64))
                } else {
                    format!("raise to {}", bb_str(tg[a - 2] as f64))
                }
            };
            let mut sum = 0i64;
            for &c in &t.contrib {
                sum += c;
            }
            let pot = (sum as f64 + t.dead as f64) / BB as f64;
            let human_turn = players[pw].human && ask.is_some();
            let mut custom: Option<i64> = None; // a person's own size, as a hand total
            let act = if human_turn {
                let mut choices = vec![];
                for a in 0..na {
                    if legal[a] {
                        choices.push(json!({"slot": a, "label": label(a), "advice": p[a]}));
                    }
                }
                // any size the model's menu allows, or all-in alone when only that is legal
                let sized = (2..na - 1).any(|a| legal[a]);
                let max_to = if legal[na - 1] {
                    t.avail[i]
                } else {
                    t.avail[i] - 1
                };
                let min_to = if sized {
                    (t.bet + t.last_raise).min(max_to)
                } else {
                    max_to
                };
                let raise = if sized || legal[na - 1] {
                    raise_json(open, t.bet, min_to, max_to, sum + t.dead, to_call)
                } else {
                    Value::Null
                };
                let q = json!({"type": "practice_your_turn", "hand": self.hands, "level": self.level, "street": st,
                    "actor": i, "pos": pos[i], "choices": choices, "raise": raise, "seats": seats_json(&t, &ctx),
                    "board": board_json(st), "pot_bb": pot, "log": log, "players_left": n});
                let got = (ask.as_mut().expect("human_turn"))(&q);
                let fallback = if legal[1] { 1 } else { 0 };
                match got {
                    Answer::Stop => return Ok(()), // stopping
                    Answer::Slot(a) if a < na && legal[a] => a,
                    Answer::Slot(_) => fallback,
                    Answer::To(_) if raise.is_null() => fallback,
                    Answer::To(x) if x.clamp(min_to, max_to) >= t.avail[i] => na - 1,
                    Answer::To(x) => {
                        custom = Some(x.clamp(min_to, max_to));
                        2
                    }
                }
            } else if let Some(h) = &hu_pick {
                h.act
            } else {
                discrete(&p, &mut self.rng)
            };
            let mut opts = vec![];
            let mut said = String::new();
            for a in 0..na {
                if !legal[a] || (p[a] < 0.005 && a != act) {
                    continue;
                }
                if human_table && a != act {
                    continue; // against a person, the model's probabilities stay hidden
                }
                if a == act {
                    said = label(a);
                }
                let prob = if human_table {
                    Value::Null
                } else {
                    json!(p[a])
                };
                opts.push(json!({"label": label(a), "prob": prob, "chosen": a == act}));
            }
            if let Some(x) = custom {
                said = format!("raise to {}", bb_str(x as f64));
                opts = vec![json!({"label": said, "prob": Value::Null, "chosen": true})];
            }
            if let Some(h) = &hu_pick {
                said = h.label.clone();
                opts = h
                    .options
                    .iter()
                    .filter(|o| !human_table || o.2)
                    .map(|o| {
                        let prob = if human_table { Value::Null } else { json!(o.1) };
                        json!({"label": o.0, "prob": prob, "chosen": o.2})
                    })
                    .collect();
            }
            let mut ev = json!({"type": "practice_decision", "hand": self.hands, "level": self.level, "street": st,
                "actor": i, "pos": pos[i], "name": players[pw].name, "model": players[pw].model, "options": opts,
                "seats": seats_json(&t, &ctx), "board": board_json(st), "pot_bb": pot, "players_left": n,
                "hidden": human_table});
            if !human_table && hu_pick.is_none() {
                ev["value_bb"] = json!(v);
            }
            if let Some(h) = &self.cfg.heads_up {
                if hu_pick.is_some() {
                    ev["heads_up"] = json!(h.1);
                }
            }
            {
                // the private record, labelled before the move changes the table (the amounts to call and raise to)
                let mut all = vec![];
                for a in 0..na {
                    if legal[a] && (p[a] >= 0.005 || a == act) {
                        all.push(json!({"label": label(a), "prob": p[a]}));
                    }
                }
                if let Some(x) = custom {
                    all = vec![
                        json!({"label": format!("raise to {}", bb_str(x as f64)), "prob": Value::Null}),
                    ];
                }
                if let Some(h) = &hu_pick {
                    all = h
                        .options
                        .iter()
                        .map(|o| json!({"label": o.0, "prob": o.1}))
                        .collect();
                }
                plog.push(json!({"street": st, "pos": pos[i], "name": players[pw].name, "model": players[pw].model,
                    "human": players[pw].human, "action": hu_pick.as_ref().map_or_else(|| if custom.is_some() { said.clone() } else { label(act) }, |h| h.label.clone()),
                    "options": all, "value_bb": v, "pot_bb": pot,
                    "heads_up": hu_pick.as_ref().and(self.cfg.heads_up.as_ref()).map(|h| h.1.clone())}));
            }
            if st == 0 {
                pre_acted[i] = true;
                pre_shoved[i] |= act == na - 1;
            } else if act >= 2 {
                post_aggressive[i] += 1;
            } else if act == 1 && to_call > 0 {
                post_calls[i] += 1;
            }
            if st > 0 && to_call == 0 {
                open_chances[i] += 1;
                open_bets[i] += (act >= 2) as i64;
            }
            let (c0, bet0) = (t.contrib[i], t.bet);
            // a person's own size is played as a platform's is: the exact amount, which the networks read as it is
            match hu_pick.as_ref().and_then(|h| h.total).or(custom) {
                Some(total) => t.step_to(total)?,
                None => t.step(act)?,
            }
            if n == 2 {
                let c1 = t.contrib[i];
                let kind = if t.folded[i] {
                    b'f'
                } else if c1 > bet0 {
                    b'b'
                } else if c1 > c0 {
                    b'c'
                } else {
                    b'k'
                };
                hu_streets[st as usize].push(HUAction {
                    player: i as i32,
                    kind,
                    to: c1 - base[i],
                });
            }
            log.push(
                json!({"street": st, "pos": pos[i], "name": players[pw].name, "action": said}),
            );
            ev["log"] = Value::Array(log.clone());
            emit(&ev);
        }
        let u = t.payoffs(&rank);
        // chips: payoffs can be fractional on split pots; round, and give the remainder to the largest winner
        let mut after = [0i64; 9];
        let (mut total_before, mut total_after) = (0i64, 0i64);
        let mut best: Option<usize> = None;
        for s in 0..9 {
            if who[s].is_none() {
                continue;
            }
            total_before += stacks[s];
            after[s] = stacks[s] + u[s].round() as i64;
            total_after += after[s];
            if best.is_none_or(|b| u[s] > u[b]) {
                best = Some(s);
            }
        }
        let best = best.expect("two players at least");
        after[best] += total_before - total_after;
        let mut busted: Vec<usize> = vec![];
        let mut res = vec![];
        let showdown = t.showdown();
        for s in 0..9 {
            let Some(w) = who[s] else { continue };
            res.push(json!({"seat": s, "pos": pos[s], "name": self.players[w].name, "result_bb": u[s] / BB as f64,
                "hole": hole_json(s, showdown, &t), "folded": t.folded[s], "you": self.players[w].human}));
        }
        for s in 0..9 {
            if let Some(w) = who[s] {
                let p = &mut self.players[w];
                p.post_aggressive += post_aggressive[s];
                p.post_calls += post_calls[s];
                p.open_chances += open_chances[s];
                p.open_bets += open_bets[s];
                if pre_acted[s] {
                    // the shove read's counts, kept for the whole table
                    p.pre_hands += 1;
                    p.pre_shoves += pre_shoved[s] as i64;
                }
            }
        }
        for s in 0..9 {
            let Some(w) = who[s] else { continue };
            self.players[w].chips = i64::max(0, after[s]);
            if self.players[w].chips == 0 {
                busted.push(w);
            }
        }
        if !busted.is_empty() && beta > 0.0 {
            // knockouts, as training and search score them (end_equity): a busted player's bounty, half in cash and
            // half onto the taker's head, to the best live hand(s) among the players who put in at least as much as
            // it did (the pot that took its last chips), split between ties
            for s in 0..9 {
                let Some(w) = who[s] else { continue };
                if self.players[w].chips > 0 || self.players[w].bounty <= 0.0 {
                    continue;
                }
                let takes =
                    |j: usize| who[j].is_some() && !t.folded[j] && t.contrib[j] >= t.contrib[s];
                let mut top = i32::MAX;
                for j in 0..9 {
                    if takes(j) {
                        top = top.min(rank[j]);
                    }
                }
                let cnt = (0..9).filter(|&j| takes(j) && rank[j] == top).count() as i32;
                let half = self.players[w].bounty / 2.0 / cnt.max(1) as f64;
                for j in 0..9 {
                    if takes(j) && rank[j] == top {
                        let p = &mut self.players[who[j].expect("seated")];
                        p.won += half;
                        p.bounty += half;
                    }
                }
                self.players[w].bounty = 0.0;
            }
        }
        if !busted.is_empty() {
            // busted together: the bigger starting stack places higher
            let mut start = vec![0i64; nn];
            for s in 0..9 {
                if let Some(w) = who[s] {
                    start[w] = stacks[s];
                }
            }
            let mut left = self.alive().len() as i32;
            std_sort(&mut busted, |&x, &y| start[x] > start[y]);
            for &b in busted.iter().rev() {
                self.players[b].place = left;
                left -= 1;
            }
        }
        if self.over() {
            for p in self.players.iter_mut() {
                if p.place == 0 {
                    // the winner collects its own bounty
                    p.place = 1;
                    p.won += p.bounty;
                    p.bounty = 0.0;
                }
            }
        }
        self.button = (self.button + 1) % nn;
        // the board as far as it was dealt: everything at a showdown, else up to the street the hand ended on
        let mut holes = vec![];
        let mut stacks_bb = vec![];
        for s in 0..9 {
            let Some(w) = who[s] else { continue };
            holes.push(
                json!({"seat": s, "pos": pos[s], "name": self.players[w].name,
                "hole": [card_str(hole[s][0]), card_str(hole[s][1])]}),
            );
            stacks_bb.push(json!({"seat": s, "name": self.players[w].name, "stack_bb": stacks[s] as f64 / BB as f64}));
        }
        let all5: Vec<String> = board.iter().map(|&c| card_str(c)).collect(); // all five, dealt or not
        let priv_ =
            json!({"decisions": plog, "board": all5, "holes": holes, "stacks_bb": stacks_bb});
        let ev = json!({"type": "practice_hand", "hand": self.hands, "level": self.level,
            "board": board_json(if showdown { 3 } else { t.street() }), "results": res, "showdown": showdown,
            "log": log, "standings": self.standings(), "over": self.over(), "private": priv_});
        emit(&ev);
        Ok(())
    }

    // the players in out finish now, the bigger stack placing higher
    fn finish(&mut self, mut out: Vec<usize>) {
        let mut left = self.alive().len() as i32;
        let chips: Vec<i64> = self.players.iter().map(|p| p.chips).collect();
        std_sort(&mut out, |&x, &y| chips[x] > chips[y]);
        for &k in out.iter().rev() {
            self.players[k].place = left;
            left -= 1;
        }
    }
}

#[cfg(test)]
mod size_tests {
    use super::raise_sizes;

    #[test]
    fn sizes_for_a_bet_a_raise_and_a_short_stack() {
        // a first bet into 10bb on a street that opened at 5bb: pot fractions, all-in last
        let b = raise_sizes(500, 500, 600, 5000, 1000, 0);
        let to: Vec<i64> = b.iter().map(|x| x.1).collect();
        assert_eq!(to, vec![833, 1000, 1166, 1250, 1500, 2000, 2500, 5000]);
        assert_eq!(b[1].0, "½ pot");
        assert_eq!(b.last().unwrap().0, "all-in");
        // facing the big blind before the flop (1.5bb in): min-raise, 2.5x, 3x, pot (call 1bb, then 2.5bb more)
        let r = raise_sizes(0, 100, 200, 10000, 150, 100);
        let to: Vec<i64> = r.iter().map(|x| x.1).collect();
        assert_eq!(to, vec![200, 250, 300, 350, 10000]);
        // a short stack: every size clamps to all-in, which is offered once
        let s = raise_sizes(0, 100, 200, 220, 150, 100);
        assert_eq!(s.iter().map(|x| x.1).collect::<Vec<_>>(), vec![200, 220]);
        // nothing to raise with
        assert!(raise_sizes(0, 100, 200, 100, 150, 100).is_empty());
    }
}
