//! Opponent tracking (`opponents.cpp`): each platform's players by username, with the usual statistics, kept across
//! sessions in a JSON file (and the database when there is one).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

use serde_json::{json, Map, Value};

use super::json_util::dump_indent1;
use super::profile::{
    population_prior, profile_counts, profile_json, profile_rates, profile_vector, RatePrior,
    PROFILE_DIM, RECENT_DECAY,
};
use super::store::Store;
use crate::cards::eval::evaluate_7cards;
use crate::core::headsup::card_from;
use crate::core::ninemax_search::{cell_index, counts_from_cells, OpponentCounts, CELLS};
use crate::core::random::std_sort;

#[derive(Clone, Debug, Default)]
pub struct SeenAction {
    /// username
    pub player: String,
    /// 0 pre-flop .. 3 river
    pub street: i32,
    /// fold check call bet raise allin
    pub kind: String,
}

#[derive(Clone, Debug, Default)]
pub struct OpponentStats {
    pub hands: i64,
    /// put money in voluntarily, raised, before the flop
    pub vpip: i64,
    pub pfr: i64,
    /// re-raised a single raise before the flop / faced one
    pub threebet: i64,
    pub threebet_chance: i64,
    /// folded to the pre-flop raiser's first flop bet / faced one
    pub cbet_folds: i64,
    pub cbet_faced: i64,
    /// after the flop: bets and raises / calls
    pub aggressive: i64,
    pub passive: i64,
    /// saw the flop / showed cards
    pub saw_flop: i64,
    pub showdown: i64,
    /// moved all in before the flop / hands they acted in before the flop
    pub preshove: i64,
    pub preshove_chance: i64,
    /// river showdowns where the player made the last post-flop bet or raise / those where their hand was high card
    pub bet_shown: i64,
    pub bluff_shown: i64,
    /// after the flop with no bet to face: chances / bets made
    pub open_chances: i64,
    pub open_bets: i64,
    /// the six profile rates' events and chances, counted with forgetting (RECENT_DECAY a hand)
    pub recent_x: [f64; 6],
    pub recent_n: [f64; 6],
    /// the last hands shown: cards and board
    pub shown: VecDeque<Value>,
    /// moves (fold, check-call, bet-raise) by spot (ninemax_search::cell_index): the search-posterior solver's
    /// evidence, empty until the first move
    pub act_cells: Vec<[f64; 3]>,
}

fn read_cells(j: &Value) -> Vec<[f64; 3]> {
    match j.get("act_cells") {
        Some(Value::Array(a)) if a.len() == CELLS * 3 => {
            let f: Vec<f64> = a.iter().map(|x| x.as_f64().unwrap_or(0.0)).collect();
            f.chunks(3).map(|c| [c[0], c[1], c[2]]).collect()
        }
        _ => Vec::new(),
    }
}

/// a player's moves against the network's in the same spots (None before any move was seen)
pub fn opponent_counts(j: &Value, reference: &[[f64; 3]]) -> Option<OpponentCounts> {
    let cells = read_cells(j);
    (!cells.is_empty()).then(|| counts_from_cells(&cells, reference))
}

fn pct(a: i64, b: i64) -> f64 {
    if b != 0 {
        (1000.0 * a as f64 / b as f64).round() / 10.0
    } else {
        -1.0
    }
}

/// a json number as an integer, as nlohmann's get<int64_t> (a float truncates)
fn as_i64(v: &Value) -> i64 {
    v.as_i64()
        .unwrap_or_else(|| v.as_f64().map_or(0, |f| f as i64))
}

fn from_json(j: &Value) -> OpponentStats {
    let g = |k: &str| j.get(k).map_or(0, as_i64);
    let mut s = OpponentStats {
        hands: g("hands"),
        vpip: g("vpip_n"),
        pfr: g("pfr_n"),
        threebet: g("threebet_n"),
        threebet_chance: g("threebet_chances"),
        cbet_folds: g("cbet_folds"),
        cbet_faced: g("cbet_faced"),
        aggressive: g("aggressive"),
        passive: g("passive"),
        saw_flop: g("saw_flop"),
        showdown: g("showdown"),
        preshove: g("preshove_n"), // books before 2026-12-01: 0
        preshove_chance: g("preshove_chances"),
        bet_shown: g("bet_shown_n"), // books before 2026-12-02: 0
        bluff_shown: g("bluff_shown_n"),
        open_chances: g("open_chances"),
        open_bets: g("open_bets_n"),
        ..Default::default()
    };
    if let Some(Value::Array(a)) = j.get("shown") {
        s.shown = a.iter().cloned().collect();
    }
    s.act_cells = read_cells(j); // books before 2026-12-21: empty
                                 // the forgetting counts (books written before 2026-11-17 have none: start empty)
    for (key, dst) in [("recent_x", &mut s.recent_x), ("recent_n", &mut s.recent_n)] {
        if let Some(Value::Array(a)) = j.get(key) {
            if a.len() == 6 {
                for d in 0..6 {
                    dst[d] = a[d].as_f64().unwrap_or(0.0);
                }
            }
        }
    }
    s
}

impl OpponentStats {
    pub fn to_json(&self) -> Value {
        let aggression = if self.passive != 0 {
            (10.0 * self.aggressive as f64 / self.passive as f64).round() / 10.0
        } else {
            -1.0
        };
        json!({"hands": self.hands,
               "vpip": pct(self.vpip, self.hands),
               "pfr": pct(self.pfr, self.hands),
               "threebet": pct(self.threebet, self.threebet_chance),
               "fold_to_cbet": pct(self.cbet_folds, self.cbet_faced),
               "aggression": aggression,
               "went_to_showdown": pct(self.showdown, self.saw_flop),
               "shove": pct(self.preshove, self.preshove_chance),
               "preshove_n": self.preshove, "preshove_chances": self.preshove_chance,
               "bluff_shown": pct(self.bluff_shown, self.bet_shown), "bet_shown_n": self.bet_shown,
               "bluff_shown_n": self.bluff_shown,
               "open_bet": pct(self.open_bets, self.open_chances), "open_bets_n": self.open_bets,
               "open_chances": self.open_chances,
               // the counts, so the book can be read back and the rates recomputed
               "vpip_n": self.vpip, "pfr_n": self.pfr, "threebet_n": self.threebet,
               "threebet_chances": self.threebet_chance, "cbet_folds": self.cbet_folds, "cbet_faced": self.cbet_faced,
               "aggressive": self.aggressive, "passive": self.passive, "saw_flop": self.saw_flop,
               "showdown": self.showdown, "shown": self.shown.iter().cloned().collect::<Vec<_>>(),
               "recent_x": self.recent_x, "recent_n": self.recent_n,
               "act_cells": self.act_cells.iter().flatten().copied().collect::<Vec<f64>>(),
               "profile": profile_json(self, None)}) // the closest player type; not read back
    }
}

type Book = BTreeMap<String, BTreeMap<String, OpponentStats>>;

struct Inner {
    book: Book,
    unsaved: i32,
    store: Option<Arc<Store>>,
}

/// told of every finished hand the book records (gossip's calibration hands): platform, players, actions, the cards
/// shown at showdown, board; public information only
pub type HandSink = Box<
    dyn Fn(&str, &[String], &[SeenAction], &BTreeMap<String, Vec<String>>, &[String]) + Send + Sync,
>;

pub struct OpponentBook {
    path: String,
    inner: Mutex<Inner>,
    sink: Mutex<Option<HandSink>>,
}

/// one player's profile from several books (the fleet's): the counts added, the rates recomputed
pub fn merge_stats(list: &[&Value]) -> Value {
    let mut t = OpponentStats::default();
    for j in list {
        let s = from_json(j);
        t.hands += s.hands;
        t.vpip += s.vpip;
        t.pfr += s.pfr;
        t.threebet += s.threebet;
        t.threebet_chance += s.threebet_chance;
        t.cbet_folds += s.cbet_folds;
        t.cbet_faced += s.cbet_faced;
        t.aggressive += s.aggressive;
        t.passive += s.passive;
        t.saw_flop += s.saw_flop;
        t.showdown += s.showdown;
        t.preshove += s.preshove;
        t.preshove_chance += s.preshove_chance;
        t.bet_shown += s.bet_shown;
        t.bluff_shown += s.bluff_shown;
        t.open_chances += s.open_chances;
        t.open_bets += s.open_bets;
        if !s.act_cells.is_empty() {
            t.act_cells.resize(CELLS, [0.0; 3]);
            for (k, c) in s.act_cells.iter().enumerate() {
                for a in 0..3 {
                    t.act_cells[k][a] += c[a];
                }
            }
        }
        t.shown.extend(s.shown);
    }
    while t.shown.len() > 20 {
        t.shown.pop_front();
    }
    let mut j = t.to_json();
    if let Some(o) = j.as_object_mut() {
        o.remove("recent_x"); // the forgetting counts are each book's own
        o.remove("recent_n");
    }
    j
}

/// every opponent move of a hand: player, kind (0 fold, 1 check-call, 2 bet-raise) and spot
fn hand_moves(players: &[String], acts: &[SeenAction], me: &str) -> Vec<(String, usize, usize)> {
    let mut live = players.len();
    let (mut street, mut raises, mut bet) = (-1, 0usize, false);
    let mut out = Vec::new();
    for a in acts {
        if a.street != street {
            street = a.street;
            raises = 0;
            bet = false;
        }
        let kind = match a.kind.as_str() {
            "fold" => 0,
            "check" | "call" => 1,
            "bet" | "raise" | "allin" => 2,
            _ => continue,
        };
        // before the flop every player but the big blind's check faces the blind
        let facing = if street == 0 { a.kind != "check" } else { bet };
        if a.player != me && (0..4).contains(&street) {
            out.push((
                a.player.clone(),
                kind,
                cell_index(street, facing, raises, live),
            ));
        }
        if kind == 0 {
            live = live.saturating_sub(1);
        } else if kind == 2 {
            raises += 1;
            bet = true;
        }
    }
    out
}

fn prior_of(players: &BTreeMap<String, OpponentStats>) -> RatePrior {
    population_prior(&players.values().collect::<Vec<_>>())
}

fn aggr(kind: &str) -> bool {
    kind == "bet" || kind == "raise" || kind == "allin"
}

impl OpponentBook {
    /// a JSON file; created on the first save
    pub fn new(path: &str) -> OpponentBook {
        let mut book = Book::new();
        if let Some(Value::Object(j)) = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        {
            for (plat, players) in j {
                if let Value::Object(players) = players {
                    let p = book.entry(plat).or_default();
                    for (name, s) in players {
                        p.insert(name, from_json(&s));
                    }
                }
            }
        }
        OpponentBook {
            path: path.to_string(),
            inner: Mutex::new(Inner {
                book,
                unsaved: 0,
                store: None,
            }),
            sink: Mutex::new(None),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// one hand: everything Kestrel saw (players dealt in by username, the actions in order, shown cards, board)
    pub fn record(
        &self,
        platform: &str,
        players: &[String],
        acts: &[SeenAction],
        shown: &BTreeMap<String, Vec<String>>,
        board: &[String],
        me: &str,
    ) {
        if let Some(f) = self.sink.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            f(platform, players, acts, shown, board);
        }
        let mut g = self.lock();
        let mut in_hand: BTreeSet<&str> = players.iter().map(String::as_str).collect();
        in_hand.remove(me);
        // before the flop: who put money in, who raised, who re-raised a single raise (and who had the chance)
        let mut raises = 0;
        let mut aggressor = "";
        let mut vpip = BTreeSet::new();
        let mut pfr = BTreeSet::new();
        let mut three = BTreeSet::new();
        let mut three_chance = BTreeSet::new();
        let mut folded_pre = BTreeSet::new();
        let mut acted_pre = BTreeSet::new();
        let mut shoved_pre = BTreeSet::new();
        for a in acts.iter().filter(|a| a.street == 0) {
            let p = a.player.as_str();
            acted_pre.insert(p);
            if a.kind == "allin" {
                shoved_pre.insert(p);
            }
            if raises == 1 && a.kind != "check" {
                three_chance.insert(p);
            }
            if a.kind == "call" || aggr(&a.kind) {
                vpip.insert(p);
            }
            if aggr(&a.kind) {
                if raises == 1 {
                    three.insert(p);
                }
                raises += 1;
                pfr.insert(p);
                aggressor = p;
            }
            if a.kind == "fold" {
                folded_pre.insert(p);
            }
        }
        // the flop: the pre-flop raiser's first bet (a continuation bet), and who folded to it
        let (mut cbet, mut flop_seen) = (false, false);
        let mut faced = BTreeSet::new();
        let mut folded_cbet = BTreeSet::new();
        for a in acts {
            if a.street < 1 {
                continue;
            }
            flop_seen = true;
            if a.street > 1 {
                break;
            }
            if !cbet && aggr(&a.kind) {
                if a.player != aggressor {
                    break; // someone else bet first: no continuation bet
                }
                cbet = true;
                continue;
            }
            if cbet && a.player != aggressor && !faced.contains(a.player.as_str()) {
                faced.insert(a.player.as_str());
                if a.kind == "fold" {
                    folded_cbet.insert(a.player.as_str());
                }
            }
        }
        if board.len() >= 3 {
            flop_seen = true;
        }
        // the bluff read: who made the last bet or raise after the flop, and whether a river showdown showed nothing
        let mut last_bettor = "";
        for a in acts {
            if a.street >= 1 && aggr(&a.kind) {
                last_bettor = &a.player;
            }
        }
        // after the flop, each street: a player acting while no one has bet yet had the chance to bet first
        let mut open_n: BTreeMap<&str, i64> = BTreeMap::new();
        let mut open_b: BTreeMap<&str, i64> = BTreeMap::new();
        {
            let (mut street, mut bet) = (-1, false);
            for a in acts.iter().filter(|a| a.street >= 1) {
                if a.street != street {
                    street = a.street;
                    bet = false;
                }
                let ag = aggr(&a.kind);
                if !bet && (ag || a.kind == "check") {
                    *open_n.entry(&a.player).or_default() += 1;
                    *open_b.entry(&a.player).or_default() += ag as i64;
                }
                bet |= ag;
            }
        }
        let mut bluff = -1i64; // -1: not read; 0 a made hand; 1 high card
        if !last_bettor.is_empty() && board.len() == 5 {
            if let Some(h) = shown.get(last_bettor).filter(|h| h.len() == 2) {
                let cards: Result<Vec<i32>, String> =
                    h.iter().chain(board.iter()).map(|c| card_from(c)).collect();
                if let Ok(c) = cards {
                    let r = evaluate_7cards(
                        c[0] as u8, c[1] as u8, c[2] as u8, c[3] as u8, c[4] as u8, c[5] as u8,
                        c[6] as u8,
                    );
                    bluff = (r > 6185) as i64; // 6186-7462: high card
                }
            }
        }
        let moves = hand_moves(players, acts, me);
        let plat = g.book.entry(platform.to_string()).or_default();
        for (name, a, cell) in &moves {
            let s = plat.entry(name.clone()).or_default();
            s.act_cells.resize(CELLS, [0.0; 3]);
            s.act_cells[*cell][*a] += 1.0;
        }
        for &name in &in_hand {
            let s = plat.entry(name.to_string()).or_default();
            let (x0, n0) = profile_counts(s, false); // before this hand, for the forgetting counts below
            s.hands += 1;
            s.vpip += vpip.contains(name) as i64;
            s.pfr += pfr.contains(name) as i64;
            s.threebet += three.contains(name) as i64;
            s.threebet_chance += three_chance.contains(name) as i64;
            s.cbet_faced += faced.contains(name) as i64;
            s.cbet_folds += folded_cbet.contains(name) as i64;
            s.preshove_chance += acted_pre.contains(name) as i64;
            s.preshove += shoved_pre.contains(name) as i64;
            if bluff >= 0 && name == last_bettor {
                s.bet_shown += 1;
                s.bluff_shown += bluff;
            }
            if let Some(&n) = open_n.get(name) {
                s.open_chances += n;
                s.open_bets += open_b.get(name).copied().unwrap_or(0);
            }
            if flop_seen && !folded_pre.contains(name) {
                s.saw_flop += 1;
            }
            for a in acts.iter().filter(|a| a.player == name && a.street >= 1) {
                if aggr(&a.kind) {
                    s.aggressive += 1;
                } else if a.kind == "call" {
                    s.passive += 1;
                }
            }
            if let Some(h) = shown.get(name).filter(|h| !h.is_empty()) {
                s.showdown += 1;
                s.shown.push_back(json!({"cards": h, "board": board}));
                while s.shown.len() > 20 {
                    s.shown.pop_front();
                }
            }
            let (x1, n1) = profile_counts(s, false);
            for d in 0..PROFILE_DIM {
                // forget a little, then add this hand's events and chances
                s.recent_x[d] = RECENT_DECAY * s.recent_x[d] + (x1[d] - x0[d]);
                s.recent_n[d] = RECENT_DECAY * s.recent_n[d] + (n1[d] - n0[d]);
            }
        }
        g.unsaved += 1;
        if g.unsaved >= 10 {
            self.save_locked(&mut g);
        }
    }

    fn save_locked(&self, g: &mut Inner) {
        g.unsaved = 0;
        let mut j = Map::new();
        for (plat, players) in &g.book {
            let mut p = Map::new();
            for (name, s) in players {
                p.insert(name.clone(), s.to_json());
            }
            j.insert(plat.clone(), Value::Object(p));
        }
        let j = Value::Object(j);
        if let Some(dir) = std::path::Path::new(&self.path).parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = format!("{}.tmp", self.path);
        if std::fs::write(&tmp, dump_indent1(&j)).is_err() {
            return;
        }
        let _ = std::fs::rename(&tmp, &self.path); // whole or not at all
        if let Some(store) = &g.store {
            let _ = store.put_opponents(&j); // the database is a copy: the file above is saved either way
        }
    }

    /// also save the book into the database
    pub fn set_hand_sink(&self, f: Option<HandSink>) {
        *self.sink.lock().unwrap_or_else(|e| e.into_inner()) = f;
    }

    pub fn set_store(&self, s: Option<Arc<Store>>) {
        self.lock().store = s;
    }

    /// write the book now (it also saves every 10 hands)
    pub fn flush(&self) {
        let mut g = self.lock();
        self.save_locked(&mut g);
    }

    /// {username: stats}, each profile shrunk towards this platform's own players
    pub fn platform(&self, platform: &str) -> Value {
        let g = self.lock();
        let mut out = Map::new();
        let Some(players) = g.book.get(platform) else {
            return Value::Object(out);
        };
        let prior = prior_of(players);
        for (name, s) in players {
            let mut j = s.to_json();
            j["profile"] = profile_json(s, Some(&prior));
            out.insert(name.clone(), j);
        }
        Value::Object(out)
    }

    pub fn player(&self, platform: &str, name: &str) -> Value {
        let g = self.lock();
        let Some(players) = g.book.get(platform) else {
            return Value::Null;
        };
        let Some(s) = players.get(name) else {
            return Value::Null;
        };
        let mut j = s.to_json();
        j["profile"] = profile_json(s, Some(&prior_of(players)));
        j
    }

    pub fn platforms(&self) -> Value {
        let g = self.lock();
        Value::Array(
            g.book
                .iter()
                .map(|(p, players)| json!({"platform": p, "players": players.len()}))
                .collect(),
        )
    }

    /// a short line for a seat: "VPIP/PFR/3B · hands", or "" when there is nothing yet
    pub fn hud(&self, platform: &str, name: &str) -> String {
        let g = self.lock();
        let Some(players) = g.book.get(platform) else {
            return String::new();
        };
        let Some(s) = players.get(name).filter(|s| s.hands != 0) else {
            return String::new();
        };
        let r = |a: i64, b: i64| {
            if b != 0 {
                ((100.0 * a as f64 / b as f64).round() as i32).to_string()
            } else {
                "-".to_string()
            }
        };
        let mut line = format!(
            "{}/{}/{} · {}h",
            r(s.vpip, s.hands),
            r(s.pfr, s.hands),
            r(s.threebet, s.threebet_chance),
            s.hands
        );
        let pr = profile_json(s, Some(&prior_of(players)));
        if pr["settled"].as_bool() == Some(true) {
            line += &format!(" · {}", pr["type"].as_str().unwrap_or(""));
        }
        line
    }

    /// the k players most like this one (cosine similarity of their profiles), on this platform or (all) every
    /// platform, among those with at least min_hands
    pub fn similar(
        &self,
        platform: &str,
        name: &str,
        k: usize,
        all: bool,
        min_hands: i64,
    ) -> Value {
        let g = self.lock();
        let Some(me) = g.book.get(platform).and_then(|p| p.get(name)) else {
            return json!([]);
        };
        let v = profile_vector(&profile_rates(me));
        let mut found: Vec<(f64, Value)> = vec![];
        for (plat, players) in &g.book {
            if !all && plat != platform {
                continue;
            }
            for (who, s) in players {
                if (plat == platform && who == name) || s.hands < min_hands {
                    continue;
                }
                let w = profile_vector(&profile_rates(s));
                let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
                for d in 0..PROFILE_DIM {
                    ab += v[d] * w[d];
                    aa += v[d] * v[d];
                    bb += w[d] * w[d];
                }
                let c = if aa > 0.0 && bb > 0.0 {
                    ab / (aa * bb).sqrt()
                } else {
                    0.0
                };
                found.push((
                    c,
                    json!({"platform": plat, "player": who, "hands": s.hands, "similarity": (c * 1000.0).round() / 1000.0}),
                ));
            }
        }
        // std::sort by similarity, descending: sorted as (similarity, index) pairs so ties land where the C++ puts them
        let mut order: Vec<(f64, usize)> =
            found.iter().enumerate().map(|(i, f)| (f.0, i)).collect();
        std_sort(&mut order, |a, b| a.0 > b.0);
        Value::Array(
            order
                .iter()
                .take(k)
                .map(|&(_, i)| found[i].1.clone())
                .collect(),
        )
    }
}
