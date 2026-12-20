//! A 9-max network: its inputs from a table (`features`), its file (`Net::load`), its forward pass and move
//! probabilities, and the equity terms it was trained on. A port of `core/src/net.cpp` for the MLP architecture, which
//! every shipped model uses; a model with the sets or attn architecture, or a size head, is refused at load. The
//! batched forward pass (`forward_batch`, for search) comes with the search port.

use crate::core::icm::{end_stacks, icm};
use crate::core::play_rules::{parse_mined_rules, MinedRule};
use crate::core::table::{Rules, Table, BB, STACK};

#[derive(Clone, Debug, Default)]
pub struct NetInfo {
    pub nfeat: usize,
    pub actions: usize,
    pub buckets: i32,
    pub players: usize,
    pub menu: String,
    pub rules: Rules,
    pub feat_stacks: bool,
    pub feat_tourney: bool,
    pub feat_bounty: f64,
    pub feat_texture: bool,
    pub feat_seat_angles: bool,
    pub arch: String,
    pub history: usize,
    pub size_head: bool,
    pub nbase: usize,
    pub pre_strength: Vec<f32>,
    /// net.json "play_rules": "pro"
    pub pro_rules: bool,
    pub mined: Vec<MinedRule>,
}

#[derive(Clone, Debug, Default)]
pub struct TourneyCtx {
    /// the regular prizes for places 1..P, as shares of the money at stake
    pub pay: Vec<f64>,
    /// each seat's bounty, as a share of the same money (empty: none)
    pub bounty: Vec<f64>,
    /// start_equity
    pub eq0: Vec<f64>,
}

/// each seat's equity at the start of a hand: ICM on the regular prizes plus its chip share of all the bounties
pub fn start_equity(stacks: &[f64], ctx: &TourneyCtx) -> Result<Vec<f64>, String> {
    let mut eq = icm(stacks, &ctx.pay)?;
    let mut total = 0.0f64;
    for &x in stacks {
        total += x;
    }
    let mut pool = 0.0f64;
    for &b in &ctx.bounty {
        pool += b;
    }
    if !ctx.bounty.is_empty() {
        for j in 0..eq.len() {
            eq[j] += pool * stacks[j] / total.max(1.0);
        }
    }
    Ok(eq)
}

/// each seat's equity at the end of a hand (ICM on the stacks after it, plus the knockout terms with bounties)
pub fn end_equity(
    stacks: &[f64],
    payoff: &[f64],
    ctx: &TourneyCtx,
    contrib: &[i64],
    folded: &[bool],
    ranks: &[i32],
) -> Result<Vec<f64>, String> {
    let end = end_stacks(stacks, payoff);
    let mut eq = icm(&end, &ctx.pay)?;
    if ctx.bounty.is_empty() {
        return Ok(eq);
    }
    let p = stacks.len();
    let bty = |j: usize| ctx.bounty.get(j).copied().unwrap_or(0.0);
    let busted: Vec<bool> = (0..p)
        .map(|j| stacks[j] > 0.0 && stacks[j] + payoff[j] <= 0.5)
        .collect();
    let mut k = vec![0.0f64; p];
    // a busted player's bounty, half in cash, to the best live hand(s) among those who put in at least as much
    for i in 0..p {
        if !busted[i] {
            continue;
        }
        let into = |j: usize| !folded[j] && contrib[j] >= contrib[i];
        let best = (0..p)
            .filter(|&j| into(j))
            .map(|j| ranks[j])
            .min()
            .unwrap_or(i32::MAX);
        let n = (0..p).filter(|&j| into(j) && ranks[j] == best).count() as i32;
        for j in 0..p {
            if into(j) && ranks[j] == best {
                k[j] += bty(i) / n.max(1) as f64 / 2.0;
            }
        }
    }
    let mut left = vec![0.0f64; p];
    let mut alive = vec![0.0f64; p];
    for j in 0..p {
        left[j] = (if busted[j] { 0.0 } else { bty(j) }) + k[j];
        alive[j] = if busted[j] { 0.0 } else { end[j] };
        eq[j] += k[j];
    }
    let (mut pool, mut chips) = (0.0f64, 0.0f64);
    for j in 0..p {
        pool += left[j];
        chips += alive[j];
    }
    for j in 0..p {
        eq[j] += pool * alive[j] / chips.max(1.0);
    }
    Ok(eq)
}

/// a hand's strength input: preflop from the model's table of 169 classes, else the bucket's place in [0, 1]
pub fn strength(info: &NetInfo, street: i32, bucket: i32) -> f32 {
    if street == 0 {
        return info.pre_strength[bucket.min(168) as usize];
    }
    bucket as f32 / (info.buckets - 1) as f32
}

/// the network's inputs for the seat to act at T (research ninemax_engine features, in its order)
pub fn features(t: &Table, info: &NetInfo, ctx: Option<&TourneyCtx>) -> Result<Vec<f32>, String> {
    let p = t.players();
    if t.actor() < 0 {
        return Err("features: the hand is over".into());
    }
    let i = t.actor() as usize;
    let pf = p as f32;
    let stackf = STACK as f32;
    let mut f: Vec<f32> = Vec::with_capacity(info.nfeat);
    let c: Vec<f32> = t.contrib.iter().map(|&x| x as f32).collect();
    let mut pot = 0.0f32;
    for &x in &c {
        pot += x;
    }
    pot += t.dead as f32;
    let mine = c[i];
    let bet = t.bet as f32;
    let to_call = bet - mine;
    let left = t.avail[i] as f32 - mine;
    for j in 0..p {
        f.push((j == i) as i32 as f32);
    }
    for s in 0..4 {
        f.push((s == t.street()) as i32 as f32);
    }
    let need = t.needs();
    let (mut n_live, mut n_allin, mut n_need) = (0i32, 0i32, 0i32);
    for j in 0..p {
        n_live += !t.folded[j] as i32;
        n_allin += t.allin[j] as i32;
        n_need += need[j] as i32;
    }
    f.push(pot / (p as i64 * STACK) as f32);
    f.push(to_call / (pot + to_call).max(1.0));
    f.push(mine / stackf);
    f.push(left / stackf);
    f.push((left / pot.max(1.0)).min(20.0) / 20.0);
    f.push(t.raises as f32 / 4.0);
    f.push(t.pre_raises as f32 / 4.0);
    f.push(n_live as f32 / pf);
    f.push(n_allin as f32 / pf);
    f.push(n_need as f32 / pf);
    let rel: Vec<usize> = (0..p - 1).map(|k| (i + 1 + k) % p).collect();
    for &r in &rel {
        f.push(!t.folded[r] as i32 as f32);
    }
    for &r in &rel {
        f.push(t.allin[r] as i32 as f32);
    }
    for &r in &rel {
        f.push(c[r] / stackf);
    }
    for &r in &rel {
        f.push(t.acted[r] as i32 as f32);
    }
    for &r in &rel {
        f.push((r as i32 == t.aggressor) as i32 as f32);
    }
    if info.feat_stacks || info.feat_tourney {
        let behind: Vec<f32> = (0..p).map(|j| t.avail[j] as f32 - c[j]).collect();
        f.push((t.avail[i] as f32 / BB as f32).ln() / 200.0f32.ln());
        for &r in &rel {
            f.push((behind[r] / stackf).clamp(0.0, 3.0));
        }
        let mut opp = 0.0f32;
        let mut any = false;
        for j in 0..p {
            let x = if !t.folded[j] && j != i {
                behind[j]
            } else {
                0.0
            };
            opp = if any { opp.max(x) } else { x };
            any = true;
        }
        f.push((left.min(opp) / stackf).clamp(0.0, 3.0));
    }
    if info.feat_tourney {
        let ctx = ctx.ok_or("features: a tournament network needs payouts and ICM equities")?;
        for &x in &ctx.pay[..p] {
            f.push(x as f32 * pf);
        }
        if info.feat_bounty > 0.0 {
            // every seat's bounty, mine first
            let b = |j: usize| {
                if j < ctx.bounty.len() {
                    ctx.bounty[j] as f32 * pf
                } else {
                    0.0
                }
            };
            f.push(b(i));
            for &r in &rel {
                f.push(b(r));
            }
        }
        f.push(ctx.eq0[i] as f32 * pf);
        for &r in &rel {
            f.push(ctx.eq0[r] as f32 * pf);
        }
        let mut tot = 0.0f32;
        for &s in &t.stack {
            tot += s as f32;
        }
        let share = (t.stack[i] as f32 / tot).max(1e-6);
        f.push((ctx.eq0[i] as f32 / share).clamp(0.0, 5.0));
    }
    if info.feat_texture {
        // the betting so far per street, then the board's texture (research board_texture)
        for row in &t.hist {
            for &n in row {
                f.push((n as f32 / 4.0).min(1.0));
            }
        }
        let shown = [0usize, 3, 4, 5][t.street() as usize];
        if t.board.len() < shown {
            return Err("features: a texture network needs the board cards (Table::board)".into());
        }
        let mut rc = [0i32; 13];
        let mut sc = [0i32; 4];
        let mut top = -1i32;
        for &card in &t.board[..shown] {
            rc[(card / 4) as usize] += 1;
            sc[(card % 4) as usize] += 1;
            top = top.max(card / 4);
        }
        let mut present = [0i32; 14];
        let (mut distinct, mut pair, mut trips, mut broad, mut smax, mut win) =
            (0i32, 0i32, 0i32, 0i32, 0i32, 0i32);
        present[0] = (rc[12] > 0) as i32; // the ace also low
        for r in 0..13 {
            present[r + 1] = (rc[r] > 0) as i32;
            distinct += (rc[r] > 0) as i32;
            pair |= (rc[r] >= 2) as i32;
            trips |= (rc[r] >= 3) as i32;
        }
        for &n in &rc[8..13] {
            broad += n;
        }
        for &n in &sc {
            smax = smax.max(n);
        }
        for w in 0..=9 {
            win = win.max(present[w..w + 5].iter().sum());
        }
        let on = if shown > 0 { 1.0f32 } else { 0.0 };
        f.push(on * smax as f32 / 5.0);
        f.push(on * pair as f32);
        f.push(on * trips as f32);
        f.push(on * distinct as f32 / 5.0);
        f.push(on * win as f32 / 5.0);
        f.push(on * top.max(0) as f32 / 12.0);
        f.push(on * broad as f32 / 5.0);
    }
    // (cos, sin) of 2 pi k / n, k the position among the n seated from the button (heads-up: the small blind)
    let angles = || {
        let n = t.stack.iter().filter(|&&s| s > 0).count();
        let (mut cs, mut sn) = (vec![0.0f32; p], vec![0.0f32; p]);
        let mut rank = 0usize;
        for j in 0..p {
            if t.stack[j] <= 0 {
                continue;
            }
            let k = if n == 2 { rank } else { (rank + 1) % n };
            let ang = 2.0f32 * std::f32::consts::PI * k as f32 / n as f32; // the C++ 3.14159265358979f: the same float
            cs[j] = ang.cos();
            sn[j] = ang.sin();
            rank += 1;
        }
        (cs, sn)
    };
    if info.feat_seat_angles {
        let (cs, sn) = angles();
        f.push(cs[i]);
        f.push(sn[i]);
        for &r in &rel {
            f.push(cs[r]);
            f.push(sn[r]);
        }
    }
    if info.history > 0 {
        // the hand as tokens: its last actions, then every seat (research history_tokens)
        let h = info.history as i64;
        let nev = t.ev.len() as i64;
        for k in 0..h {
            // the last H actions, oldest first, empty slots first (all zero)
            let idx = nev - h + k;
            if idx < 0 {
                f.extend([0.0f32; 9]);
                continue;
            }
            let e = t.ev[idx as usize];
            let r = ((e[0] as i64 - i as i64 - 1) % p as i64 + p as i64) % p as i64; // 0..P-2 the others, P-1 me
            let kind = e[2] as i32;
            f.push(1.0);
            f.push(r as f32 / (p - 1) as f32);
            f.push((r == p as i64 - 1) as i32 as f32);
            f.push(e[1] / 3.0);
            for q in 0..4 {
                f.push((kind == q) as i32 as f32);
            }
            f.push((e[3] / 10.0).min(1.0));
        }
        let (cs, sn) = angles();
        let mut order = rel.clone();
        order.push(i); // the others after me, then me
        for (q, &j) in order.iter().enumerate() {
            let on = if t.stack[j] > 0 { 1.0f32 } else { 0.0 };
            let eq = match ctx {
                Some(cx) if j < cx.eq0.len() => cx.eq0[j] as f32 * pf,
                _ => 0.0,
            };
            let behind = ((t.avail[j] as f32 - c[j]) / stackf).clamp(0.0, 3.0);
            let v: [f32; 12] = [
                1.0,
                (j == i) as i32 as f32,
                q as f32 / (p - 1) as f32,
                !t.folded[j] as i32 as f32,
                t.allin[j] as i32 as f32,
                c[j] / stackf,
                behind,
                eq,
                t.acted[j] as i32 as f32,
                (j as i32 == t.aggressor) as i32 as f32,
                cs[j],
                sn[j],
            ];
            for x in v {
                f.push(x * on);
            }
        }
    }
    let (l, tg) = t.legal();
    let (s, a) = (t.menu().s, t.menu().a);
    let frac: Vec<f32> = (0..s)
        .map(|k| ((tg[k] - bet) / pot.max(1.0)).clamp(0.0, 10.0) / 10.0)
        .collect();
    let lf = |x: bool| x as i32 as f32;
    if info.size_head {
        // fold, call, all-in legal; any raise; the smallest and largest legal raise; sizes; flags
        f.push(lf(l[0]));
        f.push(lf(l[1]));
        f.push(lf(l[a - 1]));
        let mut anyr = false;
        let (mut lo, mut hi) = (9.0f32, -9.0f32);
        for k in 0..s {
            if l[2 + k] {
                anyr = true;
                lo = lo.min(frac[k]);
                hi = hi.max(frac[k]);
            }
        }
        f.push(lf(anyr));
        f.push(if anyr { lo } else { 0.0 });
        f.push(if anyr { hi } else { 0.0 });
        for k in 0..s {
            f.push(frac[k] * lf(l[2 + k]));
        }
        for k in 0..s {
            f.push(lf(l[2 + k]));
        }
    } else {
        for &x in &l {
            f.push(lf(x));
        }
        for k in 0..s {
            f.push(frac[k] * lf(l[2 + k]));
        }
    }
    if f.len() != info.nfeat {
        return Err(format!(
            "features: {} features, the network reads {}",
            f.len(),
            info.nfeat
        ));
    }
    Ok(f)
}

fn half_to_float(h: u16) -> f32 {
    let sign = ((h & 0x8000) as u32) << 16;
    let mut exp = ((h >> 10) & 0x1f) as u32;
    let mut man = (h & 0x3ff) as u32;
    let bits = if exp == 0 {
        if man == 0 {
            sign
        } else {
            exp = 127 - 15 + 1;
            while man & 0x400 == 0 {
                man <<= 1;
                exp -= 1;
            }
            sign | (exp << 23) | ((man & 0x3ff) << 13)
        }
    } else if exp == 31 {
        sign | 0x7f80_0000 | (man << 13)
    } else {
        sign | ((exp + 127 - 15) << 23) | (man << 13)
    };
    f32::from_bits(bits)
}

#[derive(Clone, Debug, Default)]
struct Lin {
    out: usize,
    inp: usize,
    w: Vec<f32>,
    b: Vec<f32>,
    /// the first out / 4 * 4 outputs over the first inp / 4 * 4 inputs, [o / 4][k / 4][o % 4][k % 4] (Lin::pack)
    wp: Vec<f32>,
}

impl Lin {
    /// y = W x + b, each output's sum taken in order from the first input (as the C++ linear())
    fn apply(&self, x: &[f32], y: &mut [f32]) {
        for o in 0..self.out {
            let r = &self.w[o * self.inp..(o + 1) * self.inp];
            let mut s = 0.0f32;
            for k in 0..self.inp {
                s += r[k] * x[k];
            }
            y[o] = s + self.b[o];
        }
    }
}

/// the C++ linear_batch's 4 x 4 tile with SSE: four weight rows against four input rows over the first q inputs, each of
/// the sixteen sums in four lanes (the k-th product into lane k mod 4), a multiply then an add as the C++ compiles it
#[cfg(target_arch = "x86_64")]
fn tile_sse(w: [&[f32]; 4], x: [&[f32]; 4], q: usize) -> [[[f32; 4]; 4]; 4] {
    let mut out = [[[0.0f32; 4]; 4]; 4];
    // two weight rows at a time: eight running sums, the four inputs and a weight row fit the 16 SSE registers
    for h in 0..2 {
        let pair = tile_sse_2x4([w[2 * h], w[2 * h + 1]], x, q);
        out[2 * h] = pair[0];
        out[2 * h + 1] = pair[1];
    }
    out
}

#[cfg(target_arch = "x86_64")]
fn tile_sse_2x4(w: [&[f32]; 2], x: [&[f32]; 4], q: usize) -> [[[f32; 4]; 4]; 2] {
    use std::arch::x86_64::*;
    assert!(q.is_multiple_of(4) && w.iter().chain(x.iter()).all(|r| r.len() >= q));
    // SAFETY: SSE is in every x86-64 CPU; every load reads 4 floats at k < q <= each row's length (asserted above)
    unsafe {
        let (mut a0, mut a1, mut a2, mut a3) = (
            _mm_setzero_ps(),
            _mm_setzero_ps(),
            _mm_setzero_ps(),
            _mm_setzero_ps(),
        );
        let (mut b0, mut b1, mut b2, mut b3) = (
            _mm_setzero_ps(),
            _mm_setzero_ps(),
            _mm_setzero_ps(),
            _mm_setzero_ps(),
        );
        let (w0, w1) = (w[0].as_ptr(), w[1].as_ptr());
        let (x0, x1, x2, x3) = (x[0].as_ptr(), x[1].as_ptr(), x[2].as_ptr(), x[3].as_ptr());
        let mut k = 0;
        while k < q {
            let (v0, v1, v2, v3) = (
                _mm_loadu_ps(x0.add(k)),
                _mm_loadu_ps(x1.add(k)),
                _mm_loadu_ps(x2.add(k)),
                _mm_loadu_ps(x3.add(k)),
            );
            let u = _mm_loadu_ps(w0.add(k));
            a0 = _mm_add_ps(a0, _mm_mul_ps(u, v0));
            a1 = _mm_add_ps(a1, _mm_mul_ps(u, v1));
            a2 = _mm_add_ps(a2, _mm_mul_ps(u, v2));
            a3 = _mm_add_ps(a3, _mm_mul_ps(u, v3));
            let u = _mm_loadu_ps(w1.add(k));
            b0 = _mm_add_ps(b0, _mm_mul_ps(u, v0));
            b1 = _mm_add_ps(b1, _mm_mul_ps(u, v1));
            b2 = _mm_add_ps(b2, _mm_mul_ps(u, v2));
            b3 = _mm_add_ps(b3, _mm_mul_ps(u, v3));
            k += 4;
        }
        let mut out = [[[0.0f32; 4]; 4]; 2];
        let (va, vb) = ([a0, a1, a2, a3], [b0, b1, b2, b3]);
        for b in 0..4 {
            _mm_storeu_ps(out[0][b].as_mut_ptr(), va[b]);
            _mm_storeu_ps(out[1][b].as_mut_ptr(), vb[b]);
        }
        out
    }
}

/// a dot product as the C++ linear_batch takes it, compiled by GCC with OpenMP SIMD reductions: four partial sums, the
/// k-th product into sum k mod 4, the products past the last group of four into the first, then the four added in order
fn lane_dot(r: &[f32], x: &[f32]) -> f32 {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::*;
        let q = r.len().min(x.len()) / 4 * 4;
        // SAFETY: SSE is in every x86-64 CPU; every load reads 4 floats at k < q <= both lengths
        let mut l = [0.0f32; 4];
        unsafe {
            let mut acc = _mm_setzero_ps();
            let mut k = 0;
            while k < q {
                acc = _mm_add_ps(
                    acc,
                    _mm_mul_ps(
                        _mm_loadu_ps(r.as_ptr().add(k)),
                        _mm_loadu_ps(x.as_ptr().add(k)),
                    ),
                );
                k += 4;
            }
            _mm_storeu_ps(l.as_mut_ptr(), acc);
        }
        for (a, b) in r[q..].iter().zip(&x[q..]) {
            l[0] += a * b;
        }
        let mut s = 0.0f32;
        for v in l {
            s += v;
        }
        s
    }
    #[cfg(not(target_arch = "x86_64"))]
    lane_dot_scalar(r, x)
}

#[cfg(not(target_arch = "x86_64"))]
fn lane_dot_scalar(r: &[f32], x: &[f32]) -> f32 {
    let mut l = [0.0f32; 4];
    let q = r.len() / 4 * 4;
    let mut k = 0;
    while k < q {
        l[0] += r[k] * x[k];
        l[1] += r[k + 1] * x[k + 1];
        l[2] += r[k + 2] * x[k + 2];
        l[3] += r[k + 3] * x[k + 3];
        k += 4;
    }
    for (a, b) in r[q..].iter().zip(&x[q..]) {
        l[0] += a * b;
    }
    let mut s = 0.0f32;
    for v in l {
        s += v;
    }
    s
}

impl Lin {
    /// Y = X W' + b for a batch of rows, on this thread, each sum as lane_dot takes it (the C++ linear_batch): the
    /// widest kernel the CPU has; every kernel keeps lane_dot's order, so all give the same bits
    fn apply_rows(&self, x: &[f32], y: &mut [f32], rows: usize) {
        #[cfg(target_arch = "x86_64")]
        match simd() {
            Simd::Avx512 => return self.rows_avx512(x, y, rows),
            Simd::Avx => return self.rows_avx(x, y, rows),
            Simd::Sse => {}
        }
        self.rows_sse(x, y, rows)
    }

    /// four outputs at a time from sixteen running sums of four lanes each (the C++ tile), the outputs past the last
    /// four one by one
    fn rows_sse(&self, x: &[f32], y: &mut [f32], rows: usize) {
        const TILE: usize = 4;
        let (inp, out) = (self.inp, self.out);
        let (o4, q) = (out / 4 * 4, inp / 4 * 4);
        let work = |(t, ys): (usize, &mut [f32])| {
            let r0 = t * TILE;
            let n = ys.len() / out;
            let xr = |k: usize| &x[(r0 + k) * inp..(r0 + k + 1) * inp];
            if n == TILE {
                let xs = [xr(0), xr(1), xr(2), xr(3)];
                #[cfg(target_arch = "x86_64")]
                {
                    for o in (0..o4).step_by(4) {
                        let ws: [&[f32]; 4] =
                            std::array::from_fn(|a| &self.w[(o + a) * inp..(o + a + 1) * inp]);
                        let acc = tile_sse(ws, xs, q);
                        for a in 0..4 {
                            for b in 0..4 {
                                let mut l = acc[a][b];
                                for k in q..inp {
                                    l[0] += ws[a][k] * xs[b][k];
                                }
                                let mut s = 0.0f32;
                                for v in l {
                                    s += v;
                                }
                                ys[b * out + o + a] = s + self.b[o + a];
                            }
                        }
                    }
                }
                #[cfg(not(target_arch = "x86_64"))]
                for o in (0..o4).step_by(4) {
                    let ws: [&[f32]; 4] =
                        std::array::from_fn(|a| &self.w[(o + a) * inp..(o + a + 1) * inp]);
                    let mut acc = [[[0.0f32; 4]; 4]; 4]; // [weight row][input row][lane]
                    let mut k = 0;
                    while k < q {
                        for a in 0..4 {
                            for b in 0..4 {
                                for j in 0..4 {
                                    acc[a][b][j] += ws[a][k + j] * xs[b][k + j];
                                }
                            }
                        }
                        k += 4;
                    }
                    for k in q..inp {
                        for a in 0..4 {
                            for b in 0..4 {
                                acc[a][b][0] += ws[a][k] * xs[b][k];
                            }
                        }
                    }
                    for a in 0..4 {
                        for b in 0..4 {
                            let mut s = 0.0f32;
                            for v in acc[a][b] {
                                s += v;
                            }
                            ys[b * out + o + a] = s + self.b[o + a];
                        }
                    }
                }
                for o in o4..out {
                    let w = &self.w[o * inp..(o + 1) * inp];
                    for (b, xb) in xs.iter().enumerate() {
                        ys[b * out + o] = lane_dot(w, xb) + self.b[o];
                    }
                }
            } else {
                for o in 0..out {
                    let w = &self.w[o * inp..(o + 1) * inp];
                    for k in 0..n {
                        ys[k * out + o] = lane_dot(w, xr(k)) + self.b[o];
                    }
                }
            }
        };
        y[..rows * out]
            .chunks_mut(TILE * out)
            .enumerate()
            .for_each(work);
    }

    fn pack(&mut self) {
        let (o4, q) = (self.out / 4 * 4, self.inp / 4 * 4);
        let g_n = q / 4;
        self.wp = vec![0.0f32; o4 * q];
        for ob in 0..o4 / 4 {
            for g in 0..g_n {
                for a in 0..4 {
                    for j in 0..4 {
                        self.wp[((ob * g_n + g) * 4 + a) * 4 + j] =
                            self.w[(ob * 4 + a) * self.inp + g * 4 + j];
                    }
                }
            }
        }
    }

    /// one output's four lanes to its value: the inputs past the last four into lane 0, then the lanes in order
    #[inline(always)]
    #[cfg(target_arch = "x86_64")]
    fn finish(&self, mut l: [f32; 4], o: usize, xr: &[f32]) -> f32 {
        let (inp, q) = (self.inp, self.inp / 4 * 4);
        let w = &self.w[o * inp..(o + 1) * inp];
        for k in q..inp {
            l[0] += w[k] * xr[k];
        }
        let mut s = 0.0f32;
        for v in l {
            s += v;
        }
        s + self.b[o]
    }

    /// the outputs past the last four, one by one
    #[cfg(target_arch = "x86_64")]
    fn rows_rest(&self, x: &[f32], y: &mut [f32], rows: usize) {
        let (inp, out) = (self.inp, self.out);
        for o in out / 4 * 4..out {
            let w = &self.w[o * inp..(o + 1) * inp];
            for r in 0..rows {
                y[r * out + o] = lane_dot(w, &x[r * inp..(r + 1) * inp]) + self.b[o];
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    fn rows_avx512(&self, x: &[f32], y: &mut [f32], rows: usize) {
        const R: usize = 8;
        let (inp, out) = (self.inp, self.out);
        let (ob_n, g_n) = (out / 4, inp / 4);
        assert!(x.len() >= rows * inp && y.len() >= rows * out && self.wp.len() == ob_n * g_n * 16);
        let mut ob = 0;
        while ob < ob_n {
            let nb = (ob_n - ob).min(2);
            for r0 in (0..rows).step_by(R) {
                let rn = (rows - r0).min(R);
                // rows past the batch repeat its last row; their sums are dropped
                let xp: [*const f32; R] =
                    std::array::from_fn(|k| x[(r0 + k.min(rn - 1)) * inp..].as_ptr());
                let wp = self.wp[ob * g_n * 16..].as_ptr();
                // SAFETY: simd() saw AVX-512F; wp holds nb blocks of g_n * 16 floats from ob, each xp row inp >= 4 g_n
                let acc = unsafe {
                    if nb == 2 {
                        tile_avx512::<2, R>(wp, g_n, xp)
                    } else {
                        let one = tile_avx512::<1, R>(wp, g_n, xp);
                        [one[0], [[0.0; 16]; R]]
                    }
                };
                for (b, blk) in acc.iter().enumerate().take(nb) {
                    for (r, lanes) in blk.iter().enumerate().take(rn) {
                        let xr = &x[(r0 + r) * inp..(r0 + r + 1) * inp];
                        for a in 0..4 {
                            let o = (ob + b) * 4 + a;
                            let l = [
                                lanes[a * 4],
                                lanes[a * 4 + 1],
                                lanes[a * 4 + 2],
                                lanes[a * 4 + 3],
                            ];
                            y[(r0 + r) * out + o] = self.finish(l, o, xr);
                        }
                    }
                }
            }
            ob += nb;
        }
        self.rows_rest(x, y, rows);
    }

    #[cfg(target_arch = "x86_64")]
    fn rows_avx(&self, x: &[f32], y: &mut [f32], rows: usize) {
        const R: usize = 6;
        let (inp, out) = (self.inp, self.out);
        let (ob_n, g_n) = (out / 4, inp / 4);
        assert!(x.len() >= rows * inp && y.len() >= rows * out && self.wp.len() == ob_n * g_n * 16);
        for ob in 0..ob_n {
            for r0 in (0..rows).step_by(R) {
                let rn = (rows - r0).min(R);
                let xp: [*const f32; R] =
                    std::array::from_fn(|k| x[(r0 + k.min(rn - 1)) * inp..].as_ptr());
                // SAFETY: simd() saw AVX; wp holds g_n * 16 floats from block ob, each xp row inp >= 4 g_n
                let acc = unsafe { tile_avx::<R>(self.wp[ob * g_n * 16..].as_ptr(), g_n, xp) };
                for (r, halves) in acc.iter().enumerate().take(rn) {
                    let xr = &x[(r0 + r) * inp..(r0 + r + 1) * inp];
                    for a in 0..4 {
                        let (h, at) = (a / 2, (a % 2) * 4);
                        let l = [
                            halves[h][at],
                            halves[h][at + 1],
                            halves[h][at + 2],
                            halves[h][at + 3],
                        ];
                        y[(r0 + r) * out + ob * 4 + a] = self.finish(l, ob * 4 + a, xr);
                    }
                }
            }
        }
        self.rows_rest(x, y, rows);
    }
}

#[cfg(target_arch = "x86_64")]
#[derive(Clone, Copy, PartialEq)]
enum Simd {
    Sse,
    Avx,
    Avx512,
}

/// the widest vectors this CPU has, looked up once
#[cfg(target_arch = "x86_64")]
fn simd() -> Simd {
    use std::sync::OnceLock;
    static S: OnceLock<Simd> = OnceLock::new();
    *S.get_or_init(|| {
        // KESTREL_SIMD=sse or avx: a narrower kernel, to check that each gives the same bits
        let cap = std::env::var("KESTREL_SIMD").unwrap_or_default();
        if cap == "sse" {
            Simd::Sse
        } else if cap != "avx" && is_x86_feature_detected!("avx512f") {
            Simd::Avx512
        } else if is_x86_feature_detected!("avx") {
            Simd::Avx
        } else {
            Simd::Sse
        }
    })
}

/// NB blocks of four outputs against R rows: one register holds a block's four outputs' four lanes, the row's four
/// inputs broadcast to all four; a multiply then an add, as the SSE tile, so each lane's sum is the same
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn tile_avx512<const NB: usize, const R: usize>(
    wp: *const f32,
    g_n: usize,
    x: [*const f32; R],
) -> [[[f32; 16]; R]; NB] {
    use std::arch::x86_64::*;
    let mut acc = [[_mm512_setzero_ps(); R]; NB];
    for g in 0..g_n {
        let mut w = [_mm512_setzero_ps(); NB];
        for (b, wb) in w.iter_mut().enumerate() {
            *wb = _mm512_loadu_ps(wp.add((b * g_n + g) * 16));
        }
        for r in 0..R {
            let v = _mm512_broadcast_f32x4(_mm_loadu_ps(x[r].add(g * 4)));
            for b in 0..NB {
                acc[b][r] = _mm512_add_ps(acc[b][r], _mm512_mul_ps(w[b], v));
            }
        }
    }
    let mut out = [[[0.0f32; 16]; R]; NB];
    for b in 0..NB {
        for r in 0..R {
            _mm512_storeu_ps(out[b][r].as_mut_ptr(), acc[b][r]);
        }
    }
    out
}

/// one block of four outputs against R rows, two outputs' four lanes to a register
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx")]
unsafe fn tile_avx<const R: usize>(
    wp: *const f32,
    g_n: usize,
    x: [*const f32; R],
) -> [[[f32; 8]; 2]; R] {
    use std::arch::x86_64::*;
    let mut acc = [[_mm256_setzero_ps(); 2]; R];
    for g in 0..g_n {
        let w = [
            _mm256_loadu_ps(wp.add(g * 16)),
            _mm256_loadu_ps(wp.add(g * 16 + 8)),
        ];
        for r in 0..R {
            let v4 = _mm_loadu_ps(x[r].add(g * 4));
            let v = _mm256_set_m128(v4, v4);
            for h in 0..2 {
                acc[r][h] = _mm256_add_ps(acc[r][h], _mm256_mul_ps(w[h], v));
            }
        }
    }
    let mut out = [[[0.0f32; 8]; 2]; R];
    for r in 0..R {
        for h in 0..2 {
            _mm256_storeu_ps(out[r][h].as_mut_ptr(), acc[r][h]);
        }
    }
    out
}

#[derive(Clone, Debug, Default)]
struct Ln {
    w: Vec<f32>,
    b: Vec<f32>,
}

impl Ln {
    /// layer norm: the mean and variance in f64, the scaling in f32 (as the C++ layernorm())
    fn apply(&self, x: &[f32], y: &mut [f32]) {
        let n = x.len();
        let mut m = 0.0f64;
        for &v in x {
            m += v as f64;
        }
        m /= n as f64;
        let mut var = 0.0f64;
        for &v in x {
            var += (v as f64 - m) * (v as f64 - m);
        }
        var /= n as f64;
        let inv = (1.0 / (var + 1e-5).sqrt()) as f32;
        let mf = m as f32;
        for k in 0..n {
            y[k] = (x[k] - mf) * inv * self.w[k] + self.b[k];
        }
    }
}

fn gelu(z: f32) -> f32 {
    0.5f32 * z * (1.0f32 + super::erff(z * std::f32::consts::FRAC_1_SQRT_2)) // the C++ 0.70710678118654752f
}

pub struct Net {
    info: NetInfo,
    emb: [Vec<f32>; 4],
    emb_rows: [usize; 4],
    emb_dim: usize,
    hidden: usize,
    inp: Lin,
    pi: Lin,
    v: Lin,
    bln: Vec<Ln>,
    b1: Vec<Lin>,
    b2: Vec<Lin>,
    norm: Ln,
}

impl Net {
    /// a model directory: net.json (the shapes and settings) and net.bin (every tensor in order, as float16)
    pub fn load(dir: &str) -> Result<Net, String> {
        let text = std::fs::read_to_string(format!("{dir}/net.json"))
            .map_err(|_| format!("no {dir}/net.json"))?;
        let j: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("{dir}/net.json: {e}"))?;
        let num = |k: &str| j[k].as_u64().ok_or(format!("net.json: no {k}"));
        let feats = &j["features"];
        let fbool = |k: &str| feats.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
        let mut info = NetInfo {
            nfeat: num("nfeat")? as usize,
            actions: num("actions")? as usize,
            buckets: num("buckets")? as i32,
            players: j.get("players").and_then(|v| v.as_u64()).unwrap_or(9) as usize,
            menu: j["menu"].as_str().ok_or("net.json: no menu")?.to_string(),
            feat_stacks: fbool("stacks"),
            feat_tourney: fbool("tourney"),
            feat_bounty: feats.get("bounty").and_then(|v| v.as_f64()).unwrap_or(0.0),
            feat_seat_angles: fbool("seat_angles"),
            feat_texture: fbool("texture"),
            history: feats.get("history").and_then(|v| v.as_u64()).unwrap_or(0) as usize,
            size_head: j
                .get("size_head")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            nbase: j.get("nbase").and_then(|v| v.as_u64()).unwrap_or(0) as usize,
            arch: j
                .get("arch")
                .and_then(|v| v.as_str())
                .unwrap_or("mlp")
                .to_string(),
            ..Default::default()
        };
        info.rules = Rules {
            ante_bb: j.get("ante_bb").and_then(|v| v.as_f64()).unwrap_or(0.0),
            open_limp: j.get("open_limp").and_then(|v| v.as_bool()).unwrap_or(true),
            rake: j.get("rake").and_then(|v| v.as_f64()).unwrap_or(0.0),
            rake_cap_bb: j.get("rake_cap_bb").and_then(|v| v.as_f64()).unwrap_or(0.0),
            ..Rules::new()
        };
        info.pre_strength = j["pre_strength"]
            .as_array()
            .ok_or("net.json: no pre_strength")?
            .iter()
            .map(|v| v.as_f64().unwrap_or(0.0) as f32)
            .collect();
        let rules = j
            .get("play_rules")
            .and_then(|v| v.as_str())
            .unwrap_or("standard");
        if rules != "standard" && rules != "pro" {
            return Err(format!("net.json: unknown play_rules {rules}"));
        }
        info.pro_rules = rules == "pro";
        if let Some(m) = j.get("mined_rules") {
            info.mined = parse_mined_rules(m)?;
        }
        if info.arch != "mlp" || info.size_head {
            return Err(format!(
                "net.json: arch {}{} is not ported to Rust yet (the C++ Kestrel plays it)",
                info.arch,
                if info.size_head {
                    " with a size head"
                } else {
                    ""
                }
            ));
        }

        let bin =
            std::fs::read(format!("{dir}/net.bin")).map_err(|_| format!("no {dir}/net.bin"))?;
        let mut at = 0usize;
        let tensors = j["tensors"].as_array().ok_or("net.json: no tensors")?;
        let nblocks = tensors
            .iter()
            .filter_map(|t| t[0].as_str())
            .filter_map(|n| {
                n.strip_prefix("blocks.")?
                    .split('.')
                    .next()?
                    .parse::<usize>()
                    .ok()
            })
            .map(|k| k + 1)
            .max()
            .unwrap_or(0);
        let mut net = Net {
            info,
            emb: Default::default(),
            emb_rows: [0; 4],
            emb_dim: 0,
            hidden: 0,
            inp: Lin::default(),
            pi: Lin::default(),
            v: Lin::default(),
            bln: vec![Ln::default(); nblocks],
            b1: vec![Lin::default(); nblocks],
            b2: vec![Lin::default(); nblocks],
            norm: Ln::default(),
        };
        for t in tensors {
            let name = t[0].as_str().ok_or("net.json: a tensor without a name")?;
            let shape: Vec<usize> = t[1]
                .as_array()
                .ok_or("net.json: a tensor without a shape")?
                .iter()
                .map(|d| d.as_u64().unwrap_or(0) as usize)
                .collect();
            let n: usize = shape.iter().product();
            if at + 2 * n > bin.len() {
                return Err("net.bin is shorter than net.json says".into());
            }
            let data: Vec<f32> = (0..n)
                .map(|k| half_to_float(u16::from_le_bytes([bin[at + 2 * k], bin[at + 2 * k + 1]])))
                .collect();
            at += 2 * n;
            let lin_w = |l: &mut Lin, data: Vec<f32>| {
                l.out = shape[0];
                l.inp = shape[1];
                l.w = data;
            };
            if name.starts_with("belief.") {
                continue; // a training-only output (the belief head)
            } else if let Some(rest) = name.strip_prefix("emb.") {
                let s = rest.as_bytes()[0] as usize - b'0' as usize;
                net.emb_rows[s] = shape[0];
                net.emb_dim = shape[1];
                net.emb[s] = data;
            } else if name == "inp.weight" {
                net.hidden = shape[0];
                lin_w(&mut net.inp, data);
            } else if name == "inp.bias" {
                net.inp.b = data;
            } else if name == "pi.weight" {
                lin_w(&mut net.pi, data);
            } else if name == "pi.bias" {
                net.pi.b = data;
            } else if name == "v.weight" {
                lin_w(&mut net.v, data);
            } else if name == "v.bias" {
                net.v.b = data;
            } else if name == "norm.weight" {
                net.norm.w = data;
            } else if name == "norm.bias" {
                net.norm.b = data;
            } else if let Some(rest) = name.strip_prefix("blocks.") {
                let mut it = rest.split('.');
                let k: usize = it
                    .next()
                    .and_then(|x| x.parse().ok())
                    .ok_or(format!("unexpected tensor {name}"))?;
                let part = it.next().unwrap_or("");
                let is_w = name.ends_with(".weight");
                match (part, is_w) {
                    ("0", true) => net.bln[k].w = data,
                    ("0", false) => net.bln[k].b = data,
                    ("1", true) => lin_w(&mut net.b1[k], data),
                    ("1", false) => net.b1[k].b = data,
                    ("3", true) => lin_w(&mut net.b2[k], data),
                    ("3", false) => net.b2[k].b = data,
                    _ => return Err(format!("unexpected tensor {name}")),
                }
            } else {
                return Err(format!(
                    "unexpected tensor {name} (an architecture not ported to Rust yet)"
                ));
            }
        }
        if at != bin.len() {
            return Err("net.bin is longer than net.json says".into());
        }
        if net.inp.inp != net.info.nfeat + 4 * net.emb_dim + 1 {
            return Err("net.json: input size mismatch".into());
        }
        for l in [&mut net.inp, &mut net.pi, &mut net.v]
            .into_iter()
            .chain(net.b1.iter_mut())
            .chain(net.b2.iter_mut())
        {
            l.pack();
        }
        Ok(net)
    }

    pub fn info(&self) -> &NetInfo {
        &self.info
    }

    /// the move logits and the value for one spot; hidden, when given, gets the last hidden layer (after the norm)
    pub fn forward(
        &self,
        feat: &[f32],
        bk: &[i32; 4],
        street: i32,
        st: f32,
        logits: &mut Vec<f32>,
        hidden: Option<&mut Vec<f32>>,
    ) -> f32 {
        let mut x: Vec<f32> = Vec::with_capacity(self.inp.inp);
        x.extend_from_slice(feat);
        for s in 0..4 {
            let row = (bk[s].max(0) as usize).min(self.emb_rows[s] - 1);
            let on = if street >= s as i32 { 1.0f32 } else { 0.0 };
            let e = &self.emb[s][row * self.emb_dim..(row + 1) * self.emb_dim];
            x.extend(e.iter().map(|&w| w * on));
        }
        x.push(st);
        let h_n = self.hidden;
        let (mut h, mut a, mut b) = (vec![0.0f32; h_n], vec![0.0f32; h_n], vec![0.0f32; h_n]);
        self.inp.apply(&x, &mut h);
        for k in 0..self.b1.len() {
            self.bln[k].apply(&h, &mut a);
            self.b1[k].apply(&a, &mut b);
            for z in b.iter_mut() {
                *z = gelu(*z);
            }
            self.b2[k].apply(&b, &mut a);
            for q in 0..h_n {
                h[q] += a[q];
            }
        }
        self.norm.apply(&h, &mut a);
        logits.clear();
        logits.resize(self.pi.out, 0.0);
        self.pi.apply(&a, logits);
        let mut value = [0.0f32];
        self.v.apply(&a, &mut value);
        if let Some(hd) = hidden {
            hd.clear();
            hd.extend_from_slice(&a);
        }
        value[0]
    }

    /// the logits of a batch of spots (feat: rows of nfeat; bk, street, st: one per row), as the C++ forward_batch: its
    /// sums are taken in another order than forward's (lane_dot), so the two differ in the last bits
    pub fn forward_batch(
        &self,
        feat: &[f32],
        bk: &[[i32; 4]],
        street: &[i32],
        st: &[f32],
        logits: &mut Vec<f32>,
        values: Option<&mut Vec<f32>>,
    ) {
        use rayon::prelude::*;
        let (rows, nf, a_n) = (street.len(), self.info.nfeat, self.pi.out);
        // each thread takes a run of rows through the whole network: no waiting between layers
        let per = rows.div_ceil(rayon::current_num_threads().max(1));
        let ch = (per.div_ceil(8) * 8).clamp(8, 64);
        let want_v = values.is_some();
        let run = |c: usize| {
            let (r0, r1) = (c * ch, ((c + 1) * ch).min(rows));
            let mut lg = vec![0.0f32; (r1 - r0) * a_n];
            let mut v = vec![0.0f32; if want_v { r1 - r0 } else { 0 }];
            self.forward_rows(
                &feat[r0 * nf..r1 * nf],
                &bk[r0..r1],
                &street[r0..r1],
                &st[r0..r1],
                &mut lg,
                want_v.then_some(&mut v[..]),
            );
            (lg, v)
        };
        let c_n = rows.div_ceil(ch);
        let parts: Vec<(Vec<f32>, Vec<f32>)> = if c_n <= 1 {
            (0..c_n).map(run).collect()
        } else {
            (0..c_n).into_par_iter().map(run).collect()
        };
        logits.clear();
        logits.reserve(rows * a_n);
        for (lg, _) in &parts {
            logits.extend_from_slice(lg);
        }
        if let Some(v) = values {
            v.clear();
            for (_, vv) in &parts {
                v.extend_from_slice(vv);
            }
        }
    }

    /// forward_batch's rows on this thread
    fn forward_rows(
        &self,
        feat: &[f32],
        bk: &[[i32; 4]],
        street: &[i32],
        st: &[f32],
        logits: &mut [f32],
        values: Option<&mut [f32]>,
    ) {
        let (rows, nf, nin, h_n) = (street.len(), self.info.nfeat, self.inp.inp, self.hidden);
        let mut x = vec![0.0f32; rows * nin];
        for i in 0..rows {
            let xi = &mut x[i * nin..(i + 1) * nin];
            xi[..nf].copy_from_slice(&feat[i * nf..(i + 1) * nf]);
            let mut at = nf;
            for s in 0..4 {
                let row = (bk[i][s].max(0) as usize).min(self.emb_rows[s] - 1);
                let on = if street[i] >= s as i32 { 1.0f32 } else { 0.0 };
                for &w in &self.emb[s][row * self.emb_dim..(row + 1) * self.emb_dim] {
                    xi[at] = w * on;
                    at += 1;
                }
            }
            xi[at] = st[i];
        }
        let (mut h, mut a, mut b) = (
            vec![0.0f32; rows * h_n],
            vec![0.0f32; rows * h_n],
            vec![0.0f32; rows * h_n],
        );
        self.inp.apply_rows(&x, &mut h, rows);
        for k in 0..self.b1.len() {
            for (ai, hi) in a.chunks_mut(h_n).zip(h.chunks(h_n)) {
                self.bln[k].apply(hi, ai);
            }
            self.b1[k].apply_rows(&a, &mut b, rows);
            for z in b.iter_mut() {
                *z = gelu(*z);
            }
            self.b2[k].apply_rows(&b, &mut a, rows);
            for (q, &d) in h.iter_mut().zip(a.iter()) {
                *q += d;
            }
        }
        for (ai, hi) in a.chunks_mut(h_n).zip(h.chunks(h_n)) {
            self.norm.apply(hi, ai);
        }
        self.pi.apply_rows(&a, logits, rows);
        if let Some(v) = values {
            self.v.apply_rows(&a, v, rows);
        }
    }

    /// the move probabilities: a softmax over the legal moves (illegal ones 0)
    pub fn policy(&self, logits: &[f32], legal: &[bool]) -> Vec<f32> {
        let mut p = vec![0.0f32; logits.len()];
        let mut mx = f32::NEG_INFINITY;
        for k in 0..logits.len() {
            if legal[k] {
                mx = mx.max(logits[k]);
            }
        }
        let mut z = 0.0f64;
        for k in 0..logits.len() {
            if legal[k] {
                p[k] = (logits[k] - mx).exp();
                z += p[k] as f64;
            }
        }
        for q in p.iter_mut() {
            *q = (*q as f64 / z) as f32;
        }
        p
    }
}

/// the length of a spot's embedding
pub const EMBED_DIM: usize = 128;

/// a spot's embedding: the last hidden layer projected to EMBED_DIM numbers by a fixed random Gaussian matrix
/// (splitmix64 and Box-Muller from a fixed seed, as the C++ makes it), then scaled to length 1
pub fn embed_hidden(h: &[f32]) -> Vec<f32> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    static MATS: OnceLock<Mutex<HashMap<usize, Arc<Vec<f32>>>>> = OnceLock::new();
    let n = h.len();
    let m = {
        let mut mats = MATS
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .unwrap();
        mats.entry(n)
            .or_insert_with(|| {
                let mut x: u64 = 0x6b65_7374_726c_3132;
                let mut next = || {
                    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
                    let mut z = x;
                    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                    ((z ^ (z >> 31)) >> 11) as f64 * (1.0 / 9_007_199_254_740_992.0)
                };
                let len = EMBED_DIM * n;
                let mut m = vec![0.0f32; len];
                let mut k = 0;
                while k < len {
                    let (u1, u2) = (next().max(1e-300), next());
                    let r = (-2.0 * u1.ln()).sqrt();
                    m[k] = (r * (std::f64::consts::TAU * u2).cos()) as f32;
                    if k + 1 < len {
                        m[k + 1] = (r * (std::f64::consts::TAU * u2).sin()) as f32;
                    }
                    k += 2;
                }
                Arc::new(m)
            })
            .clone()
    };
    let mut e = vec![0.0f32; EMBED_DIM];
    let mut norm = 0.0f64;
    for (o, x) in e.iter_mut().enumerate() {
        let row = &m[o * n..(o + 1) * n];
        let mut s = 0.0f64;
        for k in 0..n {
            s += row[k] as f64 * h[k] as f64;
        }
        *x = s as f32;
        norm += s * s;
    }
    norm = norm.sqrt();
    if norm > 0.0 {
        for v in e.iter_mut() {
            *v = (*v as f64 / norm) as f32;
        }
    }
    e
}

/// the cosine of two embeddings (0 if either is zero)
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let (mut ab, mut aa, mut bb) = (0.0f64, 0.0f64, 0.0f64);
    for k in 0..a.len().min(b.len()) {
        ab += a[k] as f64 * b[k] as f64;
        aa += a[k] as f64 * a[k] as f64;
        bb += b[k] as f64 * b[k] as f64;
    }
    if aa > 0.0 && bb > 0.0 {
        (ab / (aa * bb).sqrt()) as f32
    } else {
        0.0
    }
}
