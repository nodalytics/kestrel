//! The Rust side of the connector checks: the collusion read, opponent profiles and book, and the database, on the
//! hands tools/connectors_fixtures.py made, written as `kestrel_connectors_dump` writes them
//! (tools/compare_json.py compares the two).
//!   connectors_check --plan HANDS.json --dir EMPTY_DIR --dump OUT.json

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::{json, Map, Value};

use kestrel::connectors::behaviour::{soft_play, to_json};
use kestrel::connectors::opponents::{OpponentBook, SeenAction};
use kestrel::connectors::profile::{opponent_tilt, player_types, profile_vector};
use kestrel::connectors::store::{Spot, Store};

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(String::from))
        .collect()
}

/// o[a][b] = v, creating the objects on the way
fn put(o: &mut Map<String, Value>, a: &str, b: &str, c: &str, v: Value) {
    let x = o.entry(a).or_insert_with(|| json!({}));
    let y = x
        .as_object_mut()
        .unwrap()
        .entry(b)
        .or_insert_with(|| json!({}));
    y[c] = v;
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |k: &str| {
        args.iter()
            .position(|a| a == k)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let (Some(plan), Some(dir), Some(out)) = (arg("--plan"), arg("--dir"), arg("--dump")) else {
        eprintln!("usage: connectors_check --plan HANDS.json --dir EMPTY_DIR --dump OUT.json");
        std::process::exit(2);
    };
    let plan: Value =
        serde_json::from_str(&std::fs::read_to_string(&plan).expect("plan")).expect("plan json");
    let hands = plan["hands"].as_array().expect("hands");
    let mut o = Map::new();
    let plats = ["testplatform", "slumbot", "openpoker", "nowhere"];

    let tables: Vec<Value> = hands.iter().map(|h| h["table"].clone()).collect();
    let tp: Vec<Value> = hands
        .iter()
        .filter(|h| h["platform"] == "testplatform")
        .map(|h| h["table"].clone())
        .collect();
    o.insert(
        "soft_play".into(),
        to_json(&soft_play(&tables, "kestrel"), 0.05),
    );
    o.insert(
        "soft_play_tp".into(),
        to_json(&soft_play(&tp, "kestrel"), 0.2),
    );
    o.insert(
        "soft_play_none".into(),
        to_json(&soft_play(&[], "kestrel"), 0.05),
    );

    let store = Arc::new(Store::open(&format!("{dir}/k.db")).expect("store"));
    {
        let book = OpponentBook::new(&format!("{dir}/book.json"));
        book.set_store(Some(store.clone()));
        let mut snaps = vec![];
        let mut names = BTreeSet::new();
        for (i, h) in hands.iter().enumerate() {
            let acts: Vec<SeenAction> = h["acts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| SeenAction {
                    player: a["player"].as_str().unwrap().into(),
                    street: a["street"].as_i64().unwrap() as i32,
                    kind: a["kind"].as_str().unwrap().into(),
                })
                .collect();
            let shown: BTreeMap<String, Vec<String>> = h["shown"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), strs(v)))
                .collect();
            let players = strs(&h["players"]);
            names.extend(players.iter().cloned());
            book.record(
                h["platform"].as_str().unwrap(),
                &players,
                &acts,
                &shown,
                &strs(&h["board"]),
                "kestrel",
            );
            if i % 400 == 399 {
                snaps.push(book.platform("testplatform"));
            }
        }
        names.insert("nobody".to_string());
        o.insert("book_snaps".into(), Value::Array(snaps));
        o.insert("platforms".into(), book.platforms());
        for p in plats {
            let pl = book.platform(p);
            o.entry("platform").or_insert_with(|| json!({}))[p] = pl;
            for n in &names {
                let pj = book.player(p, n);
                let t = opponent_tilt(&pj);
                put(&mut o, "player", p, n, pj);
                put(&mut o, "hud", p, n, json!(book.hud(p, n)));
                put(&mut o, "similar", p, n, book.similar(p, n, 5, false, 30));
                put(&mut o, "similar_all", p, n, book.similar(p, n, 3, true, 10));
                put(&mut o, "tilt", p, n, json!([t.fold, t.call, t.raise]));
            }
        }
        book.flush();
    }
    {
        let again = OpponentBook::new(&format!("{dir}/book.json"));
        let mut rr = Map::new();
        for p in plats {
            rr.insert(p.into(), again.platform(p));
        }
        o.insert("reread".into(), Value::Object(rr));
    }
    o.insert(
        "types".into(),
        Value::Array(
            player_types()
                .iter()
                .map(|t| json!({"name": t.name, "about": t.about, "vector": profile_vector(&t.rates)}))
                .collect(),
        ),
    );

    let mut sid: BTreeMap<String, i64> = BTreeMap::new();
    for h in hands {
        let p = h["platform"].as_str().unwrap().to_string();
        if !sid.contains_key(&p) {
            let id = store
                .begin_session("session", &p, "nm51", "search", &format!("{dir}/out-{p}"))
                .unwrap();
            sid.insert(p.clone(), id);
        }
        let hid = store.add_hand(sid[&p], &h["record"]).unwrap();
        let spots: Vec<Spot> = h["spots"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| Spot {
                street: s["street"].as_i64().unwrap() as i32,
                pos: s["pos"].as_str().unwrap().into(),
                chose: s["chose"].as_str().unwrap().into(),
                vec: s["vec"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|x| x.as_f64().unwrap() as f32)
                    .collect(),
            })
            .collect();
        store.add_spots(hid, "nm51", &spots).unwrap();
    }
    let tp_id = sid["testplatform"];
    o.insert(
        "resume_same_id".into(),
        json!(
            store
                .begin_session(
                    "session",
                    "testplatform",
                    "x",
                    "y",
                    &format!("{dir}/out-testplatform")
                )
                .unwrap()
                == tp_id
        ),
    );
    o.insert(
        "session_no_dir".into(),
        json!(store
            .begin_session("practice", "practice", "nm51", "", "")
            .unwrap()),
    );
    store
        .end_session(sid["slumbot"], &json!({"hands": 1, "note": "done"}))
        .unwrap();
    o.insert("stats".into(), store.stats().unwrap());
    o.insert("sessions".into(), store.sessions(100, 0).unwrap());
    o.insert("sessions_page".into(), store.sessions(2, 1).unwrap());
    o.insert("hands_all".into(), store.hands(0, "", 50, 0).unwrap());
    o.insert(
        "hands_session".into(),
        store.hands(tp_id, "", 10, 5).unwrap(),
    );
    o.insert(
        "hands_slumbot".into(),
        store.hands(0, "slumbot", 20, 0).unwrap(),
    );
    let (all, me) = store.tables("").unwrap();
    o.insert("tables_all".into(), Value::Array(all));
    o.insert("tables_me".into(), json!(me));
    o.insert(
        "tables_openpoker".into(),
        Value::Array(store.tables("openpoker").unwrap().0),
    );
    let mut sim = vec![];
    for id in [1i64, 5, 40, 99999] {
        let (v, model) = store.spot_vec(id).unwrap().unwrap_or_default();
        sim.push(json!({"id": id, "model": model, "vec": v,
                        "similar": store.similar("nm51", &v, 10, id, 200000).unwrap(),
                        "similar3": store.similar("nm51", &v, 3, 0, 200000).unwrap(),
                        "other_model": store.similar("nm30", &v, 10, 0, 200000).unwrap()}));
    }
    o.insert("spots".into(), Value::Array(sim));
    let imp = format!("{dir}/imp-practice-1");
    std::fs::create_dir_all(&imp).unwrap();
    {
        let mut lines = String::new();
        for (i, h) in hands.iter().take(25).enumerate() {
            let mut r = h["record"].clone();
            if i % 3 == 0 {
                r.as_object_mut().unwrap().remove("connector");
            }
            lines += &format!("{r}\n");
            if i == 7 {
                lines += "not json\n";
            }
        }
        std::fs::write(format!("{imp}/hands.jsonl"), lines).unwrap();
        std::fs::write(
            format!("{imp}/summary.json"),
            json!({"hands": 25}).to_string(),
        )
        .unwrap();
    }
    o.insert("import".into(), json!(store.import_dir(&imp).unwrap()));
    o.insert(
        "import_again".into(),
        json!(store.import_dir(&imp).unwrap()),
    );
    o.insert(
        "import_missing".into(),
        json!(store.import_dir(&format!("{dir}/none")).unwrap()),
    );
    o.insert("stats_after".into(), store.stats().unwrap());
    o.insert("sessions_after".into(), store.sessions(3, 0).unwrap());
    std::fs::write(out, Value::Object(o).to_string()).unwrap();
}
