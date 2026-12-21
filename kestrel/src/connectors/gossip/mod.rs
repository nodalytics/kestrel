//! Gossip between Kestrels that share a fleet key (docs/gossip.md), over QUIC with Bitcoin-style framing: health,
//! opponent profiles, installed models, finished hands for calibration, ideas, and live events. Every record is signed
//! by the Kestrel that made it and numbered in order; a new one is pushed to every connected peer as it happens and
//! relayed on, and peers swap digests now and then to fetch whatever a push missed. Nothing about a hand in play is
//! ever shared: every kind is a fixed set of typed fields, and the only cards in any of them were shown at showdown.

pub mod body;
mod net;
pub mod wire;

pub use body::Body;
use net::Net;
use wire::{Live, Node, Record};

use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// records in one message
const BATCH: usize = 500;
/// records sent in answer to one digest (the next digest fetches the rest)
const PER_DIGEST: usize = 5000;
/// how far a synced record's seq may run ahead of the last one held from its Kestrel
const MAX_JUMP: u64 = 1_000_000;
/// calibration hands and ideas kept per Kestrel
const KEEP: i64 = 100_000;
/// a model download
pub const MAX_MODEL: u64 = 256 << 20;
/// a live event's data, as JSON text
const MAX_LIVE: usize = 16 * 1024;
/// relays a live event gets
const LIVE_HOPS: u8 = 6;
/// how far a live event's time may be from ours, in ms
const LIVE_SKEW_MS: i64 = 300_000;
/// a table claim counts as active only this long (ms) after we received it; older or released claims never block
/// seating. Freshness is measured from our own clock (the stored `at` is clamped to receipt), so a peer cannot
/// future-date a claim to keep it alive longer.
pub const CLAIM_TTL_MS: i64 = 90_000;
/// fresh claimants scanned for one table before seating, by EXACT key, freshness filtered in SQL BEFORE this limit.
/// It bounds distinct nodes claiming the SAME table (de-confliction keeps that ~1); if it is ever hit the gate
/// fails CLOSED (treats the table as occupied), never open.
const CLAIM_SCAN: i64 = 100;
/// the most distinct tables one node may claim at once; a flood past this is refused, bounding the claim store
const MAX_CLAIM_KEYS: i64 = 128;
/// read-time decay half-life for pooled population/range-set contributions (ms): a quiet node fades over ~30 days
const POOL_HALF_LIFE_MS: f64 = 30.0 * 24.0 * 60.0 * 60.0 * 1000.0;

pub struct Config {
    /// the fleet key's bytes (the key file's text)
    pub key: Vec<u8>,
    /// where to listen (host:port, UDP); empty: only dial out
    pub listen: String,
    /// peers to start from: host:port
    pub peers: Vec<String>,
    /// a file of more peers, one host:port a line (# starts a comment); read again while running, so a peer added
    /// to it is dialled within an interval. Empty: none
    pub peers_file: String,
    /// this Kestrel's address as the others reach it; empty: the listen address unless it is 0.0.0.0 or [::]
    pub advertise: String,
    pub db: String,
    /// this Kestrel's own secret (owner-only, made when missing): its signing key and so its node id
    pub node_key: String,
    /// installed models, served to peers that ask
    pub models: String,
    pub interval: Duration,
}

pub type EventSink = Box<dyn Fn(Value) + Send + Sync>;

/// fresh claimants for a table — (origin, seat, released) per claim — and whether the scan limit was hit
type FreshClaims = (Vec<(Node, u8, bool)>, bool);

/// the outcome of the race-safe seat handshake
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seat {
    /// this node won the table and holds the claim (refresh it while seated, release on leave)
    Won,
    /// another node holds it (the lower node id wins ties); this node released and must pick a different table
    Taken(Node),
}

/// proof that EVERY seat at a table is a verified live fleet Kestrel. Its fields are PRIVATE, so it cannot be built
/// outside this module — only `Gossip::prove_all_kestrel` mints one, and it is the only key that unlocks
/// `publish_selfplay`. This is the hard, type-level gate that keeps full hole-card emission off any table that could
/// seat a human.
pub struct AllKestrelProof {
    platform: String,
    table: String,
    players: Vec<String>,
}

struct Store {
    db: Connection,
    /// profiles already published: key -> hands, so only changed ones go out
    published: HashMap<String, u64>,
}

pub struct Gossip {
    pub node: Node,
    signer: Ed25519KeyPair,
    public: [u8; 32],
    fleet: hmac::Key,
    advertise: Mutex<String>,
    seeds: Vec<String>,
    peers_file: Option<PathBuf>,
    /// the peers file as last read; kept when a later read fails
    file_peers: Mutex<Vec<String>>,
    interval: Duration,
    models: PathBuf,
    store: Mutex<Store>,
    net: Net,
    sink: Mutex<Option<EventSink>>,
    /// live events seen: id -> when, so each is delivered and relayed once
    seen_live: Mutex<HashMap<[u8; 16], i64>>,
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn node_from_hex(s: &str) -> Option<Node> {
    if s.len() != 32 {
        return None;
    }
    let mut n = [0u8; 16];
    for (i, o) in n.iter_mut().enumerate() {
        *o = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(n)
}

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    SystemRandom::new()
        .fill(&mut b)
        .expect("the system's random source");
    b
}

/// a node id from its public key: the first 16 bytes of its SHA-256
pub fn node_of(public: &[u8]) -> Node {
    let d = ring::digest::digest(&ring::digest::SHA256, public);
    let mut n = [0u8; 16];
    n.copy_from_slice(&d.as_ref()[..16]);
    n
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

/// user_version 3: binary records, 16-byte node ids, pinned keys (earlier versions are dropped)
const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS records (
    origin BLOB NOT NULL, seq INTEGER NOT NULL, kind TEXT NOT NULL, key TEXT NOT NULL, at INTEGER NOT NULL,
    record BLOB NOT NULL, PRIMARY KEY (origin, seq));
CREATE INDEX IF NOT EXISTS records_kind ON records (kind, key);
-- the highest seq seen per Kestrel: it survives replaced and pruned records
CREATE TABLE IF NOT EXISTS digest (origin BLOB PRIMARY KEY, seq INTEGER NOT NULL);
-- the first public key seen for each node id: a record under that id with another key is refused
CREATE TABLE IF NOT EXISTS keys (origin BLOB PRIMARY KEY, public BLOB NOT NULL);
"#;

fn verify(public: &[u8; 32], msg: &[u8], sig: &[u8]) -> bool {
    UnparsedPublicKey::new(&ED25519, public)
        .verify(msg, sig)
        .is_ok()
}

/// the bytes a seat signs to prove it is the live occupant of this exact table+seat for a fresh challenge nonce
fn seat_challenge(platform: &str, table: &str, seat: u8, nonce: &[u8]) -> Vec<u8> {
    let mut m = format!("kestrel-seat-challenge:{platform}/{table}:{seat}:").into_bytes();
    m.extend_from_slice(nonce);
    m
}

/// the key pinned for a node: Ok if none yet (and pins it) or the same
fn pin(db: &Connection, node: &Node, public: &[u8; 32]) -> Result<(), String> {
    let have: Option<Vec<u8>> = db
        .query_row(
            "SELECT public FROM keys WHERE origin = ?1",
            params![&node[..]],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_err)?;
    match have {
        Some(k) if k != public[..] => {
            Err("a node id with another key than the one first seen".into())
        }
        Some(_) => Ok(()),
        None => db
            .execute(
                "INSERT INTO keys (origin, public) VALUES (?1, ?2)",
                params![&node[..], &public[..]],
            )
            .map(|_| ())
            .map_err(db_err),
    }
}

fn record_json(r: &Record) -> Value {
    json!({"origin": hex(&r.origin), "seq": r.seq, "kind": r.body.kind(), "key": r.key, "at": r.at,
           "body": r.body.to_json()})
}

impl Gossip {
    pub fn open(cfg: Config) -> Result<Arc<Gossip>, String> {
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
        if version < 3 {
            db.execute_batch(
                "DROP TABLE IF EXISTS records; DROP TABLE IF EXISTS digest; DROP TABLE IF EXISTS meta;",
            )
            .map_err(db_err)?;
        }
        db.execute_batch(SCHEMA).map_err(db_err)?;
        db.execute_batch("PRAGMA user_version = 3;")
            .map_err(db_err)?;
        let secret = crate::connectors::server::secret_file(&cfg.node_key)?;
        let seed = ring::digest::digest(
            &ring::digest::SHA256,
            format!("kestrel-gossip-node\n{secret}").as_bytes(),
        );
        let signer = Ed25519KeyPair::from_seed_unchecked(seed.as_ref())
            .map_err(|_| "gossip: cannot make this Kestrel's signing key".to_string())?;
        let mut public = [0u8; 32];
        public.copy_from_slice(signer.public_key().as_ref());
        let node = node_of(&public);
        let net = Net::new(&cfg.listen)?;
        let mut advertise = cfg.advertise.trim().to_string();
        if advertise.is_empty() {
            if let Some(a) = net
                .local_addr()
                .filter(|a| !a.ip().is_unspecified() && !cfg.listen.is_empty())
            {
                advertise = a.to_string();
            }
        }
        if !body::addr_ok(&advertise) {
            return Err(format!("gossip: advertise {advertise}: host:port"));
        }
        let peers_file = (!cfg.peers_file.is_empty()).then(|| PathBuf::from(&cfg.peers_file));
        let file_peers = match &peers_file {
            Some(f) => {
                read_peers(f).map_err(|e| format!("gossip: peers file {}: {e}", f.display()))?
            }
            None => vec![],
        };
        Ok(Arc::new(Gossip {
            node,
            signer,
            public,
            fleet: hmac::Key::new(hmac::HMAC_SHA256, &cfg.key),
            advertise: Mutex::new(advertise),
            seeds: cfg
                .peers
                .iter()
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect(),
            peers_file,
            file_peers: Mutex::new(file_peers),
            interval: cfg.interval,
            models: PathBuf::from(cfg.models),
            store: Mutex::new(Store {
                db,
                published: HashMap::new(),
            }),
            net,
            sink: Mutex::new(None),
            seen_live: Mutex::new(HashMap::new()),
        }))
    }

    /// the peers to dial besides those learnt: the flag's, then the peers file's as it is now
    pub(crate) fn seeds(&self) -> Vec<String> {
        let mut out = self.seeds.clone();
        if let Some(f) = &self.peers_file {
            let mut last = lock(&self.file_peers);
            if let Ok(now) = read_peers(f) {
                *last = now;
            }
            out.extend(last.iter().cloned());
        }
        out
    }

    pub fn node_hex(&self) -> String {
        hex(&self.node)
    }

    pub fn advertise(&self) -> String {
        lock(&self.advertise).clone()
    }

    /// where gossip listens, once bound (port 0 resolved)
    pub fn local_addr(&self) -> Option<std::net::SocketAddr> {
        self.net.local_addr()
    }

    /// told of everything that happens: records arriving, peers joining and leaving, live events
    pub fn set_event_sink(&self, f: Option<EventSink>) {
        *lock(&self.sink) = f;
    }

    fn emit(&self, e: Value) {
        if let Some(f) = lock(&self.sink).as_ref() {
            f(e);
        }
    }

    fn lock(&self) -> MutexGuard<'_, Store> {
        lock(&self.store)
    }

    // ---- records ----

    pub fn digest(&self) -> Result<Vec<(Node, u64)>, String> {
        let g = self.lock();
        let mut st =
            g.db.prepare("SELECT origin, seq FROM digest")
                .map_err(db_err)?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, i64>(1)?)))
            .map_err(db_err)?;
        let mut out = vec![];
        for r in rows {
            let (o, s) = r.map_err(db_err)?;
            if let Ok(n) = <Node>::try_from(o.as_slice()) {
                out.push((n, s as u64));
            }
        }
        Ok(out)
    }

    /// one record, received or our own: checked (key, signature, fields) and kept if it is the next one we lack from
    /// its Kestrel; a pushed record must follow straight on from what we hold, or it would hide the ones between
    fn insert(db: &Connection, r: &Record, pushed: bool) -> Result<bool, String> {
        if node_of(&r.public) != r.origin {
            return Err("a record whose key is not its origin's".into());
        }
        r.body.check(&r.key)?;
        if r.sig.len() != 64 || !verify(&r.public, &r.signed_bytes(), &r.sig) {
            return Err("a record with a bad signature".into());
        }
        let have: u64 = db
            .query_row(
                "SELECT seq FROM digest WHERE origin = ?1",
                params![&r.origin[..]],
                |x| x.get::<_, i64>(0),
            )
            .optional()
            .map_err(db_err)?
            .unwrap_or(0) as u64;
        if r.seq <= have || (pushed && r.seq != have + 1) {
            return Ok(false);
        }
        if r.seq > have + MAX_JUMP || r.seq > i64::MAX as u64 {
            return Err("a record's seq jumps too far ahead".into());
        }
        pin(db, &r.origin, &r.public)?;
        let kind = r.body.kind();
        db.execute(
            "INSERT INTO digest (origin, seq) VALUES (?1, ?2) ON CONFLICT (origin) DO UPDATE SET seq = ?2",
            params![&r.origin[..], r.seq as i64],
        )
        .map_err(db_err)?;
        if r.body.replaceable() {
            db.execute(
                "DELETE FROM records WHERE origin = ?1 AND kind = ?2 AND key = ?3",
                params![&r.origin[..], kind, r.key],
            )
            .map_err(db_err)?;
        } else if r.seq.is_multiple_of(1000) {
            db.execute(
                "DELETE FROM records WHERE origin = ?1 AND kind = ?2 AND seq NOT IN \
                 (SELECT seq FROM records WHERE origin = ?1 AND kind = ?2 ORDER BY seq DESC LIMIT ?3)",
                params![&r.origin[..], kind, KEEP],
            )
            .map_err(db_err)?;
        }
        // one node may claim only so many distinct tables at once; its same-key row (a refresh/release) was just
        // deleted above, so this counts the OTHER tables it holds. The seq is already acknowledged in the digest, so
        // a flood is dropped without being re-fetched. Refusing here keeps a flood from bloating the claim store.
        if kind == "claim" {
            let others: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM records WHERE origin = ?1 AND kind = 'claim'",
                    params![&r.origin[..]],
                    |x| x.get(0),
                )
                .map_err(db_err)?;
            if others >= MAX_CLAIM_KEYS {
                return Err("a node claiming too many tables at once".into());
            }
        }
        // for a claim, the stored `at` is clamped to no later than our own clock on receipt, so a peer cannot
        // future-date a claim past our clock: it then ages out a full TTL from when WE saw it, never later. The
        // signed record (and its original `at`) is untouched in the blob; only this local index column is clamped.
        let at = if kind == "claim" {
            r.at.min(now_ms())
        } else {
            r.at
        };
        let blob = postcard::to_stdvec(r).map_err(|e| e.to_string())?;
        db.execute(
            "INSERT INTO records (origin, seq, kind, key, at, record) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![&r.origin[..], r.seq as i64, kind, r.key, at, blob],
        )
        .map_err(db_err)?;
        Ok(true)
    }

    /// a record of our own, pushed to every connected peer at once
    pub fn publish(&self, kind: &str, key: &str, body: &Value) -> Result<u64, String> {
        let body = Body::from_json(kind, key, body)?;
        self.publish_body(key, body)
    }

    /// publish a Body this node built directly, bypassing the JSON path (insert still re-checks every bound). The
    /// typed publishers (decision/population/range_set/selfplay) use it so, e.g., self-play — which the generic JSON
    /// path refuses outright — can be emitted only here, behind its proof gate.
    fn publish_body(&self, key: &str, body: Body) -> Result<u64, String> {
        let r = {
            let g = self.lock();
            let seq =
                g.db.query_row(
                    "SELECT seq FROM digest WHERE origin = ?1",
                    params![&self.node[..]],
                    |x| x.get::<_, i64>(0),
                )
                .optional()
                .map_err(db_err)?
                .unwrap_or(0) as u64
                    + 1;
            let mut r = Record {
                origin: self.node,
                seq,
                at: now_ms(),
                key: key.to_string(),
                body,
                public: self.public,
                sig: vec![],
            };
            r.sig = self.signer.sign(&r.signed_bytes()).as_ref().to_vec();
            Self::insert(&g.db, &r, false)?;
            r
        };
        self.push(std::slice::from_ref(&r), None);
        self.emit(
            json!({"type": "gossip", "event": "record", "origin": self.node_hex(), "seq": r.seq,
                         "kind": r.body.kind(), "key": r.key, "mine": true}),
        );
        Ok(r.seq)
    }

    /// records received from a peer; the ones new to us (to relay on)
    pub fn accept(&self, list: &[Record], pushed: bool) -> Result<Vec<Record>, String> {
        let mut new = vec![];
        {
            let mut g = self.lock();
            let tx = g.db.transaction().map_err(db_err)?;
            for r in list.iter().take(BATCH) {
                if r.origin == self.node {
                    continue; // our own records come only from us
                }
                // one bad record is refused alone: the rest of the batch is still good
                if let Ok(true) = Self::insert(&tx, r, pushed) {
                    new.push(r.clone());
                }
            }
            tx.commit().map_err(db_err)?;
        }
        for r in &new {
            self.emit(
                json!({"type": "gossip", "event": "record", "origin": hex(&r.origin), "seq": r.seq,
                             "kind": r.body.kind(), "key": r.key}),
            );
        }
        Ok(new)
    }

    /// up to `limit` records a peer with digest `theirs` lacks, oldest first for each Kestrel
    pub fn missing(&self, theirs: &[(Node, u64)], limit: usize) -> Result<Vec<Record>, String> {
        let theirs: HashMap<Node, u64> = theirs.iter().copied().collect();
        let mine = self.digest()?;
        let g = self.lock();
        let mut out = vec![];
        for (origin, seq) in mine {
            let have = theirs.get(&origin).copied().unwrap_or(0);
            if seq <= have {
                continue;
            }
            if out.len() >= limit {
                break;
            }
            let mut st = g
                .db
                .prepare("SELECT record FROM records WHERE origin = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3")
                .map_err(db_err)?;
            let rows = st
                .query_map(
                    params![
                        &origin[..],
                        have.min(i64::MAX as u64) as i64,
                        (limit - out.len()) as i64
                    ],
                    |r| r.get::<_, Vec<u8>>(0),
                )
                .map_err(db_err)?;
            for b in rows {
                if let Ok(r) = postcard::from_bytes::<Record>(&b.map_err(db_err)?) {
                    out.push(r);
                }
            }
        }
        Ok(out)
    }

    fn query(&self, kind: &str, key_prefix: &str, limit: i64) -> Result<Vec<Record>, String> {
        let g = self.lock();
        let mut st =
            g.db.prepare(
                "SELECT record FROM records WHERE kind = ?1 AND substr(key, 1, length(?2)) = ?2 \
                 ORDER BY at DESC, origin, seq DESC LIMIT ?3",
            )
            .map_err(db_err)?;
        let rows = st
            .query_map(params![kind, key_prefix, limit], |r| r.get::<_, Vec<u8>>(0))
            .map_err(db_err)?;
        let mut out = vec![];
        for b in rows {
            if let Ok(r) = postcard::from_bytes::<Record>(&b.map_err(db_err)?) {
                out.push(r);
            }
        }
        Ok(out)
    }

    /// fresh (non-expired) claims on an EXACT table key as (origin, seat, released), plus whether the scan limit was
    /// hit. Freshness (`at > now - CLAIM_TTL_MS`, on the receipt-clamped column) is applied in SQL BEFORE the limit,
    /// so a flood of claims — stale, future-dated or on prefix-sharing keys — can never push the real claimant out
    /// of the scanned window. A hit limit means "too many to be sure": the caller fails closed.
    fn fresh_claims(&self, key: &str, now: i64) -> Result<FreshClaims, String> {
        let g = self.lock();
        let mut st =
            g.db.prepare(
                "SELECT record FROM records WHERE kind = 'claim' AND key = ?1 AND at > ?2 \
                 ORDER BY at DESC, origin, seq DESC LIMIT ?3",
            )
            .map_err(db_err)?;
        let rows = st
            .query_map(params![key, now - CLAIM_TTL_MS, CLAIM_SCAN], |r| {
                r.get::<_, Vec<u8>>(0)
            })
            .map_err(db_err)?;
        let mut out = vec![];
        for b in rows {
            if let Ok(r) = postcard::from_bytes::<Record>(&b.map_err(db_err)?) {
                if let Body::Claim(c) = r.body {
                    out.push((r.origin, c.seat, c.released));
                }
            }
        }
        let limit_hit = out.len() as i64 >= CLAIM_SCAN;
        Ok((out, limit_hit))
    }

    /// the records of a kind (and key prefix), newest first, as JSON: [{origin, seq, kind, key, at, body}]
    pub fn records(&self, kind: &str, key_prefix: &str, limit: i64) -> Result<Vec<Value>, String> {
        Ok(self
            .query(kind, key_prefix, limit)?
            .iter()
            .map(record_json)
            .collect())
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
        let hands = stats.get("hands").and_then(Value::as_u64).unwrap_or(0);
        if self.lock().published.get(&key) == Some(&hands) {
            return Ok(());
        }
        self.publish("profile", &key, stats)?;
        self.lock().published.insert(key, hands);
        Ok(())
    }

    // ---- de-confliction: table claims (docs/gossip.md) ----

    /// announce that this node is sitting a table, so the fleet never co-seats it; returns the record's seq
    pub fn claim_table(&self, platform: &str, table: &str, seat: u8) -> Result<u64, String> {
        let key = format!("{platform}/{table}");
        self.publish(
            "claim",
            &key,
            &json!({"platform": platform, "table": table, "seat": seat, "released": false}),
        )
    }

    /// announce that this node has left a table, so peers drop the claim before it expires
    pub fn release_table(&self, platform: &str, table: &str) -> Result<u64, String> {
        let key = format!("{platform}/{table}");
        self.publish(
            "claim",
            &key,
            &json!({"platform": platform, "table": table, "seat": 0, "released": true}),
        )
    }

    /// the race-safe seat handshake that ENFORCES de-confliction (unlike the bare `may_seat` check): claim the
    /// table, let the fleet settle (`settle` waits one anti-entropy interval so peers' claims arrive), recheck, and
    /// if any OTHER node also claims it the LOWER node id wins deterministically — a higher-id node releases and
    /// returns `Taken`, so it does not seat. If the fresh-claimant scan limit is hit we cannot be sure we are alone,
    /// so we yield (fail closed). Route every live seat decision through this before committing a buy-in and two
    /// Kestrels can never co-seat the same real table. Returns `Won` only when this node holds the table.
    pub fn seat_table(
        &self,
        platform: &str,
        table: &str,
        seat: u8,
        settle: impl FnOnce(),
    ) -> Result<Seat, String> {
        self.claim_table(platform, table, seat)?;
        settle();
        let key = format!("{platform}/{table}");
        let (rows, limit_hit) = self.fresh_claims(&key, now_ms())?;
        let lowest_other = rows
            .iter()
            .filter(|(o, _, released)| *o != self.node && !*released)
            .map(|(o, _, _)| *o)
            .min();
        if limit_hit || lowest_other.is_some_and(|lo| lo < self.node) {
            self.release_table(platform, table)?;
            return Ok(Seat::Taken(lowest_other.unwrap_or(self.node)));
        }
        Ok(Seat::Won)
    }

    /// the Ed25519 public key pinned for a node (the first key seen for it), if any
    fn pinned_public(&self, node: &Node) -> Option<[u8; 32]> {
        let g = self.lock();
        let k: Option<Vec<u8>> =
            g.db.query_row(
                "SELECT public FROM keys WHERE origin = ?1",
                params![&node[..]],
                |r| r.get(0),
            )
            .optional()
            .ok()?;
        k.and_then(|v| <[u8; 32]>::try_from(v.as_slice()).ok())
    }

    /// other nodes holding a fresh, non-released claim on this EXACT table: (node, seat). Fresh = received within
    /// CLAIM_TTL_MS of `now` (the stored `at` is receipt-clamped). This is a best-effort list; the authoritative
    /// gate is `may_seat_at`, which also fails closed when the claimant scan limit is hit.
    pub fn table_claimants_at(
        &self,
        platform: &str,
        table: &str,
        now: i64,
    ) -> Result<Vec<(Node, u8)>, String> {
        let key = format!("{platform}/{table}");
        let (rows, _) = self.fresh_claims(&key, now)?;
        Ok(rows
            .into_iter()
            .filter(|(origin, _, released)| *origin != self.node && !*released)
            .map(|(origin, seat, _)| (origin, seat))
            .collect())
    }

    pub fn table_claimants(&self, platform: &str, table: &str) -> Result<Vec<(Node, u8)>, String> {
        self.table_claimants_at(platform, table, now_ms())
    }

    /// whether this node may seat the table at `now`: no OTHER node holds a fresh, non-released claim. A future-dated
    /// claim still blocks (it is clamped to our clock, never ignored), and if the fresh-claimant scan limit is hit we
    /// cannot be sure we saw the real claimant, so we fail CLOSED (treat the table as occupied). The race-safe seat
    /// handshake (claim, re-check, lower node id wins) is wired at the live seat path (docs/gossip.md).
    pub fn may_seat_at(&self, platform: &str, table: &str, now: i64) -> Result<bool, String> {
        let key = format!("{platform}/{table}");
        let (rows, limit_hit) = self.fresh_claims(&key, now)?;
        if limit_hit {
            return Ok(false); // too many fresh claims to be sure: fail closed
        }
        Ok(!rows
            .iter()
            .any(|(origin, _, released)| *origin != self.node && !*released))
    }

    pub fn may_seat(&self, platform: &str, table: &str) -> Result<bool, String> {
        self.may_seat_at(platform, table, now_ms())
    }

    /// drop claim records that are released or expired at `now`; returns how many were removed. Expiry is measured
    /// from the receipt-clamped `at` column (never from a peer's raw timestamp), so a future-dated claim is neither
    /// deleted while still fresh nor kept forever. Just housekeeping — the gate already ignores these at read time.
    pub fn prune_claims(&self, now: i64) -> Result<usize, String> {
        let stale: Vec<(Node, u64)> = {
            let g = self.lock();
            let mut st =
                g.db.prepare("SELECT origin, seq, at, record FROM records WHERE kind = 'claim'")
                    .map_err(db_err)?;
            let rows = st
                .query_map([], |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, Vec<u8>>(3)?,
                    ))
                })
                .map_err(db_err)?;
            let mut v = vec![];
            for row in rows {
                let (origin, seq, at, blob) = row.map_err(db_err)?;
                let released = matches!(
                    postcard::from_bytes::<Record>(&blob).map(|r| r.body),
                    Ok(Body::Claim(c)) if c.released
                );
                if (released || now - at >= CLAIM_TTL_MS) && seq >= 0 {
                    if let Ok(n) = <Node>::try_from(origin.as_slice()) {
                        v.push((n, seq as u64));
                    }
                }
            }
            v
        };
        if stale.is_empty() {
            return Ok(0);
        }
        let mut g = self.lock();
        let tx = g.db.transaction().map_err(db_err)?;
        for (origin, seq) in &stale {
            tx.execute(
                "DELETE FROM records WHERE origin = ?1 AND seq = ?2",
                params![&origin[..], *seq as i64],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)?;
        Ok(stale.len())
    }

    // ---- decision telemetry (docs/gossip.md) ----

    /// publishes one of this node's own decisions as training telemetry; the key is model/version/bucket
    pub fn publish_decision(&self, body: &Value) -> Result<u64, String> {
        let s = |k: &str| body.get(k).and_then(Value::as_str).unwrap_or("");
        let key = format!("{}/{}/{}", s("model"), s("version"), s("bucket"));
        self.publish("decision", &key, body)
    }

    // ---- 1a: pooled population tendencies (docs/gossip.md) ----
    //
    // GATE: pooling opponent tendencies is sound only because de-confliction (seat_table) stops two nodes from ever
    // watching the same live table, so no observation is double-counted. Key by a COARSE pool bucket, never a live
    // villain. Counts are a grow-only counter (one replaceable row per origin per bucket); the fleet value is the
    // decayed SUM over origins, so a quiet node fades without any coordinator.

    /// publish this node's cumulative tendency counts (COUNTS order) for a coarse population bucket
    pub fn publish_population(&self, bucket: &str, counts: &[u64]) -> Result<u64, String> {
        self.publish_body(
            bucket,
            Body::Population(body::Population {
                bucket: bucket.to_string(),
                counts: counts.to_vec(),
            }),
        )
    }

    /// the fleet's pooled tendency vector for a bucket at `now`: every origin's latest counts summed, each weighted
    /// by exp(-(now-at)/half-life). Empty when nothing is pooled.
    pub fn pooled_population(&self, bucket: &str, now: i64) -> Result<Vec<f64>, String> {
        let mut acc = vec![0f64; body::COUNTS.len()];
        let mut any = false;
        for r in self.query("population", bucket, 1_000_000)? {
            if r.key != bucket {
                continue; // a prefix-sharing bucket, not this exact one
            }
            if let Body::Population(p) = &r.body {
                if p.counts.len() != acc.len() {
                    continue;
                }
                let w = (-((now - r.at).max(0) as f64) / POOL_HALF_LIFE_MS).exp();
                for (a, c) in acc.iter_mut().zip(&p.counts) {
                    *a += w * *c as f64;
                }
                any = true;
            }
        }
        Ok(if any { acc } else { vec![] })
    }

    // ---- 1c: pooled range calibration across tables and time (docs/gossip.md) ----

    /// publish this node's range-calibration set for a bucket at a version; the key is bucket@version
    pub fn publish_range_set(
        &self,
        bucket: &str,
        version: u32,
        window_s: u64,
        grid: &[u16],
    ) -> Result<u64, String> {
        let key = format!("{bucket}@{version}");
        self.publish_body(
            &key,
            Body::RangeSet(body::RangeSet {
                bucket: bucket.to_string(),
                version,
                window_s,
                grid: grid.to_vec(),
            }),
        )
    }

    /// the fleet's current pooled range set for a bucket at `now`: the HIGHEST version anyone published, then the
    /// decayed-weighted mean of every origin's grid at that version. None when nothing is pooled.
    pub fn pooled_range_set(&self, bucket: &str, now: i64) -> Result<Option<Vec<f64>>, String> {
        let rows = self.query("range_set", &format!("{bucket}@"), 1_000_000)?;
        let latest = rows
            .iter()
            .filter_map(|r| match &r.body {
                Body::RangeSet(rs) if rs.bucket == bucket => Some(rs.version),
                _ => None,
            })
            .max();
        let Some(ver) = latest else {
            return Ok(None);
        };
        let mut acc: Vec<f64> = vec![];
        let mut wsum = 0f64;
        for r in &rows {
            if let Body::RangeSet(rs) = &r.body {
                if rs.bucket != bucket || rs.version != ver {
                    continue;
                }
                let w = (-((now - r.at).max(0) as f64) / POOL_HALF_LIFE_MS).exp();
                if acc.len() < rs.grid.len() {
                    acc.resize(rs.grid.len(), 0.0);
                }
                for (a, g) in acc.iter_mut().zip(&rs.grid) {
                    *a += w * *g as f64;
                }
                wsum += w;
            }
        }
        if wsum <= 0.0 {
            return Ok(None);
        }
        for a in &mut acc {
            *a /= wsum;
        }
        Ok(Some(acc))
    }

    // ---- Part 2: self-play / full-information corpus — behind the all-Kestrel proof gate (docs/gossip.md) ----
    //
    // HARD GATE: a self-play record carries EVERY seat's hole cards, so it may be emitted ONLY when every seat is a
    // verified Kestrel. That is enforced at the TYPE level: a `selfplay` body can be built only by publish_selfplay,
    // which demands an AllKestrelProof; the proof's fields are private, so it can be minted only by
    // prove_all_kestrel. The generic JSON path refuses the kind outright. Nothing can emit it on a human-seated
    // table — that is the one thing that keeps Part 2 from becoming the forbidden collusion case.

    /// the bytes a seat signs to prove it is the live occupant: this exact table, this seat, and a fresh nonce. A
    /// driver asks each seated node to sign these before minting a proof.
    pub fn seat_challenge_bytes(
        &self,
        platform: &str,
        table: &str,
        seat: u8,
        nonce: &[u8],
    ) -> Vec<u8> {
        seat_challenge(platform, table, seat, nonce)
    }

    /// mint an AllKestrelProof iff EVERY seat resolves to a fleet node that (1) holds a fresh, non-released `claim`
    /// on THIS exact platform/table at THAT seat and (2) answered the fresh seat-challenge `nonce` with a valid
    /// signature under its pinned key. Any failure (a seat that is not a claiming Kestrel, a bad or absent
    /// signature, an unknown key, the claimant scan limit hit) ⇒ None ⇒ no full-info record can be built. `seats`
    /// is (seat, node, challenge-signature) in seat order; `players` the seat-ordered names the record will carry.
    pub fn prove_all_kestrel(
        &self,
        platform: &str,
        table: &str,
        nonce: &[u8],
        seats: &[(u8, Node, Vec<u8>)],
        players: &[String],
        now: i64,
    ) -> Option<AllKestrelProof> {
        if players.is_empty() || seats.len() != players.len() {
            return None;
        }
        let key = format!("{platform}/{table}");
        let (claims, limit_hit) = self.fresh_claims(&key, now).ok()?;
        if limit_hit {
            return None; // too many fresh claims to be sure every seat is accounted for
        }
        for (seat, node, sig) in seats {
            let holds = claims
                .iter()
                .any(|(o, s, released)| o == node && *s == *seat && !*released);
            if !holds {
                return None; // this seat is not a fleet Kestrel currently claiming this exact table+seat
            }
            let pk = self.pinned_public(node)?;
            if !verify(&pk, &seat_challenge(platform, table, *seat, nonce), sig) {
                return None; // the live occupant did not answer the challenge
            }
        }
        Some(AllKestrelProof {
            platform: platform.into(),
            table: table.into(),
            players: players.to_vec(),
        })
    }

    /// emit a FULL-INFORMATION self-play hand (every seat's hole cards, actions, board, per-seat model). Requires an
    /// AllKestrelProof, so it is impossible to call on a table that seats a human. Returns the record's seq.
    pub fn publish_selfplay(
        &self,
        proof: &AllKestrelProof,
        hole: &[[u8; 2]],
        actions: Vec<body::Act>,
        board: &[u8],
        models: &[String],
    ) -> Result<u64, String> {
        if hole.len() != proof.players.len() {
            return Err("gossip selfplay: a hole-card pair for every seat".into());
        }
        let key = format!("{}/{}", proof.platform, proof.table);
        self.publish_body(
            &key,
            Body::Selfplay(body::SelfPlay {
                platform: proof.platform.clone(),
                table: proof.table.clone(),
                players: proof.players.clone(),
                hole: hole.to_vec(),
                actions,
                board: board.to_vec(),
                models: models.to_vec(),
            }),
        )
    }

    // ---- live events ----

    /// a live event to the whole fleet: not stored, delivered once to every Kestrel's event stream (this one's too)
    pub fn live(&self, topic: &str, data: &Value) -> Result<String, String> {
        let text = data.to_string();
        if topic.is_empty()
            || topic.len() > 64
            || topic.chars().any(char::is_control)
            || text.len() > MAX_LIVE
        {
            return Err(format!(
                "a live event: a topic of up to 64 characters, data up to {MAX_LIVE} bytes"
            ));
        }
        let mut l = Live {
            id: random(),
            origin: self.node,
            topic: topic.into(),
            data: text,
            at: now_ms(),
            hops: LIVE_HOPS,
            public: self.public,
            sig: vec![],
        };
        l.sig = self.signer.sign(&l.signed_bytes()).as_ref().to_vec();
        lock(&self.seen_live).insert(l.id, l.at);
        self.emit(
            json!({"type": "gossip", "event": "live", "origin": self.node_hex(), "topic": l.topic,
                         "data": data, "at": l.at, "mine": true}),
        );
        self.send_live(&l, None);
        Ok(hex(&l.id))
    }

    /// a live event from a peer: Some(to relay) if it is new, signed by its origin and recent
    fn take_live(&self, mut l: Live) -> Option<Live> {
        let now = now_ms();
        if node_of(&l.public) != l.origin
            || l.origin == self.node
            || l.topic.is_empty()
            || l.topic.len() > 64
            || l.topic.chars().any(char::is_control)
            || l.data.len() > MAX_LIVE
            || (now - l.at).abs() > LIVE_SKEW_MS
            || l.sig.len() != 64
            || !verify(&l.public, &l.signed_bytes(), &l.sig)
        {
            return None;
        }
        {
            let g = self.lock();
            let pinned: Option<Vec<u8>> =
                g.db.query_row(
                    "SELECT public FROM keys WHERE origin = ?1",
                    params![&l.origin[..]],
                    |r| r.get(0),
                )
                .optional()
                .ok()
                .flatten();
            if pinned.is_some_and(|k| k != l.public[..]) {
                return None;
            }
        }
        let data: Value = serde_json::from_str(&l.data).ok()?;
        {
            let mut seen = lock(&self.seen_live);
            seen.retain(|_, at| now - *at <= 2 * LIVE_SKEW_MS);
            if seen.insert(l.id, now).is_some() {
                return None;
            }
        }
        self.emit(
            json!({"type": "gossip", "event": "live", "origin": hex(&l.origin), "topic": l.topic,
                         "data": data, "at": l.at}),
        );
        if l.hops == 0 {
            return None;
        }
        l.hops -= 1;
        Some(l)
    }

    // ---- what the local API shows ----

    pub fn fleet(&self) -> Result<Value, String> {
        let (peers, dials) = self.net.snapshot();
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
            json!({"node": self.node_hex(), "advertise": self.advertise(),
                  "listen": self.local_addr().map(|a| a.to_string()), "peers": peers, "dials": dials,
                  "members": members, "records": counts}),
        )
    }

    /// downloads a peer's installed model over QUIC and installs it in `models`, checking every file against its
    /// model.json and model.json against the sha256 the record announced
    pub fn install_model(
        self: &Arc<Self>,
        origin: &str,
        name: &str,
        models: &Path,
    ) -> Result<Value, String> {
        let node = node_from_hex(origin).ok_or("origin: a node id (32 hex digits)")?;
        let rec = self
            .query("model", name, 1000)?
            .into_iter()
            .find(|r| r.origin == node && r.key == name)
            .ok_or_else(|| format!("no model {name} announced by {origin}"))?;
        let Body::Model(m) = &rec.body else {
            return Err("not a model record".into());
        };
        let want = hex(&m.sha256);
        let addr = self
            .query("health", "", 1000)?
            .into_iter()
            .find(|h| h.origin == node)
            .and_then(|h| match h.body {
                Body::Health(h) => Some(h.addr),
                _ => None,
            })
            .unwrap_or_default();
        let bytes = self.fetch_model(node, &addr, name)?;
        let tmp = std::env::temp_dir().join(format!("kestrel-gossip-{}", hex(&random::<8>())));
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

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// an installed model as a package (the folder, tar.gz), for a peer
pub fn package_model(models: &Path, name: &str) -> Result<Vec<u8>, String> {
    if !body::model_name_ok(name) || !models.join(name).join("model.json").is_file() {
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
        if !body::model_name_ok(&name) || !mj.is_file() {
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
mod tests;

/// a peers file: one host:port a line (commas also separate), blank lines and anything after # ignored
pub(crate) fn read_peers(f: &Path) -> std::io::Result<Vec<String>> {
    Ok(parse_peers(&std::fs::read_to_string(f)?))
}

pub(crate) fn parse_peers(text: &str) -> Vec<String> {
    text.lines()
        .flat_map(|l| l.split('#').next().unwrap_or("").split([',', ' ', '\t']))
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect()
}
