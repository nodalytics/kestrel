//! The Rust side of the practice checks: plays the tournaments `kestrel_practice_dump` plays and writes the same
//! record (tools/compare_json.py compares the two).
//!   practice_check --models DIR --pack DIR --dump OUT.json [--hands N]

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Value};

use kestrel::core::buckets::buckets_init;
use kestrel::core::net::Net;
use kestrel::core::practice::{
    position_names, practice_mismatch, Answer, PracticeConfig, PracticeSeat, PracticeTournament,
};

fn run(t: &mut PracticeTournament, max_hands: i32) -> Value {
    let mut ev: Vec<Value> = vec![];
    let mut asked = 0usize;
    // the events and the questions go to one list in order; the two closures share it through a cell
    let cell = std::cell::RefCell::new(&mut ev);
    for _ in 0..max_hands {
        if t.over() {
            break;
        }
        let mut emit = |e: &Value| cell.borrow_mut().push(e.clone());
        let mut slot_of = |q: &Value| -> i32 {
            cell.borrow_mut().push(q.clone());
            asked += 1;
            let c = q["choices"].as_array().expect("choices");
            if asked == 7 {
                return -1; // the user stops the session
            }
            if asked.is_multiple_of(11) {
                return 99; // a slot that does not exist
            }
            if asked.is_multiple_of(13) {
                return if c[0]["slot"].as_i64() == Some(0) {
                    0
                } else {
                    1
                };
            }
            let street = q["street"].as_i64().unwrap_or(0) as usize;
            c[(asked * 7 + street) % c.len()]["slot"]
                .as_i64()
                .unwrap_or(0) as i32
        };
        let mut ask = |q: &Value| match slot_of(q) {
            x if x < 0 => Answer::Stop,
            x => Answer::Slot(x as usize),
        };
        t.play_hand(&mut emit, Some(&mut ask)).expect("play a hand");
    }
    json!({"events": ev, "standings": t.standings(), "hands": t.hands(), "over": t.over()})
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |k: &str| {
        args.iter()
            .position(|a| a == k)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let (Some(models), Some(pack), Some(out)) = (arg("--models"), arg("--pack"), arg("--dump"))
    else {
        eprintln!("usage: practice_check --models DIR --pack DIR --dump OUT.json [--hands N]");
        std::process::exit(2);
    };
    let max_hands: i32 = arg("--hands").and_then(|h| h.parse().ok()).unwrap_or(150);
    buckets_init(Path::new(&pack)).expect("buckets");
    let mut nets: BTreeMap<String, Net> = BTreeMap::new();
    for m in ["nm51", "nm51-pro", "nm46", "nm30"] {
        nets.insert(
            m.into(),
            Net::load(&format!("{models}/{m}")).expect("model"),
        );
    }
    let mut res = serde_json::Map::new();
    let cfg = |f: &dyn Fn(&mut PracticeConfig)| {
        let mut c = PracticeConfig::default();
        f(&mut c);
        c
    };
    let c = cfg(&|c| c.seed = 3);
    res.insert(
        "solo".into(),
        run(
            &mut PracticeTournament::new(&nets["nm51"], &c, "nm51").unwrap(),
            max_hands,
        ),
    );
    let c = cfg(&|c| {
        c.seed = 5;
        c.players = 6;
        c.human = true;
        c.human_name = "Ada".into();
    });
    res.insert(
        "human".into(),
        run(
            &mut PracticeTournament::new(&nets["nm51-pro"], &c, "nm51-pro").unwrap(),
            max_hands,
        ),
    );
    let c = cfg(&|c| {
        c.seed = 9;
        c.players = 8;
        c.avg_bb = 14.0;
        c.hands_per_level = 6;
    });
    let lineup = [
        PracticeSeat {
            model: "nm51".into(),
            net: Some(&nets["nm51"]),
        },
        PracticeSeat {
            model: "nm51-pro".into(),
            net: Some(&nets["nm51-pro"]),
        },
        PracticeSeat {
            model: "You".into(),
            net: None,
        },
        PracticeSeat {
            model: "nm46".into(),
            net: Some(&nets["nm46"]),
        },
    ];
    res.insert(
        "lineup".into(),
        run(
            &mut PracticeTournament::lineup(&lineup, &c).unwrap(),
            max_hands,
        ),
    );
    let c = cfg(&|c| {
        c.seed = 11;
        c.players = 7;
        c.avg_bb = 12.0;
        c.bounty = 0.5;
        c.spread = 0.9;
    });
    res.insert(
        "bounty".into(),
        run(
            &mut PracticeTournament::new(&nets["nm30"], &c, "nm30").unwrap(),
            max_hands,
        ),
    );
    let c = cfg(&|c| {
        c.seed = 13;
        c.players = 2;
        c.avg_bb = 25.0;
    });
    res.insert(
        "headsup".into(),
        run(
            &mut PracticeTournament::new(&nets["nm51"], &c, "nm51").unwrap(),
            max_hands,
        ),
    );
    let mut mm = vec![];
    for (a, na) in &nets {
        for (b, nb) in &nets {
            mm.push(json!([a, b, practice_mismatch(na.info(), nb.info())]));
        }
    }
    res.insert("mismatch".into(), json!(mm));
    res.insert(
        "positions".into(),
        json!((2..=9).map(position_names).collect::<Vec<_>>()),
    );
    std::fs::write(
        &out,
        serde_json::to_string(&Value::Object(res)).unwrap() + "\n",
    )
    .expect("write");
    println!("done");
}
