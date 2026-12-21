use super::*;
use std::time::Instant;

const FLEET: &[u8] = b"k0123456789abcdef0123456789abcdef";

fn tmp() -> PathBuf {
    let d = std::env::temp_dir().join(format!("kestrel-gossip-test-{}", hex(&random::<6>())));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn open(dir: &Path, name: &str, key: &[u8], listen: &str, peers: &[String]) -> Arc<Gossip> {
    Gossip::open(Config {
        key: key.to_vec(),
        listen: listen.into(),
        peers: peers.to_vec(),
        peers_file: String::new(),
        advertise: String::new(),
        db: dir.join(format!("{name}.db")).display().to_string(),
        node_key: dir.join(format!("{name}.node-key")).display().to_string(),
        models: dir.join(format!("{name}-models")).display().to_string(),
        interval: Duration::from_millis(300),
    })
    .unwrap()
}

/// a Kestrel listening on 127.0.0.1, started
fn up(dir: &Path, name: &str, key: &[u8], peers: &[String]) -> Arc<Gossip> {
    let g = open(dir, name, key, "127.0.0.1:0", peers);
    g.start();
    g
}

fn addr(g: &Gossip) -> String {
    g.local_addr().unwrap().to_string()
}

fn until(ms: u64, mut f: impl FnMut() -> bool) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(ms) {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

fn idea(title: &str) -> Value {
    json!({"title": title, "text": "t"})
}

#[test]
fn hole_cards_cannot_be_expressed() {
    let hand = json!({"platform": "p", "players": ["a", "b"],
                      "actions": [{"player": "a", "street": 0, "kind": "raise"}],
                      "shown": {"b": ["Ah", "Kd"]}, "board": ["2c", "7d", "9h"],
                      "hole": ["Qs", "Qh"], "my_cards": ["Qs", "Qh"], "decision": "raise"});
    let b = Body::from_json("calibration", "p", &hand).unwrap();
    let back = b.to_json();
    assert!(
        back.get("hole").is_none()
            && back.get("my_cards").is_none()
            && back.get("decision").is_none()
    );
    assert_eq!(back["shown"]["b"], json!(["Ah", "Kd"]));
    assert_eq!(back["actions"][0]["player"], "a");
    let mut h = hand.clone();
    h["shown"] = json!({"z": ["Ah", "Kd"]});
    assert!(
        Body::from_json("calibration", "p", &h).is_err(),
        "a player not at the table"
    );
    h["shown"] = json!({"b": ["Ah", "XX"]});
    assert!(
        Body::from_json("calibration", "p", &h).is_err(),
        "not a card"
    );
    assert!(Body::from_json("hand_in_play", "x", &json!({})).is_err());
    let p = Body::from_json(
        "profile",
        "p/b",
        &json!({"hands": 9, "vpip_n": 3, "hole": ["Ah", "Kd"]}),
    )
    .unwrap();
    assert!(p.to_json().get("hole").is_none());
    assert_eq!(p.to_json()["hands"], 9);
    // a body made by hand, past the bounds, is refused on the way in too
    let Body::Calibration(mut c) = b else {
        unreachable!()
    };
    c.board = vec![60];
    assert!(Body::Calibration(c).check("p").is_err());
}

#[test]
fn decision_and_pools_carry_no_cards() {
    // a decision: our own play, buckets and numbers — never cards
    let dec = json!({"model": "nm51", "version": "1", "bucket": "btn-3bet", "street": 0,
                     "legal": [0, 2, 4], "chose": 4, "mix": [100, 300, 9600], "ev_mbb": [-500, 100, 1200],
                     "think_ms": 12, "act_ms": 40,
                     "hole": ["Qs", "Qh"], "cards": ["Ah"], "board": ["2c"]});
    let back = Body::from_json("decision", "nm51/1/btn-3bet", &dec)
        .unwrap()
        .to_json();
    assert!(
        back.get("hole").is_none() && back.get("cards").is_none() && back.get("board").is_none()
    );
    assert_eq!(back["chose"].as_u64(), Some(4));
    // population + range_set are aggregate pools: coarse buckets and numbers, never cards
    let pop = json!({"hands": 50, "vpip_n": 20, "hole": ["Qs", "Qh"], "board": ["2c"]});
    let back = Body::from_json("population", "acr/nl50/anon", &pop)
        .unwrap()
        .to_json();
    assert!(
        back.get("hole").is_none() && back.get("board").is_none() && back.get("cards").is_none()
    );
    assert_eq!(back["hands"].as_u64(), Some(50));
    let rs = json!({"bucket": "acr/nl50", "version": 1, "window_s": 3600,
                    "grid": [9000, 1000], "hole": ["Qs"], "board": ["2c"]});
    let back = Body::from_json("range_set", "acr/nl50@1", &rs)
        .unwrap()
        .to_json();
    assert!(
        back.get("hole").is_none() && back.get("board").is_none() && back.get("cards").is_none()
    );
    assert_eq!(back["grid"], json!([9000, 1000]));
}

#[test]
fn decision_round_trips_and_is_bounded() {
    let good = json!({"model": "nm51", "version": "1", "bucket": "btn-3bet", "street": 2,
                      "legal": [0, 2, 4], "chose": 2, "mix": [1000, 5000, 4000], "ev_mbb": [-200, 50, 300],
                      "think_ms": 15, "act_ms": 33, "outcome_mbb": 450, "have_outcome": true});
    let b = Body::from_json("decision", "nm51/1/btn-3bet", &good).unwrap();
    assert_eq!(b.kind(), "decision");
    assert!(!b.replaceable(), "decisions are kept, not replaced");
    let j = b.to_json();
    assert_eq!(j["model"].as_str(), Some("nm51"));
    assert_eq!(j["chose"].as_u64(), Some(2));
    assert_eq!(j["mix"], json!([1000, 5000, 4000]));
    assert_eq!(j["ev_mbb"], json!([-200, 50, 300]));
    assert_eq!(j["outcome_mbb"].as_i64(), Some(450));
    // the key must be model/version/bucket
    assert!(Body::from_json("decision", "nm51/1/other", &good).is_err());
    // chose must be a legal option
    let mut bad = good.clone();
    bad["chose"] = json!(1);
    assert!(
        Body::from_json("decision", "nm51/1/btn-3bet", &bad).is_err(),
        "chose not in legal"
    );
    // a legal action index out of range
    let mut bad = good.clone();
    bad["legal"] = json!([0, 9]);
    assert!(
        Body::from_json("decision", "nm51/1/btn-3bet", &bad).is_err(),
        "action kind out of range"
    );
    // mix length must match legal
    let mut bad = good.clone();
    bad["mix"] = json!([1, 2]);
    assert!(
        Body::from_json("decision", "nm51/1/btn-3bet", &bad).is_err(),
        "mix length"
    );
    // a bad model name, and a slash in version that would break the key
    assert!(Body::from_json(
        "decision",
        "/1/x",
        &json!({"model": "", "version": "1", "bucket": "x"})
    )
    .is_err());
    assert!(Body::from_json(
        "decision",
        "nm51/1/2/x",
        &json!({"model": "nm51", "version": "1/2", "bucket": "x", "legal": [0], "chose": 0})
    )
    .is_err());
}

#[test]
fn a_decision_is_published_and_kept() {
    let d = tmp();
    let a = open(&d, "a", FLEET, "", &[]);
    let dec = |bucket: &str| {
        json!({"model": "nm51", "version": "1", "bucket": bucket, "street": 0, "legal": [0, 4],
               "chose": 4, "mix": [2000, 8000], "ev_mbb": [-100, 500], "think_ms": 10, "act_ms": 20})
    };
    a.publish_decision(&dec("btn")).unwrap();
    a.publish_decision(&dec("btn")).unwrap(); // same bucket: kept, not replaced
    a.publish_decision(&dec("co")).unwrap();
    assert_eq!(a.records("decision", "", 10).unwrap().len(), 3);
    let btn = a.records("decision", "nm51/1/btn", 10).unwrap();
    assert_eq!(btn.len(), 2);
    assert!(btn.iter().all(|r| r["key"].as_str() == Some("nm51/1/btn")));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn selfplay_is_a_full_information_corpus() {
    let d = tmp();
    let me = open(&d, "me", FLEET, "", &[]);
    // the generic JSON path mints it like any other kind; the bounds are checked on the way in
    let rec = json!({"platform": "acr", "table": "t", "players": ["a", "b"],
                      "hole": {"a": ["Ah", "Ad"], "b": ["Kh", "Kd"]},
                      "actions": [{"player": "a", "street": 0, "kind": "raise"}],
                      "board": ["2c", "7d", "9h"]});
    let b = Body::from_json("selfplay", "acr/t", &rec).unwrap();
    assert_eq!(b.kind(), "selfplay");
    assert!(!b.replaceable(), "self-play hands are kept, not replaced");
    let back = b.to_json();
    assert_eq!(back["hole"]["a"], json!(["Ah", "Ad"]));
    assert_eq!(back["actions"][0]["player"], "a");
    // a seat with no pair, a name not at the table, or a card that is not one, is refused
    assert!(Body::from_json(
        "selfplay", "acr/t",
        &json!({"platform": "acr", "table": "t", "players": ["a", "b"], "hole": {"a": ["Ah", "Ad"]}})
    ).is_err(), "a seat without a pair");
    assert!(Body::from_json(
        "selfplay", "acr/t",
        &json!({"platform": "acr", "table": "t", "players": ["a", "b"], "hole": {"z": ["Ah", "Ad"], "b": ["Kh", "Kd"]}})
    ).is_err(), "a player not at the table");
    assert!(Body::from_json(
        "selfplay", "acr/t",
        &json!({"platform": "acr", "table": "t", "players": ["a", "b"], "hole": {"a": ["Ah", "XX"], "b": ["Kh", "Kd"]}})
    ).is_err(), "not a card");
    // a body made by hand, past the bounds, is refused on the way in too
    let Body::Selfplay(mut s) = b else {
        unreachable!()
    };
    s.board = vec![60];
    assert!(Body::Selfplay(s).check("acr/t").is_err());
    // the typed publisher emits it the same way; hands are kept, not replaced
    let cb = |s: &str| body::card_byte(s).unwrap();
    let hole = vec![[cb("Ah"), cb("Ad")], [cb("Kh"), cb("Kd")]];
    let names = ["a".to_string(), "b".to_string()];
    me.publish_selfplay(
        "acr",
        "t",
        &names,
        &hole,
        vec![],
        &[cb("2c"), cb("7d")],
        &[],
    )
    .unwrap();
    me.publish_selfplay(
        "acr",
        "t",
        &names,
        &hole,
        vec![],
        &[cb("2c"), cb("7d")],
        &[],
    )
    .unwrap();
    let recs = me.records("selfplay", "", 10).unwrap();
    assert_eq!(recs.len(), 2, "self-play hands are kept");
    assert_eq!(recs[0]["body"]["hole"]["a"], json!(["Ah", "Ad"]));
    // and a peer receives it over the wire like any other record
    let peer = open(&d, "peer", FLEET, "", &[]);
    peer.accept(&me.missing(&[], 10).unwrap(), false).unwrap();
    assert_eq!(peer.records("selfplay", "", 10).unwrap().len(), 2);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn population_pools_across_origins_with_decay() {
    let d = tmp();
    let (me, a, b) = (
        open(&d, "me", FLEET, "", &[]),
        open(&d, "a", FLEET, "", &[]),
        open(&d, "b", FLEET, "", &[]),
    );
    let n = body::COUNTS.len();
    let (mut ca, mut cb) = (vec![0u64; n], vec![0u64; n]);
    ca[0] = 100; // 100 hands from a
    cb[0] = 40; //  40 hands from b
    let bucket = "acr/nl50/spin3/anon-pool";
    a.publish_population(bucket, &ca).unwrap();
    b.publish_population(bucket, &cb).unwrap();
    me.accept(&a.missing(&[], 10).unwrap(), false).unwrap();
    me.accept(&b.missing(&[], 10).unwrap(), false).unwrap();
    // fresh: the fleet value is the full sum over origins. Each origin's record is stamped at
    // publish and read a moment later, so the value has already decayed by the test's own elapsed
    // time; the tolerance covers that (even seconds of CI jitter stay well under it) while still
    // distinguishing the summed 140 from max(100) or mean(70). A tight 1e-6 here flaked on slow
    // runners (>~27 ms elapsed exceeds it).
    let now = now_ms();
    let pooled = me.pooled_population(bucket, now).unwrap();
    assert_eq!(pooled.len(), n);
    assert!((pooled[0] - 140.0).abs() < 1e-2, "fresh = full sum");
    // read one half-life later: every origin's weight is exp(-1), so the sum decays with it
    let later = now + super::POOL_HALF_LIFE_MS as i64;
    let decayed = me.pooled_population(bucket, later).unwrap();
    assert!(
        (decayed[0] - 140.0 * (-1f64).exp()).abs() < 0.5,
        "one half-life old ≈ 1/e of the sum"
    );
    // a bucket nobody pooled is empty
    assert!(me.pooled_population("nobody", now).unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_range_set_pools_the_latest_version() {
    let d = tmp();
    let (me, a, b) = (
        open(&d, "me", FLEET, "", &[]),
        open(&d, "a", FLEET, "", &[]),
        open(&d, "b", FLEET, "", &[]),
    );
    let bucket = "acr/nl50";
    // an older version 1 from a, then version 2 from both a and b
    a.publish_range_set(bucket, 1, 3600, &[9000, 1000]).unwrap();
    a.publish_range_set(bucket, 2, 3600, &[8000, 2000]).unwrap();
    b.publish_range_set(bucket, 2, 3600, &[6000, 4000]).unwrap();
    me.accept(&a.missing(&[], 10).unwrap(), false).unwrap();
    me.accept(&b.missing(&[], 10).unwrap(), false).unwrap();
    // the latest version (2) wins; v1 is ignored; fresh → equal weights → mean of a@2 and b@2
    let pooled = me.pooled_range_set(bucket, now_ms()).unwrap().unwrap();
    assert!((pooled[0] - 7000.0).abs() < 1.0);
    assert!((pooled[1] - 3000.0).abs() < 1.0);
    // a bucket nobody published is None
    assert!(me.pooled_range_set("nope", now_ms()).unwrap().is_none());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_member_cannot_speak_for_another() {
    let d = tmp();
    let (a, b, c) = (
        open(&d, "a", FLEET, "", &[]),
        open(&d, "b", FLEET, "", &[]),
        open(&d, "c", FLEET, "", &[]),
    );
    a.publish("idea", "1", &idea("a's")).unwrap();
    let real = a.missing(&[], 10).unwrap()[0].clone();
    let sign =
        |who: &Gossip, r: &mut Record| r.sig = who.signer.sign(&r.signed_bytes()).as_ref().to_vec();
    let mut forged = real.clone();
    forged.seq = 2;
    forged.body = Body::from_json("idea", "1", &idea("not a's")).unwrap();
    // c's key under a's id
    let mut f1 = forged.clone();
    f1.public = c.public;
    sign(&c, &mut f1);
    // a's key, c's signature
    let mut f2 = forged.clone();
    sign(&c, &mut f2);
    // a's real record with its body changed
    let mut f3 = real.clone();
    f3.body = Body::from_json("idea", "1", &idea("changed")).unwrap();
    assert_eq!(b.accept(&[f1, f2, f3], false).unwrap().len(), 0);
    assert!(b.records("idea", "", 10).unwrap().is_empty());
    assert_eq!(b.accept(&[real], false).unwrap().len(), 1);
    // the id is the key's, and survives a restart
    let id = a.node;
    a.stop();
    drop(a);
    assert_eq!(open(&d, "a", FLEET, "", &[]).node, id);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_push_must_follow_on() {
    let d = tmp();
    let (a, b) = (open(&d, "a", FLEET, "", &[]), open(&d, "b", FLEET, "", &[]));
    for i in 0..3 {
        a.publish("idea", &format!("{i}"), &idea("x")).unwrap();
    }
    let all = a.missing(&[], 10).unwrap();
    // the third, pushed alone, would hide the first two: refused, and the digest brings them in order later
    assert_eq!(b.accept(&all[2..], true).unwrap().len(), 0);
    assert_eq!(b.accept(&all[..1], true).unwrap().len(), 1);
    assert_eq!(b.accept(&all, false).unwrap().len(), 2);
    assert_eq!(a.digest().unwrap(), b.digest().unwrap());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn two_kestrels_converge_through_digests() {
    let d = tmp();
    let (a, b) = (open(&d, "a", FLEET, "", &[]), open(&d, "b", FLEET, "", &[]));
    for i in 0..1200 {
        a.publish("idea", &format!("i{i}"), &idea(&format!("idea {i}")))
            .unwrap();
    }
    a.publish("health", "health", &json!({"version": "1"}))
        .unwrap();
    a.publish("health", "health", &json!({"version": "2"}))
        .unwrap(); // replaces the first
    loop {
        let give = a.missing(&b.digest().unwrap(), BATCH).unwrap();
        if give.is_empty() {
            break;
        }
        b.accept(&give, false).unwrap();
    }
    assert_eq!(a.digest().unwrap(), b.digest().unwrap());
    assert_eq!(b.records("idea", "", 5000).unwrap().len(), 1200);
    let h = b.records("health", "", 10).unwrap();
    assert_eq!((h.len(), h[0]["body"]["version"].as_str()), (1, Some("2")));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn records_are_compact() {
    let d = tmp();
    let a = open(&d, "a", FLEET, "", &[]);
    let hand = json!({"platform": "p", "players": ["alice", "bob", "carol"],
                      "actions": [{"player": "alice", "street": 0, "kind": "raise"},
                                  {"player": "bob", "street": 0, "kind": "call"},
                                  {"player": "carol", "street": 0, "kind": "fold"}],
                      "shown": {"bob": ["Ah", "Kd"]}, "board": ["2c", "7d", "9h", "Ts", "Jc"]});
    a.publish("calibration", "p", &hand).unwrap();
    let r = &a.missing(&[], 1).unwrap()[0];
    let bin = postcard::to_stdvec(r).unwrap().len();
    let as_json = record_json(r).to_string().len() + 64 * 2 + 32 * 2; // with its key and signature in hex
    assert!(bin * 2 < as_json, "{bin} bytes binary, {as_json} as JSON");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn over_quic_pushes_relay_and_outsiders_are_refused() {
    let d = tmp();
    let a = up(&d, "a", FLEET, &[]);
    let b = up(&d, "b", FLEET, &[addr(&a)]);
    let c = up(&d, "c", FLEET, &[addr(&b)]); // reaches a only through b, until it learns a's address
    let x = up(
        &d,
        "x",
        b"another key, not the fleet's 0123456789",
        &[addr(&a), addr(&b)],
    );
    assert!(until(5000, || a.peer_count() >= 1
        && b.peer_count() >= 2
        && c.peer_count() >= 1));
    // event-driven: what a publishes reaches c, through b, in milliseconds
    let events = Arc::new(Mutex::new(vec![]));
    let ev = events.clone();
    c.set_event_sink(Some(Box::new(move |e| lock(&ev).push(e))));
    let t0 = Instant::now();
    a.publish("idea", "fast", &idea("fold more on wet boards"))
        .unwrap();
    assert!(
        until(2000, || !c.records("idea", "", 10).unwrap().is_empty()),
        "the push did not reach c"
    );
    let took = t0.elapsed();
    assert!(took < Duration::from_millis(500), "{took:?}");
    assert!(lock(&events)
        .iter()
        .any(|e| e["event"] == "record" && e["key"] == "fast"));
    // a live event: everyone gets it once, nothing stored
    a.live("table", &json!({"status": "finished", "bb_100": 4.2}))
        .unwrap();
    assert!(until(2000, || lock(&events)
        .iter()
        .any(|e| e["event"] == "live" && e["data"]["bb_100"] == 4.2)));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        lock(&events)
            .iter()
            .filter(|e| e["event"] == "live")
            .count(),
        1,
        "delivered once"
    );
    // the outsider: refused by both, given nothing
    assert_eq!(x.peer_count(), 0);
    assert!(x.records("idea", "", 10).unwrap().is_empty());
    let fleet = x.fleet().unwrap();
    assert!(fleet["dials"]
        .as_array()
        .unwrap()
        .iter()
        .all(|d| !d["error"].as_str().unwrap().is_empty()));
    for g in [&a, &b, &c, &x] {
        g.stop();
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_full_information_hand_reaches_the_fleet() {
    let d = tmp();
    let a = up(&d, "a", FLEET, &[]);
    let b = up(&d, "b", FLEET, &[addr(&a)]);
    assert!(until(5000, || a.peer_count() >= 1 && b.peer_count() >= 1));
    // two Kestrels at one table are the fleet: the finished hand they sat goes out in full, and the peer gets it
    let cb = |s: &str| body::card_byte(s).unwrap();
    let hole = vec![[cb("Ah"), cb("Kd")], [cb("Qs"), cb("Qh")]];
    let names = vec!["hero".to_string(), "villain".to_string()];
    a.publish_selfplay(
        "acr",
        "vidalia",
        &names,
        &hole,
        vec![body::Act {
            player: 0,
            street: 0,
            kind: 4,
        }],
        &[cb("2c"), cb("7d"), cb("9h")],
        &[],
    )
    .unwrap();
    assert!(
        until(2000, || b.records("selfplay", "", 10).unwrap().len() == 1),
        "the full-information hand did not reach b"
    );
    let got = &b.records("selfplay", "", 10).unwrap()[0];
    assert_eq!(got["body"]["hole"]["hero"], json!(["Ah", "Kd"]));
    assert_eq!(got["body"]["hole"]["villain"], json!(["Qs", "Qh"]));
    assert_eq!(got["body"]["board"], json!(["2c", "7d", "9h"]));
    for g in [&a, &b] {
        g.stop();
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_model_comes_over_its_own_stream() {
    let d = tmp();
    let a = up(&d, "a", FLEET, &[]);
    let b = up(&d, "b", FLEET, &[addr(&a)]);
    // a tiny model, installed on a
    let src = d.join("pkg/tiny");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("w.bin"), vec![7u8; 300_000]).unwrap();
    let sha = crate::core::models::sha256_file(&src.join("w.bin")).unwrap();
    std::fs::write(
        src.join("model.json"),
        format!(r#"{{"name": "tiny", "version": "1", "files": {{"w.bin": "{sha}"}}}}"#),
    )
    .unwrap();
    let pkg = d.join("tiny.tar.gz");
    assert!(std::process::Command::new("tar")
        .args([
            "-czf",
            &pkg.to_string_lossy(),
            "-C",
            &d.join("pkg").to_string_lossy(),
            "tiny"
        ])
        .status()
        .unwrap()
        .success());
    let psha = crate::core::models::sha256_file(&pkg).unwrap();
    std::fs::write(d.join("tiny.tar.gz.sha256"), format!("{psha}\n")).unwrap();
    crate::core::models::install_model(&pkg, &d.join("a-models")).unwrap();
    for m in installed_models(&d.join("a-models")) {
        a.publish("model", m["name"].as_str().unwrap(), &m).unwrap();
    }
    a.publish("health", "health", &json!({"addr": addr(&a)}))
        .unwrap();
    assert!(until(5000, || !b
        .records("model", "", 10)
        .unwrap()
        .is_empty()));
    let into = d.join("b-installed");
    b.install_model(&a.node_hex(), "tiny", &into).unwrap();
    assert!(crate::core::models::verify_model(&into.join("tiny")).verified);
    assert!(b.install_model(&a.node_hex(), "none", &into).is_err());
    a.stop();
    b.stop();
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_peers_file_lists_hosts_and_comments() {
    let text = "# the fleet\nhost-a:8795\n\n  host-b:8795   # the second\nhost-c:1, host-d:2\n";
    assert_eq!(
        parse_peers(text),
        ["host-a:8795", "host-b:8795", "host-c:1", "host-d:2"]
    );
    assert!(parse_peers("# nobody yet\n").is_empty());
}

#[test]
fn a_peer_added_to_the_file_is_dialled_without_a_restart() {
    let d = tmp();
    let a = up(&d, "a", FLEET, &[]);
    let file = d.join("peers.txt");
    std::fs::write(&file, "# no one yet\n").unwrap();
    let b = Gossip::open(Config {
        key: FLEET.to_vec(),
        listen: "127.0.0.1:0".into(),
        peers: vec![],
        peers_file: file.display().to_string(),
        advertise: String::new(),
        db: d.join("b.db").display().to_string(),
        node_key: d.join("b.node-key").display().to_string(),
        models: d.join("b-models").display().to_string(),
        interval: Duration::from_millis(300),
    })
    .unwrap();
    b.start();
    assert!(
        !until(800, || b.peer_count() > 0),
        "b dialled with an empty file"
    );
    std::fs::write(&file, format!("# a, added while b runs\n{}\n", addr(&a))).unwrap();
    assert!(until(5000, || b.peer_count() >= 1 && a.peer_count() >= 1));
    a.publish("idea", "via-file", &idea("found through the file"))
        .unwrap();
    assert!(until(2000, || !b
        .records("idea", "", 10)
        .unwrap()
        .is_empty()));
    // a file that cannot be read at the start is an error, not an empty fleet
    let missing = Gossip::open(Config {
        key: FLEET.to_vec(),
        listen: String::new(),
        peers: vec![],
        peers_file: d.join("no-such-file").display().to_string(),
        advertise: String::new(),
        db: d.join("m.db").display().to_string(),
        node_key: d.join("m.node-key").display().to_string(),
        models: d.join("m-models").display().to_string(),
        interval: Duration::from_millis(300),
    });
    assert!(missing.is_err());
    a.stop();
    b.stop();
}

/// an in-play envelope: the emitter's own two cards, named by its own platform id
fn inplay_ev(table: &str, hand: &str, id: &str, cards: &[&str]) -> Value {
    json!({"platform": "p", "table": table, "hand": hand, "id": id, "cards": cards})
}

#[test]
fn inplay_envelope_is_validated() {
    let ok = inplay_ev("t-1", "h-1", "kestrel", &["Ah", "Kd"]);
    assert_eq!(
        inplay_envelope(&ok).map(|(k, id, c)| (k.table, k.hand, id, c)),
        Some((
            "t-1".into(),
            "h-1".into(),
            "kestrel".into(),
            ["Ah".to_string(), "Kd".to_string()]
        ))
    );
    for (why, v) in [
        (
            "no platform",
            json!({"table": "t", "hand": "h", "id": "a", "cards": ["Ah", "Kd"]}),
        ),
        ("empty table", inplay_ev("", "h", "a", &["Ah", "Kd"])),
        (
            "no hand",
            json!({"platform": "p", "table": "t", "id": "a", "cards": ["Ah", "Kd"]}),
        ),
        (
            "no id",
            json!({"platform": "p", "table": "t", "hand": "h", "cards": ["Ah", "Kd"]}),
        ),
        (
            "one card",
            json!({"platform": "p", "table": "t", "hand": "h", "id": "a", "cards": ["Ah"]}),
        ),
        (
            "three cards",
            json!({"platform": "p", "table": "t", "hand": "h", "id": "a", "cards": ["Ah", "Kd", "Qs"]}),
        ),
        (
            "a bad card",
            json!({"platform": "p", "table": "t", "hand": "h", "id": "a", "cards": ["Ah", "Xz"]}),
        ),
        (
            "the same card twice",
            json!({"platform": "p", "table": "t", "hand": "h", "id": "a", "cards": ["Ah", "Ah"]}),
        ),
        (
            "cards not a list",
            json!({"platform": "p", "table": "t", "hand": "h", "id": "a", "cards": "AhKd"}),
        ),
    ] {
        assert!(inplay_envelope(&v).is_none(), "{why}");
    }
}

#[test]
fn inplay_inbox_keeps_hands_by_table_and_hand() {
    let d = tmp();
    let a = up(&d, "a", FLEET, &[]);
    let b = up(&d, "b", FLEET, &[addr(&a)]);
    assert!(until(5000, || a.peer_count() >= 1 && b.peer_count() >= 1));
    // two Kestrels share a table: both hands land in the peer's inbox under the same key
    a.live(
        INPLAY_TOPIC,
        &inplay_ev("t-1", "h-1", "kestrel-a", &["Ah", "Kd"]),
    )
    .unwrap();
    a.live(
        INPLAY_TOPIC,
        &inplay_ev("t-1", "h-1", "kestrel-b", &["Qs", "Qh"]),
    )
    .unwrap();
    // and another table, another hand: neither leaks into the first
    a.live(
        INPLAY_TOPIC,
        &inplay_ev("t-2", "h-1", "kestrel-c", &["2c", "7d"]),
    )
    .unwrap();
    a.live(
        INPLAY_TOPIC,
        &inplay_ev("t-1", "h-2", "kestrel-a", &["3c", "4d"]),
    )
    .unwrap();
    let k = |table: &str, hand: &str| InPlayKey {
        platform: "p".into(),
        table: table.into(),
        hand: hand.into(),
    };
    assert!(
        until(2000, || b.inplay(&k("t-1", "h-1")).len() == 2
            && b.inplay(&k("t-2", "h-1")).len() == 1
            && b.inplay(&k("t-1", "h-2")).len() == 1),
        "the in-play hands did not reach b"
    );
    assert_eq!(b.inplay(&k("t-1", "h-1"))["kestrel-a"], ["Ah", "Kd"]);
    assert_eq!(b.inplay(&k("t-1", "h-1"))["kestrel-b"], ["Qs", "Qh"]);
    assert_eq!(b.inplay(&k("t-2", "h-1"))["kestrel-c"], ["2c", "7d"]);
    assert_eq!(b.inplay(&k("t-1", "h-2"))["kestrel-a"], ["3c", "4d"]);
    assert!(b.inplay(&k("t-1", "h-3")).is_empty(), "no such hand");
    assert!(b.inplay(&k("t-9", "h-1")).is_empty(), "no such table");
    // a bad envelope is dropped, not stored
    a.live(INPLAY_TOPIC, &inplay_ev("t-1", "h-4", "bad", &["Ah"]))
        .unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(b.inplay(&k("t-1", "h-4")).is_empty());
    // the emitter's own inbox does not echo its own hand back to it
    assert!(a.inplay(&k("t-1", "h-1")).is_empty());
    a.stop();
    b.stop();
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn inplay_events_reach_the_fleet_within_the_gate() {
    // in play means now: the publish-to-inbox round trip is measured, and it must stay in the low ms
    let d = tmp();
    let a = up(&d, "a", FLEET, &[]);
    let b = up(&d, "b", FLEET, &[addr(&a)]);
    assert!(until(5000, || a.peer_count() >= 1 && b.peer_count() >= 1));
    let gate_ms = 50;
    for round in 0..5u64 {
        let hand = format!("h-{round}");
        let k = InPlayKey {
            platform: "p".into(),
            table: "t-1".into(),
            hand: hand.clone(),
        };
        let t0 = Instant::now();
        a.live(
            INPLAY_TOPIC,
            &inplay_ev("t-1", &hand, "kestrel-a", &["Ah", "Kd"]),
        )
        .unwrap();
        assert!(
            until(2000, || b.inplay(&k).contains_key("kestrel-a")),
            "round {round}: the hand did not reach b in 2 s"
        );
        let ms = t0.elapsed().as_millis();
        println!("    in-play round {round}: publish to inbox in {ms} ms");
        assert!(
            ms < gate_ms as u128,
            "round {round}: {ms} ms is past the {gate_ms} ms gate"
        );
    }
    a.stop();
    b.stop();
    let _ = std::fs::remove_dir_all(&d);
}
