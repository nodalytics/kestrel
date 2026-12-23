//! Kestrel's self-test, as tools/selftest.cpp: the 9-max network and table against research's vectors, ICM, the
//! heads-up engine against the Python bot's, platform hands replayed through the adapter, the batched forward pass,
//! search, PKO and lineup practice tournaments, and odd chip counts.
//!   kestrel_selftest --vectors DIR --model MODEL_DIR --pack PACK_DIR [--nine-max FILE] [--mined FILE]

use std::path::Path;

use serde_json::{json, Value};

use kestrel::connectors::codec_acpc::{spot, Game};
use kestrel::core::buckets::{bucket_of, buckets_init};
use kestrel::core::cfmt;
use kestrel::core::headsup::{card_str, HUBlueprint};
use kestrel::core::icm::{icm, icm_mw};
use kestrel::core::net::{features, start_equity, strength, Net, TourneyCtx};
use kestrel::core::ninemax_search::SearchConfig;
use kestrel::core::ninemax_spot::{ninemax_decide, NMAction, NMAdvice, NMPlayer, NMSpot};
use kestrel::core::play_rules::{apply_mined_rules, apply_play_rules, parse_mined_rules};
use kestrel::core::practice::{Answer, PracticeConfig, PracticeSeat, PracticeTournament};
use kestrel::core::random::{discrete, Mt32, Mt64};
use kestrel::core::table::{Menu, Table, BB};

struct Check {
    name: &'static str,
    tol: f64,
    worst: f64,
    /// the tolerance scales with the value's size above 1 (float32 against double)
    relative: bool,
    n: i64,
    bad: i64,
    first: String,
}

impl Check {
    fn new(name: &'static str, tol: f64) -> Check {
        Check {
            name,
            tol,
            worst: 0.0,
            relative: false,
            n: 0,
            bad: 0,
            first: String::new(),
        }
    }

    fn cmp(&mut self, got: f64, want: f64, at: &str) {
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
                self.first = format!("{at}: got {}, want {}", cfmt("%f", got), cfmt("%f", want));
            }
            self.bad += 1;
        }
    }

    fn eq(&mut self, got: i64, want: i64, at: &str) {
        self.cmp(got as f64, want as f64, at);
    }
}

fn f64s(v: &Value) -> Vec<f64> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|x| x.as_f64().unwrap_or(0.0))
        .collect()
}

fn i64s(v: &Value) -> Vec<i64> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|x| x.as_i64().unwrap_or(0))
        .collect()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|x| x.as_str().unwrap_or("").to_string())
        .collect()
}

fn read_json(path: &str) -> Result<Value, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))
}

/// std::next_permutation
fn next_permutation(v: &mut [usize]) -> bool {
    if v.len() < 2 {
        return false;
    }
    let mut i = v.len() - 1;
    while i > 0 && v[i - 1] >= v[i] {
        i -= 1;
    }
    if i == 0 {
        v.reverse();
        return false;
    }
    let mut j = v.len() - 1;
    while v[j] <= v[i - 1] {
        j -= 1;
    }
    v.swap(i - 1, j);
    v[i..].reverse();
    true
}

fn decide(net: &Net, sp: &NMSpot, sc: Option<&SearchConfig>) -> NMAdvice {
    ninemax_decide(net, sp, sc).unwrap_or_else(|e| NMAdvice {
        error: e,
        ..Default::default()
    })
}

fn main() {
    let code = run().unwrap_or_else(|e| {
        eprintln!("kestrel_selftest: {e}");
        1
    });
    std::process::exit(code);
}

fn run() -> Result<i32, String> {
    let args: Vec<String> = std::env::args().collect();
    let (mut vdir, mut model, mut pack, mut nine, mut mined_path) = (
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
    );
    let mut k = 1;
    while k + 1 < args.len() {
        let v = args[k + 1].clone();
        match args[k].as_str() {
            "--model" => model = v,
            "--pack" => pack = v,
            "--nine-max" => nine = v,
            "--mined" => mined_path = v,
            _ => vdir = v, // --vectors, and (as the C++) any other option
        }
        k += 2;
    }
    if vdir.is_empty() || model.is_empty() || pack.is_empty() {
        eprintln!("usage: kestrel_selftest --vectors DIR --model MODEL_DIR --pack PACK_DIR");
        return Ok(2);
    }
    let vv = read_json(&if nine.is_empty() {
        format!("{vdir}/vectors_nm17.json")
    } else {
        nine
    })?;
    let net = Net::load(&model)?;
    let info = net.info();
    // the model's mined rules, or (--mined FILE, a {"rules": [...]} file: research rule_mine.py) a test set in their
    // place, checked against vectors written with the same file (advisor_vectors.py --mined)
    let mined = if mined_path.is_empty() {
        info.mined.clone()
    } else {
        let m = read_json(&mined_path)?;
        parse_mined_rules(
            m.get("rules")
                .ok_or("[json.exception.out_of_range.403] key 'rules' not found")?,
        )?
    };
    let menu = Menu::named(&info.menu)?;

    let mut actor = Check::new("actor", 0.0);
    let mut street = Check::new("street", 0.0);
    let mut legal = Check::new("legal", 0.0);
    let mut targets = Check::new("targets", 0.0);
    let mut feat = Check::new("features", 2e-5);
    feat.relative = true;
    let mut strc = Check::new("strength", 1e-5);
    let mut logit = Check::new("logits", 2e-3);
    let mut value = Check::new("value", 2e-3);
    let mut pay = Check::new("payoffs", 1e-2);
    let mut eq0 = Check::new("start ICM", 1e-5);
    let mut done = Check::new("hand over", 0.0);
    let mut icmc = Check::new("ICM cases", 1e-5);
    let mut rules = Check::new("play rules (pro)", 5e-3);
    let hands = vv["hands"].as_array().cloned().unwrap_or_default();
    for (h, hh) in hands.iter().enumerate() {
        let w0 = format!("hand {h}");
        let stacks = i64s(&hh["stacks"]);
        let mut t = Table::new(&stacks, &menu, &info.rules)?;
        let cards: Option<Vec<i32>> = hh
            .get("cards")
            .map(|c| i64s(c).into_iter().map(|x| x as i32).collect());
        if let Some(cd) = &cards {
            // the deal: the hole cards, then the board (research board_of)
            let at = 2 * stacks.len();
            if cd.len() >= at + 5 {
                t.board = cd[at..at + 5].to_vec();
            }
        }
        let mut ctx = TourneyCtx::default();
        if !hh["pay"].is_null() {
            ctx.pay = f64s(&hh["pay"]);
            if hh.get("bounty").is_some_and(|b| !b.is_null()) {
                ctx.bounty = f64s(&hh["bounty"]);
            }
            ctx.eq0 = start_equity(&stacks.iter().map(|&x| x as f64).collect::<Vec<_>>(), &ctx)?;
            for (j, w) in f64s(&hh["eq0"]).iter().enumerate() {
                eq0.cmp(ctx.eq0[j], *w, &format!("{w0} seat {j}"));
            }
        }
        let bks: Vec<Vec<i32>> = hh["buckets"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| i64s(r).into_iter().map(|x| x as i32).collect())
            .collect();
        for (s, st) in hh["steps"].as_array().into_iter().flatten().enumerate() {
            let w = format!("{w0} step {s}");
            let want_actor = st["actor"].as_i64().unwrap_or(-1);
            actor.eq(t.actor() as i64, want_actor, &w);
            street.eq(t.street() as i64, st["street"].as_i64().unwrap_or(-1), &w);
            if t.actor() as i64 != want_actor {
                break;
            }
            let (l, tg) = t.legal();
            for (k, x) in i64s(&st["legal"]).iter().enumerate() {
                legal.eq(i64::from(l[k]), *x, &format!("{w} slot {k}"));
            }
            for (k, x) in i64s(&st["targets"]).iter().enumerate() {
                targets.eq(tg[k] as i64, *x, &format!("{w} size {k}"));
            }
            let f = features(&t, info, if ctx.pay.is_empty() { None } else { Some(&ctx) })?;
            let wf = f64s(&st["feat"]);
            for (k, x) in wf.iter().enumerate() {
                feat.cmp(f[k] as f64, *x, &format!("{w} feature {k}"));
            }
            let i = t.actor() as usize;
            let bk = [bks[i][0], bks[i][1], bks[i][2], bks[i][3]];
            let stv = st["strength"].as_f64().unwrap_or(0.0);
            strc.cmp(
                strength(info, t.street(), bk[t.street() as usize]) as f64,
                stv,
                &w,
            );
            let rf: Vec<f32> = wf.iter().map(|&x| x as f32).collect();
            let mut lg = vec![];
            let v = net.forward(&rf, &bk, t.street(), stv as f32, &mut lg, None);
            for (k, x) in f64s(&st["logits"]).iter().enumerate() {
                logit.cmp(lg[k] as f64, *x, &format!("{w} logit {k}"));
            }
            value.cmp(v as f64, st["value"].as_f64().unwrap_or(0.0), &w);
            if let (Some(_), Some(cd)) = (st.get("rules"), &cards) {
                // the pro's rule set against research's pro_rules.py
                let mut p = net.policy(&lg, &l);
                apply_play_rules(&t, i, cd[2 * i], cd[2 * i + 1], &mut p, info.pro_rules);
                apply_mined_rules(&t, i, cd[2 * i], cd[2 * i + 1], stv, &mined, &mut p);
                for (k, x) in f64s(&st["rules"]).iter().enumerate() {
                    rules.cmp(p[k] as f64, *x, &format!("{w} slot {k}"));
                }
            }
            t.step(st["action"].as_i64().unwrap_or(0) as usize)?;
        }
        done.eq(i64::from(t.done()), 1, &w0);
        done.eq(
            i64::from(t.showdown()),
            i64::from(hh["showdown"].as_bool().unwrap_or(false)),
            &format!("{w0} showdown"),
        );
        let ranks: Vec<i32> = i64s(&hh["ranks"]).into_iter().map(|x| x as i32).collect();
        let u = t.payoffs(&ranks);
        for (j, x) in f64s(&hh["payoffs"]).iter().enumerate() {
            pay.cmp(u[j], *x, &format!("{w0} seat {j}"));
        }
    }
    let mut c = 0;
    for cs in vv["icm"].as_array().into_iter().flatten() {
        let e = icm(&f64s(&cs["stacks"]), &f64s(&cs["pay"]))?;
        for (j, x) in f64s(&cs["eq"]).iter().enumerate() {
            icmc.cmp(e[j], *x, &format!("case {c}"));
        }
        c += 1;
    }
    // Malmuth-Weitzman against enumeration of every bust order (the Python check, icm_pushfold.py --selftest)
    let mut mwc = Check::new("ICM Malmuth-Weitzman", 1e-9);
    {
        let mut g = Mt32::new(5);
        let mut u = || 1.0 + 99.0 * g.canonical();
        for p_n in [3usize, 4, 5, 6] {
            let st: Vec<f64> = (0..p_n).map(|_| u()).collect();
            let mut payv: Vec<f64> = (0..p_n - 1).map(|_| u()).collect();
            payv.sort_by(|a, b| b.total_cmp(a));
            let mut order: Vec<usize> = (0..p_n).collect();
            let mut reference = vec![0.0; p_n];
            loop {
                // order[0] busts first and takes place P
                let mut pr = 1.0;
                let mut left = order.clone();
                for &j in &order {
                    let sum = left.iter().fold(0.0, |a, &i| a + 1.0 / st[i]);
                    pr *= (1.0 / st[j]) / sum;
                    let at = left.iter().position(|&x| x == j).expect("j is left");
                    left.remove(at);
                }
                for k in 0..p_n {
                    let place = p_n - 1 - k;
                    reference[order[k]] += pr * if place < payv.len() { payv[place] } else { 0.0 };
                }
                if !next_permutation(&mut order) {
                    break;
                }
            }
            let got = icm_mw(&st, &payv)?;
            for j in 0..p_n {
                mwc.cmp(got[j], reference[j], &format!("MW {p_n} players, seat {j}"));
            }
        }
    }
    let mut hturn = Check::new("hu: our turn", 0.0);
    let mut hnode = Check::new("hu: node", 0.0);
    let mut hbk = Check::new("hu: bucket", 0.0);
    let mut hn = Check::new("hu: options", 0.0);
    let mut hkind = Check::new("hu: kinds", 0.0);
    let mut hprob = Check::new("hu: probs", 1e-5);
    let mut hto = Check::new("hu: raise to", 50.0);
    let mut fagree = Check::new("hu floor: agree", 0.005);
    let g = Game::default();
    let (mut hc, mut fc, mut floored) = (0, 0, 0);
    // one heads-up file through the codec and an engine; strict: every check counts, else only whole-case agreement
    let mut run_hu =
        |file: &str, bp: &mut HUBlueprint, strict: bool, n: &mut i32| -> Result<(), String> {
            let Ok(text) = std::fs::read_to_string(file) else {
                return Ok(());
            };
            let hv: Value = serde_json::from_str(&text).map_err(|e| format!("{file}: {e}"))?;
            let (mut cases, mut bad) = (0i64, 0i64);
            for cs in hv["cases"].as_array().into_iter().flatten() {
                let action = cs["action"].as_str().unwrap_or("");
                let w = format!("case {n} '{action}'");
                *n += 1;
                let pos = cs["pos"].as_i64().unwrap_or(0) as i32;
                let sp = spot(
                    action,
                    pos,
                    &strings(&cs["hole"]),
                    &strings(&cs["board"]),
                    &g,
                )?;
                if strict {
                    hturn.eq(i64::from(sp.is_some()), 1, &w);
                }
                let Some(sp) = sp else { continue };
                if strict {
                    hto.eq(
                        sp.min_to,
                        cs["legal"]["min_to"].as_i64().unwrap_or(0),
                        &format!("{w} min_to"),
                    );
                    hto.eq(
                        sp.max_to,
                        cs["legal"]["max_to"].as_i64().unwrap_or(0),
                        &format!("{w} max_to"),
                    );
                }
                let ans = bp.decide(&sp, true, 50);
                floored += i32::from(!strict && ans.floored);
                if cs["node"].is_null() {
                    if strict {
                        hnode.eq(i64::from(ans.on_tree), 0, &w);
                    }
                    continue;
                }
                let d = cs["dist"].as_array().cloned().unwrap_or_default();
                let mut same = ans.node as i64 == cs["node"].as_i64().unwrap_or(-2)
                    && ans.options.len() == d.len();
                for k in 0..d.len() {
                    if !same {
                        break;
                    }
                    same = (ans.options[k].prob - d[k][2].as_f64().unwrap_or(0.0)).abs() <= 1e-5;
                }
                cases += 1;
                bad += i64::from(!same);
                if !strict {
                    continue;
                }
                hnode.eq(ans.node as i64, cs["node"].as_i64().unwrap_or(0), &w);
                hbk.eq(ans.bucket as i64, cs["bucket"].as_i64().unwrap_or(0), &w);
                hn.eq(ans.options.len() as i64, d.len() as i64, &w);
                for k in 0..ans.options.len().min(d.len()) {
                    let o = &ans.options[k];
                    let kind = d[k][0].as_str().unwrap_or("");
                    let want = match kind {
                        "fold" => b'f',
                        "call" => b'k',
                        _ => b'b',
                    };
                    let wk = format!("{w} option {k}");
                    hkind.eq(o.kind as i64, want as i64, &wk);
                    hprob.cmp(o.prob, d[k][2].as_f64().unwrap_or(0.0), &wk);
                    if o.kind == b'b' && !d[k][1].is_null() {
                        hto.eq(o.to, d[k][1].as_i64().unwrap_or(0), &wk);
                    }
                }
            }
            // the floor ranks tied hands by deck order where Python's sort is arbitrary, so a few cases may differ
            if !strict && cases > 0 {
                fagree.cmp(bad as f64 / cases as f64, 0.0, "share of cases that differ");
            }
            Ok(())
        };
    let mut plain = HUBlueprint::new(Path::new(&pack), 0.05, 0.0, None)?;
    run_hu(
        &format!("{vdir}/vectors_headsup.json"),
        &mut plain,
        true,
        &mut hc,
    )?;
    let mut with_floor = HUBlueprint::new(Path::new(&pack), 0.05, 0.9, None)?;
    run_hu(
        &format!("{vdir}/vectors_headsup_floor.json"),
        &mut with_floor,
        false,
        &mut fc,
    )?;

    // the platform adapter: self-played hands at 2-9 players, re-described as a platform would (its own seat order,
    // button, chips at 40 a big blind, the prizes left) must give the network's own decision at every step
    buckets_init(Path::new(&pack))?;
    let mut rturn = Check::new("9max replay: ok", 0.0);
    let mut rprob = Check::new("9max replay: probs", 1e-5);
    let mut rto = Check::new("9max replay: to", 1e-6);
    let mut rng = Mt64::new(7);
    let mut rdec = 0;
    // the batched forward pass must equal the single one, and search must give one legal move with values
    let mut bfwd = Check::new("9max batch: logits", 1e-4);
    let mut bval = Check::new("9max batch: value", 1e-4);
    let mut srch = Check::new("9max search: ok", 0.0);
    let (mut b_f, mut b_s, mut b_lg, mut b_v): (Vec<f32>, Vec<f32>, Vec<f32>, Vec<f32>) =
        (vec![], vec![], vec![], vec![]);
    let (mut b_k, mut b_st): (Vec<[i32; 4]>, Vec<i32>) = (vec![], vec![]);
    let (mut searched, mut fallen) = (0, 0);
    let cb = 40.0; // platform chips per big blind
    let a_n = menu.a;
    let bbf = BB as f64;
    for hand in 0..300 {
        let n = 2 + hand % 8;
        let mut who = [-1i32; 9]; // Kestrel seat -> platform seat; the platform's button is seat b
        let b = (rng.next_u64() % n as u64) as i32;
        if n == 2 {
            who[0] = b;
            who[1] = (b + 1) % n;
        } else {
            who[0] = (b + 1) % n;
            who[1] = (b + 2) % n;
            for k in 0..n - 2 {
                who[(9 - (n - 2) + k) as usize] = (b + 3 + k) % n;
            }
        }
        let mut stacks = vec![0i64; 9];
        let mut sp = NMSpot {
            players: vec![NMPlayer::default(); n as usize],
            ..Default::default()
        };
        for s in 0..9 {
            if who[s] >= 0 {
                stacks[s] = BB * (2 + (rng.next_u64() % 60) as i64);
                sp.players[who[s] as usize] = NMPlayer {
                    id: format!("p{}", who[s]),
                    stack: stacks[s] as f64 / bbf * cb,
                    bounty: 0.0,
                };
            }
        }
        sp.button = format!("p{b}");
        sp.sb = cb / 2.0;
        sp.bb = cb;
        sp.ante = info.rules.ante_bb * cb;
        let prizes = [0.30, 0.20, 0.145, 0.105, 0.08, 0.065, 0.05, 0.035, 0.02];
        let mut ctx = TourneyCtx {
            pay: vec![0.0; 9],
            ..Default::default()
        };
        for k in 0..n as usize {
            ctx.pay[k] = prizes[k];
            sp.payouts.push(prizes[k]);
        }
        ctx.eq0 = icm(
            &stacks.iter().map(|&x| x as f64).collect::<Vec<_>>(),
            &ctx.pay,
        )?;
        let mut deck: Vec<i32> = (0..52).collect();
        rng.shuffle(&mut deck);
        let mut bk = [[0i32; 4]; 9];
        let mut hole = [[0i32; 2]; 9];
        let d = 10 * 2;
        for s in 0..9 {
            if who[s] < 0 {
                continue;
            }
            hole[s] = [deck[2 * s], deck[2 * s + 1]];
            let cs = [
                hole[s][0],
                hole[s][1],
                deck[d],
                deck[d + 1],
                deck[d + 2],
                deck[d + 3],
                deck[d + 4],
            ];
            bk[s] = [
                bucket_of(&cs[..2]),
                bucket_of(&cs[..5]),
                bucket_of(&cs[..6]),
                bucket_of(&cs),
            ];
        }
        // ninemax_decide applies the early-shove rule to its own moves; so does this reference
        let mut adapter = info.rules.clone();
        adapter.early_shove_bb = 15.0;
        let mut t = Table::new(&stacks, &menu, &adapter)?;
        t.board = deck[d..d + 5].to_vec(); // the reference sees the board, as the platform does
        let nb = [0usize, 3, 4, 5];
        let mut base = vec![0i64; 9];
        let mut cur = 0;
        while !t.done() {
            let (i, st) = (t.actor() as usize, t.street());
            if st != cur {
                base = t.contrib.clone();
                cur = st;
            }
            let (l, tg) = t.legal();
            let f = features(&t, info, Some(&ctx))?;
            let sv = strength(info, st, bk[i][st as usize]);
            let mut lg = vec![];
            let v = net.forward(&f, &bk[i], st, sv, &mut lg, None);
            let mut p = net.policy(&lg, &l);
            b_f.extend_from_slice(&f);
            b_k.push(bk[i]);
            b_st.push(st);
            b_s.push(sv);
            b_lg.extend_from_slice(&lg);
            b_v.push(v);
            sp.me = format!("p{}", who[i]);
            sp.hole = [card_str(hole[i][0]), card_str(hole[i][1])];
            sp.board = (0..nb[st as usize])
                .map(|k| card_str(deck[d + k]))
                .collect();
            let w = format!("hand {hand} decision {rdec}");
            rdec += 1;
            if info.feat_tourney {
                // as ninemax_decide does (with the model's own mined rules, as it reads them)
                apply_play_rules(&t, i, hole[i][0], hole[i][1], &mut p, info.pro_rules);
                apply_mined_rules(
                    &t,
                    i,
                    hole[i][0],
                    hole[i][1],
                    sv as f64,
                    &info.mined,
                    &mut p,
                );
            }
            let adv = decide(&net, &sp, None);
            rturn.eq(
                i64::from(adv.error.is_empty() && adv.translated == 0),
                1,
                &format!("{w} {}", adv.error),
            );
            let mut got = vec![0.0f64; a_n];
            for o in &adv.options {
                got[o.slot] = o.prob;
                if o.slot >= 2 {
                    let total = if o.slot == a_n - 1 {
                        t.avail[i]
                    } else {
                        tg[o.slot - 2] as i64
                    };
                    rto.cmp(o.to, (total - base[i]) as f64 / bbf * cb, &w);
                }
            }
            for a in 0..a_n {
                rprob.cmp(
                    got[a],
                    if l[a] { p[a] as f64 } else { 0.0 },
                    &format!("{w} slot {a}"),
                );
            }
            if rdec % 40 == 0 {
                let sc = SearchConfig {
                    samples: 64,
                    robust: (rdec / 40) % 2 == 1,
                    ..Default::default()
                };
                let sa = decide(&net, &sp, Some(&sc));
                let mut ones = 0;
                let mut fine = sa.error.is_empty();
                for o in &sa.options {
                    ones += i32::from(o.prob == 1.0);
                    fine = fine && (!sa.searched || o.q.is_finite());
                    if sa.ess_fallback {
                        fine = fine
                            && (o.prob - if l[o.slot] { p[o.slot] as f64 } else { 0.0 }).abs()
                                < 1e-5;
                    }
                }
                // search plays one move, unless it fell back or a mined rule rewrote it after (a mix rule leaves two)
                fine = fine
                    && (!sa.searched
                        || ((ones == 1 || sa.ess_fallback || sa.mined_rules > 0)
                            && sa.ess >= 1.0
                            && sa.ess <= 64.0001));
                fine = fine && (!sa.searched || sa.ess_fallback == (sa.ess < sc.min_ess * 64.0));
                fallen += i32::from(sa.ess_fallback);
                srch.eq(i64::from(fine), 1, &format!("{w} {}", sa.error));
                searched += i32::from(sa.searched);
            }
            let act = discrete(&p, &mut rng);
            let to_call = t.bet - t.contrib[i];
            let mut na = NMAction {
                player: sp.me.clone(),
                street: st,
                kind: String::new(),
                to: 0.0,
                add: -1.0,
                left: -1.0,
            };
            if act == 0 {
                na.kind = "fold".into();
            } else if act == 1 {
                na.kind = if to_call != 0 { "call" } else { "check" }.into();
            } else if act == a_n - 1 {
                na.kind = "allin".into();
                na.to = (t.avail[i] - base[i]) as f64 / bbf * cb;
            } else {
                na.kind = "raise".into();
                na.to = (tg[act - 2] as i64 - base[i]) as f64 / bbf * cb;
            }
            sp.actions.push(na);
            t.step(act)?;
        }
    }

    {
        let rows = b_v.len();
        let (mut lg, mut v) = (vec![], vec![]);
        net.forward_batch(&b_f, &b_k, &b_st, &b_s, &mut lg, Some(&mut v));
        for i in 0..rows {
            for a in 0..a_n {
                bfwd.cmp(
                    lg[i * a_n + a] as f64,
                    b_lg[i * a_n + a] as f64,
                    &format!("row {i}"),
                );
            }
            bval.cmp(v[i] as f64, b_v[i] as f64, &format!("row {i}"));
        }
        srch.eq(
            i64::from(searched > 5),
            1,
            &format!("searched decisions: {searched}"),
        );
        println!(
            "9max search: {searched} searched, {fallen} below the ESS floor (the network's policy)"
        );
    }
    // a PKO model: whole practice tournaments with bounties, settled by the knockout rule; every bust's bounty must
    // land somewhere, so the places' prizes and the bounty cash collected add up to the prize pool exactly
    let mut pko = Check::new("practice PKO: money", 1e-9);
    if info.feat_bounty > 0.0 {
        for seed in [1u64, 2, 3] {
            let pc = PracticeConfig {
                seed,
                bounty: 0.5,
                ..Default::default()
            };
            let mut pt = PracticeTournament::new(&net, &pc, "selftest")?;
            while !pt.over() && pt.hands() < 2000 {
                pt.play_hand(&mut |_| {}, None)?;
            }
            let total = pt
                .standings()
                .as_array()
                .into_iter()
                .flatten()
                .fold(0.0, |a, r| a + r["prize"].as_f64().unwrap_or(0.0));
            pko.cmp(
                if pt.over() { total } else { -1.0 },
                1.0,
                &format!("tournament {seed}, {} hands", pt.hands()),
            );
        }
    }
    // a lineup of models (one network under three names) and a user seat: every seat keeps its model, the user's seat
    // is asked for each of its moves and only for them, and the prizes add up to the pool
    let mut lineup = Check::new("practice lineup", 1e-9);
    if info.feat_tourney && info.feat_bounty == 0.0 {
        for seed in [1u64, 2] {
            let pc = PracticeConfig {
                seed,
                players: 7,
                ..Default::default()
            };
            fn seat<'a>(m: &str, n: Option<&'a Net>) -> PracticeSeat<'a> {
                PracticeSeat {
                    model: m.to_string(),
                    net: n,
                }
            }
            let l = [
                seat("a", Some(&net)),
                seat("b", Some(&net)),
                seat("you", None),
                seat("c", Some(&net)),
            ];
            let mut pt = PracticeTournament::lineup(&l, &pc)?;
            let (mut asked, mut wrong) = (0, 0);
            while !pt.over() && pt.hands() < 2000 {
                let mut slot_of = |q: &Value| -> i32 {
                    asked += 1;
                    let mut mine = false;
                    for st in q["seats"].as_array().into_iter().flatten() {
                        if st["seat"] == q["actor"] {
                            mine = st["you"].as_bool().unwrap_or(false);
                        }
                    }
                    wrong += i32::from(!mine);
                    q["choices"][0]["slot"].as_i64().unwrap_or(0) as i32 // the user always takes the first choice
                };
                let mut ask = |q: &Value| match slot_of(q) {
                    x if x < 0 => Answer::Stop,
                    x => Answer::Slot(x as usize),
                };
                pt.play_hand(&mut |_| {}, Some(&mut ask))?;
            }
            let want = ["a", "b", "You", "c", "a", "b", "a"]; // cycled past the user: the first model
            let (mut total, mut bad_model) = (0.0, 0);
            for (k, r) in pt.standings().as_array().into_iter().flatten().enumerate() {
                total += r["prize"].as_f64().unwrap_or(0.0);
                bad_model += i64::from(r["model"] != json!(want.get(k).copied().unwrap_or("")));
            }
            let pool = (0..pc.players as usize).fold(0.0, |a, j| a + pc.payouts[j]); // seven players: the top seven
            lineup.cmp(
                if pt.over() { total } else { -1.0 },
                pool,
                &format!("tournament {seed}"),
            );
            lineup.eq(
                i64::from(asked > 0 && wrong == 0),
                1,
                &format!("the user was asked {asked} times, {wrong} not for their own seat"),
            );
            lineup.eq(bad_model, 0, "seats with the wrong model");
        }
    }
    // odd chips (2026-12-02): a big blind of 340 platform chips is 0.29 of Kestrel's; a player with 341 who called 340
    // has a chip left and acts again on the flop, and a raise to 341 not marked all-in is still all in
    let mut odd = Check::new("odd chips", 0.0);
    {
        let spot_of = |me: &str, acts: &Value, board: Value| {
            let players: Vec<Value> = [
                ("net20", 341),
                ("net23", 3785),
                ("net32", 746),
                ("kestrel", 2759),
                ("net4", 5566),
                ("net13", 7796),
                ("net30", 6007),
            ]
            .iter()
            .map(|(id, st)| json!({"id": id, "stack": st}))
            .collect();
            NMSpot::from_json(
                &json!({"game": "ninemax", "players": players, "button": "net30", "me": me, "sb": 170,
                "bb": 340, "ante": 340, "hole": ["8s", "Ks"], "board": board, "actions": acts,
                "payouts": [0.4, 0.3, 0.2, 0.1]}),
            )
        };
        let mut folds: Vec<Value> = ["net32", "kestrel", "net4", "net13", "net30"]
            .iter()
            .map(|p| json!({"player": p, "street": 0, "kind": "fold", "to": 0}))
            .collect();
        let mut called = folds.clone();
        called.push(json!({"player": "net20", "street": 0, "kind": "call", "to": 340}));
        called.push(json!({"player": "net23", "street": 0, "kind": "check", "to": 340}));
        let a1 = decide(
            &net,
            &spot_of("net20", &json!(called), json!(["Jc", "Qc", "Jd"]))?,
            None,
        );
        odd.eq(
            i64::from(a1.error.is_empty() && !a1.options.is_empty()),
            1,
            &format!("a chip left after calling: {}", a1.error),
        );
        folds.push(json!({"player": "net20", "street": 0, "kind": "raise", "to": 341}));
        let a2 = decide(&net, &spot_of("net23", &json!(folds), json!([]))?, None);
        let raises = a2
            .options
            .iter()
            .any(|o| o.action == "raise" || o.action == "allin");
        odd.eq(
            i64::from(a2.error.is_empty() && !a2.options.is_empty() && !raises),
            1,
            &format!("a raise to the whole stack is all in: {}", a2.error),
        );
    }
    let mut ok = true;
    println!(
        "kestrel self-test: {} 9-max hands, {c} ICM cases, {hc} heads-up decisions, {fc} with the defence floor \
         ({floored} floored), {rdec} replayed platform decisions",
        hands.len()
    );
    for k in [
        &actor, &street, &legal, &targets, &feat, &strc, &logit, &value, &done, &pay, &eq0, &icmc,
        &rules, &hturn, &hnode, &hbk, &hn, &hkind, &hprob, &hto, &fagree, &rturn, &rprob, &rto,
        &mwc, &bfwd, &bval, &srch, &pko, &lineup, &odd,
    ] {
        println!(
            "  {:<6} {:<10} {:>6} checks, worst error {} (tolerance {})",
            if k.bad > 0 { "FAIL" } else { "ok" },
            k.name,
            k.n,
            cfmt("%.2e", k.worst),
            cfmt("%.0e", k.tol)
        );
        if k.bad > 0 {
            println!("         {} bad; first: {}", k.bad, k.first);
            ok = false;
        }
    }
    println!("{}", if ok { "PASS" } else { "FAIL" });
    Ok(if ok { 0 } else { 1 })
}
