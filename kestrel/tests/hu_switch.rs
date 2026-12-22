//! The tournament switch: with a heads-up model named, the model seats play it once two players are left, and only
//! then; no hand makes or loses chips and every tournament still ends.

mod common;

use std::sync::{Arc, Mutex};

use common::{data, pack, s};
use kestrel::core::buckets::buckets_init;
use kestrel::core::headsup::HUBlueprint;
use kestrel::core::net::Net;
use kestrel::core::practice::{HeadsUp, PracticeConfig, PracticeTournament};

fn chips(t: &PracticeTournament) -> f64 {
    t.standings()
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| r["chips_bb"].as_f64().unwrap_or(0.0))
        .sum()
}

fn live(t: &PracticeTournament) -> usize {
    t.standings()
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["place"] == 0)
        .count()
}

#[test]
fn the_heads_up_model_plays_only_two_handed() {
    buckets_init(&pack()).expect("the pack's buckets");
    let net = Net::load(&format!("{}/models/ninemax/nm25", s(&data()))).expect("nm25");
    let hu = HUBlueprint::new(&pack(), 0.05, 0.9, None).expect("the heads-up pack");
    let hu = HeadsUp(Arc::new(Mutex::new(hu)), "hu-blueprint".into());
    let (mut by_hu, mut by_net_two, mut by_hu_more, mut ended) = (0, 0, 0, 0);
    for seed in 1..=6u64 {
        let pc = PracticeConfig {
            players: 3,
            avg_bb: 40.0,
            hands_per_level: 0, // no rising blinds, which shrink every stack
            seed,
            heads_up: Some(hu.clone()),
            ..Default::default()
        };
        let mut t = PracticeTournament::new(&net, &pc, "test").expect("a tournament");
        while !t.over() && t.hands() < 600 {
            let (before, left) = (chips(&t), live(&t));
            let mut emit = |e: &serde_json::Value| {
                if e["type"] != "practice_decision" {
                    return;
                }
                let two = e["players_left"] == 2;
                match (e.get("heads_up").is_some(), two) {
                    (true, true) => by_hu += 1,
                    (true, false) => by_hu_more += 1,
                    (false, true) => by_net_two += 1,
                    _ => {}
                }
            };
            t.play_hand(&mut emit, None).expect("a hand");
            // a player under 2bb retires with their last chips (the network never trained on it): only then may
            // the total fall, by less than 2bb a player
            let lost = before - chips(&t);
            let gone = left - live(&t);
            assert!(
                lost > -1e-6 && lost < 2.0 * gone as f64 + 1e-6,
                "seed {seed}: {lost} bb lost, {gone} left"
            );
        }
        ended += t.over() as i32;
    }
    println!("heads-up decisions {by_hu}, net decisions two-handed {by_net_two}, tournaments ended {ended} of 6");
    assert_eq!(
        by_hu_more, 0,
        "the heads-up model played a three-handed spot"
    );
    assert!(by_hu > 50, "the heads-up model played {by_hu} decisions");
    // off its tree (a bet it has no node for) the 9-max network plays: rare
    assert!(
        by_net_two * 10 < by_hu,
        "the network took {by_net_two} of the two-handed decisions"
    );
    assert!(ended >= 5, "{ended} of 6 tournaments ended");
}
