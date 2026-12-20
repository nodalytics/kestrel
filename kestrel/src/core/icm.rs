//! Prize equity from chip stacks, ported from `core/src/icm.cpp`. `field_icm` samples with the C++ standard library's
//! random numbers; `random.rs` makes them as libstdc++ does, so on Linux the Rust gives the C++ values exactly.

use super::random::{poisson, Mt64, Normal};

/// Malmuth-Harville: places from the top, the next drawn in proportion to chips (what the networks read)
pub fn icm(stacks: &[f64], payouts: &[f64]) -> Result<Vec<f64>, String> {
    let p = stacks.len();
    if p > 20 {
        return Err("icm: at most 20 players".into());
    }
    let m_all = 1usize << p;
    let s: Vec<f64> = stacks.iter().map(|&x| x.max(0.0)).collect();
    let mut total = 0.0f64;
    for &x in &s {
        total += x;
    }
    let mut msum = vec![0.0f64; m_all];
    let mut prob = vec![0.0f64; m_all];
    let mut eq = vec![0.0f64; p];
    for m in 1..m_all {
        let j = m.trailing_zeros() as usize;
        msum[m] = msum[m & (m - 1)] + s[j];
    }
    prob[0] = 1.0;
    for k in 0..p {
        let pay = payouts.get(k).copied().unwrap_or(0.0);
        for m in 0..m_all {
            if m.count_ones() as usize != k || prob[m] == 0.0 {
                continue;
            }
            let rem = (total - msum[m]).max(1e-300);
            for j in 0..p {
                if (m >> j) & 1 == 1 {
                    continue;
                }
                let w = prob[m] * s[j] / rem;
                eq[j] += w * pay;
                if k + 1 < p {
                    prob[m | (1 << j)] += w;
                }
            }
        }
    }
    Ok(eq)
}

/// Malmuth-Weitzman: places from the bottom, the next to bust drawn in proportion to 1/stack (an analysis option)
pub fn icm_mw(stacks: &[f64], payouts: &[f64]) -> Result<Vec<f64>, String> {
    let p = stacks.len();
    if p > 20 {
        return Err("icm: at most 20 players".into());
    }
    let m_all = 1usize << p;
    let mut chips = 0.0f64;
    for &x in stacks {
        chips += x.max(0.0);
    }
    let mut inv = vec![0.0f64; p];
    let mut total = 0.0f64;
    for j in 0..p {
        inv[j] = 1.0 / stacks[j].max(1e-9 * chips.max(1.0));
        total += inv[j];
    }
    let mut isum = vec![0.0f64; m_all];
    let mut prob = vec![0.0f64; m_all];
    let mut eq = vec![0.0f64; p];
    for m in 1..m_all {
        isum[m] = isum[m & (m - 1)] + inv[m.trailing_zeros() as usize];
    }
    prob[0] = 1.0;
    for k in 0..p {
        // the next bust takes place p - k
        let place = p - 1 - k;
        let pay = payouts.get(place).copied().unwrap_or(0.0);
        for m in 0..m_all {
            if m.count_ones() as usize != k || prob[m] == 0.0 {
                continue;
            }
            let rem = (total - isum[m]).max(1e-300);
            for j in 0..p {
                if (m >> j) & 1 == 1 {
                    continue;
                }
                let w = prob[m] * inv[j] / rem;
                eq[j] += w * pay;
                if k + 1 < p {
                    prob[m | (1 << j)] += w;
                }
            }
        }
    }
    Ok(eq)
}

/// the stacks after a hand; a busted player keeps a trace of its start (1e-9 of it), as the trainer does
pub fn end_stacks(start: &[f64], payoff: &[f64]) -> Vec<f64> {
    start
        .iter()
        .zip(payoff)
        .map(|(&s, &p)| {
            let after = s + p;
            if after <= 0.5 {
                s * 1e-9
            } else {
                after
            }
        })
        .collect()
}

/// ICM over a multi-table tournament's field, sampled (icm.hpp `field_icm`). pay: the expected prize of whoever
/// finishes k-th among the table, less the table's last place, scaled to sum to 1 (the table's payouts); field: each
/// seat's expected prize over the field.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldIcm {
    pub pay: Vec<f64>,
    pub field: Vec<f64>,
    pub table_floor: f64,
    pub table_scale: f64,
}

/// table: the table's stacks (zeros for empty seats); others: every other player's stack (in at most 32 bins by
/// stack); ladder: the prizes for places 1.. of the field. As the C++, with its defaults sims 20000 and seed 1.
pub fn field_icm(
    table: &[f64],
    others: &[f64],
    ladder: &[f64],
    sims: usize,
    seed: u64,
) -> Result<FieldIcm, String> {
    let p = table.len();
    let live: Vec<usize> = (0..p).filter(|&i| table[i] > 0.0).collect();
    let n = live.len();
    let mut o: Vec<f64> = others.iter().copied().filter(|&x| x > 0.0).collect();
    o.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let nb = o.len().min(32);
    let (mut bs, mut bc) = (Vec::new(), Vec::new());
    for b in 0..nb {
        let (lo, hi) = (o.len() * b / nb, o.len() * (b + 1) / nb);
        if hi <= lo {
            continue;
        }
        let mut sum = 0.0;
        for &x in &o[lo..hi] {
            sum += x;
        }
        bs.push(sum / (hi - lo) as f64);
        bc.push(hi - lo);
    }
    let prize = |place: i64| {
        if (place as usize) < ladder.len() && place >= 0 {
            ladder[place as usize]
        } else {
            0.0
        }
    };
    let mut r = FieldIcm {
        pay: vec![0.0; p],
        field: vec![0.0; p],
        table_floor: 0.0,
        table_scale: 1.0,
    };
    let mut at_rank = vec![0.0f64; n];
    if bs.is_empty() {
        for (k, x) in at_rank.iter_mut().enumerate() {
            *x = prize(k as i64);
        }
        let st: Vec<f64> = live.iter().map(|&i| table[i]).collect();
        let e = icm(&st, &at_rank)?;
        for k in 0..n {
            r.field[live[k]] = e[k];
        }
    } else {
        let mut rng = Mt64::new(seed);
        let mut nd = Normal::default();
        let mut t = vec![0.0f64; n];
        let mut big: Vec<(usize, f64)> = Vec::new();
        let stacks: Vec<f64> = live.iter().map(|&i| table[i]).collect();
        let bins: Vec<(f64, usize)> = bs.iter().copied().zip(bc.iter().copied()).collect();
        let mut ord: Vec<usize> = Vec::with_capacity(n);
        for _ in 0..sims {
            for (tk, &s) in t.iter_mut().zip(&stacks) {
                *tk = rng.exponential() / s;
            }
            // a stable sort from 0..n each time, as before: equal times keep seat order
            ord.clear();
            ord.extend(0..n);
            ord.sort_by(|&a, &b| t[a].partial_cmp(&t[b]).unwrap());
            for (k, &j) in ord.iter().enumerate() {
                let mut place = k as i64;
                let (mut mu, mut var) = (0.0f64, 0.0f64);
                let tj = t[j];
                big.clear();
                for &(s, c) in &bins {
                    let q = (-(-tj * s).exp_m1()).min(1.0);
                    if q <= 0.0 {
                        continue;
                    }
                    if c <= 8 {
                        for _ in 0..c {
                            place += (rng.uniform() < q) as i64;
                        }
                    } else {
                        mu += c as f64 * q;
                        var += c as f64 * q * (1.0 - q);
                        big.push((c, q));
                    }
                }
                if var > 9.0 {
                    place += ((mu + var.sqrt() * nd.sample(&mut rng)).round() as i64).max(0);
                } else {
                    for &(c, q) in &big {
                        let pr = q.min(1.0 - q);
                        let x = if pr > 0.0 {
                            (c as i64).min(poisson(&mut rng, c as f64 * pr))
                        } else {
                            0
                        };
                        place += if q <= 0.5 { x } else { c as i64 - x };
                    }
                }
                let v = prize(place);
                at_rank[k] += v;
                r.field[live[j]] += v;
            }
        }
        for x in at_rank.iter_mut() {
            *x /= sims as f64;
        }
        for x in r.field.iter_mut() {
            *x /= sims as f64;
        }
        for k in (0..n.saturating_sub(1)).rev() {
            at_rank[k] = at_rank[k].max(at_rank[k + 1]); // no sampling inversions
        }
    }
    if n == 0 {
        return Ok(r);
    }
    r.table_floor = at_rank[n - 1];
    let mut sum = 0.0;
    for &x in &at_rank {
        sum += x - r.table_floor;
    }
    if sum <= 0.0 {
        r.pay[0] = 1.0;
        return Ok(r);
    }
    r.table_scale = sum;
    for k in 0..n {
        r.pay[k] = (at_rank[k] - r.table_floor) / sum;
    }
    Ok(r)
}
