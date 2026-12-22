//! Safe river re-solving (`resolve.cpp`; Brown & Sandholm 2017, with the re-solve gadget of Burch, Johanson & Bowling
//! 2014) on Kestrel's blueprint. In f32 and f64 exactly where the C++ is, in the same order.

// the loops index several arrays by hand and action, as the C++ does, so the two read line for line
#![allow(clippy::needless_range_loop)]

use std::collections::BTreeMap;

use rayon::prelude::*;

use super::buckets::river_buckets;
use super::headsup::{combos, HUBlueprint, Node};
use super::random::std_sort;
use crate::cards::eval::evaluate_7cards;

thread_local! {
    // spent buffers, reused: every node of every iteration needs a few, and zeroing new ones cost a third of the solve
    static POOL: std::cell::RefCell<Vec<Vec<f32>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// a buffer of at least len floats from this thread's pool; its contents are stale, every caller writes before reading
fn take(len: usize) -> Vec<f32> {
    let mut v = POOL.with(|p| p.borrow_mut().pop()).unwrap_or_default();
    if v.len() < len {
        v.resize(len, 0.0);
    }
    v
}

/// Resolver::at for a node outside the subgame
const NONE: usize = usize::MAX;

fn give(v: Vec<f32>) {
    POOL.with(|p| p.borrow_mut().push(v));
}

struct RBoard {
    n: usize,
    hand: Vec<usize>,
    bucket: Vec<i32>,
    rank: Vec<u32>,
    order: Vec<usize>,
    /// each hand's two cards, by hand and by place in order
    cards: Vec<[usize; 2]>,
    ocards: Vec<[usize; 2]>,
    /// the runs of equal rank in order: [start, end)
    ties: Vec<(usize, usize)>,
}

impl RBoard {
    /// the lookups the payoffs reuse on every call, once the hands are sorted
    fn index(&mut self) {
        let c = combos();
        self.cards = self
            .hand
            .iter()
            .map(|&h| [c[h][0] as usize, c[h][1] as usize])
            .collect();
        self.ocards = self.order.iter().map(|&h| self.cards[h]).collect();
        self.ties.clear();
        let mut i = 0;
        while i < self.n {
            let mut j = i;
            while j < self.n && self.rank[self.order[j]] == self.rank[self.order[i]] {
                j += 1;
            }
            self.ties.push((i, j));
            i = j;
        }
    }
}

fn compatible(b: &RBoard, opp: &[f32], out: &mut [f32]) {
    let mut total = 0.0f64;
    let mut per = [0.0f64; 52];
    for (&[x, y], &o) in b.cards.iter().zip(&opp[..b.n]) {
        total += o as f64;
        per[x] += o as f64;
        per[y] += o as f64;
    }
    for ((&[x, y], &o), v) in b.cards.iter().zip(&opp[..b.n]).zip(&mut out[..b.n]) {
        *v = (total - per[x] - per[y] + o as f64) as f32;
    }
}

/// each hand's showdown value: what it beats less what beats it, among the opponent's compatible hands, times
/// paid. Two passes over the hands by rank, ties together, the sums in the C++'s order
fn showdown(b: &RBoard, opp: &[f32], paid: f32, out: &mut [f32]) {
    let mut acc = 0.0f64;
    let mut per = [0.0f64; 52];
    for &(lo, hi) in b.ties.iter().rev() {
        for k in (lo..hi).rev() {
            let [x, y] = b.ocards[k];
            out[b.order[k]] = (acc - per[x] - per[y]) as f32;
        }
        for k in (lo..hi).rev() {
            let [x, y] = b.ocards[k];
            let o = opp[b.order[k]] as f64;
            acc += o;
            per[x] += o;
            per[y] += o;
        }
    }
    acc = 0.0;
    per = [0.0; 52];
    for &(lo, hi) in &b.ties {
        for k in lo..hi {
            let [x, y] = b.ocards[k];
            let h = b.order[k];
            out[h] -= (acc - per[x] - per[y]) as f32;
            out[h] *= paid;
        }
        for k in lo..hi {
            let [x, y] = b.ocards[k];
            let o = opp[b.order[k]] as f64;
            acc += o;
            per[x] += o;
            per[y] += o;
        }
    }
}

struct Resolver<'a> {
    bp: &'a HUBlueprint,
    t: &'a [Node],
    b: RBoard,
    purify: f64,
    /// each decision node's region in r and s, by node id (NONE: not in the subgame)
    at: Vec<usize>,
    // regrets and strategy sums, every node's in its own region (at); see Table
    r: Table,
    s: Table,
    us: i32,
}

/// a node-major table of f32 that the root's subtrees update from threads. Sound because a node's region is only
/// touched by the one call working on that node: the subtrees under the root are disjoint, the root's own region is
/// written after they join, and the averages are read (strat) only between solves
struct Table {
    v: Vec<f32>,
    p: *mut f32,
}

// SAFETY: see Table: no two threads ever reach the same region at once
unsafe impl Sync for Table {}
unsafe impl Send for Table {}

impl Table {
    fn new(len: usize) -> Table {
        let mut v = vec![0.0f32; len];
        let p = v.as_mut_ptr();
        Table { v, p }
    }
    fn get(&self, off: usize, len: usize) -> &[f32] {
        assert!(off + len <= self.v.len());
        // SAFETY: in bounds (asserted); only this node's region, which no other thread holds (the Table contract)
        unsafe { std::slice::from_raw_parts(self.p.add(off), len) }
    }
    #[allow(clippy::mut_from_ref)]
    fn region(&self, off: usize, len: usize) -> &mut [f32] {
        assert!(off + len <= self.v.len());
        // SAFETY: in bounds (asserted); exclusive by the Table contract (one caller per node region at a time)
        unsafe { std::slice::from_raw_parts_mut(self.p.add(off), len) }
    }
}

impl<'a> Resolver<'a> {
    fn new(bp: &'a HUBlueprint, board: &[i32]) -> Resolver<'a> {
        let c = combos();
        let mut used = [false; 52];
        for &x in board {
            used[x as usize] = true;
        }
        let rb = river_buckets(&[board[0], board[1], board[2], board[3], board[4]]);
        let mut b = RBoard {
            n: 0,
            hand: vec![],
            bucket: vec![],
            rank: vec![],
            order: vec![],
            cards: vec![],
            ocards: vec![],
            ties: vec![],
        };
        for (h, cc) in c.iter().enumerate() {
            if used[cc[0] as usize] || used[cc[1] as usize] {
                continue;
            }
            let cs = [
                cc[0], cc[1], board[0], board[1], board[2], board[3], board[4],
            ];
            b.hand.push(h);
            b.bucket.push(rb[h]);
            let u: Vec<u8> = cs.iter().map(|&x| x as u8).collect();
            b.rank
                .push(evaluate_7cards(u[0], u[1], u[2], u[3], u[4], u[5], u[6]));
        }
        b.n = b.hand.len();
        b.order = (0..b.n).collect();
        let rank = b.rank.clone();
        std_sort(&mut b.order, |&x, &y| rank[x] < rank[y]);
        b.index();
        Resolver {
            bp,
            t: &bp.nodes,
            b,
            purify: bp.purify,
            at: Vec::new(),
            r: Table::new(0),
            s: Table::new(0),
            us: 0,
        }
    }

    /// the current strategy (regret matching) at a node for every hand, into sg[a * n + i]
    fn current(&self, id: i32, sg: &mut [f32]) {
        let na = self.t[id as usize].children.len();
        let n = self.b.n;
        let x = self.r.get(self.at[id as usize], na * n);
        // by action, then by hand, so the loops run over contiguous hands; each hand's total still adds the actions
        // in order from 0.0
        let mut tot = take(n);
        tot[..n].fill(0.0);
        for k in 0..na {
            for (t, &r) in tot[..n].iter_mut().zip(&x[k * n..(k + 1) * n]) {
                *t += r.max(0.0);
            }
        }
        let even = 1.0 / na as f32;
        for a in 0..na {
            let (row, out) = (&x[a * n..(a + 1) * n], &mut sg[a * n..(a + 1) * n]);
            for ((o, &r), &t) in out.iter_mut().zip(row).zip(&tot[..n]) {
                *o = if t > 0.0 { r.max(0.0) / t } else { even };
            }
        }
        give(tot);
    }

    /// the blueprint's strategy at a river node for hand i, normalised and purified
    fn sig(&self, id: i32, i: usize, a: usize) -> f32 {
        let nd = &self.t[id as usize];
        let na = nd.children.len();
        let row = nd.offset + self.b.bucket[i] as u64 * na as u64;
        let mut x = [0.0f64; 16];
        let mut sum = 0.0;
        for k in 0..na {
            x[k] = self.bp.av(row + k as u64);
            sum += x[k];
        }
        for v in x.iter_mut().take(na) {
            *v = if sum > 0.0 { *v / sum } else { 1.0 / na as f64 };
        }
        let mut keep = 0.0;
        for &v in x.iter().take(na) {
            keep += if v >= self.purify { v } else { 0.0 };
        }
        if keep > 0.0 {
            for v in x.iter_mut().take(na) {
                *v = if *v >= self.purify { *v / keep } else { 0.0 };
            }
        }
        x[a] as f32
    }

    fn strat(&self, sub: bool, avg: bool, id: i32, i: usize, a: usize) -> f32 {
        if !sub {
            return self.sig(id, i, a);
        }
        let na = self.t[id as usize].children.len();
        let n = self.b.n;
        let x = (if avg { &self.s } else { &self.r }).get(self.at[id as usize], na * n);
        let mut tot = 0.0f32;
        for k in 0..na {
            tot += x[k * n + i].max(0.0);
        }
        if tot <= 0.0 {
            return if avg {
                self.sig(id, i, a)
            } else {
                1.0 / na as f32
            };
        }
        x[a * n + i].max(0.0) / tot
    }

    fn build(&mut self, root: i32) {
        let mut total = 0usize;
        self.at = vec![NONE; self.t.len()];
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let nd = &self.t[id as usize];
            if nd.kind != 0 {
                continue;
            }
            self.at[id as usize] = total;
            total += nd.children.len() * self.b.n;
            stack.extend_from_slice(&nd.children);
        }
        self.r = Table::new(total);
        self.s = Table::new(total);
    }

    fn terminal(&self, id: i32, trav: i32, ro: &[f32], out: &mut [f32]) {
        let nd = &self.t[id as usize];
        if nd.kind == 1 {
            let paid = (if nd.folder != 0 { nd.c[1] } else { nd.c[0] }) as f32;
            compatible(&self.b, ro, out);
            let sign = if nd.folder == trav { -1.0f32 } else { 1.0 };
            for v in out.iter_mut().take(self.b.n) {
                *v *= sign * paid;
            }
        } else {
            showdown(&self.b, ro, nd.c[0].min(nd.c[1]) as f32, out);
        }
    }

    /// CFR+ for player trav. At the root (par) the actions' subtrees run on threads, as the C++'s; they touch disjoint
    /// regrets and their values are summed in action order, so the result is the serial solve's
    #[allow(clippy::too_many_arguments)]
    fn cfr(
        &self,
        id: i32,
        trav: i32,
        rt: &[f32],
        ro: &[f32],
        out: &mut [f32],
        weight: f32,
        par: bool,
    ) {
        let n = self.b.n;
        let nd = &self.t[id as usize];
        if nd.kind != 0 {
            return self.terminal(id, trav, ro, out);
        }
        let na = nd.children.len();
        let mine = nd.player == trav;
        let mut sg = take(na * n);
        self.current(id, &mut sg);
        let mut vals = take(na * n);
        let reach_of = |a: usize, reach: &mut [f32]| {
            for i in 0..n {
                reach[i] = (if mine { rt[i] } else { ro[i] }) * sg[a * n + i];
            }
        };
        let child = |a: usize, reach: &[f32], v: &mut [f32]| {
            if mine {
                self.cfr(nd.children[a], trav, reach, ro, v, weight, false);
            } else {
                self.cfr(nd.children[a], trav, rt, reach, v, weight, false);
            }
        };
        if par && na > 1 {
            vals[..na * n]
                .par_chunks_mut(n)
                .enumerate()
                .for_each(|(a, v)| {
                    let mut reach = take(n);
                    reach_of(a, &mut reach);
                    child(a, &reach[..n], v);
                    give(reach);
                });
        } else {
            let mut reach = take(n);
            for (a, v) in vals[..na * n].chunks_mut(n).enumerate() {
                reach_of(a, &mut reach);
                child(a, &reach[..n], v);
            }
            give(reach);
        }
        out[..n].fill(0.0);
        if mine {
            let off = self.at[id as usize];
            for a in 0..na {
                for i in 0..n {
                    out[i] += sg[a * n + i] * vals[a * n + i];
                }
            }
            let (rn, sn) = (self.r.region(off, na * n), self.s.region(off, na * n));
            for a in 0..na {
                for i in 0..n {
                    let k = a * n + i;
                    rn[k] = (rn[k] + vals[k] - out[i]).max(0.0);
                    sn[k] += weight * rt[i] * sg[k];
                }
            }
        } else {
            for a in 0..na {
                for i in 0..n {
                    out[i] += vals[a * n + i];
                }
            }
        }
        give(sg);
        give(vals);
    }

    fn best_response(&self, sub: bool, id: i32, br: i32, ro: &[f32], out: &mut [f32]) {
        let nd = &self.t[id as usize];
        let n = self.b.n;
        if nd.kind != 0 {
            return self.terminal(id, br, ro, out);
        }
        let na = nd.children.len();
        let (mut child, mut reach) = (vec![0.0f32; n], vec![0.0f32; n]);
        if nd.player == br {
            out[..n].fill(-1e30);
            for a in 0..na {
                self.best_response(sub, nd.children[a], br, ro, &mut child);
                for i in 0..n {
                    out[i] = out[i].max(child[i]);
                }
            }
        } else {
            out[..n].fill(0.0);
            for a in 0..na {
                for i in 0..n {
                    reach[i] = ro[i] * self.strat(sub, true, id, i, a);
                }
                self.best_response(sub, nd.children[a], br, &reach, &mut child);
                for i in 0..n {
                    out[i] += child[i];
                }
            }
        }
    }

    /// the gadget's alternative value for each opponent hand (see HUBlueprint::gadget), given our reach r_us
    fn gadget_values(&self, root: i32, r_us: &[f32]) -> Vec<f32> {
        let mut cbv = vec![0.0f32; self.b.n];
        match self.bp.gadget {
            1 => self.eval([false; 2], root, 1 - self.us, r_us, &mut cbv),
            2 => cbv.fill(-1e30),
            _ => self.best_response(false, root, 1 - self.us, r_us, &mut cbv),
        }
        cbv
    }

    /// counterfactual values for trav when each player p plays the re-solve (sub[p]) or the blueprint
    fn eval(&self, sub: [bool; 2], id: i32, trav: i32, ro: &[f32], out: &mut [f32]) {
        let nd = &self.t[id as usize];
        let n = self.b.n;
        if nd.kind != 0 {
            return self.terminal(id, trav, ro, out);
        }
        let sp = sub[nd.player as usize];
        let (mut child, mut reach) = (vec![0.0f32; n], vec![0.0f32; n]);
        out[..n].fill(0.0);
        for a in 0..nd.children.len() {
            if nd.player == trav {
                self.eval(sub, nd.children[a], trav, ro, &mut child);
                for i in 0..n {
                    out[i] += self.strat(sp, true, id, i, a) * child[i];
                }
            } else {
                for i in 0..n {
                    reach[i] = ro[i] * self.strat(sp, true, id, i, a);
                }
                self.eval(sub, nd.children[a], trav, &reach, &mut child);
                for i in 0..n {
                    out[i] += child[i];
                }
            }
        }
    }

    fn solve(
        &mut self,
        root: i32,
        r_us: &[f32],
        r_opp: &[f32],
        cbv: &[f32],
        iters: i32,
        floor: f32,
    ) {
        let n = self.b.n;
        let opp = 1 - self.us;
        self.build(root);
        let mut g = vec![0.0f32; 2 * n];
        let (mut ro, mut v) = (vec![0.0f32; n], vec![0.0f32; n]);
        let mut rg = r_opp.to_vec();
        let top = rg
            .iter()
            .copied()
            .fold(f32::NEG_INFINITY, |a, b| if a < b { b } else { a });
        for x in rg.iter_mut() {
            *x = x.max(floor * top);
        }
        let enter = |g: &[f32], i: usize| {
            let (e, q) = (g[i].max(0.0), g[n + i].max(0.0));
            if e + q > 0.0 {
                e / (e + q)
            } else {
                0.5
            }
        };
        for t in 1..=iters {
            for i in 0..n {
                ro[i] = rg[i] * enter(&g, i);
            }
            self.cfr(root, self.us, r_us, &ro, &mut v, t as f32, true);
            self.cfr(root, opp, &rg, r_us, &mut v, t as f32, true);
            for i in 0..n {
                let e = enter(&g, i);
                let mix = e * v[i] + (1.0 - e) * cbv[i];
                g[i] = (g[i] + v[i] - mix).max(0.0);
                g[n + i] = (g[n + i] + cbv[i] - mix).max(0.0);
            }
        }
    }
}

impl HUBlueprint {
    /// diagnostic: re-solve the river at root for us, then us's value per unit of joint reach (chips) when us plays
    /// (the re-solve, the blueprint) and the opponent the blueprint, on the unfloored ranges r0, r1
    pub(crate) fn river_eval(
        &self,
        root: i32,
        us: i32,
        board: &[i32],
        r0: &[f64],
        r1: &[f64],
    ) -> Option<(f64, f64)> {
        let mut rs = Resolver::new(self, board);
        let n = rs.b.n;
        if n == 0 || rs.b.bucket.iter().any(|&b| b < 0) {
            return None;
        }
        rs.us = us;
        let u = us as usize;
        let r: [Vec<f32>; 2] = [
            (0..n).map(|i| r0[rs.b.hand[i]] as f32).collect(),
            (0..n).map(|i| r1[rs.b.hand[i]] as f32).collect(),
        ];
        let cbv = rs.gadget_values(root, &r[u]);
        rs.solve(
            root,
            &r[u],
            &r[1 - u],
            &cbv,
            self.resolve_iters,
            self.min_reach as f32,
        );
        let mut mass = vec![0.0f32; n];
        compatible(&rs.b, &r[1 - u], &mut mass);
        let norm: f64 = (0..n).map(|i| r[u][i] as f64 * mass[i] as f64).sum();
        if norm <= 0.0 {
            return None;
        }
        let mut v = vec![0.0f32; n];
        let mut val = |sub: [bool; 2]| {
            rs.eval(sub, root, us, &r[1 - u], &mut v);
            (0..n).map(|i| r[u][i] as f64 * v[i] as f64).sum::<f64>() / norm
        };
        let mut sub = [false; 2];
        sub[u] = true;
        let re = val(sub);
        Some((re, val([false; 2])))
    }

    /// the re-solved strategies of the river subgame at root for player us, at every one of us's nodes in it: node
    /// -> 1326 x 6 (combo-major). Nothing in it depends on the river's actions, so one solve serves the hand
    pub(crate) fn river_resolve(
        &self,
        root: i32,
        us: i32,
        board: &[i32],
        r0: &[f64],
        r1: &[f64],
    ) -> Option<BTreeMap<i32, Vec<f32>>> {
        if board.len() != 5 || !(0..2).contains(&us) {
            return None;
        }
        if root < 0
            || root as usize >= self.nodes.len()
            || self.nodes[root as usize].kind != 0
            || self.nodes[root as usize].street != 3
        {
            return None;
        }
        let mut rs = Resolver::new(self, board);
        let n = rs.b.n;
        if n == 0 || rs.b.bucket.iter().any(|&b| b < 0) {
            return None;
        }
        rs.us = us;
        let us = us as usize;
        let r: [Vec<f32>; 2] = [
            (0..n).map(|i| r0[rs.b.hand[i]] as f32).collect(),
            (0..n).map(|i| r1[rs.b.hand[i]] as f32).collect(),
        ];
        // std::max_element then <= 0
        let top = r[1 - us]
            .iter()
            .copied()
            .fold(f32::NEG_INFINITY, |a, b| if a < b { b } else { a });
        if top <= 0.0 {
            return None;
        }
        let cbv = rs.gadget_values(root, &r[us]);
        rs.solve(
            root,
            &r[us],
            &r[1 - us],
            &cbv,
            self.resolve_iters,
            self.min_reach as f32,
        );
        let mut all = BTreeMap::new();
        for (id, &o) in rs.at.iter().enumerate() {
            let nd = &self.nodes[id];
            if o == NONE || nd.player != rs.us {
                continue;
            }
            let mut out = vec![0.0f32; 1326 * 6];
            for i in 0..n {
                for a in 0..nd.children.len() {
                    out[rs.b.hand[i] * 6 + a] = rs.strat(true, true, id as i32, i, a);
                }
            }
            all.insert(id as i32, out);
        }
        Some(all)
    }
}
