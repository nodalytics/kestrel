//! The 9-max part of the C++ self-test (`kestrel_selftest`), in Rust: research's vectors replayed through the table,
//! the network's inputs and forward pass, ICM and the play rules, each against the same tolerances. With --dump it
//! writes every value it computes (for `compare_core_dumps.py` against the C++ `kestrel_core_dump`), with --bench N
//! it times the forward pass over the vectors' spots, N passes.
//!   core_check --vectors vectors_nm51.json --model DIR [--mined FILE] [--dump OUT.json] [--bench N]

use std::time::Instant;

use kestrel::core::icm::{icm, icm_mw};
use kestrel::core::net::{features, start_equity, strength, Net, TourneyCtx};
use kestrel::core::play_rules::{apply_mined_rules, apply_play_rules, parse_mined_rules};
use kestrel::core::table::{Menu, Table};
use serde_json::{json, Value};

struct Check {
    name: &'static str,
    tol: f64,
    relative: bool,
    worst: f64,
    n: u64,
    bad: u64,
    first: String,
}

impl Check {
    fn new(name: &'static str, tol: f64) -> Self {
        Check {
            name,
            tol,
            relative: false,
            worst: 0.0,
            n: 0,
            bad: 0,
            first: String::new(),
        }
    }
    fn cmp(&mut self, got: f64, want: f64, at: &dyn Fn() -> String) {
        let e = (got - want).abs()
            / if self.relative {
                want.abs().max(1.0)
            } else {
                1.0
            };
        self.worst = self.worst.max(e);
        self.n += 1;
        if e.is_nan() || e > self.tol {
            if self.bad == 0 {
                self.first = format!("{}: got {got}, want {want}", at());
            }
            self.bad += 1;
        }
    }
}

#[derive(Default)]
struct Dump {
    actor: Vec<f64>,
    legal: Vec<f64>,
    targets: Vec<f64>,
    feat: Vec<f64>,
    strength: Vec<f64>,
    logits: Vec<f64>,
    value: Vec<f64>,
    rules: Vec<f64>,
    eq0: Vec<f64>,
    payoffs: Vec<f64>,
    icm: Vec<f64>,
}

fn arg(args: &[String], k: &str) -> Option<String> {
    args.iter()
        .position(|a| a == k)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn ints(v: &Value) -> Vec<i64> {
    v.as_array()
        .map(|a| a.iter().map(|x| x.as_i64().unwrap_or(0)).collect())
        .unwrap_or_default()
}
fn floats(v: &Value) -> Vec<f64> {
    v.as_array()
        .map(|a| a.iter().map(|x| x.as_f64().unwrap_or(0.0)).collect())
        .unwrap_or_default()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (Some(vfile), Some(model)) = (arg(&args, "--vectors"), arg(&args, "--model")) else {
        eprintln!(
            "usage: core_check --vectors FILE --model DIR [--mined FILE] [--dump OUT] [--bench N]"
        );
        std::process::exit(2);
    };
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(&vfile).expect("the vectors file"))
            .expect("JSON");
    let net = Net::load(&model).unwrap_or_else(|e| {
        eprintln!("core_check: {e}");
        std::process::exit(2)
    });
    let info = net.info().clone();
    let mined = match arg(&args, "--mined") {
        Some(f) => {
            let j: Value =
                serde_json::from_str(&std::fs::read_to_string(f).expect("the mined rules file"))
                    .expect("JSON");
            parse_mined_rules(&j["rules"]).expect("mined rules")
        }
        None => info.mined.clone(),
    };
    let menu = Menu::named(&info.menu).expect("menu");

    let (mut actor, mut street, mut legal, mut targets) = (
        Check::new("actor", 0.0),
        Check::new("street", 0.0),
        Check::new("legal", 0.0),
        Check::new("targets", 0.0),
    );
    let mut feat = Check::new("features", 2e-5);
    feat.relative = true;
    let (mut strc, mut logit, mut value, mut pay) = (
        Check::new("strength", 1e-5),
        Check::new("logits", 2e-3),
        Check::new("value", 2e-3),
        Check::new("payoffs", 1e-2),
    );
    let (mut eq0c, mut done, mut icmc, mut rules) = (
        Check::new("start ICM", 1e-5),
        Check::new("hand over", 0.0),
        Check::new("ICM cases", 1e-5),
        Check::new("play rules (pro)", 5e-3),
    );
    let mut d = Dump::default();
    // the forward pass's inputs, kept for --bench
    let mut spots: Vec<(Vec<f32>, [i32; 4], i32, f32)> = Vec::new();

    let hands = v["hands"].as_array().expect("hands");
    for (h, hd) in hands.iter().enumerate() {
        let stacks = ints(&hd["stacks"]);
        let mut t = Table::new(&stacks, &menu, &info.rules).expect("table");
        let cards: Option<Vec<i32>> = hd
            .get("cards")
            .map(|c| ints(c).iter().map(|&x| x as i32).collect());
        if let Some(cd) = &cards {
            let at = 2 * stacks.len();
            if cd.len() >= at + 5 {
                t.board = cd[at..at + 5].to_vec();
            }
        }
        let mut ctx = TourneyCtx::default();
        let has_ctx = !hd["pay"].is_null();
        if has_ctx {
            ctx.pay = floats(&hd["pay"]);
            if hd.get("bounty").is_some_and(|b| !b.is_null()) {
                ctx.bounty = floats(&hd["bounty"]);
            }
            let sf: Vec<f64> = stacks.iter().map(|&x| x as f64).collect();
            ctx.eq0 = start_equity(&sf, &ctx).expect("start equity");
            for (j, w) in floats(&hd["eq0"]).iter().enumerate() {
                eq0c.cmp(ctx.eq0[j], *w, &|| format!("hand {h} seat {j}"));
                d.eq0.push(ctx.eq0[j]);
            }
        }
        let bks: Vec<Vec<i64>> = hd["buckets"]
            .as_array()
            .expect("buckets")
            .iter()
            .map(ints)
            .collect();
        for (s, st) in hd["steps"].as_array().expect("steps").iter().enumerate() {
            let w = || format!("hand {h} step {s}");
            let want_actor = st["actor"].as_i64().unwrap() as i32;
            actor.cmp(t.actor() as f64, want_actor as f64, &w);
            street.cmp(t.street() as f64, st["street"].as_f64().unwrap(), &w);
            d.actor.push(t.actor() as f64);
            if t.actor() != want_actor {
                break;
            }
            let (l, tg) = t.legal();
            for (k, x) in ints(&st["legal"]).iter().enumerate() {
                legal.cmp(l[k] as i32 as f64, *x as f64, &|| {
                    format!("{} slot {k}", w())
                });
            }
            for (k, x) in ints(&st["targets"]).iter().enumerate() {
                targets.cmp(tg[k] as i64 as f64, *x as f64, &|| {
                    format!("{} size {k}", w())
                });
            }
            d.legal.extend(l.iter().map(|&x| x as i32 as f64));
            d.targets.extend(tg.iter().map(|&x| x as f64));
            let f = features(&t, &info, if has_ctx { Some(&ctx) } else { None }).expect("features");
            let wf = floats(&st["feat"]);
            for (k, x) in wf.iter().enumerate() {
                feat.cmp(f[k] as f64, *x, &|| format!("{} feature {k}", w()));
            }
            d.feat.extend(f.iter().map(|&x| x as f64));
            let i = t.actor() as usize;
            let bk = [
                bks[i][0] as i32,
                bks[i][1] as i32,
                bks[i][2] as i32,
                bks[i][3] as i32,
            ];
            let sv = strength(&info, t.street(), bk[t.street() as usize]);
            let want_st = st["strength"].as_f64().unwrap();
            strc.cmp(sv as f64, want_st, &w);
            d.strength.push(sv as f64);
            // the forward pass on research's own inputs, as the C++ self-test does: it checks the network alone
            let rf: Vec<f32> = wf.iter().map(|&x| x as f32).collect();
            let mut lg = Vec::new();
            let val = net.forward(&rf, &bk, t.street(), want_st as f32, &mut lg, None);
            for (k, x) in floats(&st["logits"]).iter().enumerate() {
                logit.cmp(lg[k] as f64, *x, &|| format!("{} logit {k}", w()));
            }
            value.cmp(val as f64, st["value"].as_f64().unwrap(), &w);
            d.logits.extend(lg.iter().map(|&x| x as f64));
            d.value.push(val as f64);
            spots.push((rf, bk, t.street(), want_st as f32));
            if let (Some(want), Some(cd)) = (st.get("rules"), &cards) {
                // the pro's rule set and mined rules against research's pro_rules.py and mined_rules.py
                let mut p = net.policy(&lg, &l);
                apply_play_rules(&t, i, cd[2 * i], cd[2 * i + 1], &mut p, info.pro_rules);
                apply_mined_rules(&t, i, cd[2 * i], cd[2 * i + 1], want_st, &mined, &mut p);
                for (k, x) in floats(want).iter().enumerate() {
                    rules.cmp(p[k] as f64, *x, &|| format!("{} slot {k}", w()));
                }
                d.rules.extend(p.iter().map(|&x| x as f64));
            }
            t.step(st["action"].as_u64().unwrap() as usize)
                .expect("step");
        }
        done.cmp(t.done() as i32 as f64, 1.0, &|| format!("hand {h}"));
        done.cmp(
            t.showdown() as i32 as f64,
            hd["showdown"].as_bool().unwrap() as i32 as f64,
            &|| format!("hand {h} showdown"),
        );
        let ranks: Vec<i32> = ints(&hd["ranks"]).iter().map(|&x| x as i32).collect();
        let u = t.payoffs(&ranks);
        for (j, x) in floats(&hd["payoffs"]).iter().enumerate() {
            pay.cmp(u[j], *x, &|| format!("hand {h} seat {j}"));
        }
        d.payoffs.extend(u);
    }
    let mut ncases = 0;
    for (c, cs) in v["icm"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or(&[])
        .iter()
        .enumerate()
    {
        let e = icm(&floats(&cs["stacks"]), &floats(&cs["pay"])).expect("icm");
        for (j, x) in floats(&cs["eq"]).iter().enumerate() {
            icmc.cmp(e[j], *x, &|| format!("case {c}"));
        }
        d.icm.extend(e);
        ncases += 1;
    }
    // Malmuth-Weitzman against enumeration of every bust order
    let mut mwc = Check::new("ICM Malmuth-Weitzman", 1e-9);
    let mut seed = 5u64;
    let mut uni = || {
        seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        1.0 + 99.0 * ((z ^ (z >> 31)) >> 11) as f64 / 9_007_199_254_740_992.0
    };
    for p in 3..=6usize {
        let st: Vec<f64> = (0..p).map(|_| uni()).collect();
        let mut payv: Vec<f64> = (0..p - 1).map(|_| uni()).collect();
        payv.sort_by(|a, b| b.partial_cmp(a).unwrap());
        let mut reference = vec![0.0; p];
        let mut order: Vec<usize> = (0..p).collect();
        loop {
            // order[0] busts first and takes place p
            let mut pr = 1.0;
            let mut left = order.clone();
            for &j in &order {
                let sum: f64 = left.iter().map(|&i| 1.0 / st[i]).sum();
                pr *= (1.0 / st[j]) / sum;
                left.retain(|&x| x != j);
            }
            for k in 0..p {
                let place = p - 1 - k;
                reference[order[k]] += pr * if place < payv.len() { payv[place] } else { 0.0 };
            }
            if !next_permutation(&mut order) {
                break;
            }
        }
        let got = icm_mw(&st, &payv).expect("icm_mw");
        for j in 0..p {
            mwc.cmp(got[j], reference[j], &|| {
                format!("MW {p} players, seat {j}")
            });
        }
    }

    println!(
        "kestrel core (Rust): {} 9-max hands, {ncases} ICM cases ({vfile})",
        hands.len()
    );
    let mut ok = true;
    for k in [
        &actor, &street, &legal, &targets, &feat, &strc, &logit, &value, &done, &pay, &eq0c, &icmc,
        &rules, &mwc,
    ] {
        println!(
            "  {:<6} {:<20} {:>7} checks, worst error {:.2e} (tolerance {:.0e})",
            if k.bad > 0 { "FAIL" } else { "ok" },
            k.name,
            k.n,
            k.worst,
            k.tol
        );
        if k.bad > 0 {
            println!("         {} bad; first: {}", k.bad, k.first);
            ok = false;
        }
    }
    if let Some(out) = arg(&args, "--dump") {
        let j = json!({"actor": d.actor, "legal": d.legal, "targets": d.targets, "feat": d.feat, "strength": d.strength,
                       "logits": d.logits, "value": d.value, "rules": d.rules, "eq0": d.eq0, "payoffs": d.payoffs, "icm": d.icm});
        std::fs::write(&out, j.to_string()).expect("the dump file");
    }
    if let Some(n) = arg(&args, "--bench").and_then(|x| x.parse::<usize>().ok()) {
        let mut lg = Vec::new();
        let mut sink = 0.0f32;
        let t0 = Instant::now();
        for _ in 0..n {
            for (f, bk, s, st) in &spots {
                sink += net.forward(f, bk, *s, *st, &mut lg, None) + lg[0];
            }
        }
        let us = t0.elapsed().as_secs_f64() * 1e6 / (n * spots.len()) as f64;
        println!(
            "bench: forward {us:.2} us a spot ({} spots x {n}; checksum {sink:.3})",
            spots.len()
        );
    }
    println!("{}", if ok { "PASS" } else { "FAIL" });
    std::process::exit(if ok { 0 } else { 1 });
}

fn next_permutation(v: &mut [usize]) -> bool {
    let n = v.len();
    if n < 2 {
        return false;
    }
    let mut i = n - 1;
    while i > 0 && v[i - 1] >= v[i] {
        i -= 1;
    }
    if i == 0 {
        v.reverse();
        return false;
    }
    let mut j = n - 1;
    while v[j] <= v[i - 1] {
        j -= 1;
    }
    v.swap(i - 1, j);
    v[i..].reverse();
    true
}
