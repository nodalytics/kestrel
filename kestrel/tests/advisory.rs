//! Advisory mode end to end against a fake structured platform in this process: the decision event carries the raw
//! reads, every stretch without advice says why, and no move is ever sent.

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{model, pack, s};
use kestrel::connectors::connector::load_connector;
use kestrel::connectors::session::{run_ninemax_session, OnEvent, SessionPlan};
use kestrel::core::buckets::buckets_init;
use kestrel::core::net::Net;
use serde_json::{json, Value};

fn state(hand: Value, tracker: &str, to_act: bool, finished: bool) -> Value {
    json!({
        "hand": hand, "tracker": tracker, "button": "1", "to_act": to_act, "finished": finished,
        "hole": ["As", "Kd"], "board": [], "sb": 10, "bb": 20,
        "players": [
            {"id": "1", "stack": 500, "bet": 0, "in_hand": true, "start_stack": 500},
            {"id": "2", "stack": 490, "bet": 10, "in_hand": true, "start_stack": 500},
            {"id": "3", "stack": 480, "bet": 20, "in_hand": true, "start_stack": 500}
        ],
        "numbers": {"pot": {"value": 30, "text": "30", "reliable": true}},
        "actions": []
    })
}

/// serves the states in order (the last one again after that) and records every request path
fn platform(states: Vec<Value>) -> (u16, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").expect("a port for the platform");
    let port = l.local_addr().unwrap().port();
    let paths = Arc::new(Mutex::new(vec![]));
    let seen = paths.clone();
    let next = AtomicUsize::new(0);
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            let _ = c.set_read_timeout(Some(Duration::from_secs(10)));
            let mut got = vec![];
            let mut buf = [0u8; 4096];
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                match c.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => got.extend_from_slice(&buf[..n]),
                }
            }
            let head = String::from_utf8_lossy(&got).into_owned();
            let path = head.split(' ').nth(1).unwrap_or("").to_string();
            let body = if path == "/state" {
                let k = next.fetch_add(1, Ordering::SeqCst).min(states.len() - 1);
                states[k].to_string()
            } else {
                "{}".to_string()
            };
            seen.lock().unwrap().push(path);
            let r = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = c.write_all(r.as_bytes());
        }
    });
    (port, paths)
}

/// observe one session over `states` with these extra `fields` entries: its events, request paths and log dir
fn observe(
    tag: &str,
    states: Vec<Value>,
    extra_fields: &str,
) -> (Vec<Value>, Vec<String>, std::path::PathBuf) {
    let (port, paths) = platform(states);
    let dir = std::env::temp_dir().join(format!(
        "kestrel-advisory-test-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("fake.yaml");
    std::fs::write(
        &file,
        format!(
            "name: fake-advisory\ncodec: structured\n\
             game: {{variant: nlhe, players: 3, format: tournament}}\n\
             transport: {{base_url: \"http://127.0.0.1:{port}/\", rate_limit_per_s: 0, poll_ms: 1}}\n\
             routes:\n  state: {{method: GET, path: state}}\n\
             \x20 act: {{method: POST, path: act, request: {{body: {{move: \"${{action}}\"}}}}}}\n\
             flow: {{start: state, state: state, act: act}}\n\
             fields: {{me: {{value: \"1\"}}, hand: /hand, hole: /hole, board: /board, button: /button, \
             to_act: /to_act, finished: /finished, {extra_fields}\
             players: {{at: /players, items: {{id: /id, stack: /start_stack}}}}, \
             actions: {{at: /actions, items: {{player: /player, street: /street, kind: /kind, to: /to}}}}}}\n\
             answer: {{actions: {{fold: fold, check: check, call: call, raise: raise}}, amount: to}}\n"
        ),
    )
    .unwrap();
    let spec = load_connector(&s(&file)).expect("the fake connector loads");
    buckets_init(&pack()).expect("the data pack");
    let net = Net::load(&s(&model("nm25"))).expect("nm25");
    let plan = SessionPlan {
        out_dir: s(&dir),
        observe: true,
        model: "nm25".into(),
        ..SessionPlan::default()
    };
    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sink = events.clone();
    let on_event: OnEvent = Arc::new(move |e| sink.lock().unwrap().push(e));
    run_ninemax_session(&spec, &plan, &net, None, None, Some(on_event)).expect("the session runs");
    let events = events.lock().unwrap().clone();
    let paths = paths.lock().unwrap().clone();
    (events, paths, dir)
}

/// one actionable frame as the desktop reader leaves it when the client shows no blinds (no `sb`/`bb` keys), with
/// what the tracker reported, then the end
fn blindless(tracker_blinds: Value) -> Vec<Value> {
    let mut actionable = state(json!("1"), "new_hand", true, false);
    let o = actionable.as_object_mut().unwrap();
    o.remove("sb");
    o.remove("bb");
    o.insert("tracker_blinds".into(), tracker_blinds);
    vec![
        actionable.clone(), // flow.start reads this one
        actionable,
        state(Value::Null, "no_hand", false, true),
    ]
}

fn decision(events: &[Value]) -> &Value {
    events
        .iter()
        .find(|e| e["type"] == "decision")
        .unwrap_or_else(|| panic!("no decision: {events:?}"))
}

#[test]
fn the_tracker_s_blinds_reach_the_model_when_no_field_maps_them() {
    let states = blindless(json!({"sb": 10.0, "bb": 20.0}));
    let (events, paths, dir) = observe("tracked", states, "");
    let d = decision(&events);
    assert_eq!(d["error"], json!(""), "{d}");
    assert!(!d["options"].as_array().unwrap().is_empty(), "{d}");
    assert_eq!(d["reads"]["sb"], json!(10.0));
    assert_eq!(d["reads"]["bb"], json!(20.0));
    assert!(!paths.iter().any(|p| p == "/act"), "{paths:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_tracker_s_blinds_are_preferred_over_mapped_fields() {
    let mut states = blindless(json!({"sb": 10.0, "bb": 20.0}));
    for st in &mut states {
        st["sb"] = json!(1);
        st["bb"] = json!(2);
    }
    let (events, _, dir) = observe("preferred", states, "sb: /sb, bb: /bb, ");
    let d = decision(&events);
    assert_eq!(d["reads"]["sb"], json!(10.0), "{d}");
    assert_eq!(d["reads"]["bb"], json!(20.0), "{d}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn no_blind_is_invented_when_neither_the_tracker_nor_a_field_has_one() {
    let (events, _, dir) = observe("unknown", blindless(Value::Null), "");
    let d = decision(&events);
    assert_eq!(d["error"], json!("no big blind"), "{d}");
    assert_eq!(d["reads"]["sb"], json!(0.0));
    assert_eq!(d["reads"]["bb"], json!(0.0));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn advice_carries_the_reads_and_nothing_is_sent() {
    let actionable = state(json!("1"), "new_hand", true, false);
    let (port, paths) = platform(vec![
        state(Value::Null, "failed", true, false), // flow.start reads this one
        state(Value::Null, "failed", true, false),
        state(Value::Null, "failed", true, false),
        state(json!("1"), "new_hand", false, false),
        actionable.clone(),
        actionable,
        state(Value::Null, "no_hand", false, true),
    ]);
    let dir = std::env::temp_dir().join(format!("kestrel-advisory-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("fake.yaml");
    std::fs::write(
        &file,
        format!(
            "name: fake-advisory\ncodec: structured\n\
             game: {{variant: nlhe, players: 3, format: tournament}}\n\
             transport: {{base_url: \"http://127.0.0.1:{port}/\", rate_limit_per_s: 0, poll_ms: 1}}\n\
             routes:\n  state: {{method: GET, path: state}}\n\
             \x20 act: {{method: POST, path: act, request: {{body: {{move: \"${{action}}\"}}}}}}\n\
             flow: {{start: state, state: state, act: act}}\n\
             fields: {{me: {{value: \"1\"}}, hand: /hand, hole: /hole, board: /board, button: /button, \
             to_act: /to_act, finished: /finished, sb: /sb, bb: /bb, \
             players: {{at: /players, items: {{id: /id, stack: /start_stack}}}}, \
             actions: {{at: /actions, items: {{player: /player, street: /street, kind: /kind, to: /to}}}}}}\n\
             answer: {{actions: {{fold: fold, check: check, call: call, raise: raise}}, amount: to}}\n"
        ),
    )
    .unwrap();
    let spec = load_connector(&s(&file)).expect("the fake connector loads");
    buckets_init(&pack()).expect("the data pack");
    let net = Net::load(&s(&model("nm25"))).expect("nm25");
    let plan = SessionPlan {
        out_dir: s(&dir),
        observe: true,
        model: "nm25".into(),
        ..SessionPlan::default()
    };
    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sink = events.clone();
    let on_event: OnEvent = Arc::new(move |e| sink.lock().unwrap().push(e));
    run_ninemax_session(&spec, &plan, &net, None, None, Some(on_event)).expect("the session runs");

    let events = events.lock().unwrap();
    let decisions: Vec<&Value> = events.iter().filter(|e| e["type"] == "decision").collect();
    assert_eq!(decisions.len(), 1, "{events:?}");
    let reads = &decisions[0]["reads"];
    assert_eq!(reads["hole"], json!(["As", "Kd"]), "{decisions:?}");
    assert_eq!(reads["numbers"]["pot"]["reliable"], json!(true));
    assert_eq!(reads["players"][1]["bet"], json!(10));
    assert_eq!(reads["pot"], json!(30));
    assert!(reads["pot_bb"].as_f64().is_some(), "{reads}");
    assert_eq!(decisions[0]["error"], json!(""));

    let reasons: Vec<&str> = events
        .iter()
        .filter(|e| e["type"] == "waiting")
        .map(|e| e["reason"].as_str().unwrap())
        .collect();
    assert_eq!(
        reasons.len(),
        3,
        "once per change, not once per poll: {reasons:?}"
    );
    assert!(
        reasons[0].contains("chip reconciliation failed"),
        "{reasons:?}"
    );
    assert!(reasons[1].contains("not our turn"), "{reasons:?}");
    assert!(reasons[2].contains("already advised"), "{reasons:?}");

    let log = std::fs::read_to_string(dir.join("observe.jsonl")).expect("observe.jsonl");
    let rec: Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    assert_eq!(rec["reads"], *reads);

    let paths = paths.lock().unwrap();
    assert!(
        !paths.iter().any(|p| p == "/act"),
        "a move was sent: {paths:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
