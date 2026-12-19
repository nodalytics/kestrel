//! The collusion detector (behaviour.rs) on synthetic tables: a planted pair that never bets into each other and
//! folds to each other's bets must be flagged, and nobody when nothing is planted. As tools/behaviour_check.cpp, with
//! the same mt19937 draws, so the tables and the output are the C++'s.
//!   kestrel_behaviour_check [--hands 4000]

use serde_json::{json, Value};

use kestrel::connectors::behaviour::soft_play;
use kestrel::core::random::Mt32;

fn deal(hands: i32, planted: bool, seed: u32) -> Vec<Value> {
    let mut rng = Mt32::new(seed);
    const K: usize = 8;
    let bet_rate = [0.15, 0.35, 0.25, 0.25, 0.10, 0.45, 0.20, 0.30]; // each player's own aggression
    let fold_rate = [0.50, 0.30, 0.40, 0.40, 0.65, 0.25, 0.45, 0.35]; // and folding to a bet
    let name = |k: usize| format!("p{k}");
    let allies = |a: usize, b: usize| planted && ((a == 2 && b == 3) || (a == 3 && b == 2));
    let mut out = vec![];
    for _ in 0..hands {
        let mut seat: Vec<usize> = vec![];
        for k in 0..K {
            if rng.canonical() < 0.75 {
                seat.push(k);
            }
        }
        if seat.len() < 3 {
            continue;
        }
        let r = rng.next_u32() as usize % seat.len();
        seat.rotate_left(r); // the button moves round
        let mut players = vec![json!("kestrel")];
        players.extend(seat.iter().map(|&k| json!(name(k))));
        let mut actions: Vec<Value> = vec![];
        let mut live = seat.clone();
        let mut street = 1;
        while street <= 3 && live.len() > 1 {
            let mut bettor: Option<usize> = None;
            let mut next = vec![];
            for &k in &live {
                match bettor {
                    None => {
                        let partner_in = live.iter().any(|&o| allies(k, o));
                        let bet = !partner_in && rng.canonical() < bet_rate[k];
                        actions.push(json!([name(k), street, if bet { "bet" } else { "check" }]));
                        if bet {
                            bettor = Some(k);
                        }
                        next.push(k);
                    }
                    Some(b) => {
                        let fold = if allies(k, b) {
                            rng.canonical() < 0.9
                        } else {
                            rng.canonical() < fold_rate[k]
                        };
                        actions.push(json!([name(k), street, if fold { "fold" } else { "call" }]));
                        if !fold {
                            next.push(k);
                        }
                    }
                }
            }
            live = next;
            street += 1;
        }
        out.push(json!({"me": "kestrel", "players": players, "actions": actions}));
    }
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut hands = 4000;
    let mut k = 1;
    while k + 1 < args.len() {
        if args[k] == "--hands" {
            k += 1;
            hands = args[k].parse().unwrap_or_else(|_| {
                eprintln!(
                    "kestrel_behaviour_check: --hands {} is not a number",
                    args[k]
                );
                std::process::exit(2)
            });
        }
        k += 1;
    }
    let mut ok = true;
    for planted in [true, false] {
        for seed in [1u32, 2, 3] {
            let pairs = soft_play(&deal(hands, planted, seed), "kestrel");
            let flagged: Vec<String> = pairs
                .iter()
                .filter(|r| r.holm < 0.05)
                .map(|r| format!("{} + {}", r.a, r.b))
                .collect();
            let want = if planted {
                flagged.len() == 1 && flagged[0] == "p2 + p3"
            } else {
                flagged.is_empty()
            };
            println!(
                "  {} {} seed {seed}: {} flagged{}",
                if want { "ok  " } else { "FAIL" },
                if planted { "planted" } else { "null   " },
                flagged.len(),
                if flagged.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", flagged[0])
                }
            );
            if !want {
                for r in pairs.iter().filter(|r| r.holm < 0.05) {
                    println!(
                        "       {} + {}: z_aggression {:+.2} z_fold {:+.2} (n {}, nf {})",
                        r.a, r.b, r.z_aggression, r.z_fold, r.n, r.nf
                    );
                }
            }
            ok &= want;
        }
    }
    println!("{}", if ok { "PASS" } else { "FAIL" });
    std::process::exit(if ok { 0 } else { 1 });
}
