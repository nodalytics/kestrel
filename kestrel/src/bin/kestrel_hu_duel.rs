//! Two heads-up packs against each other through Kestrel's engine as it plays (random draws, defence floor on), on
//! duplicate deals with the seats swapped; 200bb, blinds 50/100. Prints A's bb/100 with a 95% interval.
//! Both packs must share one card abstraction: the bucket tables are loaded once per process.
//! kestrel_hu_duel --a PACK --b PACK [--pairs 20000] [--threads 8] [--seed 0] [--solver none|kestrel-river]
//!                 [--resolve-iters 500] [--solver-for both|a|b] [--resolve-gadget br|blueprint|none]

use std::path::Path;
use std::time::Instant;

use kestrel::cards::eval::evaluate;
use kestrel::core::headsup::{HUAction, HUBlueprint, HUSpot};
use kestrel::core::random::Mt64;

const STACK: i64 = 20000;
const BOARD_N: [usize; 4] = [0, 3, 4, 5];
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
    engines: [&mut HUBlueprint; 2],
    who: [usize; 2],
    cards: &[i32],
    rng: &mut Mt64,
    t: &mut Tally,
) -> i64 {
    let hole = [[cards[0], cards[1]], [cards[2], cards[3]]];
    let board_all = &cards[4..9];
    let mut put = [0i64; 2]; // chips in the pot from earlier streets
    let mut streets: Vec<Vec<HUAction>> = vec![];
    for (si, &nb) in BOARD_N.iter().enumerate() {
        let mut bets = if si == 0 { [50i64, 100] } else { [0, 0] };
        streets.push(vec![]);
        let all_in = (0..2).any(|p| put[p] + bets[p] >= STACK); // deal the rest without betting
        let mut p = if si == 0 { 0 } else { 1 };
        let mut raise_by = 100i64;
        while !all_in && streets[si].len() < 1000 {
            let (me, them) = (p, 1 - p);
            let my_left = STACK - put[me] - bets[me];
            let their_left = STACK - put[them] - bets[them];
            let facing = bets[them] > bets[me];
            let max_to = bets[me] + my_left;
            let can_raise = their_left > 0 && max_to > bets[them];
            let min_to = (bets[them] + raise_by).min(max_to);
            let spot = HUSpot {
                streets: streets.clone(),
                me: me as i32,
                hole: hole[me],
                board: board_all[..nb].to_vec(),
                min_to,
                max_to,
                can_raise,
                facing,
                pot: put[0] + put[1] + bets[0] + bets[1],
                my_bet: bets[me],
                their_bet: bets[them],
                my_stack: my_left,
                their_stack: their_left,
            };
            let t0 = Instant::now();
            let ans = engines[me].decide(&spot, false, 0);
            t.secs[who[me]] += t0.elapsed().as_secs_f64();
            t.calls[who[me]] += 1;
            t.decisions += 1;
            let total: f64 = ans.options.iter().map(|o| o.prob).sum();
            let mut kind = b'k';
            let mut to = 0i64;
            if !ans.on_tree || ans.options.is_empty() || total <= 0.0 {
                t.fallbacks += 1;
            } else {
                let mut x = rng.uniform() * total;
                let mut pick = &ans.options[ans.options.len() - 1];
                for o in &ans.options {
                    if x < o.prob {
                        pick = o;
                        break;
                    }
                    x -= o.prob;
                }
                kind = pick.kind;
                to = pick.to;
            }
            if kind == b'f' && !facing {
                kind = b'k';
            }
            if kind == b'b' && !can_raise {
                kind = b'k';
            }
            let act = match kind {
                b'f' => HUAction {
                    player: me as i32,
                    kind: b'f',
                    to: bets[me],
                },
                b'b' => {
                    let to = to.clamp(min_to, max_to);
                    raise_by = raise_by.max(to - bets[them]);
                    bets[me] = to;
                    HUAction {
                        player: me as i32,
                        kind: b'b',
                        to,
                    }
                }
                _ => {
                    bets[me] = bets[them].min(bets[me] + my_left);
                    HUAction {
                        player: me as i32,
                        kind: if facing { b'c' } else { b'k' },
                        to: bets[me],
                    }
                }
            };
            streets[si].push(act);
            if act.kind == b'f' {
                // the folder loses what it put in; the winner's uncalled excess comes back
                let lost = put[me] + bets[me];
                return if me == 0 { -lost } else { lost };
            }
            let n = streets[si].len();
            if (act.kind == b'k' || act.kind == b'c') && n >= 2 {
                break;
            }
            p = them;
        }
        let matched = bets[0].min(bets[1]);
        put[0] += matched;
        put[1] += matched;
    }
    put[0].min(put[1]) * showdown(hole, board_all)
}

/// +1 when seat 0's hand is stronger, -1 when seat 1's, 0 for a split. evaluate() gives the stronger hand the
/// smaller number (as luck.rs and the bucket strengths read it)
fn showdown(hole: [[i32; 2]; 2], board: &[i32]) -> i64 {
    let rank = |h: [i32; 2]| {
        let cs: Vec<u8> = h.iter().chain(board).map(|&c| c as u8).collect();
        evaluate(&cs)
    };
    match rank(hole[0]).cmp(&rank(hole[1])) {
        std::cmp::Ordering::Less => 1,
        std::cmp::Ordering::Greater => -1,
        std::cmp::Ordering::Equal => 0,
    }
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
        gadget: 0,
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
        "stack_bb": STACK / 100,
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

#[cfg(test)]
mod tests {
    use super::showdown;
    use kestrel::core::headsup::card_from;

    fn c(s: &str) -> i32 {
        card_from(s).unwrap()
    }

    #[test]
    fn the_stronger_hand_wins_the_showdown() {
        let board = [c("2c"), c("7d"), c("9h"), c("Js"), c("3c")];
        let aces = [c("As"), c("Ah")];
        let high = [c("Kd"), c("Qh")];
        assert_eq!(showdown([aces, high], &board), 1);
        assert_eq!(showdown([high, aces], &board), -1);
        let flush = [c("Ac"), c("5c")];
        let set = [c("9s"), c("9d")];
        let board = [c("9c"), c("7c"), c("2h"), c("Kc"), c("4d")];
        assert_eq!(showdown([set, flush], &board), -1);
        let board = [c("As"), c("Ks"), c("Qs"), c("Js"), c("Ts")];
        assert_eq!(
            showdown([[c("2d"), c("3d")], [c("4h"), c("5h")]], &board),
            0
        );
    }
}
