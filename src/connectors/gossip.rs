//! Gossip between Kestrels that share a fleet key (docs/gossip.md): health, opponent profiles, installed models,
//! finished hands for calibration, and ideas. Records are numbered per Kestrel; peers swap digests and send each other
//! what the other lacks. Nothing about a hand in play is ever shared: every kind has a fixed set of fields, checked on
//! the way in and out, and the only cards in any of them are the ones shown at showdown.

use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// records a peer gets in one answer, and pushes in one request
const BATCH: i64 = 500;
/// a record's body, as JSON text
const MAX_BODY: usize = 64 * 1024;
/// how far a signed request's clock may be from ours, in seconds; nonces are remembered twice as long
const SKEW_S: i64 = 300;
/// calibration hands and ideas kept per Kestrel
const KEEP: i64 = 100_000;
/// a model download
const MAX_MODEL: u64 = 256 << 20;
/// how far a record's seq may run ahead of the last one held from its Kestrel: one forged near i64::MAX would
/// otherwise shut out that Kestrel's real records for good
const MAX_JUMP: i64 = 1_000_000;

pub const HEADER: &str = "X-Kestrel-Gossip";

pub struct Config {
    /// the fleet key's bytes (the key file's text)
    pub key: Vec<u8>,
    /// peers to start from: base addresses such as http://host:8790
    pub peers: Vec<String>,
    /// this Kestrel's own address as the others reach it; empty: others never call it
    pub advertise: String,
    pub db: String,
    /// this Kestrel's own secret (owner-only, made when missing): its signing key and so its node id
    pub node_key: String,
    pub interval: Duration,
}

#[derive(Clone, Default)]
struct Peer {
    node: String,
    last_ok_ms: i64,
    last_error: String,
}

struct Inner {
    db: Connection,
    nonces: HashMap<String, i64>,
    peers: BTreeMap<String, Peer>,
    /// profiles already published: key -> hands, so only changed ones go out
    published: HashMap<String, i64>,
}

pub struct Gossip {
    /// the first 8 bytes of SHA-256 of the public key, in hex: a record under this id is signed by its key
    pub node: String,
    signer: Ed25519KeyPair,
    public: String,
    advertise: String,
    seeds: Vec<String>,
    interval: Duration,
    key: hmac::Key,
    inner: Mutex<Inner>,
    agent: ureq::Agent,
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

fn random_hex(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    SystemRandom::new()
        .fill(&mut b)
        .expect("the system's random source");
    hex(&b)
}

/// the fleet key from its file: at least 32 characters of text (kestreld gossip key makes 40 hex digits)
pub fn load_key(file: &str) -> Result<Vec<u8>, String> {
    let t = std::fs::read_to_string(file).map_err(|e| format!("gossip key {file}: {e}"))?;
    let t = t.trim();
    if t.len() < 32 {
        return Err(format!("gossip key {file}: at least 32 characters"));
    }
    Ok(t.as_bytes().to_vec())
}

fn db_err(e: rusqlite::Error) -> String {
    format!("gossip database: {e}")
}

/// user_version 2: records carry their Kestrel's public key and signature (version 1, unsigned, is dropped)
const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS records (
    origin TEXT NOT NULL, seq INTEGER NOT NULL, kind TEXT NOT NULL, key TEXT NOT NULL, at INTEGER NOT NULL,
    body TEXT NOT NULL, pub TEXT NOT NULL, sig TEXT NOT NULL, PRIMARY KEY (origin, seq));
CREATE INDEX IF NOT EXISTS records_kind ON records (kind, key);
-- the highest seq seen per Kestrel: it survives replaced and pruned records
CREATE TABLE IF NOT EXISTS digest (origin TEXT PRIMARY KEY, seq INTEGER NOT NULL);
"#;

// ---- what each kind may hold ----

fn text(v: &Value, max: usize) -> Option<String> {
    v.as_str()
        .filter(|s| s.len() <= max && !s.chars().any(char::is_control))
        .map(String::from)
}

fn card(v: &Value) -> Option<String> {
    let s = v.as_str()?;
    let b = s.as_bytes();
    (b.len() == 2 && b"23456789TJQKA".contains(&b[0]) && b"cdhs".contains(&b[1]))
        .then(|| s.to_string())
}

fn cards(v: &Value, max: usize) -> Option<Vec<Value>> {
    let a = v.as_array().filter(|a| a.len() <= max)?;
    a.iter().map(|c| card(c).map(Value::String)).collect()
}

fn int(v: &Value) -> Option<i64> {
    v.as_i64().filter(|x| *x >= 0)
}

/// the profile counts kept (the opponent book's, opponents.rs to_json)
const COUNTS: [&str; 17] = [
    "hands",
    "vpip_n",
    "pfr_n",
    "threebet_n",
    "threebet_chances",
    "cbet_folds",
    "cbet_faced",
    "aggressive",
    "passive",
    "saw_flop",
    "showdown",
    "preshove_n",
    "preshove_chances",
    "bet_shown_n",
    "bluff_shown_n",
    "open_bets_n",
    "open_chances",
];

const ACTIONS: [&str; 6] = ["fold", "check", "call", "bet", "raise", "allin"];

fn model_name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// a record's body reduced to its kind's fields, or why it is refused. Run on everything received and everything
/// published, so a field this code does not know (a hole card, a hand in play) never enters or leaves
pub fn clean(kind: &str, key: &str, body: &Value) -> Result<Value, String> {
    let bad = |what: &str| Err(format!("gossip {kind}: {what}"));
    if key.is_empty() || key.len() > 200 || key.chars().any(char::is_control) {
        return bad("bad key");
    }
    let Some(o) = body.as_object() else {
        return bad("the body is not an object");
    };
    let mut out = Map::new();
    match kind {
        "health" => {
            for f in ["version", "name"] {
                if let Some(s) = o.get(f).and_then(|v| text(v, 64)) {
                    out.insert(f.into(), s.into());
                }
            }
            if let Some(a) = o.get("addr").and_then(|v| text(v, 200)) {
                if !(a.starts_with("http://") || a.starts_with("https://")) {
                    return bad("addr must be http:// or https://");
                }
                out.insert("addr".into(), a.into());
            }
            for f in ["tables", "playing", "uptime_s", "hands"] {
                if let Some(x) = o.get(f).and_then(int) {
                    out.insert(f.into(), x.into());
                }
            }
            if let Some(m) = o.get("models").and_then(Value::as_array) {
                let names: Vec<Value> = m
                    .iter()
                    .filter_map(|v| v.as_str().filter(|s| model_name_ok(s)))
                    .take(200)
                    .map(|s| s.into())
                    .collect();
                out.insert("models".into(), names.into());
            }
        }
        "profile" => {
            if !key.contains('/') {
                return bad("the key is platform/player");
            }
            for f in COUNTS {
                if let Some(x) = o.get(f).and_then(int) {
                    out.insert(f.into(), x.into());
                }
            }
            let mut shown = vec![];
            for s in o
                .get("shown")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .take(20)
            {
                let (Some(c), Some(b)) = (
                    s.get("cards").and_then(|c| cards(c, 2)),
                    s.get("board").and_then(|b| cards(b, 5)),
                ) else {
                    return bad("a shown hand is cards and board");
                };
                shown.push(json!({"cards": c, "board": b}));
            }
            out.insert("shown".into(), shown.into());
        }
        "model" => {
            let (Some(name), Some(sha)) = (
                o.get("name").and_then(Value::as_str),
                o.get("sha256").and_then(Value::as_str),
            ) else {
                return bad("needs name and sha256");
            };
            if !model_name_ok(name) || name != key {
                return bad("bad model name");
            }
            if sha.len() != 64 || unhex(sha).is_none() {
                return bad("sha256 is 64 hex digits");
            }
            out.insert("name".into(), name.into());
            out.insert("sha256".into(), sha.to_ascii_lowercase().into());
            if let Some(v) = o.get("version").and_then(|v| text(v, 32)) {
                out.insert("version".into(), v.into());
            }
            if let Some(x) = o.get("size").and_then(int) {
                out.insert("size".into(), x.into());
            }
        }
        "calibration" => {
            let player = |v: &Value| text(v, 64).filter(|s| !s.is_empty());
            let platform = o.get("platform").and_then(|v| text(v, 64));
            if platform.as_deref() != Some(key) {
                return bad("the key is the platform");
            }
            let Some(players) = o
                .get("players")
                .and_then(Value::as_array)
                .filter(|a| a.len() <= 10)
                .and_then(|a| a.iter().map(player).collect::<Option<Vec<_>>>())
            else {
                return bad("players: up to 10 names");
            };
            let mut acts = vec![];
            for a in o
                .get("actions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .take(400)
            {
                let (Some(p), Some(st), Some(k)) = (
                    a.get("player").and_then(player),
                    a.get("street").and_then(int).filter(|s| *s <= 3),
                    a.get("kind")
                        .and_then(Value::as_str)
                        .filter(|k| ACTIONS.contains(k)),
                ) else {
                    return bad("an action is player, street 0-3 and kind");
                };
                acts.push(json!({"player": p, "street": st, "kind": k}));
            }
            let mut shown = Map::new();
            for (p, c) in o
                .get("shown")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                let (Some(p), Some(c)) = (player(&json!(p)), cards(c, 2).filter(|c| c.len() == 2))
                else {
                    return bad("shown: a player's two cards");
                };
                if !players.contains(&p) {
                    return bad("shown: a player not at the table");
                }
                shown.insert(p, c.into());
            }
            let Some(board) = o.get("board").map_or(Some(vec![]), |b| cards(b, 5)) else {
                return bad("board: up to five cards");
            };
            out.insert("platform".into(), key.into());
            out.insert("players".into(), players.into());
            out.insert("actions".into(), acts.into());
            out.insert("shown".into(), shown.into());
            out.insert("board".into(), board.into());
        }
        "idea" => {
            let (Some(title), Some(t)) = (
                o.get("title")
                    .and_then(|v| text(v, 200))
                    .filter(|s| !s.trim().is_empty()),
                o.get("text")
                    .and_then(Value::as_str)
                    .filter(|s| s.len() <= 16_000),
            ) else {
                return bad("needs a title (up to 200 characters) and text (up to 16,000)");
            };
            out.insert("title".into(), title.into());
            out.insert("text".into(), t.into());
            let tags: Vec<Value> = o
                .get("tags")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|t| text(t, 32))
                .take(10)
                .map(Value::from)
                .collect();
            out.insert("tags".into(), tags.into());
            if let Some(by) = o.get("by").and_then(|v| text(v, 64)) {
                out.insert("by".into(), by.into());
            }
        }
        _ => return bad("unknown kind"),
    }
    let v = Value::Object(out);
    if v.to_string().len() > MAX_BODY {
        return bad("the body is too large");
    }
    Ok(v)
}

fn appended(kind: &str) -> bool {
    kind == "calibration" || kind == "idea"
}

/// a node id from its public key
fn node_of(public: &[u8]) -> String {
    hex(&ring::digest::digest(&ring::digest::SHA256, public).as_ref()[..8])
}

/// what a record's signature covers: every field, the body as the exact text signed
fn record_message(origin: &str, seq: i64, kind: &str, key: &str, at: i64, body: &str) -> Vec<u8> {
    format!("kestrel-gossip-record\n{origin}\n{seq}\n{kind}\n{key}\n{at}\n{body}").into_bytes()
}

fn node_ok(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Gossip {
    pub fn open(cfg: Config) -> Result<Gossip, String> {
        if let Some(dir) = Path::new(&cfg.db)
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
        {
            let _ = std::fs::create_dir_all(dir);
        }
        let db = Connection::open(&cfg.db).map_err(db_err)?;
        db.busy_timeout(Duration::from_secs(5)).map_err(db_err)?;
        db.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))
            .map_err(db_err)?;
        db.execute_batch("PRAGMA synchronous = NORMAL;")
            .map_err(db_err)?;
        let version: i64 = db
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(db_err)?;
        if version < 2 {
            db.execute_batch("DROP TABLE IF EXISTS records; DROP TABLE IF EXISTS digest;")
                .map_err(db_err)?;
        }
        db.execute_batch(SCHEMA).map_err(db_err)?;
        db.execute_batch("PRAGMA user_version = 2;")
            .map_err(db_err)?;
        let secret = crate::connectors::server::secret_file(&cfg.node_key)?;
        let seed = ring::digest::digest(
            &ring::digest::SHA256,
            format!("kestrel-gossip-node\n{secret}").as_bytes(),
        );
        let signer = Ed25519KeyPair::from_seed_unchecked(seed.as_ref())
            .map_err(|_| "gossip: cannot make this Kestrel's signing key".to_string())?;
        let public = hex(signer.public_key().as_ref());
        let node = node_of(signer.public_key().as_ref());
        db.execute(
            "INSERT INTO meta (k, v) VALUES ('node', ?1) ON CONFLICT (k) DO UPDATE SET v = ?1",
            params![node],
        )
        .map_err(db_err)?;
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(Duration::from_secs(120)))
            .build()
            .new_agent();
        let seeds = cfg
            .peers
            .iter()
            .map(|p| p.trim_end_matches('/').to_string())
            .collect();
        Ok(Gossip {
            node,
            signer,
            public,
            advertise: cfg.advertise.trim_end_matches('/').to_string(),
            seeds,
            interval: cfg.interval,
            key: hmac::Key::new(hmac::HMAC_SHA256, &cfg.key),
            inner: Mutex::new(Inner {
                db,
                nonces: HashMap::new(),
                peers: BTreeMap::new(),
                published: HashMap::new(),
            }),
            agent,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ---- signatures ----

    fn request_message(method: &str, path: &str, t: i64, nonce: &str, body: &[u8]) -> Vec<u8> {
        let mut m = format!("req\n{method}\n{path}\n{t}\n{nonce}\n").into_bytes();
        m.extend_from_slice(body);
        m
    }

    fn response_message(path: &str, nonce: &str, body: &[u8]) -> Vec<u8> {
        let mut m = format!("res\n{path}\n{nonce}\n").into_bytes();
        m.extend_from_slice(body);
        m
    }

    /// the header for a request: t=<unix seconds>;n=<nonce>;s=<signature>, and the nonce (to check the answer)
    pub fn sign_request(&self, method: &str, path: &str, body: &[u8]) -> (String, String) {
        let t = now_ms() / 1000;
        let n = random_hex(16);
        let s = hmac::sign(&self.key, &Self::request_message(method, path, t, &n, body));
        (format!("t={t};n={n};s={}", hex(s.as_ref())), n)
    }

    pub fn sign_response(&self, path: &str, nonce: &str, body: &[u8]) -> String {
        format!(
            "s={}",
            hex(hmac::sign(&self.key, &Self::response_message(path, nonce, body)).as_ref())
        )
    }

    fn field<'a>(header: &'a str, name: &str) -> Option<&'a str> {
        header.split(';').find_map(|p| {
            p.trim()
                .strip_prefix(name)
                .and_then(|r| r.strip_prefix('='))
        })
    }

    /// a peer's request: signed with the fleet key, within SKEW_S of our clock, and its nonce never seen. Ok(nonce)
    pub fn check_request(
        &self,
        method: &str,
        path: &str,
        header: &str,
        body: &[u8],
    ) -> Result<String, String> {
        let (Some(t), Some(n), Some(s)) = (
            Self::field(header, "t").and_then(|t| t.parse::<i64>().ok()),
            Self::field(header, "n").filter(|n| n.len() == 32),
            Self::field(header, "s").and_then(unhex),
        ) else {
            return Err("unsigned".into());
        };
        let now = now_ms() / 1000;
        if (now - t).abs() > SKEW_S {
            return Err("the request's time is too far from ours".into());
        }
        hmac::verify(
            &self.key,
            &Self::request_message(method, path, t, n, body),
            &s,
        )
        .map_err(|_| "bad signature".to_string())?;
        let mut g = self.lock();
        g.nonces.retain(|_, at| now - *at <= 2 * SKEW_S);
        if g.nonces.insert(n.to_string(), now).is_some() {
            return Err("a replayed request".into());
        }
        Ok(n.to_string())
    }

    fn check_response(
        &self,
        path: &str,
        nonce: &str,
        header: &str,
        body: &[u8],
    ) -> Result<(), String> {
        let s = Self::field(header, "s")
            .and_then(unhex)
            .ok_or("an unsigned answer")?;
        hmac::verify(&self.key, &Self::response_message(path, nonce, body), &s)
            .map_err(|_| "an answer with a bad signature".to_string())
    }

    // ---- records ----

    pub fn digest(&self) -> Result<BTreeMap<String, i64>, String> {
        let g = self.lock();
        let mut st =
            g.db.prepare("SELECT origin, seq FROM digest")
                .map_err(db_err)?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(db_err)?;
        rows.collect::<Result<_, _>>().map_err(db_err)
    }

    /// one record, received or our own: kept if it is newer than what we hold from its Kestrel; Ok(kept)
    fn insert(db: &Connection, r: &Value) -> Result<bool, String> {
        let origin = r["origin"]
            .as_str()
            .filter(|o| node_ok(o))
            .ok_or("a record's origin")?;
        let seq = r["seq"]
            .as_i64()
            .filter(|s| *s > 0)
            .ok_or("a record's seq")?;
        let kind = r["kind"].as_str().ok_or("a record's kind")?;
        let key = r["key"].as_str().ok_or("a record's key")?;
        let at = r["at"].as_i64().ok_or("a record's time")?;
        // the body is the exact text its Kestrel signed; it must already be clean, nothing dropped
        let text = r["body"]
            .as_str()
            .filter(|t| t.len() <= MAX_BODY)
            .ok_or("a record's body")?;
        let body: Value = serde_json::from_str(text).map_err(|_| "a record's body is not JSON")?;
        if clean(kind, key, &body)? != body {
            return Err(format!("gossip {kind}: fields outside its kind"));
        }
        let public = r["pub"]
            .as_str()
            .and_then(unhex)
            .filter(|p| p.len() == 32)
            .ok_or("a record's public key")?;
        if node_of(&public) != origin {
            return Err("a record whose key is not its origin's".into());
        }
        let sig = r["sig"]
            .as_str()
            .and_then(unhex)
            .ok_or("an unsigned record")?;
        UnparsedPublicKey::new(&ED25519, &public)
            .verify(&record_message(origin, seq, kind, key, at, text), &sig)
            .map_err(|_| "a record with a bad signature".to_string())?;
        let have: i64 = db
            .query_row(
                "SELECT seq FROM digest WHERE origin = ?1",
                params![origin],
                |x| x.get(0),
            )
            .optional()
            .map_err(db_err)?
            .unwrap_or(0);
        if seq <= have {
            return Ok(false);
        }
        if seq > have + MAX_JUMP {
            return Err("a record's seq jumps too far ahead".into());
        }
        db.execute(
            "INSERT INTO digest (origin, seq) VALUES (?1, ?2) ON CONFLICT (origin) DO UPDATE SET seq = ?2",
            params![origin, seq],
        )
        .map_err(db_err)?;
        if appended(kind) {
            if seq % 1000 == 0 {
                db.execute(
                    "DELETE FROM records WHERE origin = ?1 AND kind = ?2 AND seq NOT IN \
                     (SELECT seq FROM records WHERE origin = ?1 AND kind = ?2 ORDER BY seq DESC LIMIT ?3)",
                    params![origin, kind, KEEP],
                )
                .map_err(db_err)?;
            }
        } else {
            db.execute(
                "DELETE FROM records WHERE origin = ?1 AND kind = ?2 AND key = ?3",
                params![origin, kind, key],
            )
            .map_err(db_err)?;
        }
        db.execute(
            "INSERT INTO records (origin, seq, kind, key, at, body, pub, sig) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![origin, seq, kind, key, at, text, hex(&public), hex(&sig)],
        )
        .map_err(db_err)?;
        Ok(true)
    }

    /// a record of our own
    pub fn publish(&self, kind: &str, key: &str, body: &Value) -> Result<i64, String> {
        let body = clean(kind, key, body)?;
        let g = self.lock();
        let seq: i64 =
            g.db.query_row(
                "SELECT seq FROM digest WHERE origin = ?1",
                params![self.node],
                |x| x.get(0),
            )
            .optional()
            .map_err(db_err)?
            .unwrap_or(0)
                + 1;
        let (at, text) = (now_ms(), body.to_string());
        let sig = self
            .signer
            .sign(&record_message(&self.node, seq, kind, key, at, &text));
        let r = json!({"origin": self.node, "seq": seq, "kind": kind, "key": key, "at": at, "body": text,
                       "pub": self.public, "sig": hex(sig.as_ref())});
        Self::insert(&g.db, &r)?;
        Ok(seq)
    }

    /// records received from a peer; Ok(how many were new)
    pub fn accept(&self, records: &Value) -> Result<usize, String> {
        let list = records.as_array().ok_or("records must be a list")?;
        if list.len() as i64 > BATCH {
            return Err(format!("at most {BATCH} records at a time"));
        }
        let mut g = self.lock();
        let tx = g.db.transaction().map_err(db_err)?;
        let mut n = 0;
        for r in list {
            if r["origin"] == self.node.as_str() {
                continue; // our own records come only from us
            }
            // one bad record is refused alone: the rest of the batch is still good
            if let Ok(true) = Self::insert(&tx, r) {
                n += 1;
            }
        }
        tx.commit().map_err(db_err)?;
        Ok(n)
    }

    /// up to BATCH records a peer with digest `theirs` lacks, oldest first for each Kestrel
    pub fn missing(&self, theirs: &BTreeMap<String, i64>) -> Result<Vec<Value>, String> {
        let mine = self.digest()?;
        let g = self.lock();
        let mut out = vec![];
        for (origin, &seq) in &mine {
            let have = theirs.get(origin).copied().unwrap_or(0);
            if seq <= have {
                continue;
            }
            let left = BATCH - out.len() as i64;
            if left <= 0 {
                break;
            }
            let mut st = g
                .db
                .prepare(
                    "SELECT origin, seq, kind, key, at, body, pub, sig FROM records WHERE origin = ?1 \
                     AND seq > ?2 ORDER BY seq LIMIT ?3",
                )
                .map_err(db_err)?;
            let rows = st
                .query_map(params![origin, have, left], |r| {
                    Ok(
                        json!({"origin": r.get::<_, String>(0)?, "seq": r.get::<_, i64>(1)?,
                              "kind": r.get::<_, String>(2)?, "key": r.get::<_, String>(3)?,
                              "at": r.get::<_, i64>(4)?, "body": r.get::<_, String>(5)?,
                              "pub": r.get::<_, String>(6)?, "sig": r.get::<_, String>(7)?}),
                    )
                })
                .map_err(db_err)?;
            for r in rows {
                out.push(r.map_err(db_err)?);
            }
        }
        Ok(out)
    }

    /// the records of a kind (and key prefix), newest first: [{origin, seq, key, at, body}]
    pub fn records(&self, kind: &str, key_prefix: &str, limit: i64) -> Result<Vec<Value>, String> {
        let g = self.lock();
        let mut st = g
            .db
            .prepare(
                "SELECT origin, seq, key, at, body FROM records WHERE kind = ?1 AND substr(key, 1, length(?2)) = ?2 \
                 ORDER BY at DESC, origin, seq DESC LIMIT ?3",
            )
            .map_err(db_err)?;
        let rows = st
            .query_map(params![kind, key_prefix, limit], |r| {
                Ok(json!({"origin": r.get::<_, String>(0)?, "seq": r.get::<_, i64>(1)?, "key": r.get::<_, String>(2)?,
                          "at": r.get::<_, i64>(3)?,
                          "body": serde_json::from_str::<Value>(&r.get::<_, String>(4)?).unwrap_or(Value::Null)}))
            })
            .map_err(db_err)?;
        rows.collect::<Result<_, _>>().map_err(db_err)
    }

    /// publishes a profile only when its hand count changed since the last one
    pub fn publish_profile(
        &self,
        platform: &str,
        player: &str,
        stats: &Value,
    ) -> Result<(), String> {
        if platform.contains('/') {
            return Ok(()); // the key is platform/player
        }
        let key = format!("{platform}/{player}");
        let hands = stats.get("hands").and_then(Value::as_i64).unwrap_or(0);
        if self.lock().published.get(&key) == Some(&hands) {
            return Ok(());
        }
        self.publish("profile", &key, stats)?;
        self.lock().published.insert(key, hands);
        Ok(())
    }

    // ---- peers ----

    /// the peers to call: the seeds and every address in the fleet's health records, without ourselves
    pub fn peer_addrs(&self) -> Vec<String> {
        let mut addrs: Vec<String> = self.seeds.clone();
        if let Ok(hs) = self.records("health", "", 1000) {
            for h in hs {
                if h["origin"] == self.node.as_str() {
                    continue;
                }
                if let Some(a) = h["body"]["addr"].as_str() {
                    addrs.push(a.trim_end_matches('/').to_string());
                }
            }
        }
        addrs.sort();
        addrs.dedup();
        addrs.retain(|a| *a != self.advertise);
        addrs
    }

    fn call(&self, peer: &str, method: &str, path: &str, body: &[u8]) -> Result<Vec<u8>, String> {
        let (header, nonce) = self.sign_request(method, path, body);
        let url = format!("{peer}{path}");
        let res = if method == "GET" {
            self.agent.get(&url).header(HEADER, header.as_str()).call()
        } else {
            self.agent
                .post(&url)
                .header(HEADER, header.as_str())
                .header("Content-Type", "application/json")
                .send(body)
        };
        let mut r = res.map_err(|e| format!("{peer}: {e}"))?;
        let status = r.status().as_u16();
        let sig = r
            .headers()
            .get(HEADER)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let got = r
            .body_mut()
            .with_config()
            .limit(MAX_MODEL)
            .read_to_vec()
            .map_err(|e| format!("{peer}: {e}"))?;
        if status != 200 {
            let cut = String::from_utf8_lossy(&got[..got.len().min(200)]).to_string();
            return Err(format!("{peer}: HTTP {status}: {cut}"));
        }
        self.check_response(path, &nonce, &sig, &got)
            .map_err(|e| format!("{peer}: {e}"))?;
        Ok(got)
    }

    /// one exchange with a peer: pull what we lack, push what it lacks
    pub fn sync_with(&self, peer: &str) -> Result<(usize, usize), String> {
        let ask = json!({"node": self.node, "digest": self.digest()?}).to_string();
        let got = self.call(peer, "POST", "/v1/gossip/peer/sync", ask.as_bytes())?;
        let ans: Value = serde_json::from_slice(&got).map_err(|e| format!("{peer}: {e}"))?;
        let pulled = self.accept(&ans["records"])?;
        let theirs: BTreeMap<String, i64> = ans["digest"]
            .as_object()
            .map(|d| {
                d.iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_i64()?)))
                    .collect()
            })
            .unwrap_or_default();
        let give = self.missing(&theirs)?;
        let pushed = give.len();
        if pushed > 0 {
            let body = json!({"node": self.node, "records": give}).to_string();
            self.call(peer, "POST", "/v1/gossip/peer/push", body.as_bytes())?;
        }
        let mut g = self.lock();
        let p = g.peers.entry(peer.to_string()).or_default();
        p.node = ans["node"]
            .as_str()
            .filter(|n| node_ok(n))
            .unwrap_or("")
            .to_string();
        p.last_ok_ms = now_ms();
        p.last_error.clear();
        Ok((pulled, pushed))
    }

    /// the background exchange: a random peer every interval, with jitter
    pub fn run(self: Arc<Self>, stop: impl Fn() -> bool) {
        let mut r = [0u8; 8];
        loop {
            let _ = SystemRandom::new().fill(&mut r);
            let jitter = u64::from_le_bytes(r);
            let wait = self.interval.as_millis() as u64;
            let wait = Duration::from_millis(wait / 2 + jitter % wait.max(1));
            let t0 = std::time::Instant::now();
            while t0.elapsed() < wait {
                if stop() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            let peers = self.peer_addrs();
            if peers.is_empty() {
                continue;
            }
            let peer = &peers[(jitter >> 32) as usize % peers.len()];
            if let Err(e) = self.sync_with(peer) {
                let mut g = self.lock();
                g.peers.entry(peer.clone()).or_default().last_error = e;
            }
        }
    }

    pub fn fleet(&self) -> Result<Value, String> {
        let peers: Vec<Value> = self
            .lock()
            .peers
            .iter()
            .map(|(a, p)| json!({"addr": a, "node": p.node, "last_ok_ms": p.last_ok_ms, "last_error": p.last_error}))
            .collect();
        let members = self.records("health", "", 1000)?;
        let counts: Map<String, Value> = {
            let g = self.lock();
            let mut st =
                g.db.prepare("SELECT kind, COUNT(*) FROM records GROUP BY kind")
                    .map_err(db_err)?;
            let rows = st
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                .map_err(db_err)?;
            rows.map(|r| r.map(|(k, n)| (k, Value::from(n))))
                .collect::<Result<_, _>>()
                .map_err(db_err)?
        };
        Ok(
            json!({"node": self.node, "advertise": self.advertise, "peers": peers, "members": members,
                  "records": counts}),
        )
    }

    /// downloads a peer's installed model as a package and installs it in `models`, checking every file against its
    /// model.json and model.json against the sha256 the record announced
    pub fn install_model(&self, origin: &str, name: &str, models: &Path) -> Result<Value, String> {
        let rec = self
            .records("model", name, 1000)?
            .into_iter()
            .find(|r| r["origin"] == origin && r["key"] == name)
            .ok_or_else(|| format!("no model {name} announced by {origin}"))?;
        let want = rec["body"]["sha256"].as_str().unwrap_or("").to_string();
        let addr = self
            .records("health", "", 1000)?
            .into_iter()
            .find(|h| h["origin"] == origin)
            .and_then(|h| h["body"]["addr"].as_str().map(String::from))
            .ok_or_else(|| format!("{origin} has no address in its health record"))?;
        let bytes = self.call(
            addr.trim_end_matches('/'),
            "GET",
            &format!("/v1/gossip/peer/model/{name}"),
            b"",
        )?;
        let tmp = std::env::temp_dir().join(format!("kestrel-gossip-{}", random_hex(8)));
        std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
        let pkg = tmp.join(format!("{name}.tar.gz"));
        let result = (|| {
            std::fs::write(&pkg, &bytes).map_err(|e| e.to_string())?;
            let sum = crate::core::models::sha256_file(&pkg)?;
            std::fs::write(
                tmp.join(format!("{name}.tar.gz.sha256")),
                format!("{sum}\n"),
            )
            .map_err(|e| e.to_string())?;
            let check = tmp.join("check");
            std::fs::create_dir_all(&check).map_err(|e| e.to_string())?;
            let info = crate::core::models::install_model(&pkg, &check)?;
            if info.name != name {
                return Err(format!("the package holds {}, not {name}", info.name));
            }
            let got = crate::core::models::sha256_file(&check.join(name).join("model.json"))?;
            if got != want {
                return Err(format!(
                    "{name}'s model.json does not match the sha256 {origin} announced"
                ));
            }
            crate::core::models::install_model(&pkg, models)
        })();
        let _ = std::fs::remove_dir_all(&tmp);
        let info = result?;
        Ok(json!({"installed": info.name, "from": origin}))
    }
}

/// an installed model as a package (the folder, tar.gz), for a peer
pub fn package_model(models: &Path, name: &str) -> Result<Vec<u8>, String> {
    if !model_name_ok(name) || !models.join(name).join("model.json").is_file() {
        return Err(format!("no installed model {name}"));
    }
    let out = std::process::Command::new("tar")
        .arg("-czf")
        .arg("-")
        .arg("-C")
        .arg(models)
        .arg(name)
        .output()
        .map_err(|e| format!("tar: {e}"))?;
    if !out.status.success() {
        return Err(format!("tar: {}", String::from_utf8_lossy(&out.stderr)));
    }
    Ok(out.stdout)
}

/// the models installed in `models` (folders with model.json), as model records' bodies
pub fn installed_models(models: &Path) -> Vec<Value> {
    let mut out = vec![];
    for e in std::fs::read_dir(models).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let mj = e.path().join("model.json");
        if !model_name_ok(&name) || !mj.is_file() {
            continue;
        }
        let Ok(sha) = crate::core::models::sha256_file(&mj) else {
            continue;
        };
        let version = std::fs::read(&mj)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|j| {
                j.get("version")
                    .map(|v| v.as_str().map_or_else(|| v.to_string(), String::from))
            })
            .unwrap_or_default();
        let size: u64 = std::fs::read_dir(e.path())
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|f| f.metadata().ok())
            .map(|m| m.len())
            .sum();
        out.push(json!({"name": name, "sha256": sha, "version": version, "size": size}));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(dir: &Path, name: &str, key: &[u8]) -> Gossip {
        Gossip::open(Config {
            key: key.to_vec(),
            peers: vec![],
            advertise: String::new(),
            db: dir.join(format!("{name}.db")).display().to_string(),
            node_key: dir.join(format!("{name}.node-key")).display().to_string(),
            interval: Duration::from_secs(30),
        })
        .unwrap()
    }

    fn tmp() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("kestrel-gossip-test-{}", random_hex(6)));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn hole_cards_and_unknown_fields_never_pass() {
        let hand = json!({"platform": "p", "players": ["a", "b"], "actions": [{"player": "a", "street": 0, "kind": "raise"}],
                          "shown": {"b": ["Ah", "Kd"]}, "board": ["2c", "7d", "9h"],
                          "hole": ["Qs", "Qh"], "my_cards": ["Qs", "Qh"], "decision": "raise"});
        let c = clean("calibration", "p", &hand).unwrap();
        assert!(
            c.get("hole").is_none() && c.get("my_cards").is_none() && c.get("decision").is_none()
        );
        assert_eq!(c["shown"]["b"], json!(["Ah", "Kd"]));
        // cards shown for someone not at the table, or not a card
        let mut h = hand.clone();
        h["shown"] = json!({"z": ["Ah", "Kd"]});
        assert!(clean("calibration", "p", &h).is_err());
        h["shown"] = json!({"b": ["Ah", "XX"]});
        assert!(clean("calibration", "p", &h).is_err());
        assert!(clean("hand_in_play", "x", &json!({})).is_err());
        let p = clean(
            "profile",
            "p/b",
            &json!({"hands": 9, "vpip_n": 3, "hole": ["Ah", "Kd"]}),
        )
        .unwrap();
        assert!(p.get("hole").is_none());
    }

    #[test]
    fn two_kestrels_converge() {
        let d = tmp();
        let (a, b) = (
            node(&d, "a", b"k0123456789abcdef0123456789abcdef"),
            node(&d, "b", b"k0123456789abcdef0123456789abcdef"),
        );
        for i in 0..1200 {
            a.publish(
                "idea",
                &format!("i{i}"),
                &json!({"title": format!("idea {i}"), "text": "t"}),
            )
            .unwrap();
        }
        a.publish("health", "health", &json!({"version": "1"}))
            .unwrap();
        a.publish("health", "health", &json!({"version": "2"}))
            .unwrap(); // replaces the first
        b.publish("idea", "x", &json!({"title": "from b", "text": "t"}))
            .unwrap();
        // what sync_with does, without the network: pull in batches until nothing is missing
        loop {
            let give = a.missing(&b.digest().unwrap()).unwrap();
            if give.is_empty() {
                break;
            }
            assert!(give.len() as i64 <= BATCH);
            b.accept(&Value::Array(give)).unwrap();
        }
        a.accept(&Value::Array(b.missing(&a.digest().unwrap()).unwrap()))
            .unwrap();
        assert_eq!(a.digest().unwrap(), b.digest().unwrap());
        assert_eq!(b.records("idea", "", 5000).unwrap().len(), 1201);
        let h = b.records("health", "", 10).unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0]["body"]["version"], "2");
        // a second pass sends nothing
        assert!(a.missing(&b.digest().unwrap()).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn signatures_bind_the_key_the_request_and_the_nonce() {
        let d = tmp();
        let a = node(&d, "a", b"k0123456789abcdef0123456789abcdef");
        let other = node(&d, "o", b"another key, not the fleet's 0123456789");
        let body = br#"{"node":"x"}"#;
        let (h, n) = a.sign_request("POST", "/v1/gossip/peer/sync", body);
        assert!(
            other
                .check_request("POST", "/v1/gossip/peer/sync", &h, body)
                .is_err(),
            "another key"
        );
        assert!(
            a.check_request("POST", "/v1/gossip/peer/push", &h, body)
                .is_err(),
            "another path"
        );
        assert!(
            a.check_request("POST", "/v1/gossip/peer/sync", &h, b"{}")
                .is_err(),
            "another body"
        );
        assert_eq!(
            a.check_request("POST", "/v1/gossip/peer/sync", &h, body)
                .unwrap(),
            n
        );
        assert!(
            a.check_request("POST", "/v1/gossip/peer/sync", &h, body)
                .is_err(),
            "a replay"
        );
        let r = a.sign_response("/v1/gossip/peer/sync", &n, b"answer");
        assert!(a
            .check_response("/v1/gossip/peer/sync", &n, &r, b"answer")
            .is_ok());
        assert!(
            a.check_response("/v1/gossip/peer/sync", "0000", &r, b"answer")
                .is_err(),
            "another request's"
        );
        assert!(a
            .check_response("/v1/gossip/peer/sync", &n, &r, b"forged")
            .is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_bad_record_is_refused_alone() {
        let d = tmp();
        let (a, b) = (
            node(&d, "a", b"k0123456789abcdef0123456789abcdef"),
            node(&d, "b", b"k0123456789abcdef0123456789abcdef"),
        );
        a.publish("idea", "1", &json!({"title": "ok", "text": "t"}))
            .unwrap();
        let mut recs = a.missing(&BTreeMap::new()).unwrap();
        recs.push(json!({"origin": "zz", "seq": 1, "kind": "idea", "key": "2", "at": 0, "body": {"title": "x", "text": "t"}}));
        recs.push(
            json!({"origin": a.node, "seq": 9, "kind": "secrets", "key": "k", "at": 0, "body": {}}),
        );
        assert_eq!(b.accept(&Value::Array(recs)).unwrap(), 1);
        // a record claiming to be b's own, and one numbered far ahead
        let forged = json!([
            {"origin": b.node, "seq": 50, "kind": "health", "key": "health", "at": 0, "body": {"version": "x"}},
            {"origin": a.node, "seq": i64::MAX, "kind": "idea", "key": "9", "at": 0, "body": {"title": "x", "text": "t"}}
        ]);
        assert_eq!(b.accept(&forged).unwrap(), 0);
        assert!(b.records("health", "", 10).unwrap().is_empty());
        a.publish("idea", "3", &json!({"title": "next", "text": "t"}))
            .unwrap();
        assert_eq!(
            b.accept(&Value::Array(a.missing(&b.digest().unwrap()).unwrap()))
                .unwrap(),
            1
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_member_cannot_speak_for_another() {
        let d = tmp();
        let fleet = b"k0123456789abcdef0123456789abcdef";
        let (a, b, c) = (
            node(&d, "a", fleet),
            node(&d, "b", fleet),
            node(&d, "c", fleet),
        );
        a.publish("idea", "1", &json!({"title": "a's", "text": "t"}))
            .unwrap();
        let real = a.missing(&BTreeMap::new()).unwrap()[0].clone();
        let sign = |who: &Gossip, r: &Value| {
            let m = record_message(
                r["origin"].as_str().unwrap(),
                r["seq"].as_i64().unwrap(),
                r["kind"].as_str().unwrap(),
                r["key"].as_str().unwrap(),
                r["at"].as_i64().unwrap(),
                r["body"].as_str().unwrap(),
            );
            hex(who.signer.sign(&m).as_ref())
        };
        let mut forged = real.clone();
        forged["seq"] = 2.into();
        forged["body"] = json!({"title": "not a's", "text": "t", "tags": []})
            .to_string()
            .into();
        // c's key under a's id
        let mut f1 = forged.clone();
        f1["pub"] = c.public.clone().into();
        f1["sig"] = sign(&c, &f1).into();
        assert!(Gossip::insert(&b.lock().db, &f1)
            .unwrap_err()
            .contains("origin"));
        // a's key, c's signature
        let mut f2 = forged.clone();
        f2["sig"] = sign(&c, &f2).into();
        assert!(Gossip::insert(&b.lock().db, &f2)
            .unwrap_err()
            .contains("signature"));
        // a's real record with its body changed
        let mut f3 = real.clone();
        f3["body"] = json!({"title": "changed", "text": "t", "tags": []})
            .to_string()
            .into();
        assert!(Gossip::insert(&b.lock().db, &f3)
            .unwrap_err()
            .contains("signature"));
        // signed by a, but with a field its kind does not have
        let mut f4 = forged.clone();
        f4["body"] = json!({"title": "x", "text": "t", "tags": [], "hole": ["Ah", "Kd"]})
            .to_string()
            .into();
        f4["sig"] = sign(&a, &f4).into();
        assert!(Gossip::insert(&b.lock().db, &f4)
            .unwrap_err()
            .contains("outside"));
        assert_eq!(b.accept(&json!([f1, f2, f3, f4])).unwrap(), 0);
        assert!(b.records("idea", "", 10).unwrap().is_empty());
        assert_eq!(b.accept(&json!([real])).unwrap(), 1);
        // the id is the key's, and survives a restart
        let id = a.node.clone();
        drop(a);
        assert_eq!(node(&d, "a", fleet).node, id);
        let _ = std::fs::remove_dir_all(&d);
    }
}
