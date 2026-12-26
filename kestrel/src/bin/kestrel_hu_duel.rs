//! Two heads-up packs against each other through Kestrel's engine as it plays (random draws, defence floor on), on
//! duplicate deals with the seats swapped, at the packs' depth (both must have the same), blinds 50/100. Prints A's bb/100 with a 95% interval.
//! Both packs must share one card abstraction: the bucket tables are loaded once per process.
//! kestrel_hu_duel --a PACK --b PACK [--pairs 20000] [--threads 8] [--seed 0] [--solver none|kestrel-river]
//!                 [--resolve-iters 500] [--solver-for both|a|b] [--resolve-gadget br|blueprint|none]

use std::path::Path;
use std::time::Instant;

use kestrel::core::headsup::{tree_depth, HUBlueprint, HUSpot};
use kestrel::core::hu_hand::play_hand;
use kestrel::core::random::Mt64;

const GADGETS: [&str; 3] = ["br", "blueprint", "none"];

struct Opts {
    a: String,
    b: String,
    pairs: usize,
    threads: usize,
    seed: u64,
    solver: String,
    iters: i32,
    // which packs re-solve: "both", or only "a" (the re-solve against its own blueprint when a == b)
    solver_for: String,
    gadget: u8,
}

#[derive(Default, Clone)]
struct Tally {
    pair_bb: Vec<f64>,
    seat: [f64; 2],
    decisions: u64,
    fallbacks: u64,
    secs: [f64; 2],
    calls: [u64; 2],
}

fn engine(pack: &str, o: &Opts, salt: u64, side: &str) -> Result<HUBlueprint, String> {
    let mut e = HUBlueprint::new(Path::new(pack), 0.05, 0.9, None)?;
    e.set_salt(salt);
    if o.solver == "kestrel-river" && (o.solver_for == "both" || o.solver_for == side) {
        e.set_resolve(o.iters, 0.02);
        e.set_resolve_gadget(o.gadget);
    }
    Ok(e)
}

/// one hand; engines[s] sits in seat s (0 the button and small blind). Returns seat 0's winnings in chips.
fn play(
    mut engines: [&mut HUBlueprint; 2],
    who: [usize; 2],
    cards: &[i32],
    rng: &mut Mt64,
    t: &mut Tally,
) -> i64 {
    let stack = engines[0].depth();
    let mut decide = |me: usize, spot: &HUSpot| -> Option<(u8, i64)> {
        let t0 = Instant::now();
        let ans = engines[me].decide(spot, false, 0);
        t.secs[who[me]] += t0.elapsed().as_secs_f64();
        t.calls[who[me]] += 1;
        t.decisions += 1;
        let total: f64 = ans.options.iter().map(|o| o.prob).sum();
        if !ans.on_tree || ans.options.is_empty() || total <= 0.0 {
            t.fallbacks += 1;
            return Some((b'k', 0));
        }
        let mut x = rng.uniform() * total;
        let mut pick = &ans.options[ans.options.len() - 1];
        for o in &ans.options {
            if x < o.prob {
                pick = o;
                break;
            }
            x -= o.prob;
        }
        Some((pick.kind, pick.to))
    };
    play_hand(cards, stack, &mut decide, &mut |_, _, _| {}).map_or(0, |e| e.seat0)
}

fn worker(o: &Opts, idx: Vec<usize>, k: usize) -> Result<Tally, String> {
    let mut ea = engine(
        &o.a,
        o,
        o.seed.wrapping_mul(1000).wrapping_add(2 * k as u64 + 1),
        "a",
    )?;
    let mut eb = engine(
        &o.b,
        o,
        o.seed.wrapping_mul(1000).wrapping_add(2 * k as u64 + 2),
        "b",
    )?;
    if ea.depth() != eb.depth() {
        return Err(format!(
            "the packs were trained at different depths ({} and {} chips)",
            ea.depth(),
            eb.depth()
        ));
    }
    let mut t = Tally::default();
    for i in idx {
        let mut deal = Mt64::new(o.seed ^ (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut deck: Vec<i32> = (0..52).collect();
        deal.shuffle(&mut deck);
        let mut rng = Mt64::new(
            o.seed
                .wrapping_add(i as u64)
                .wrapping_mul(0xD1B5_4A32_D192_ED03)
                ^ 1,
        );
        let w1 = play([&mut ea, &mut eb], [0, 1], &deck, &mut rng, &mut t); // A on the button
        let w2 = play([&mut eb, &mut ea], [1, 0], &deck, &mut rng, &mut t); // B on the button, same cards per seat
        let (a1, a2) = (w1 as f64 / 100.0, -(w2 as f64) / 100.0);
        t.seat[0] += a1;
        t.seat[1] += a2;
        t.pair_bb.push((a1 + a2) / 2.0);
    }
    Ok(t)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut o = Opts {
        a: String::new(),
        b: String::new(),
        pairs: 20000,
        threads: 8,
        seed: 0,
        solver: "none".into(),
        iters: 500,
        solver_for: "both".into(),
        gadget: 1,
    };
    let mut k = 1;
    while k + 1 < args.len() {
        let v = args[k + 1].clone();
        let bad = |_| format!("bad value for {}", args[k]);
        let r: Result<(), String> = match args[k].as_str() {
            "--a" => {
                o.a = v;
                Ok(())
            }
            "--b" => {
                o.b = v;
                Ok(())
            }
            "--pairs" => v.parse().map(|x| o.pairs = x).map_err(bad),
            "--threads" => v.parse().map(|x| o.threads = x).map_err(bad),
            "--seed" => v.parse().map(|x| o.seed = x).map_err(bad),
            "--solver" => {
                o.solver = v;
                Ok(())
            }
            "--resolve-iters" => v.parse().map(|x| o.iters = x).map_err(bad),
            "--resolve-gadget" => match GADGETS.iter().position(|&g| g == v) {
                Some(g) => {
                    o.gadget = g as u8;
                    Ok(())
                }
                None => Err(format!("bad --resolve-gadget {v}")),
            },
            "--solver-for" => {
                o.solver_for = v;
                Ok(())
            }
            a => Err(format!("unknown option {a}")),
        };
        if let Err(e) = r {
            eprintln!("kestrel_hu_duel: {e}");
            std::process::exit(2);
        }
        k += 2;
    }
    if o.a.is_empty()
        || o.b.is_empty()
        || !["none", "kestrel-river"].contains(&o.solver.as_str())
        || !["both", "a", "b"].contains(&o.solver_for.as_str())
    {
        eprintln!("usage: kestrel_hu_duel --a PACK --b PACK [--pairs N] [--threads T] [--seed S] [--solver none|kestrel-river] [--solver-for both|a|b]");
        std::process::exit(2);
    }
    let threads = o.threads.max(1);
    let started = Instant::now();
    let parts: Vec<Result<Tally, String>> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads)
            .map(|k| {
                let idx: Vec<usize> = (k..o.pairs).step_by(threads).collect();
                let o = &o;
                s.spawn(move || worker(o, idx, k))
            })
            .collect();
        hs.into_iter()
            .map(|h| h.join().unwrap_or_else(|_| Err("a worker panicked".into())))
            .collect()
    });
    let mut all = Tally::default();
    for p in parts {
        match p {
            Ok(t) => {
                all.pair_bb.extend(t.pair_bb);
                for q in 0..2 {
                    all.seat[q] += t.seat[q];
                    all.secs[q] += t.secs[q];
                    all.calls[q] += t.calls[q];
                }
                all.decisions += t.decisions;
                all.fallbacks += t.fallbacks;
            }
            Err(e) => {
                eprintln!("kestrel_hu_duel: {e}");
                std::process::exit(1);
            }
        }
    }
    let n = all.pair_bb.len() as f64;
    let mean = all.pair_bb.iter().sum::<f64>() / n;
    let var = all.pair_bb.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1.0).max(1.0);
    let half = 1.96 * (var / n).sqrt();
    let r2 = |x: f64| (x * 100.0).round() / 100.0;
    let out = serde_json::json!({
        "a": o.a, "b": o.b, "pairs": all.pair_bb.len(), "seed": o.seed, "solver": o.solver,
        "resolve_iters": if o.solver == "none" { serde_json::Value::Null } else { o.iters.into() },
        "solver_for": o.solver_for,
        "resolve_gadget": GADGETS[o.gadget as usize],
        "stack_bb": tree_depth(Path::new(&o.a)).map(|d| d / 100),
        "a_bb100": r2(mean * 100.0),
        "a_ci95": [r2((mean - half) * 100.0), r2((mean + half) * 100.0)],
        "a_bb100_by_seat": {"button": r2(all.seat[0] / n * 100.0), "big blind": r2(all.seat[1] / n * 100.0)},
        "fallback_share": all.fallbacks as f64 / (all.decisions.max(1)) as f64,
        "ms_per_decision": {"a": all.secs[0] * 1e3 / all.calls[0].max(1) as f64,
                            "b": all.secs[1] * 1e3 / all.calls[1].max(1) as f64},
        "seconds": started.elapsed().as_secs(),
        "note": "positive = A wins from B; each pair is one deal played twice with the seats swapped",
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
}
