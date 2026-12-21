//! Search at decision time, ported from `ninemax_search.cpp`: deal the unknown cards many times, weight each deal by how
//! likely the network was to take the opponents' actual moves with those cards, play every legal move out on every deal
//! with the network, and take the move with the best mean result. Its random numbers are libstdc++'s (random.rs) and
//! its batched network pass sums as the C++ one does (Net::forward_batch), so on Linux it matches the C++ exactly.

use rayon::prelude::*;

use super::buckets::{bucket_of, river_board, river_bucket};
use super::net::{end_equity, features, start_equity, strength, Net, TourneyCtx};
use super::random::Mt64;
use super::table::{Table, BB};
use crate::cards::eval::evaluate_7cards;

/// how one opponent plays, as a tilt of the network's own policy: its fold, call and raise probabilities multiplied
/// by these (then renormalised); 1, 1, 1 is the network itself
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OpponentTilt {
    pub fold: f64,
    pub call: f64,
    pub raise: f64,
}

impl Default for OpponentTilt {
    fn default() -> Self {
        OpponentTilt {
            fold: 1.0,
            call: 1.0,
            raise: 1.0,
        }
    }
}

/// one opponent's moves seen so far, by group (pre/post-flop x facing a bet or not) and kind (fold, check-call,
/// bet-raise): the counts, and what the network would have done in the same spots (counts_from_cells)
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OpponentCounts {
    pub obs: [[f64; 3]; 4],
    pub exp: [[f64; 3]; 4],
}

/// pseudo-decisions pulling a player's observed/expected ratio to 1 (prereg 2026-12-21-profile-prediction)
pub const COUNT_PRIOR: f64 = 20.0;
/// search-posterior's draws a decision: a move is valued at the worst of them, at robust search's cost
pub const POSTERIOR_DRAWS: usize = 4;

/// the group of a decision: post-flop 2, facing a bet 1
pub fn count_group(street: i32, facing: bool) -> usize {
    (street > 0) as usize * 2 + facing as usize
}

/// spots by street, facing a bet, raises this street (0, 1, 2+) and players left (2, 3+); before the flop every
/// move but a check faces the blind
pub const CELLS: usize = 48;

pub fn cell_index(street: i32, facing: bool, raises: usize, live: usize) -> usize {
    ((street.clamp(0, 3) as usize * 2 + facing as usize) * 3 + raises.min(2)) * 2
        + (live >= 3) as usize
}

fn cell_group(c: usize) -> usize {
    let (street, facing) = (c / 12, (c / 6) % 2);
    count_group(street as i32, facing == 1)
}

/// a player's moves by cell against the network's shares in each cell (reference_shares): observed and expected
/// moves by group and kind
pub fn counts_from_cells(cells: &[[f64; 3]], reference: &[[f64; 3]]) -> OpponentCounts {
    let mut c = OpponentCounts::default();
    for (k, (m, r)) in cells.iter().zip(reference).enumerate() {
        let g = cell_group(k);
        let n: f64 = m.iter().sum();
        for a in 0..3 {
            c.obs[g][a] += m[a];
            c.exp[g][a] += n * r[a];
        }
    }
    c
}

/// the network's move shares by cell in its own play (add-one): what an opponent's moves are compared with. Hands
/// at a full table, stacks 10 to 50 big blinds, a three-place payout
pub fn reference_shares(net: &Net, hands: usize, seed: u64) -> Result<Vec<[f64; 3]>, String> {
    let mut cnt = observe_play(net, hands, seed, NET, 1.0)?;
    let mut pooled = vec![[1.0f64; 3]; CELLS];
    for c in cnt.iter_mut() {
        for (k, m) in c.iter().enumerate() {
            for a in 0..3 {
                pooled[k][a] += m[a];
            }
        }
    }
    for c in pooled.iter_mut() {
        let z: f64 = c.iter().sum();
        for x in c.iter_mut() {
            *x /= z;
        }
    }
    Ok(pooled)
}

/// nine players' moves by cell over hands of the network tilted towards kind (tilt()), each player moving one seat a
/// hand: what a table of such opponents would show
pub fn observe_play(
    net: &Net,
    hands: usize,
    seed: u64,
    kind: usize,
    factor: f64,
) -> Result<Vec<Vec<[f64; 3]>>, String> {
    let info = net.info();
    let menu = super::table::Menu::named(&info.menu)?;
    let mut g = Mt64::new(seed);
    let mut cnt = vec![vec![[0.0f64; 3]; CELLS]; 9];
    for h in 0..hands {
        let stacks: Vec<i64> = (0..9)
            .map(|_| BB * (10 + g.uniform_int(40) as i64))
            .collect();
        let mut ctx = TourneyCtx {
            pay: vec![0.5, 0.3, 0.2, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            bounty: vec![],
            eq0: vec![],
        };
        let st0: Vec<f64> = stacks.iter().map(|&x| x as f64).collect();
        ctx.eq0 = start_equity(&st0, &ctx)?;
        let mut deck: Vec<i32> = (0..52).collect();
        g.shuffle(&mut deck);
        let mut t = Table::new(&stacks, &menu, &info.rules)?;
        let bk: Vec<[i32; 4]> = (0..9)
            .map(|s| {
                let c = [
                    deck[2 * s],
                    deck[2 * s + 1],
                    deck[18],
                    deck[19],
                    deck[20],
                    deck[21],
                    deck[22],
                ];
                [
                    bucket_of(&c[..2]),
                    bucket_of(&c[..5]),
                    bucket_of(&c[..6]),
                    bucket_of(&c),
                ]
            })
            .collect();
        let (mut street, mut raises) = (-1, 0usize);
        while !t.done() {
            let (i, st) = (t.actor() as usize, t.street());
            if st != street {
                street = st;
                raises = 0;
            }
            let (l, _) = t.legal();
            let f = features(&t, info, Some(&ctx))?;
            let mut lg = vec![];
            net.forward(
                &f,
                &bk[i],
                st,
                strength(info, st, bk[i][st as usize]),
                &mut lg,
                None,
            );
            let mut p = net.policy(&lg, &l);
            tilt(&mut p, kind, factor);
            let x = g.canonical();
            let (mut acc, mut act) = (0.0f64, (0..p.len()).find(|&a| l[a]).unwrap_or(0));
            for a in 0..p.len() {
                if l[a] {
                    acc += p[a] as f64;
                    if acc >= x {
                        act = a;
                        break;
                    }
                }
            }
            let to_call = t.bet > t.contrib[i];
            let mk = act.min(2);
            // as the book labels a move: before the flop, all but a check faces the blind
            let facing = if st == 0 {
                !(mk == 1 && !to_call)
            } else {
                to_call
            };
            let live = (0..9).filter(|&s| t.seated[s] && !t.folded[s]).count();
            cnt[(i + h) % 9][cell_index(st, facing, raises, live)][mk] += 1.0;
            raises += (mk == 2) as usize;
            t.step(act)?;
        }
    }
    Ok(cnt)
}

/// a Gamma(shape, 1) draw (Marsaglia and Tsang; shape below 1 boosted by u^(1/shape))
fn gamma(g: &mut Mt64, n: &mut super::random::Normal, shape: f64) -> f64 {
    if shape < 1.0 {
        return gamma(g, n, shape + 1.0) * g.canonical().max(1e-300).powf(1.0 / shape);
    }
    let d = shape - 1.0 / 3.0;
    let c = 1.0 / (9.0 * d).sqrt();
    loop {
        let x = n.sample(g);
        let v = (1.0 + c * x).powi(3);
        if v <= 0.0 {
            continue;
        }
        let u = g.canonical();
        if u.ln() < 0.5 * x * x + d - d * v + d * v.ln() {
            return d * v;
        }
    }
}

/// one posterior draw of a player's ratios to the population, per group and kind: Gamma(obs + S q) / (exp + S q),
/// q the population's share; with no moves seen every ratio is about 1 and the draws spread widely
fn ratio_draw(c: &OpponentCounts, g: &mut Mt64, n: &mut super::random::Normal) -> [[f64; 3]; 4] {
    let mut r = [[1.0; 3]; 4];
    for k in 0..4 {
        let tot: f64 = c.exp[k].iter().sum();
        for a in 0..3 {
            let q = if tot > 0.0 {
                c.exp[k][a] / tot
            } else {
                1.0 / 3.0
            };
            let prior = COUNT_PRIOR * q.max(1e-3);
            r[k][a] = gamma(g, n, c.obs[k][a] + prior) / (c.exp[k][a] + prior);
        }
    }
    r
}

/// the search's settings, as the C++ SearchConfig (ninemax_search.hpp explains each)
#[derive(Clone, Debug)]
pub struct SearchConfig {
    /// deals of the unknown cards, 16 to 4,096
    pub samples: i32,
    /// candidate deals per sample, resampled to `samples` by their weights; 1: off
    pub oversample: i32,
    /// the opponents may switch continuation strategy (the worst of four counts)
    pub robust: bool,
    /// how strongly a continuation strategy is tilted
    pub bias: f64,
    /// safe exploitation: each Kestrel seat's tilt, and the weight of the result against them
    pub tilts: Vec<OpponentTilt>,
    pub exploit_weight: f64,
    /// each seat's counts (None: plays as the network); with draws > 0 the opponents continue as that many draws
    /// from each one's posterior, and a move is valued at its worst draw (replaces robust's four tilts)
    pub posterior: Vec<Option<OpponentCounts>>,
    pub draws: usize,
    /// common random numbers: one uniform per deal and rollout step, shared by every move and continuation
    pub crn: bool,
    /// the effective deals' floor, as a share of the samples: below it, the network's own policy
    pub min_ess: f64,
    pub seed: u64,
    /// the rollouts' own draws (0: from seed)
    pub rollout_seed: u64,
}

impl Default for SearchConfig {
    fn default() -> Self {
        SearchConfig {
            samples: 1024,
            oversample: 1,
            robust: false,
            bias: 5.0,
            tilts: Vec::new(),
            exploit_weight: 0.0,
            posterior: Vec::new(),
            draws: 0,
            crn: true,
            min_ess: 0.02,
            seed: 1,
            rollout_seed: 0,
        }
    }
}

/// one opponent decision earlier in the hand, as the network saw it
#[derive(Clone, Debug)]
pub struct OppDecision {
    pub seat: usize,
    pub street: i32,
    pub slot: usize,
    pub feat: Vec<f32>,
    pub legal: Vec<bool>,
}

#[derive(Clone, Debug, Default)]
pub struct SearchResult {
    /// over the menu's slots
    pub policy: Vec<f32>,
    /// each legal slot's value, big blinds of ICM equity (NaN: not legal)
    pub q: Vec<f64>,
    /// the effective number of deals after the weights (at most samples)
    pub ess: f64,
    pub samples: i32,
    /// the ESS was below the floor: the policy is the network's own
    pub fell_back: bool,
}

const NET: usize = 0;
const FOLD: usize = 1;
const CALL: usize = 2;
const RAISE: usize = 3;

/// the network's probabilities tilted towards one kind of move (fold slot 0, call slot 1, raises 2+), renormalised
fn tilt(p: &mut [f32], kind: usize, factor: f64) {
    if kind == NET {
        return;
    }
    let mut z = 0.0f64;
    for (a, x) in p.iter_mut().enumerate() {
        let hit = (kind == FOLD && a == 0) || (kind == CALL && a == 1) || (kind == RAISE && a >= 2);
        if hit {
            *x = (*x as f64 * factor) as f32;
        }
        z += *x as f64;
    }
    if z > 0.0 {
        for x in p.iter_mut() {
            *x = (*x as f64 / z) as f32;
        }
    }
}

/// the policy from logits and the legal mask, in place
fn softmax_legal(lg: &mut [f32], legal: &[bool]) {
    let mut mx = f32::NEG_INFINITY;
    for (a, &x) in lg.iter().enumerate() {
        if legal[a] {
            mx = mx.max(x);
        }
    }
    let mut z = 0.0f64;
    for (a, x) in lg.iter_mut().enumerate() {
        *x = if legal[a] { (*x - mx).exp() } else { 0.0 };
        z += *x as f64;
    }
    for x in lg.iter_mut() {
        *x = (*x as f64 / z) as f32;
    }
}

#[derive(Clone)]
struct Deal {
    /// the whole board: the cards shown, then this deal's
    board: [i32; 5],
    /// every seat's buckets, pre-flop .. river
    bk: Vec<[i32; 4]>,
    /// every seat's showdown rank (lower wins)
    rank: Vec<i32>,
}

/// Err where the C++ throws std::invalid_argument: the cards cannot be dealt
#[allow(clippy::too_many_arguments)]
pub fn ninemax_search(
    net: &Net,
    t: &Table,
    ctx: &TourneyCtx,
    hist: &[OppDecision],
    hero: usize,
    hole: [i32; 2],
    board: &[i32],
    cfg: &SearchConfig,
) -> Result<SearchResult, String> {
    let info = net.info();
    let p_n = t.players();
    let a_n = t.menu().a;
    let n_s = cfg.samples.clamp(16, 4096) as usize;
    let nf = info.nfeat;
    let mut rng = Mt64::new(cfg.seed);
    let mut res = SearchResult {
        samples: n_s as i32,
        ..Default::default()
    };

    // 1. deals: the opponents' cards and the rest of the board, everything else known
    let deck: Vec<i32> = (0..52)
        .filter(|&c| c != hole[0] && c != hole[1] && !board.contains(&c))
        .collect();
    let mut known = vec![hole[0], hole[1]];
    known.extend_from_slice(board);
    for a in 0..known.len() {
        if !(0..=51).contains(&known[a]) {
            return Err("search: a card out of range".into());
        }
        for b in a + 1..known.len() {
            if known[a] == known[b] {
                return Err("search: a card appears twice".into());
            }
        }
    }
    let seated = t.seated.iter().filter(|&&s| s).count();
    if board.len() > 5
        || hero >= p_n
        || !t.seated[hero]
        || deck.len() < (5 - board.len().min(5)) + 2 * seated.saturating_sub(1)
    {
        return Err("search: the spot cannot be dealt".into());
    }
    let k_n = n_s * cfg.oversample.clamp(1, 64) as usize;
    // the cards in the order the draws make them; then each deal's buckets and ranks on threads
    let mut dealt: Vec<([i32; 5], Vec<[i32; 2]>)> = Vec::with_capacity(k_n);
    for _ in 0..k_n {
        let mut d = deck.clone();
        rng.shuffle(&mut d);
        let mut at = 0;
        let mut full = [0i32; 5];
        for (k, f) in full.iter_mut().enumerate() {
            *f = if k < board.len() {
                board[k]
            } else {
                at += 1;
                d[at - 1]
            };
        }
        let mut holes = vec![[-1i32; 2]; p_n];
        for s in 0..p_n {
            if !t.seated[s] {
                continue;
            }
            holes[s] = if s == hero {
                hole
            } else {
                at += 2;
                [d[at - 2], d[at - 1]]
            };
        }
        dealt.push((full, holes));
    }
    // on the river every deal has the same board: rank its holdings once
    let shared = if board.len() == 5 {
        river_board(&dealt[0].0)
    } else {
        None
    };
    let mut deals: Vec<Deal> = dealt
        .par_iter()
        .map(|(full, holes)| {
            let own = if shared.is_none() {
                river_board(full)
            } else {
                None
            };
            let rb = shared.as_ref().or(own.as_ref());
            let mut deal = Deal {
                board: *full,
                bk: vec![[0; 4]; p_n],
                rank: vec![i32::MAX; p_n],
            };
            for s in 0..p_n {
                if !t.seated[s] {
                    continue;
                }
                let mut c = [0i32; 7];
                c[..2].copy_from_slice(&holes[s]);
                c[2..].copy_from_slice(full);
                deal.bk[s] = [
                    bucket_of(&c[..2]),
                    bucket_of(&c[..5]),
                    bucket_of(&c[..6]),
                    rb.map_or_else(|| bucket_of(&c), |r| river_bucket(r, holes[s])),
                ];
                let u = c.map(|x| x as u8);
                deal.rank[s] = evaluate_7cards(u[0], u[1], u[2], u[3], u[4], u[5], u[6]) as i32;
            }
            deal
        })
        .collect();

    // 2. weights: how likely the network was to take each opponent's actual moves with that deal's cards
    let mut logw = vec![0.0f64; k_n];
    {
        let mut f = vec![0.0f32; k_n * nf];
        let (mut bk, mut street, mut st) =
            (vec![[0i32; 4]; k_n], vec![0i32; k_n], vec![0.0f32; k_n]);
        let mut lg = Vec::new();
        for h in hist {
            for n in 0..k_n {
                f[n * nf..(n + 1) * nf].copy_from_slice(&h.feat);
                bk[n] = deals[n].bk[h.seat];
                street[n] = h.street;
                st[n] = strength(info, h.street, deals[n].bk[h.seat][h.street as usize]);
            }
            net.forward_batch(&f, &bk, &street, &st, &mut lg, None);
            for n in 0..k_n {
                let p = &mut lg[n * a_n..(n + 1) * a_n];
                softmax_legal(p, &h.legal);
                logw[n] += (p[h.slot] as f64).max(1e-12).ln();
            }
        }
    }
    let mx = logw.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let mut w = vec![0.0f64; k_n];
    let (mut z, mut z2) = (0.0f64, 0.0f64);
    for n in 0..k_n {
        w[n] = (logw[n] - mx).exp();
        z += w[n];
    }
    for x in w.iter_mut() {
        *x /= z;
        z2 += *x * *x;
    }
    res.ess = (1.0 / z2).min(n_s as f64);
    if k_n > n_s {
        // systematic resampling: N deals in proportion to the weights, each then of weight 1 / N
        let mut kept = Vec::with_capacity(n_s);
        let u0 = rng.uniform() / n_s as f64;
        let mut cum = w[0];
        let mut j = 0;
        for i in 0..n_s {
            let pos = u0 + i as f64 / n_s as f64;
            while cum < pos && j < k_n - 1 {
                j += 1;
                cum += w[j];
            }
            kept.push(deals[j].clone());
        }
        deals = kept;
        w = vec![1.0 / n_s as f64; n_s];
    }

    // 3. every legal move on every deal (four times with continuation strategies), played out in lockstep
    let (l, _) = t.legal();
    let moves: Vec<usize> = (0..a_n).filter(|&a| l[a]).collect();
    let post = cfg.draws > 0 && cfg.posterior.len() >= p_n;
    let c0 = if post {
        cfg.draws
    } else if cfg.robust {
        4
    } else {
        1
    };
    let m_n = moves.len();
    let exploit = !post && cfg.exploit_weight > 0.0 && cfg.tilts.len() >= p_n;
    // the draws, from their own generator so the deals and rollouts match the other solvers'
    let mut ratios: Vec<Vec<Option<[[f64; 3]; 4]>>> = Vec::new();
    if post {
        let mut g = Mt64::new(cfg.seed ^ 0x9e37_79b9_7f4a_7c15);
        let mut nrm = super::random::Normal::default();
        for _ in 0..c0 {
            ratios.push(
                cfg.posterior[..p_n]
                    .iter()
                    .map(|c| c.as_ref().map(|c| ratio_draw(c, &mut g, &mut nrm)))
                    .collect(),
            );
        }
    }
    let c_n = c0 + exploit as usize; // continuation c0: the opponents as their profiles say
    let r_n = m_n * c_n * n_s; // row r: move r / (C N), continuation (r / N) % C, deal r % N
    let mut tabs: Vec<Table> = Vec::with_capacity(r_n);
    for r in 0..r_n {
        let mut u = t.clone();
        u.board = deals[r % n_s].board.to_vec();
        u.step(moves[r / (c_n * n_s)])?;
        tabs.push(u);
    }
    let mut chips = 0.0f64;
    for &x in &t.stack[..p_n] {
        chips += x as f64;
    }
    let tourney = !ctx.pay.is_empty();
    let st0: Vec<f64> = t.stack.iter().map(|&x| x as f64).collect();
    let eq0 = if tourney {
        start_equity(&st0, ctx)?
    } else {
        vec![0.0; p_n]
    };
    const CHUNK: usize = 2048;
    let mut draw = vec![0.0f64; n_s];
    let mut roll = Mt64::new(if cfg.rollout_seed != 0 {
        cfg.rollout_seed
    } else {
        cfg.seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1)
    });
    let tctx = if tourney { Some(ctx) } else { None };
    let mut lg = Vec::new();
    for _guard in 0..200 {
        let live: Vec<usize> = (0..r_n).filter(|&r| !tabs[r].done()).collect();
        if live.is_empty() {
            break;
        }
        if cfg.crn {
            for x in draw.iter_mut() {
                *x = roll.uniform();
            }
        }
        for chunk in live.chunks(CHUNK) {
            let b_n = chunk.len();
            // each row's inputs, on threads (each row's own; the rows keep their order)
            type Row = (Vec<f32>, Vec<bool>, [i32; 4], i32, f32);
            let rows: Result<Vec<Row>, String> = chunk
                .par_iter()
                .map(|&r| {
                    let u = &tabs[r];
                    let d = &deals[r % n_s];
                    let s = u.actor() as usize;
                    let st = strength(info, u.street(), d.bk[s][u.street() as usize]);
                    Ok((
                        features(u, info, tctx)?,
                        u.legal().0,
                        d.bk[s],
                        u.street(),
                        st,
                    ))
                })
                .collect();
            let mut f = Vec::with_capacity(b_n * nf);
            let (mut bk, mut street, mut st) = (Vec::new(), Vec::new(), Vec::new());
            let mut legal = Vec::with_capacity(b_n);
            for (fi, li, bi, si, sti) in rows? {
                f.extend_from_slice(&fi);
                legal.push(li);
                bk.push(bi);
                street.push(si);
                st.push(sti);
            }
            net.forward_batch(&f, &bk, &street, &st, &mut lg, None);
            for (i, &r) in chunk.iter().enumerate() {
                let u = &mut tabs[r];
                let p = &mut lg[i * a_n..(i + 1) * a_n];
                softmax_legal(p, &legal[i]);
                let cont = (r / n_s) % c_n;
                let actor = u.actor() as usize;
                if actor != hero && post {
                    if let Some(rt) = ratios[cont][actor] {
                        let k = count_group(u.street(), u.bet > u.contrib[actor]);
                        let mut z = 0.0f64;
                        for (a, x) in p.iter_mut().enumerate() {
                            *x = (*x as f64 * rt[k][a.min(2)]) as f32;
                            z += *x as f64;
                        }
                        if z > 0.0 {
                            for x in p.iter_mut() {
                                *x = (*x as f64 / z) as f32;
                            }
                        }
                    }
                } else if actor != hero && cont < c0 {
                    tilt(p, cont, cfg.bias);
                }
                if actor != hero && cont == c0 {
                    // this opponent as its profile says
                    let o = cfg.tilts[actor];
                    let mut z = 0.0f64;
                    for (a, x) in p.iter_mut().enumerate() {
                        *x = (*x as f64
                            * if a == 0 {
                                o.fold
                            } else if a == 1 {
                                o.call
                            } else {
                                o.raise
                            }) as f32;
                        z += *x as f64;
                    }
                    if z > 0.0 {
                        for x in p.iter_mut() {
                            *x = (*x as f64 / z) as f32;
                        }
                    }
                }
                let x = if cfg.crn {
                    draw[r % n_s]
                } else if cfg.rollout_seed != 0 {
                    roll.uniform()
                } else {
                    rng.uniform()
                };
                let mut acc = 0.0f64;
                let mut pick = 1;
                for a in 0..a_n {
                    if legal[i][a] {
                        acc += p[a] as f64;
                        if acc >= x {
                            pick = a;
                            break;
                        }
                    }
                }
                if !legal[i][pick] {
                    if let Some(a) = legal[i].iter().rposition(|&on| on) {
                        pick = a;
                    }
                }
                u.step(pick)?;
            }
        }
    }

    // 4. each move's value: the weighted mean result over the deals (the worst continuation, robust)
    res.q = vec![f64::NAN; a_n];
    for m in 0..m_n {
        let (mut worst, mut profiled) = (f64::INFINITY, 0.0f64);
        for c in 0..c_n {
            // each deal's result on threads, then summed in the deals' order
            let results: Result<Vec<f64>, String> = (0..n_s)
                .into_par_iter()
                .map(|n| {
                    let u = &tabs[(m * c_n + c) * n_s + n];
                    let pay = u.payoffs(&deals[n].rank);
                    Ok(if tourney {
                        let e = end_equity(&st0, &pay, ctx, &u.contrib, &u.folded, &deals[n].rank)?;
                        (e[hero] - eq0[hero]) * chips / BB as f64
                    } else {
                        pay[hero] / BB as f64
                    })
                })
                .collect();
            let mut v = 0.0f64;
            for (n, r) in results?.into_iter().enumerate() {
                v += w[n] * r;
            }
            if c < c0 {
                worst = worst.min(v);
            } else {
                profiled = v;
            }
        }
        res.q[moves[m]] = if exploit {
            (1.0 - cfg.exploit_weight) * worst + cfg.exploit_weight * profiled
        } else {
            worst
        };
    }
    if res.ess < cfg.min_ess * n_s as f64 {
        // too few effective deals: the values are noise, keep the network's policy
        let mut hb = [0i32; 4];
        let s0 = t.street();
        hb[..=s0 as usize].copy_from_slice(&deals[0].bk[hero][..=s0 as usize]);
        let mut out = Vec::new();
        net.forward(
            &features(t, info, tctx)?,
            &hb,
            s0,
            strength(info, s0, hb[s0 as usize]),
            &mut out,
            None,
        );
        res.policy = net.policy(&out, &l);
        res.fell_back = true;
        return Ok(res);
    }
    let mut best = moves[0];
    for &a in &moves {
        if res.q[a] > res.q[best] {
            best = a;
        }
    }
    res.policy = vec![0.0; a_n];
    res.policy[best] = 1.0; // greedy: the tested version
    Ok(res)
}
