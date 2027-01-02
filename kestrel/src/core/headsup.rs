//! The heads-up game (`headsup.cpp`): the card names, and the blueprint engine with its off-tree mapping, defence floor,
//! river re-solve (`resolve.rs`) and TexasSolver (`texassolver.rs`) on the turn and river.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use super::buckets::{bucket_of, buckets_init};
use super::texassolver::{texassolver_solve, texassolver_walk, TexasSolverConfig, TexasSolverSpot};
use crate::cards::eval::evaluate;

pub(crate) const BOARD_N: [usize; 4] = [0, 3, 4, 5];

/// a card from its name, "As" or "Td" (the suit in either case): rank * 4 + suit, suits in the order c, d, h, s
pub fn card_from(s: &str) -> Result<i32, String> {
    let b = s.as_bytes();
    let bad = || format!("bad card: {s}");
    if b.len() != 2 {
        return Err(bad());
    }
    let r = b"23456789TJQKA"
        .iter()
        .position(|&c| c == b[0])
        .ok_or_else(bad)?;
    let u = b"cdhs"
        .iter()
        .position(|&c| c == b[1].to_ascii_lowercase())
        .ok_or_else(bad)?;
    Ok(r as i32 * 4 + u as i32)
}

/// a card's name
pub fn card_str(c: i32) -> String {
    let r = b"23456789TJQKA"[(c >> 2) as usize] as char;
    let s = b"cdhs"[(c & 3) as usize] as char;
    format!("{r}{s}")
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HUAction {
    pub player: i32,
    /// 'k' check, 'c' call, 'f' fold, 'b' bet or raise
    pub kind: u8,
    pub to: i64,
}

#[derive(Clone, Debug, Default)]
pub struct HUSpot {
    pub streets: Vec<Vec<HUAction>>,
    pub me: i32,
    pub hole: [i32; 2],
    pub board: Vec<i32>,
    pub min_to: i64,
    pub max_to: i64,
    pub can_raise: bool,
    pub facing: bool,
    pub pot: i64,
    pub my_bet: i64,
    pub their_bet: i64,
    pub my_stack: i64,
    pub their_stack: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HUOption {
    pub kind: u8,
    pub to: i64,
    pub prob: f64,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct HUAnswer {
    pub on_tree: bool,
    pub node: i32,
    pub bucket: i32,
    pub floored: bool,
    pub resolved: bool,
    /// over the node's actions, before purification (the table's or the re-solve's)
    pub strategy: Vec<f64>,
    pub options: Vec<HUOption>,
    /// every action at the node, probability 0 included: what a person may choose (options keeps the played ones)
    pub all: Vec<HUOption>,
}

impl Default for HUAnswer {
    fn default() -> Self {
        HUAnswer {
            on_tree: false,
            node: -1,
            bucket: -1,
            floored: false,
            resolved: false,
            strategy: vec![],
            options: vec![],
            all: vec![],
        }
    }
}

pub(crate) struct Node {
    pub kind: i32,
    pub player: i32,
    pub street: i32,
    pub folder: i32,
    pub c: [i64; 2],
    pub offset: u64,
    pub labels: Vec<String>,
    pub children: Vec<i32>,
}

#[derive(Clone, Copy)]
pub(crate) struct Step {
    pub node: i32,
    pub child: i32,
    pub player: i32,
    pub board_n: usize,
}

/// a line the defence floor has seen: its key, our range on it and the board's strengths
type FloorLine = (String, Vec<f64>, Vec<f64>);

pub struct HUBlueprint {
    floor_from: f64,
    pub(crate) nodes: Vec<Node>,
    avg: Vec<u8>,
    avgf: Vec<f32>,
    pub(crate) resolve_iters: i32,
    pub(crate) min_reach: f64,
    // one river solve per hand and seat (keyed by the line before the river), read at each of our river nodes
    resolved: BTreeMap<String, BTreeMap<i32, Vec<f32>>>,
    ts: TexasSolverConfig,
    use_ts: bool,
    ts_trees: BTreeMap<String, Value>,
    pub(crate) purify: f64,
    // per engine, so off-tree mappings differ between runs (within a hand they are fixed: see decide)
    salt: u64,
    resolve_floor: bool,
    // both seats' starting chips in the tree it was trained on (20000: 200bb)
    depth: i64,
    last_history: Vec<Step>,
    // the defence floor's range and strengths for the last few lines: the same for every holding asked at a spot (an
    // off-tree bet maps by our cards, so a spot can have a few lines), and the river's range costs a hand-strength
    // evaluation per holding
    floor_memo: std::sync::Mutex<Vec<FloorLine>>,
    // the re-solve's gadget values: 0 the opponent's best response to the blueprint, 1 the blueprint's own values
    // (the opponent playing it; the default: it beats its own blueprint and LBR wins less from it than from 0),
    // 2 none (unsafe)
    pub(crate) gadget: u8,
}

/// split as the C++ does with getline: nothing from "", and no empty last piece after a trailing separator
fn split(s: &str, sep: char) -> Vec<String> {
    if s.is_empty() {
        return vec![];
    }
    let mut v: Vec<String> = s.split(sep).map(String::from).collect();
    if s.ends_with(sep) {
        v.pop();
    }
    v
}

/// the depth of a tree without an all-in at its first decision (none was ever trained): the 200bb game's
pub const DEFAULT_DEPTH: i64 = 20000;

/// a tree's depth: the chips both seats have in at the all-in child of the first decision
fn node_depth(nodes: &[Node]) -> Option<i64> {
    let root = nodes.first()?;
    let k = root.labels.iter().position(|l| l == "allin")?;
    let ch = nodes.get(*root.children.get(k)? as usize)?;
    Some(ch.c[0].max(ch.c[1]))
}

/// the depth of the pack in `dir`, from its tree.tsv alone (no strategy, no buckets): the line of the first decision,
/// then its all-in child's chips. None if the file is missing or has no all-in there
pub fn tree_depth(dir: &Path) -> Option<i64> {
    let tree = std::fs::read_to_string(dir.join("tree.tsv")).ok()?;
    let row = |l: &str| -> Vec<String> {
        l.trim_end_matches('\r')
            .split('\t')
            .map(String::from)
            .collect()
    };
    let mut lines = tree.lines().skip(1);
    let root = row(lines.next()?);
    let (labels, kids) = (split(root.get(7)?, ','), split(root.get(8)?, ','));
    let want = kids.get(labels.iter().position(|l| l == "allin")?)?.clone();
    let ch = lines.map(row).find(|f| f.first() == Some(&want))?;
    let (c0, c1) = (
        ch.get(4)?.parse::<i64>().ok()?,
        ch.get(5)?.parse::<i64>().ok()?,
    );
    Some(c0.max(c1))
}

/// which of several heads-up packs plays a hand, by their depths (chips) and the hand's effective stack (chips):
/// at or below `short_max` (0 turns it off) the shallowest pack no deeper than `short_max`, otherwise, or if there is
/// none, the deepest. A pack plays every stack, mapping bets into its own tree; this only picks the nearer one
pub fn pick_by_depth(depths: &[i64], effective: i64, short_max: i64) -> Option<usize> {
    let deepest = (0..depths.len()).max_by_key(|&k| (depths[k], std::cmp::Reverse(k)));
    if short_max <= 0 || effective > short_max {
        return deepest;
    }
    (0..depths.len())
        .filter(|&k| depths[k] <= short_max)
        .min_by_key(|&k| (depths[k], k))
        .or(deepest)
}

fn read_file(p: &Path) -> Option<Vec<u8>> {
    std::fs::read(p).ok()
}

/// a fresh 64-bit salt from the OS (the C++ std::random_device)
pub(crate) fn os_random() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64),
    );
    h.finish()
}

/// splitmix64's finaliser
fn mix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}

fn fnv1a(s: &str) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for &c in s.as_bytes() {
        h = (h ^ c as u64).wrapping_mul(0x100000001b3);
    }
    h
}

/// std::clamp(v, lo, hi)
fn clamp(v: i64, lo: i64, hi: i64) -> i64 {
    if v < lo {
        lo
    } else if hi < v {
        hi
    } else {
        v
    }
}

/// std::llround: halves away from zero
fn llround(x: f64) -> i64 {
    x.round() as i64
}

fn parse_i64(s: &str) -> Result<i64, String> {
    s.trim_start()
        .parse::<i64>()
        .map_err(|_| format!("tree.tsv: bad number {s:?}"))
}

impl HUBlueprint {
    /// dir: tree.tsv and avg.u8 (the data pack) or avg.f32 (a training run); abs: the buckets, if not in dir
    pub fn new(
        dir: &Path,
        purify: f64,
        floor_from: f64,
        abs: Option<&Path>,
    ) -> Result<HUBlueprint, String> {
        buckets_init(abs.unwrap_or(dir))?;
        let tree = std::fs::read_to_string(dir.join("tree.tsv"))
            .map_err(|_| format!("no {}/tree.tsv", dir.display()))?;
        let mut nodes: Vec<Node> = vec![];
        let mut lines: Vec<&str> = tree.split('\n').collect();
        if lines.last() == Some(&"") {
            lines.pop(); // getline gives no line after the last newline
        }
        for line in lines.into_iter().skip(1) {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let mut f: Vec<&str> = line.split('\t').collect();
            while f.len() < 9 {
                f.push("");
            }
            let id = parse_i64(f[0])? as usize;
            if id >= nodes.len() {
                nodes.resize_with(id + 1, || Node {
                    kind: 0,
                    player: 0,
                    street: 0,
                    folder: -1,
                    c: [0, 0],
                    offset: 0,
                    labels: vec![],
                    children: vec![],
                });
            }
            let n = &mut nodes[id];
            n.kind = parse_i64(f[1])? as i32;
            n.player = parse_i64(f[2])? as i32;
            n.street = parse_i64(f[3])? as i32;
            n.c = [parse_i64(f[4])?, parse_i64(f[5])?];
            n.offset = parse_i64(f[6])? as u64;
            n.labels = split(f[7], ',');
            for c in split(f[8], ',') {
                n.children.push(parse_i64(&c)? as i32);
            }
        }
        for i in 0..nodes.len() {
            for k in 0..nodes[i].labels.len() {
                if nodes[i].labels[k] == "fold" {
                    let (ch, p) = (nodes[i].children[k] as usize, nodes[i].player);
                    nodes[ch].folder = p;
                }
            }
        }
        let depth = node_depth(&nodes).unwrap_or(DEFAULT_DEPTH);
        let (mut avg, mut avgf) = (vec![], vec![]);
        if let Some(b) = read_file(&dir.join("avg.f32")) {
            avgf = b
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect();
        } else {
            avg = read_file(&dir.join("avg.u8"))
                .ok_or_else(|| format!("no {}/avg.u8 or avg.f32", dir.display()))?;
        }
        Ok(HUBlueprint {
            floor_from,
            nodes,
            avg,
            avgf,
            resolve_iters: 0,
            min_reach: 0.02,
            resolved: BTreeMap::new(),
            last_history: vec![],
            floor_memo: std::sync::Mutex::new(Vec::new()),
            gadget: 1,
            ts: TexasSolverConfig::default(),
            use_ts: false,
            ts_trees: BTreeMap::new(),
            purify,
            salt: os_random(),
            resolve_floor: true,
            depth,
        })
    }

    /// both seats' starting chips in the pack's tree (20000 for the 200bb pack, 2000 for a 20bb one): the stack a
    /// hand dealt for this pack starts with
    pub fn depth(&self) -> i64 {
        self.depth
    }

    /// safe re-solving of river spots: CFR+ iterations (0 = off) and the gadget's minimum opponent reach
    pub fn set_resolve(&mut self, iters: i32, min_reach: f64) {
        self.resolve_iters = iters;
        self.min_reach = min_reach;
    }
    /// the defence floor on top of a re-solved strategy: on by default (LBR +105 with it, +146 without; it voids the
    /// re-solve's formal safety guarantee). Off, the re-solve is only purified
    pub fn set_resolve_floor(&mut self, on: bool) {
        self.resolve_floor = on;
    }
    /// diagnostic: after decide() at a river spot, (re-solve, blueprint) value for the player to act, in chips per
    /// unit of joint reach, against the blueprint on the blueprint's ranges; min_reach sets the solve's range floor
    pub fn river_eval_last(
        &mut self,
        s: &HUSpot,
        other: bool,
        min_reach: f64,
    ) -> Option<(f64, f64)> {
        let ans = self.decide(s, false, 0);
        let mut root = ans.node;
        for h in self.last_history.iter() {
            if h.board_n == 5 {
                root = h.node;
                break;
            }
        }
        if root < 0 {
            return None;
        }
        let before: Vec<Step> = self
            .last_history
            .iter()
            .filter(|h| h.board_n < 5)
            .copied()
            .collect();
        let (r0, r1) = (
            self.reach(&before, 0, &s.board),
            self.reach(&before, 1, &s.board),
        );
        let keep = self.min_reach;
        self.min_reach = min_reach;
        let us = if other { 1 - s.me } else { s.me };
        let out = self.river_eval(root, us, &s.board, &r0, &r1);
        self.min_reach = keep;
        out
    }
    /// the re-solve's gadget values (see the field): 0 best response, 1 the blueprint's own (the default), 2 none
    pub fn set_resolve_gadget(&mut self, mode: u8) {
        self.gadget = mode;
    }
    pub fn resolve_gadget(&self) -> u8 {
        self.gadget
    }
    pub fn resolve_floor(&self) -> bool {
        self.resolve_floor
    }
    /// TexasSolver on the turn and river, from both players' blueprint ranges (as the Python bot's resolve())
    pub fn set_texassolver(&mut self, c: TexasSolverConfig) {
        self.ts = c;
        self.use_ts = true;
    }
    /// the off-tree mappings' salt (random per engine); fixed only to compare runs
    pub fn set_salt(&mut self, s: u64) {
        self.salt = s;
    }

    pub(crate) fn av(&self, i: u64) -> f64 {
        if self.avgf.is_empty() {
            self.avg[i as usize] as f64
        } else {
            (self.avgf[i as usize] as f64).max(0.0)
        }
    }

    pub fn bucket(&self, hole: [i32; 2], board: &[i32]) -> i32 {
        let mut c = vec![hole[0], hole[1]];
        c.extend_from_slice(board);
        bucket_of(&c)
    }

    fn frac(to: f64, their: f64, mine: f64, pot: f64) -> f64 {
        (to - their) / (pot + (their - mine)).max(1.0)
    }

    fn child(&self, node: i32, labels: &[&str]) -> i32 {
        let n = &self.nodes[node as usize];
        for l in labels {
            for k in 0..n.labels.len() {
                if n.labels[k] == *l {
                    return n.children[k];
                }
            }
        }
        -1
    }

    // draw: the pseudo-harmonic mapping's uniform draw for this bet, a pure function of the hand so far (see decide)
    fn map_raise(&self, node: i32, x: f64, det: bool, draw: f64) -> i32 {
        let n = &self.nodes[node as usize];
        let p = n.player as usize;
        let mut c: Vec<(f64, i32)> = vec![];
        for k in 0..n.labels.len() {
            let l = &n.labels[k];
            if l == "fold" || l == "check" || l == "call" {
                continue;
            }
            let ch = &self.nodes[n.children[k] as usize];
            c.push((
                Self::frac(
                    ch.c[p] as f64,
                    n.c[1 - p] as f64,
                    n.c[p] as f64,
                    (n.c[0] + n.c[1]) as f64,
                ),
                n.children[k],
            ));
        }
        if c.is_empty() {
            return -1;
        }
        super::random::std_sort(&mut c, |a, b| {
            // std::pair's <
            a.0 < b.0 || (b.0.partial_cmp(&a.0) != Some(std::cmp::Ordering::Less) && a.1 < b.1)
        });
        if x <= c[0].0 {
            return c[0].1;
        }
        if x >= c[c.len() - 1].0 {
            return c[c.len() - 1].1;
        }
        for k in 0..c.len() - 1 {
            let (a, b) = (c[k].0, c[k + 1].0);
            if a <= x && x <= b {
                // pseudo-harmonic mapping (Ganzfried & Sandholm)
                let pa = ((b - x) * (1.0 + a)) / ((b - a) * (1.0 + x)).max(1e-9);
                if det {
                    return if pa >= 0.5 { c[k].1 } else { c[k + 1].1 };
                }
                return if draw < pa { c[k].1 } else { c[k + 1].1 };
            }
        }
        c[c.len() - 1].1
    }

    pub fn decide(&mut self, s: &HUSpot, det: bool, round_to: i64) -> HUAnswer {
        let mut ans = HUAnswer::default();
        let mut node = 0i32;
        let mut history: Vec<Step> = vec![];
        let mut bets = [50.0f64, 100.0];
        let mut pot = 0.0f64;
        // an off-tree bet keeps one mapping for the whole hand (the Python bot caches it per betting history): its draw
        // is a hash of everything known when it was made (our seat and cards, the board and the betting up to it) and
        // this engine's salt, so every replay of the hand maps it to the same child while different hands draw afresh
        let mut sig = format!("{}|{},{}", s.me, s.hole[0], s.hole[1]);
        let rnd = |v: i64| {
            if round_to > 0 {
                (llround(v as f64 / round_to as f64) * round_to) as f64
            } else {
                v as f64
            }
        };
        for (si, street) in s.streets.iter().enumerate() {
            if si >= BOARD_N.len() {
                return ans;
            }
            if si > 0 {
                pot += bets[0] + bets[1];
                bets = [0.0, 0.0];
            }
            sig.push('/');
            for c in s.board.iter().take(BOARD_N[si]) {
                sig += &format!("{c},");
            }
            for a in street {
                sig += &format!("{}{}{};", a.player, a.kind as char, a.to);
                let n = &self.nodes[node as usize];
                if n.kind != 0 || n.player != a.player {
                    return ans;
                }
                let (p, before) = (a.player as usize, node);
                if a.kind == b'f' {
                    node = self.child(node, &["fold"]);
                } else if a.kind == b'k' || a.kind == b'c' {
                    bets[p] = bets[1 - p];
                    node = self.child(node, &["check", "call"]);
                } else {
                    let to = rnd(a.to);
                    let x = Self::frac(to, bets[1 - p], bets[p], pot + bets[0] + bets[1]);
                    bets[p] = to;
                    let draw =
                        (mix64(fnv1a(&sig) ^ self.salt) >> 11) as f64 * (1.0 / 9007199254740992.0);
                    node = self.map_raise(node, x, det, draw);
                }
                if node < 0 {
                    return ans;
                }
                let ch = &self.nodes[before as usize].children;
                let child = ch.iter().position(|&c| c == node).unwrap_or(ch.len()) as i32;
                history.push(Step {
                    node: before,
                    child,
                    player: p as i32,
                    board_n: BOARD_N[si],
                });
            }
        }
        self.last_history = history.clone();
        let n = &self.nodes[node as usize];
        let p = s.me as usize;
        if n.kind != 0 || n.player != s.me || n.street != s.streets.len() as i32 - 1 {
            return ans;
        }
        let b = self.bucket(s.hole, &s.board);
        if b < 0 {
            return ans;
        }
        ans.node = node;
        ans.bucket = b;
        if self.use_ts
            && (s.board.len() == 4 || s.board.len() == 5)
            && self.texassolver(s, &history, &mut ans)
        {
            ans.on_tree = true;
            return ans;
        }
        let n = &self.nodes[node as usize];
        let k = n.labels.len();
        let mut st = vec![0.0f64; k];
        let mut tot = 0.0;
        for (j, v) in st.iter_mut().enumerate() {
            *v = self.av(n.offset + b as u64 * k as u64 + j as u64);
            tot += *v;
        }
        for v in st.iter_mut() {
            *v = if tot > 0.0 { *v / tot } else { 1.0 / k as f64 };
        }
        if self.resolve_iters > 0 && n.street == 3 && s.board.len() == 5 {
            let mut root = node;
            let mut key = String::new();
            for h in &history {
                if h.board_n == 5 && root == node {
                    root = h.node;
                }
                if h.board_n < 5 {
                    key += &format!("{}:{},", h.node, h.child);
                }
            }
            for c in &s.board {
                key += &format!("/{c}");
            }
            key += &format!("|{root}|{}", s.me);
            // the solve's inputs (root, seat, ranges before the river) do not depend on the river's actions, so one
            // solve serves every river decision of the hand
            if !self.resolved.contains_key(&key) {
                let before: Vec<Step> = history.iter().filter(|h| h.board_n < 5).copied().collect();
                let (r0, r1) = (
                    self.reach(&before, 0, &s.board),
                    self.reach(&before, 1, &s.board),
                );
                if let Some(out) = self.river_resolve(root, s.me, &s.board, &r0, &r1) {
                    if self.resolved.len() >= 16 {
                        self.resolved.clear();
                    }
                    self.resolved.insert(key.clone(), out);
                }
            }
            if let Some(res) = self.resolved.get(&key).and_then(|m| m.get(&node)) {
                let (lo, hi) = (s.hole[0].min(s.hole[1]), s.hole[0].max(s.hole[1]));
                let combo = (lo * 51 - lo * (lo - 1) / 2 + (hi - lo - 1)) as usize;
                let mut r = vec![0.0f64; k];
                let mut rt = 0.0;
                for (j, v) in r.iter_mut().enumerate() {
                    *v = res[combo * 6 + j] as f64;
                    rt += *v;
                }
                if rt > 0.0 {
                    for j in 0..k {
                        st[j] = r[j] / rt;
                    }
                    ans.resolved = true;
                }
            }
        }
        ans.strategy = st.clone();
        tot = 0.0;
        for v in st.iter_mut() {
            *v = if *v < self.purify { 0.0 } else { *v };
            tot += *v;
        }
        for v in st.iter_mut() {
            *v = if tot > 0.0 { *v / tot } else { 1.0 / k as f64 };
        }
        if !ans.resolved || self.resolve_floor {
            ans.floored = self.defence_floor(s, &history, node, &mut st);
        }
        let n = &self.nodes[node as usize];
        for j in 0..k {
            let l = &n.labels[j];
            let o = if l == "fold" {
                HUOption {
                    kind: b'f',
                    to: 0,
                    prob: st[j],
                    label: l.clone(),
                }
            } else if l == "check" || l == "call" || !s.can_raise {
                HUOption {
                    kind: b'k',
                    to: 0,
                    prob: st[j],
                    label: l.clone(),
                }
            } else if l == "allin" {
                HUOption {
                    kind: b'b',
                    to: s.max_to,
                    prob: st[j],
                    label: l.clone(),
                }
            } else {
                let ch = &self.nodes[n.children[j] as usize];
                let f = Self::frac(
                    ch.c[p] as f64,
                    n.c[1 - p] as f64,
                    n.c[p] as f64,
                    (n.c[0] + n.c[1]) as f64,
                );
                let real_to = bets[1 - p] + f * (pot + bets[0] + bets[1] + bets[1 - p] - bets[p]);
                let mut to = llround(real_to);
                if round_to > 0 {
                    to = llround(real_to / round_to as f64) * round_to;
                }
                HUOption {
                    kind: b'b',
                    to: clamp(to, s.min_to, s.max_to),
                    prob: st[j],
                    label: l.clone(),
                }
            };
            if st[j] > 0.0 {
                ans.options.push(o.clone());
            }
            ans.all.push(o);
        }
        ans.on_tree = true;
        ans
    }

    pub(crate) fn reach(&self, history: &[Step], player: i32, board: &[i32]) -> Vec<f64> {
        let cs = combos();
        let mut w = vec![1.0f64; cs.len()];
        for k in 0..cs.len() {
            if blocked(cs[k], board) {
                w[k] = 0.0;
            }
        }
        for h in history {
            if h.player != player {
                continue;
            }
            let n = &self.nodes[h.node as usize];
            let kk = n.labels.len();
            let b = &board[..h.board_n];
            for k in 0..cs.len() {
                if w[k] == 0.0 {
                    continue;
                }
                let bk = self.bucket(cs[k], b);
                if bk < 0 {
                    w[k] = 0.0;
                    continue;
                }
                let row = n.offset + bk as u64 * kk as u64;
                let mut tot = 0.0;
                for j in 0..kk {
                    tot += self.av(row + j as u64);
                }
                w[k] *= if tot > 0.0 {
                    self.av(row + h.child as u64) / tot
                } else {
                    1.0 / kk as f64
                };
            }
        }
        w
    }

    // facing a bet of floor_from x the pot or more after the flop, a hand in the top P/(P+B) of our range never folds
    fn defence_floor(&self, s: &HUSpot, history: &[Step], node: i32, st: &mut [f64]) -> bool {
        if self.floor_from <= 0.0 || s.board.is_empty() {
            return false;
        }
        let n = &self.nodes[node as usize];
        let (mut fi, mut ci) = (-1i32, -1i32);
        for (j, l) in n.labels.iter().enumerate() {
            if l == "fold" {
                fi = j as i32;
            }
            if l == "call" {
                ci = j as i32;
            }
        }
        if fi < 0 || ci < 0 || st[fi as usize] <= 0.0 {
            return false;
        }
        let to_call = (s.their_bet - s.my_bet).min(s.my_stack) as f64;
        let pot_before = s.pot as f64 - to_call;
        if to_call < self.floor_from * pot_before.max(1.0) {
            return false;
        }
        let mut key = format!("{}|{:?}|", s.me, s.board);
        for h in history {
            key += &format!("{}:{}:{}:{},", h.node, h.child, h.player, h.board_n);
        }
        let mut memo = self.floor_memo.lock().unwrap_or_else(|e| e.into_inner());
        let at = match memo.iter().position(|m| m.0 == key) {
            Some(i) => i,
            None => {
                if memo.len() >= 8 {
                    memo.remove(0);
                }
                let r = self.reach(history, s.me, &s.board);
                memo.push((key, r, strengths(&s.board)));
                memo.len() - 1
            }
        };
        let (_, r, str_) = &memo[at];
        let h = [s.hole[0].min(s.hole[1]), s.hole[0].max(s.hole[1])];
        let cs = combos();
        let mut mine = -1.0;
        let (mut tot, mut below) = (0.0, 0.0);
        for k in 0..cs.len() {
            if cs[k] == h {
                mine = str_[k];
            }
        }
        for k in 0..cs.len() {
            tot += r[k];
            if str_[k] >= 0.0 && str_[k] < mine {
                below += r[k];
            }
        }
        let pct = if tot > 0.0 { below / tot } else { 0.0 };
        let mdf = pot_before / (pot_before + to_call).max(1.0);
        if pct < 1.0 - mdf {
            return false;
        }
        st[ci as usize] += st[fi as usize];
        st[fi as usize] = 0.0;
        true
    }

    fn texassolver(&mut self, s: &HUSpot, history: &[Step], ans: &mut HUAnswer) -> bool {
        let unit = 50.0; // half a big blind, the Python bot's unit (TexasSolver's accuracy is absolute)
        let nb = s.board.len();
        let mut before = vec![];
        let mut key = String::new();
        for h in history {
            if h.board_n < nb {
                before.push(*h);
                key += &format!("{}:{},", h.node, h.child);
            }
        }
        for c in &s.board {
            key += &format!("/{c}");
        }
        key += &format!("|{}|{},{}", s.me, s.hole[0], s.hole[1]);
        if !self.ts_trees.contains_key(&key) {
            let cs = combos();
            let (mut r_me, mut r_op) = (
                self.reach(&before, s.me, &s.board),
                self.reach(&before, 1 - s.me, &s.board),
            );
            let mut top_me = 0.0f64;
            for k in 0..cs.len() {
                if cs[k][0] == s.hole[0]
                    || cs[k][1] == s.hole[0]
                    || cs[k][0] == s.hole[1]
                    || cs[k][1] == s.hole[1]
                {
                    r_op[k] = 0.0;
                }
                top_me = top_me.max(r_me[k]);
            }
            let h = [s.hole[0].min(s.hole[1]), s.hole[0].max(s.hole[1])];
            for k in 0..cs.len() {
                if cs[k] == h {
                    r_me[k] = r_me[k].max(top_me * 0.02);
                }
            }
            let range = |w: &[f64]| {
                let top = w
                    .iter()
                    .copied()
                    .fold(f64::NEG_INFINITY, |a, b| if b > a { b } else { a });
                let mut out = String::new();
                if top <= 0.0 {
                    return out;
                }
                for k in 0..cs.len() {
                    if w[k] / top >= 0.001 {
                        if !out.is_empty() {
                            out.push(',');
                        }
                        out += &format!(
                            "{}{}:{:.3}",
                            card_str(cs[k][0]),
                            card_str(cs[k][1]),
                            w[k] / top
                        );
                    }
                }
                out
            };
            let (rm, ro) = (range(&r_me), range(&r_op));
            if rm.is_empty() || ro.is_empty() {
                return false;
            }
            let oop_is_me = s.me == 1; // the big blind acts first after the flop
            let sp = TexasSolverSpot {
                board: s.board.iter().map(|&c| card_str(c)).collect(),
                range_oop: if oop_is_me { rm.clone() } else { ro.clone() },
                range_ip: if oop_is_me { ro } else { rm },
                pot: ((s.pot - s.my_bet - s.their_bet) as f64 / unit).round(),
                // effective stack: the smaller of the two players' chips at the start of the street (behind + this
                // street's bet), as the Python bot's resolve(); a short opponent caps every bet
                eff: ((s.my_stack + s.my_bet).min(s.their_stack + s.their_bet) as f64 / unit)
                    .round(),
            };
            let Some(tree) = texassolver_solve(&self.ts, &sp) else {
                return false;
            };
            if self.ts_trees.len() > 32 {
                self.ts_trees.clear();
            }
            self.ts_trees.insert(key.clone(), tree);
        }
        let mut acts: Vec<(String, f64)> = vec![];
        let mut bets = [0i64; 2];
        for a in s.streets.last().map(|v| v.as_slice()).unwrap_or(&[]) {
            if a.kind == b'b' {
                acts.push((
                    "raise".into(),
                    ((a.to - bets[a.player as usize]) as f64 / unit).round(),
                ));
                bets[a.player as usize] = a.to;
            } else {
                let k = match a.kind {
                    b'f' => "fold",
                    b'c' => "call",
                    _ => "check",
                };
                acts.push((k.into(), 0.0));
                if a.kind == b'c' {
                    bets[a.player as usize] = bets[1 - a.player as usize];
                }
            }
        }
        let Some(nd) = texassolver_walk(&self.ts_trees[&key], &acts) else {
            return false;
        };
        let Some(strat) = nd.get("strategy").and_then(|v| v.get("strategy")) else {
            return false;
        };
        let (h1, h2) = (
            card_str(s.hole[0]) + &card_str(s.hole[1]),
            card_str(s.hole[1]) + &card_str(s.hole[0]),
        );
        let Some(probs) = strat
            .get(&h1)
            .or_else(|| strat.get(&h2))
            .and_then(|v| v.as_array())
        else {
            return false;
        };
        let names = nd
            .get("actions")
            .and_then(|v| v.as_array())
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        ans.options.clear();
        ans.strategy.clear();
        for j in 0..names.len().min(probs.len()) {
            let (Some(p), Some(n)) = (probs[j].as_f64(), names[j].as_str()) else {
                return false;
            };
            let head = n.split(' ').next().unwrap_or("");
            ans.strategy.push(p);
            if p <= 0.0 {
                continue;
            }
            let label = format!("texassolver {n}");
            if head == "FOLD" {
                ans.options.push(HUOption {
                    kind: b'f',
                    to: 0,
                    prob: p,
                    label,
                });
            } else if head == "CHECK" || head == "CALL" || !s.can_raise {
                ans.options.push(HUOption {
                    kind: b'k',
                    to: 0,
                    prob: p,
                    label,
                });
            } else {
                let amount = super::texassolver::stod(n.find(' ').map_or("", |i| &n[i + 1..]));
                let to = s.my_bet + amount as i64 * unit as i64;
                ans.options.push(HUOption {
                    kind: b'b',
                    to: clamp(to, s.min_to, s.max_to),
                    prob: p,
                    label,
                });
            }
        }
        if ans.options.is_empty() {
            return false;
        }
        ans.resolved = true;
        true
    }
}

/// the 1326 two-card holdings, lower card first, in deck order
pub(crate) fn combos() -> &'static [[i32; 2]] {
    static C: std::sync::OnceLock<Vec<[i32; 2]>> = std::sync::OnceLock::new();
    C.get_or_init(|| {
        let mut v = Vec::with_capacity(1326);
        for a in 0..52 {
            for b in a + 1..52 {
                v.push([a, b]);
            }
        }
        v
    })
}

fn blocked(c: [i32; 2], board: &[i32]) -> bool {
    board.contains(&c[0]) || board.contains(&c[1])
}

fn rank(h: [i32; 2], b: &[i32]) -> u32 {
    let mut cs: Vec<u8> = vec![h[0] as u8, h[1] as u8];
    cs.extend(b.iter().map(|&c| c as u8));
    evaluate(&cs)
}

// each holding's percentile on the board (0 weakest .. 1 strongest), -1 if it uses a board card; ties by deck order
fn strengths(board: &[i32]) -> Vec<f64> {
    let cs = combos();
    let mut ok: Vec<usize> = vec![];
    let mut val = vec![0u32; cs.len()];
    for k in 0..cs.len() {
        if !blocked(cs[k], board) {
            ok.push(k);
            val[k] = rank(cs[k], board);
        }
    }
    ok.sort_by(|&a, &b| val[b].cmp(&val[a])); // stable, as std::stable_sort
    let mut pct = vec![-1.0f64; cs.len()];
    let d = (ok.len().max(2) - 1) as f64;
    for (r, &k) in ok.iter().enumerate() {
        pct[k] = r as f64 / d;
    }
    pct
}

#[cfg(test)]
mod tests {
    use super::{pick_by_depth, tree_depth};

    #[test]
    fn the_short_pack_plays_at_or_below_the_switch() {
        let d = [20000, 2000];
        assert_eq!(pick_by_depth(&d, 20000, 4000), Some(0));
        assert_eq!(pick_by_depth(&d, 4001, 4000), Some(0));
        assert_eq!(pick_by_depth(&d, 4000, 4000), Some(1));
        assert_eq!(pick_by_depth(&d, 1500, 4000), Some(1));
        assert_eq!(pick_by_depth(&d, 1500, 0), Some(0)); // the switch off
        assert_eq!(pick_by_depth(&[20000], 1500, 4000), Some(0)); // no short pack
        assert_eq!(pick_by_depth(&[20000, 5000], 1500, 4000), Some(0)); // none shallow enough
        assert_eq!(pick_by_depth(&[2000, 20000, 1000], 900, 4000), Some(2));
        assert_eq!(pick_by_depth(&[], 900, 4000), None);
    }

    #[test]
    fn a_tree_states_its_depth_at_the_first_all_in() {
        let dir = std::env::temp_dir().join(format!("kestrel-depth-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tree = "id\tkind\tplayer\tstreet\tc0\tc1\toffset\tlabels\tchildren\n\
                    0\t0\t0\t0\t50\t100\t0\tfold,call,allin\t1,2,3\n\
                    1\t1\t0\t0\t50\t100\t0\t\t\n\
                    2\t2\t0\t0\t100\t100\t0\t\t\n\
                    3\t0\t1\t0\t2000\t100\t6\tfold,call\t4,5\n";
        std::fs::write(dir.join("tree.tsv"), tree).unwrap();
        let got = tree_depth(&dir);
        std::fs::write(
            dir.join("tree.tsv"),
            "id\n0\t0\t0\t0\t50\t100\t0\tfold,call\t1,2\n",
        )
        .unwrap();
        let none = tree_depth(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got, Some(2000));
        assert_eq!(none, None);
    }
}
