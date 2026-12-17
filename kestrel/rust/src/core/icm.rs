//! Prize equity from chip stacks. A port of `core/src/icm.cpp` without `field_icm`, which samples with the C++
//! standard library's distributions (their numbers differ between libraries, so a port can only match it in law).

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
