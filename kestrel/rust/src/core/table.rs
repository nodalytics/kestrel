//! One hand at a 9-max (or smaller) table: blinds, antes, whose turn it is, the legal moves and their sizes from a
//! menu, and the payoffs at the end. A port of `core/src/table.cpp`; chips are integers, the big blind is 100.

pub const BB: i64 = 100;
pub const SB: i64 = 50;
pub const STACK: i64 = 100 * BB;

#[derive(Clone, Debug, Default)]
pub struct Rules {
    pub ante_bb: f64,
    pub open_limp: bool,
    /// platform replays: stacks under 2bb play, and a blind that cannot be covered is all-in
    pub short_stacks: bool,
    /// dead money already paid from the stacks (antes posted by every player)
    pub extra_dead: i64,
    /// first in before the flop with at least 6 players to act behind and at least this many big blinds: no all-in
    pub early_shove_bb: f64,
    /// cash games: this share of a pot that saw a flop, at most rake_cap_bb big blinds (0: no cap)
    pub rake: f64,
    pub rake_cap_bb: f64,
}

impl Rules {
    pub fn new() -> Self {
        Rules {
            open_limp: true,
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Menu {
    pub opens: Vec<f32>,
    pub rer: Vec<Vec<f32>>,
    pub max_pre: i32,
    pub hb: Vec<f32>,
    pub hr: Vec<f32>,
    pub mb: Vec<f32>,
    pub mr: Vec<f32>,
    pub max_post: i32,
    /// the number of sizes
    pub s: usize,
    /// the number of moves: fold, call, the sizes, all-in
    pub a: usize,
}

impl Menu {
    pub fn named(name: &str) -> Result<Menu, String> {
        let bb = |v: &[f32]| v.iter().map(|x| x * BB as f32).collect::<Vec<f32>>();
        let mut m = Menu::default();
        match name {
            "lean" => {
                m.opens = bb(&[2.5]);
                m.rer = vec![vec![3.0], vec![2.3]];
                m.max_pre = 3;
                m.hb = vec![0.5, 1.0];
                m.hr = vec![1.0];
                m.mb = vec![0.66];
                m.mr = vec![];
                m.max_post = 2;
            }
            "medium" | "mtt" => {
                m.opens = if name == "mtt" {
                    bb(&[2.0, 2.5, 3.0])
                } else {
                    bb(&[2.5])
                };
                m.rer = vec![vec![3.0], vec![2.3]];
                m.max_pre = 4;
                m.hb = vec![0.33, 0.75, 1.5];
                m.hr = vec![1.0];
                m.mb = vec![0.5, 1.0];
                m.mr = vec![1.0];
                m.max_post = 3;
            }
            "wide" => {
                m.opens = bb(&[2.0, 2.5, 3.5]);
                m.rer = vec![vec![2.5, 3.5], vec![2.2, 3.0]];
                m.max_pre = 4;
                m.hb = vec![0.25, 0.5, 0.75, 1.25, 2.0];
                m.hr = vec![0.75, 1.5];
                m.mb = vec![0.33, 0.75];
                m.mr = vec![1.0];
                m.max_post = 3;
            }
            "grid16" => {
                // 16 sizes log-spaced over each range, rounded to 4 decimals as Python writes them
                let geom = |lo: f64, hi: f64| {
                    (0..16)
                        .map(|k| {
                            ((lo * (hi / lo).powf(k as f64 / 15.0) * 1e4).round() / 1e4) as f32
                        })
                        .collect::<Vec<f32>>()
                };
                m.opens = bb(&geom(2.0, 4.0));
                m.rer = vec![geom(2.0, 4.0), geom(2.0, 4.0)];
                m.max_pre = 4;
                m.hb = geom(0.2, 3.0);
                m.hr = geom(0.2, 3.0);
                m.mb = geom(0.2, 3.0);
                m.mr = geom(0.2, 3.0);
                m.max_post = 3;
            }
            _ => return Err(format!("unknown menu: {name}")),
        }
        m.finish();
        Ok(m)
    }

    pub fn finish(&mut self) {
        let mut s = [
            self.opens.len(),
            self.hb.len(),
            self.hr.len(),
            self.mb.len(),
            self.mr.len(),
        ]
        .into_iter()
        .max()
        .unwrap();
        for r in &self.rer {
            s = s.max(r.len());
        }
        self.s = s;
        self.a = s + 3;
    }
}

#[derive(Clone, Debug)]
pub struct Table {
    pub stack: Vec<i64>,
    pub avail: Vec<i64>,
    pub contrib: Vec<i64>,
    pub seated: Vec<bool>,
    pub folded: Vec<bool>,
    pub allin: Vec<bool>,
    pub acted: Vec<bool>,
    pub dead: i64,
    pub bet: i64,
    pub last_raise: i64,
    pub raises: i32,
    pub pre_raises: i32,
    /// the last seat to bet or raise, -1 for none
    pub aggressor: i32,
    pub hu: bool,
    /// every action in order: seat, street, kind (0 fold, 1 check or call, 2 bet or raise, 3 all-in) and size (chips
    /// beyond the bet before it, or owed for a fold or call, over the pot before the move); at most MAX_EVENTS
    pub ev: Vec<[f32; 4]>,
    /// the betting so far per street: full raises, calls of a bet, checks
    pub hist: [[i32; 3]; 4],
    /// the board cards (rank * 4 + suit), as many as the dealer knows
    pub board: Vec<i32>,
    p: usize,
    menu: Menu,
    rules: Rules,
    street: i32,
    to_act: i32,
    actor: i32,
    done: bool,
    showdown: bool,
}

impl Table {
    pub const MAX_EVENTS: usize = 64;

    pub fn new(stacks: &[i64], menu: &Menu, rules: &Rules) -> Result<Table, String> {
        let p = stacks.len();
        if p < 2 {
            return Err("at least two seats".into());
        }
        let seated: Vec<bool> = stacks.iter().map(|&s| s > 0).collect();
        let n = seated.iter().filter(|&&s| s).count();
        for j in 0..p {
            if seated[j] && stacks[j] < 2 * BB && !rules.short_stacks {
                return Err("every stack must be at least 2bb (0: empty)".into());
            }
        }
        if !seated[0] || !seated[1] {
            return Err("the blinds must be seated".into());
        }
        let mut contrib = vec![0i64; p];
        contrib[0] = SB.min(stacks[0]);
        contrib[1] = BB.min(stacks[1]);
        let folded: Vec<bool> = seated.iter().map(|&s| !s).collect();
        let mut dead = 0i64.max((stacks[1] - BB).min((rules.ante_bb * BB as f64).round() as i64));
        let mut avail = stacks.to_vec();
        avail[1] -= dead;
        dead += rules.extra_dead; // payoffs() then treats it as the big blind's: platform replays never settle hands
        let mut allin = vec![false; p];
        allin[0] = avail[0] <= contrib[0];
        allin[1] = avail[1] <= BB;
        let mut t = Table {
            stack: stacks.to_vec(),
            avail,
            contrib,
            seated,
            folded,
            allin,
            acted: vec![false; p],
            dead,
            bet: BB,
            last_raise: BB,
            raises: 0,
            pre_raises: 0,
            aggressor: -1,
            hu: n == 2,
            ev: Vec::new(),
            hist: [[0; 3]; 4],
            board: Vec::new(),
            p,
            menu: menu.clone(),
            rules: rules.clone(),
            street: 0,
            to_act: 1,
            actor: -1,
            done: false,
            showdown: false,
        };
        t.advance();
        Ok(t)
    }

    pub fn players(&self) -> usize {
        self.p
    }
    pub fn actor(&self) -> i32 {
        self.actor
    }
    pub fn done(&self) -> bool {
        self.done
    }
    pub fn showdown(&self) -> bool {
        self.showdown
    }
    pub fn street(&self) -> i32 {
        self.street
    }
    pub fn menu(&self) -> &Menu {
        &self.menu
    }
    pub fn set_menu(&mut self, m: &Menu) {
        self.menu = m.clone();
    }
    pub fn rules(&self) -> &Rules {
        &self.rules
    }
    pub fn set_rules(&mut self, r: &Rules) {
        self.rules = r.clone();
    }

    pub fn needs(&self) -> Vec<bool> {
        (0..self.p)
            .map(|j| {
                !self.folded[j] && !self.allin[j] && (!self.acted[j] || self.contrib[j] < self.bet)
            })
            .collect()
    }

    fn advance(&mut self) {
        for _ in 0..5 {
            if self.done {
                self.actor = -1;
                return;
            }
            let n_live = self.folded.iter().filter(|&&f| !f).count();
            let can_act = (0..self.p)
                .filter(|&j| !self.folded[j] && !self.allin[j])
                .count();
            let alone = n_live <= 1;
            self.actor = -1;
            if !alone {
                let need = self.needs();
                for k in 0..self.p {
                    let j = (self.to_act as usize + 1 + k) % self.p;
                    if need[j] {
                        self.actor = j as i32;
                        return;
                    }
                }
            }
            if n_live <= 1 || self.street == 3 || can_act <= 1 {
                self.showdown = self.showdown || n_live > 1;
                self.done = true;
                return;
            }
            self.street += 1;
            self.raises = 0;
            self.last_raise = BB;
            self.acted.iter_mut().for_each(|a| *a = false);
            self.to_act = if self.hu { 0 } else { self.p as i32 - 1 };
        }
    }

    /// the menu's raise sizes for the actor, as hand totals (NaN where the menu has no size)
    pub fn targets(&self) -> Vec<f32> {
        let m = &self.menu;
        let mut t = vec![f32::NAN; m.s];
        let i = self.actor as usize;
        let pot: i64 = self.contrib.iter().sum::<i64>() + self.dead;
        let to_call = self.bet - self.contrib[i];
        let live = self.folded.iter().filter(|&&f| !f).count();
        let multi = live > 2;
        let unopened = self.raises == 0;
        if self.street == 0 {
            let lvl = ((self.raises - 1).max(0) as usize).min(m.rer.len() - 1);
            for (k, tk) in t.iter_mut().enumerate() {
                let mut x = f32::NAN;
                if unopened {
                    if k < m.opens.len() {
                        x = m.opens[k];
                    }
                } else if k < m.rer[lvl].len() {
                    x = m.rer[lvl][k] * self.bet as f32;
                }
                *tk = x.floor();
            }
        } else {
            let fr = if multi {
                if unopened {
                    &m.mb
                } else {
                    &m.mr
                }
            } else if unopened {
                &m.hb
            } else {
                &m.hr
            };
            for (k, tk) in t.iter_mut().enumerate() {
                if k < fr.len() {
                    *tk = (self.bet as f32 + fr[k] * (pot + to_call) as f32).floor();
                }
            }
        }
        t
    }

    /// the legal moves (fold, call, each size, all-in) and the sizes' hand totals (0 where the menu has none)
    pub fn legal(&self) -> (Vec<bool>, Vec<f32>) {
        let m = &self.menu;
        let mut l = vec![false; m.a];
        if self.actor < 0 {
            return (l, vec![0.0; m.s]);
        }
        let i = self.actor as usize;
        let to_call = self.bet - self.contrib[i];
        let t = self.targets();
        let cap = if self.street == 0 {
            m.max_pre
        } else {
            m.max_post
        };
        let others = (0..self.p)
            .any(|j| j != i && !self.folded[j] && !self.allin[j] && self.avail[j] > self.bet);
        let reopened = !self.acted[i] && others;
        let stk = self.avail[i];
        let mut any_size = false;
        for k in 0..m.s {
            let ok = !t[k].is_nan()
                && (t[k] - self.bet as f32 >= self.last_raise as f32)
                && (t[k] < stk as f32)
                && (self.raises < cap)
                && reopened;
            l[2 + k] = ok;
            any_size = any_size || ok;
        }
        l[0] = to_call > 0;
        let mut call = true;
        let mut shove = stk > self.bet && reopened;
        if self.rules.early_shove_bb > 0.0
            && self.street == 0
            && self.pre_raises == 0
            && self.bet == BB
            && i >= 2
            && any_size
            && stk >= (self.rules.early_shove_bb * BB as f64).round() as i64
        {
            // players still to act: the seats after this one, then the blinds
            let behind = (0..self.p)
                .filter(|&j| self.stack[j] > 0 && !self.folded[j] && (j > i || j <= 1))
                .count();
            if behind >= 6 {
                shove = false;
            }
        }
        if !self.rules.open_limp {
            let first_in = self.street == 0 && self.pre_raises == 0 && self.bet == BB && i >= 2;
            call = call && !(first_in && (any_size || shove));
        }
        l[1] = call;
        l[m.a - 1] = shove;
        let tout = t
            .iter()
            .map(|&x| if x.is_nan() { 0.0 } else { x })
            .collect();
        (l, tout)
    }

    pub fn step(&mut self, a: usize) -> Result<(), String> {
        let (l, t) = self.legal();
        if self.actor < 0 || a >= self.menu.a || !l[a] {
            return Err("illegal action".into());
        }
        let i = self.actor as usize;
        let s = self.menu.s;
        let (fold, call, size) = (a == 0, a == 1, (2..2 + s).contains(&a));
        let stk = self.avail[i];
        let mut total = if size { t[a - 2] as i64 } else { stk };
        if call {
            total = self.bet.min(stk);
        }
        if fold {
            total = self.contrib[i];
        }
        let kind = if fold {
            0
        } else if call {
            1
        } else if size {
            2
        } else {
            3
        };
        self.commit(i, fold, call, total, kind);
        Ok(())
    }

    /// a bet or raise of any size, to this hand total (platform replays)
    pub fn step_to(&mut self, total: i64) -> Result<(), String> {
        if self.actor < 0 {
            return Err("the hand is over".into());
        }
        let i = self.actor as usize;
        let total = total.min(self.avail[i]);
        if total <= self.bet {
            return self.step(1);
        }
        let kind = if total >= self.avail[i] { 3 } else { 2 };
        self.commit(i, false, false, total, kind);
        Ok(())
    }

    fn commit(&mut self, i: usize, fold: bool, call: bool, total: i64, kind: i32) {
        let stk = self.avail[i];
        {
            let owed = self.bet > self.contrib[i]; // before the move: a call pays, a "call" of nothing is a check
            let full0 = !fold && !call && total - self.bet >= self.last_raise;
            let st = self.street as usize;
            self.hist[st][0] += full0 as i32;
            self.hist[st][1] += (call && owed) as i32;
            self.hist[st][2] += (call && !owed) as i32;
            let pot: i64 = self.dead + self.contrib.iter().sum::<i64>();
            let pot0 = pot.max(1) as f32;
            let sz = if fold || call {
                (self.bet - self.contrib[i]).max(0) as f32 / pot0
            } else {
                (total - self.bet) as f32 / pot0
            };
            let e = [i as f32, self.street as f32, kind as f32, sz];
            if self.ev.len() < Self::MAX_EVENTS {
                self.ev.push(e);
            } else {
                *self.ev.last_mut().unwrap() = e;
            }
        }
        let inc = total - self.bet;
        let full = !fold && !call && inc >= self.last_raise;
        if fold {
            self.folded[i] = true;
        }
        self.contrib[i] = total;
        if total >= stk {
            self.allin[i] = true;
        }
        if full {
            for j in 0..self.p {
                if j != i {
                    self.acted[j] = false;
                }
            }
        }
        self.acted[i] = true;
        if full {
            self.last_raise = inc;
        }
        self.raises += full as i32;
        self.pre_raises += (full && self.street == 0) as i32;
        if full || (inc > 0 && !fold && !call) {
            self.aggressor = i as i32;
        }
        self.bet = self.bet.max(total);
        self.to_act = i as i32;
        self.advance();
    }

    /// each seat's net chips from the finished hand; ranks: the showdown ranks, lower is better
    pub fn payoffs(&self, ranks: &[i32]) -> Vec<f64> {
        let p = self.p;
        let mut c: Vec<f64> = self.contrib.iter().map(|&x| x as f64).collect();
        let mut win = vec![0.0f64; p];
        let mut levels = self.contrib.clone();
        levels.sort();
        let big = i32::MAX;
        let mut prev = 0.0f64;
        for &level in &levels {
            let l = level as f64;
            let mut pot = 0.0f64;
            for &cj in &c {
                pot += cj.min(l) - cj.min(prev);
            }
            let mut best = big;
            for j in 0..p {
                if !self.folded[j] && c[j] >= l && pot > 0.0 {
                    best = best.min(ranks[j]);
                }
            }
            let mut w = vec![false; p];
            let mut nw = 0i32;
            for j in 0..p {
                if !self.folded[j] && c[j] >= l && pot > 0.0 && ranks[j] == best {
                    w[j] = true;
                    nw += 1;
                }
            }
            if nw == 0 && pot > 0.0 {
                let bl = (0..p)
                    .filter(|&j| !self.folded[j])
                    .map(|j| ranks[j])
                    .min()
                    .unwrap_or(big);
                for j in 0..p {
                    if !self.folded[j] && ranks[j] == bl {
                        w[j] = true;
                        nw += 1;
                    }
                }
            }
            for j in 0..p {
                if w[j] {
                    win[j] += pot / nw.max(1) as f64;
                }
            }
            prev = l;
        }
        if self.dead > 0 {
            let bl = (0..p)
                .filter(|&j| !self.folded[j])
                .map(|j| ranks[j])
                .min()
                .unwrap_or(big);
            let n = (0..p)
                .filter(|&j| !self.folded[j] && ranks[j] == bl)
                .count() as i32;
            for j in 0..p {
                if !self.folded[j] && ranks[j] == bl {
                    win[j] += self.dead as f64 / n.max(1) as f64;
                }
            }
            c[1] += self.dead as f64;
        }
        if self.rules.rake > 0.0 && (self.street > 0 || self.showdown) {
            // no flop, no drop
            let pot: f64 = win.iter().sum();
            let mut rake = pot * self.rules.rake;
            if self.rules.rake_cap_bb > 0.0 {
                rake = rake.min(self.rules.rake_cap_bb * BB as f64);
            }
            for w in &mut win {
                *w *= 1.0 - rake / pot.max(1.0);
            }
        }
        for j in 0..p {
            win[j] -= c[j];
        }
        win
    }
}
