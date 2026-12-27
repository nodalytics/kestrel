//! The REST API and web app (`server.cpp`): tables on platforms, practice tournaments, advice, ICM, the database and
//! the opponents' statistics, with live events. Errors read as the C++'s: a request that nlohmann would refuse (a field
//! of the wrong type) is a 400 "bad request: ..." with nlohmann's words.

use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{json, Value};

use super::behaviour::{soft_play, to_json as soft_json};
use super::codec_acpc::{self, Game};
use super::connector::{install_connector, load_connectors, remove_connector, ConnectorSpec};
use super::gateway::start_websocket;
use super::gossip::{self, Gossip};
use super::http::{self, Handler, Request, Response, Server, Stopper};
use super::json_util::{
    contains, dump_indent1, get_f64, get_str, type_name, value_bool, value_f64, value_int,
    value_str,
};
use super::observe_score::PaperTrade;
use super::opponents::{self, OpponentBook};
use super::session::{run_ninemax_session, run_session, OnEvent, SessionPlan};
use super::store::{Store, WriteErrors};
use crate::core::buckets::buckets_init;
use crate::core::headsup::{
    card_str, pick_by_depth, tree_depth, HUAction, HUAnswer, HUBlueprint, HUSpot,
};
use crate::core::hu_hand::play_hand;
use crate::core::icm::{icm, icm_mw};
use crate::core::luck::{luck_estimate, luck_hand, LuckHand};
use crate::core::models::{default_models_dir, list_models, sha256_file, verify_model};
use crate::core::net::Net;
use crate::core::ninemax_search::SearchConfig;
use crate::core::ninemax_spot::{ninemax_decide, NMSpot};
use crate::core::practice::{
    practice_mismatch, raise_json, Answer, HeadsUp, PracticeConfig, PracticeSeat,
    PracticeTournament,
};
use crate::core::random::{std_sort, Mt64};
use crate::core::texassolver::TexasSolverConfig;

pub const VERSION: &str = env!("CARGO_PKG_VERSION"); // Cargo.toml is the one place it is set
const ENDED_KEPT: usize = 50;

#[derive(Clone, Debug)]
pub struct ServeOptions {
    pub port: u16,
    pub pack: String,
    /// installed model packages (kestreld models install)
    pub models: String,
    /// more folders of models, e.g. the ones shipped beside the program
    pub extra_models: Vec<String>,
    pub resolve_iters: i32,
    /// the defence floor on kestrel-river's re-solved spots (off: purified re-solve only)
    pub resolve_floor: bool,
    /// heads-up hands whose effective stack is at most this many big blinds play the shallowest extra pack trained no
    /// deeper (packs/hu20, say) instead of the default 200bb pack, when the default is asked for; 0: never
    pub hu_short_bb: i64,
    /// 9-max search: deals of the unknown cards a decision
    pub search_samples: i32,
    /// the co-seat collusion model a session starts with (none or concede; docs/gossip.md)
    pub collude: String,
    pub ts_bin: String,
    pub ts_resources: String,
    pub ts_threads: i32,
    /// the heads-up engines' off-tree salt: random unless fixed (to reproduce runs)
    pub salt: Option<u64>,
    pub connectors: Vec<String>,
    /// where connectors added from the app go (one of `connectors`); empty: no adding
    pub connectors_mine: String,
    /// other devices with the access token may add and remove connectors too (--connector-edits token)
    pub remote_connector_edits: bool,
    pub web: String,
    pub assets: String,
    pub out: String,
    pub open_browser: bool,
    /// also listen on the network (0.0.0.0); other devices need the access token
    pub lan: bool,
    /// JSON-RPC over WebSocket (127.0.0.1); 0 turns it off
    pub ws_port: u16,
    pub quiet: bool,
    pub nine_max_default: String,
    /// the database (kestrel.db); empty: files only
    pub db: String,
    pub token_file: String,
    /// domain names it is served under through a proxy or tunnel: only with the access token, writes only from https
    pub public_hosts: Vec<String>,
    /// gossip with other Kestrels over QUIC (docs/gossip.md): the fleet key's file (empty: off), where to listen
    /// (host:port, UDP; empty: dial out only), peers to start from (host:port), this Kestrel's own address as they
    /// reach it, and where the records are kept (empty: gossip.db beside the database)
    pub gossip_key: String,
    pub gossip_listen: String,
    pub gossip_peers: Vec<String>,
    /// more peers, one host:port a line, read again while running
    pub gossip_peers_file: String,
    pub gossip_advertise: String,
    pub gossip_db: String,
}

impl Default for ServeOptions {
    fn default() -> Self {
        ServeOptions {
            port: 8790,
            pack: String::new(),
            models: String::new(),
            extra_models: vec![],
            resolve_iters: 500,
            resolve_floor: true,
            hu_short_bb: 40,
            search_samples: 1024,
            collude: "none".into(),
            ts_bin: String::new(),
            ts_resources: String::new(),
            ts_threads: 8,
            salt: None,
            connectors: vec![],
            connectors_mine: String::new(),
            remote_connector_edits: false,
            web: String::new(),
            assets: String::new(),
            out: "sessions".into(),
            open_browser: false,
            lan: false,
            ws_port: 8791,
            quiet: false,
            nine_max_default: "nm51".into(),
            db: String::new(),
            token_file: String::new(),
            public_hosts: vec![],
            gossip_key: String::new(),
            gossip_listen: String::new(),
            gossip_peers: vec![],
            gossip_peers_file: String::new(),
            gossip_advertise: String::new(),
            gossip_db: String::new(),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn ts_config(o: &ServeOptions) -> TexasSolverConfig {
    TexasSolverConfig {
        bin: o.ts_bin.clone(),
        resources: o.ts_resources.clone(),
        threads: o.ts_threads,
        ..Default::default()
    }
}

fn solvers_json(o: &ServeOptions) -> Value {
    let usable = ts_config(o).usable();
    let ts = usable.is_ok();
    let why = usable.err().unwrap_or_default();
    json!([
        {"name": "none", "about": "the model's own policy", "available": true},
        {"name": "kestrel-river", "about": "safe river re-solve (CFR+ with the gadget, valued by the blueprint), heads-up. Beats its own blueprint (+4.92 [+1.09, +8.74] bb/100 over 200,000 pairs) and LBR wins less from it than from the best-response gadget at both bet sizes tested (+68 against +131 bb/100, +96 against +162); not yet measured against Slumbot, where the earlier best-response gadget lost (-27.6 against +5.1 for none). Play heads-up with none until it is", "available": true},
        {"name": "texassolver",
         "about": format!("{}. UNSAFE re-solve, for study only: no safety gadget, so an opponent who deviates exploits it \
                           (LBR's edge measured +996, against +105 for kestrel-river); keep it off for play",
                          if ts { "TexasSolver on the turn and river from the blueprint's ranges, heads-up".to_string() }
                          else { format!("TexasSolver: {why}") }),
         "unsafe": true, "available": ts},
        {"name": "search",
         "about": format!("9-max: search at decision time, {} deals each, opponents' ranges from their actions. For \
                           strong, balanced opponents: +4 to +6 bb/100 over the network against nm25-like play, but it \
                           assumes everyone plays like the network and lost -96 bb/100 to calling stations in tests \
                           (search-exploit or search-robust there)", o.search_samples),
         "available": true, "players": 9},
        {"name": "search-robust",
         "about": "9-max: search that assumes the opponents may play tighter, looser or more aggressive (after \
                   Pluribus); never below the network in tests, about 3x slower than search",
         "available": true, "players": 9},
        {"name": "search-exploit",
         "about": "9-max: search that also plays each opponent as its profile says (fold, call and raise tendencies \
                   from its statistics), weighted by the evidence: safe exploitation",
         "available": true, "players": 9}
    ])
}

fn nine_max_solver(s: &str) -> bool {
    ["none", "search", "search-robust", "search-exploit"].contains(&s)
}

/// the heads-up engines by model+solver, shared by tables (one decision at a time each)
type HuEngines = BTreeMap<String, Arc<Mutex<HUBlueprint>>>;
/// the 9-max networks by folder
type Nets = BTreeMap<String, Arc<Net>>;

#[derive(Default)]
struct Engines {
    m: Mutex<(HuEngines, Nets)>,
}

impl Engines {
    fn get(
        &self,
        o: &ServeOptions,
        model: &str,
        solver: &str,
    ) -> Result<Arc<Mutex<HUBlueprint>>, String> {
        let mut g = lock(&self.m);
        let key = format!("{model}+{solver}");
        if let Some(e) = g.0.get(&key) {
            return Ok(e.clone());
        }
        let Some((_, dir, _)) = hu_packs(&o.pack).into_iter().find(|p| p.0 == model && p.2) else {
            return Err(format!("no heads-up pack {model}"));
        };
        let mut e = HUBlueprint::new(&dir, 0.05, 0.9, None)?;
        if let Some(s) = o.salt {
            e.set_salt(s);
        }
        if solver == "kestrel-river" {
            e.set_resolve(o.resolve_iters, 0.02);
            e.set_resolve_floor(o.resolve_floor);
        }
        if solver == "texassolver" {
            e.set_texassolver(ts_config(o));
        }
        let e = Arc::new(Mutex::new(e));
        g.0.insert(key, e.clone());
        Ok(e)
    }
    fn net(&self, dir: &str) -> Result<Arc<Net>, String> {
        let mut g = lock(&self.m);
        if let Some(n) = g.1.get(dir) {
            return Ok(n.clone());
        }
        let n = Arc::new(Net::load(dir)?);
        g.1.insert(dir.to_string(), n.clone());
        Ok(n)
    }
}

/// The first table id no session folder in `out` uses (folders are `<id>-<connector>`). Ids continue across restarts:
/// starting again at 1 appended new tables to old folders and to their database rows.
fn first_free_id(out: &str) -> i32 {
    let used = std::fs::read_dir(out).map(|r| {
        r.flatten()
            .filter_map(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.split_once('-').and_then(|(id, _)| id.parse::<i32>().ok())
            })
            .max()
            .unwrap_or(0)
    });
    used.unwrap_or(0).max(0) + 1
}

/// The heads-up packs: the default (--pack) as hu-blueprint, and each folder in `packs/` beside it as
/// hu-blueprint-<folder> (for example packs/run2). Each: (name, folder, usable). An extra pack is usable only with the
/// default's card abstraction, since the bucket tables load once per process.
pub fn hu_packs(pack: &str) -> Vec<(String, PathBuf, bool)> {
    let main = PathBuf::from(pack);
    let has = |d: &Path| d.join("tree.tsv").exists();
    let mut out = vec![("hu-blueprint".to_string(), main.clone(), has(&main))];
    let Some(parent) = main.parent() else {
        return out;
    };
    let mut extra: Vec<PathBuf> = std::fs::read_dir(parent.join("packs"))
        .map(|r| r.flatten().map(|e| e.path()).filter(|d| has(d)).collect())
        .unwrap_or_default();
    extra.sort();
    for d in extra {
        let name = d
            .file_name()
            .map_or(String::new(), |n| n.to_string_lossy().into_owned());
        let same = has(&main) && same_abstraction(&main, &d);
        out.push((format!("hu-blueprint-{name}"), d, same));
    }
    out
}

/// a pack's depth in chips (tree_depth), cached by its tree file's size and time: the 200bb tree is 24 MB
pub fn pack_depth(dir: &Path) -> Option<i64> {
    static SEEN: Mutex<BTreeMap<String, Option<i64>>> = Mutex::new(BTreeMap::new());
    let f = dir.join("tree.tsv");
    let m = std::fs::metadata(&f).ok()?;
    let key = format!("{}|{}|{:?}", f.display(), m.len(), m.modified().ok());
    if let Some(d) = lock(&SEEN).get(&key) {
        return *d;
    }
    let d = tree_depth(dir);
    lock(&SEEN).insert(key, d);
    d
}

/// The heads-up model that plays a hand asked of `model` with this effective stack (chips, big blind 100): the
/// default alias hu-blueprint becomes the shallowest usable extra pack trained at most `short_bb` deep when the stack
/// is at most `short_bb` big blinds (pick_by_depth); any other name, or no such pack, plays as asked
pub fn hu_model_for(pack: &str, short_bb: i64, model: &str, effective: i64) -> String {
    if model != "hu-blueprint" || short_bb <= 0 || effective > short_bb * 100 {
        return model.to_string();
    }
    let packs: Vec<(String, i64)> = hu_packs(pack)
        .into_iter()
        .filter(|p| p.2)
        .filter_map(|p| pack_depth(&p.1).map(|d| (p.0, d)))
        .collect();
    let depths: Vec<i64> = packs.iter().map(|p| p.1).collect();
    match pick_by_depth(&depths, effective, short_bb * 100) {
        Some(k) if depths[k] <= short_bb * 100 => packs[k].0.clone(),
        _ => model.to_string(),
    }
}

// the released packs by their strategy file's SHA-256 (its first 16 digits)
const KNOWN_PACKS: [(&str, &str); 2] =
    [("f1d52b3600639514", "run10"), ("6c4b247a52ad33f4", "run2")];

/// The name a session is stored under when it plays the default pack's alias: hu-blueprint-<pack> (run10, run2, else
/// 12 digits of its hash), so results never pool two packs under one name. None for any other model, or no pack.
pub fn pack_label(model: &str, pack: &str) -> Option<String> {
    // keyed by the file's size and time, so a pack swapped under a running server is hashed again
    static SEEN: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
    if model != "hu-blueprint" {
        return None;
    }
    let f = Path::new(pack).join("avg.u8");
    let m = std::fs::metadata(&f).ok()?;
    let key = format!("{}|{}|{:?}", f.display(), m.len(), m.modified().ok());
    if let Some(n) = lock(&SEEN).get(&key) {
        return Some(n.clone());
    }
    let sum = sha256_file(&f).ok()?;
    let id = KNOWN_PACKS
        .iter()
        .find(|k| sum.starts_with(k.0))
        .map_or_else(|| sum[..12].to_string(), |k| k.1.to_string());
    let name = format!("hu-blueprint-{id}");
    lock(&SEEN).insert(key, name.clone());
    Some(name)
}

fn same_abstraction(a: &Path, b: &Path) -> bool {
    let bytes = |d: &Path, f: &str| std::fs::read(d.join(f)).ok();
    let len = |d: &Path, f: &str| std::fs::metadata(d.join(f)).map(|m| m.len()).ok();
    ["meta.txt", "river_cuts.f32"]
        .iter()
        .all(|f| bytes(a, f).is_some() && bytes(a, f) == bytes(b, f))
        && ["flop_buckets.u8", "turn_buckets.u8"]
            .iter()
            .all(|f| len(a, f).is_some() && len(a, f) == len(b, f))
}

/// where installed model packages are: --models' folder, else the default
fn installed_dir(o: &ServeOptions) -> String {
    if o.models.is_empty() {
        default_models_dir()
    } else {
        o.models.clone()
    }
}

/// the 9-max tournament networks: installed packages (verified) and plain model folders with net.json; the default
/// first, the others by name
fn nine_max_models(o: &ServeOptions) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    for m in list_models(Path::new(&installed_dir(o))) {
        if m.verified && m.players == 9 && Path::new(&m.dir).join("net.json").exists() {
            out.push((m.name, m.dir));
        }
    }
    let mut dirs = o.extra_models.clone();
    if !o.models.is_empty() {
        dirs.insert(0, o.models.clone());
    }
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for d in rd.flatten() {
            let p = d.path();
            if !p.join("net.json").exists() {
                continue;
            }
            if p.join("model.json").exists() && !verify_model(&p).verified {
                continue;
            }
            let n = d.file_name().to_string_lossy().into_owned();
            if out.iter().all(|x| x.0 != n) {
                out.push((n, format!("{dir}/{}", d.file_name().to_string_lossy())));
            }
        }
    }
    let def = &o.nine_max_default;
    out.sort_by(|a, b| {
        (&b.0 == def)
            .cmp(&(&a.0 == def))
            .then_with(|| a.0.cmp(&b.0))
    });
    out
}

fn obj_get<'a>(j: &'a Value, k: &str) -> Option<&'a Value> {
    j.as_object().and_then(|o| o.get(k))
}

fn models_json(o: &ServeOptions) -> Result<Value, String> {
    let mut a = vec![];
    let pack = Path::new(&o.pack).join("tree.tsv").exists(); // the 9-max models need its buckets too
    for (name, dir, ok) in hu_packs(&o.pack) {
        let bb = pack_depth(&dir).map_or(200, |d| d / 100);
        let about = if name == "hu-blueprint" && ok {
            format!("heads-up blueprint, {bb}bb (the data pack; the default)")
        } else if name == "hu-blueprint" {
            format!(
                "heads-up blueprint: the data pack is not installed ({})",
                o.pack
            )
        } else if ok {
            format!("heads-up blueprint, {bb}bb ({})", dir.display())
        } else {
            format!(
                "heads-up blueprint: {} needs the default pack's card abstraction",
                dir.display()
            )
        };
        a.push(
            json!({"name": name, "game": "heads-up", "players": 2, "available": ok, "practice": ok,
                      "stack_bb": bb, "about": about}),
        );
    }
    for (name, dir) in nine_max_models(o) {
        // the game it was trained for, from its net.json: tournament (ICM), bounty tournament (PKO) or cash
        let nj: Value = std::fs::read(Path::new(&dir).join("net.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null);
        let is_obj = nj.is_object();
        let feat = if is_obj {
            obj_get(&nj, "features").cloned().unwrap_or(json!({}))
        } else {
            json!({})
        };
        let tourney = value_bool(&feat, "tourney", true)?;
        let pko = value_f64(&feat, "bounty", 0.0)? > 0.0;
        let seats = if is_obj {
            value_int(&nj, "seats", 9)?
        } else {
            9
        };
        let game = if pko {
            "9-max bounty tournament".to_string()
        } else if tourney {
            "9-max tournament".to_string()
        } else {
            format!("{seats}-max cash")
        };
        let mut about = if pko {
            "progressive knockout (PKO) tournaments, 10-25bb: practice tournaments with bounties, advice and platforms"
                .to_string()
        } else if tourney {
            "9-max tournament network, 10-25bb with ICM: practice tournaments, advice (/v1/decide) and platforms".to_string()
        } else {
            format!("{seats}-max cash network, 50-250bb: advice and cash platforms")
        };
        let pro = is_obj && value_str(&nj, "play_rules", "")? == "pro";
        if pro {
            about += "; plays a poker pro's preflop way (his rule set: big blind defence, button steals, no big-blind \
                      shoves, three-way pots folded without QQ+/AK)";
        }
        if let Some(Value::String(n)) = obj_get(&nj, "note") {
            about += &format!(" ({n})");
        }
        let mined = match obj_get(&nj, "mined_rules") {
            Some(Value::Array(r)) => r.len(),
            _ => 0,
        };
        if mined > 0 {
            about += &format!(
                "; plays by {mined} mined rule{}",
                if mined > 1 { "s" } else { "" }
            );
        }
        let family = match obj_get(&nj, "family") {
            Some(Value::String(f)) => f.clone(),
            _ => (if pro { "pro" } else { "standard" }).to_string(),
        };
        a.push(
            json!({"name": name, "mined_rules": mined, "game": game, "players": 9, "seats": seats,
                      "available": pack, "practice": pack && tourney, "about": about,
                      "play_rules": if pro { "pro" } else { "standard" }, "family": family}),
        );
    }
    Ok(Value::Array(a))
}

#[derive(Default)]
struct TableState {
    status: String,
    state: Value,
    recent: VecDeque<Value>,
    done: i32,
    total_bb: f64,
    summary: Value,
    /// database writes that failed after their retries: hands in the files but missing from the database
    db_errors: u64,
    luck: Vec<LuckHand>,
    /// observe (paper-trading) sessions only: the running scorer and its latest snapshot
    scorer: Option<PaperTrade>,
    score: Value,
}

#[derive(Default)]
struct Wait {
    /// the pending question, or null
    your_turn: Value,
    /// the chosen slot (-2: none yet, -3: a size of the person's own, in `to`)
    answer: i32,
    /// that size, in chips, in the units of the question's `raise` range
    to: i64,
}

struct TableRun {
    id: i32,
    kind: String,
    spec: ConnectorSpec,
    model: String,
    solver: String,
    hands: i32,
    players: i32,
    human: bool,
    observe: bool,
    stop: Arc<AtomicBool>,
    st: Mutex<TableState>,
    wait: Mutex<Wait>,
    wait_cv: Condvar,
    th: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// the request body a table was started with, so a reset or a restart starts the same table again
    config: Mutex<Value>,
    /// claimed by the one reset or restart that replaces this table: a second at the same time gets 409, not a twin
    replacing: AtomicBool,
}

impl TableRun {
    #[allow(clippy::too_many_arguments)]
    fn new(
        id: i32,
        kind: &str,
        spec: ConnectorSpec,
        model: &str,
        solver: &str,
        hands: i32,
        players: i32,
        human: bool,
        observe: bool,
    ) -> TableRun {
        TableRun {
            id,
            kind: kind.into(),
            spec,
            model: model.into(),
            solver: solver.into(),
            hands,
            players,
            human,
            observe,
            stop: Arc::new(AtomicBool::new(false)),
            st: Mutex::new(TableState {
                status: "starting".into(),
                ..Default::default()
            }),
            wait: Mutex::new(Wait {
                your_turn: Value::Null,
                answer: -2,
                to: 0,
            }),
            wait_cv: Condvar::new(),
            th: Mutex::new(None),
            config: Mutex::new(Value::Null),
            replacing: AtomicBool::new(false),
        }
    }
    /// the first caller wins the right to replace this table; every other caller until it is released loses
    fn claim_replace(&self) -> bool {
        self.replacing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
    fn set_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let _g = lock(&self.wait);
        self.wait_cv.notify_all();
    }
    /// a practice table's pace between moves, cut short by a stop: the hand still ends, at once, so a reset that
    /// waits for it does not wait a slow table's whole hand
    fn pause(&self, ms: u64) {
        let g = lock(&self.wait);
        let _ = self
            .wait_cv
            .wait_timeout_while(g, Duration::from_millis(ms), |_| !self.stopped());
    }
}

#[derive(Default)]
struct HubInner {
    events: VecDeque<(i64, Value)>,
    seq: i64,
    tables: BTreeMap<i32, Arc<TableRun>>,
    next_id: i32,
}

struct Hub {
    m: Mutex<HubInner>,
    cv: Condvar,
    quit: AtomicBool,
}

impl Hub {
    fn publish(&self, mut e: Value) {
        {
            let mut g = lock(&self.m);
            g.seq += 1;
            e["seq"] = json!(g.seq);
            let s = g.seq;
            g.events.push_back((s, e));
            if g.events.len() > 2000 {
                g.events.pop_front();
            }
        }
        self.cv.notify_all();
    }
    fn add(&self, make: impl FnOnce(i32) -> TableRun) -> Arc<TableRun> {
        let mut g = lock(&self.m);
        let id = g.next_id;
        g.next_id += 1;
        let t = Arc::new(make(id));
        g.tables.insert(id, t.clone());
        t
    }
    fn table(&self, id: i32) -> Option<Arc<TableRun>> {
        lock(&self.m).tables.get(&id).cloned()
    }
    /// ended tables (finished, stopped, failed) stay listed for the app, the newest ENDED_KEPT; older ones are dropped
    /// when a table starts, each joined outside the lock (its thread publishes its last event under it)
    fn prune_ended(&self) {
        let gone: Vec<Arc<TableRun>> = {
            let mut g = lock(&self.m);
            let ended: Vec<i32> = g
                .tables
                .iter()
                .filter(|(_, t)| {
                    matches!(
                        lock(&t.st).status.as_str(),
                        "finished" | "stopped" | "failed"
                    )
                })
                .map(|(id, _)| *id)
                .collect(); // ids ascend, so oldest first
            let n = ended.len().saturating_sub(ENDED_KEPT);
            ended[..n]
                .iter()
                .filter_map(|id| g.tables.remove(id))
                .collect()
        };
        for t in gone {
            if let Some(h) = lock(&t.th).take() {
                let _ = h.join();
            }
        }
    }
}

/// a fresh hex digit string from the OS
fn os_hex(n: usize) -> Result<String, String> {
    let mut b = vec![0u8; n];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut b)
        .map_err(|_| "no random source".to_string())?;
    Ok(b.iter()
        .map(|x| b"0123456789abcdef"[(x & 15) as usize] as char)
        .collect())
}

/// the access token for other devices: 40 hex digits in a file only its owner can read, created with mode 0600 in a
/// 0700 folder; a token file others could read is replaced, since the token may have leaked
/// a secret file readable by its owner only (0600, or an owner-only access list on Windows), made when missing or
/// readable by others: the access token, and gossip's fleet key
pub fn secret_file(file: &str) -> Result<String, String> {
    access_token(file)
}

fn access_token(file: &str) -> Result<String, String> {
    let p = Path::new(file);
    let dir = p.parent().unwrap_or(Path::new(""));
    let _ = std::fs::create_dir_all(dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        if let Ok(m) = std::fs::metadata(p) {
            if m.permissions().mode() & 0o077 == 0 {
                let t = std::fs::read_to_string(p).unwrap_or_default();
                let t = t.split_whitespace().next().unwrap_or("").to_string();
                if t.len() >= 32 {
                    return Ok(t);
                }
            }
            let _ = std::fs::remove_file(p);
        }
        let t = os_hex(40)?;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(p)
            .map_err(|_| format!("cannot create the access token file {file}"))?;
        f.write_all(format!("{t}\n").as_bytes())
            .map_err(|_| format!("cannot write the access token file {file}"))?;
        Ok(t)
    }
    #[cfg(windows)]
    {
        winacl::make_owner_only(dir, true)?;
        if p.exists() {
            if winacl::owner_only(p) {
                let t = std::fs::read_to_string(p).unwrap_or_default();
                let t = t.split_whitespace().next().unwrap_or("").to_string();
                if t.len() >= 32 {
                    return Ok(t);
                }
            }
            let _ = std::fs::remove_file(p);
        }
        let t = os_hex(40)?;
        std::fs::write(p, format!("{t}\n"))
            .map_err(|_| format!("cannot write the access token file {file}"))?;
        winacl::make_owner_only(p, false)?;
        Ok(t)
    }
}

// Windows has no mode bits: a file takes its folder's access list. Owner-only here is a protected list (no inherited
// entries) granting full control to the owner and SYSTEM; only Kestrel sets one, so a token file without it may have
// been readable by others
#[cfg(windows)]
mod winacl {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS};
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW,
        SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorControl, GetSecurityDescriptorDacl, ACL, DACL_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED,
    };

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn owner_only(p: &Path) -> bool {
        let name = wide(p.as_os_str());
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        // SAFETY: name is NUL-terminated; every out pointer is valid, and sd is freed with LocalFree
        unsafe {
            let r = GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut dacl,
                std::ptr::null_mut(),
                &mut sd,
            );
            if r != ERROR_SUCCESS {
                return false;
            }
            let (mut ctl, mut rev) = (0u16, 0u32);
            let ok = GetSecurityDescriptorControl(sd, &mut ctl, &mut rev) != 0
                && ctl & SE_DACL_PROTECTED != 0;
            LocalFree(sd as _);
            ok
        }
    }

    pub fn make_owner_only(p: &Path, folder: bool) -> Result<(), String> {
        // OW: the owner; SY: SYSTEM; OICI: a folder's entries pass to what it holds
        let sddl = if folder {
            "D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)"
        } else {
            "D:P(A;;FA;;;OW)(A;;FA;;;SY)"
        };
        let sddl = wide(std::ffi::OsStr::new(sddl));
        let name = wide(p.as_os_str());
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: both strings are NUL-terminated; sd is allocated by the system and freed with LocalFree
        unsafe {
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            ) == 0
            {
                return Err("cannot build an owner-only access list".into());
            }
            let (mut present, mut defaulted) = (0, 0);
            let mut dacl: *mut ACL = std::ptr::null_mut();
            GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted);
            let r = SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null(),
            );
            LocalFree(sd as _);
            if r != ERROR_SUCCESS {
                return Err(format!("cannot restrict {} to its owner", p.display()));
            }
        }
        Ok(())
    }
}

/// this computer's IPv4 addresses, without loopback and link-local ones (every system: if-addrs reads getifaddrs on
/// Linux and macOS, GetAdaptersAddresses on Windows)
fn lan_addresses() -> Vec<String> {
    let mut out: Vec<String> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i.ip() {
            std::net::IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_link_local() => {
                Some(v4.to_string())
            }
            _ => None,
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

fn open_url(url: &str) {
    let cmd = if cfg!(windows) {
        format!("start \"\" \"{url}\"")
    } else if cfg!(target_os = "macos") {
        format!("open '{url}' >/dev/null 2>&1 &")
    } else {
        format!("xdg-open '{url}' >/dev/null 2>&1 &")
    };
    let ok = if cfg!(windows) {
        std::process::Command::new("cmd")
            .args(["/C", &cmd])
            .status()
    } else {
        std::process::Command::new("sh").args(["-c", &cmd]).status()
    };
    if !ok.is_ok_and(|s| s.success()) {
        println!("open {url} in your browser");
    }
}

/// Feed one emitted session event to the table's paper-trading scorer (if any). On a hand close it
/// refreshes the stored score and returns an `observe_score` event to publish; otherwise None.
/// The event must be the ORIGINAL (unstamped) one — `on_event` overwrites `table` with the id.
fn update_score(s: &mut TableState, e: &Value) -> Option<Value> {
    let scorer = s.scorer.as_mut()?;
    scorer.observe(e);
    if e["type"] == "hand" {
        let snap = scorer.snapshot();
        s.score = snap.clone();
        let mut ev = snap;
        ev["type"] = json!("observe_score");
        Some(ev)
    } else {
        None
    }
}

fn table_json(t: &TableRun, s: &TableState) -> Value {
    let bb100 = if s.done > 0 {
        s.total_bb / s.done as f64 * 100.0
    } else {
        0.0
    };
    let mut j = json!({"id": t.id, "kind": t.kind, "players": t.players, "human": t.human, "connector": t.spec.name,
                       "status": s.status, "model": t.model, "solver": t.solver, "hands_target": t.hands,
                       "hands": s.done, "bb100": bb100, "won_bb": s.total_bb, "db_errors": s.db_errors});
    if !s.summary.is_null() {
        j["summary"] = s.summary.clone();
    }
    if s.luck.len() >= 20 {
        j["luck"] = luck_estimate(&s.luck, 1).to_json();
    }
    if !s.score.is_null() {
        j["score"] = s.score.clone();
    }
    j
}

fn all_connectors(o: &ServeOptions, mut errors: Option<&mut Vec<String>>) -> Vec<ConnectorSpec> {
    let mut out: Vec<ConnectorSpec> = vec![];
    for d in &o.connectors {
        for c in load_connectors(d, errors.as_deref_mut()) {
            if out.iter().all(|x| x.name != c.name) {
                out.push(c);
            }
        }
    }
    out
}

fn reply(res: &mut Response, j: Value, status: i32) {
    res.status = status;
    res.set_content(j.to_string(), "application/json");
}

/// a secret compared in time that does not depend on where the strings first differ
fn same_secret(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut d: u8 = if a.len() == b.len() { 0 } else { 1 };
    let x = if a.len() == b.len() { b } else { a };
    for k in 0..a.len() {
        d |= a[k] ^ x[k];
    }
    d == 0
}

/// strtol as std::stoi/stol read it: leading spaces, a sign, digits; (value, characters used), None when there are no
/// digits or it is out of range
fn cpp_stol(s: &str, lo: i64, hi: i64) -> Option<(i64, usize)> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && b" \t\n\x0b\x0c\r".contains(&b[i]) {
        i += 1;
    }
    let neg = i < b.len() && b[i] == b'-';
    if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
        i += 1;
    }
    let start = i;
    let mut v: i128 = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        v = (v * 10 + (b[i] - b'0') as i128).min(i128::from(u64::MAX) * 2);
        i += 1;
    }
    if i == start {
        return None;
    }
    let v = if neg { -v } else { v };
    (v >= lo as i128 && v <= hi as i128).then_some((v as i64, i))
}

/// a table id from the route (digits only): -1 when it is out of range
fn table_id(digits: &str) -> i32 {
    cpp_stol(digits, i32::MIN as i64, i32::MAX as i64).map_or(-1, |(v, _)| v as i32)
}

fn path_eq(a: &str, b: &str) -> bool {
    // std::filesystem::path ==: element by element, a trailing separator an empty last element
    let elems = |s: &str| -> Vec<String> {
        let mut v: Vec<String> = s
            .split('/')
            .filter(|x| !x.is_empty())
            .map(String::from)
            .collect();
        if s.starts_with('/') {
            v.insert(0, "/".into());
        }
        if s.len() > 1 && s.ends_with('/') {
            v.push(String::new());
        }
        v
    };
    elems(a) == elems(b)
}

fn parent_path(p: &str) -> &str {
    match p.rfind('/') {
        Some(0) => "/",
        Some(k) => &p[..k],
        None => "",
    }
}

fn str_vec(j: &Value, key: &str) -> Result<Vec<String>, String> {
    match j.as_object().and_then(|o| o.get(key)) {
        None if j.is_object() => Ok(vec![]),
        None => {
            value_str(j, key, "")?;
            Ok(vec![])
        }
        Some(Value::Array(a)) => a.iter().map(get_str).collect(),
        Some(x) => Err(format!(
            "[json.exception.type_error.302] type must be array, but is {}",
            type_name(x)
        )),
    }
}

fn f64_vec(v: &Value) -> Result<Vec<f64>, String> {
    match v {
        Value::Array(a) => a.iter().map(get_f64).collect(),
        x => Err(format!(
            "[json.exception.type_error.302] type must be array, but is {}",
            type_name(x)
        )),
    }
}

fn is_int(v: &Value) -> bool {
    v.as_i64().is_some() || v.as_u64().is_some()
}

struct Ctx {
    o: ServeOptions,
    hub: Hub,
    engines: Engines,
    opponents: Arc<OpponentBook>,
    db: Option<Arc<Store>>,
    pack_problem: String,
    stopper: Mutex<Option<Stopper>>,
    gossip: Option<Arc<Gossip>>,
    started: std::time::Instant,
}

type Res = Result<(), String>;

/// a route: an Err from nlohmann-style checks is a 400 with the reason, anything else a 500 (the C++'s exception
/// handler)
fn route(ctx: &Arc<Ctx>, f: fn(&Ctx, &Arc<Ctx>, &mut Request, &mut Response) -> Res) -> Handler {
    let ctx = ctx.clone();
    Box::new(move |req, res| {
        if let Err(e) = f(&ctx, &ctx, req, res) {
            *res = Response::default();
            if e.starts_with("[json.exception.") {
                reply(res, json!({"error": format!("bad request: {e}")}), 400);
            } else {
                reply(res, json!({"error": e}), 500);
            }
        }
    })
}

fn int_param(req: &Request, k: &str, dflt: i32, lo: i32, hi: i32) -> i32 {
    match req.param(k) {
        None => dflt,
        Some(v) => cpp_stol(v, i32::MIN as i64, i32::MAX as i64)
            .map_or(dflt, |(x, _)| (x as i32).clamp(lo, hi)),
    }
}

fn parse_body(req: &Request) -> Option<Value> {
    serde_json::from_slice(&req.body).ok()
}

// ---- gossip (docs/gossip.md) ----

/// the gossip set up from the options, its publishing of finished hands hooked to the opponent book; None when off
fn start_gossip(o: &ServeOptions, book: &Arc<OpponentBook>) -> Result<Option<Arc<Gossip>>, String> {
    if o.gossip_key.is_empty() {
        return Ok(None);
    }
    let db = if !o.gossip_db.is_empty() {
        o.gossip_db.clone()
    } else if !o.db.is_empty() {
        Path::new(&o.db)
            .with_file_name("gossip.db")
            .display()
            .to_string()
    } else {
        format!("{}/gossip.db", o.out)
    };
    let node_key = format!("{db}.node-key");
    let g = Gossip::open(gossip::Config {
        key: gossip::load_key(&o.gossip_key)?,
        listen: o.gossip_listen.clone(),
        peers: o.gossip_peers.clone(),
        peers_file: o.gossip_peers_file.clone(),
        models: installed_dir(o),
        advertise: o.gossip_advertise.clone(),
        db,
        node_key,
        // the tests' override; every 30 s otherwise
        interval: Duration::from_millis(
            std::env::var("KESTREL_GOSSIP_INTERVAL_MS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(30_000),
        ),
    })?;
    let g2 = g.clone();
    book.set_hand_sink(Some(Box::new(move |platform, players, acts, shown, board| {
        let acts: Vec<Value> = acts
            .iter()
            .map(|a| json!({"player": a.player, "street": a.street, "kind": a.kind}))
            .collect();
        let hand = json!({"platform": platform, "players": players, "actions": acts, "shown": shown, "board": board});
        let _ = g2.publish("calibration", platform, &hand); // a hand gossip refuses is not shared
    })));
    Ok(Some(g))
}

/// health every minute, changed profiles every minute, installed models every five minutes
fn gossip_publisher(c: Arc<Ctx>, g: Arc<Gossip>) {
    let mut minute = 0u64;
    while !c.hub.quit.load(Ordering::Relaxed) {
        let (tables, playing) = {
            let h = lock(&c.hub.m);
            let playing = h
                .tables
                .values()
                .filter(|t| lock(&t.st).status == "playing")
                .count();
            (h.tables.len(), playing)
        };
        let models: Vec<String> = gossip::installed_models(Path::new(&installed_dir(&c.o)))
            .iter()
            .filter_map(|m| m["name"].as_str().map(String::from))
            .collect();
        let _ = g.publish(
            "health",
            "health",
            &json!({"version": VERSION, "addr": g.advertise(), "tables": tables, "playing": playing,
                    "models": models, "uptime_s": c.started.elapsed().as_secs()}),
        );
        for p in c.opponents.platforms().as_array().into_iter().flatten() {
            let Some(p) = p["platform"].as_str() else {
                continue;
            };
            for (name, stats) in c.opponents.platform(p).as_object().into_iter().flatten() {
                let _ = g.publish_profile(p, name, stats);
            }
        }
        if minute.is_multiple_of(5) {
            for m in gossip::installed_models(Path::new(&installed_dir(&c.o))) {
                let name = m["name"].as_str().unwrap_or("").to_string();
                let _ = g.publish("model", &name, &m);
            }
        }
        minute += 1;
        for _ in 0..300 {
            if c.hub.quit.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

fn gossip_on(c: &Ctx, res: &mut Response) -> Option<Arc<Gossip>> {
    if c.gossip.is_none() {
        reply(
            res,
            json!({"error": "gossip is off (kestreld serve --gossip-key FILE)"}),
            404,
        );
    }
    c.gossip.clone()
}

fn fleet(c: &Ctx, _: &Arc<Ctx>, _: &mut Request, res: &mut Response) -> Res {
    let Some(g) = gossip_on(c, res) else {
        return Ok(());
    };
    reply(res, g.fleet()?, 200);
    Ok(())
}

fn limit_param(req: &Request, dflt: i64) -> i64 {
    req.param("limit")
        .and_then(|l| l.parse::<i64>().ok())
        .unwrap_or(dflt)
        .clamp(1, 10_000)
}

fn gossip_profiles(c: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let Some(g) = gossip_on(c, res) else {
        return Ok(());
    };
    let platform = req.param("platform").ok_or("needs ?platform=")?.to_string();
    let prefix = match req.param("player") {
        Some(p) => format!("{platform}/{p}"),
        None => format!("{platform}/"),
    };
    let mut by_player: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for r in g.records("profile", &prefix, 1_000_000)? {
        let key = r["key"].as_str().unwrap_or("");
        if req.param("player").is_some() && key != prefix {
            continue;
        }
        let player = key[platform.len() + 1..].to_string();
        by_player.entry(player).or_default().push(r["body"].clone());
    }
    let out: serde_json::Map<String, Value> = by_player
        .iter()
        .map(|(p, list)| {
            let mut j = opponents::merge_stats(&list.iter().collect::<Vec<_>>());
            j["kestrels"] = list.len().into();
            (p.clone(), j)
        })
        .collect();
    reply(res, json!({"platform": platform, "players": out}), 200);
    Ok(())
}

fn gossip_models(c: &Ctx, _: &Arc<Ctx>, _: &mut Request, res: &mut Response) -> Res {
    let Some(g) = gossip_on(c, res) else {
        return Ok(());
    };
    reply(res, json!({"models": g.records("model", "", 10_000)?}), 200);
    Ok(())
}

fn gossip_install(c: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let Some(g) = gossip_on(c, res) else {
        return Ok(());
    };
    let ask = parse_body(req).ok_or("a JSON body")?;
    let (Some(origin), Some(name)) = (ask["origin"].as_str(), ask["name"].as_str()) else {
        return Err("needs origin and name".into());
    };
    match g.install_model(origin, name, Path::new(&installed_dir(&c.o))) {
        Ok(v) => reply(res, v, 200), // engines load models by name when asked, so it is playable at once
        Err(e) => reply(res, json!({"error": e}), 400),
    }
    Ok(())
}

fn gossip_calibration(c: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let Some(g) = gossip_on(c, res) else {
        return Ok(());
    };
    let platform = req.param("platform").unwrap_or("").to_string();
    let alpha = req.param("ranges").map(str::to_string);
    let model = crate::core::ranges::Model::get();
    if let Some(a) = &alpha {
        model.threshold(a, 0).ok_or("ranges: 0.1 or 0.2")?;
    }
    // reading a hand takes a few milliseconds per player, so a list with ranges is capped at 200 hands
    let limit = limit_param(req, 1000).min(if alpha.is_some() { 200 } else { i64::MAX });
    let mut hands = g.records("calibration", &platform, limit)?;
    if !platform.is_empty() {
        hands.retain(|h| h["key"] == platform.as_str());
    }
    if let Some(a) = &alpha {
        for h in &mut hands {
            h["ranges"] = match crate::core::ranges::ranges_json(model, &h["body"], a) {
                Ok(r) => r["ranges"].clone(),
                Err(e) => json!({"error": e}),
            };
        }
    }
    reply(res, json!({"hands": hands}), 200);
    Ok(())
}

/// a finished hand, in gossip's calibration form, read into each player's range (core/ranges.rs)
fn ranges_route(_: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let hand = parse_body(req).ok_or("a JSON body: a hand as /v1/gossip/calibration lists them")?;
    let alpha = req.param("alpha").unwrap_or("0.2").to_string();
    let r = crate::core::ranges::ranges_json(crate::core::ranges::Model::get(), &hand, &alpha)?;
    reply(res, r, 200);
    Ok(())
}

fn gossip_ideas(c: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let Some(g) = gossip_on(c, res) else {
        return Ok(());
    };
    reply(
        res,
        json!({"ideas": g.records("idea", "", limit_param(req, 200))?}),
        200,
    );
    Ok(())
}

/// a live event to the whole fleet, not stored: {topic, data}
fn gossip_live(c: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let Some(g) = gossip_on(c, res) else {
        return Ok(());
    };
    let ask = parse_body(req).ok_or("a JSON body")?;
    let topic = ask["topic"].as_str().ok_or("needs topic")?;
    let id = g.live(topic, &ask["data"])?;
    reply(res, json!({"id": id}), 200);
    Ok(())
}

fn gossip_add_idea(c: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let Some(g) = gossip_on(c, res) else {
        return Ok(());
    };
    let idea = parse_body(req).ok_or("a JSON body")?;
    let id = format!("{}-{}", g.node_hex(), gossip::now_ms());
    g.publish("idea", &id, &idea)?;
    reply(res, json!({"id": id}), 200);
    Ok(())
}

fn health(c: &Ctx, _: &Arc<Ctx>, _: &mut Request, res: &mut Response) -> Res {
    let g = lock(&c.hub.m);
    let running = g
        .tables
        .values()
        .filter(|t| lock(&t.st).status == "playing")
        .count();
    reply(
        res,
        json!({"ok": true, "version": VERSION, "tables": g.tables.len(), "playing": running}),
        200,
    );
    Ok(())
}

fn db_info(c: &Ctx, _: &Arc<Ctx>, _: &mut Request, res: &mut Response) -> Res {
    let Some(db) = &c.db else {
        reply(res, json!({"enabled": false}), 200);
        return Ok(());
    };
    match db.stats() {
        Ok(mut j) => {
            j["enabled"] = json!(true);
            reply(res, j, 200);
        }
        Err(e) => reply(res, json!({"error": e}), 500),
    }
    Ok(())
}

fn no_db(res: &mut Response) -> Res {
    reply(res, json!({"error": "no database"}), 404);
    Ok(())
}

fn db_sessions(c: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let Some(db) = &c.db else {
        return no_db(res);
    };
    let r = db.sessions(
        int_param(req, "limit", 100, 1, 1000) as i64,
        int_param(req, "offset", 0, 0, 1 << 30) as i64,
    );
    match r {
        Ok(s) => reply(res, json!({"sessions": s}), 200),
        Err(e) => reply(res, json!({"error": e}), 500),
    }
    Ok(())
}

fn results(c: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let Some(db) = &c.db else {
        return no_db(res);
    };
    // the luck estimate reads heads-up hands only, in their connector's chips
    let hu = all_connectors(&c.o, None)
        .into_iter()
        .filter(|s| s.players == 2 && s.big > 0)
        .map(|s| (s.name, (s.big, s.stack)))
        .collect();
    let r = db.results(
        req.param("kind").unwrap_or(""),
        int_param(req, "points", 300, 2, 5000) as usize,
        &hu,
    );
    match r {
        Ok(g) => reply(res, json!({"results": g}), 200),
        Err(e) => reply(res, json!({"error": e}), 500),
    }
    Ok(())
}

fn spots_similar(c: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let Some(db) = &c.db else {
        return no_db(res);
    };
    let id = int_param(req, "spot", 0, 0, 1 << 30) as i64;
    let r = (|| -> Result<Option<Value>, String> {
        let Some((v, model)) = db.spot_vec(id)? else {
            return Ok(None);
        };
        let sim = db.similar(
            &model,
            &v,
            int_param(req, "k", 10, 1, 100) as usize,
            id,
            200000,
        )?;
        Ok(Some(json!({"spot": id, "model": model, "similar": sim})))
    })();
    match r {
        Ok(Some(j)) => reply(res, j, 200),
        Ok(None) => reply(res, json!({"error": format!("no spot {id}")}), 404),
        Err(e) => reply(res, json!({"error": e}), 500),
    }
    Ok(())
}

fn hands(c: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let Some(db) = &c.db else {
        return no_db(res);
    };
    let r = db.hands(
        int_param(req, "session", 0, 0, 1 << 30) as i64,
        req.param("connector").unwrap_or(""),
        int_param(req, "limit", 100, 1, 1000) as i64,
        int_param(req, "offset", 0, 0, 1 << 30) as i64,
    );
    match r {
        Ok(h) => reply(res, json!({"hands": h}), 200),
        Err(e) => reply(res, json!({"error": e}), 500),
    }
    Ok(())
}

fn collusion(c: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let Some(db) = &c.db else {
        return no_db(res);
    };
    match db.tables(req.param("connector").unwrap_or("")) {
        Ok((t, me)) => {
            let pairs = soft_json(&soft_play(&t, &me), 0.05);
            let flagged: Vec<Value> = pairs
                .as_array()
                .into_iter()
                .flatten()
                .filter(|p| p["flagged"] == true)
                .map(|p| p["pair"].clone())
                .collect();
            reply(
                res,
                json!({"hands": t.len(), "me": me, "flagged": flagged, "pairs": pairs,
                              "method": "soft play: each pair's bets into and folds to the partner after the flop, \
                                         against logistic main effects, in both directions; Holm over pairs at 0.05"}),
                200,
            );
        }
        Err(e) => reply(res, json!({"error": e}), 500),
    }
    Ok(())
}

fn opponents_route(c: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    if let (Some(p), Some(who)) = (req.param("platform"), req.param("player")) {
        let all = c.opponents.platform(p);
        let Some(stats) = all.as_object().and_then(|o| o.get(who)) else {
            reply(
                res,
                json!({"error": format!("no player {who} on {p}")}),
                404,
            );
            return Ok(());
        };
        let like = c.opponents.similar(p, who, 5, req.has_param("all"), 30);
        reply(
            res,
            json!({"platform": p, "player": who, "stats": stats, "like": like}),
            200,
        );
        return Ok(());
    }
    if let Some(p) = req.param("platform") {
        reply(
            res,
            json!({"platform": p, "players": c.opponents.platform(p)}),
            200,
        );
        return Ok(());
    }
    reply(res, json!({"platforms": c.opponents.platforms()}), 200);
    Ok(())
}

fn via_public(c: &Ctx, req: &Request) -> bool {
    c.o.public_hosts.contains(&req.header("Host"))
}

fn loopback(req: &Request) -> bool {
    req.remote_addr == "127.0.0.1" || req.remote_addr == "::1"
}

fn shutdown(c: &Ctx, ctx: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    if !loopback(req) || via_public(c, req) {
        reply(res, json!({"error": "only from this computer"}), 403);
        return Ok(());
    }
    reply(res, json!({"stopping": true}), 200);
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        stop_serving(&ctx);
    });
    Ok(())
}

fn list_connectors(c: &Ctx, _: &Arc<Ctx>, _: &mut Request, res: &mut Response) -> Res {
    let mut errors = vec![];
    let mut a = vec![];
    for s in all_connectors(&c.o, Some(&mut errors)) {
        let mine =
            !c.o.connectors_mine.is_empty() && path_eq(parent_path(&s.path), &c.o.connectors_mine);
        a.push(json!({"name": s.name, "codec": s.codec, "players": s.players, "path": s.path, "hosts": s.hosts,
                      "env": s.env, "big": s.big, "stack": s.stack, "mine": mine,
                      "restart": restartable(&s).is_ok()}));
    }
    reply(
        res,
        json!({"connectors": a, "not_loaded": errors, "can_add": !c.o.connectors_mine.is_empty(),
                      "folders": c.o.connectors, "added_to": c.o.connectors_mine}),
        200,
    );
    Ok(())
}

/// adding and removing connectors: from this computer only (the pre-routing check has already required the token
/// from anywhere else)
fn this_computer(c: &Ctx, req: &Request) -> bool {
    c.o.remote_connector_edits || (loopback(req) && !via_public(c, req))
}

fn add_connector(c: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    if !this_computer(c, req) {
        reply(
            res,
            json!({"error": "connectors are added on this computer only (or start Kestrel with --connector-edits token)"}),
            403,
        );
        return Ok(());
    }
    if c.o.connectors_mine.is_empty() {
        reply(
            res,
            json!({"error": "this server has no folder for added connectors"}),
            409,
        );
        return Ok(());
    }
    let body = parse_body(req);
    let Some(text) = body
        .as_ref()
        .and_then(|b| obj_get(b, "text"))
        .and_then(Value::as_str)
    else {
        reply(
            res,
            json!({"error": "need text (the connector file's YAML or JSON)"}),
            400,
        );
        return Ok(());
    };
    let body = body.as_ref().expect("parsed above");
    let mut taken = vec![];
    for d in &c.o.connectors {
        if !path_eq(d, &c.o.connectors_mine) {
            taken.extend(load_connectors(d, None).into_iter().map(|s| s.name));
        }
    }
    let r = value_bool(body, "replace", false)
        .and_then(|rep| install_connector(text, &c.o.connectors_mine, &taken, rep));
    match r {
        Ok(s) => reply(
            res,
            json!({"added": s.name, "codec": s.codec, "players": s.players, "hosts": s.hosts,
                                   "env": s.env}),
            200,
        ),
        Err(e) => reply(res, json!({"error": e}), 400),
    }
    Ok(())
}

fn delete_connector(c: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    if !this_computer(c, req) {
        reply(
            res,
            json!({"error": "connectors are removed on this computer only (or start Kestrel with --connector-edits token)"}),
            403,
        );
        return Ok(());
    }
    let name = req.matches[1].clone();
    if c.o.connectors_mine.is_empty() || !remove_connector(&name, &c.o.connectors_mine) {
        reply(
            res,
            json!({"error": format!("no added connector named {name} (Kestrel's own cannot be removed)")}),
            404,
        );
        return Ok(());
    }
    reply(res, json!({"removed": name}), 200);
    Ok(())
}

fn engines(c: &Ctx, _: &Arc<Ctx>, _: &mut Request, res: &mut Response) -> Res {
    let models = models_json(&c.o)?;
    reply(
        res,
        json!({"models": models, "solvers": solvers_json(&c.o),
                      "default": {"model": "hu-blueprint", "solver": "none"}}),
        200,
    );
    Ok(())
}

/// Whether a POST /v1/sessions body requests observe (paper-trading) mode. Absent ⇒ false, so a
/// session is never a silent dry run: observe must be asked for explicitly.
fn session_observe(body: &Value) -> bool {
    value_bool(body, "observe", false).unwrap_or(false)
}

fn start_session(c: &Ctx, ctx: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let body = parse_body(req);
    let Some(body) = body.filter(|b| obj_get(b, "connector").is_some_and(Value::is_string)) else {
        reply(res, json!({"error": "need connector (a name)"}), 400);
        return Ok(());
    };
    session_from(c, ctx, &body, res)
}

/// a platform session from its request body: start_session, and a restart replaying the body it kept
fn session_from(c: &Ctx, ctx: &Arc<Ctx>, body: &Value, res: &mut Response) -> Res {
    let body = body.clone();
    for k in ["model", "solver"] {
        if obj_get(&body, k).is_some_and(|v| !v.is_string()) {
            reply(res, json!({"error": format!("{k} must be a string")}), 400);
            return Ok(());
        }
    }
    for k in ["hands", "tournaments"] {
        if obj_get(&body, k).is_some_and(|v| !is_int(v)) {
            reply(
                res,
                json!({"error": format!("{k} must be a whole number")}),
                400,
            );
            return Ok(());
        }
    }
    let name = get_str(&body["connector"])?;
    let hands = value_int(&body, "hands", 100)?.clamp(1, 1000000);
    let cs = all_connectors(&c.o, None);
    let Some(spec) = cs.iter().find(|s| s.name == name) else {
        reply(res, json!({"error": format!("no connector {name}")}), 404);
        return Ok(());
    };
    let table9 = spec.codec == "structured";
    let ms = nine_max_models(&c.o);
    let dflt = if table9 {
        ms.first().map_or("", |m| m.0.as_str())
    } else {
        "hu-blueprint"
    };
    let model = value_str(&body, "model", dflt)?;
    let solver = value_str(&body, "solver", "none")?;
    let mut net_dir = String::new();
    if table9 {
        let Some(m) = ms.iter().find(|x| x.0 == model) else {
            reply(
                res,
                json!({"error": format!("no 9-max model {model} for this connector")}),
                400,
            );
            return Ok(());
        };
        if !nine_max_solver(&solver) {
            reply(
                res,
                json!({"error": "9-max tables take solver none, search, search-robust or search-exploit"}),
                400,
            );
            return Ok(());
        }
        net_dir = m.1.clone();
    } else {
        // the default model is left to the pack check below, which says what is missing
        if model != "hu-blueprint" && !hu_packs(&c.o.pack).iter().any(|p| p.0 == model && p.2) {
            reply(
                res,
                json!({"error": format!("model {model} cannot play this connector")}),
                400,
            );
            return Ok(());
        }
        if ["search", "search-robust", "search-exploit"].contains(&solver.as_str()) {
            reply(res, json!({"error": "search is for 9-max tables"}), 400);
            return Ok(());
        }
        let known = solvers_json(&c.o)
            .as_array()
            .into_iter()
            .flatten()
            .any(|x| x["name"] == solver.as_str() && x["available"] == true);
        if !known {
            reply(
                res,
                json!({"error": format!("solver {solver} is not available")}),
                400,
            );
            return Ok(());
        }
    }
    let tournaments = value_int(&body, "tournaments", 1)?.clamp(1, 10000);
    if !c.pack_problem.is_empty() {
        reply(res, json!({"error": c.pack_problem}), 400);
        return Ok(());
    }
    // the connector's game fixes the stack: a short one plays the short pack, and the session is recorded under it
    let model = if table9 {
        model
    } else {
        hu_model_for(
            &c.o.pack,
            c.o.hu_short_bb,
            &model,
            spec.stack * 100 / spec.big.max(1),
        )
    };
    let engine = if table9 {
        match buckets_init(Path::new(&c.o.pack)).and_then(|_| c.engines.net(&net_dir)) {
            Ok(n) => Err(n),
            Err(e) => {
                reply(res, json!({"error": e}), 400);
                return Ok(());
            }
        }
    } else {
        match c.engines.get(&c.o, &model, &solver) {
            Ok(e) => Ok(e),
            Err(e) => {
                reply(res, json!({"error": e}), 400);
                return Ok(());
            }
        }
    };
    // everything that can refuse the request comes before the table exists: a refusal leaves no table behind
    c.hub.prune_ended();
    let observe = session_observe(&body);
    let t = c.hub.add(|id| {
        TableRun::new(
            id,
            "session",
            spec.clone(),
            &model,
            &solver,
            hands,
            spec.players,
            false,
            observe,
        )
    });
    *lock(&t.config) = body.clone();
    c.hub.publish(json!({"type": "table", "table": t.id, "connector": name, "status": "starting", "model": model,
                         "solver": solver, "players": t.players}));
    let (ctx, t2) = (ctx.clone(), t.clone());
    let th = std::thread::spawn(move || table_thread(&ctx, &t2, engine, tournaments));
    *lock(&t.th) = Some(th);
    reply(res, json!({"id": t.id}), 201);
    Ok(())
}

/// a session's thread: the engine (Ok heads-up, Err a 9-max network) plays the platform until done or stopped
fn table_thread(
    c: &Arc<Ctx>,
    t: &Arc<TableRun>,
    engine: Result<Arc<Mutex<HUBlueprint>>, Arc<Net>>,
    tournaments: i32,
) {
    let mut plan = SessionPlan {
        model: t.model.clone(),
        solver: t.solver.clone(),
        hands: t.hands,
        tournaments,
        opponents: Some(&*c.opponents),
        store: c.db.clone(),
        out_dir: format!("{}/{}-{}", c.o.out, t.id, t.spec.name),
        seed: (t.id as u64).wrapping_mul(7919),
        gossip: c.gossip.clone(),
        label: pack_label(&t.model, &c.o.pack).unwrap_or_default(),
        ..Default::default()
    };
    if ["search", "search-robust", "search-exploit"].contains(&t.solver.as_str()) {
        plan.search_samples = c.o.search_samples;
        plan.search_robust = t.solver == "search-robust";
        plan.search_exploit = t.solver == "search-exploit";
    }
    plan.collude_concede = c.o.collude == "concede";
    plan.observe = t.observe;
    if plan.observe {
        lock(&t.st).scorer = Some(PaperTrade::new());
    }
    let set_status = |s: &str| {
        lock(&t.st).status = s.to_string();
        c.hub.publish(
            json!({"type": "table", "table": t.id, "connector": t.spec.name, "status": s}),
        );
    };
    set_status("playing");
    let (c2, t2) = (c.clone(), t.clone());
    let on_event: OnEvent = Arc::new(move |e: Value| {
        let mut ev = e.clone();
        ev["table"] = json!(t2.id);
        ev["connector"] = json!(t2.spec.name);
        let lucky = if e["type"] == "hand" && t2.spec.codec == "acpc" {
            luck_hand(&e, t2.spec.big, t2.spec.stack).ok().flatten()
        } else {
            None
        };
        let score_ev = {
            let mut s = lock(&t2.st);
            if let Some(lh) = lucky {
                s.luck.push(lh);
            }
            if e["type"] == "hand" {
                s.done += 1;
                s.total_bb += e["result_bb"].as_f64().unwrap_or(0.0);
                s.recent.push_back(e.clone());
                if s.recent.len() > 50 {
                    s.recent.pop_front();
                }
                ev["hands"] = json!(s.done);
                ev["bb100"] = json!(s.total_bb / s.done as f64 * 100.0);
                if let Some(n) = e["db_errors"].as_u64() {
                    s.db_errors = n;
                }
                ev["won_bb"] = json!(s.total_bb);
                if s.luck.len() >= 20 {
                    ev["luck"] = luck_estimate(&s.luck, 1).to_json();
                }
            }
            // "waiting" is a note, not the table's state: the panel keeps the last state it can draw
            if e["type"] != "waiting" {
                s.state = ev.clone();
            }
            update_score(&mut s, &e)
        };
        c2.hub.publish(ev);
        if let Some(mut se) = score_ev {
            se["table"] = json!(t2.id);
            se["connector"] = json!(t2.spec.name);
            c2.hub.publish(se);
        }
    });
    let stop = Some(t.stop.clone());
    let r = match &engine {
        Err(net) => run_ninemax_session(&t.spec, &plan, net, None, stop, Some(on_event)),
        Ok(e) => run_session(&t.spec, &plan, e, None, stop, Some(on_event)),
    };
    match r {
        Ok(sum) => {
            lock(&t.st).summary = sum.to_json();
            set_status(if t.stopped() { "stopped" } else { "finished" });
        }
        Err(e) => {
            lock(&t.st).summary = json!({"error": e});
            set_status(if t.stopped() { "stopped" } else { "failed" }); // stopped in an outage: the wait ends in an error
        }
    }
}

fn start_practice(c: &Ctx, ctx: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let Some(body) = parse_body(req) else {
        reply(res, json!({"error": "bad JSON"}), 400);
        return Ok(());
    };
    practice_from(c, ctx, &body, res)
}

/// a practice table from its request body: start_practice, and a reset replaying the body it kept
fn practice_from(c: &Ctx, ctx: &Arc<Ctx>, body: &Value, res: &mut Response) -> Res {
    let body = body.clone();
    let mut names: Vec<String> = vec![]; // "" is the user's seat
    let by_seat = contains(&body, "seats");
    if by_seat || contains(&body, "models") {
        let l = &body[if by_seat { "seats" } else { "models" }];
        let Some(l) = l.as_array() else {
            reply(
                res,
                json!({"error": "seats and models: a list of model names (or \"you\")"}),
                400,
            );
            return Ok(());
        };
        for x in l {
            let Some(nm) = x.as_str() else {
                reply(res, json!({"error": "seats and models: names only"}), 400);
                return Ok(());
            };
            names.push(if nm == "you" || nm == "You" {
                String::new()
            } else {
                nm.to_string()
            });
        }
        let yous = names.iter().filter(|n| n.is_empty()).count();
        if names.len() < 2 || names.len() > 9 {
            reply(
                res,
                json!({"error": "seats and models: 2 to 9 entries"}),
                400,
            );
            return Ok(());
        }
        if yous > 1 {
            reply(res, json!({"error": "one seat for you at most"}), 400);
            return Ok(());
        }
        if yous == names.len() {
            reply(
                res,
                json!({"error": "the table needs at least one model"}),
                400,
            );
            return Ok(());
        }
    } else {
        names.push(value_str(&body, "model", "")?);
    }
    if names.iter().any(|n| n.starts_with("hu-blueprint")) {
        return start_hu_practice(c, ctx, &body, names, by_seat, res);
    }
    let ms = nine_max_models(&c.o);
    if !c.pack_problem.is_empty() {
        reply(res, json!({"error": c.pack_problem}), 400);
        return Ok(());
    }
    if names.len() == 1 && names[0].is_empty() && !ms.is_empty() {
        names[0] = ms[0].0.clone(); // no model: the default
    }
    let mut nets: Vec<Option<Arc<Net>>> = vec![]; // one per name, the same object for a repeated name
    let loaded = (|| -> Result<Result<(), (i32, String)>, String> {
        buckets_init(Path::new(&c.o.pack))?;
        let mut cache: BTreeMap<String, Arc<Net>> = BTreeMap::new();
        let mut first: Option<Arc<Net>> = None; // every model must be able to share a table with the first
        for nm in &names {
            if nm.is_empty() && names.len() > 1 {
                nets.push(None);
                continue;
            }
            let Some(m) = ms.iter().find(|m| &m.0 == nm) else {
                return Ok(Err((404, format!("no 9-max model {nm}"))));
            };
            let n = match cache.get(nm) {
                Some(n) => n.clone(),
                None => {
                    let n = Arc::new(Net::load(&m.1)?);
                    cache.insert(nm.clone(), n.clone());
                    n
                }
            };
            let f = first.get_or_insert_with(|| n.clone()).clone();
            let why = practice_mismatch(f.info(), n.info());
            if !why.is_empty() {
                return Ok(Err((
                    400,
                    format!("these models cannot play each other: {why}"),
                )));
            }
            nets.push(Some(n));
        }
        Ok(Ok(()))
    })();
    match loaded {
        Err(e) => {
            reply(res, json!({"error": e}), 400);
            return Ok(());
        }
        Ok(Err((status, e))) => {
            reply(res, json!({"error": e}), status);
            return Ok(());
        }
        Ok(Ok(())) => {}
    }
    let is_match = names.len() > 1;
    let rotate = value_bool(&body, "rotate", true)?;
    let mut seen: Vec<String> = vec![]; // the table's title: each player once, in seat order
    let mut model = String::new();
    for nm in &names {
        let x = if nm.is_empty() {
            "you".to_string()
        } else {
            nm.clone()
        };
        if seen.contains(&x) {
            continue;
        }
        if !seen.is_empty() {
            model += " vs ";
        }
        model += &x;
        seen.push(x);
    }
    let net = nets
        .iter()
        .flatten()
        .next()
        .cloned()
        .expect("a table has a model");
    let mut pc = PracticeConfig {
        players: if by_seat {
            names.len() as i32
        } else {
            value_int(&body, "players", 9)?.clamp(2, 9)
        },
        avg_bb: value_f64(&body, "avg_bb", 20.0)?.clamp(5.0, 60.0),
        ..Default::default()
    };
    let hands = value_int(&body, "hands", 300)?.clamp(1, 100000);
    let pace = value_int(&body, "pace_ms", 700)?.clamp(0, 5000) as u64;
    pc.human = if is_match {
        names.iter().filter(|n| n.is_empty()).count() == 1
    } else {
        value_bool(&body, "human", false)?
    };
    {
        // the player's name, saved with every hand: printable, at most 40 characters ("You" when none)
        let mut nm = String::new();
        for ch in value_str(&body, "player", "")?.bytes() {
            if (32..127).contains(&ch) && nm.len() < 40 {
                nm.push(ch as char);
            }
        }
        let nm = nm.trim_matches(' ');
        if !nm.is_empty() {
            pc.human_name = nm.to_string();
        }
    }
    // knockout bounties: a PKO model plays with the share it trained with unless told otherwise; others never
    let fb = net.info().feat_bounty;
    pc.bounty = if fb > 0.0 {
        value_f64(&body, "bounty", fb)?.clamp(0.0, 0.9)
    } else {
        0.0
    };
    // the tournament switch: model seats play a heads-up model once two players are left (off unless named)
    let hu = value_str(&body, "heads_up", "")?;
    if !hu.is_empty() {
        if !hu.starts_with("hu-blueprint") {
            reply(
                res,
                json!({"error": format!("{hu} is not a heads-up model")}),
                400,
            );
            return Ok(());
        }
        match c.engines.get(&c.o, &hu, "none") {
            Ok(e) => pc.heads_up = Some(HeadsUp(e, hu.clone())),
            Err(e) => {
                reply(res, json!({"error": e}), 400);
                return Ok(());
            }
        }
        let max = c.o.hu_short_bb * 100;
        let short = hu_model_for(&c.o.pack, c.o.hu_short_bb, &hu, max);
        if short != hu {
            match c.engines.get(&c.o, &short, "none") {
                Ok(e) => pc.heads_up_short = Some((HeadsUp(e, short), max)),
                Err(e) => {
                    reply(res, json!({"error": e}), 400);
                    return Ok(());
                }
            }
        }
    }
    let spec = ConnectorSpec {
        name: "practice".into(),
        ..Default::default()
    };
    c.hub.prune_ended();
    let t = c.hub.add(|id| {
        TableRun::new(
            id, "practice", spec, &model, "none", hands, pc.players, pc.human, false,
        )
    });
    *lock(&t.config) = body.clone();
    c.hub.publish(json!({"type": "table", "table": t.id, "connector": "practice", "kind": "practice",
                         "status": "playing", "model": model, "solver": "none", "players": pc.players,
                         "human": pc.human, "heads_up": hu}));
    let logdir = format!("{}/{}-practice", c.o.out, t.id);
    let (ctx, t2) = (ctx.clone(), t.clone());
    let th = std::thread::spawn(move || {
        practice_thread(
            &ctx, &t2, &nets, &names, is_match, rotate, &pc, pace, &logdir, &model,
        )
    });
    *lock(&t.th) = Some(th);
    reply(res, json!({"id": t.id}), 201);
    Ok(())
}

/// a heads-up practice table (start_practice with a heads-up model): a person against the model, or two models. One
/// model and no person: it plays itself
fn start_hu_practice(
    c: &Ctx,
    ctx: &Arc<Ctx>,
    body: &Value,
    mut names: Vec<String>,
    by_seat: bool,
    res: &mut Response,
) -> Res {
    if !by_seat && names.len() == 1 {
        let human = value_bool(body, "human", false)?;
        names = if human {
            vec![String::new(), names[0].clone()]
        } else {
            vec![names[0].clone(), names[0].clone()]
        };
    }
    if names.len() != 2 {
        reply(
            res,
            json!({"error": "a heads-up model plays at a two-seat table"}),
            400,
        );
        return Ok(());
    }
    let packs = hu_packs(&c.o.pack);
    let mut dirs: Vec<Option<PathBuf>> = vec![];
    for nm in &names {
        if nm.is_empty() {
            dirs.push(None);
            continue;
        }
        match packs.iter().find(|p| &p.0 == nm) {
            Some(p) if p.2 => dirs.push(Some(p.1.clone())),
            Some(_) => {
                reply(
                    res,
                    json!({"error": format!("{nm} is not usable here")}),
                    400,
                );
                return Ok(());
            }
            None if nm.starts_with("hu-blueprint") => {
                reply(
                    res,
                    json!({"error": format!("no heads-up model {nm}")}),
                    404,
                );
                return Ok(());
            }
            None => {
                reply(
                    res,
                    json!({"error": "a heads-up model cannot share a table with a 9-max model"}),
                    400,
                );
                return Ok(());
            }
        }
    }
    if dirs.iter().all(Option::is_none) {
        reply(
            res,
            json!({"error": "the table needs at least one model"}),
            400,
        );
        return Ok(());
    }
    let hands = value_int(body, "hands", 300)?.clamp(1, 100000);
    let pace = value_int(body, "pace_ms", 700)?.clamp(0, 5000) as u64;
    let mut you = String::new();
    for ch in value_str(body, "player", "")?.bytes() {
        if (32..127).contains(&ch) && you.len() < 40 {
            you.push(ch as char);
        }
    }
    let you = match you.trim_matches(' ') {
        "" => "You".to_string(),
        x => x.to_string(),
    };
    let human = names.iter().any(String::is_empty);
    let model = if names[0] == names[1] {
        names[0].clone()
    } else {
        names
            .iter()
            .map(|n| if n.is_empty() { "you" } else { n.as_str() })
            .collect::<Vec<_>>()
            .join(" vs ")
    };
    let spec = ConnectorSpec {
        name: "practice".into(),
        ..Default::default()
    };
    c.hub.prune_ended();
    let t = c
        .hub
        .add(|id| TableRun::new(id, "practice", spec, &model, "none", hands, 2, human, false));
    *lock(&t.config) = body.clone();
    c.hub.publish(json!({"type": "table", "table": t.id, "connector": "practice", "kind": "practice",
                         "status": "playing", "model": model, "solver": "none", "players": 2, "human": human,
                         "headsup": true}));
    let logdir = format!("{}/{}-practice", c.o.out, t.id);
    let (ctx, t2) = (ctx.clone(), t.clone());
    let th = std::thread::spawn(move || {
        hu_practice_thread(&ctx, &t2, &names, &dirs, &you, pace, &logdir, &model)
    });
    *lock(&t.th) = Some(th);
    reply(res, json!({"id": t.id}), 201);
    Ok(())
}

#[derive(Default)]
struct Score {
    seats: i32,
    firsts: i32,
    paid: i32,
    prize: f64,
    prize2: f64,
}

#[allow(clippy::too_many_arguments)]
fn practice_thread(
    c: &Arc<Ctx>,
    t: &Arc<TableRun>,
    nets: &[Option<Arc<Net>>],
    names: &[String],
    is_match: bool,
    rotate: bool,
    pc: &PracticeConfig,
    pace: u64,
    logdir: &str,
    model: &str,
) {
    lock(&t.st).status = "playing".into();
    let _ = std::fs::create_dir_all(logdir);
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(format!("{logdir}/hands.jsonl"))
        .ok();
    let db = c.db.clone();
    let mut sid: i64 = 0;
    if let Some(db) = &db {
        sid = db
            .begin_session("practice", "practice", model, "none", logdir)
            .unwrap_or(0); // a copy: never stops play
    }
    let mut db_errs = WriteErrors::default();
    let mut round: u64 = 0;
    let mut score: BTreeMap<String, Score> = BTreeMap::new();
    let mut finished = 0;
    let bounty = pc.bounty.clamp(0.0, 0.9);
    let mut fair = 0.0;
    for p in pc.payouts.iter().take(pc.players.max(0) as usize) {
        fair += p;
    }
    fair = ((1.0 - bounty) * fair + bounty) / pc.players as f64;
    let board = |score: &BTreeMap<String, Score>, finished: i32| -> Value {
        let mut a: Vec<Value> = vec![];
        for (m, x) in score {
            let mean = if x.seats > 0 {
                x.prize / x.seats as f64
            } else {
                0.0
            };
            let var = if x.seats > 1 {
                f64::max(
                    0.0,
                    (x.prize2 - x.seats as f64 * mean * mean) / (x.seats - 1) as f64,
                )
            } else {
                0.0
            };
            let se = if x.seats > 1 {
                (var / x.seats as f64).sqrt()
            } else {
                0.0
            };
            a.push(
                json!({"model": m, "seats": x.seats, "prize": mean, "edge": mean - fair, "se": se,
                          "firsts": x.firsts, "paid": x.paid}),
            );
        }
        let mut idx: Vec<usize> = (0..a.len()).collect();
        std_sort(&mut idx, |&i, &j| {
            a[i]["prize"].as_f64() > a[j]["prize"].as_f64()
        });
        let a: Vec<Value> = idx.into_iter().map(|i| a[i].clone()).collect();
        json!({"tournaments": finished, "fair": fair, "models": a})
    };
    let base = nets
        .iter()
        .flatten()
        .next()
        .expect("a table has a model")
        .clone();
    'tables: while !t.stopped() && lock(&t.st).done < t.hands {
        let mut cfg = pc.clone();
        cfg.seed = (t.id as u64).wrapping_mul(1000003).wrapping_add(round) ^ seed_salt();
        let lineup: Vec<PracticeSeat> = (0..names.len())
            .map(|k| {
                let j = (k + if rotate { round as usize } else { 0 }) % names.len();
                PracticeSeat {
                    model: names[j].clone(),
                    net: nets[j].as_deref(),
                }
            })
            .collect();
        round += 1;
        let tour = if is_match {
            PracticeTournament::lineup(&lineup, &cfg)
        } else {
            PracticeTournament::new(&base, &cfg, "Kestrel")
        };
        let mut tour = match tour {
            Ok(x) => x,
            Err(e) => {
                eprintln!("kestreld: practice table {}: {e}", t.id);
                break;
            }
        };
        while !tour.over() && !t.stopped() && lock(&t.st).done < t.hands {
            let mut ask = |q: &Value| -> Answer {
                let mut ev = q.clone();
                ev["table"] = json!(t.id);
                ev["connector"] = json!("practice");
                ev["kind"] = json!("practice");
                {
                    let mut w = lock(&t.wait);
                    w.your_turn = ev.clone();
                    w.answer = -2;
                }
                lock(&t.st).state = ev.clone();
                c.hub.publish(ev);
                let mut w = lock(&t.wait);
                while w.answer == -2 && !t.stopped() {
                    w = t.wait_cv.wait(w).unwrap_or_else(|e| e.into_inner());
                }
                w.your_turn = Value::Null;
                if t.stopped() {
                    Answer::Stop
                } else if w.answer == -3 {
                    Answer::To(w.to)
                } else {
                    Answer::Slot(w.answer.max(0) as usize)
                }
            };
            let mut emit = |e: &Value| {
                let mut ev = e.clone();
                ev["table"] = json!(t.id);
                ev["connector"] = json!("practice");
                ev["kind"] = json!("practice");
                ev["tournament"] = json!(round);
                if is_match && e["type"] == "practice_hand" {
                    if e["over"] == true {
                        // score the finished tournament, seat by seat
                        finished += 1;
                        for r in e["standings"].as_array().into_iter().flatten() {
                            let x = score
                                .entry(r["model"].as_str().unwrap_or("").to_string())
                                .or_default();
                            let p = r["prize"].as_f64().unwrap_or(0.0);
                            x.seats += 1;
                            x.prize += p;
                            x.prize2 += p * p;
                            x.firsts += (r["place"].as_f64() == Some(1.0)) as i32;
                            x.paid += (p > 0.0) as i32;
                        }
                    }
                    ev["match"] = board(&score, finished);
                }
                // the record keeps the whole hand (every player's cards, the networks' probabilities); what is shown
                // and sent to the screens never does
                let mut shown = ev.clone();
                if let Some(o) = shown.as_object_mut() {
                    o.remove("private");
                }
                {
                    let mut s = lock(&t.st);
                    if e["type"] == "practice_hand" {
                        s.done += 1;
                        ev["hands"] = json!(s.done);
                        shown["hands"] = json!(s.done);
                        s.summary = e["standings"].clone();
                    }
                    s.state = shown.clone();
                }
                c.hub.publish(shown);
                if e["type"] == "practice_hand" {
                    if let Some(f) = log.as_mut() {
                        let _ = writeln!(f, "{ev}");
                    }
                    if db.is_some() {
                        let mut row = ev.clone();
                        if let Some(o) = row.as_object_mut() {
                            o.remove("private"); // the database is served (/v1/hands): the hidden cards stay in the file
                        }
                        row["model"] = json!(model);
                        practice_row(c, t, &db, sid, &row, &mut db_errs);
                    }
                }
                if pace > 0 && e["type"] == "practice_decision" {
                    t.pause(pace);
                }
            };
            let r = if pc.human {
                tour.play_hand(&mut emit, Some(&mut ask))
            } else {
                tour.play_hand(&mut emit, None)
            };
            if let Err(e) = r {
                eprintln!("kestreld: practice table {}: {e}", t.id);
                break 'tables;
            }
            if pace > 0 {
                t.pause(pace * 2);
            }
        }
    }
    let status = if t.stopped() { "stopped" } else { "finished" };
    lock(&t.st).status = status.into();
    if is_match {
        let mut text = dump_indent1(&board(&score, finished));
        text.push(b'\n');
        let _ = std::fs::write(format!("{logdir}/match.json"), text);
    }
    if sid != 0 {
        let standings = lock(&t.st).summary.clone();
        if let Some(db) = &db {
            let _ = db.end_session(sid, &standings);
        }
    }
    c.hub.publish(json!({"type": "table", "table": t.id, "connector": "practice", "kind": "practice", "status": status}));
}

/// a practice hand into the database. A write that still fails after its retries (or has no session row to go to) is
/// counted on the table and published, so the dashboard shows that the database is missing hands
fn practice_row(
    c: &Ctx,
    t: &TableRun,
    db: &Option<Arc<Store>>,
    sid: i64,
    row: &Value,
    errs: &mut WriteErrors,
) {
    if store_practice_hand(t, db, sid, row, errs) {
        let n = errs.count;
        let ev = json!({"type": "db_errors", "table": t.id, "connector": "practice", "kind": "practice",
                        "db_errors": n});
        c.hub.publish(ev);
    }
}

/// true when the hand did not reach the database (then counted on the table)
fn store_practice_hand(
    t: &TableRun,
    db: &Option<Arc<Store>>,
    sid: i64,
    row: &Value,
    errs: &mut WriteErrors,
) -> bool {
    let Some(st) = db else { return false };
    let r = if sid == 0 {
        Err("database: no session row, hand not stored".to_string())
    } else {
        st.add_hand(sid, row).map(|_| ())
    };
    let Err(e) = r else { return false };
    errs.note(&format!("kestreld: practice table {}", t.id), &e);
    lock(&t.st).db_errors = errs.count;
    true
}

/// chips (big blind 100) as big blinds, for labels
fn hu_bb(chips: i64) -> String {
    let x = chips as f64 / 100.0;
    if (x - x.round()).abs() < 1e-9 {
        format!("{x:.0} bb")
    } else {
        format!("{x:.1} bb")
    }
}

/// a person's or a model's move as the table shows it
fn hu_label(kind: u8, to: i64, s: &HUSpot) -> String {
    match kind {
        b'f' => "fold".into(),
        b'b' if to >= s.max_to => format!("all-in {}", hu_bb(to)),
        b'b' if s.facing || s.their_bet > 0 => format!("raise to {}", hu_bb(to)),
        b'b' => format!("bet {}", hu_bb(to)),
        _ if s.facing => format!(
            "call {}",
            hu_bb(s.their_bet.min(s.my_bet + s.my_stack) - s.my_bet)
        ),
        _ => "check".into(),
    }
}

/// what a person may do at a heads-up spot: every action of the model's tree there (deduplicated once sizes clamp to
/// the same amount), with the model's probability as advice; fold, check or call and all-in at least
fn hu_choices(ans: &HUAnswer, s: &HUSpot) -> Vec<(u8, i64, String, f64)> {
    let mut out: Vec<(u8, i64, String, f64)> = vec![];
    let mut add = |kind: u8, to: i64, p: f64| {
        let (kind, to) = match kind {
            b'f' if !s.facing => return,
            b'b' if !s.can_raise => (b'k', 0),
            b'b' => (b'b', to.clamp(s.min_to, s.max_to)),
            b'f' => (b'f', 0),
            _ => (b'k', 0),
        };
        if let Some(x) = out.iter_mut().find(|x| x.0 == kind && x.1 == to) {
            x.3 += p;
        } else {
            out.push((kind, to, hu_label(kind, to, s), p));
        }
    };
    for o in &ans.all {
        add(o.kind, o.to, o.prob);
    }
    add(b'f', 0, 0.0);
    add(b'k', 0, 0.0);
    add(b'b', s.max_to, 0.0);
    out.sort_by_key(|x| (x.0 != b'f', x.0 != b'k', x.1));
    out
}

/// a heads-up practice table: two seats (a person and a model, or two models) at the models' depth (200bb for the
/// default pack), stacks reset every hand, the button alternating. Events as the 9-max practice table's, so the screen draws it the same way; `headsup` marks it
#[allow(clippy::too_many_arguments)]
fn hu_practice_thread(
    c: &Arc<Ctx>,
    t: &Arc<TableRun>,
    names: &[String],
    dirs: &[Option<PathBuf>],
    you: &str,
    pace: u64,
    logdir: &str,
    model: &str,
) {
    use std::cell::RefCell;
    lock(&t.st).status = "playing".into();
    let mut engines: Vec<Option<HUBlueprint>> = vec![];
    for (k, d) in dirs.iter().enumerate() {
        match d.as_ref().map(|d| HUBlueprint::new(d, 0.05, 0.9, None)) {
            Some(Ok(mut e)) => {
                e.set_salt(
                    (t.id as u64)
                        .wrapping_mul(1_000_003)
                        .wrapping_add(k as u64 + 1),
                );
                engines.push(Some(e));
            }
            Some(Err(e)) => {
                eprintln!("kestreld: practice table {}: {e}", t.id);
                lock(&t.st).status = "failed".into();
                c.hub.publish(json!({"type": "table", "table": t.id, "connector": "practice", "kind": "practice",
                                     "status": "failed"}));
                return;
            }
            None => engines.push(None),
        }
    }
    // the hand is dealt at the models' depth; two models trained at different depths cannot share a table
    let depths: Vec<i64> = engines.iter().flatten().map(HUBlueprint::depth).collect();
    let stack = depths.first().copied().unwrap_or(20000);
    if depths.iter().any(|&d| d != stack) {
        eprintln!(
            "kestreld: practice table {}: the two models were trained at different depths",
            t.id
        );
        lock(&t.st).status = "failed".into();
        c.hub.publish(
            json!({"type": "table", "table": t.id, "connector": "practice", "kind": "practice",
                             "status": "failed"}),
        );
        return;
    }
    let human = names.iter().any(|n| n.is_empty());
    let shown_name = |p: usize| -> String {
        if names[p].is_empty() {
            you.to_string()
        } else if names[0] == names[1] {
            format!("{} #{}", names[p], p + 1)
        } else {
            names[p].clone()
        }
    };
    let _ = std::fs::create_dir_all(logdir);
    let mut log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(format!("{logdir}/hands.jsonl"))
        .ok();
    let db = c.db.clone();
    let sid = db.as_ref().map_or(0, |db| {
        // each seat's pack by name, as a session records it
        let stored: Vec<String> = model
            .split(" vs ")
            .map(|n| pack_label(n, &c.o.pack).unwrap_or_else(|| n.to_string()))
            .collect();
        db.begin_session("practice", "practice", &stored.join(" vs "), "none", logdir)
            .unwrap_or(0)
    });
    let mut db_errs = WriteErrors::default();
    let mut rng = Mt64::new((t.id as u64).wrapping_mul(7919) ^ 0x5EED ^ seed_salt());
    let (mut sum, mut sum2, mut n) = (0.0f64, 0.0f64, 0i64); // player 0's result per hand, bb
    let publish = |ev: &mut Value| {
        ev["table"] = json!(t.id);
        ev["connector"] = json!("practice");
        ev["kind"] = json!("practice");
        ev["headsup"] = json!(true);
    };
    while !t.stopped() && lock(&t.st).done < t.hands {
        let hand = lock(&t.st).done + 1;
        let btn = ((hand - 1) % 2) as usize; // the player on seat 0 (button, small blind)
        let at = [btn, 1 - btn]; // at[seat]: the player there
        let mut deck: Vec<i32> = (0..52).collect();
        Mt64::new(
            (t.id as u64)
                .wrapping_mul(1_000_003)
                .wrapping_add(hand as u64)
                ^ seed_salt(),
        )
        .shuffle(&mut deck);
        let pos = ["BTN/SB", "BB"];
        let log: RefCell<Vec<Value>> = RefCell::new(vec![]);
        let last: RefCell<Option<(Vec<Value>, bool)>> = RefCell::new(None); // the model's options, and its seat
        let private: RefCell<Vec<Value>> = RefCell::new(vec![]);
        let picked: RefCell<Vec<(u8, i64, String, f64)>> = RefCell::new(vec![]);
        let seats = |s: &HUSpot, me: usize, mine: i64, theirs: i64| -> Value {
            // each seat's stack behind and its bet this street; a person sees their own cards, a watcher both
            let mut a = vec![];
            for seat in 0..2 {
                let p = at[seat];
                let (bet, left) = if seat == me {
                    (mine, s.my_stack - (mine - s.my_bet))
                } else {
                    (theirs, s.their_stack)
                };
                let show = !human || names[p].is_empty();
                let hole = if show {
                    json!([card_str(deck[2 * seat]), card_str(deck[2 * seat + 1])])
                } else {
                    Value::Null
                };
                a.push(json!({"seat": seat, "name": shown_name(p), "pos": pos[seat], "stack_bb": left as f64 / 100.0,
                              "in_bb": bet as f64 / 100.0, "you": names[p].is_empty(), "hole": hole}));
            }
            Value::Array(a)
        };
        let street_of = |s: &HUSpot| s.streets.len().saturating_sub(1);
        let board_of = |s: &HUSpot| -> Value {
            json!(s.board.iter().map(|&c| card_str(c)).collect::<Vec<_>>())
        };
        let mut decide = |seat: usize, s: &HUSpot| -> Option<(u8, i64)> {
            let p = at[seat];
            if names[p].is_empty() {
                let adv = engines
                    .iter_mut()
                    .flatten()
                    .next()
                    .map(|e| e.decide(s, false, 0))
                    .unwrap_or_default();
                let ch = hu_choices(&adv, s);
                let choices: Vec<Value> = ch
                    .iter()
                    .enumerate()
                    .map(|(k, x)| json!({"slot": k, "label": x.2, "advice": x.3}))
                    .collect();
                let raise = if s.can_raise {
                    raise_json(
                        0,
                        s.their_bet.max(s.my_bet),
                        s.min_to,
                        s.max_to,
                        s.pot,
                        s.their_bet - s.my_bet,
                    )
                } else {
                    Value::Null
                };
                let mut ev = json!({"type": "practice_your_turn", "hand": hand, "street": street_of(s), "actor": seat,
                    "pos": pos[seat], "choices": choices, "raise": raise, "seats": seats(s, seat, s.my_bet, s.their_bet),
                    "board": board_of(s), "pot_bb": s.pot as f64 / 100.0, "log": log.borrow().clone(),
                    "players_left": 2});
                publish(&mut ev);
                {
                    let mut w = lock(&t.wait);
                    w.your_turn = ev.clone();
                    w.answer = -2;
                }
                lock(&t.st).state = ev.clone();
                c.hub.publish(ev);
                let mut w = lock(&t.wait);
                while w.answer == -2 && !t.stopped() {
                    w = t.wait_cv.wait(w).unwrap_or_else(|e| e.into_inner());
                }
                w.your_turn = Value::Null;
                if t.stopped() {
                    return None;
                }
                *last.borrow_mut() = None;
                *picked.borrow_mut() = ch.clone();
                if w.answer == -3 && s.can_raise {
                    // the person's own size: the model maps it into its tree as it does Slumbot's (decide)
                    return Some((b'b', w.to.clamp(s.min_to, s.max_to)));
                }
                let k = (w.answer.max(0) as usize).min(ch.len() - 1);
                return Some((ch[k].0, ch[k].1));
            }
            let e = engines[p].as_mut().expect("a model seat has an engine");
            let ans = e.decide(s, false, 0);
            let total: f64 = ans.options.iter().map(|o| o.prob).sum();
            let (kind, to) = if !ans.on_tree || ans.options.is_empty() || total <= 0.0 {
                (b'k', 0)
            } else {
                let mut x = rng.uniform() * total;
                let mut pick = &ans.options[ans.options.len() - 1];
                for o in &ans.options {
                    if x < o.prob {
                        pick = o;
                        break;
                    }
                    x -= o.prob;
                }
                (pick.kind, pick.to)
            };
            let opts: Vec<Value> = ans
                .options
                .iter()
                .filter(|o| o.prob >= 0.005 || (o.kind, o.to) == (kind, to))
                .map(|o| {
                    json!({"label": hu_label(o.kind, o.to, s), "prob": o.prob / total.max(1e-12),
                                "chosen": (o.kind, o.to) == (kind, to)})
                })
                .collect();
            *last.borrow_mut() = Some((opts, true));
            Some((kind, to))
        };
        let mut acted = |seat: usize, a: &HUAction, s: &HUSpot| {
            let p = at[seat];
            let said = hu_label(a.kind, a.to, s);
            let st = street_of(s);
            log.borrow_mut().push(
                json!({"street": st, "pos": pos[seat], "name": shown_name(p), "action": said}),
            );
            let opts = last.borrow_mut().take();
            private.borrow_mut().push(
                json!({"street": st, "pos": pos[seat], "name": shown_name(p),
                "human": names[p].is_empty(), "action": said,
                "options": opts.as_ref().map_or(Value::Null, |o| Value::Array(o.0.clone()))}),
            );
            let mine = if a.kind == b'f' { s.my_bet } else { a.to };
            let hidden = human;
            let options = match (&opts, hidden) {
                (Some(o), false) => Value::Array(o.0.clone()),
                _ => json!([{"label": said, "prob": Value::Null, "chosen": true}]),
            };
            let mut ev = json!({"type": "practice_decision", "hand": hand, "street": st, "actor": seat,
                "pos": pos[seat], "name": shown_name(p), "model": if names[p].is_empty() { "You" } else { &names[p] },
                "options": options, "seats": seats(s, seat, mine, s.their_bet), "board": board_of(s),
                "pot_bb": (s.pot + mine - s.my_bet) as f64 / 100.0, "players_left": 2, "hidden": hidden,
                "log": log.borrow().clone()});
            publish(&mut ev);
            lock(&t.st).state = ev.clone();
            c.hub.publish(ev);
            if pace > 0 && !names[p].is_empty() {
                t.pause(pace);
            }
        };
        let Some(end) = play_hand(&deck, stack, &mut decide, &mut acted) else {
            break; // stopping
        };
        let r0 = end.seat0 as f64 / 100.0; // seat 0's result, bb
        let res_p0 = if btn == 0 { r0 } else { -r0 };
        n += 1;
        sum += res_p0;
        sum2 += res_p0 * res_p0;
        let mut results = vec![];
        let folded = end
            .streets
            .last()
            .and_then(|x| x.last())
            .filter(|a| a.kind == b'f')
            .map(|a| a.player as usize);
        for seat in 0..2 {
            let p = at[seat];
            let show = !human || names[p].is_empty() || end.showdown;
            results.push(json!({"seat": seat, "pos": pos[seat], "name": shown_name(p),
                "result_bb": if seat == 0 { r0 } else { -r0 },
                "hole": if show { json!([card_str(deck[2 * seat]), card_str(deck[2 * seat + 1])]) } else { Value::Null },
                "folded": folded == Some(seat), "you": names[p].is_empty()}));
        }
        let mean = sum / n as f64;
        let se = if n > 1 {
            ((sum2 / n as f64 - mean * mean).max(0.0) / (n - 1) as f64).sqrt()
        } else {
            0.0
        };
        let standings: Vec<Value> = (0..2)
            .map(|p| {
                let sg = if p == 0 { 1.0 } else { -1.0 };
                json!({"name": shown_name(p), "model": if names[p].is_empty() { "You" } else { &names[p] },
                       "chips_bb": sg * sum, "won_bb": sg * sum, "bb100": sg * 100.0 * mean, "se100": 100.0 * se,
                       "place": 0, "prize": 0.0})
            })
            .collect();
        let board: Vec<String> = deck[4..4 + end.board_n]
            .iter()
            .map(|&x| card_str(x))
            .collect();
        let all5: Vec<String> = deck[4..9].iter().map(|&x| card_str(x)).collect();
        let holes: Vec<Value> = (0..2)
            .map(|seat| {
                json!({"seat": seat, "pos": pos[seat], "name": shown_name(at[seat]),
                               "hole": [card_str(deck[2 * seat]), card_str(deck[2 * seat + 1])]})
            })
            .collect();
        let mut ev = json!({"type": "practice_hand", "hand": hand, "board": board, "results": results,
            "showdown": end.showdown, "log": log.borrow().clone(), "standings": standings, "over": false,
            "private": {"decisions": private.borrow().clone(), "board": all5, "holes": holes}});
        publish(&mut ev);
        ev["hands"] = json!(hand);
        let mut shown = ev.clone();
        if let Some(o) = shown.as_object_mut() {
            o.remove("private");
        }
        {
            let mut s = lock(&t.st);
            s.done = hand;
            s.summary = shown["standings"].clone();
            s.state = shown.clone();
        }
        c.hub.publish(shown.clone());
        if let Some(f) = log_file.as_mut() {
            let _ = writeln!(f, "{ev}");
        }
        if db.is_some() {
            let mut row = shown;
            row["model"] = json!(model);
            practice_row(c, t, &db, sid, &row, &mut db_errs);
        }
        if pace > 0 {
            t.pause(pace * 2);
        }
    }
    let status = if t.stopped() { "stopped" } else { "finished" };
    lock(&t.st).status = status.into();
    if sid != 0 {
        let standings = lock(&t.st).summary.clone();
        if let Some(db) = &db {
            let _ = db.end_session(sid, &standings);
        }
    }
    c.hub.publish(json!({"type": "table", "table": t.id, "connector": "practice", "kind": "practice", "status": status}));
}

/// mixed into every practice seed, fresh each server start: a table that gets an id an earlier run used (after
/// --clear-data, or on another computer) deals new cards instead of replaying that table's hands
fn seed_salt() -> u64 {
    static SALT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *SALT.get_or_init(|| {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        let mut x = t ^ ((std::process::id() as u64) << 32);
        x ^= x >> 33; // splitmix-style finish: nearby start times give unrelated salts
        x = x.wrapping_mul(0xff51afd7ed558ccd);
        x ^ (x >> 33)
    })
}

fn practice_act(c: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let id = table_id(&req.matches[1]);
    if id < 0 {
        reply(res, json!({"error": "table id out of range"}), 400);
        return Ok(());
    }
    let Some(t) = c.hub.table(id) else {
        reply(res, json!({"error": "no such table"}), 404);
        return Ok(());
    };
    let body = parse_body(req);
    let to_bb = body
        .as_ref()
        .and_then(|b| obj_get(b, "to_bb"))
        .and_then(Value::as_f64)
        .filter(|x| x.is_finite());
    if let Some(x) = to_bb {
        // a size of the person's own: clamped to the question's legal range
        let mut w = lock(&t.wait);
        if w.your_turn.is_null() {
            reply(res, json!({"error": "not your turn"}), 409);
            return Ok(());
        }
        let r = &w.your_turn["raise"];
        let (Some(lo), Some(hi)) = (r["min_bb"].as_f64(), r["max_bb"].as_f64()) else {
            reply(res, json!({"error": "no bet or raise is legal here"}), 400);
            return Ok(());
        };
        w.to = (x.clamp(lo, hi) * 100.0).round() as i64;
        w.answer = -3;
        drop(w);
        t.wait_cv.notify_all();
        reply(res, json!({"ok": true}), 200);
        return Ok(());
    }
    let Some(slot) = body
        .as_ref()
        .and_then(|b| obj_get(b, "slot"))
        .filter(|v| is_int(v))
    else {
        reply(res, json!({"error": "need slot or to_bb"}), 400);
        return Ok(());
    };
    let slot = slot.as_i64().unwrap_or(i64::MAX);
    {
        let mut w = lock(&t.wait);
        if w.your_turn.is_null() {
            reply(res, json!({"error": "not your turn"}), 409);
            return Ok(());
        }
        let ok = w.your_turn["choices"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|c| c["slot"].as_i64() == Some(slot));
        if !ok {
            reply(res, json!({"error": "not a legal move"}), 400);
            return Ok(());
        }
        w.answer = slot as i32;
    }
    t.wait_cv.notify_all();
    reply(res, json!({"ok": true}), 200);
    Ok(())
}

fn icm_route(_: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let Some(b) = parse_body(req).filter(Value::is_object) else {
        reply(res, json!({"error": "bad JSON"}), 400);
        return Ok(());
    };
    match icm_equity(&b) {
        Ok(Ok(j)) => reply(res, j, 200),
        Ok(Err(e)) | Err(e) => reply(res, json!({"error": e}), 400),
    }
    Ok(())
}

/// ICM for {stacks, payouts, model}: Ok(Ok) the answer, Ok(Err) a refused request, Err a malformed one
pub fn icm_equity(b: &Value) -> Result<Result<Value, String>, String> {
    let st = f64_vec(super::json_util::at(b, "stacks")?)?;
    let pay = f64_vec(super::json_util::at(b, "payouts")?)?;
    if st.is_empty() || st.len() > 20 {
        return Ok(Err("1 to 20 stacks".into()));
    }
    let model = value_str(b, "model", "mh")?;
    if model != "mh" && model != "mw" {
        return Ok(Err("model is mh or mw".into()));
    }
    let eq = if model == "mw" {
        icm_mw(&st, &pay)?
    } else {
        icm(&st, &pay)?
    };
    Ok(Ok(json!({"equity": eq, "model": model})))
}

fn decide(c: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let Some(b) = parse_body(req) else {
        reply(res, json!({"error": "bad JSON"}), 400);
        return Ok(());
    };
    let game = value_str(&b, "game", "")?;
    if game != "headsup" && game != "ninemax" {
        reply(
            res,
            json!({"error": "game must be headsup or ninemax"}),
            400,
        );
        return Ok(());
    }
    if !c.pack_problem.is_empty() {
        reply(res, json!({"error": c.pack_problem}), 400);
        return Ok(());
    }
    if game == "ninemax" {
        let ms = nine_max_models(&c.o);
        if ms.is_empty() {
            reply(res, json!({"error": "no 9-max model is installed"}), 404);
            return Ok(());
        }
        let model = value_str(&b, "model", &ms[0].0)?;
        let Some(m) = ms.iter().find(|m| m.0 == model) else {
            reply(
                res,
                json!({"error": format!("no 9-max model {model}")}),
                404,
            );
            return Ok(());
        };
        let r = (|| -> Result<(Value, i32), String> {
            let solver = value_str(&b, "solver", "none")?;
            if !nine_max_solver(&solver) {
                return Ok((
                    json!({"error": "solver is none, search, search-robust or search-exploit"}),
                    400,
                ));
            }
            let mut sc = SearchConfig {
                samples: value_int(&b, "samples", c.o.search_samples)?.clamp(1024, 4096),
                robust: solver == "search-robust",
                ..Default::default()
            };
            if solver == "search-exploit" {
                sc.exploit_weight = 0.5;
            }
            sc.seed = u64::from_str_radix(&os_hex(8)?, 16).unwrap_or(0); // std::random_device: 32 bits
            buckets_init(Path::new(&c.o.pack))?;
            let net = c.engines.net(&m.1)?;
            let sp = NMSpot::from_json(&b)?;
            let adv = ninemax_decide(&net, &sp, if solver == "none" { None } else { Some(&sc) })?;
            let mut j = adv.to_json();
            j["model"] = json!(model);
            j["solver"] = json!(solver);
            let k = value_int(&b, "similar", 0)?.clamp(0, 100);
            if let (true, Some(db), true) = (k > 0, &c.db, adv.error.is_empty()) {
                j["similar"] = db.similar(&model, &adv.embedding, k as usize, 0, 200000)?;
            }
            Ok((j, if adv.error.is_empty() { 200 } else { 400 }))
        })();
        match r {
            Ok((j, s)) => reply(res, j, s),
            Err(e) => reply(res, json!({"error": e}), 400),
        }
        return Ok(());
    }
    let r = (|| -> Result<(Value, i32), String> {
        // a heads-up solver this server has: each name would cache its own engine (a copy of the pack)
        let solver = value_str(&b, "solver", "none")?;
        let known = solvers_json(&c.o)
            .as_array()
            .into_iter()
            .flatten()
            .any(|x| {
                x["name"] == solver.as_str() && x["available"] == true && x.get("players").is_none()
            });
        if !known {
            return Ok((
                json!({"error": format!("solver {solver} is not available")}),
                400,
            ));
        }
        let g = Game {
            big: value_int(&b, "big", 100)? as i64,
            stack: value_int(&b, "stack", 20000)? as i64,
        };
        let asked = value_str(&b, "model", "hu-blueprint")?;
        let model = hu_model_for(
            &c.o.pack,
            c.o.hu_short_bb,
            &asked,
            g.stack * 100 / g.big.max(1),
        );
        let eng = c.engines.get(&c.o, &model, &solver)?;
        let action = value_str(&b, "action", "")?;
        let pos = value_int(&b, "pos", 0)?;
        let (hole, board) = (str_vec(&b, "hole")?, str_vec(&b, "board")?);
        let Some(sp) = codec_acpc::spot(&action, pos, &hole, &board, &g)? else {
            return Ok((
                json!({"error": "it is not this position's turn in that action string"}),
                400,
            ));
        };
        let ans = lock(&eng).decide(&sp, false, 0);
        let opts: Vec<Value> = ans
            .options
            .iter()
            .map(|x| {
                let a = match x.kind {
                    b'f' => "fold",
                    b'k' if sp.facing => "call",
                    b'k' => "check",
                    _ => "raise",
                };
                json!({"action": a, "to": x.to, "prob": x.prob, "send": codec_acpc::encode(x, &sp)})
            })
            .collect();
        Ok((
            json!({"model": model, "on_tree": ans.on_tree, "resolved": ans.resolved, "floored": ans.floored,
                   "options": opts}),
            200,
        ))
    })();
    match r {
        Ok((j, s)) => reply(res, j, s),
        Err(e) => reply(res, json!({"error": e}), 400),
    }
    Ok(())
}

fn sessions(c: &Ctx, _: &Arc<Ctx>, _: &mut Request, res: &mut Response) -> Res {
    let g = lock(&c.hub.m);
    let a: Vec<Value> = g
        .tables
        .values()
        .map(|t| table_json(t, &lock(&t.st)))
        .collect();
    reply(res, json!({"sessions": a, "seq": g.seq}), 200);
    Ok(())
}

fn session(c: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let id = table_id(&req.matches[1]);
    if id < 0 {
        reply(res, json!({"error": "table id out of range"}), 400);
        return Ok(());
    }
    let g = lock(&c.hub.m);
    let Some(t) = g.tables.get(&id) else {
        reply(res, json!({"error": "no such table"}), 404);
        return Ok(());
    };
    let s = lock(&t.st);
    let mut j = table_json(t, &s);
    j["state"] = s.state.clone();
    j["recent"] = Value::Array(s.recent.iter().cloned().collect());
    reply(res, j, 200);
    Ok(())
}

fn stop_session(c: &Ctx, _: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let id = table_id(&req.matches[1]);
    if id < 0 {
        reply(res, json!({"error": "table id out of range"}), 400);
        return Ok(());
    }
    let g = lock(&c.hub.m);
    let Some(t) = g.tables.get(&id) else {
        reply(res, json!({"error": "no such table"}), 404);
        return Ok(());
    };
    if matches!(
        lock(&t.st).status.as_str(),
        "finished" | "stopped" | "failed"
    ) {
        // an ended table: off the dashboard (its hands stay in the database and its folder)
        let t = t.clone();
        drop(g);
        lock(&c.hub.m).tables.remove(&id);
        if let Some(h) = lock(&t.th).take() {
            let _ = h.join();
        }
        c.hub
            .publish(json!({"type": "table", "table": id, "status": "closed"}));
        reply(res, json!({"closed": id}), 200);
        return Ok(());
    }
    t.set_stop();
    reply(res, json!({"stopping": id}), 200);
    Ok(())
}

/// a practice table started again with the same body: the old one stops (its hands stay in the database and its
/// folder), and a new id means a new seed, so fresh stacks from the first level. The old table leaves the dashboard
/// only once the new one has started, so a refused restart keeps it there
fn reset_practice(c: &Ctx, ctx: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let id = table_id(&req.matches[1]);
    if id < 0 {
        reply(res, json!({"error": "table id out of range"}), 400);
        return Ok(());
    }
    let Some(t) = lock(&c.hub.m).tables.get(&id).cloned() else {
        reply(res, json!({"error": "no such table"}), 404);
        return Ok(());
    };
    let cfg = lock(&t.config).clone();
    if t.kind != "practice" || cfg.is_null() {
        reply(res, json!({"error": "only practice tables reset"}), 400);
        return Ok(());
    }
    if !t.claim_replace() {
        reply(
            res,
            json!({"error": "this table is being reset already"}),
            409,
        );
        return Ok(());
    }
    t.set_stop();
    if let Some(h) = lock(&t.th).take() {
        let _ = h.join(); // its last hand is written and its database session ended before the new one starts
    }
    let r = practice_from(c, ctx, &cfg, res);
    if r.is_err() || res.status != 201 {
        t.replacing.store(false, Ordering::SeqCst); // refused: the stopped table stays, and may be reset again
        return r;
    }
    let new: Value = serde_json::from_slice(&res.body).unwrap_or(Value::Null);
    lock(&c.hub.m).tables.remove(&id);
    c.hub
        .publish(json!({"type": "table", "table": id, "status": "closed"}));
    reply(
        res,
        json!({"id": new["id"], "reset": id, "config": cfg}),
        201,
    );
    Ok(())
}

/// whether a platform session may restart: only a study or bot platform reached over HTTP or WebSocket. A desktop or
/// VNC table is a real client on someone's screen, and a connector that says it plays for real money is never
/// restarted unattended; anything this does not recognise is refused (it fails closed)
fn restartable(spec: &ConnectorSpec) -> Result<(), String> {
    let tr = &spec.raw["transport"];
    let ty = tr.get("type").filter(|v| !v.is_null());
    if ty.is_some_and(|v| !matches!(v.as_str(), Some("http" | "websocket"))) {
        return Err(format!(
            "{}: restart is for HTTP and WebSocket platforms, not a desktop or VNC table",
            spec.name
        ));
    }
    if !contains(tr, "base_url") && !contains(tr, "websocket") {
        return Err(format!(
            "{}: restart is for HTTP and WebSocket platforms",
            spec.name
        ));
    }
    if spec
        .raw
        .get("real_money")
        .is_some_and(|v| !v.is_null() && *v != Value::Bool(false))
    {
        return Err(format!(
            "{}: a real-money connector is not restarted",
            spec.name
        ));
    }
    Ok(())
}

/// a platform session started again with the same body: the old one stops (its hands stay in the database and its
/// folder, its session row ended) and a new session gets its own id, count and row. The connector is checked both as
/// the old session loaded it and as its file reads now, since the new session loads it again by name
fn restart_session(c: &Ctx, ctx: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let id = table_id(&req.matches[1]);
    if id < 0 {
        reply(res, json!({"error": "table id out of range"}), 400);
        return Ok(());
    }
    let Some(t) = lock(&c.hub.m).tables.get(&id).cloned() else {
        reply(res, json!({"error": "no such table"}), 404);
        return Ok(());
    };
    if t.kind == "practice" {
        reply(
            res,
            json!({"error": format!("a practice table resets: POST /v1/practice/{id}/reset")}),
            400,
        );
        return Ok(());
    }
    let cfg = lock(&t.config).clone();
    if t.kind != "session" || cfg.is_null() {
        reply(res, json!({"error": "this table cannot restart"}), 400);
        return Ok(());
    }
    let now = all_connectors(&c.o, None)
        .into_iter()
        .find(|s| s.name == t.spec.name);
    let check = match &now {
        None => Err(format!("no connector {} now", t.spec.name)),
        Some(s) => restartable(&t.spec).and_then(|_| restartable(s)),
    };
    if let Err(e) = check {
        reply(res, json!({"error": e}), 400);
        return Ok(());
    }
    if !t.claim_replace() {
        reply(
            res,
            json!({"error": "this session is being restarted already"}),
            409,
        );
        return Ok(());
    }
    t.set_stop();
    if let Some(h) = lock(&t.th).take() {
        let _ = h.join(); // its last hand is written and its database session ended before the new one starts
    }
    let r = session_from(c, ctx, &cfg, res);
    if r.is_err() || res.status != 201 {
        t.replacing.store(false, Ordering::SeqCst); // refused: the stopped session stays, and may be restarted again
        return r;
    }
    let new: Value = serde_json::from_slice(&res.body).unwrap_or(Value::Null);
    lock(&c.hub.m).tables.remove(&id);
    c.hub
        .publish(json!({"type": "table", "table": id, "status": "closed"}));
    reply(
        res,
        json!({"id": new["id"], "restart": id, "config": cfg}),
        201,
    );
    Ok(())
}

fn events(c: &Ctx, ctx: &Arc<Ctx>, req: &mut Request, res: &mut Response) -> Res {
    let number = |v: &str| {
        cpp_stol(v, i64::MIN, i64::MAX)
            .filter(|(_, used)| *used == v.len())
            .map(|x| x.0)
    };
    let from = if req.has_header("Last-Event-ID") {
        match number(&req.header("Last-Event-ID")) {
            Some(n) => n,
            None => {
                reply(
                    res,
                    json!({"error": "Last-Event-ID must be an event number"}),
                    400,
                );
                return Ok(());
            }
        }
    } else if let Some(f) = req.param("from") {
        match number(f) {
            Some(n) => n,
            None => {
                reply(res, json!({"error": "from must be an event number"}), 400);
                return Ok(());
            }
        }
    } else {
        lock(&c.hub.m).seq
    };
    // numbers restart with the server: a resume point past the newest event comes from before a restart, and
    // waiting for it would hold the stream silent; send what is buffered instead
    let from = if from > lock(&c.hub.m).seq { 0 } else { from };
    let ctx = ctx.clone();
    let mut last = from;
    let mut ended = false;
    res.status = 200;
    res.set_header("Cache-Control", "no-cache");
    res.content_type = "text/event-stream".into();
    res.stream = Some(Box::new(move || {
        if ended {
            return None;
        }
        let hub = &ctx.hub;
        let out: Vec<(i64, Value)> = {
            let g = lock(&hub.m);
            let (g, _) = hub
                .cv
                .wait_timeout_while(g, Duration::from_secs(15), |g| {
                    !hub.quit.load(Ordering::Relaxed) && g.events.back().is_none_or(|e| e.0 <= last)
                })
                .unwrap_or_else(|e| e.into_inner());
            g.events.iter().filter(|e| e.0 > last).cloned().collect()
        };
        if hub.quit.load(Ordering::Relaxed) {
            ended = true;
            return None;
        }
        let mut chunk = String::new();
        if out.is_empty() {
            chunk = ": keep-alive\n\n".into();
        }
        for (s, e) in out {
            chunk += &format!("id: {s}\ndata: {e}\n\n");
            last = s;
        }
        Some(chunk.into_bytes())
    }));
    Ok(())
}

fn network(c: &Ctx, token: &str, addrs: &[String], req: &Request, res: &mut Response) {
    let mut urls = vec![];
    if loopback(req) && !via_public(c, req) {
        // the access links are shown on this computer only (not through a proxy here)
        for ip in addrs {
            urls.push(format!("http://{ip}:{}/?token={token}", c.o.port));
        }
    }
    reply(res, json!({"lan": !token.is_empty(), "links": urls}), 200);
}

/// who may use the app: this computer always; other devices with --lan and the access token (a cookie set by opening
/// the link with ?token=, or an X-Kestrel-Token header). Writes must come from this app's own pages (Origin), POST
/// bodies must be JSON, and on this computer the Host must be a local name (DNS rebinding)
fn pre_routing(
    port: String,
    token: String,
    addrs: Vec<String>,
    publics: Vec<String>,
) -> http::PreRouting {
    Box::new(move |req, res| {
        let deny = |res: &mut Response, why: &str| {
            res.status = 403;
            res.set_content(
                format!(r#"{{"error":"refused: {why}"}}"#),
                "application/json",
            );
            true
        };
        let host = req.header("Host");
        let lo = loopback(req);
        let mut local_host =
            host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}");
        for ip in &addrs {
            local_host = local_host || host == format!("{ip}:{port}");
        }
        let public_host = publics.contains(&host);
        if !local_host && !public_host {
            return deny(res, "unknown host name");
        }
        if !lo || public_host {
            // a public name always needs the token, even when the proxy is on this computer
            if token.is_empty() {
                return deny(res, "this app accepts requests from this computer only");
            }
            let mut got = req.header("X-Kestrel-Token");
            if got.is_empty() {
                if let Some(t) = req.param("token") {
                    got = t.to_string();
                }
            }
            if got.is_empty() {
                let ck = req.header("Cookie");
                if let Some(k) = ck.find("kestrel_token=") {
                    let rest = &ck[k + 14..];
                    got = rest[..rest.find(';').unwrap_or(rest.len())].to_string();
                }
            }
            if !same_secret(&got, &token) {
                return deny(res, "this device needs the access link (with its token)");
            }
            if req.has_param("token") {
                // remember the device, and drop the token from the address bar
                let secure = if public_host { "; Secure" } else { "" };
                res.set_header(
                    "Set-Cookie",
                    &format!("kestrel_token={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000{secure}"),
                );
                res.set_redirect(&req.path, 302);
                return true;
            }
        }
        let write = req.method != "GET" && req.method != "HEAD";
        let origin = req.header("Origin");
        let scheme = if public_host { "https://" } else { "http://" };
        if write && !origin.is_empty() && origin != format!("{scheme}{host}") {
            return deny(res, "cross-site request");
        }
        if req.method == "POST" && !req.header("Content-Type").starts_with("application/json") {
            return deny(res, "JSON bodies only");
        }
        false
    })
}

/// ends the event streams first: listen() waits for every connection, and a stream only ends on quit
fn stop_serving(c: &Ctx) {
    c.hub.quit.store(true, Ordering::Relaxed);
    c.hub.cv.notify_all();
    if let Some(s) = lock(&c.stopper).as_ref() {
        s.stop();
    }
}

static SIGNALLED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: i32) {
    SIGNALLED.store(true, Ordering::Relaxed);
}

extern "C" {
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}

fn health_running(port: u16, need_version: bool) -> bool {
    match http::request(
        port,
        "GET",
        "/v1/health",
        &[],
        None,
        (Duration::from_secs(1), Duration::from_secs(5)),
        None,
    ) {
        Ok((200, b)) => !need_version || String::from_utf8_lossy(&b).contains("\"version\""),
        _ => false,
    }
}

/// is a Kestrel answering on this port
pub fn running(port: u16) -> bool {
    health_running(port, false)
}

pub fn serve(o: &ServeOptions) -> Result<i32, String> {
    let pack_problem = if Path::new(&o.pack).join("tree.tsv").exists() {
        String::new()
    } else {
        format!(
            "the heads-up data pack is not installed (looked in {})",
            o.pack
        )
    };
    // the opponents' statistics, by platform and username, kept in the sessions folder across sessions; the database:
    // every session's and practice table's hands, and the opponents (the files are still written)
    let opponents = Arc::new(OpponentBook::new(&format!("{}/opponents.json", o.out)));
    let mut db = None;
    if !o.db.is_empty() {
        match Store::open(&o.db) {
            Ok(s) => {
                let s = Arc::new(s);
                opponents.set_store(Some(s.clone()));
                db = Some(s);
            }
            Err(e) => eprintln!("kestreld: {e}; continuing with files only"),
        }
    }
    let gossip = start_gossip(o, &opponents)?;
    let ctx = Arc::new(Ctx {
        o: o.clone(),
        hub: Hub {
            m: Mutex::new(HubInner {
                next_id: first_free_id(&o.out),
                ..Default::default()
            }),
            cv: Condvar::new(),
            quit: AtomicBool::new(false),
        },
        engines: Engines::default(),
        opponents,
        db,
        pack_problem: pack_problem.clone(),
        stopper: Mutex::new(None),
        gossip: gossip.clone(),
        started: std::time::Instant::now(),
    });
    if let Some(g) = gossip.clone() {
        let (c1, g1) = (ctx.clone(), g.clone());
        std::thread::spawn(move || gossip_publisher(c1, g1));
        // everything gossip does goes into the event stream (/v1/events, the WebSocket's subscribe)
        let c2 = ctx.clone();
        g.set_event_sink(Some(Box::new(move |e| c2.hub.publish(e))));
        g.start();
    }
    let mut srv = Server::new();
    let digits = |c: char| c.is_ascii_digit();
    let name_char = |c: char| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-';
    srv.route("GET", "/v1/health", route(&ctx, health));
    srv.route("GET", "/v1/fleet", route(&ctx, fleet));
    srv.route("GET", "/v1/gossip/profiles", route(&ctx, gossip_profiles));
    srv.route("GET", "/v1/gossip/models", route(&ctx, gossip_models));
    srv.route(
        "POST",
        "/v1/gossip/models/install",
        route(&ctx, gossip_install),
    );
    srv.route(
        "GET",
        "/v1/gossip/calibration",
        route(&ctx, gossip_calibration),
    );
    srv.route("GET", "/v1/gossip/ideas", route(&ctx, gossip_ideas));
    srv.route("POST", "/v1/gossip/ideas", route(&ctx, gossip_add_idea));
    srv.route("POST", "/v1/gossip/live", route(&ctx, gossip_live));
    srv.route("GET", "/v1/db", route(&ctx, db_info));
    srv.route("GET", "/v1/db/sessions", route(&ctx, db_sessions));
    srv.route("GET", "/v1/results", route(&ctx, results));
    srv.route("GET", "/v1/spots/similar", route(&ctx, spots_similar));
    srv.route("GET", "/v1/hands", route(&ctx, hands));
    srv.route("GET", "/v1/collusion", route(&ctx, collusion));
    srv.route("GET", "/v1/opponents", route(&ctx, opponents_route));
    srv.route("POST", "/v1/ranges", route(&ctx, ranges_route));
    srv.route("POST", "/v1/admin/shutdown", route(&ctx, shutdown));
    srv.route("GET", "/v1/connectors", route(&ctx, list_connectors));
    srv.route(
        "POST",
        "/v1/connectors/reload",
        route(&ctx, list_connectors),
    );
    srv.route("POST", "/v1/connectors", route(&ctx, add_connector));
    srv.route_capture(
        "DELETE",
        "/v1/connectors/",
        name_char,
        (1, 64),
        "",
        route(&ctx, delete_connector),
    );
    srv.route("GET", "/v1/engines", route(&ctx, engines));
    srv.route("POST", "/v1/sessions", route(&ctx, start_session));
    srv.route("POST", "/v1/practice", route(&ctx, start_practice));
    srv.route_capture(
        "POST",
        "/v1/practice/",
        digits,
        (1, usize::MAX),
        "/act",
        route(&ctx, practice_act),
    );
    srv.route_capture(
        "POST",
        "/v1/practice/",
        digits,
        (1, usize::MAX),
        "/reset",
        route(&ctx, reset_practice),
    );
    srv.route("POST", "/v1/icm", route(&ctx, icm_route));
    srv.route("POST", "/v1/decide", route(&ctx, decide));
    srv.route("GET", "/v1/sessions", route(&ctx, sessions));
    srv.route_capture(
        "GET",
        "/v1/sessions/",
        digits,
        (1, usize::MAX),
        "",
        route(&ctx, session),
    );
    srv.route_capture(
        "DELETE",
        "/v1/sessions/",
        digits,
        (1, usize::MAX),
        "",
        route(&ctx, stop_session),
    );
    srv.route_capture(
        "POST",
        "/v1/sessions/",
        digits,
        (1, usize::MAX),
        "/restart",
        route(&ctx, restart_session),
    );
    srv.route("GET", "/v1/events", route(&ctx, events));

    let p = o.port.to_string();
    let token = if o.lan {
        access_token(&o.token_file)?
    } else {
        String::new()
    };
    let addrs = if o.lan { lan_addresses() } else { vec![] };
    if !o.public_hosts.is_empty() && token.is_empty() {
        return Err(
            "--public-host needs --lan on: a public name is only served with the access token"
                .into(),
        );
    }
    srv.pre_routing(pre_routing(
        p,
        token.clone(),
        addrs.clone(),
        o.public_hosts.clone(),
    ));
    {
        let (c2, token, addrs) = (ctx.clone(), token.clone(), addrs.clone());
        srv.route(
            "GET",
            "/v1/network",
            Box::new(move |req, res| network(&c2, &token, &addrs, req, res)),
        );
    }
    if !o.assets.is_empty() {
        srv.mount("/assets", &o.assets);
    }
    if !o.web.is_empty() {
        srv.mount("/", &o.web);
    }

    // SAFETY: the handler only stores to an atomic
    unsafe {
        signal(2, on_signal);
        signal(15, on_signal);
    }
    let url = format!("http://127.0.0.1:{}/", o.port);
    // one Kestrel per port: if it is already running, open it instead
    if health_running(o.port, true) {
        println!("kestreld is already running: {url}");
        if o.open_browser {
            open_url(&url);
        }
        return Ok(0);
    }
    let l = srv
        .bind(if o.lan { "0.0.0.0" } else { "127.0.0.1" }, o.port)
        .map_err(|_| format!("port {} is in use by another program", o.port))?;
    let srv = Arc::new(srv);
    *lock(&ctx.stopper) = Some(srv.stopper());
    {
        let c2 = ctx.clone();
        std::thread::spawn(move || loop {
            if SIGNALLED.load(Ordering::Relaxed) {
                stop_serving(&c2);
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        });
    }
    let mut out: Box<dyn Write> = if o.quiet {
        Box::new(std::io::stderr())
    } else {
        Box::new(std::io::stdout())
    };
    let _ = writeln!(out, "kestreld {VERSION}: {url}  (Ctrl-C to stop)");
    let quit = Arc::new(AtomicBool::new(false));
    if o.ws_port != 0 {
        start_websocket(o.port, o.ws_port, quit.clone());
        let _ = writeln!(out, "  WebSocket ws://127.0.0.1:{}/", o.ws_port);
    }
    if !pack_problem.is_empty() {
        let _ = writeln!(
            out,
            "  note: {pack_problem}; heads-up tables are unavailable"
        );
    }
    if o.lan {
        let _ = writeln!(
            out,
            "  on your network (open once per device; the link carries the access token):"
        );
        for ip in &addrs {
            let _ = writeln!(out, "    http://{ip}:{}/?token={token}", o.port);
        }
    }
    let _ = out.flush();
    if o.open_browser {
        open_url(&url);
    }
    let ok = srv.clone().listen(l);
    ctx.opponents.flush();
    ctx.hub.quit.store(true, Ordering::Relaxed);
    quit.store(true, Ordering::Relaxed);
    ctx.hub.cv.notify_all();
    let ts: Vec<Arc<TableRun>> = lock(&ctx.hub.m).tables.values().cloned().collect();
    for t in &ts {
        t.set_stop();
    }
    println!("kestreld: finishing the hands in play");
    for t in ts {
        if let Some(h) = lock(&t.th).take() {
            let _ = h.join();
        }
    }
    Ok(if ok { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_practice_table_counts_and_shows_every_hand_its_database_lost() {
        use super::super::store::{Store, WriteErrors};
        use super::{lock, store_practice_hand, table_json, ConnectorSpec, TableRun};
        use serde_json::json;
        use std::sync::Arc;
        let dir = std::env::temp_dir().join(format!("kserver-dberr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let st = Arc::new(Store::open(dir.join("t.db").to_str().unwrap()).unwrap());
        let sid = st
            .begin_session("practice", "practice", "m", "none", dir.to_str().unwrap())
            .unwrap();
        let t = TableRun::new(
            7,
            "practice",
            ConnectorSpec::default(),
            "m",
            "none",
            10,
            2,
            false,
            false,
        );
        let (db, mut errs) = (Some(st.clone()), WriteErrors::default());
        assert!(!store_practice_hand(
            &t,
            &db,
            sid,
            &json!({"hand": 1}),
            &mut errs
        ));
        assert_eq!(table_json(&t, &lock(&t.st))["db_errors"], 0);
        st.fail_next_hands(100);
        assert!(store_practice_hand(
            &t,
            &db,
            sid,
            &json!({"hand": 2}),
            &mut errs
        ));
        assert!(store_practice_hand(
            &t,
            &db,
            sid,
            &json!({"hand": 3}),
            &mut errs
        ));
        st.fail_next_hands(0);
        assert!(!store_practice_hand(
            &t,
            &db,
            sid,
            &json!({"hand": 4}),
            &mut errs
        ));
        assert_eq!(table_json(&t, &lock(&t.st))["db_errors"], 2);
        // no session row: the hand is lost all the same, and counted
        assert!(store_practice_hand(
            &t,
            &db,
            0,
            &json!({"hand": 5}),
            &mut errs
        ));
        assert_eq!(errs.count, 3);
        assert!(!store_practice_hand(
            &t,
            &None,
            0,
            &json!({"hand": 6}),
            &mut errs
        ));
    }

    /// restart is for HTTP and WebSocket study platforms only: the shipped desktop and VNC connectors, a declared
    /// real-money one and an unknown transport type are refused
    #[test]
    fn only_http_and_websocket_platforms_restart() {
        use super::super::connector::load_connector;
        use super::{restartable, ConnectorSpec};
        use serde_json::json;
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../connectors");
        for f in [
            "slumbot",
            "testplatform",
            "testplatform-ws",
            "testplatform-mtt-ws",
            "pokerpi",
        ] {
            let c = load_connector(&format!("{dir}/{f}.yaml")).unwrap();
            assert!(restartable(&c).is_ok(), "{f} restarts");
        }
        let mut desktop = 0;
        for e in std::fs::read_dir(format!("{dir}/acr-desktop")).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_some_and(|x| x == "yaml") {
                // a desktop file has no codec, so it is read as written rather than loaded as a session connector
                let raw =
                    super::super::yaml::from_yaml(&std::fs::read_to_string(&p).unwrap()).unwrap();
                let c = ConnectorSpec {
                    raw,
                    ..Default::default()
                };
                assert!(restartable(&c).is_err(), "{} is refused", p.display());
                desktop += 1;
            }
        }
        assert!(desktop > 0, "the desktop connectors were read");
        let spec = |raw| ConnectorSpec {
            name: "x".into(),
            raw,
            ..Default::default()
        };
        let http = json!({"base_url": "http://127.0.0.1:1/"});
        assert!(restartable(&spec(json!({"transport": http}))).is_ok());
        for raw in [
            json!({"transport": http, "real_money": true}),
            json!({"transport": http, "real_money": "yes"}),
            json!({"transport": {"type": "vnc", "host": "h", "base_url": "http://h/"}}),
            json!({"transport": {"type": "desktop"}}),
            json!({"transport": {"type": "tcp", "base_url": "http://h/"}}),
            json!({"transport": {"tcp": "h:1"}}),
        ] {
            assert!(restartable(&spec(raw.clone())).is_err(), "{raw} is refused");
        }
    }

    #[test]
    fn table_ids_continue_after_the_session_folders() {
        let root = std::env::temp_dir().join(format!("kestrel-ids-{}", std::process::id()));
        let out = root.to_string_lossy().into_owned();
        assert_eq!(super::first_free_id(&out), 1, "no folder yet");
        for d in ["1-practice", "12-slumbot", "3-practice", "notes", "x-y"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let got = super::first_free_id(&out);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(got, 13);
    }

    #[test]
    fn extra_heads_up_packs_need_the_default_abstraction() {
        let root = std::env::temp_dir().join(format!("kestrel-packs-{}", std::process::id()));
        let write = |d: &std::path::Path, river: &[u8]| {
            std::fs::create_dir_all(d).unwrap();
            for (f, b) in [
                ("tree.tsv", &b"id"[..]),
                ("meta.txt", b"200"),
                ("river_cuts.f32", river),
                ("flop_buckets.u8", b"ab"),
                ("turn_buckets.u8", b"cd"),
            ] {
                std::fs::write(d.join(f), b).unwrap();
            }
        };
        write(&root.join("pack"), b"r1");
        write(&root.join("packs/run2"), b"r1");
        write(&root.join("packs/other"), b"r9");
        let got: Vec<(String, bool)> = super::hu_packs(&root.join("pack").to_string_lossy())
            .into_iter()
            .map(|p| (p.0, p.2))
            .collect();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(
            got,
            vec![
                ("hu-blueprint".to_string(), true),
                ("hu-blueprint-other".to_string(), false),
                ("hu-blueprint-run2".to_string(), true)
            ]
        );
    }
    /// the default alias plays a 20bb pack at 40bb or less and the 200bb pack above; a named pack always plays itself
    #[test]
    fn a_short_stack_picks_the_short_pack() {
        let root = std::env::temp_dir().join(format!("kestrel-short-{}", std::process::id()));
        let write = |d: &std::path::Path, stack: i64| {
            std::fs::create_dir_all(d).unwrap();
            let tree = format!(
                "id\tkind\tplayer\tstreet\tc0\tc1\toffset\tlabels\tchildren\n\
                 0\t0\t0\t0\t50\t100\t0\tfold,allin\t1,2\n1\t1\t0\t0\t50\t100\t0\t\t\n\
                 2\t0\t1\t0\t{stack}\t100\t2\tfold,call\t3,4\n"
            );
            for (f, b) in [
                ("tree.tsv", tree.as_bytes()),
                ("meta.txt", b"200"),
                ("river_cuts.f32", b"r1"),
                ("flop_buckets.u8", b"ab"),
                ("turn_buckets.u8", b"cd"),
            ] {
                std::fs::write(d.join(f), b).unwrap();
            }
        };
        write(&root.join("pack"), 20000);
        write(&root.join("packs/hu20"), 2000);
        write(&root.join("packs/run2"), 20000);
        let pack = root.join("pack").to_string_lossy().into_owned();
        let pick =
            |model: &str, eff: i64, short: i64| super::hu_model_for(&pack, short, model, eff);
        let got = [
            pick("hu-blueprint", 20000, 40),
            pick("hu-blueprint", 4100, 40),
            pick("hu-blueprint", 4000, 40),
            pick("hu-blueprint", 1500, 40),
            pick("hu-blueprint", 1500, 0),
            pick("hu-blueprint-run2", 1500, 40),
            pick("hu-blueprint", 1500, 10), // the 20bb pack is deeper than a 10bb switch
        ];
        let depth = super::pack_depth(&root.join("packs/hu20"));
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(
            got,
            [
                "hu-blueprint",
                "hu-blueprint",
                "hu-blueprint-hu20",
                "hu-blueprint-hu20",
                "hu-blueprint",
                "hu-blueprint-run2",
                "hu-blueprint"
            ]
        );
        assert_eq!(depth, Some(2000));
    }
    /// a session on the default pack is stored under the pack it is, and a changed pack gets a new name
    #[test]
    fn the_default_pack_is_stored_under_its_own_name() {
        let d = std::env::temp_dir().join(format!("kestrel-label-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let pack = d.to_string_lossy().into_owned();
        assert_eq!(super::pack_label("hu-blueprint", &pack), None); // no strategy file
        std::fs::write(d.join("avg.u8"), b"abc").unwrap();
        // the SHA-256 of "abc"
        assert_eq!(
            super::pack_label("hu-blueprint", &pack).as_deref(),
            Some("hu-blueprint-ba7816bf8f01")
        );
        assert_eq!(super::pack_label("hu-blueprint-run2", &pack), None);
        assert_eq!(super::pack_label("nm51", &pack), None);
        std::fs::write(d.join("avg.u8"), b"abcd").unwrap();
        let again = super::pack_label("hu-blueprint", &pack);
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(again.as_deref(), Some("hu-blueprint-88d4266fd4e6"));
    }
    /// the "On your network" links: IPv4 only, never loopback or link-local, and on a CI runner (which has a network,
    /// on Linux, macOS and Windows alike) at least one
    #[test]
    fn lan_addresses_on_every_system() {
        let a = super::lan_addresses();
        for ip in &a {
            let v4: std::net::Ipv4Addr = ip.parse().expect("an IPv4 address");
            assert!(!v4.is_loopback() && !v4.is_link_local(), "{ip}");
        }
        if std::env::var_os("CI").is_some() {
            assert!(!a.is_empty(), "no network address found on this runner");
        }
    }

    #[test]
    fn score_slot_not_clobbered_by_state() {
        let mut s = super::TableState {
            scorer: Some(super::PaperTrade::new()),
            state: serde_json::json!({"type": "decision", "sentinel": 1}),
            ..Default::default()
        };
        // decision: scorer updates, no observe_score emitted, score stays null, state untouched
        let out = super::update_score(
            &mut s,
            &serde_json::json!({"type": "decision", "observe": true, "hand": 1, "chose": "call",
                                "to": 0.0, "value_bb": 1.0, "name": "H", "log": []}),
        );
        assert!(out.is_none());
        assert!(s.score.is_null());
        // hand close: an observe_score event is produced, s.score filled, and s.state is NOT clobbered
        let out = super::update_score(
            &mut s,
            &serde_json::json!({"type": "hand", "hand": 1, "result_bb": 2.0,
                                "table": {"me": "H", "actions": [["H", 0, "call"]]}}),
        )
        .expect("observe_score on hand close");
        assert_eq!(out["type"], "observe_score");
        assert_eq!(s.score["decisions"], 1);
        assert_eq!(s.score["hands"], 1);
        assert_eq!(
            s.state["sentinel"], 1,
            "the score must go to its own slot, not clobber state"
        );
    }

    #[test]
    fn sessions_observe_field() {
        assert!(super::session_observe(
            &serde_json::json!({"observe": true})
        ));
        assert!(
            !super::session_observe(&serde_json::json!({})),
            "absent must be false (no silent dry run)"
        );
        assert!(!super::session_observe(
            &serde_json::json!({"observe": false})
        ));
    }
}
