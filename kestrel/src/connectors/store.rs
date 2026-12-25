//! Kestrel's database (`store.cpp`): one SQLite file (kestrel.db beside settings.json by default) with every session,
//! every hand and every opponent's statistics. Each hand keeps the key fields in columns and its whole record as JSON
//! in `data`; SQLite's JSON functions read the rest. Thread-safe: one connection behind a mutex, write-ahead logging so
//! readers never block the tables. The same schema as the C++, so either reads the other's file.

use std::path::Path;
use std::sync::Mutex;

use rusqlite::types::ValueRef;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::core::luck::{luck_estimate, luck_hand, LuckHand};
use crate::core::net::{cosine, EMBED_DIM};

fn now_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64;
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // civil from days (Howard Hinnant's algorithm)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// a key of a record as text: "" when missing or null, a string as itself, anything else as its JSON
fn str_of(j: &Value, k: &str) -> String {
    match j.get(k) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
    }
}

/// a column as JSON: null, a number or text
fn col(v: ValueRef) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => json!(i),
        ValueRef::Real(f) => json!(f),
        ValueRef::Text(t) | ValueRef::Blob(t) => json!(String::from_utf8_lossy(t)),
    }
}

fn db<E: std::fmt::Display>(e: E) -> String {
    format!("database: {e}")
}

fn floats(b: &[u8]) -> Option<Vec<f32>> {
    if b.len() != EMBED_DIM * 4 {
        return None;
    }
    Some(
        b.as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_ne_bytes(*c))
            .collect(),
    )
}

/// one of Kestrel's decisions in a hand, with the network's embedding of the spot (net.rs, embed_hidden)
#[derive(Clone, Debug, Default)]
pub struct Spot {
    pub street: i32,
    /// the position and the move played ("raise to 2.5")
    pub pos: String,
    pub chose: String,
    pub vec: Vec<f32>,
}

pub struct Store {
    path: String,
    db: Mutex<Connection>,
    /// each heads-up hand's luck terms by hand id (an exact pre-flop equity costs ~2 ms, so results computes each once)
    luck: Mutex<std::collections::HashMap<i64, Option<LuckHand>>>,
    /// tests only: how many coming hand writes fail as if the file were busy
    #[cfg(test)]
    fail_hands: Mutex<u32>,
    /// tests only: hand write attempts, retries included
    #[cfg(test)]
    hand_tries: std::sync::atomic::AtomicU32,
}

/// the waits before each retry of a hand write that failed for a passing reason
const HAND_RETRY_MS: [u64; 3] = [50, 200, 500];

/// busy, locked or an I/O error can pass; a constraint or a missing table fails the same way every time
fn transient(e: &rusqlite::Error) -> bool {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked, SystemIoFailure};
    matches!(e, rusqlite::Error::SqliteFailure(f, _) if matches!(f.code, DatabaseBusy | DatabaseLocked | SystemIoFailure))
}

/// failed database writes: every one counted, at most one line a second on stderr so a dead disk cannot flood it
#[derive(Debug, Default)]
pub struct WriteErrors {
    pub count: u64,
    last: Option<std::time::Instant>,
    held: u64,
}

impl WriteErrors {
    pub fn note(&mut self, who: &str, e: &str) {
        self.count += 1;
        if self
            .last
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(1))
        {
            self.held += 1;
            return;
        }
        let held = std::mem::take(&mut self.held);
        let more = if held > 0 {
            format!(", {held} more not shown")
        } else {
            String::new()
        };
        eprintln!(
            "{who}: {e} ({} failed database writes so far{more})",
            self.count
        );
        self.last = Some(std::time::Instant::now());
    }
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT);
CREATE TABLE IF NOT EXISTS sessions (
  id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL,          -- session (a platform) or practice
  connector TEXT NOT NULL,
  model TEXT, solver TEXT,
  out_dir TEXT UNIQUE,         -- the session's folder of files
  started TEXT NOT NULL, ended TEXT,
  summary TEXT                 -- summary.json
);
CREATE TABLE IF NOT EXISTS hands (
  id INTEGER PRIMARY KEY,
  session_id INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  seq INTEGER NOT NULL,        -- 1, 2, ... within the session
  recorded TEXT NOT NULL,
  connector TEXT, hand TEXT,   -- the platform's hand id when it gives one
  model TEXT, solver TEXT,
  result_bb REAL,              -- Kestrel's result in big blinds (null when the record has none)
  data TEXT NOT NULL           -- the whole record, JSON
);
CREATE INDEX IF NOT EXISTS hands_by_session ON hands(session_id, seq);
CREATE INDEX IF NOT EXISTS hands_by_connector ON hands(connector, id);
CREATE TABLE IF NOT EXISTS opponents (
  platform TEXT NOT NULL, player TEXT NOT NULL,
  hands INTEGER, stats TEXT NOT NULL, updated TEXT NOT NULL,
  PRIMARY KEY (platform, player)
);
CREATE TABLE IF NOT EXISTS spots (
  id INTEGER PRIMARY KEY,
  hand_id INTEGER NOT NULL REFERENCES hands(id) ON DELETE CASCADE,
  model TEXT NOT NULL,         -- embeddings compare only within one network
  street INTEGER, pos TEXT, chose TEXT,
  vec BLOB NOT NULL            -- float32 x 128, length 1 (net.rs embed_hidden)
);
CREATE INDEX IF NOT EXISTS spots_by_model ON spots(model, id);
CREATE INDEX IF NOT EXISTS spots_by_hand ON spots(hand_id);
CREATE TABLE IF NOT EXISTS game_intents (
  id INTEGER PRIMARY KEY,
  ts INTEGER NOT NULL,
  format TEXT NOT NULL,        -- spin / cash / mtt / sng
  name TEXT NOT NULL,
  buyin REAL NOT NULL,
  score REAL NOT NULL          -- growth score at selection time
);
CREATE INDEX IF NOT EXISTS game_intents_by_format ON game_intents(format, id);
CREATE TABLE IF NOT EXISTS game_results (
  id INTEGER PRIMARY KEY,
  ts INTEGER NOT NULL,
  format TEXT NOT NULL,
  name TEXT NOT NULL,
  buyin REAL NOT NULL,
  cashout REAL NOT NULL,       -- scraped-balance delta (real currency)
  edge REAL NOT NULL           -- realized edge in ev units, for the prior
);
CREATE INDEX IF NOT EXISTS game_results_by_format ON game_results(format, id);
INSERT OR IGNORE INTO meta VALUES ('schema', '4');
UPDATE meta SET value = '4' WHERE key = 'schema';
"#;

/// the schema this build writes; a database from a newer build is refused, not relabelled (a rollback after a deploy)
const SCHEMA_VERSION: i64 = 4;

fn begin_session_in(
    c: &Connection,
    kind: &str,
    connector: &str,
    model: &str,
    solver: &str,
    out_dir: &str,
) -> Result<i64, String> {
    if !out_dir.is_empty() {
        // the same folder again (a resumed session): its row
        let got: Option<i64> = c
            .query_row(
                "SELECT id FROM sessions WHERE out_dir = ?",
                [out_dir],
                |r| r.get(0),
            )
            .optional()
            .map_err(db)?;
        if let Some(id) = got {
            return Ok(id);
        }
    }
    let dir: Option<&str> = if out_dir.is_empty() {
        None
    } else {
        Some(out_dir)
    };
    c.execute(
        "INSERT INTO sessions (kind, connector, model, solver, out_dir, started) VALUES (?, ?, ?, ?, ?, ?)",
        params![kind, connector, model, solver, dir, now_utc()],
    )
    .map_err(db)?;
    Ok(c.last_insert_rowid())
}

fn end_session_in(c: &Connection, session: i64, summary: &Value) -> Result<(), String> {
    c.execute(
        "UPDATE sessions SET ended = ?, summary = ? WHERE id = ?",
        params![now_utc(), summary.to_string(), session],
    )
    .map_err(db)?;
    Ok(())
}

fn add_hand_in(c: &Connection, session: i64, h: &Value) -> Result<i64, String> {
    try_add_hand(c, session, h).map_err(db)
}

fn try_add_hand(c: &Connection, session: i64, h: &Value) -> rusqlite::Result<i64> {
    let seq: i64 = c.query_row(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM hands WHERE session_id = ?",
        [session],
        |r| r.get(0),
    )?;
    let mut hand = str_of(h, "hand_id");
    if hand.is_empty() {
        hand = str_of(h, "hand");
    }
    let result: Option<f64> = h
        .get("result_bb")
        .filter(|v| v.is_number())
        .and_then(Value::as_f64);
    c.execute(
        "INSERT INTO hands (session_id, seq, recorded, connector, hand, model, solver, result_bb, data) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            session,
            seq,
            now_utc(),
            str_of(h, "connector"),
            hand,
            str_of(h, "model"),
            str_of(h, "solver"),
            result,
            h.to_string()
        ],
    )?;
    Ok(c.last_insert_rowid())
}

/// practice hands recorded twice in one session: before table ids continued across restarts, a new table reused an
/// old one's folder, session row and seed, and so replayed its tournaments exactly. Keeps the first copy. Only
/// practice: a platform's records can match without being one hand (the same cards folded the same way)
fn dedupe_practice_in(c: &Connection) -> Result<usize, String> {
    c.execute(
        "DELETE FROM hands WHERE connector = 'practice' AND id NOT IN \
         (SELECT MIN(id) FROM hands WHERE connector = 'practice' GROUP BY session_id, data)",
        [],
    )
    .map_err(db)
}

/// BEGIN, the work, then COMMIT, or ROLLBACK and the error
fn in_transaction<T>(
    c: &Connection,
    f: impl FnOnce(&Connection) -> Result<T, String>,
) -> Result<T, String> {
    c.execute_batch("BEGIN").map_err(db)?;
    match f(c) {
        Ok(v) => {
            c.execute_batch("COMMIT").map_err(db)?;
            Ok(v)
        }
        Err(e) => {
            let _ = c.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// why a database did not open, in SQLite's own words as the C++ reports them (sqlite3_errmsg); rusqlite's message
/// adds the path, which the caller already names
fn open_error(e: &rusqlite::Error) -> String {
    match e {
        rusqlite::Error::SqliteFailure(f, _) => {
            // SAFETY: sqlite3_errstr returns a static, NUL-terminated string for any code
            let msg = unsafe {
                std::ffi::CStr::from_ptr(rusqlite::ffi::sqlite3_errstr(f.extended_code.get()))
            };
            msg.to_string_lossy().into_owned()
        }
        e => e.to_string(),
    }
}

impl Store {
    /// creates the file and its tables if needed; Err if it cannot
    pub fn open(path: &str) -> Result<Store, String> {
        if let Some(dir) = Path::new(path)
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
        {
            let _ = std::fs::create_dir_all(dir);
        }
        let c =
            Connection::open(path).map_err(|e| format!("database {path}: {}", open_error(&e)))?;
        c.busy_timeout(std::time::Duration::from_millis(5000))
            .map_err(db)?;
        c.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))
            .map_err(db)?;
        c.execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;")
            .map_err(db)?;
        let has_meta: bool = c
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'meta'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .map_err(db)?
            > 0;
        let mut old = SCHEMA_VERSION;
        if has_meta {
            let v: Option<String> = c
                .query_row("SELECT value FROM meta WHERE key = 'schema'", [], |r| {
                    r.get(0)
                })
                .optional()
                .map_err(db)?;
            let v = v.and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
            old = v;
            if v > SCHEMA_VERSION {
                return Err(format!(
                    "database {path} has schema {v}, newer than this Kestrel's {SCHEMA_VERSION}: use a newer \
                     Kestrel, or a backup made before the upgrade"
                ));
            }
        }
        c.execute_batch(SCHEMA).map_err(db)?;
        if old < 4 {
            let n = dedupe_practice_in(&c)?;
            if n > 0 {
                eprintln!("kestreld: {path}: removed {n} repeated practice hands (schema 4)");
            }
        }
        Ok(Store {
            path: path.to_string(),
            db: Mutex::new(c),
            luck: Mutex::new(Default::default()),
            #[cfg(test)]
            fail_hands: Default::default(),
            #[cfg(test)]
            hand_tries: Default::default(),
        })
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// a consistent copy of the whole database at `dest` (a new file), safe while the server writes to it
    pub fn backup(&self, dest: &str) -> Result<(), String> {
        if Path::new(dest).exists() {
            return Err(format!("{dest} exists"));
        }
        if let Some(dir) = Path::new(dest)
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
        {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        self.conn().execute("VACUUM INTO ?", [dest]).map_err(db)?;
        Ok(())
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// kind: session (a platform), practice; out_dir: the session's folder (unique: importing it again reuses the row)
    pub fn begin_session(
        &self,
        kind: &str,
        connector: &str,
        model: &str,
        solver: &str,
        out_dir: &str,
    ) -> Result<i64, String> {
        begin_session_in(&self.conn(), kind, connector, model, solver, out_dir)
    }

    pub fn end_session(&self, session: i64, summary: &Value) -> Result<(), String> {
        end_session_in(&self.conn(), session, summary)
    }

    /// removes repeated practice hands (see dedupe_practice_in); returns how many
    pub fn dedupe_practice(&self) -> Result<usize, String> {
        dedupe_practice_in(&self.conn())
    }

    /// one line of hands.jsonl; returns its row id. A busy, locked or I/O failure is retried after a short wait
    /// (the connection is released meanwhile), so a moment's contention does not lose the hand
    pub fn add_hand(&self, session: i64, hand: &Value) -> Result<i64, String> {
        let mut waits = HAND_RETRY_MS.iter();
        loop {
            match self.try_add_hand(session, hand) {
                Err(e) if transient(&e) => match waits.next() {
                    Some(&ms) => std::thread::sleep(std::time::Duration::from_millis(ms)),
                    None => return Err(db(e)),
                },
                r => return r.map_err(db),
            }
        }
    }

    fn try_add_hand(&self, session: i64, hand: &Value) -> rusqlite::Result<i64> {
        #[cfg(test)]
        {
            use std::sync::atomic::Ordering::SeqCst;
            self.hand_tries.fetch_add(1, SeqCst);
            let mut left = self.fail_hands.lock().unwrap_or_else(|e| e.into_inner());
            if *left > 0 {
                *left -= 1;
                let busy = rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY);
                return Err(rusqlite::Error::SqliteFailure(busy, None));
            }
        }
        try_add_hand(&self.conn(), session, hand)
    }

    /// tests: the next n hand writes fail as busy
    #[cfg(test)]
    pub(crate) fn fail_next_hands(&self, n: u32) {
        *self.fail_hands.lock().unwrap_or_else(|e| e.into_inner()) = n;
    }

    /// tests: hand write attempts so far, retries included
    #[cfg(test)]
    pub(crate) fn hand_tries(&self) -> u32 {
        self.hand_tries.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// record an intended game entry (the dry-run selector logs what it would buy)
    pub fn add_game_intent(
        &self,
        format: &str,
        name: &str,
        buyin: f64,
        score: f64,
        ts: i64,
    ) -> Result<(), String> {
        self.conn()
            .execute(
                "INSERT INTO game_intents (ts, format, name, buyin, score) VALUES (?, ?, ?, ?, ?)",
                params![ts, format, name, buyin, score],
            )
            .map_err(db)?;
        Ok(())
    }

    /// record a realized game result (Phase 1b): `net` is the scraped-balance
    /// delta (→ `cashout`), `edge` the realized ev adjustment the prior reads.
    pub fn add_game_result(
        &self,
        format: &str,
        name: &str,
        buyin: f64,
        net: f64,
        edge: f64,
        ts: i64,
    ) -> Result<(), String> {
        self.conn()
            .execute(
                "INSERT INTO game_results (ts, format, name, buyin, cashout, edge) VALUES (?, ?, ?, ?, ?, ?)",
                params![ts, format, name, buyin, net, edge],
            )
            .map_err(db)?;
        Ok(())
    }

    /// how many intents have been logged (for tests / telemetry)
    pub fn game_intent_count(&self) -> Result<i64, String> {
        self.conn()
            .query_row("SELECT COUNT(*) FROM game_intents", [], |r| r.get(0))
            .map_err(db)
    }

    /// realized edges for a format, oldest first (empty until Phase 1b writes results)
    pub fn game_result_edges(&self, format: &str) -> Result<Vec<f64>, String> {
        let c = self.conn();
        let mut s = c
            .prepare("SELECT edge FROM game_results WHERE format = ? ORDER BY id")
            .map_err(db)?;
        let rows = s.query_map([format], |r| r.get::<_, f64>(0)).map_err(db)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(db)?);
        }
        Ok(out)
    }

    pub fn add_spots(&self, hand: i64, model: &str, spots: &[Spot]) -> Result<(), String> {
        let c = self.conn();
        in_transaction(&c, |c| {
            let mut s = c
                .prepare("INSERT INTO spots (hand_id, model, street, pos, chose, vec) VALUES (?, ?, ?, ?, ?, ?)")
                .map_err(db)?;
            for sp in spots {
                if sp.vec.len() != EMBED_DIM {
                    continue;
                }
                let bytes: Vec<u8> = sp.vec.iter().flat_map(|x| x.to_ne_bytes()).collect();
                s.execute(params![
                    hand,
                    model,
                    sp.street as i64,
                    sp.pos,
                    sp.chose,
                    bytes
                ])
                .map_err(db)?;
            }
            Ok(())
        })
    }

    /// a stored spot's embedding and its model (None: no such spot, or not an embedding)
    pub fn spot_vec(&self, spot: i64) -> Result<Option<(Vec<f32>, String)>, String> {
        let c = self.conn();
        let got: Option<(String, Vec<u8>)> = c
            .query_row("SELECT model, vec FROM spots WHERE id = ?", [spot], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()
            .map_err(db)?;
        Ok(got.and_then(|(m, b)| floats(&b).map(|v| (v, m))))
    }

    /// the k stored spots of the same model most like vec (cosine similarity), each with its hand's record; scans the
    /// newest `scan` spots
    pub fn similar(
        &self,
        model: &str,
        vec: &[f32],
        k: usize,
        exclude: i64,
        scan: i64,
    ) -> Result<Value, String> {
        if vec.len() != EMBED_DIM {
            return Ok(json!([]));
        }
        let c = self.conn();
        // (similarity, id), the best k by similarity then the newer id, as the C++'s heap keeps them
        let mut best: Vec<(f32, i64)> = vec![];
        {
            let mut s = c
                .prepare("SELECT id, vec FROM spots WHERE model = ? ORDER BY id DESC LIMIT ?")
                .map_err(db)?;
            let mut rows = s.query(params![model, scan]).map_err(db)?;
            while let Some(r) = rows.next().map_err(db)? {
                let id: i64 = r.get(0).map_err(db)?;
                let ValueRef::Blob(b) = r.get_ref(1).map_err(db)? else {
                    continue;
                };
                if id == exclude {
                    continue;
                }
                let Some(p) = floats(b) else { continue };
                let sim = cosine(vec, &p);
                if best.len() < k {
                    best.push((sim, id));
                } else if let Some(min) = best
                    .iter()
                    .copied()
                    .min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
                {
                    if sim > min.0 {
                        let at = best.iter().position(|x| *x == min).expect("found");
                        best[at] = (sim, id);
                    }
                }
            }
        }
        best.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
        let mut out = vec![];
        let mut q = c
            .prepare(
                "SELECT sp.street, sp.pos, sp.chose, sp.hand_id, h.session_id, h.result_bb, h.data FROM spots sp \
                 JOIN hands h ON h.id = sp.hand_id WHERE sp.id = ?",
            )
            .map_err(db)?;
        for (sim, id) in best {
            let row = q
                .query_row([id], |r| {
                    let cols: Vec<Value> = (0..6)
                        .map(|k| r.get_ref(k).map(col).unwrap_or(Value::Null))
                        .collect();
                    let data: String = r.get(6)?;
                    Ok((cols, data))
                })
                .optional()
                .map_err(db)?;
            let Some((cols, data)) = row else { continue };
            let h: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
            out.push(json!({"spot": id, "similarity": sim, "street": cols[0], "pos": cols[1], "chose": cols[2],
                            "hand_id": cols[3], "session": cols[4], "result_bb": cols[5], "hand": h}));
        }
        Ok(Value::Array(out))
    }

    /// the whole opponent book, {platform: {username: stats}}: every player's row replaced in one transaction
    pub fn put_opponents(&self, book: &Value) -> Result<(), String> {
        let c = self.conn();
        in_transaction(&c, |c| {
            let t = now_utc();
            let mut s = c
                .prepare(
                    "INSERT INTO opponents (platform, player, hands, stats, updated) VALUES (?, ?, ?, ?, ?) \
                     ON CONFLICT (platform, player) DO UPDATE SET hands = excluded.hands, stats = excluded.stats, \
                     updated = excluded.updated",
                )
                .map_err(db)?;
            for (plat, players) in book.as_object().into_iter().flatten() {
                for (name, st) in players.as_object().into_iter().flatten() {
                    let hands: Option<i64> = st.get("hands").filter(|v| v.is_number()).map(|v| {
                        v.as_i64()
                            .unwrap_or_else(|| v.as_f64().unwrap_or(0.0) as i64)
                    });
                    s.execute(params![plat, name, hands, st.to_string(), t])
                        .map_err(db)?;
                }
            }
            Ok(())
        })
    }

    /// {path, sessions, hands, opponents, spots}
    pub fn stats(&self) -> Result<Value, String> {
        let c = self.conn();
        let mut j = json!({"path": self.path});
        for t in ["sessions", "hands", "opponents", "spots"] {
            let n: i64 = c
                .query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0))
                .map_err(db)?;
            j[t] = json!(n);
        }
        Ok(j)
    }

    /// newest first, with each one's hands and result
    pub fn sessions(&self, limit: i64, offset: i64) -> Result<Value, String> {
        let c = self.conn();
        let mut s = c
            .prepare(
                "SELECT s.id, s.kind, s.connector, s.model, s.solver, s.out_dir, s.started, s.ended, \
                 COUNT(h.id), SUM(h.result_bb) FROM sessions s LEFT JOIN hands h ON h.session_id = s.id \
                 GROUP BY s.id ORDER BY s.id DESC LIMIT ? OFFSET ?",
            )
            .map_err(db)?;
        let mut rows = s.query(params![limit, offset]).map_err(db)?;
        let mut out = vec![];
        while let Some(r) = rows.next().map_err(db)? {
            let cols: Vec<Value> = (0..10)
                .map(|k| r.get_ref(k).map(col).unwrap_or(Value::Null))
                .collect();
            let n = cols[8].as_i64().unwrap_or(0);
            let total = cols[9].clone();
            let bb100 = if n != 0 && total.is_number() {
                json!(total.as_f64().unwrap_or(0.0) / n as f64 * 100.0)
            } else {
                Value::Null
            };
            out.push(json!({"id": cols[0], "kind": cols[1], "connector": cols[2], "model": cols[3], "solver": cols[4],
                            "out_dir": cols[5], "started": cols[6], "ended": cols[7], "hands": n, "result_bb": total,
                            "bb100": bb100}));
        }
        Ok(Value::Array(out))
    }

    /// totals by kind, connector and model over every recorded hand: bb won, bb/100 with its 95% interval, the
    /// cumulative result (at most `points` points, by hand), and on the heads-up connectors in `hu` (name: big blind
    /// and stack, in chips) the luck-adjusted rate over the hands whose cards were shown. kind "": any
    pub fn results(
        &self,
        kind: &str,
        points: usize,
        hu: &std::collections::HashMap<String, (i64, i64)>,
    ) -> Result<Value, String> {
        let c = self.conn();
        let mut s = c
            .prepare(
                "SELECT s.kind, s.connector, COALESCE(s.model, ''), COUNT(DISTINCT s.id), COUNT(h.result_bb), \
                 COALESCE(SUM(h.result_bb), 0), COALESCE(SUM(h.result_bb * h.result_bb), 0), MIN(s.started), \
                 MAX(COALESCE(h.recorded, s.started)), COALESCE(NULLIF(h.solver, ''), NULLIF(s.solver, ''), 'none') FROM sessions s LEFT JOIN hands h ON h.session_id = s.id \
                 WHERE (?1 = '' OR s.kind = ?1) GROUP BY 1, 2, 3, 10 HAVING COUNT(h.result_bb) > 0 ORDER BY MAX(COALESCE(h.recorded, s.started)) DESC",
            )
            .map_err(db)?;
        let mut rows = s.query([kind]).map_err(db)?;
        let mut groups: Vec<Value> = vec![];
        let mut index = std::collections::HashMap::new();
        while let Some(r) = rows.next().map_err(db)? {
            let key: (String, String, String, String) = (
                r.get(0).map_err(db)?,
                r.get(1).map_err(db)?,
                r.get(2).map_err(db)?,
                r.get(9).map_err(db)?,
            );
            let n: i64 = r.get(4).map_err(db)?;
            let (sum, sq): (f64, f64) = (r.get(5).map_err(db)?, r.get(6).map_err(db)?);
            let (bb100, ci) = if n > 0 {
                let m = sum / n as f64;
                let var = if n > 1 {
                    (sq - n as f64 * m * m).max(0.0) / (n - 1) as f64
                } else {
                    0.0
                };
                let half = 1.96 * (var / n as f64).sqrt() * 100.0;
                (
                    json!(m * 100.0),
                    json!([m * 100.0 - half, m * 100.0 + half]),
                )
            } else {
                (Value::Null, Value::Null)
            };
            index.insert(key.clone(), (groups.len(), n, 0i64, 0.0f64));
            groups.push(json!({"kind": key.0, "connector": key.1, "model": key.2, "solver": key.3,
                               "sessions": r.get::<_, i64>(3).map_err(db)?, "hands": n, "won_bb": sum,
                               "bb100": bb100, "ci95": ci, "first": col(r.get_ref(7).map_err(db)?),
                               "last": col(r.get_ref(8).map_err(db)?), "luck": Value::Null, "series": [[0, 0.0]]}));
        }
        drop(rows);
        drop(s);
        let mut s = c
            .prepare(
                "SELECT s.kind, s.connector, COALESCE(s.model, ''), h.result_bb, h.id, \
                 instr(?2, ',' || s.connector || ',') > 0, COALESCE(NULLIF(h.solver, ''), NULLIF(s.solver, ''), 'none') FROM hands h \
                 JOIN sessions s ON s.id = h.session_id WHERE h.result_bb IS NOT NULL AND (?1 = '' OR s.kind = ?1) \
                 ORDER BY h.id",
            )
            .map_err(db)?;
        let names = format!(",{},", hu.keys().cloned().collect::<Vec<_>>().join(","));
        let mut rows = s.query(params![kind, names]).map_err(db)?;
        let points = points.max(2) as i64;
        let mut hu_ids: Vec<(usize, i64)> = vec![];
        while let Some(r) = rows.next().map_err(db)? {
            let key: (String, String, String, String) = (
                r.get(0).map_err(db)?,
                r.get(1).map_err(db)?,
                r.get(2).map_err(db)?,
                r.get(6).map_err(db)?,
            );
            let Some(g) = index.get_mut(&key) else {
                continue;
            };
            g.2 += 1;
            g.3 += r.get::<_, f64>(3).map_err(db)?;
            if r.get::<_, bool>(5).map_err(db)? {
                hu_ids.push((g.0, r.get(4).map_err(db)?));
            }
            let step = (g.1 + points - 1) / points;
            if g.2 % step == 0 || g.2 == g.1 {
                if let Some(a) = groups[g.0]["series"].as_array_mut() {
                    a.push(json!([g.2, g.3]));
                }
            }
        }
        drop(rows);
        drop(s);
        let luck = self.luck_of(&c, &hu_ids, &groups, hu)?;
        for (g, l) in groups.iter_mut().zip(&luck) {
            if l.len() >= 2 {
                g["luck"] = luck_estimate(l, 1).to_json();
            }
        }
        Ok(Value::Array(groups))
    }

    /// the luck terms of these (group, hand id)s, by group: from the cache, else read and computed on every core
    fn luck_of(
        &self,
        c: &Connection,
        ids: &[(usize, i64)],
        groups: &[Value],
        hu: &std::collections::HashMap<String, (i64, i64)>,
    ) -> Result<Vec<Vec<LuckHand>>, String> {
        let mut cache = self.luck.lock().unwrap_or_else(|e| e.into_inner());
        let todo: Vec<i64> = ids
            .iter()
            .map(|x| x.1)
            .filter(|id| !cache.contains_key(id))
            .collect();
        if !todo.is_empty() {
            let mut q = c
                .prepare("SELECT connector, data FROM hands WHERE id = ?")
                .map_err(db)?;
            let mut work = Vec::with_capacity(todo.len());
            for id in &todo {
                let (conn, data): (String, String) = q
                    .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
                    .map_err(db)?;
                work.push((*id, conn, data));
            }
            let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
            let chunk = work.len().div_ceil(threads).max(1);
            let done: Vec<(i64, Option<LuckHand>)> = std::thread::scope(|sc| {
                let parts: Vec<_> = work
                    .chunks(chunk)
                    .map(|part| {
                        sc.spawn(move || {
                            part.iter()
                                .map(|(id, conn, data)| {
                                    let (big, stack) = hu.get(conn).copied().unwrap_or((0, 0));
                                    let h =
                                        serde_json::from_str::<Value>(data).unwrap_or(Value::Null);
                                    (*id, luck_hand(&h, big, stack).ok().flatten())
                                })
                                .collect::<Vec<_>>()
                        })
                    })
                    .collect();
                parts
                    .into_iter()
                    .flat_map(|p| p.join().unwrap_or_default())
                    .collect()
            });
            cache.extend(done);
        }
        let mut out = vec![vec![]; groups.len()];
        for (g, id) in ids {
            if let Some(Some(l)) = cache.get(id) {
                out[*g].push(*l);
            }
        }
        Ok(out)
    }

    /// hands, newest first; session 0: any; connector "": any
    pub fn hands(
        &self,
        session: i64,
        connector: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Value, String> {
        let c = self.conn();
        let mut s = c
            .prepare(
                "SELECT id, session_id, seq, recorded, data FROM hands WHERE (?1 = 0 OR session_id = ?1) \
                 AND (?2 = '' OR connector = ?2) ORDER BY id DESC LIMIT ?3 OFFSET ?4",
            )
            .map_err(db)?;
        let mut rows = s
            .query(params![session, connector, limit, offset])
            .map_err(db)?;
        let mut out = vec![];
        while let Some(r) = rows.next().map_err(db)? {
            let cols: Vec<Value> = (0..4)
                .map(|k| r.get_ref(k).map(col).unwrap_or(Value::Null))
                .collect();
            let data: String = r.get(4).unwrap_or_default();
            let h: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
            out.push(json!({"id": cols[0], "session": cols[1], "seq": cols[2], "recorded": cols[3], "hand": h}));
        }
        Ok(Value::Array(out))
    }

    /// every hand's whole-table record (its "table": players, actions, shown cards) on a connector ("" all), in the
    /// order played, and Kestrel's own name there (from the first record)
    pub fn tables(&self, connector: &str) -> Result<(Vec<Value>, String), String> {
        let c = self.conn();
        let mut s = c
            .prepare(
                "SELECT data FROM hands WHERE (?1 = '' OR connector = ?1) ORDER BY session_id, seq",
            )
            .map_err(db)?;
        let mut rows = s.query([connector]).map_err(db)?;
        let (mut out, mut me) = (vec![], String::new());
        while let Some(r) = rows.next().map_err(db)? {
            let data: String = r.get(0).unwrap_or_default();
            let Ok(mut h) = serde_json::from_str::<Value>(&data) else {
                continue;
            };
            let Some(t) = h
                .get_mut("table")
                .filter(|t| t.is_object())
                .map(Value::take)
            else {
                continue;
            };
            if out.is_empty() {
                me = t
                    .get("me")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
            }
            out.push(t);
        }
        Ok((out, me))
    }

    /// a session folder's hands.jsonl (and summary.json), for history recorded before the database; returns the hands
    /// added (0 when that folder is already in the database)
    pub fn import_dir(&self, dir: &str) -> Result<usize, String> {
        let d = Path::new(dir);
        let Ok(text) = std::fs::read_to_string(d.join("hands.jsonl")) else {
            return Ok(0);
        };
        let key = normal_absolute(d);
        let c = self.conn(); // the whole import, so no other write lands inside its transaction
        let got: Option<i64> = c
            .query_row("SELECT id FROM sessions WHERE out_dir = ?", [&key], |r| {
                r.get(0)
            })
            .optional()
            .map_err(db)?;
        if got.is_some() {
            return Ok(0); // already in the database
        }
        let mut lines: Vec<Value> = text
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(Value::is_object)
            .collect();
        let name = d
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let practice = name.contains("practice");
        let mut connector = if practice {
            "practice".to_string()
        } else {
            String::new()
        };
        let (mut model, mut solver) = (String::new(), String::new());
        for h in &lines {
            if connector.is_empty() {
                connector = str_of(h, "connector");
            }
            if model.is_empty() {
                model = str_of(h, "model");
            }
            if solver.is_empty() {
                solver = str_of(h, "solver");
            }
        }
        if connector.is_empty() {
            connector = name;
        }
        let n = lines.len();
        in_transaction(&c, |c| {
            let sid = begin_session_in(
                c,
                if practice { "practice" } else { "session" },
                &connector,
                &model,
                &solver,
                &key,
            )?;
            for h in lines.iter_mut() {
                if practice && h.get("connector").is_none() {
                    h["connector"] = json!("practice");
                }
                add_hand_in(c, sid, h)?;
            }
            if let Some(sum) = std::fs::read(d.join("summary.json"))
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            {
                end_session_in(c, sid, &sum)?;
            }
            Ok(())
        })?;
        Ok(n)
    }
}

/// std::filesystem::absolute(p).lexically_normal()
fn normal_absolute(p: &Path) -> String {
    use std::path::Component;
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    let mut out = std::path::PathBuf::new();
    for c in abs.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    None | Some(Component::RootDir)
                ) {
                    out.pop();
                }
            }
            c => out.push(c.as_os_str()),
        }
    }
    let mut s = out.display().to_string();
    if p.as_os_str().to_string_lossy().ends_with('/') && !s.ends_with('/') {
        s.push('/'); // lexically_normal keeps a trailing separator
    }
    s
}

#[cfg(test)]
mod game_result_tests {
    use super::*;

    #[test]
    fn add_game_result_roundtrips_edge() {
        let dir = std::env::temp_dir().join(format!("kstore-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let st = Store::open(dir.join("t.db").to_str().unwrap()).unwrap();
        st.add_game_result("spin", "s", 5.0, 2.5, 0.123, 1).unwrap();
        assert_eq!(st.game_result_edges("spin").unwrap(), vec![0.123]);
    }
}

#[cfg(test)]
mod dedupe_tests {
    use super::*;

    fn count(st: &Store, sql: &str) -> i64 {
        st.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn upgrading_removes_replayed_practice_hands_only() {
        let dir = std::env::temp_dir().join(format!("kstore-dedupe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.db");
        let path = path.to_str().unwrap();
        {
            let st = Store::open(path).unwrap();
            let p = st
                .begin_session("practice", "practice", "nm25", "none", "/s/1-practice")
                .unwrap();
            let q = st
                .begin_session("practice", "practice", "nm25", "none", "/s/2-practice")
                .unwrap();
            let s = st
                .begin_session("session", "slumbot", "hu-blueprint", "none", "/s/3-slumbot")
                .unwrap();
            let a = json!({"connector": "practice", "hand": 1, "log": ["raise", "fold"]});
            let b = json!({"connector": "practice", "hand": 2, "log": ["call"]});
            let f = json!({"connector": "slumbot", "action": "f", "hole": ["3d", "2c"], "result_bb": -0.5});
            // session p replayed its first two hands; q played one of the same hands once; slumbot folded the same
            // cards twice in two different hands
            for h in [&a, &b, &a, &b, &a] {
                st.add_hand(p, h).unwrap();
            }
            st.add_hand(q, &a).unwrap();
            st.add_hand(s, &f).unwrap();
            st.add_hand(s, &f).unwrap();
            assert_eq!(count(&st, "SELECT COUNT(*) FROM hands"), 8);
            // as a database written before schema 4
            st.conn()
                .execute("UPDATE meta SET value = '3' WHERE key = 'schema'", [])
                .unwrap();
        }
        let st = Store::open(path).unwrap();
        assert_eq!(
            count(&st, "SELECT COUNT(*) FROM hands WHERE session_id = 1"),
            2,
            "one copy of each replayed hand"
        );
        assert_eq!(
            count(&st, "SELECT MIN(seq) FROM hands WHERE session_id = 1"),
            1,
            "the first copies are kept"
        );
        assert_eq!(
            count(&st, "SELECT COUNT(*) FROM hands WHERE session_id = 2"),
            1,
            "another session's copy stays"
        );
        assert_eq!(
            count(
                &st,
                "SELECT COUNT(*) FROM hands WHERE connector = 'slumbot'"
            ),
            2,
            "platform hands stay"
        );
        assert_eq!(
            count(
                &st,
                "SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'schema'"
            ),
            4
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod results_tests {
    use super::*;

    #[test]
    fn results_total_by_model_with_luck_on_heads_up_connectors() {
        let dir = std::env::temp_dir().join(format!("kstore-results-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let st = Store::open(dir.join("t.db").to_str().unwrap()).unwrap();
        let a = st
            .begin_session("session", "slumbot", "hu-blueprint", "none", "/r/1")
            .unwrap();
        let b = st
            .begin_session("session", "slumbot", "hu-blueprint", "none", "/r/2")
            .unwrap();
        let p = st
            .begin_session("practice", "practice", "nm51", "none", "/r/3")
            .unwrap();
        // shown cards, all-in pre-flop, so luck_hand can read them
        let hand = |r: f64, mine: [&str; 2]| {
            json!({"connector": "slumbot", "result_bb": r, "hole": mine, "their_hole": ["2c", "7d"], "pos": 1,
                   "action": "b20000c", "board": ["3s", "8h", "Jd", "4c", "9s"]})
        };
        for (s, r) in [(a, 1.0), (a, -0.5), (b, 2.0), (b, 0.5)] {
            st.add_hand(
                s,
                &hand(r, if r > 0.0 { ["Ah", "Kh"] } else { ["5h", "6h"] }),
            )
            .unwrap();
        }
        st.add_hand(p, &json!({"connector": "practice", "result_bb": -1.0}))
            .unwrap();
        st.add_hand(p, &json!({"connector": "practice"})).unwrap();
        let hu: std::collections::HashMap<String, (i64, i64)> =
            [("slumbot".to_string(), (100, 20000))].into();
        let z = st
            .begin_session("practice", "practice", "nm30", "none", "/r/4")
            .unwrap();
        st.add_hand(z, &json!({"connector": "practice"})).unwrap();
        // a hand's own solver wins over its session's: the re-solve rows must not pool with blueprint-only ones
        let c = st
            .begin_session("session", "slumbot", "hu-blueprint", "none", "/r/5")
            .unwrap();
        let mut rs = hand(-2.0, ["5h", "6h"]);
        rs["solver"] = json!("kestrel-river");
        st.add_hand(c, &rs).unwrap();
        let all = st.results("", 1000, &hu).unwrap();
        let all = all.as_array().unwrap();
        assert_eq!(all.len(), 3, "a group with no hand results (z) is left out");
        let r = all.iter().find(|g| g["solver"] == "kestrel-river").unwrap();
        assert_eq!(
            (r["model"].as_str(), r["hands"].as_i64()),
            (Some("hu-blueprint"), Some(1))
        );
        let g = all
            .iter()
            .find(|g| g["model"] == "hu-blueprint" && g["solver"] == "none")
            .unwrap();
        assert_eq!(g["sessions"], 2);
        assert_eq!(g["hands"], 4);
        assert_eq!(g["won_bb"], 3.0);
        assert_eq!(g["bb100"], 75.0);
        assert_eq!(
            g["series"],
            json!([[0, 0.0], [1, 1.0], [2, 0.5], [3, 2.5], [4, 3.0]])
        );
        assert_eq!(g["luck"]["hands"], 4, "every shown hand is measured");
        let pr = all.iter().find(|g| g["model"] == "nm51").unwrap();
        assert_eq!(pr["hands"], 1, "a hand without a result is not counted");
        assert!(pr["luck"].is_null(), "not a heads-up connector");
        assert!(st.results("", 1000, &Default::default()).unwrap()[0]["luck"].is_null());
        assert_eq!(
            st.results("practice", 1000, &hu)
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let few = st.results("session", 2, &hu).unwrap();
        let few = few.as_array().unwrap();
        let few = few.iter().find(|g| g["solver"] == "none").unwrap();
        assert_eq!(few["series"], json!([[0, 0.0], [2, 0.5], [4, 3.0]]));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    fn store(tag: &str) -> (Store, i64) {
        let dir = std::env::temp_dir().join(format!("kstore-retry-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let st = Store::open(dir.join("t.db").to_str().unwrap()).unwrap();
        let sid = st
            .begin_session("session", "slumbot", "hu", "none", dir.to_str().unwrap())
            .unwrap();
        (st, sid)
    }

    fn hands(st: &Store) -> i64 {
        st.conn()
            .query_row("SELECT COUNT(*) FROM hands", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn a_busy_hand_write_is_retried_until_it_lands() {
        let (st, sid) = store("busy");
        st.fail_next_hands(2);
        assert!(st.add_hand(sid, &json!({"hand": 1})).is_ok());
        assert_eq!(st.hand_tries(), 3);
        assert_eq!(hands(&st), 1);
    }

    #[test]
    fn a_write_still_busy_after_its_retries_fails_and_the_next_one_lands() {
        let (st, sid) = store("dead");
        st.fail_next_hands(10);
        let e = st.add_hand(sid, &json!({"hand": 1})).unwrap_err();
        assert!(e.contains("database"), "{e}");
        assert_eq!(st.hand_tries(), 1 + HAND_RETRY_MS.len() as u32);
        st.fail_next_hands(0);
        assert!(st.add_hand(sid, &json!({"hand": 2})).is_ok());
        assert_eq!(hands(&st), 1);
    }

    #[test]
    fn a_constraint_violation_is_not_retried() {
        let (st, sid) = store("fk");
        assert!(st.add_hand(sid + 1000, &json!({"hand": 1})).is_err());
        assert_eq!(st.hand_tries(), 1);
        assert!(st.add_hand(sid, &json!({"hand": 2})).is_ok());
        assert_eq!(st.hand_tries(), 2);
    }

    #[test]
    fn every_failure_is_counted() {
        let mut w = WriteErrors::default();
        for _ in 0..5 {
            w.note("test", "database: busy");
        }
        assert_eq!(w.count, 5);
        assert_eq!(w.held, 4); // one line printed, the rest within the second held back but counted
    }
}
