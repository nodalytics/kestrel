//! Opponent profiles (`profile.cpp`): an opponent's statistics as a vector, compared by cosine similarity with
//! reference player types (nit, TAG, LAG, maniac, calling station, loose-passive) and with the other players Kestrel
//! has met.
//!
//! Six rates: VPIP, pre-flop raise, 3-bet, fold to a continuation bet, post-flop aggression frequency and went to
//! showdown. Each is pulled towards a prior by how few chances it had, centred on the types' average and divided by
//! their spread, with the pre-flop rates weighted double (3-bet x1.5). The prior is the platform's own population when
//! there is one (empirical Bayes, population_prior). The reference rates name a style; they do not measure it.

use std::sync::OnceLock;

use serde_json::{json, Value};

use super::opponents::OpponentStats;
use crate::core::ninemax_search::OpponentTilt;
use crate::core::random::std_sort;

pub const PROFILE_DIM: usize = 6;
type Rates = [f64; PROFILE_DIM];

/// forgetting: each hand the recent counts are multiplied by this before the hand's events are added (a
/// Beta-Bernoulli filter: half-life about 49 hands)
pub const RECENT_DECAY: f64 = 0.986;
const PRIOR: f64 = 8.0; // chances of prior weight on each rate
const SETTLED: i64 = 30; // hands before a type is shown

pub struct PlayerType {
    pub name: &'static str,
    pub about: &'static str,
    /// vpip, pfr, 3-bet, fold to c-bet, aggression frequency, went to showdown
    pub rates: Rates,
}

pub fn player_types() -> &'static [PlayerType] {
    //                                                                                         vpip  pfr   3bet  f-cb  aggr  wtsd
    static TYPES: [PlayerType; 6] = [
        PlayerType {
            name: "nit",
            about: "plays few hands, raises them, folds a lot after the flop",
            rates: [0.13, 0.10, 0.03, 0.60, 0.45, 0.22],
        },
        PlayerType {
            name: "tag",
            about: "tight-aggressive: a selective range played with raises",
            rates: [0.20, 0.16, 0.06, 0.50, 0.55, 0.26],
        },
        PlayerType {
            name: "lag",
            about: "loose-aggressive: many hands, mostly raised, keeps betting",
            rates: [0.32, 0.26, 0.10, 0.40, 0.60, 0.28],
        },
        PlayerType {
            name: "maniac",
            about: "plays most hands and raises them; bets and raises after the flop",
            rates: [0.60, 0.45, 0.20, 0.25, 0.75, 0.32],
        },
        PlayerType {
            name: "station",
            about: "calling station: plays many hands, rarely raises, calls down",
            rates: [0.50, 0.05, 0.01, 0.20, 0.15, 0.42],
        },
        PlayerType {
            name: "loose-passive",
            about: "limps and calls many hands, folds when it misses",
            rates: [0.40, 0.10, 0.03, 0.45, 0.30, 0.30],
        },
    ];
    &TYPES
}

struct Norm {
    mean: Rates,
    spread: Rates,
}

fn norm() -> &'static Norm {
    static N: OnceLock<Norm> = OnceLock::new();
    N.get_or_init(|| {
        let t = player_types();
        let mut r = Norm {
            mean: [0.0; PROFILE_DIM],
            spread: [0.0; PROFILE_DIM],
        };
        for d in 0..PROFILE_DIM {
            let mut m = 0.0;
            for x in t {
                m += x.rates[d];
            }
            m /= t.len() as f64;
            let mut v = 0.0;
            for x in t {
                v += (x.rates[d] - m) * (x.rates[d] - m);
            }
            r.mean[d] = m;
            r.spread[d] = (v / t.len() as f64).sqrt().max(0.02);
        }
        r
    })
}

fn cos6(a: &Rates, b: &Rates) -> f64 {
    let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
    for d in 0..PROFILE_DIM {
        ab += a[d] * b[d];
        aa += a[d] * a[d];
        bb += b[d] * b[d];
    }
    if aa > 0.0 && bb > 0.0 {
        ab / (aa * bb).sqrt()
    } else {
        0.0
    }
}

/// the six rates' events x and chances n: lifetime counts, or the recent (forgetting) ones
pub fn profile_counts(s: &OpponentStats, recent: bool) -> (Rates, Rates) {
    if recent {
        return (s.recent_x, s.recent_n);
    }
    (
        [
            s.vpip as f64,
            s.pfr as f64,
            s.threebet as f64,
            s.cbet_folds as f64,
            s.aggressive as f64,
            s.showdown as f64,
        ],
        [
            s.hands as f64,
            s.hands as f64,
            s.threebet_chance as f64,
            s.cbet_faced as f64,
            (s.aggressive + s.passive) as f64,
            s.saw_flop as f64,
        ],
    )
}

/// the prior each rate is shrunk towards: a mean and a strength (in chances)
#[derive(Clone, Debug, Default)]
pub struct RatePrior {
    pub mean: Rates,
    pub strength: Rates,
    /// players the prior was fitted on (0: the reference types)
    pub players: i32,
}

/// Empirical Bayes: fitted to a platform's own players by the method of moments; the reference types' average with
/// strength 8 for a rate with fewer than 5 players with enough chances
pub fn population_prior(players: &[&OpponentStats]) -> RatePrior {
    let nm = norm();
    let mut p = RatePrior {
        mean: nm.mean,
        strength: [PRIOR; PROFILE_DIM],
        players: 0,
    };
    let mut fitted = 0i32;
    for d in 0..PROFILE_DIM {
        let (mut sx, mut sn) = (0.0, 0.0);
        let mut r: Vec<(f64, f64)> = vec![]; // (rate, chances) of players with enough chances
        for s in players {
            let (x, n) = profile_counts(s, false);
            if n[d] >= 10.0 {
                r.push((x[d] / n[d], n[d]));
                sx += x[d];
                sn += n[d];
            }
        }
        if r.len() < 5 {
            continue;
        }
        let m = (sx / sn).clamp(0.01, 0.99);
        let (mut var, mut noise) = (0.0, 0.0);
        for &(rate, n) in &r {
            var += (rate - m) * (rate - m);
            noise += m * (1.0 - m) / n;
        }
        var /= r.len() as f64;
        noise /= r.len() as f64;
        let between = (var - noise).max(1e-4); // how much players truly differ
        p.mean[d] = m;
        p.strength[d] = (m * (1.0 - m) / between - 1.0).clamp(2.0, 200.0); // the Beta prior's a + b
        fitted = fitted.max(r.len() as i32);
    }
    p.players = fitted;
    p
}

/// the player's rates, each pulled towards the types' average by its number of chances
pub fn profile_rates(s: &OpponentStats) -> Rates {
    let (x, n) = profile_counts(s, false);
    let nm = norm();
    std::array::from_fn(|d| (x[d] + PRIOR * nm.mean[d]) / (n[d] + PRIOR))
}

// the posterior mean of each rate under a prior (Beta-binomial)
fn shrunk(s: &OpponentStats, p: &RatePrior, recent: bool) -> Rates {
    let (x, n) = profile_counts(s, recent);
    std::array::from_fn(|d| (x[d] + p.strength[d] * p.mean[d]) / (n[d] + p.strength[d]))
}

/// the vector compared: rates centred on the types' average and scaled by their spread, the pre-flop rates weighted
/// double (3-bet 1.5): they rest on many more chances, and are what HUD guides type players by
pub fn profile_vector(rates: &Rates) -> Rates {
    const WEIGHT: Rates = [2.0, 2.0, 1.5, 1.0, 1.0, 1.0];
    let n = norm();
    std::array::from_fn(|d| WEIGHT[d] * (rates[d] - n.mean[d]) / n.spread[d])
}

/// x rounded half away from zero, as std::round
fn r3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// {type, similarity, runner_up, runner_up_similarity, hands, settled, rates, prior, recent: {type, similarity, hands,
/// settled}, change_z, changed}
pub fn profile_json(s: &OpponentStats, prior: Option<&RatePrior>) -> Value {
    let types = RatePrior {
        mean: norm().mean,
        strength: [PRIOR; PROFILE_DIM],
        players: 0,
    };
    let p = prior.unwrap_or(&types);
    let classify = |rates: &Rates| {
        let v = profile_vector(rates);
        let mut sims: Vec<(f64, &'static str)> = player_types()
            .iter()
            .map(|t| (cos6(&v, &profile_vector(&t.rates)), t.name))
            .collect();
        // std::sort with std::greater<> on (similarity, name)
        std_sort(&mut sims, |a, b| match a.0.partial_cmp(&b.0) {
            Some(std::cmp::Ordering::Greater) => true,
            Some(std::cmp::Ordering::Less) => false,
            _ => a.1 > b.1,
        });
        sims
    };
    let rates = shrunk(s, p, false);
    let life = classify(&rates);
    let recent = classify(&shrunk(s, p, true));
    let recent_hands = s.recent_n[0]; // the forgetting count of hands (chances for VPIP)
    let settled = s.hands >= SETTLED;
    let recent_settled = recent_hands >= 20.0;
    // evidence of a change: the largest z of a pre-flop rate's recent value against the lifetime one
    let mut change_z = 0.0f64;
    for d in 0..3 {
        if s.recent_n[d] < 10.0 {
            continue;
        }
        let pp = rates[d].clamp(0.01, 0.99);
        let q = s.recent_x[d] / s.recent_n[d];
        change_z = change_z.max((q - pp).abs() / (pp * (1.0 - pp) / s.recent_n[d]).sqrt());
    }
    let rj: Vec<f64> = rates.iter().map(|&x| r3(x)).collect();
    let pm: Vec<f64> = p.mean.iter().map(|&x| r3(x)).collect();
    let ps: Vec<f64> = p
        .strength
        .iter()
        .map(|&x| (x * 10.0).round() / 10.0)
        .collect();
    json!({"type": life[0].1, "similarity": r3(life[0].0), "runner_up": life[1].1,
           "runner_up_similarity": r3(life[1].0), "hands": s.hands, "settled": settled, "rates": rj,
           "prior": {"mean": pm, "strength": ps, "players": p.players},
           "recent": {"type": recent[0].1, "similarity": r3(recent[0].0), "hands": r3(recent_hands),
                      "settled": recent_settled},
           "change_z": r3(change_z),
           "changed": settled && recent_settled && recent[0].1 != life[0].1 && change_z >= 3.0})
}

/// safe exploitation: how an opponent plays as a tilt of the network, from a player's statistics with their profile:
/// each tendency's z against the platform's population, clamped to +-2, scaled by 0.5 and by the evidence
/// n / (n + 100), as a factor exp(.) on fold, call and raise. A player seen for a few hands gets factors near 1.
pub fn opponent_tilt(st: &Value) -> OpponentTilt {
    let mut t = OpponentTilt::default();
    let Some(pr) = st.as_object().and_then(|o| o.get("profile")) else {
        return t;
    };
    let (Some(rates), Some(prior)) = (pr.get("rates"), pr.get("prior")) else {
        return t;
    };
    let num = |v: &Value| v.as_f64().unwrap_or(0.0);
    let z = |d: usize| {
        // the shrunk rate against the population, in prior standard deviations
        let r = num(&rates[d]);
        let m = num(&prior["mean"][d]).clamp(0.01, 0.99);
        let k = num(&prior["strength"][d]);
        ((r - m) / (m * (1.0 - m) / (k + 1.0)).sqrt()).clamp(-2.0, 2.0)
    };
    let hands = st.get("hands").and_then(Value::as_f64).unwrap_or(0.0);
    let w = 0.5 * hands / (hands + 100.0);
    // rates: vpip, pfr, 3-bet, fold to c-bet, aggression frequency, went to showdown
    t.fold = (w * z(3)).exp();
    t.call = (w * (z(5) - z(4)) / 2.0).exp();
    t.raise = (w * (z(4) + z(1)) / 2.0).exp();
    t
}
