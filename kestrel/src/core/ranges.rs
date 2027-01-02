//! Hand ranges read from betting, with a stated coverage: for each player in a finished hand, the set of holdings
//! that contains the real one at a calibrated rate (80% or 90%), for study after the hand.
//!
//! The filter is research's (`kestrel-research` scripts/kestrel_ranges.py): every two-card combination starts equally
//! likely and is reweighted after each of the player's actions by an action model's P(fold, check/call, bet/raise |
//! the combination's strength, the street, the bets and actions before it on the street, players dealt in, players
//! still in). Only what Kestrel's records keep is used: no amounts and no seats, so a gossip hand reads like a local
//! one. The set is conformal (APS): the most likely combinations, in order, until their mass reaches the street's
//! threshold, calibrated on Pluribus's hands, where every card is known. Measured there (prereg
//! 2026-12-20-kestrel-ranges): each street within 2 points of its target; after two actions or more the median set at
//! 80% holds about a fifth of the combinations. Thresholds are fixed: updating them online, per opponent, did not pass
//! (2026-12-20-adaptive-ranges). The guarantee is on average over hands and for players like those pros.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use serde_json::{json, Value};

use crate::cards::eval::evaluate;

/// research's export: the action model's trees, the pre-flop strength table and the per-street thresholds
const MODEL: &str = include_str!("ranges-model.json");
const RANKS: &[u8] = b"23456789TJQKA";
const SUITS: &[u8] = b"cdhs";
pub const STREETS: [&str; 4] = ["preflop", "flop", "turn", "river"];
/// the levels the thresholds were calibrated for: 1 - alpha is the coverage
pub const ALPHAS: [&str; 2] = ["0.1", "0.2"];
/// the most actions a hand may have to be read
pub const MAX_ACTIONS: usize = 200;

struct Tree {
    feature: Vec<usize>,
    threshold: Vec<f64>,
    left: Vec<usize>,
    right: Vec<usize>,
    leaf: Vec<bool>,
    value: Vec<f64>,
}

pub struct Model {
    baseline: [f64; 3],
    rounds: Vec<[Tree; 3]>,
    preflop: BTreeMap<String, f64>,
    thresholds: BTreeMap<String, [f64; 4]>,
}

/// the two cards of each of the 1,326 combinations, in research's order (cards as rank * 4 + suit)
pub fn combos() -> &'static [(u8, u8)] {
    static C: OnceLock<Vec<(u8, u8)>> = OnceLock::new();
    C.get_or_init(|| {
        let mut v = Vec::with_capacity(1326);
        for a in 0..52u8 {
            for b in a + 1..52 {
                v.push((a, b));
            }
        }
        v
    })
}

pub fn card(s: &str) -> Option<u8> {
    let b = s.as_bytes();
    if b.len() != 2 {
        return None;
    }
    let r = RANKS.iter().position(|&x| x == b[0])?;
    let s = SUITS.iter().position(|&x| x == b[1])?;
    Some((r * 4 + s) as u8)
}

pub fn card_str(c: u8) -> String {
    format!(
        "{}{}",
        RANKS[(c >> 2) as usize] as char,
        SUITS[(c & 3) as usize] as char
    )
}

/// the hand's class as research writes it: AA, AKs, AKo
fn class(a: u8, b: u8) -> String {
    let (hi, lo) = if a >> 2 >= b >> 2 { (a, b) } else { (b, a) };
    let (h, l) = (
        RANKS[(hi >> 2) as usize] as char,
        RANKS[(lo >> 2) as usize] as char,
    );
    if hi >> 2 == lo >> 2 {
        format!("{h}{l}")
    } else {
        format!("{h}{l}{}", if hi & 3 == lo & 3 { 's' } else { 'o' })
    }
}

fn tree(v: &Value) -> Option<Tree> {
    let f = |k: &str| v.get(k)?.as_array().cloned();
    let ints = |k: &str| -> Option<Vec<usize>> {
        f(k)?
            .iter()
            .map(|x| x.as_u64().map(|x| x as usize))
            .collect()
    };
    let floats =
        |k: &str| -> Option<Vec<f64>> { f(k)?.iter().map(Value::as_f64).collect::<Option<_>>() };
    let t = Tree {
        feature: ints("feature")?,
        threshold: floats("threshold")?,
        left: ints("left")?,
        right: ints("right")?,
        leaf: ints("leaf")?.into_iter().map(|x| x != 0).collect(),
        value: floats("value")?,
    };
    let n = t.leaf.len();
    let ok = n > 0
        && [
            t.feature.len(),
            t.threshold.len(),
            t.left.len(),
            t.right.len(),
            t.value.len(),
        ]
        .iter()
        .all(|&m| m == n)
        && (0..n).all(|i| t.leaf[i] || (t.left[i] < n && t.right[i] < n && t.feature[i] < 11));
    ok.then_some(t)
}

impl Model {
    pub fn parse(text: &str) -> Result<Model, String> {
        let bad = |w: &str| format!("ranges model: {w}");
        let j: Value = serde_json::from_str(text).map_err(|e| bad(&e.to_string()))?;
        if j["format"] != "kestrel-ranges/1" {
            return Err(bad("not kestrel-ranges/1"));
        }
        let t = &j["trees"];
        let b: Vec<f64> = t["baseline"]
            .as_array()
            .ok_or_else(|| bad("baseline"))?
            .iter()
            .filter_map(Value::as_f64)
            .collect();
        let baseline: [f64; 3] = b.try_into().map_err(|_| bad("baseline"))?;
        let mut rounds = vec![];
        for r in t["rounds"].as_array().ok_or_else(|| bad("rounds"))? {
            let per: Vec<Tree> = r
                .as_array()
                .ok_or_else(|| bad("a round"))?
                .iter()
                .map(tree)
                .collect::<Option<_>>()
                .ok_or_else(|| bad("a tree"))?;
            rounds.push(per.try_into().map_err(|_| bad("three trees a round"))?);
        }
        let preflop = j["preflop_vs_random"]
            .as_object()
            .ok_or_else(|| bad("preflop table"))?
            .iter()
            .map(|(k, v)| v.as_f64().map(|v| (k.clone(), v)))
            .collect::<Option<BTreeMap<_, _>>>()
            .filter(|m| m.len() == 169)
            .ok_or_else(|| bad("preflop table"))?;
        let mut thresholds = BTreeMap::new();
        for a in ALPHAS {
            let s = &j["thresholds"][a];
            let mut q = [0.0; 4];
            for (i, st) in STREETS.iter().enumerate() {
                q[i] = s[*st].as_f64().ok_or_else(|| bad("thresholds"))?;
            }
            thresholds.insert(a.to_string(), q);
        }
        Ok(Model {
            baseline,
            rounds,
            preflop,
            thresholds,
        })
    }

    /// Resolve the ranges model, installable the way the net models are: an explicit
    /// `KESTREL_RANGES_MODEL` file path wins; else an installed `<models_dir>/ranges-model.json`;
    /// else the compiled-in default. A present override that cannot be read or parsed is an
    /// error — once an operator installs one, we never silently fall back to the default.
    fn load(models_dir: &Path, env_override: Option<&str>) -> Result<Model, String> {
        if let Some(p) = env_override.filter(|p| !p.is_empty()) {
            let text = std::fs::read_to_string(p)
                .map_err(|e| format!("ranges model KESTREL_RANGES_MODEL {p}: {e}"))?;
            return Model::parse(&text);
        }
        let installed = models_dir.join("ranges-model.json");
        if installed.is_file() {
            let text = std::fs::read_to_string(&installed)
                .map_err(|e| format!("ranges model {}: {e}", installed.display()))?;
            return Model::parse(&text);
        }
        Model::parse(MODEL)
    }

    /// the ranges model: an installed one (see [`Model::load`]) or the shipped default.
    ///
    /// Resolved and parsed once. A bad installed or overridden model returns `Err` (surfaced by
    /// the ranges endpoints) instead of panicking, so a malformed file in the models directory
    /// cannot crash the request path; the compiled-in default always parses.
    pub fn get() -> Result<&'static Model, String> {
        static M: OnceLock<Result<Model, String>> = OnceLock::new();
        M.get_or_init(|| {
            let env = std::env::var("KESTREL_RANGES_MODEL").ok();
            let dir = super::models::default_models_dir();
            Model::load(Path::new(&dir), env.as_deref())
        })
        .as_ref()
        .map_err(|e| e.clone())
    }

    /// P(fold, check/call, bet/raise) for one feature row, as sklearn's HistGradientBoosting computes it
    pub fn proba(&self, x: &[f64; 11]) -> [f64; 3] {
        let mut raw = self.baseline;
        for r in &self.rounds {
            for (c, t) in r.iter().enumerate() {
                let mut i = 0;
                while !t.leaf[i] {
                    i = if x[t.feature[i]] <= t.threshold[i] {
                        t.left[i]
                    } else {
                        t.right[i]
                    };
                }
                raw[c] += t.value[i];
            }
        }
        let m = raw.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        let e = raw.map(|r| (r - m).exp());
        let s: f64 = e.iter().sum();
        e.map(|x| x / s)
    }

    /// the threshold on the APS score for a street at a level ("0.1" or "0.2")
    pub fn threshold(&self, alpha: &str, street: usize) -> Option<f64> {
        self.thresholds.get(alpha).map(|q| q[street.min(3)])
    }

    /// (strength, flush draw, straight draw) of every combination not touching the board, by combination index
    pub fn strengths(&self, board: &[u8]) -> Vec<Option<[f64; 3]>> {
        let all = combos();
        let mut out = vec![None; all.len()];
        if board.is_empty() {
            for (k, &(a, b)) in all.iter().enumerate() {
                out[k] = self.preflop.get(&class(a, b)).map(|&v| [v, 0.0, 0.0]);
            }
            return out;
        }
        let ok: Vec<usize> = (0..all.len())
            .filter(|&k| !board.contains(&all[k].0) && !board.contains(&all[k].1))
            .collect();
        let mut cards = board.to_vec();
        cards.extend([0, 0]);
        let ranks: Vec<u32> = ok
            .iter()
            .map(|&k| {
                let n = cards.len();
                cards[n - 2] = all[k].0;
                cards[n - 1] = all[k].1;
                evaluate(&cards)
            })
            .collect();
        let mut sorted = ranks.clone();
        sorted.sort_unstable();
        let denom = (ok.len().max(2) - 1) as f64;
        let open = board.len() < 5;
        for (i, &k) in ok.iter().enumerate() {
            // Kestrel's ranks are lower for better hands: beaten = those ranked above (worse)
            let worse = sorted.len() - sorted.partition_point(|&r| r <= ranks[i]);
            let tied = sorted.partition_point(|&r| r <= ranks[i])
                - sorted.partition_point(|&r| r < ranks[i]);
            let pct = (worse as f64 + 0.5 * (tied as f64 - 1.0)) / denom;
            let (a, b) = all[k];
            let mut suits = [0u8; 4];
            for &c in board.iter().chain([&a, &b]) {
                suits[(c & 3) as usize] += 1;
            }
            let fd = open && suits.iter().max() == Some(&4);
            let mut rs: Vec<u8> = board.iter().chain([&a, &b]).map(|c| c >> 2).collect();
            rs.sort_unstable();
            rs.dedup();
            let (mut run, mut best) = (1, 1);
            for w in rs.windows(2) {
                run = if w[1] == w[0] + 1 { run + 1 } else { 1 };
                best = best.max(run);
            }
            out[k] = Some([pct, fd as u8 as f64, (open && best >= 4) as u8 as f64]);
        }
        out
    }
}

/// one action as Kestrel records it: who (an index into the players), the street (0-3), the kind
#[derive(Clone, Debug)]
pub struct Act {
    pub player: usize,
    pub street: usize,
    pub kind: String,
}

fn class_of(kind: &str) -> Option<usize> {
    match kind {
        "fold" => Some(0),
        "check" | "call" => Some(1),
        "bet" | "raise" | "allin" => Some(2),
        _ => None,
    }
}

/// a player's posterior after their last action on a street
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub player: usize,
    pub street: usize,
    pub actions: usize,
    pub last: bool,
    /// (combination index, probability), most likely first; ties in combination order
    pub ranked: Vec<(usize, f64)>,
}

impl Snapshot {
    /// how many of the ranked combinations the set at threshold q holds (APS: cumulative mass up to q)
    pub fn size(&self, q: f64) -> usize {
        let mut cum = 0.0;
        let mut n = 0;
        for &(_, p) in &self.ranked {
            cum += p;
            if cum > q + 1e-12 {
                break;
            }
            n += 1;
        }
        n
    }

    /// the APS score of a holding: the mass up to and including it; None if it was ruled out
    pub fn score(&self, combo: usize) -> Option<f64> {
        let mut cum = 0.0;
        for &(k, p) in &self.ranked {
            cum += p;
            if k == combo {
                return Some(cum);
            }
        }
        None
    }
}

/// every player's street-end posteriors in one hand. `board` is the final board; `blocked` are cards known not to be
/// in anyone's hand (the reader's own); `skip` players are not read (the reader)
pub fn read_hand(
    m: &Model,
    players: usize,
    acts: &[Act],
    board: &[u8],
    blocked: &[u8],
    skip: &[usize],
) -> Vec<Snapshot> {
    let all = combos();
    let upto = [0usize, 3, 4, 5];
    let mut cache: BTreeMap<usize, Vec<Option<[f64; 3]>>> = BTreeMap::new();
    let mut logp: BTreeMap<usize, Vec<f64>> = BTreeMap::new();
    let mut count: BTreeMap<usize, usize> = BTreeMap::new();
    let mut out = vec![];
    let (mut street, mut bets, mut before) = (0usize, 0.0, 0.0);
    let mut folded = vec![false; players];
    // each action's player: is it their last action, and is their next one on a later street (one pass, backwards)
    let mut street_end = vec![false; acts.len()];
    let mut is_last = vec![false; acts.len()];
    let mut next_street: BTreeMap<usize, usize> = BTreeMap::new();
    for (i, a) in acts.iter().enumerate().rev() {
        match next_street.get(&a.player) {
            None => (is_last[i], street_end[i]) = (true, true),
            Some(&s) => street_end[i] = s != a.street,
        }
        next_street.insert(a.player, a.street);
    }
    for (i, a) in acts.iter().enumerate() {
        if a.street != street {
            street = a.street;
            bets = 0.0;
            before = 0.0;
        }
        let y = class_of(&a.kind);
        let seen = &board[..upto[street.min(3)].min(board.len())];
        if let (Some(y), false, true) = (y, skip.contains(&a.player), a.player < players) {
            let st = cache.entry(seen.len()).or_insert_with(|| m.strengths(seen));
            let others = (0..players)
                .filter(|&j| j != a.player && !folded[j])
                .count() as f64;
            let lp = logp.entry(a.player).or_insert_with(|| vec![0.0; all.len()]);
            let avail = |k: usize| {
                st[k].is_some() && !blocked.contains(&all[k].0) && !blocked.contains(&all[k].1)
            };
            // combinations of equal strength share a row: about 170 rows before the flop, not 1,326
            let mut memo: std::collections::HashMap<[u64; 3], f64> = Default::default();
            for k in (0..all.len()).filter(|&k| avail(k)) {
                let s = st[k].unwrap_or_default();
                let p = *memo.entry(s.map(f64::to_bits)).or_insert_with(|| {
                    let mut x = [0.0; 11];
                    x[..3].copy_from_slice(&s);
                    x[3 + street.min(3)] = 1.0;
                    x[7] = bets;
                    x[8] = before;
                    x[9] = players as f64;
                    x[10] = others;
                    m.proba(&x)[y].clamp(1e-6, 1.0).ln()
                });
                lp[k] += p;
            }
            *count.entry(a.player).or_default() += 1;
            let last = is_last[i];
            if street_end[i] {
                let ks: Vec<usize> = (0..all.len()).filter(|&k| avail(k)).collect();
                let mx = ks.iter().map(|&k| lp[k]).fold(f64::NEG_INFINITY, f64::max);
                let w: Vec<f64> = ks.iter().map(|&k| (lp[k] - mx).exp()).collect();
                let tot: f64 = w.iter().sum();
                let mut ranked: Vec<(usize, f64)> =
                    ks.iter().zip(&w).map(|(&k, &p)| (k, p / tot)).collect();
                ranked.sort_by(|x, y| y.1.total_cmp(&x.1)); // stable: ties stay in combination order
                out.push(Snapshot {
                    player: a.player,
                    street: street.min(3),
                    actions: count[&a.player],
                    last,
                    ranked,
                });
            }
        }
        if a.kind == "fold" && a.player < players {
            folded[a.player] = true;
        } else if y == Some(2) {
            bets += 1.0;
        }
        before += 1.0;
    }
    out
}

/// a hand in gossip's calibration form ({players, actions: [{player, street, kind}], shown, board}, plus `me`, the
/// reader's name, and `cards`, its own two) read at level alpha: each player's final range, by hand class
pub fn ranges_json(m: &Model, hand: &Value, alpha: &str) -> Result<Value, String> {
    let players: Vec<String> = hand["players"]
        .as_array()
        .ok_or("players: a list of names")?
        .iter()
        .map(|p| p.as_str().map(String::from))
        .collect::<Option<_>>()
        .ok_or("players: a list of names")?;
    if players.is_empty() || players.len() > 10 {
        return Err("players: one to ten".into());
    }
    let seat = |p: &str| players.iter().position(|x| x == p);
    let list = hand["actions"].as_array().map_or(&[][..], Vec::as_slice);
    // each action reweights 1,326 combinations through the model: a hand has well under 100 of them
    if list.len() > MAX_ACTIONS {
        return Err(format!("actions: at most {MAX_ACTIONS}"));
    }
    let mut acts = vec![];
    for a in list {
        let (Some(p), Some(st), Some(k)) = (
            a["player"].as_str().and_then(seat),
            a["street"].as_u64().filter(|&s| s < 4),
            a["kind"].as_str().filter(|k| class_of(k).is_some()),
        ) else {
            return Err("an action is a seated player, a street 0-3 and a kind".into());
        };
        acts.push(Act {
            player: p,
            street: st as usize,
            kind: k.into(),
        });
    }
    let cards_of = |v: &Value| -> Result<Vec<u8>, String> {
        v.as_array()
            .into_iter()
            .flatten()
            .map(|c| {
                c.as_str()
                    .and_then(card)
                    .ok_or_else(|| format!("bad card {c}"))
            })
            .collect()
    };
    let board = cards_of(&hand["board"])?;
    let blocked = cards_of(&hand["cards"])?;
    if board.len() > 5 || blocked.len() > 2 {
        return Err("board: up to five cards; cards: your two".into());
    }
    let mut skip = vec![];
    if let Some(i) = hand["me"].as_str().and_then(seat) {
        skip.push(i);
    }
    let q_of = |st: usize| {
        m.threshold(alpha, st)
            .ok_or(format!("alpha: one of {ALPHAS:?}"))
    };
    q_of(0)?;
    let all = combos();
    let mut out = vec![];
    for s in read_hand(m, players.len(), &acts, &board, &blocked, &skip)
        .into_iter()
        .filter(|s| s.last)
    {
        let q = q_of(s.street)?;
        let n = s.size(q);
        let mut by_class: BTreeMap<String, (u32, u32)> = BTreeMap::new();
        for (j, &(k, _)) in s.ranked.iter().enumerate() {
            let e = by_class.entry(class(all[k].0, all[k].1)).or_default();
            e.1 += 1;
            if j < n {
                e.0 += 1;
            }
        }
        let classes: serde_json::Map<String, Value> = by_class
            .into_iter()
            .filter(|(_, (i, _))| *i > 0)
            .map(|(c, (i, t))| (c, json!((i as f64 / t as f64 * 1000.0).round() / 1000.0)))
            .collect();
        let name = &players[s.player];
        let mut r = json!({
            "player": name, "street": STREETS[s.street], "actions": s.actions,
            "combos": n, "available": s.ranked.len(),
            "share": ((n as f64 / s.ranked.len().max(1) as f64) * 1000.0).round() / 1000.0,
            "classes": classes,
            "likeliest": s.ranked.iter().take(5)
                .map(|&(k, p)| json!([format!("{}{}", card_str(all[k].0), card_str(all[k].1)), (p * 1e4).round() / 1e4]))
                .collect::<Vec<_>>(),
        });
        // a shown hand says whether the range held it; shown hands are a selected sample (losers muck)
        if let Some(c) = hand["shown"][name].as_array() {
            let cs: Vec<u8> = c.iter().filter_map(|x| x.as_str().and_then(card)).collect();
            if let [a, b] = cs[..] {
                let k = all.iter().position(|&x| x == (a.min(b), a.max(b)));
                if let Some(k) = k {
                    r["shown_in_range"] = json!(s.score(k).is_some_and(|x| x <= q + 1e-12));
                }
            }
        }
        out.push(r);
    }
    Ok(
        json!({"alpha": alpha.parse::<f64>().unwrap_or(0.0), "coverage": 1.0 - alpha.parse::<f64>().unwrap_or(0.0), "ranges": out}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos_and_cards_are_researchs() {
        let c = combos();
        assert_eq!(c.len(), 1326);
        assert_eq!(c[0], (0, 1)); // 2c2d
        assert_eq!(card("Ah"), Some(50));
        assert_eq!(card_str(50), "Ah");
        assert_eq!(class(card("Ah").unwrap(), card("Kh").unwrap()), "AKs");
        assert_eq!(class(card("2c").unwrap(), card("Ad").unwrap()), "A2o");
        assert_eq!(class(card("7c").unwrap(), card("7d").unwrap()), "77");
    }

    #[test]
    fn load_prefers_env_override_then_installed_then_default() {
        // no override, empty models dir -> the shipped default parses
        let empty = tempfile::tempdir().unwrap();
        Model::load(empty.path(), None).expect("bundled default loads");

        // an installed <models_dir>/ranges-model.json is used
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ranges-model.json"), MODEL).unwrap();
        Model::load(dir.path(), None).expect("installed model loads");

        // an explicit env-override path wins
        let f = tempfile::Builder::new().suffix(".json").tempfile().unwrap();
        std::fs::write(f.path(), MODEL).unwrap();
        Model::load(empty.path(), Some(&f.path().to_string_lossy())).expect("override loads");

        // an empty override string is ignored (falls through to the default)
        Model::load(empty.path(), Some("")).expect("empty override ignored");
    }

    #[test]
    fn load_errors_on_bad_override_never_silently_defaults() {
        let empty = tempfile::tempdir().unwrap();
        // missing file
        assert!(Model::load(empty.path(), Some("/no/such/ranges-model.json")).is_err());
        // present but unparseable JSON
        let bad = tempfile::Builder::new().suffix(".json").tempfile().unwrap();
        std::fs::write(bad.path(), b"{ not valid").unwrap();
        assert!(Model::load(empty.path(), Some(&bad.path().to_string_lossy())).is_err());
        // present, valid JSON, wrong format tag
        let wrong = tempfile::Builder::new().suffix(".json").tempfile().unwrap();
        std::fs::write(wrong.path(), br#"{"format":"nope"}"#).unwrap();
        assert!(Model::load(empty.path(), Some(&wrong.path().to_string_lossy())).is_err());
    }
}
