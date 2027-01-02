//! A person's own sizes at a practice table: every offered size is legal, an amount outside the range is clamped to
//! it, the table plays it exactly (no chips made or lost), and the heads-up model maps it into its tree.

mod common;

use std::sync::{Arc, Mutex};

use common::{data, pack, s};
use kestrel::core::buckets::buckets_init;
use kestrel::core::headsup::HUBlueprint;
use kestrel::core::hu_hand::play_hand;
use kestrel::core::net::Net;
use kestrel::core::practice::{Answer, HeadsUp, PracticeConfig, PracticeTournament};
use serde_json::Value;

fn chips(t: &PracticeTournament) -> f64 {
    let a = t.standings();
    a.as_array()
        .into_iter()
        .flatten()
        .map(|r| r["chips_bb"].as_f64().unwrap_or(0.0))
        .sum()
}

#[test]
fn a_persons_own_sizes_are_clamped_and_played() {
    buckets_init(&pack()).expect("the pack's buckets");
    let net = Net::load(&format!("{}/models/ninemax/nm25", s(&data()))).expect("nm25");
    let hu = HUBlueprint::new(&pack(), 0.05, 0.9, None).expect("the heads-up pack");
    let hu = HeadsUp(Arc::new(Mutex::new(hu)), "hu-blueprint".into());
    let (mut asked, mut custom, mut played, mut bad) = (0, 0, 0, vec![]);
    let mut bad_played: Vec<String> = vec![];
    let (mut hu_after, mut net_after) = (0, 0);
    for seed in 1..=4u64 {
        let pc = PracticeConfig {
            players: 3,
            avg_bb: 60.0,
            hands_per_level: 0,
            seed,
            human: true,
            heads_up: Some(hu.clone()),
            ..Default::default()
        };
        let mut t = PracticeTournament::new(&net, &pc, "test").expect("a tournament");
        while !t.over() && t.hands() < 300 {
            let before = chips(&t);
            let want: Arc<Mutex<Option<f64>>> = Arc::new(Mutex::new(None)); // the clamped size sent
            let after_mine = Arc::new(Mutex::new(false));
            let mut ask = |q: &Value| -> Answer {
                asked += 1;
                let r = &q["raise"];
                if r.is_null() {
                    return Answer::Slot(1);
                }
                let (lo, hi) = (r["min_bb"].as_f64().unwrap(), r["max_bb"].as_f64().unwrap());
                let sizes = r["sizes"].as_array().unwrap();
                for z in sizes {
                    let x = z["to_bb"].as_f64().unwrap();
                    if x < lo - 1e-9 || x > hi + 1e-9 {
                        bad.push(format!("{x} outside [{lo}, {hi}]"));
                    }
                }
                if sizes.last().unwrap()["label"] != "all-in" {
                    bad.push("the last size is not all-in".into());
                }
                // below the range, an odd size inside it, or (rarely) above it; otherwise call
                let x = match asked % 7 {
                    0 => lo - 3.0,
                    1 | 3 => lo + (hi - lo) * 0.137,
                    5 if asked % 5 == 0 => hi + 50.0,
                    _ => return Answer::Slot(1),
                };
                custom += 1;
                *want.lock().unwrap() = Some(x.clamp(lo, hi));
                Answer::To((x * 100.0).round() as i64)
            };
            let w2 = want.clone();
            let am = after_mine.clone();
            let mut emit = |e: &Value| {
                if e["type"] != "practice_decision" {
                    return;
                }
                let mine = e["name"] == "You";
                if mine {
                    if let Some(x) = w2.lock().unwrap().take() {
                        played += 1;
                        let said = e["options"][0]["label"].as_str().unwrap_or("").to_string();
                        let n: f64 = said
                            .rsplit(' ')
                            .next()
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(f64::NAN);
                        // the hand total, or all-in (shown as the stack)
                        if !said.starts_with("all-in") && (n - x).abs() > 0.051 {
                            bad_played.push(format!("asked for {x}, played {said}"));
                        }
                        *am.lock().unwrap() = e["players_left"] == 2;
                    }
                } else if std::mem::take(&mut *am.lock().unwrap()) {
                    if e.get("heads_up").is_some() {
                        hu_after += 1;
                    } else {
                        net_after += 1;
                    }
                }
            };
            t.play_hand(&mut emit, Some(&mut ask)).expect("a hand");
            let lost = before - chips(&t);
            assert!(lost > -1e-6 && lost < 6.0, "seed {seed}: {lost} bb lost"); // retirements under 2bb only
        }
    }
    println!(
        "asked {asked}, own sizes {custom}, played {played}; heads-up model after one {hu_after}, network {net_after}"
    );
    bad.extend(bad_played);
    assert!(bad.is_empty(), "{bad:?}");
    assert!(
        custom > 30 && played * 10 >= custom * 9,
        "{played} of {custom} own sizes played"
    );
    assert!(
        hu_after > 0,
        "the heads-up model never answered a person's own size"
    );
    assert!(
        net_after * 4 <= hu_after,
        "the network took {net_after} answers off the tree"
    );
}

/// the heads-up table's model seat after a bet the tree does not have: it still finds its node (pseudo-harmonic)
#[test]
fn the_heads_up_model_maps_an_off_tree_bet() {
    let mut e = HUBlueprint::new(&pack(), 0.05, 0.9, None).expect("the heads-up pack");
    let stack = e.depth();
    let (mut asked, mut on) = (0, 0);
    for h in 0..40u64 {
        let mut deck: Vec<i32> = (0..52).collect();
        kestrel::core::random::Mt64::new(h + 1).shuffle(&mut deck);
        let mut decide = |seat: usize, s: &kestrel::core::headsup::HUSpot| -> Option<(u8, i64)> {
            if seat == 0 {
                // the person: 0.43 of the pot (or a 2.7x raise), a size no tree has
                if !s.can_raise {
                    return Some((b'k', 0));
                }
                let to = if s.facing {
                    s.their_bet * 27 / 10
                } else {
                    s.pot * 43 / 100
                };
                return Some((b'b', to.clamp(s.min_to, s.max_to)));
            }
            let a = e.decide(s, false, 0);
            asked += 1;
            on += (a.on_tree && !a.options.is_empty()) as i32;
            let o = a.options.first().map_or((b'k', 0), |o| (o.kind, o.to));
            Some(if o.0 == b'b' { (b'k', 0) } else { o }) // calls and checks keep the hand going
        };
        play_hand(&deck, stack, &mut decide, &mut |_, _, _| {}).expect("a hand");
    }
    println!("model decisions {asked}, on its tree {on}");
    assert!(
        asked > 40 && on * 10 >= asked * 9,
        "{on} of {asked} on the tree"
    );
}
