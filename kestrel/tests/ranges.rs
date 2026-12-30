//! Hand ranges (core/ranges.rs) against research's vectors (kestrel-research scripts/kestrel_ranges.py): the action
//! model's probabilities, the combinations' strengths, and every player's street-end posterior in 40 Pluribus hands
//! (its size at each street's 80% threshold, and the true hand's APS score).

use std::collections::BTreeMap;

use serde_json::{json, Value};

use kestrel::core::ranges::{card, combos, ranges_json, read_hand, Act, Model, STREETS};

fn vectors() -> Value {
    let p = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/ranges-vectors.json"
    );
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

fn cards(v: &Value) -> Vec<u8> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|c| card(c.as_str().unwrap()).unwrap())
        .collect()
}

#[test]
fn the_action_model_gives_sklearns_probabilities() {
    let m = Model::get().expect("ranges model loads");
    let v = vectors();
    let mut worst = 0f64;
    for r in v["proba"].as_array().unwrap() {
        let x: Vec<f64> = r["x"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_f64().unwrap())
            .collect();
        let p = m.proba(&x.try_into().unwrap());
        for (a, b) in p.iter().zip(r["p"].as_array().unwrap()) {
            worst = worst.max((a - b.as_f64().unwrap()).abs());
        }
    }
    assert!(worst < 1e-12, "largest probability difference {worst:e}");
}

#[test]
fn strengths_are_researchs() {
    let m = Model::get().expect("ranges model loads");
    let all = combos();
    for b in Value::as_array(&vectors()["strength"]).unwrap() {
        let board = cards(&b["board"]);
        let st = m.strengths(&board);
        for (h, want) in b["combos"].as_object().unwrap() {
            let (x, y) = (card(&h[..2]).unwrap(), card(&h[2..]).unwrap());
            let k = all.iter().position(|&c| c == (x.min(y), x.max(y))).unwrap();
            let got = st[k].unwrap();
            for (g, w) in got.iter().zip(want.as_array().unwrap()) {
                assert_eq!(*g, w.as_f64().unwrap(), "{h} on {:?}", b["board"]);
            }
        }
    }
}

#[test]
fn posteriors_match_research_hand_by_hand() {
    let m = Model::get().expect("ranges model loads");
    let all = combos();
    let q: Vec<f64> = (0..4).map(|s| m.threshold("0.2", s).unwrap()).collect();
    let (mut snaps, mut covered) = (0, 0);
    for h in vectors()["hands"].as_array().unwrap() {
        let players: Vec<&str> = h["players"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap())
            .collect();
        let seat = |p: &str| players.iter().position(|x| *x == p).unwrap();
        let acts: Vec<Act> = h["actions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| Act {
                player: seat(a["player"].as_str().unwrap()),
                street: a["street"].as_u64().unwrap() as usize,
                kind: a["kind"].as_str().unwrap().into(),
            })
            .collect();
        let skip = [seat("Pluribus")];
        let got = read_hand(
            m,
            players.len(),
            &acts,
            &cards(&h["board"]),
            &cards(&h["blocked"]),
            &skip,
        );
        let mut by: BTreeMap<(usize, usize), _> =
            got.iter().map(|s| ((s.player, s.street), s)).collect();
        for want in h["snapshots"].as_array().unwrap() {
            let p = seat(want["player"].as_str().unwrap());
            let st = STREETS.iter().position(|s| *s == want["street"]).unwrap();
            let s = by
                .remove(&(p, st))
                .unwrap_or_else(|| panic!("no snapshot for {want}"));
            assert_eq!(s.last, want["final"].as_bool().unwrap());
            assert_eq!(s.ranked.len() as u64, want["n"].as_u64().unwrap(), "{want}");
            let hole = h["truth"][players[p]].as_str().unwrap();
            let (x, y) = (card(&hole[..2]).unwrap(), card(&hole[2..]).unwrap());
            let k = all.iter().position(|&c| c == (x.min(y), x.max(y))).unwrap();
            let score = s.score(k).unwrap();
            let w = want["score"].as_f64().unwrap();
            assert!(
                (score - w).abs() < 1e-9,
                "score {score} against {w}: {want}"
            );
            let sizes: Vec<u64> = q.iter().map(|&q| s.size(q) as u64).collect();
            let wsizes: Vec<u64> = want["size"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_u64().unwrap())
                .collect();
            assert_eq!(sizes, wsizes, "{want}");
            snaps += 1;
            covered += (score <= q[st] + 1e-12) as i32;
        }
        assert!(
            by.is_empty(),
            "snapshots research did not make: {}",
            by.len()
        );
    }
    assert!(snaps > 100, "{snaps} snapshots");
    eprintln!("{snaps} snapshots match; the 80% sets held the true hand in {covered}");
}

#[test]
fn a_gossip_hand_reads_into_ranges() {
    // a calibration hand as gossip keeps it: the river bettor's range is narrower than the caller's pre-flop one
    let hand = json!({
        "players": ["a", "b", "c"],
        "actions": [
            {"player": "a", "street": 0, "kind": "raise"}, {"player": "b", "street": 0, "kind": "fold"},
            {"player": "c", "street": 0, "kind": "call"},
            {"player": "c", "street": 1, "kind": "check"}, {"player": "a", "street": 1, "kind": "bet"},
            {"player": "c", "street": 1, "kind": "call"},
            {"player": "c", "street": 2, "kind": "check"}, {"player": "a", "street": 2, "kind": "bet"},
            {"player": "c", "street": 2, "kind": "call"},
            {"player": "c", "street": 3, "kind": "check"}, {"player": "a", "street": 3, "kind": "bet"},
            {"player": "c", "street": 3, "kind": "call"}],
        "board": ["Ah", "7d", "2c", "Ks", "9h"],
        "shown": {"a": ["Ad", "Kd"]},
        "me": "b", "cards": ["Qs", "Qd"],
    });
    let m = Model::get().expect("ranges model loads");
    let r = ranges_json(m, &hand, "0.2").unwrap();
    let rs = r["ranges"].as_array().unwrap();
    assert_eq!(rs.len(), 2, "{r}"); // b is the reader, not read
    let a = rs.iter().find(|x| x["player"] == "a").unwrap();
    assert_eq!(a["street"], "river");
    assert_eq!(a["actions"], 4);
    assert!(a["share"].as_f64().unwrap() < 0.5, "{a}");
    assert!(a["shown_in_range"].is_boolean());
    for c in ["QsQd", "QdQs"] {
        assert!(
            !a["likeliest"].to_string().contains(c),
            "the reader's own cards are blocked"
        );
    }
    assert!(ranges_json(m, &hand, "0.3").is_err());
    let long: Vec<Value> = (0..201)
        .map(|_| json!({"player": "a", "street": 0, "kind": "call"}))
        .collect();
    assert!(ranges_json(m, &json!({"players": ["a", "b"], "actions": long}), "0.2").is_err());
    assert!(ranges_json(
        m,
        &json!({"players": ["a"], "actions": [{"player": "z", "street": 0, "kind": "bet"}]}),
        "0.2"
    )
    .is_err());
}
