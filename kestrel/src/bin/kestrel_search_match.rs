//! Kestrel's 9-max search against the network alone, paired, as tools/search_match.cpp: every deal is played twice
//! on the same cards, the hero (one seat, rotating) once with the network's own policy and once with search, the
//! other seats the network (optionally tilted towards folding, calling or raising). A research check, not shipped.
//!   kestrel_search_match --model DIR --pack DIR [--deals 2000] [--samples 1024] [--robust] [--opp-bias net|fold|call|raise]
//!                        [--depths 10,25] [--short 0.5] [--seed 1] [--no-crn] [--min-ess 0.02] [--oversample 1]
//!                        [--per-deal FILE] [--decisions FILE]
//! --decisions writes one JSON line per searched decision (the network's value and policy, the search's values and
//! policy), the data for deciding when search is worth its time (docs/todo.md, item 3).

use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use rayon::prelude::*;
use serde_json::json;

use kestrel::cards::eval::evaluate_7cards;
use kestrel::core::buckets::{bucket_of, buckets_init};
use kestrel::core::cfmt;
use kestrel::core::icm::{end_stacks, icm};
use kestrel::core::net::{features, start_equity, strength, Net, TourneyCtx};
use kestrel::core::ninemax_search::{ninemax_search, OppDecision, SearchConfig};
use kestrel::core::random::{Mt64, Normal};
use kestrel::core::table::{Menu, Table, BB};

struct GameSetup {
    stacks: Vec<i64>,
    ctx: TourneyCtx,
}

/// icm.scenarios for one table
fn scenario(
    rng: &mut Mt64,
    p_n: usize,
    lo: f64,
    hi: f64,
    short_share: f64,
) -> Result<GameSetup, String> {
    let mut nz = Normal::default();
    let r = rng.canonical();
    let spread = 0.7;
    let kind = if r < 0.4 {
        0
    } else if r < 0.8 {
        1
    } else {
        2
    };
    let avg = lo * (hi / lo).powf(rng.canonical());
    let mut stacks = vec![0i64; p_n];
    for s in stacks.iter_mut() {
        let x = avg * (spread * nz.sample(rng) - spread * spread / 2.0).exp() * BB as f64;
        *s = (2 * BB).max(x.round() as i64);
    }
    let alpha = 0.6 + 0.8 * rng.canonical();
    let busts = 1 + (rng.next_u64() % 3) as usize;
    let m = 0.3 + 0.7 * rng.canonical();
    let pf = p_n as f64;
    let mut pay: Vec<f64> = (0..p_n)
        .map(|k| {
            let place = k as f64 + 1.0;
            let fin = place.powf(-alpha);
            match kind {
                0 => fin,
                1 if place > (p_n - busts) as f64 => 0.0,
                1 => fin,
                _ => 1.0 + m * (pf - place) / pf,
            }
        })
        .collect();
    if short_share > 0.0 && kind == 0 && rng.canonical() < short_share {
        let n = 2 + (rng.next_u64() % (p_n as u64 - 2)) as usize;
        for s in stacks.iter_mut().take(p_n - (n - 2)).skip(2) {
            *s = 0;
        }
        for x in pay.iter_mut().skip(n) {
            *x = 0.0;
        }
    }
    let z: f64 = pay.iter().fold(0.0, |a, x| a + x);
    for x in pay.iter_mut() {
        *x /= z;
    }
    let mut ctx = TourneyCtx {
        pay,
        ..Default::default()
    };
    ctx.eq0 = start_equity(&stacks.iter().map(|&x| x as f64).collect::<Vec<_>>(), &ctx)?;
    Ok(GameSetup { stacks, ctx })
}

fn tilt(p: &mut [f32], kind: i32, factor: f64) {
    if kind == 0 {
        return;
    }
    let mut z = 0.0f64;
    for (a, x) in p.iter_mut().enumerate() {
        if (kind == 1 && a == 0) || (kind == 2 && a == 1) || (kind == 3 && a >= 2) {
            *x = (*x as f64 * factor) as f32;
        }
        z += *x as f64;
    }
    for x in p.iter_mut() {
        *x = (*x as f64 / z) as f32;
    }
}

#[derive(Default)]
struct Played {
    /// the hero's ICM equity change, big blinds
    result: f64,
    searched: i32,
    fallen: i32,
    ms: f64,
    ess: f64,
    /// one JSON object per searched decision, when asked for
    decisions: Vec<serde_json::Value>,
}

/// the first legal slot whose running sum reaches x, else the last legal one
fn pick(p: &[f32], legal: &[bool], x: f64) -> Option<usize> {
    let mut acc = 0.0f64;
    for a in 0..p.len() {
        if legal[a] {
            acc += p[a] as f64;
            if acc >= x {
                return Some(a);
            }
        }
    }
    None
}

/// one hand: the hero searches or not; the opponents' moves come from rng (the same seed in both runs)
#[allow(clippy::too_many_arguments)]
fn play(
    net: &Net,
    g: &GameSetup,
    deck: &[i32],
    hero: usize,
    search: bool,
    sc: &SearchConfig,
    opp_kind: i32,
    seed: u64,
    log: bool,
) -> Result<Played, String> {
    let info = net.info();
    let p_n = g.stacks.len();
    let mut t = Table::new(&g.stacks, &Menu::named(&info.menu)?, &info.rules)?;
    let mut bk = vec![[0i32; 4]; p_n];
    let mut rank = vec![0i32; p_n];
    let d = 2 * p_n;
    for s in 0..p_n {
        let c = [
            deck[2 * s],
            deck[2 * s + 1],
            deck[d],
            deck[d + 1],
            deck[d + 2],
            deck[d + 3],
            deck[d + 4],
        ];
        bk[s] = [
            bucket_of(&c[..2]),
            bucket_of(&c[..5]),
            bucket_of(&c[..6]),
            bucket_of(&c),
        ];
        let u = c.map(|x| x as u8);
        rank[s] = evaluate_7cards(u[0], u[1], u[2], u[3], u[4], u[5], u[6]) as i32;
    }
    let mut rng = Mt64::new(seed);
    let mut hist: Vec<OppDecision> = vec![];
    let mut out = Played::default();
    let nb = [0usize, 3, 4, 5];
    while !t.done() {
        let (i, st) = (t.actor() as usize, t.street());
        let (l, _) = t.legal();
        let f = features(&t, info, Some(&g.ctx))?;
        let mut lg = vec![];
        let value = net.forward(
            &f,
            &bk[i],
            st,
            strength(info, st, bk[i][st as usize]),
            &mut lg,
            None,
        );
        let mut p = net.policy(&lg, &l);
        let x = rng.canonical(); // drawn on every decision, so both runs stay in step until they differ
        let mut act: Option<usize> = None;
        if i == hero && search {
            let live = (0..p_n).filter(|&s| t.seated[s] && !t.folded[s]).count();
            if st == 0 || live <= 3 {
                let board = &deck[d..d + nb[st as usize]];
                let c = SearchConfig {
                    seed: seed.wrapping_mul(31).wrapping_add(out.searched as u64),
                    ..sc.clone()
                };
                let t0 = Instant::now();
                let r = ninemax_search(
                    net,
                    &t,
                    &g.ctx,
                    &hist,
                    hero,
                    [deck[2 * hero], deck[2 * hero + 1]],
                    board,
                    &c,
                )?;
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                out.ms += ms;
                if log {
                    let q: Vec<Option<f64>> =
                        r.q.iter().map(|&v| v.is_finite().then_some(v)).collect();
                    out.decisions.push(json!({
                        "street": st, "live": live, "stack_bb": g.stacks[hero] as f64 / BB as f64,
                        "legal": l.iter().filter(|&&x| x).count(), "net_value": value,
                        "net_policy": p, "search_policy": r.policy, "q": q, "ess": r.ess,
                        "fell_back": r.fell_back, "ms": ms,
                    }));
                }
                out.ess += r.ess;
                out.searched += 1;
                if r.fell_back {
                    // below the ESS floor: the network's policy, with this decision's draw
                    act = pick(&r.policy, &l, x).or_else(|| (0..r.policy.len()).find(|&a| l[a]));
                    out.fallen += 1;
                } else {
                    // max_element: the first of the largest
                    let mut best = 0;
                    for a in 1..r.policy.len() {
                        if r.policy[a] > r.policy[best] {
                            best = a;
                        }
                    }
                    act = Some(best);
                }
            }
        }
        let act = match act {
            Some(a) => a,
            None => {
                if i != hero {
                    tilt(&mut p, opp_kind, 5.0);
                }
                pick(&p, &l, x)
                    .or_else(|| (0..p.len()).rev().find(|&a| l[a]))
                    .unwrap_or(0)
            }
        };
        if i != hero {
            hist.push(OppDecision {
                seat: i,
                street: st,
                slot: act,
                feat: f,
                legal: l,
            });
        }
        t.step(act)?;
    }
    let pay = t.payoffs(&rank);
    let st0: Vec<f64> = g.stacks.iter().map(|&x| x as f64).collect();
    let eq1 = icm(&end_stacks(&st0, &pay), &g.ctx.pay)?;
    let chips: f64 = st0.iter().fold(0.0, |a, x| a + x);
    out.result = (eq1[hero] - g.ctx.eq0[hero]) * chips / BB as f64;
    Ok(out)
}

fn main() {
    let code = run().unwrap_or_else(|e| {
        eprintln!("kestrel_search_match: {e}");
        1
    });
    std::process::exit(code);
}

fn run() -> Result<i32, String> {
    let args: Vec<String> = std::env::args().collect();
    let (mut model, mut pack, mut per_deal) = (String::new(), String::new(), String::new());
    let mut decisions = String::new();
    let (mut deals, mut opp) = (2000usize, 0i32);
    let (mut lo, mut hi, mut short_share) = (10.0f64, 25.0f64, 0.5f64);
    let mut seed = 1u64;
    let mut sc = SearchConfig::default();
    let num = |v: &str| v.trim().parse::<f64>().map_err(|_| "stod".to_string());
    let int = |v: &str| v.trim().parse::<i64>().map_err(|_| "stoi".to_string());
    let mut k = 1;
    while k < args.len() {
        let a = args[k].as_str();
        let v = args.get(k + 1).cloned().unwrap_or_default();
        if a == "--robust" {
            sc.robust = true;
            k += 1;
            continue;
        }
        if a == "--no-crn" {
            // independent rollout draws per move (the search before 2026-11-23)
            sc.crn = false;
            k += 1;
            continue;
        }
        k += 2;
        match a {
            "--model" => model = v,
            "--pack" => pack = v,
            "--deals" => deals = int(&v)? as usize,
            "--samples" => sc.samples = int(&v)? as i32,
            "--oversample" => sc.oversample = int(&v)? as i32,
            "--per-deal" => per_deal = v,
            "--decisions" => decisions = v,
            "--min-ess" => sc.min_ess = num(&v)?,
            "--seed" => seed = v.trim().parse().map_err(|_| "stoull".to_string())?,
            "--short" => short_share = num(&v)?,
            "--depths" => {
                let (l, h) = v.split_once(',').unwrap_or((&v, &v));
                lo = num(l)?;
                hi = num(h)?;
            }
            "--opp-bias" => {
                opp = match v.as_str() {
                    "fold" => 1,
                    "call" => 2,
                    "raise" => 3,
                    _ => 0,
                }
            }
            _ => {
                eprintln!("unknown option {a}");
                return Ok(2);
            }
        }
    }
    if model.is_empty() || pack.is_empty() {
        eprintln!("--model DIR --pack DIR are needed");
        return Ok(2);
    }
    buckets_init(Path::new(&pack))?;
    let net = Net::load(&model)?;
    let p_n = net.info().players;
    let t0 = Instant::now();
    let done = AtomicUsize::new(0);
    type Deal = (f64, f64, f64, f64, i32, i32, Vec<serde_json::Value>);
    let log = !decisions.is_empty();
    let rows: Vec<Deal> = (0..deals)
        .into_par_iter()
        .map(|n| -> Result<Deal, String> {
            let mut rng = Mt64::new(seed.wrapping_mul(1000003).wrapping_add(n as u64));
            let g = scenario(&mut rng, p_n, lo, hi, short_share)?;
            let mut deck: Vec<i32> = (0..52).collect();
            rng.shuffle(&mut deck);
            // the hero in every seated seat in turn: the deal's result is the average over seats
            let s = rng.next_u64();
            let (mut plain, mut with, mut ms, mut ess, mut searched, mut fallen) =
                (0.0, 0.0, 0.0, 0.0, 0, 0);
            let mut logged = vec![];
            let mut seats = 0;
            for hero in 0..p_n {
                if g.stacks[hero] == 0 {
                    continue;
                }
                seats += 1;
                let sd = s.wrapping_add(hero as u64);
                plain += play(&net, &g, &deck, hero, false, &sc, opp, sd, false)?.result;
                let r = play(&net, &g, &deck, hero, true, &sc, opp, sd, log)?;
                for mut x in r.decisions {
                    x["deal"] = json!(n);
                    x["hero"] = json!(hero);
                    logged.push(x);
                }
                with += r.result;
                searched += r.searched;
                ms += r.ms;
                ess += r.ess;
                fallen += r.fallen;
            }
            let d = done.fetch_add(1, Ordering::Relaxed) + 1;
            if d.is_multiple_of(200) {
                eprintln!("{d} deals, {:.0} s", t0.elapsed().as_secs_f64());
            }
            Ok((
                plain / seats as f64,
                with / seats as f64,
                ms,
                ess,
                searched,
                fallen,
                logged,
            ))
        })
        .collect::<Result<_, _>>()?;
    let stat = |x: &[f64]| {
        let n = x.len() as f64;
        let m = x.iter().fold(0.0, |a, y| a + y) / n;
        let v = x.iter().fold(0.0, |a, y| a + (y - m) * (y - m));
        let se = (v / (n - 1.0) / n).sqrt();
        [100.0 * m, 100.0 * (m - 1.96 * se), 100.0 * (m + 1.96 * se)]
    };
    let plain: Vec<f64> = rows.iter().map(|r| r.0).collect();
    let with: Vec<f64> = rows.iter().map(|r| r.1).collect();
    let gain: Vec<f64> = rows.iter().map(|r| r.1 - r.0).collect();
    if !per_deal.is_empty() {
        // each deal's result without and with search (big blinds): two runs with the same seed play the same deals
        if let Ok(mut f) = std::fs::File::create(&per_deal) {
            for r in &rows {
                let _ = writeln!(f, "{:.6} {:.6}", r.0, r.1);
            }
        }
    }
    if log {
        // in deal order, whatever order the threads finished in
        let mut f = std::fs::File::create(&decisions).map_err(|e| format!("{decisions}: {e}"))?;
        for r in &rows {
            for x in &r.6 {
                writeln!(f, "{x}").map_err(|e| e.to_string())?;
            }
        }
    }
    let s: i32 = rows.iter().map(|r| r.4).sum();
    let fb: i32 = rows.iter().map(|r| r.5).sum();
    let ms_total = rows.iter().fold(0.0, |a, r| a + r.2);
    let es_total = rows.iter().fold(0.0, |a, r| a + r.3);
    let (a, b, c) = (stat(&plain), stat(&with), stat(&gain));
    let kinds = ["net", "fold", "call", "raise"];
    let per = |x: f64| if s > 0 { x / s as f64 } else { 0.0 };
    println!(
        "{{\"model\": \"{model}\", \"deals\": {deals}, \"samples\": {}, \"robust\": {}, \"opp_bias\": \"{}\", \
         \"plain_bb100\": [{:.2}, {:.2}, {:.2}], \"search_bb100\": [{:.2}, {:.2}, {:.2}], \
         \"gain_bb100\": [{:.2}, {:.2}, {:.2}], \"searched\": {s}, \"ms_per_search\": {:.1}, \"ess_mean\": {:.1}, \
         \"crn\": {}, \"min_ess\": {}, \"ess_fallback\": {fb}, \"threads\": {}}}",
        sc.samples,
        sc.robust,
        kinds[opp as usize],
        a[0],
        a[1],
        a[2],
        b[0],
        b[1],
        b[2],
        c[0],
        c[1],
        c[2],
        per(ms_total),
        per(es_total),
        sc.crn,
        cfmt("%g", sc.min_ess),
        rayon::current_num_threads()
    );
    Ok(0)
}
