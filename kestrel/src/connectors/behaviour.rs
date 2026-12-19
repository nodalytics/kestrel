//! What the other players at Kestrel's tables do together (`behaviour.cpp`): soft play between partners (collusion),
//! from the whole-table records Kestrel keeps of every 9-max hand (kestrel.db, each hand's "table"). A port of
//! research/scripts/table_analysis.py's soft_play.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use super::json_util::{get, items};
use crate::core::erfc;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SoftPlayPair {
    pub a: String,
    pub b: String,
    /// bets and raises after the flop with the partner in the pot
    pub aggression: f64,
    pub aggression_expected: f64,
    /// folds facing the partner's bet after the flop
    pub fold: f64,
    pub fold_expected: f64,
    /// spots of each kind, both directions
    pub n: i32,
    pub nf: i32,
    /// the weaker direction's leftover after the main effects
    pub z_aggression: f64,
    pub z_fold: f64,
    /// one-sided p of the pair, and Holm-corrected over all pairs
    pub p: f64,
    pub holm: f64,
}

type Mat = Vec<Vec<f64>>;

// logit p_ab = r_a + c_b for a players x players table of x successes in n trials, by Newton steps on each set in turn
// (200, as the research script); returns the expected successes and their variances
fn main_effects(x: &Mat, n: &Mat) -> (Mat, Mat) {
    let k = x.len();
    let (mut r, mut c) = (vec![0.0f64; k], vec![0.0f64; k]);
    let prob = |r: &[f64], c: &[f64], a: usize, b: usize| 1.0 / (1.0 + (-(r[a] + c[b])).exp());
    for _ in 0..200 {
        let (mut num, mut den) = (vec![0.0f64; k], vec![0.0f64; k]);
        for a in 0..k {
            for b in 0..k {
                let p = prob(&r, &c, a, b);
                num[a] += x[a][b] - n[a][b] * p;
                den[a] += n[a][b] * p * (1.0 - p);
            }
        }
        for a in 0..k {
            r[a] += num[a] / den[a].max(1e-9);
        }
        num.fill(0.0);
        den.fill(0.0);
        for a in 0..k {
            for b in 0..k {
                let p = prob(&r, &c, a, b);
                num[b] += x[a][b] - n[a][b] * p;
                den[b] += n[a][b] * p * (1.0 - p);
            }
        }
        for b in 0..k {
            c[b] += num[b] / den[b].max(1e-9);
        }
    }
    let (mut e, mut v) = (vec![vec![0.0; k]; k], vec![vec![0.0; k]; k]);
    for a in 0..k {
        for b in 0..k {
            let p = prob(&r, &c, a, b);
            e[a][b] = n[a][b] * p;
            v[a][b] = n[a][b] * p * (1.0 - p);
        }
    }
    (e, v)
}

fn holm(ps: &[f64]) -> Vec<f64> {
    let mut order: Vec<usize> = (0..ps.len()).collect();
    order.sort_by(|&a, &b| {
        if ps[a] < ps[b] {
            std::cmp::Ordering::Less
        } else if ps[b] < ps[a] {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    });
    let mut adj = vec![0.0; ps.len()];
    let mut run = 0.0f64;
    for (r, &o) in order.iter().enumerate() {
        run = run.max(f64::min(1.0, (ps.len() - r) as f64 * ps[o]));
        adj[o] = run;
    }
    adj
}

fn aggressive(kind: &str) -> bool {
    kind == "bet" || kind == "raise" || kind == "allin"
}

/// the players of a table record, as the C++ reads them
fn players_of(t: &Value) -> Vec<String> {
    get(t, "players")
        .map(items)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| p.as_str().map(String::from))
        .collect()
}

/// Does A treat B differently from how A treats everyone and how everyone treats B? For every pair: A's bets and raises
/// after the flop with B still in, and A's folds facing B's bet, against logistic main effects (A's own style,
/// everyone's play against B). Soft play is what is left, required in both directions; the weaker direction scores
/// the pair. tables: each hand's "table" record in the order played; me: Kestrel's own name there (left out). Sorted
/// most suspicious first.
pub fn soft_play(tables: &[Value], me: &str) -> Vec<SoftPlayPair> {
    let mut seen = BTreeSet::new();
    for t in tables {
        for p in players_of(t) {
            if p != me {
                seen.insert(p);
            }
        }
    }
    let names: Vec<String> = seen.into_iter().collect(); // sorted, as the research script
    let idx: BTreeMap<&str, usize> = names
        .iter()
        .enumerate()
        .map(|(k, n)| (n.as_str(), k))
        .collect();
    let kk = names.len();
    let zero = vec![vec![0.0f64; kk]; kk];
    let (mut ax, mut an, mut fx, mut fnn) = (zero.clone(), zero.clone(), zero.clone(), zero);
    for t in tables {
        let players = players_of(t);
        let mut folded: BTreeSet<String> = BTreeSet::new();
        let mut last_aggr = String::new(); // empty: nobody has bet this street
        let mut street_now = 0i64;
        for a in get(t, "actions").map(items).unwrap_or_default() {
            let Some(arr) = a.as_array() else { continue };
            if arr.len() < 3 || !arr[0].is_string() || !arr[1].is_number() || !arr[2].is_string() {
                continue;
            }
            let p = arr[0].as_str().unwrap_or("");
            let kind = arr[2].as_str().unwrap_or("");
            // an int from a json number, as nlohmann converts (a float truncates)
            let street = arr[1]
                .as_i64()
                .unwrap_or_else(|| arr[1].as_f64().unwrap_or(0.0) as i64);
            if street != street_now {
                street_now = street;
                last_aggr.clear();
            }
            if street >= 1 && p != me {
                if let Some(&ip) = idx.get(p) {
                    for b in &players {
                        if b == p || b == me || folded.contains(b) {
                            continue;
                        }
                        let Some(&ib) = idx.get(b.as_str()) else {
                            continue;
                        };
                        an[ip][ib] += 1.0;
                        ax[ip][ib] += aggressive(kind) as i32 as f64;
                    }
                    if !last_aggr.is_empty() && last_aggr != p && last_aggr != me {
                        if let Some(&il) = idx.get(last_aggr.as_str()) {
                            fnn[ip][il] += 1.0;
                            fx[ip][il] += (kind == "fold") as i32 as f64;
                        }
                    }
                }
            }
            if kind == "fold" {
                folded.insert(p.to_string());
            }
            if aggressive(kind) {
                last_aggr = p.to_string();
            }
        }
    }
    let (ea, va) = main_effects(&ax, &an);
    let (ef, vf) = main_effects(&fx, &fnn);
    let mut pairs = vec![];
    for i in 0..kk {
        for j in i + 1..kk {
            let mut r = SoftPlayPair {
                a: names[i].clone(),
                b: names[j].clone(),
                p: 1.0,
                holm: 1.0,
                ..Default::default()
            };
            let (mut sax, mut san, mut sea, mut sfx, mut sfn, mut sef) =
                (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
            let (mut za, mut zf) = (-1e300f64, 1e300f64);
            for (x, y) in [(i, j), (j, i)] {
                sax += ax[x][y];
                san += an[x][y];
                sea += ea[x][y];
                sfx += fx[x][y];
                sfn += fnn[x][y];
                sef += ef[x][y];
                za = za.max((ax[x][y] - ea[x][y]) / va[x][y].max(1e-9).sqrt());
                zf = zf.min(if fnn[x][y] >= 10.0 {
                    (fx[x][y] - ef[x][y]) / vf[x][y].max(1e-9).sqrt()
                } else {
                    0.0
                });
            }
            r.n = san as i32;
            r.nf = sfn as i32;
            r.aggression = sax / f64::max(san, 1.0);
            r.aggression_expected = sea / f64::max(san, 1.0);
            r.fold = sfx / f64::max(sfn, 1.0);
            r.fold_expected = sef / f64::max(sfn, 1.0);
            r.z_aggression = za;
            r.z_fold = zf;
            let score = f64::max(-za, zf); // the stronger of the two signs of soft play, each in both directions
            r.p = f64::min(1.0, erfc(score / 2f64.sqrt()));
            pairs.push(r);
        }
    }
    let h = holm(&pairs.iter().map(|r| r.p).collect::<Vec<_>>());
    for (r, x) in pairs.iter_mut().zip(h) {
        r.holm = x;
    }
    pairs.sort_by(|x, y| {
        if x.p < y.p {
            std::cmp::Ordering::Less
        } else if y.p < x.p {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    });
    pairs
}

pub fn to_json(pairs: &[SoftPlayPair], alpha: f64) -> Value {
    Value::Array(
        pairs
            .iter()
            .map(|r| {
                json!({"pair": format!("{} + {}", r.a, r.b), "players": [r.a, r.b], "aggression": r.aggression,
                       "aggression_expected": r.aggression_expected, "fold_to_partner": r.fold,
                       "fold_expected": r.fold_expected, "n": r.n, "nf": r.nf, "z_aggression": r.z_aggression,
                       "z_fold": r.z_fold, "p": r.p, "holm": r.holm, "flagged": r.holm < alpha})
            })
            .collect(),
    )
}
