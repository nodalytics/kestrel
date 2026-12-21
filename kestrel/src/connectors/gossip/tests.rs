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
fn claim_and_decision_carry_no_cards() {
    // a claim: only which table we sit — no cards, no hand state, even when the JSON tries to smuggle them in
    let claim = json!({"platform": "acr", "table": "vidalia", "seat": 3,
                       "hole": ["Qs", "Qh"], "cards": ["Ah", "Kd"], "board": ["2c", "7d", "9h"]});
    let back = Body::from_json("claim", "acr/vidalia", &claim)
        .unwrap()
        .to_json();
    assert!(
        back.get("hole").is_none() && back.get("cards").is_none() && back.get("board").is_none()
    );
    assert_eq!(
        (
            back["platform"].as_str(),
            back["table"].as_str(),
            back["seat"].as_u64()
        ),
        (Some("acr"), Some("vidalia"), Some(3))
    );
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
fn claim_round_trips_and_is_bounded() {
    let good = json!({"platform": "acr", "table": "vidalia", "seat": 2});
    let b = Body::from_json("claim", "acr/vidalia", &good).unwrap();
    assert_eq!(b.kind(), "claim");
    assert!(
        b.replaceable(),
        "a claim keeps only the newest per node and table"
    );
    let j = b.to_json();
    assert_eq!(
        (
            j["platform"].as_str(),
            j["table"].as_str(),
            j["seat"].as_u64(),
            j["released"].as_bool()
        ),
        (Some("acr"), Some("vidalia"), Some(2), Some(false))
    );
    // the key must be platform/table
    assert!(Body::from_json("claim", "acr/other", &good).is_err());
    // an empty table, a slash in the platform (ambiguous key), a seat out of range
    assert!(Body::from_json(
        "claim",
        "acr/",
        &json!({"platform": "acr", "table": "", "seat": 0})
    )
    .is_err());
    assert!(Body::from_json("claim", "a/b/t", &json!({"platform": "a/b", "table": "t"})).is_err());
    assert!(Body::from_json(
        "claim",
        "acr/vidalia",
        &json!({"platform": "acr", "table": "vidalia", "seat": 99})
    )
    .is_err());
    // a body mutated past its bounds is refused by check too
    let Body::Claim(mut c) = b else {
        unreachable!()
    };
    c.seat = 200;
    assert!(Body::Claim(c).check("acr/vidalia").is_err());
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
fn a_fresh_claim_blocks_co_seating() {
    let d = tmp();
    let (a, b) = (open(&d, "a", FLEET, "", &[]), open(&d, "b", FLEET, "", &[]));
    a.claim_table("acr", "vidalia", 3).unwrap();
    let recs = a.missing(&[], 10).unwrap();
    assert_eq!(b.accept(&recs, false).unwrap().len(), 1);
    let now = now_ms();
    // b sees a's fresh claim on this exact table
    let seated = b.table_claimants_at("acr", "vidalia", now).unwrap();
    assert_eq!(seated.len(), 1);
    assert_eq!(seated[0].1, 3, "a's seat");
    assert_ne!(seated[0].0, b.node, "the claimant is a, not b");
    assert!(
        !b.may_seat_at("acr", "vidalia", now).unwrap(),
        "b must not co-seat"
    );
    // an exact-key match, not a prefix: vidalia2 is a different table
    assert!(b.may_seat_at("acr", "vidalia2", now).unwrap());
    assert!(b.may_seat_at("acr", "other", now).unwrap());
    // the caller's OWN claim never blocks itself
    assert!(
        a.table_claimants_at("acr", "vidalia", now)
            .unwrap()
            .is_empty(),
        "table_claimants excludes self"
    );
    // past the TTL the claim no longer counts
    assert!(b
        .table_claimants_at("acr", "vidalia", now + CLAIM_TTL_MS + 1)
        .unwrap()
        .is_empty());
    assert!(b
        .may_seat_at("acr", "vidalia", now + CLAIM_TTL_MS + 1)
        .unwrap());
    // a releases: b drops it even within the TTL
    a.release_table("acr", "vidalia").unwrap();
    let recs = a.missing(&b.digest().unwrap(), 10).unwrap();
    b.accept(&recs, false).unwrap();
    assert!(
        b.table_claimants_at("acr", "vidalia", now)
            .unwrap()
            .is_empty(),
        "a released the table"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn prune_claims_drops_released_and_expired() {
    let d = tmp();
    let a = open(&d, "a", FLEET, "", &[]);
    a.claim_table("acr", "keep", 1).unwrap();
    a.claim_table("acr", "gone", 2).unwrap();
    a.release_table("acr", "gone").unwrap(); // replaces the seated "gone" with a released one
    assert_eq!(a.records("claim", "", 10).unwrap().len(), 2);
    // released claims are pruned regardless of age
    assert_eq!(a.prune_claims(now_ms()).unwrap(), 1);
    let left = a.records("claim", "", 10).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["body"]["table"].as_str(), Some("keep"));
    // and the fresh seated one is pruned once it is past the TTL
    assert_eq!(a.prune_claims(now_ms() + CLAIM_TTL_MS + 1).unwrap(), 1);
    assert!(a.records("claim", "", 10).unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&d);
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

/// a claim record on `key` from a synthetic node (its own key pair), with a chosen on-the-wire timestamp
fn synth_claim(seed: u8, key: &str, at: i64, released: bool) -> Record {
    use ring::signature::{Ed25519KeyPair, KeyPair};
    let kp = Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).expect("a key");
    let mut public = [0u8; 32];
    public.copy_from_slice(kp.public_key().as_ref());
    let (platform, table) = key.split_once('/').unwrap();
    let body = Body::from_json(
        "claim",
        key,
        &json!({"platform": platform, "table": table, "seat": 1, "released": released}),
    )
    .unwrap();
    let mut r = Record {
        origin: node_of(&public),
        seq: 1,
        at,
        key: key.into(),
        body,
        public,
        sig: vec![],
    };
    r.sig = kp.sign(&r.signed_bytes()).as_ref().to_vec();
    r
}

#[test]
fn a_future_dated_claim_blocks_and_ages_out_from_receipt() {
    let d = tmp();
    let (a, b) = (open(&d, "a", FLEET, "", &[]), open(&d, "b", FLEET, "", &[]));
    // a claim from a whose on-the-wire timestamp is far in the FUTURE, signed by a, delivered to b
    let future = now_ms() + 10 * CLAIM_TTL_MS;
    let mut r = synth_claim(200, "acr/vidalia", future, false);
    r.origin = a.node;
    r.public = a.public;
    r.sig = a.signer.sign(&r.signed_bytes()).as_ref().to_vec();
    let recv = now_ms();
    assert_eq!(b.accept(std::slice::from_ref(&r), false).unwrap().len(), 1);
    // a future-dated claim must still BLOCK seating (fail closed), not be ignored as "over-skew"
    assert!(
        !b.may_seat_at("acr", "vidalia", recv).unwrap(),
        "a future-dated claim must still block"
    );
    assert_eq!(
        b.table_claimants_at("acr", "vidalia", recv).unwrap().len(),
        1
    );
    // but it ages out a TTL after RECEIPT, not from its inflated timestamp — never immortal
    let after = recv + CLAIM_TTL_MS + 2000;
    assert!(
        b.may_seat_at("acr", "vidalia", after).unwrap(),
        "must age out from receipt, not block forever"
    );
    // it is not deleted while still fresh, but is pruned once it has aged out from receipt
    assert_eq!(
        b.prune_claims(recv).unwrap(),
        0,
        "a fresh claim is not deleted"
    );
    assert_eq!(b.prune_claims(after).unwrap(), 1);
    assert!(b.records("claim", "", 10).unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_same_key_flood_cannot_open_the_gate() {
    let d = tmp();
    let (a, b) = (open(&d, "a", FLEET, "", &[]), open(&d, "b", FLEET, "", &[]));
    // a genuine claimant on the exact table
    a.claim_table("acr", "vidalia", 5).unwrap();
    b.accept(&a.missing(&[], 10).unwrap(), false).unwrap();
    // a flood of FUTURE-dated claims on the SAME exact key from many distinct nodes: if freshness were filtered in
    // Rust after a SQL LIMIT, these (newest `at`) would fill the window and the real claimant would be evicted
    let now = now_ms();
    for seed in 1..=130u8 {
        let r = synth_claim(seed, "acr/vidalia", now + 10 * CLAIM_TTL_MS, false);
        b.accept(std::slice::from_ref(&r), false).unwrap();
    }
    // the gate must stay CLOSED (fail closed when the fresh-claimant scan limit is hit)
    assert!(
        !b.may_seat_at("acr", "vidalia", now).unwrap(),
        "a same-key flood must not open the seating gate"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// a synthetic fleet Kestrel seated at `seat`: its signed claim on the table, its node id, and its signed answer to
/// the seat-challenge for `nonce`
fn synth_kestrel(
    seed: u8,
    platform: &str,
    table: &str,
    seat: u8,
    nonce: &[u8],
) -> (Record, Node, Vec<u8>) {
    use ring::signature::{Ed25519KeyPair, KeyPair};
    let kp = Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).expect("a key");
    let mut public = [0u8; 32];
    public.copy_from_slice(kp.public_key().as_ref());
    let key = format!("{platform}/{table}");
    let body = Body::from_json(
        "claim",
        &key,
        &json!({"platform": platform, "table": table, "seat": seat, "released": false}),
    )
    .unwrap();
    let mut r = Record {
        origin: node_of(&public),
        seq: 1,
        at: now_ms(),
        key,
        body,
        public,
        sig: vec![],
    };
    r.sig = kp.sign(&r.signed_bytes()).as_ref().to_vec();
    let csig = kp
        .sign(&super::seat_challenge(platform, table, seat, nonce))
        .as_ref()
        .to_vec();
    (r, node_of(&public), csig)
}

fn sync(from: &Gossip, to: &Gossip) {
    to.accept(&from.missing(&[], 1000).unwrap(), false).unwrap();
}

#[test]
fn the_seat_handshake_lets_the_lower_id_win() {
    let d = tmp();
    let (a, b) = (open(&d, "a", FLEET, "", &[]), open(&d, "b", FLEET, "", &[]));
    let (lo, hi) = if a.node < b.node { (&a, &b) } else { (&b, &a) };
    // both nodes claim the same table and exchange the claims
    lo.claim_table("acr", "t", 1).unwrap();
    hi.claim_table("acr", "t", 2).unwrap();
    sync(lo, hi);
    sync(hi, lo);
    // the higher id runs the handshake and YIELDS to the lower id (releases, does not seat)
    assert_eq!(
        hi.seat_table("acr", "t", 2, || {}).unwrap(),
        Seat::Taken(lo.node)
    );
    sync(hi, lo); // deliver hi's release
                  // the lower id runs the handshake and WINS
    assert_eq!(lo.seat_table("acr", "t", 1, || {}).unwrap(), Seat::Won);
    // co-seating is now impossible: lo holds it, and hi (released) does not block lo
    assert!(lo.table_claimants("acr", "t").unwrap().is_empty());
    sync(lo, hi);
    assert!(!hi.may_seat("acr", "t").unwrap(), "lo holds the table");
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
fn selfplay_is_refused_without_an_all_kestrel_proof() {
    let d = tmp();
    let me = open(&d, "me", FLEET, "", &[]);
    // the generic JSON path REFUSES the kind outright — a hole card cannot leak through the untrusted publish API
    assert!(
        Body::from_json(
            "selfplay",
            "acr/t",
            &json!({"platform":"acr","table":"t","players":["a","b"],
                    "hole":[["Ah","Ad"],["Kh","Kd"]]}),
        )
        .is_err(),
        "the generic path must never mint a self-play record"
    );
    // a table one of whose seats is NOT a claiming fleet Kestrel (e.g. a human) mints NO proof
    let nonce = [7u8; 16];
    let (claim, node1, sig1) = synth_kestrel(1, "acr", "t", 1, &nonce);
    me.accept(std::slice::from_ref(&claim), false).unwrap();
    let seats = vec![(1u8, node1, sig1), (2u8, me.node, vec![1, 2, 3])];
    let players = vec!["p1".to_string(), "p2".to_string()];
    assert!(
        me.prove_all_kestrel("acr", "t", &nonce, &seats, &players, now_ms())
            .is_none(),
        "a seat that is not a claiming Kestrel ⇒ no proof"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn an_all_kestrel_table_mints_a_proof_and_emits_full_info() {
    let d = tmp();
    let me = open(&d, "me", FLEET, "", &[]);
    let nonce = [5u8; 16];
    let (mut seats, mut players) = (vec![], vec![]);
    for (i, seed) in [11u8, 12, 13].iter().enumerate() {
        let seat = (i + 1) as u8;
        let (claim, node, sig) = synth_kestrel(*seed, "acr", "g1", seat, &nonce);
        me.accept(std::slice::from_ref(&claim), false).unwrap();
        seats.push((seat, node, sig));
        players.push(format!("seat{seat}"));
    }
    // every seat is a verified live Kestrel ⇒ a proof is minted ⇒ full-info emission is unlocked
    let proof = me
        .prove_all_kestrel("acr", "g1", &nonce, &seats, &players, now_ms())
        .expect("every seat a verified Kestrel ⇒ a proof");
    let cb = |s: &str| body::card_byte(s).unwrap();
    let hole = vec![
        [cb("Ah"), cb("Ad")],
        [cb("Kh"), cb("Kd")],
        [cb("Qh"), cb("Qd")],
    ];
    let seq = me
        .publish_selfplay(&proof, &hole, vec![], &[cb("2c"), cb("7d"), cb("9h")], &[])
        .unwrap();
    assert!(seq > 0);
    // the record carries ALL seats' hole cards — something no other kind can express
    let recs = me.records("selfplay", "", 10).unwrap();
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0]["body"]["hole"]["seat1"], json!(["Ah", "Ad"]));
    assert_eq!(recs[0]["body"]["hole"]["seat2"], json!(["Kh", "Kd"]));
    assert_eq!(recs[0]["body"]["hole"]["seat3"], json!(["Qh", "Qd"]));
    // a stale / wrong challenge nonce ⇒ the seat signatures no longer verify ⇒ no proof
    assert!(
        me.prove_all_kestrel("acr", "g1", &[9u8; 16], &seats, &players, now_ms())
            .is_none(),
        "a wrong challenge ⇒ no proof"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_claim_flood_cannot_evict_the_real_claimant() {
    let d = tmp();
    let (a, b) = (open(&d, "a", FLEET, "", &[]), open(&d, "b", FLEET, "", &[]));
    // the real claimant sits acr/vidalia
    a.claim_table("acr", "vidalia", 7).unwrap();
    // then floods many DISTINCT tables whose keys all share that prefix, published later (newer `at`)
    std::thread::sleep(Duration::from_millis(3));
    for i in 0..120 {
        a.claim_table("acr", &format!("vidalia-{i}"), 0).unwrap();
    }
    b.accept(&a.missing(&[], 100_000).unwrap(), false).unwrap();
    // matched by EXACT key, not prefix + a scan limit: the flood cannot push the real claimant out of view
    let now = now_ms();
    let seated = b.table_claimants_at("acr", "vidalia", now).unwrap();
    assert_eq!(
        seated.len(),
        1,
        "the real claimant must still be seen through the flood"
    );
    assert_eq!(seated[0].1, 7);
    assert!(
        !b.may_seat_at("acr", "vidalia", now).unwrap(),
        "b must not co-seat a flooded-but-claimed table"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn one_node_cannot_flood_claims_past_the_cap() {
    let d = tmp();
    let a = open(&d, "a", FLEET, "", &[]);
    for i in 0..MAX_CLAIM_KEYS {
        a.claim_table("acr", &format!("t{i}"), 0).unwrap();
    }
    let n = a.records("claim", "", 1_000_000).unwrap().len();
    assert_eq!(n, MAX_CLAIM_KEYS as usize);
    // one more DISTINCT table is refused
    assert!(
        a.claim_table("acr", "overflow", 0).is_err(),
        "past the per-node claim cap"
    );
    assert_eq!(a.records("claim", "", 1_000_000).unwrap().len(), n);
    // refreshing or releasing an EXISTING claim is always allowed (it adds no distinct key)
    assert!(a.claim_table("acr", "t0", 1).is_ok());
    assert!(a.release_table("acr", "t0").is_ok());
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
