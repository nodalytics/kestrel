//! Sessions (`session.cpp`): Kestrel playing a platform through a connector. Heads-up connectors (codec acpc) are
//! played by the heads-up engine; 2-9 handed tables (codec structured) by a 9-max network, polled over HTTP or fed by
//! a WebSocket's events. Every hand goes to hands.jsonl in the session's folder (and the database when there is one),
//! the session's result to summary.json.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use super::advisory::{self, waiting_reason, ModelInputs, Stall};
use super::codec_acpc::{self, Game};
use super::connector::{
    make_transport, patient, render, CallError, ConnectorSpec, Transport, Vars,
};
use super::gossip::{Gossip, InPlayKey, INPLAY_TOPIC};
use super::json_util::{
    contains, dump_indent1, get_f64, get_int, get_str, id_of, json_eq, pairs, pointer_tokens, ptr,
    set_key, value_bool, value_f64, value_i64, value_int, value_str,
};
use super::opponents::{OpponentBook, SeenAction};
use super::profile::opponent_tilt;
use super::store::{Spot, Store, WriteErrors};
use super::yaml::stod;
use crate::core::headsup::{HUBlueprint, HUOption};
use crate::core::luck::{luck_estimate, luck_hand, LuckHand};
use crate::core::net::Net;
use crate::core::ninemax_search::SearchConfig;
use crate::core::ninemax_spot::{
    concede_action, ninemax_decide, NMAction, NMOption, NMPlayer, NMSpot, ResolveDelta,
};
use crate::core::play_rules::{open_bet_rate, postflop_aggression, shove_rate};
use crate::core::random::{discrete, Mt64};

pub struct SessionPlan<'a> {
    pub hands: i32,
    pub out_dir: String,
    /// heads-up: platform errors in a row (a played hand resets it); 9-max: in all
    pub max_errors: i32,
    /// a platform unreachable this long in a row ends the session (connector.rs: patient)
    pub outage_limit_s: f64,
    pub seed: u64,
    pub model: String,
    pub solver: String,
    /// structured connectors: tournaments to play (the hands cap still applies)
    pub tournaments: i32,
    /// where the opponents' statistics are kept (none: not tracked)
    pub opponents: Option<&'a OpponentBook>,
    /// the database every hand is also written to (none: the files only)
    pub store: Option<Arc<Store>>,
    /// structured connectors: search at decision time (0: the network alone)
    pub search_samples: i32,
    pub search_robust: bool,
    pub search_exploit: bool,
    /// the simple co-seat collusion model (the alternative to routing pins to the search): a hand
    /// strictly behind a pinned co-seat's commits no more chips (check if free, fold otherwise)
    pub collude_concede: bool,
    /// observe-only / paper-trading: advise moves and log them to observe.jsonl, never execute them
    /// (the desktop transport performs no mutating op; structured/live-table connectors only).
    pub observe: bool,
    /// the fleet to share in-play hands with (none: no in-play sharing)
    pub gossip: Option<Arc<Gossip>>,
    /// the name the database stores the session under (empty: the model's); hu-blueprint resolves to its pack
    pub label: String,
}

impl Default for SessionPlan<'_> {
    fn default() -> Self {
        SessionPlan {
            hands: 100,
            out_dir: String::new(),
            max_errors: 20,
            outage_limit_s: 6.0 * 3600.0,
            seed: 1,
            model: "hu-blueprint".into(),
            solver: "none".into(),
            tournaments: 1,
            opponents: None,
            store: None,
            search_samples: 0,
            search_robust: false,
            search_exploit: false,
            collude_concede: false,
            observe: false,
            gossip: None,
            label: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SessionSummary {
    pub connector: String,
    pub hands: i32,
    pub errors: i32,
    pub off_tree: i32,
    pub fallbacks: i32,
    pub outages: i32,
    /// database writes that failed after their retries (hands missing from the database, not from the files)
    pub db_errors: u64,
    pub bb100: f64,
    pub ci_lo: f64,
    pub ci_hi: f64,
    pub stopped: String,
    /// structured connectors: each tournament's place and prize
    pub tournaments: Value,
    /// the luck-adjusted estimate, when the platform shows the opponent's cards
    pub luck: Value,
}

impl SessionSummary {
    pub fn to_json(&self) -> Value {
        let mut j = json!({"connector": self.connector, "hands": self.hands, "bb100": self.bb100,
                           "ci95": [self.ci_lo, self.ci_hi], "errors": self.errors, "off_tree": self.off_tree,
                           "fallbacks": self.fallbacks, "stopped": self.stopped, "outages": self.outages,
                           "db_errors": self.db_errors});
        if !self.luck.is_null() {
            j["luck_adjusted"] = self.luck.clone();
        }
        if !self.tournaments.is_null() {
            j["tournaments"] = self.tournaments.clone();
        }
        j
    }
}

/// what a session tells its watcher as it plays (deals, decisions, hands, the platform going down and up)
pub type OnEvent = Arc<dyn Fn(Value) + Send + Sync>;

// a model as the database names it: a folder's name, so spots stored by kestreld play and the server compare
fn model_name(m: &str) -> String {
    let mut s = m.to_string();
    while s.len() > 1 && (s.ends_with('/') || s.ends_with('\\')) {
        s.pop();
    }
    match s.rfind(['/', '\\']) {
        Some(k) => s[k + 1..].to_string(),
        None => s,
    }
}

// the session's rows in the database, when there is one. A failed write never stops play (the files are still
// written), but each is counted and reported, so a session cannot lose hands from its record without a trace
struct DbLog {
    st: Option<Arc<Store>>,
    id: i64,
    errors: WriteErrors,
}

impl DbLog {
    fn new(plan: &SessionPlan, connector: &str) -> DbLog {
        let mut d = DbLog {
            st: plan.store.clone(),
            id: 0,
            errors: WriteErrors::default(),
        };
        let (model, solver, out) = (
            if plan.label.is_empty() {
                model_name(&plan.model)
            } else {
                plan.label.clone()
            },
            plan.solver.clone(),
            plan.out_dir.clone(),
        );
        if let Some(id) = d.guard(|s| s.begin_session("session", connector, &model, &solver, &out))
        {
            d.id = id;
        }
        d
    }
    fn guard<T>(&mut self, f: impl FnOnce(&Store) -> Result<T, String>) -> Option<T> {
        let st = self.st.clone()?;
        match f(&st) {
            Ok(v) => Some(v),
            Err(e) => {
                self.errors.note(
                    "kestrel",
                    &format!("{e} (the session's files are still written)"),
                );
                None
            }
        }
    }
    /// the hand's row id (0: not stored)
    fn hand(&mut self, h: &Value) -> i64 {
        let id = self.id;
        if id == 0 {
            // with a database but no session row (its insert failed), the hand is lost all the same
            if self.st.is_some() {
                self.errors
                    .note("kestrel", "database: no session row, hand not stored");
            }
            return 0;
        }
        self.guard(|s| s.add_hand(id, h)).unwrap_or(0)
    }
    fn spots(&mut self, hand: i64, model: &str, sp: &[Spot]) {
        if hand != 0 && !sp.is_empty() {
            self.guard(|s| s.add_spots(hand, model, sp));
        }
    }
    fn end(&mut self, summary: &Value) {
        let id = self.id;
        if id != 0 {
            self.guard(|s| s.end_session(id, summary));
        }
    }
}

/// a response's field, as the connector's `fields` say where it is: a JSON pointer, or {at, map, scale, equals}, or a
/// fixed {value}, or a list of objects read as {items} or an object read as {entries}
pub fn at(r: &Value, fields: &Value, key: &str) -> Result<Value, String> {
    let Some(f) = fields.as_object().and_then(|o| o.get(key)) else {
        return Ok(Value::Null);
    };
    if f.is_object() && contains(f, "value") {
        return render(&f["value"], &Vars::new());
    }
    if f.is_object() && contains(f, "entries") {
        // an object read as items: "$key", "$value", or pointers into the value
        let p = value_str(f, "at", "")?;
        let Some(obj) = ptr(r, &p)?.and_then(Value::as_object) else {
            return Ok(Value::Null);
        };
        let numeric = |k: &str| !k.is_empty() && k.bytes().all(|c| c.is_ascii_digit());
        let mut keys: Vec<&String> = obj.keys().collect();
        keys.sort_by(|a, b| {
            let (na, nb) = (numeric(a), numeric(b));
            if na != nb {
                return nb.cmp(&na); // numbers first, compared as numbers of any length
            }
            if na && a.len() != b.len() {
                return a.len().cmp(&b.len());
            }
            a.cmp(b)
        });
        let mut out = vec![];
        for k in keys {
            let v = &obj[k];
            let mut o = Map::new();
            for (name, how) in pairs(&f["entries"]) {
                let h = get_str(how)?;
                let x = if h == "$key" {
                    json!(k)
                } else if h == "$value" {
                    v.clone()
                } else if v.is_object() {
                    ptr(v, &h)?.cloned().unwrap_or(Value::Null)
                } else {
                    Value::Null
                };
                o.insert(name, x);
            }
            out.push(Value::Object(o));
        }
        return Ok(Value::Array(out));
    }
    if f.is_object() && contains(f, "items") {
        let p = value_str(f, "at", "")?;
        pointer_tokens(&p)?;
        let Some(list) = ptr(r, &p)?.and_then(Value::as_array) else {
            return Ok(Value::Null);
        };
        let mut out = vec![];
        for item in list {
            let mut o = Map::new();
            for (k, _) in pairs(&f["items"]) {
                o.insert(k.clone(), at(item, &f["items"], &k)?);
            }
            out.push(Value::Object(o));
        }
        return Ok(Value::Array(out));
    }
    if !f.is_string() && !f.is_object() {
        return Err(format!(
            "field {key}: a JSON pointer or {{at: ...}}, not {f}"
        ));
    }
    let p = match f.as_str() {
        Some(s) => s.to_string(),
        None => value_str(f, "at", "")?,
    };
    let Some(found) = ptr(r, &p)? else {
        return Ok(Value::Null);
    };
    let mut v = found.clone();
    if f.is_object() {
        if let Some(m) = f.get("map") {
            let k = v.as_str().map_or_else(|| v.to_string(), String::from);
            if let Some(x) = m.as_object().and_then(|o| o.get(&k)) {
                v = x.clone();
            }
        }
        if let Some(s) = f.get("scale") {
            if v.is_number() {
                v = json!(get_f64(&v)? * get_f64(s)?);
            }
        }
        if let Some(e) = f.get("equals") {
            v = Value::Bool(json_eq(&v, e));
        }
    }
    Ok(v)
}

/// cards as a list ["As", "Kc"], or a string "AsKc" / "As Kc" / "As,Kc"
pub fn cards(j: &Value) -> Result<Vec<String>, String> {
    let mut v = vec![];
    match j {
        Value::Array(a) => {
            for x in a {
                v.push(get_str(x)?);
            }
        }
        Value::String(s) => {
            // std::isspace in the C locale, and commas, dropped
            let b: Vec<u8> = s
                .bytes()
                .filter(|&c| !(b" \t\n\x0b\x0c\r".contains(&c) || c == b','))
                .collect();
            let mut k = 0;
            while k + 1 < b.len() {
                v.push(String::from_utf8_lossy(&b[k..k + 2]).into_owned());
                k += 2;
            }
        }
        _ => {}
    }
    Ok(v)
}

/// our own hole cards from the table document, when the connector names them and there are exactly two
fn inplay_hole(r: &Value, fields: &Value) -> Option<[String; 2]> {
    let Ok(h) = at(r, fields, "hole").and_then(|v| cards(&v)) else {
        return None;
    };
    (h.len() == 2).then(|| [h[0].clone(), h[1].clone()])
}

/// the mean of x and a 95% interval by 1,000 bootstrap resamples (mt19937_64 seeded 1, as the C++)
fn bootstrap(x: &[f64]) -> (f64, f64, f64) {
    if x.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let mut mean = 0.0;
    for v in x {
        mean += v;
    }
    mean /= x.len() as f64;
    let mut g = Mt64::new(1);
    let mut m = vec![0.0f64; 1000];
    for b in m.iter_mut() {
        let mut s = 0.0;
        for _ in 0..x.len() {
            s += x[g.uniform_int(x.len() as u64 - 1) as usize];
        }
        *b = s / x.len() as f64;
    }
    m.sort_by(|a, b| a.total_cmp(b));
    (mean, m[25], m[974])
}

/// an ACPC action string (k c f b<total>, streets split by /) as actions by name: the small blind acts first before the
/// flop, the big blind after it; pos 1: we are the small blind
pub fn acpc_actions(action: &str, pos: i32, me: &str, them: &str) -> Vec<SeenAction> {
    let (sb, bb) = if pos == 1 { (me, them) } else { (them, me) };
    let mut out = vec![];
    let (mut street, mut bet, mut actor) = (0, true, sb); // before the flop the big blind is a bet
    let b = action.as_bytes();
    let mut k = 0;
    while k < b.len() {
        let c = b[k];
        if c == b'/' {
            street += 1;
            bet = false;
            actor = bb;
            k += 1;
            continue;
        }
        let kind = match c {
            b'k' => "check",
            b'c' => {
                if bet {
                    "call"
                } else {
                    "check"
                }
            }
            b'f' => "fold",
            b'b' => {
                let kind = if bet { "raise" } else { "bet" };
                bet = true;
                while k + 1 < b.len() && b[k + 1].is_ascii_digit() {
                    k += 1;
                }
                kind
            }
            _ => {
                k += 1;
                continue;
            }
        };
        out.push(SeenAction {
            player: actor.to_string(),
            street,
            kind: kind.to_string(),
        });
        actor = if actor == sb { bb } else { sb };
        k += 1;
    }
    out
}

/// a number, or a string that starts with one (std::stod), else dflt
pub fn num(v: &Value, dflt: f64) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(dflt),
        Value::String(s) => stod(s).unwrap_or(dflt),
        _ => dflt,
    }
}

pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().unwrap_or(0.0) != 0.0,
        Value::String(s) => !s.is_empty(),
        _ => false,
    }
}

fn get<'a>(j: &'a Value, k: &str) -> &'a Value {
    j.get(k).unwrap_or(&Value::Null)
}

/// true for the `{simulated:true,…}` marker the desktop transport returns in observe mode instead
/// of performing a mutating op — the driver uses it to skip the execute-result handling.
fn is_simulated(result: &Value) -> bool {
    result
        .get("simulated")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn append(path: &str, line: &Value) {
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{line}");
    }
}

/// the hand log's path, the file made now (as the C++ opens it at the start): an empty session still has one
fn open_log(dir: &str) -> String {
    let path = format!("{dir}/hands.jsonl");
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path);
    path
}

fn err(e: CallError) -> String {
    e.to_string()
}

/// the transport, waited on through outages: each outage counted and told to the watcher
fn patient_transport(
    spec: &ConnectorSpec,
    plan: &SessionPlan,
    stop: Option<Arc<AtomicBool>>,
    on_event: Option<OnEvent>,
    outages: Arc<AtomicI32>,
) -> Result<Box<dyn Transport>, String> {
    let on_change = move |c: &Value| {
        if c["state"] == "down" {
            outages.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(f) = &on_event {
            let mut e = c.clone();
            e["type"] = json!("transport");
            f(e);
        }
    };
    Ok(patient(
        make_transport(spec, plan.observe)?,
        stop,
        plan.outage_limit_s,
        Some(Box::new(on_change)),
        15.0,
        300.0,
    ))
}

fn stopped(stop: &Option<Arc<AtomicBool>>) -> bool {
    stop.as_ref().is_some_and(|s| s.load(Ordering::Relaxed))
}

/// a heads-up platform (codec acpc), played by the heads-up engine
pub fn run_session(
    spec: &ConnectorSpec,
    plan: &SessionPlan,
    engine: &std::sync::Mutex<HUBlueprint>,
    mut on_hand: Option<&mut dyn FnMut(&Value)>,
    stop: Option<Arc<AtomicBool>>,
    on_event: Option<OnEvent>,
) -> Result<SessionSummary, String> {
    let emit = |e: Value| {
        if let Some(f) = &on_event {
            f(e);
        }
    };
    if spec.codec != "acpc" {
        return Err(format!(
            "{}: codec {} is not built yet",
            spec.name, spec.codec
        ));
    }
    if spec.players != 2 {
        return Err(format!("{}: the acpc codec is heads-up", spec.name));
    }
    if plan.observe {
        // observe (paper-trading) is for live-table connectors (structured codec), where someone
        // else advances the hand. An acpc session only advances when WE act, so with execution
        // suppressed there is nothing to observe. Fail fast rather than stall.
        return Err(format!(
            "{}: observe mode runs on live-table (structured) connectors, not acpc",
            spec.name
        ));
    }
    let mut sum = SessionSummary::default(); // before the transport: it counts the outages
    let outages = Arc::new(AtomicI32::new(0));
    let mut tr = patient_transport(spec, plan, stop.clone(), on_event.clone(), outages.clone())?;
    let routes = &spec.raw["routes"];
    let flow = &spec.raw["flow"];
    let start = &routes[get_str(&flow["start"])?.as_str()];
    let act = &routes[get_str(&flow["act"])?.as_str()];
    let fields_of = |route: &Value| -> Result<Value, String> {
        let mut f = spec.raw["fields"].clone();
        if let Some(rf) = route.get("response").and_then(|r| r.get("fields")) {
            for (k, v) in pairs(rf) {
                set_key(&mut f, &k, v.clone())?;
            }
        }
        Ok(f)
    };
    let (start_fields, act_fields) = (fields_of(start)?, fields_of(act)?);
    let mut fields = start_fields.clone();
    let mut token_ptr = String::new();
    if let Some(t) = spec.raw.get("session").and_then(|s| s.get("token_field")) {
        token_ptr = get_str(t)?;
    }
    let game = Game {
        big: spec.big,
        stack: spec.stack,
    };

    std::fs::create_dir_all(&plan.out_dir).map_err(|e| format!("{}: {e}", plan.out_dir))?;
    let log_path = open_log(&plan.out_dir);
    let mut db = DbLog::new(plan, &spec.name);
    let mut rng = Mt64::new(plan.seed);
    sum.connector = spec.name.clone();
    let mut results: Vec<f64> = vec![];
    let mut luck: Vec<LuckHand> = vec![];
    let mut vars = Vars::new();

    let keep_token = |r: &Value, vars: &mut Vars| -> Result<(), String> {
        if !token_ptr.is_empty() {
            if let Some(Value::String(s)) = ptr(r, &token_ptr)? {
                vars.insert("token".into(), s.clone());
            }
        }
        Ok(())
    };
    let platform_error = |r: &Value, fields: &Value| -> Result<String, String> {
        let e = at(r, fields, "error")?;
        Ok(match e {
            Value::Null => String::new(),
            Value::String(s) => s,
            x => x.to_string(),
        })
    };

    if let Some(login) = flow.get("login") {
        let r = tr
            .call(&routes[get_str(login)?.as_str()], &vars)
            .map_err(err)?;
        let e = platform_error(&r, &fields)?;
        if !e.is_empty() {
            return Err(format!("{}: login refused: {e}", spec.name));
        }
        keep_token(&r, &mut vars)?;
    }
    let mut in_a_row = 0; // platform errors since the last played hand
    for h in 0..plan.hands {
        if stopped(&stop) {
            sum.stopped = "stopped".into();
            break;
        }
        let mut r = tr.call(start, &vars).map_err(err)?;
        fields = start_fields.clone();
        keep_token(&r, &mut vars)?;
        emit(
            json!({"type": "deal", "hand": h + 1, "pos": at(&r, &fields, "my_seat")?,
                    "hole": at(&r, &fields, "hole")?}),
        );
        let mut guard = 0;
        let mut failed = false;
        while at(&r, &fields, "result")?.is_null() {
            let got = std::time::Instant::now(); // the platform's message is in: think_ms runs to our answer
            let e = platform_error(&r, &fields)?;
            guard += 1;
            if !e.is_empty() || guard > 60 {
                sum.errors += 1;
                failed = true;
                break;
            }
            let action = get_str(&at(&r, &fields, "action")?)?;
            let pos = get_int(&at(&r, &fields, "my_seat")?)?;
            let hole = cards(&at(&r, &fields, "hole")?)?;
            let board = cards(&at(&r, &fields, "board")?)?;
            let Some(spot) = codec_acpc::spot(&action, pos, &hole, &board, &game)? else {
                sum.errors += 1;
                failed = true;
                break;
            };
            let ans = engine
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .decide(&spot, false, 0); // shared: one decision at a time
            let mut pick = HUOption {
                kind: b'k',
                to: 0,
                prob: 1.0,
                label: "fallback".into(),
            };
            let mut picked = None;
            if !ans.on_tree {
                sum.off_tree += 1;
            } else {
                let w: Vec<f64> = ans.options.iter().map(|o| o.prob).collect();
                let i = discrete(&w, &mut rng);
                pick = ans.options[i].clone();
                picked = Some(i);
            }
            // the played option is marked here: "chose" is the wire action, whose raise size may be clamped
            let opts: Vec<Value> = ans
                .options
                .iter()
                .enumerate()
                .map(|(i, o)| {
                    let kind = match o.kind {
                        b'f' => "fold",
                        b'k' if spot.facing => "call",
                        b'k' => "check",
                        _ => "raise",
                    };
                    let mut j = json!({"kind": kind, "to": o.to, "prob": o.prob, "label": o.label});
                    if picked == Some(i) {
                        j["chosen"] = json!(true);
                    }
                    j
                })
                .collect();
            let chose = codec_acpc::encode(&pick, &spot);
            vars.insert("action".into(), chose.clone());
            emit(
                json!({"type": "decision", "hand": h + 1, "action": action, "pos": pos,
                        "hole": at(&r, &fields, "hole")?, "board": at(&r, &fields, "board")?, "pot": spot.pot,
                        "my_bet": spot.my_bet, "their_bet": spot.their_bet, "my_stack": spot.my_stack,
                        "their_stack": spot.their_stack, "facing": spot.facing, "options": opts,
                        "on_tree": ans.on_tree, "resolved": ans.resolved, "floored": ans.floored,
                        "chose": chose, "big": spec.big, "model": plan.model, "solver": plan.solver,
                        "think_ms": got.elapsed().as_secs_f64() * 1000.0}),
            );
            r = tr.call(act, &vars).map_err(err)?;
            fields = act_fields.clone();
            keep_token(&r, &mut vars)?;
            if !platform_error(&r, &fields)?.is_empty() {
                sum.fallbacks += 1;
                vars.insert("action".into(), if spot.facing { "c" } else { "k" }.into());
                r = tr.call(act, &vars).map_err(err)?;
                fields = act_fields.clone();
                keep_token(&r, &mut vars)?;
            }
        }
        if failed {
            in_a_row += 1;
            if in_a_row >= plan.max_errors {
                sum.stopped = "too many platform errors in a row".into();
                break;
            }
            continue;
        }
        let won = get_f64(&at(&r, &fields, "result")?)? / spec.big as f64;
        results.push(won);
        in_a_row = 0;
        let mut line = json!({"connector": spec.name, "model": plan.model, "solver": plan.solver,
                              "pos": at(&r, &fields, "my_seat")?, "hole": at(&r, &fields, "hole")?,
                              "board": at(&r, &fields, "board")?, "action": at(&r, &fields, "action")?,
                              "result_bb": won});
        if contains(&fields, "their_hole") {
            line["their_hole"] = at(&r, &fields, "their_hole")?;
        }
        if let Some(book) = plan.opponents {
            // a heads-up platform's opponent: the username its responses give, else the platform
            let who = at(&r, &fields, "opponent")?;
            let them = if who.is_null() {
                spec.name.clone()
            } else {
                id_of(&who)
            };
            let me = "kestrel";
            let mut shown = BTreeMap::new();
            if let Some(th) = line.get("their_hole").filter(|t| !t.is_null()) {
                shown.insert(them.clone(), cards(th)?);
            }
            let pos = if line["pos"].is_number() {
                get_int(&line["pos"])?
            } else {
                0
            };
            let acts = acpc_actions(&id_of(&line["action"]), pos, me, &them);
            book.record(
                &spec.name,
                &[me.to_string(), them.clone()],
                &acts,
                &shown,
                &cards(&line["board"])?,
                me,
            );
        }
        if let Ok(Some(lh)) = luck_hand(&line, spec.big, spec.stack) {
            luck.push(lh);
        }
        append(&log_path, &line);
        db.hand(&line);
        if let Some(f) = on_hand.as_deref_mut() {
            f(&line);
        }
        let mut ev = line.clone();
        ev["type"] = json!("hand");
        ev["hand"] = json!(h + 1);
        ev["db_errors"] = json!(db.errors.count);
        emit(ev);
    }
    sum.outages = outages.load(Ordering::Relaxed);
    sum.db_errors = db.errors.count;
    sum.hands = results.len() as i32;
    let (m, lo, hi) = bootstrap(&results);
    sum.bb100 = m * 100.0;
    sum.ci_lo = lo * 100.0;
    sum.ci_hi = hi * 100.0;
    if luck.len() >= 2 {
        sum.luck = luck_estimate(&luck, 1).to_json();
    }
    write_summary(&plan.out_dir, &sum.to_json());
    db.end(&sum.to_json());
    Ok(sum)
}

fn write_summary(dir: &str, j: &Value) {
    let mut text = dump_indent1(j);
    text.push(b'\n');
    let _ = std::fs::write(format!("{dir}/summary.json"), text);
}

// ---- 2 to 9 handed tables (the structured codec): poll the table state, answer when it is our turn ----

/// the state of a 2-9 handed session between events and polls
struct Nm<'a> {
    spec: &'a ConnectorSpec,
    plan: &'a SessionPlan<'a>,
    fields: Value,
    results: Vec<f64>,
    cur_hand: String,
    cur_start: f64,
    cur_bb: f64,
    cur_line: Value,
    cur_spots: Vec<Spot>,
    seen_names: Vec<String>,
    seen_board: Vec<String>,
    seen_acts: Vec<SeenAction>,
    seen_me: String,
    seen_name_of: BTreeMap<String, String>,
    db: DbLog,
    log_path: String,
    on_event: Option<OnEvent>,
    /// observe: the last reason reported for giving no advice (empty once advice is given)
    waiting: String,
}

impl Nm<'_> {
    /// observe: say why this poll gave no advice, when the reason changes, so that silence never passes for
    /// "the last advice still stands"
    fn stall(&mut self, observe: bool, why: &Stall, doc: &Value, inputs: &ModelInputs) {
        if !observe {
            return;
        }
        let reason = waiting_reason(why, doc, inputs);
        if reason != self.waiting {
            self.emit(json!({"type": "waiting", "observe": true, "reason": reason}));
            self.waiting = reason;
        }
    }

    fn emit(&self, e: Value) {
        if let Some(f) = &self.on_event {
            f(e);
        }
    }

    fn user(&self, id: &str) -> String {
        self.seen_name_of
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.to_string())
    }

    fn close_hand(
        &mut self,
        now_chips: f64,
        r: &Value,
        on_hand: &mut Option<&mut dyn FnMut(&Value)>,
    ) -> Result<(), String> {
        if self.cur_hand.is_empty() || self.cur_bb <= 0.0 {
            return Ok(());
        }
        let fields = self.fields.clone();
        let mut shown: BTreeMap<String, Vec<String>> = BTreeMap::new();
        if let Some(book) = self.plan.opponents.filter(|_| !self.seen_names.is_empty()) {
            // the finished hand's whole history, when the platform gives it (last_actions): what Kestrel saw stops at
            // its own last move, and folds after it, to a continuation bet say, would be missed
            let la = at(r, &fields, "last_actions")?;
            if la.is_array()
                && (!contains(&fields, "last_hand")
                    || id_of(&at(r, &fields, "last_hand")?) == self.cur_hand)
            {
                let mut acts = vec![];
                for a in la.as_array().into_iter().flatten() {
                    let kind = id_of(get(a, "kind"));
                    if !["fold", "check", "call", "bet", "raise", "allin"].contains(&kind.as_str())
                    {
                        continue;
                    }
                    let street = match a.get("street") {
                        Some(s) if !s.is_null() => num(s, 0.0) as i32,
                        _ => 0,
                    };
                    acts.push(SeenAction {
                        player: self.user(&id_of(get(a, "player"))),
                        street,
                        kind,
                    });
                }
                self.seen_acts = acts;
                let ls = at(r, &fields, "last_shown")?;
                for x in ls.as_array().into_iter().flatten() {
                    shown.insert(self.user(&id_of(get(x, "id"))), cards(get(x, "cards"))?);
                }
                let lb = at(r, &fields, "last_board")?;
                if !lb.is_null() {
                    self.seen_board = cards(&lb)?;
                }
            }
            book.record(
                &self.spec.name,
                &self.seen_names,
                &self.seen_acts,
                &shown,
                &self.seen_board,
                &self.seen_me,
            );
        }
        if !self.seen_names.is_empty() {
            // the whole table, for analyses of the other players (tilt, collusion)
            let acts: Vec<Value> = self
                .seen_acts
                .iter()
                .map(|a| json!([a.player, a.street, a.kind]))
                .collect();
            let mut stacks = Map::new();
            if let Some(Value::Object(st)) = self.cur_line.get("stacks_bb") {
                for (id, v) in st {
                    stacks.insert(self.user(id), v.clone());
                }
            }
            self.cur_line["table"] = json!({"players": self.seen_names, "me": self.seen_me, "bb": self.cur_bb,
                                            "stacks_bb": stacks, "actions": acts, "shown": shown});
            if let Some(o) = self.cur_line.as_object_mut() {
                o.remove("stacks_bb");
            }
        }
        self.seen_names.clear();
        self.seen_acts.clear();
        self.seen_board.clear();
        let won = (now_chips - self.cur_start) / self.cur_bb;
        self.results.push(won);
        self.cur_line["result_bb"] = json!(won);
        let b = at(r, &fields, "last_board")?;
        if !b.is_null() {
            self.cur_line["board"] = json!(cards(&b)?);
        }
        append(&self.log_path, &self.cur_line);
        let row = self.db.hand(&self.cur_line);
        let spots = std::mem::take(&mut self.cur_spots);
        self.db.spots(row, &model_name(&self.plan.model), &spots);
        if let Some(f) = on_hand.as_deref_mut() {
            f(&self.cur_line);
        }
        let mut ev = self.cur_line.clone();
        ev["type"] = json!("hand");
        ev["table9"] = json!(true);
        ev["hand"] = json!(self.results.len() as i32);
        ev["db_errors"] = json!(self.db.errors.count);
        self.emit(ev);
        Ok(())
    }
}

/// "/stacks/{seat}": fields of the event fill the braces
fn path_of(path: &str, e: &Value) -> Result<String, String> {
    let mut path = path.to_string();
    while let Some(a) = path.find('{') {
        let Some(b) = path[a..].find('}').map(|i| i + a) else {
            break;
        };
        let k = path[a + 1..b].to_string();
        let v = if contains(e, &k) {
            id_of(&e[k.as_str()])
        } else {
            String::new()
        };
        const OK: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-.";
        if v.is_empty() || v.len() > 32 || v.chars().any(|c| !OK.contains(c)) {
            return Err(format!("event field {k} is not a short identifier"));
        }
        path.replace_range(a..=b, &v);
    }
    pointer_tokens(&path)?;
    Ok(path)
}

/// the slot a path names in the table document, making objects (never arrays) along the way
fn slot<'a>(doc: &'a mut Value, p: &str) -> &'a mut Value {
    let mut cur = doc;
    if p.is_empty() {
        return cur;
    }
    for tok in p[1..].split('/') {
        let tok = tok.replace("~1", "/").replace("~0", "~");
        if !cur.is_object() {
            *cur = json!({});
        }
        cur = cur
            .as_object_mut()
            .expect("an object")
            .entry(tok)
            .or_insert(Value::Null);
    }
    cur
}

/// the parent of a pointer and its last token, as nlohmann's parent_pointer() and back()
fn split_last(p: &str) -> (String, String) {
    match p.rfind('/') {
        Some(i) => (
            p[..i].to_string(),
            p[i + 1..].replace("~1", "/").replace("~0", "~"),
        ),
        None => (String::new(), String::new()),
    }
}

/// Tag a decision event for observe (paper-trading) mode. No-op when not observing, so a
/// normal (non-observe) stream is byte-identical. `key` is the decision's join key
/// (`<hand>/<actions.len()>`), `searched` whether the advice was re-solved.
fn tag_observe_decision(
    ev: &mut Value,
    observe: bool,
    key: &str,
    searched: bool,
    delta: Option<&ResolveDelta>,
) {
    if !observe {
        return;
    }
    ev["observe"] = json!(true);
    ev["key"] = json!(key);
    ev["searched"] = json!(searched);
    if let Some(d) = delta {
        ev["resolve_policy_shift"] = json!(d.policy_shift);
        ev["resolve_top_changed"] = json!(d.top_changed);
        ev["resolve_ev_delta_bb"] = json!(d.ev_delta_bb);
    }
}

/// a 2-9 handed table (codec structured) played by a 9-max tournament network
pub fn run_ninemax_session(
    spec: &ConnectorSpec,
    plan: &SessionPlan,
    net: &Net,
    mut on_hand: Option<&mut dyn FnMut(&Value)>,
    stop: Option<Arc<AtomicBool>>,
    on_event: Option<OnEvent>,
) -> Result<SessionSummary, String> {
    if spec.codec != "structured" {
        return Err(format!(
            "{}: 9-max models play structured connectors",
            spec.name
        ));
    }
    let routes = &spec.raw["routes"];
    let flow = &spec.raw["flow"];
    let mut sum = SessionSummary::default(); // before the transport: it counts the outages
    let outages = Arc::new(AtomicI32::new(0));
    let mut tr = patient_transport(spec, plan, stop.clone(), on_event.clone(), outages.clone())?;
    let stream = tr.streaming();
    if !stream && !contains(flow, "state") {
        return Err(format!(
            "{}: flow.state (the table state route) is required",
            spec.name
        ));
    }
    if stream && !contains(&spec.raw, "events") {
        return Err(format!("{}: a WebSocket connector needs events", spec.name));
    }
    let route =
        |step: &str| -> Result<&Value, String> { Ok(&routes[get_str(&flow[step])?.as_str()]) };
    let state_route = if stream {
        route("act")?
    } else {
        route("state")?
    };
    let act_route = route("act")?;
    let fields = spec.raw["fields"].clone();
    let answer = spec.raw.get("answer").cloned().unwrap_or_else(|| json!({}));
    if !answer.is_object() {
        value_str(&answer, "amount", "to")?; // nlohmann's value() refuses a non-object
    }
    let amap = answer.get("actions").cloned().unwrap_or_else(|| json!({}));
    let send_add = value_str(&answer, "amount", "to")? == "add";
    let ascale = value_f64(&answer, "scale", 1.0)?;
    let unit = 10f64.powf(-(value_int(&answer, "decimals", 0)? as f64)); // whole chips unless the platform says otherwise
    let poll =
        Duration::from_millis(value_int(&spec.raw["transport"], "poll_ms", 250)?.max(0) as u64);
    let game = spec.raw.get("game");
    let ante_each = match game {
        Some(g) => value_str(g, "ante", "big_blind")? == "each",
        None => false,
    };
    // a multi-table tournament's field (players_left, field_stacks, average_stack) is used unless the connector says
    // game: {field_icm: off}, which plays every table as if it were the whole tournament
    let fic = match game {
        Some(g) => match g.as_object() {
            Some(o) => o.get("field_icm").cloned().unwrap_or(Value::Bool(true)),
            None => {
                value_str(g, "field_icm", "")?;
                Value::Bool(true)
            }
        },
        None => Value::Bool(true),
    };
    let field_icm_on = !(fic == Value::Bool(false) || fic == "off");
    // values carried from every response into the next requests, e.g. {turn_id: /turn_id} for ${turn_id}
    let carry = match spec.raw.get("session") {
        Some(s) if s.is_object() => s.get("vars").cloned().unwrap_or_else(|| json!({})),
        Some(s) => {
            value_str(s, "vars", "")?;
            json!({})
        }
        None => json!({}),
    };
    let status_route = match flow.get("status") {
        Some(s) => Some(&routes[get_str(s)?.as_str()]),
        None => None,
    };
    let status_fields = match status_route
        .and_then(|s| s.get("response"))
        .and_then(|r| r.get("fields"))
    {
        Some(f) => f.clone(),
        None => fields.clone(),
    };
    let mut last_status = Instant::now();
    let mut token_ptr = String::new();
    if let Some(t) = spec.raw.get("session").and_then(|s| s.get("token_field")) {
        token_ptr = get_str(t)?;
    }

    std::fs::create_dir_all(&plan.out_dir).map_err(|e| format!("{}: {e}", plan.out_dir))?;
    let mut st = Nm {
        spec,
        plan,
        fields: fields.clone(),
        results: vec![],
        cur_hand: String::new(),
        cur_start: 0.0,
        cur_bb: 0.0,
        cur_line: Value::Null,
        cur_spots: vec![],
        seen_names: vec![],
        seen_board: vec![],
        seen_acts: vec![],
        seen_me: String::new(),
        seen_name_of: BTreeMap::new(),
        db: DbLog::new(plan, &spec.name),
        log_path: open_log(&plan.out_dir),
        on_event: on_event.clone(),
        waiting: String::new(),
    };
    let mut rng = Mt64::new(plan.seed);
    sum.connector = spec.name.clone();
    sum.tournaments = json!([]);
    let mut vars = Vars::new();
    let keep_token = |r: &Value, vars: &mut Vars| -> Result<(), String> {
        if !token_ptr.is_empty() {
            if let Some(Value::String(s)) = ptr(r, &token_ptr)? {
                vars.insert("token".into(), s.clone());
            }
        }
        for (name, p) in pairs(&carry) {
            if let Some(v) = ptr(r, &get_str(p)?)?.filter(|v| !v.is_null()) {
                vars.insert(name, id_of(v));
            }
        }
        Ok(())
    };
    let platform_error = |r: &Value| -> Result<String, String> {
        let e = at(r, &fields, "error")?;
        Ok(if e.is_null() || e.as_str() == Some("") {
            String::new()
        } else {
            id_of(&e)
        })
    };
    let call =
        |step: &str, tr: &mut Box<dyn Transport>, vars: &mut Vars| -> Result<Value, String> {
            let r = tr.call(route(step)?, vars).map_err(err)?;
            keep_token(&r, vars)?;
            Ok(r)
        };
    if contains(flow, "login") {
        let e = platform_error(&call("login", &mut tr, &mut vars)?)?;
        if !e.is_empty() {
            return Err(format!("{}: login refused: {e}", spec.name));
        }
    }
    let e = platform_error(&call("start", &mut tr, &mut vars)?)?;
    if !e.is_empty() {
        return Err(format!("{}: could not join: {e}", spec.name));
    }

    let mut acted_at = String::new();
    let mut inplay_hand = String::new(); // the last (table, hand) we published in play to the fleet
    let mut inplay_announced = String::new(); // the (table, hand) whose fleet hands we already announced
                                              // hole cards in the in-play log lines are opt-in: a real-money stderr that is persisted or
                                              // shared must not spell out co-seated partners' cards by default
    let inplay_cards = std::env::var_os("KESTREL_INPLAY_CARDS").is_some_and(|v| !v.is_empty());
    let my_start = |sp: &NMSpot| {
        sp.players
            .iter()
            .find(|p| p.id == sp.me)
            .map_or(0.0, |p| p.stack)
    };
    let (mut idle, mut t_start, mut translated, mut decisions) = (0, 0usize, 0, 0);
    // streams: each event updates a table document that `fields` read, as they read a polled platform's reply
    let mut doc = json!({});
    let events = spec.raw.get("events").cloned().unwrap_or_else(|| json!({}));
    let type_ptr = value_str(&events, "type", "/type")?;
    let mut fallback_stage = 0; // after a move: 1 when a rejection should get a check, 2 a fold
    let mut nonce: u64 = rng.next_u64();
    let send_route = |name: &str,
                      tr: &mut Box<dyn Transport>,
                      vars: &mut Vars,
                      nonce: &mut u64|
     -> Result<(), String> {
        *nonce = nonce.wrapping_add(1);
        vars.insert("nonce".into(), nonce.to_string());
        let r = super::json_util::at(routes, name)?;
        // observe (paper-trading): never execute a mutating route on ANY transport — not only the
        // desktop one, which also suppresses it. This covers start/flow/fallback routes, not just
        // the main act (which is suppressed at its call site), so no move reaches an http/ws/replay
        // transport either. The route name is still resolved above, so a bad mapping still errors.
        if plan.observe {
            return Ok(());
        }
        tr.call(r, vars).map_err(err)?;
        Ok(())
    };
    let amap_word = |w: &str| -> String {
        match amap.as_object().and_then(|o| o.get(w)) {
            Some(v) => id_of(v),
            None => w.to_string(),
        }
    };
    // returns true when the event opens our turn
    let apply_event = |e: &Value,
                       doc: &mut Value,
                       tr: &mut Box<dyn Transport>,
                       vars: &mut Vars,
                       nonce: &mut u64,
                       fallback_stage: &mut i32,
                       sum: &mut SessionSummary|
     -> Result<bool, String> {
        let Some(tv) = ptr(e, &type_ptr)? else {
            return Ok(false);
        };
        let ty = id_of(tv);
        let Some(rule) = events
            .get("apply")
            .and_then(|a| a.as_object())
            .and_then(|a| a.get(&ty))
        else {
            return Ok(false);
        };
        let list = |k: &str| -> Result<Value, String> {
            Ok(match rule.as_object() {
                Some(o) => o.get(k).cloned().unwrap_or_else(|| json!([])),
                None => {
                    value_str(rule, k, "")?;
                    json!([])
                }
            })
        };
        let obj = |k: &str| -> Result<Value, String> {
            Ok(match rule.as_object() {
                Some(o) => o.get(k).cloned().unwrap_or_else(|| json!({})),
                None => json!({}),
            })
        };
        for path in super::json_util::items(&list("reset")?) {
            *slot(doc, &path_of(&get_str(path)?, e)?) = Value::Null;
        }
        for path in super::json_util::items(&list("unset")?) {
            let p = path_of(&get_str(path)?, e)?;
            if ptr(doc, &p)?.is_some() {
                let (parent, last) = split_last(&p);
                if let Some(Value::Object(o)) = ptr_mut(doc, &parent) {
                    o.remove(&last);
                }
            }
        }
        for (path, src) in pairs(&obj("copy")?) {
            let v = ptr(doc, &get_str(src)?)?.cloned().unwrap_or(Value::Null);
            *slot(doc, &path_of(&path, e)?) = v;
        }
        for (path, how) in pairs(&obj("set")?) {
            let v = at(e, &json!({"v": how}), "v")?;
            *slot(doc, &path_of(&path, e)?) = v;
        }
        for (path, how) in pairs(&obj("append")?) {
            let v = at(e, &json!({"v": how}), "v")?;
            let dst = slot(doc, &path_of(&path, e)?);
            if !dst.is_array() {
                *dst = json!([]);
            }
            let a = dst.as_array_mut().expect("an array");
            match v {
                Value::Array(xs) => a.extend(xs),
                Value::Null => {}
                x => a.push(x),
            }
        }
        for (path, spec_) in pairs(&obj("push")?) {
            let mut o = Map::new();
            for (k, _) in pairs(spec_) {
                o.insert(k.clone(), at(e, spec_, &k)?);
            }
            let dst = slot(doc, &path_of(&path, e)?);
            if !dst.is_array() {
                *dst = json!([]);
            }
            dst.as_array_mut().expect("an array").push(Value::Object(o));
        }
        for (path, how) in pairs(&obj("merge")?) {
            let v = at(e, &json!({"v": how}), "v")?;
            let dst = slot(doc, &path_of(&path, e)?);
            if !dst.is_object() {
                *dst = json!({});
            }
            if let Value::Object(src) = v {
                let d = dst.as_object_mut().expect("an object");
                for (k, x) in src {
                    d.insert(k, x);
                }
            }
        }
        for (path, idx) in pairs(&obj("index")?) {
            // a list of objects into a map
            let from = get_str(super::json_util::at(idx, "at")?)?;
            pointer_tokens(&from)?;
            let dst_path = path_of(&path, e)?;
            {
                let dst = slot(doc, &dst_path);
                if !dst.is_object() {
                    *dst = json!({});
                }
            }
            if let Some(Value::Array(xs)) = ptr(e, &from)? {
                for x in xs {
                    // the key and value pointers are read for each item, as the C++ builds them in its loop
                    let kp = get_str(super::json_util::at(idx, "key")?)?;
                    let vp = get_str(super::json_util::at(idx, "value")?)?;
                    if let (Some(k), Some(v)) = (ptr(x, &kp)?, ptr(x, &vp)?) {
                        let (k, v) = (id_of(k), v.clone());
                        if let Value::Object(d) = slot(doc, &dst_path) {
                            d.insert(k, v);
                        }
                    }
                }
            }
        }
        if let Some(s) = rule.get("send") {
            send_route(&get_str(s)?, tr, vars, nonce)?;
        }
        let flag = |k: &str| value_bool(rule, k, false);
        if flag("reject")? && *fallback_stage > 0 {
            // our move was refused: check, then fold
            sum.fallbacks += 1;
            append(
                &format!("{}/refused.jsonl", plan.out_dir),
                &json!({"event": e, "doc": doc}),
            );
            let w = if *fallback_stage == 1 {
                "check"
            } else {
                "fold"
            };
            vars.insert("action".into(), amap_word(w));
            vars.insert("amount".into(), String::new());
            send_route(&get_str(&flow["act"])?, tr, vars, nonce)?;
            *fallback_stage = if *fallback_stage == 1 { 2 } else { 0 };
        }
        if flag("accept")? {
            *fallback_stage = 0;
        }
        flag("turn")
    };
    loop {
        if stopped(&stop) {
            sum.stopped = "stopped".into();
            break;
        }
        let mut r: Value;
        let mut turn_event = true;
        if stream {
            let Some(e) = tr.next(500) else { continue };
            if let Some(t) = e.get("$transport") {
                let reason = value_str(&e, "reason", "")?;
                st.emit(json!({"type": "transport", "state": t, "reason": reason}));
                if t == "open" && contains(flow, "start") {
                    send_route(&get_str(&flow["start"])?, &mut tr, &mut vars, &mut nonce)?;
                }
                continue;
            }
            keep_token(&e, &mut vars)?;
            let etype = ptr(&e, &type_ptr)?.map(id_of).unwrap_or_default();
            let refusal = match events.get("apply").filter(|a| contains(a, &etype)) {
                Some(a) => value_bool(&a[etype.as_str()], "reject", false)?, // counted as a fallback, not an error
                None => false,
            };
            let why = if refusal {
                String::new()
            } else {
                platform_error(&e)?
            };
            if !why.is_empty() {
                st.emit(json!({"type": "platform_error", "error": why}));
                sum.errors += 1;
                if sum.errors >= plan.max_errors {
                    sum.stopped = format!("too many platform errors: {why}");
                    break;
                }
            }
            match apply_event(
                &e,
                &mut doc,
                &mut tr,
                &mut vars,
                &mut nonce,
                &mut fallback_stage,
                &mut sum,
            ) {
                Ok(t) => turn_event = t,
                Err(x) => {
                    st.emit(json!({"type": "platform_error", "error": format!("event not applied: {x}")}));
                    sum.errors += 1;
                    if sum.errors >= plan.max_errors {
                        sum.stopped = format!("too many platform errors: {x}");
                        break;
                    }
                    continue;
                }
            }
            r = doc.clone();
        } else {
            r = tr.call(state_route, &vars).map_err(err)?;
            keep_token(&r, &mut vars)?;
        }
        let got = std::time::Instant::now(); // the table's state is in: think_ms runs to our action
        let e = if stream {
            String::new()
        } else {
            platform_error(&r)?
        };
        if !e.is_empty() {
            let why = Stall::PlatformError(e.clone());
            st.stall(plan.observe, &why, &r, &ModelInputs::default());
            sum.errors += 1;
            if sum.errors >= plan.max_errors {
                sum.stopped = format!("too many platform errors: {e}");
                break;
            }
            std::thread::sleep(poll);
            continue;
        }
        let mut sp = NMSpot {
            me: id_of(&at(&r, &fields, "me")?),
            ante_each,
            ..Default::default()
        };
        if let Some(sr) = status_route {
            if !stream
                && at(&r, &fields, "hand")?.is_null()
                && last_status.elapsed() > Duration::from_secs(2)
            {
                last_status = Instant::now();
                let s = tr.call(sr, &vars).map_err(err)?;
                for k in ["finished", "place", "prize", "chips"] {
                    if contains(&status_fields, k) {
                        let v = at(&s, &status_fields, k)?;
                        set_key(&mut r, k, v)?;
                    }
                }
            }
        }
        let pick_field = |k: &str, r: &Value| -> Result<Value, String> {
            if status_route.is_some() {
                match r.as_object() {
                    Some(o) => Ok(o.get(k).cloned().unwrap_or(Value::Null)),
                    None => value_str(r, k, "").map(|_| Value::Null),
                }
            } else {
                at(r, &fields, k)
            }
        };
        let fin = pick_field("finished", &r)?;
        if truthy(&fin) {
            let c = pick_field("chips", &r)?;
            if !c.is_null() {
                st.close_hand(num(&c, 0.0), &r, &mut on_hand)?;
            }
            let t = json!({"place": num(&pick_field("place", &r)?, 0.0) as i32,
                           "prize": num(&pick_field("prize", &r)?, 0.0),
                           "hands": st.results.len() as i32 - t_start as i32});
            t_start = st.results.len();
            st.cur_hand.clear(); // a new tournament numbers its hands from 1 again
            acted_at.clear();
            if stream {
                doc = json!({});
            }
            let n = {
                let a = sum.tournaments.as_array_mut().expect("a list");
                a.push(t.clone());
                a.len()
            };
            st.emit(json!({"type": "tournament", "table9": true, "place": t["place"], "prize": t["prize"],
                           "hands": t["hands"], "tournaments": n}));
            if n as i32 >= plan.tournaments || st.results.len() as i32 >= plan.hands {
                break;
            }
            let e = platform_error(&call("start", &mut tr, &mut vars)?)?;
            if !e.is_empty() {
                sum.stopped = format!("could not join again: {e}");
                break;
            }
            continue;
        }
        let players = at(&r, &fields, "players")?;
        let hand = id_of(&at(&r, &fields, "hand")?);
        let Some(plist) = players.as_array().filter(|_| !hand.is_empty()) else {
            let why = Stall::NoHand {
                have_players: players.is_array(),
            };
            st.stall(plan.observe, &why, &r, &ModelInputs::default());
            if stream {
                continue;
            }
            idle += 1;
            if idle > 2400 {
                sum.stopped = "no table state for too long".into();
                break;
            }
            std::thread::sleep(poll);
            continue;
        };
        idle = 0;
        for p in plist {
            let stack = num(get(p, "stack"), 0.0);
            if stack > 0.0 {
                sp.players.push(NMPlayer {
                    id: id_of(get(p, "id")),
                    stack,
                    bounty: 0.0,
                }); // busted seats sit out
            }
        }
        sp.button = id_of(&at(&r, &fields, "button")?);
        // the hand tracker's blinds (read or derived) before a mapped field; 0 when neither has them
        let blind = |k: &str| -> Result<f64, String> {
            let v = get(get(&r, "tracker_blinds"), k);
            Ok(if v.is_null() {
                num(&at(&r, &fields, k)?, 0.0)
            } else {
                num(v, 0.0)
            })
        };
        sp.sb = blind("sb")?;
        sp.bb = blind("bb")?;
        sp.ante = num(&at(&r, &fields, "ante")?, 0.0);
        // what the model is given, so a read that became 0 or a seat left out shows in the advice
        let mut inputs = ModelInputs {
            sb: sp.sb,
            bb: sp.bb,
            ante: sp.ante,
            pot_bb: None,
            dropped: plist
                .iter()
                .filter(|p| num(get(p, "stack"), 0.0) <= 0.0)
                .map(|p| id_of(get(p, "id")))
                .collect(),
        };
        if hand != st.cur_hand {
            st.close_hand(my_start(&sp), &r, &mut on_hand)?;
            if st.results.len() as i32 >= plan.hands {
                break;
            }
            st.cur_hand = hand.clone();
            st.cur_start = my_start(&sp);
            st.cur_bb = sp.bb;
            st.cur_line = json!({"connector": spec.name, "model": model_name(&plan.model), "solver": plan.solver,
                                 "hand_id": hand, "players": sp.players.len(),
                                 "start_bb": if sp.bb > 0.0 { st.cur_start / sp.bb } else { 0.0 },
                                 "decisions": []});
            for p in &sp.players {
                // every player's chips at the start, in big blinds (by id; named at the end)
                if sp.bb > 0.0 {
                    if !st.cur_line["stacks_bb"].is_object() {
                        st.cur_line["stacks_bb"] = json!({});
                    }
                    st.cur_line["stacks_bb"][p.id.as_str()] = json!(p.stack / sp.bb);
                }
            }
        }
        // in play: the moment our hole cards are visible, publish the hand to the fleet, once per
        // (table, hand) — a co-seated Kestrel reads it from its first decision, its own or not
        if let Some(g) = plan.gossip.as_ref() {
            if let Ok(table) = at(&r, &fields, "table").map(|v| id_of(&v)) {
                // keyed by (table, hand): a session that moves tables must republish even when the
                // new table's hand number collides with the old one
                let cur = format!("{table}/{hand}");
                if !table.is_empty() && cur != inplay_hand {
                    if let Some(hole) = inplay_hole(&r, &fields) {
                        let _ = g.live(
                            INPLAY_TOPIC,
                            &json!({"platform": spec.name, "table": table, "hand": hand,
                                    "id": sp.me, "cards": hole}),
                        );
                        if inplay_cards {
                            eprintln!("kestrel: in play: published my {hole:?} to the fleet (table {table}, hand {hand})");
                        } else {
                            eprintln!("kestrel: in play: published a hand to the fleet (table {table}, hand {hand})");
                        }
                        inplay_hand = cur;
                    }
                }
            }
        }
        let not_ours = if stream {
            !turn_event
        } else {
            let ta = at(&r, &fields, "to_act")?;
            id_of(&ta) != sp.me && !(ta.is_boolean() && truthy(&ta))
        };
        if not_ours {
            let why = Stall::NotOurTurn {
                to_act_unread: !stream && at(&r, &fields, "to_act")?.is_null(),
            };
            st.stall(plan.observe, &why, &r, &inputs);
            if stream {
                continue;
            }
            std::thread::sleep(poll);
            continue;
        }
        let hole = cards(&at(&r, &fields, "hole")?)?;
        if hole.len() != 2 {
            let why = Stall::NoHole { read: hole.len() };
            st.stall(plan.observe, &why, &r, &inputs);
            std::thread::sleep(poll);
            continue;
        }
        sp.hole = [hole[0].clone(), hole[1].clone()];
        sp.board = cards(&at(&r, &fields, "board")?)?;
        let acts = at(&r, &fields, "actions")?;
        for a in acts.as_array().into_iter().flatten() {
            let kind = id_of(get(a, "kind"));
            if !["fold", "check", "call", "bet", "raise", "allin"].contains(&kind.as_str()) {
                continue; // blinds, antes, shows
            }
            let opt = |k: &str, d: f64| match a.get(k) {
                Some(v) if !v.is_null() => num(v, 0.0),
                _ => d,
            };
            sp.actions.push(NMAction {
                player: id_of(get(a, "player")),
                street: opt("street", -1.0) as i32,
                kind,
                to: num(get(a, "to"), 0.0),
                add: opt("add", -1.0),
                left: opt("left", -1.0),
            });
        }
        let pay = at(&r, &fields, "payouts")?;
        for x in pay.as_array().into_iter().flatten() {
            sp.payouts.push(num(x, 0.0));
        }
        // a multi-table tournament: the rest of the field, when the connector names it
        let v = at(&r, &fields, "players_left")?;
        if field_icm_on && !v.is_null() {
            sp.players_left = num(&v, 0.0) as i32;
        }
        let v = at(&r, &fields, "average_stack")?;
        if field_icm_on && !v.is_null() {
            sp.average_stack = num(&v, 0.0);
        }
        let v = at(&r, &fields, "field_stacks")?;
        if field_icm_on {
            for x in v.as_array().into_iter().flatten() {
                // numbers, or items {stack}
                let s = if x.is_object() {
                    num(get(x, "stack"), 0.0)
                } else {
                    num(x, 0.0)
                };
                if s > 0.0 {
                    sp.field_stacks.push(s);
                }
            }
        }
        // usernames: a connector's players may name a `name` field; else the player id is the name
        let mut name_of: BTreeMap<String, String> = BTreeMap::new();
        for p in plist {
            let id = id_of(get(p, "id"));
            let name = match p.get("name") {
                Some(n) if !n.is_null() => id_of(n),
                _ => id.clone(),
            };
            name_of.insert(id, name);
        }
        let username = |id: &str| name_of.get(id).cloned().unwrap_or_else(|| id.to_string());
        st.seen_names = sp.players.iter().map(|p| username(&p.id)).collect();
        st.seen_acts = sp
            .actions
            .iter()
            .map(|a| SeenAction {
                player: username(&a.player),
                street: a.street.max(0),
                kind: a.kind.clone(),
            })
            .collect();
        st.seen_board = sp.board.clone();
        st.seen_me = username(&sp.me);
        st.seen_name_of = name_of.clone();
        // a state the platform has not yet updated after our move: wait, never answer twice
        let key = format!(
            "{hand}/{}{}",
            sp.actions.len(),
            if stream {
                format!("/{nonce}")
            } else {
                String::new()
            }
        );
        if key == acted_at {
            st.stall(plan.observe, &Stall::AlreadyAdvised, &r, &inputs);
            std::thread::sleep(poll);
            continue;
        }
        // TOCTOU binding: the hand id + action count THIS decision is computed on — the same
        // identity as `key` above. The desktop act route refuses the click if the live frame
        // advanced past this before the click lands (see DesktopTransport::do_act).
        let decided_hand = hand.clone();
        let decided_actions = sp.actions.len();
        let decided_board = sp.board.len();
        let mut sc = SearchConfig {
            samples: plan.search_samples,
            robust: plan.search_robust,
            ..Default::default()
        };
        sc.seed = plan.seed.wrapping_mul(1000003).wrapping_add(rng.next_u64());
        if let (true, Some(book)) = (plan.search_exploit, plan.opponents) {
            // each opponent as its profile says, weighted by the evidence
            sc.exploit_weight = 0.5;
            for p in &sp.players {
                let u = username(&p.id);
                if u == st.seen_me {
                    continue;
                }
                let stats = book.player(&spec.name, &u);
                if !stats.is_null() {
                    sp.tilts.insert(p.id.clone(), opponent_tilt(&stats));
                }
            }
        }
        if let Some(book) = plan.opponents {
            // each opponent's pre-flop shove rate: an over-shover's all-in is called by the measured threshold
            for p in &sp.players {
                let u = username(&p.id);
                if u == st.seen_me {
                    continue;
                }
                let stats = book.player(&spec.name, &u);
                if stats.is_null() {
                    continue;
                }
                let n = |k: &str| value_i64(&stats, k, 0);
                let r = shove_rate(n("preshove_n")?, n("preshove_chances")?);
                if r >= 0.0 {
                    sp.shove_rates.insert(p.id.clone(), r);
                }
                let ag = postflop_aggression(n("aggressive")?, n("passive")?);
                if ag >= 0.0 {
                    sp.aggression.insert(p.id.clone(), ag);
                }
                let ob = open_bet_rate(n("open_bets_n")?, n("open_chances")?);
                if ob >= 0.0 {
                    sp.open_bet.insert(p.id.clone(), ob);
                }
            }
        }
        // in play: the hands the fleet published for this very hand — a co-seated Kestrel's cards
        // are known exactly, not a range, and the search deals them in every deal
        if let Some(g) = plan.gossip.as_ref() {
            if let Ok(table) = at(&r, &fields, "table").map(|v| id_of(&v)) {
                if !table.is_empty() {
                    for (pid, hole) in g.inplay(&InPlayKey {
                        platform: spec.name.to_string(),
                        table: table.clone(),
                        hand: hand.clone(),
                    }) {
                        if pid != sp.me && sp.players.iter().any(|p| p.id == pid) {
                            sp.known.insert(pid.clone(), hole.clone());
                        }
                    }
                    // same (table, hand) keying as the publish guard: a table move must not
                    // suppress the announcement on a colliding hand number
                    if !sp.known.is_empty() && format!("{table}/{hand}") != inplay_announced {
                        let model = if plan.collude_concede {
                            " (the concede model: a hand behind a pinned one commits no more chips)"
                        } else if plan.search_samples == 0 {
                            " (the decision routes to the search)"
                        } else {
                            ""
                        };
                        if inplay_cards {
                            let known = sp.known.clone();
                            eprintln!("kestrel: in play: the fleet's hands are known exactly at table {table}, hand {hand}: {known:?}{model}");
                        } else {
                            eprintln!("kestrel: in play: the fleet's hands are known exactly at table {table}, hand {hand} ({} player(s)){model}", sp.known.len());
                        }
                        inplay_announced = format!("{table}/{hand}");
                    }
                }
            }
        }
        // a co-seated Kestrel's hand is pinned above. Two collusion models (docs/gossip.md): by default the
        // pin routes the decision to the search — the only solver that plays the full-information game (the net
        // was trained against ranges, and a one-hand "range" is out of distribution for it) — with the search's
        // own defaults when the operator configured no search. --collude concede is the simple alternative: the
        // configured solver plays, and a hand strictly behind a pinned co-seat's commits no more chips (check if
        // free, fold otherwise), overriding whatever the solver picked
        let pinned = !sp.known.is_empty();
        let search_on = plan.search_samples > 0 || (pinned && !plan.collude_concede);
        if search_on && sc.samples <= 0 {
            sc.samples = SearchConfig::default().samples;
        }
        let mut adv = ninemax_decide(net, &sp, if search_on { Some(&sc) } else { None })?;
        if plan.collude_concede && pinned {
            if let Some(action) = concede_action(net, &sp, &adv.options) {
                if let Some(o) = adv.options.iter().find(|o| o.action == action) {
                    adv.options = vec![o.clone()];
                    adv.conceded = true;
                }
            }
        }
        let check = || NMOption {
            action: "check".into(),
            to: 0.0,
            add: 0.0,
            prob: 1.0,
            slot: 1,
            label: "check".into(),
            q: f64::NAN,
        };
        let mut pick = check();
        if !adv.error.is_empty() || adv.options.is_empty() {
            sum.off_tree += 1;
            st.emit(json!({"type": "replay_error", "hand": hand, "error": adv.error}));
            append(
                &format!("{}/replay_errors.jsonl", plan.out_dir),
                &json!({"error": adv.error, "state": r}),
            );
        } else {
            let w: Vec<f64> = adv.options.iter().map(|o| o.prob).collect();
            pick = adv.options[discrete(&w, &mut rng)].clone();
        }
        let send = |o: &NMOption,
                    tr: &mut Box<dyn Transport>,
                    vars: &mut Vars,
                    nonce: &mut u64|
         -> Result<Value, String> {
            vars.insert("action".into(), amap_word(&o.action));
            vars.insert("decided_hand".into(), decided_hand.clone());
            vars.insert("decided_actions".into(), decided_actions.to_string());
            vars.insert("decided_board".into(), decided_board.to_string());
            let mut amt = (if send_add { o.add } else { o.to }) * ascale / unit;
            amt = (if o.action == "allin" {
                (amt + 1e-6).floor()
            } else {
                amt.round()
            }) * unit; // never past the stack
            let amount = if o.action == "raise"
                || o.action == "allin"
                || value_bool(&answer, "amount_always", false)?
            {
                if unit >= 1.0 {
                    json!(amt as i64).to_string()
                } else {
                    json!(amt).to_string()
                }
            } else {
                String::new()
            };
            vars.insert("amount".into(), amount);
            *nonce = nonce.wrapping_add(1);
            vars.insert("nonce".into(), nonce.to_string());
            tr.call(act_route, vars).map_err(err)
        };
        let think_ms = got.elapsed().as_secs_f64() * 1000.0;
        // observe mode: never execute the move on ANY transport. Synthesize the simulated marker
        // instead of calling the act route, so http/ws/replay connectors are covered too (not only
        // the desktop transport, which also suppresses it). The desktop transport still suppresses
        // navigation ops reached elsewhere (login/start/flows).
        let sent = std::time::Instant::now();
        let mut ar = if plan.observe {
            json!({"simulated": true, "would": {"action": amap_word(&pick.action)}})
        } else {
            send(&pick, &mut tr, &mut vars, &mut nonce)?
        };
        let act_ms = sent.elapsed().as_secs_f64() * 1000.0;
        // observe mode executed nothing, so there is no rejection to recover from — never arm the
        // check/fold fallback (which would send a real move on the next streamed event).
        fallback_stage = if stream && !plan.observe { 1 } else { 0 };
        // nothing was executed in observe mode (the marker), so there is no token to keep and no
        // refusal to handle — skip straight to recording the decision.
        if !is_simulated(&ar) {
            keep_token(&ar, &mut vars)?;
            let why = platform_error(&ar)?;
            if !why.is_empty() {
                sum.fallbacks += 1;
                append(
                    &format!("{}/refused.jsonl", plan.out_dir),
                    &json!({"sent": {"action": vars.get("action").cloned().unwrap_or_default(),
                                     "amount": vars.get("amount").cloned().unwrap_or_default()},
                            "why": why, "options": adv.to_json()["options"], "state": r}),
                );
                ar = send(&check(), &mut tr, &mut vars, &mut nonce)?;
                keep_token(&ar, &mut vars)?;
                if !platform_error(&ar)?.is_empty() {
                    let fold = NMOption {
                        action: "fold".into(),
                        slot: 0,
                        label: "fold".into(),
                        ..check()
                    };
                    send(&fold, &mut tr, &mut vars, &mut nonce)?;
                }
            }
        }
        acted_at = key;
        decisions += 1;
        translated += adv.translated;
        let opts: Vec<Value> = adv
            .options
            .iter()
            .map(|o| {
                json!({"label": o.label, "action": o.action, "to": o.to, "prob": o.prob,
                       "chosen": o.slot == pick.slot && !adv.options.is_empty()})
            })
            .collect();
        let street = match sp.board.len() {
            n if n >= 5 => 3,
            4 => 2,
            3 => 1,
            _ => 0,
        };
        let chose = if pick.label.is_empty() {
            pick.action.clone()
        } else {
            pick.label.clone()
        };
        st.cur_line["hole"] = json!(hole);
        let mut d = json!({"street": street, "chose": chose, "think_ms": (think_ms * 10.0).round() / 10.0,
                           "act_ms": (act_ms * 10.0).round() / 10.0});
        if adv.field_players > 0 {
            d["field_players"] = json!(adv.field_players); // ICM over the field
        }
        if adv.conceded {
            d["conceded"] = json!(true); // the concede model forced this move (docs/gossip.md)
        }
        if !st.cur_line["decisions"].is_array() {
            st.cur_line["decisions"] = json!([]);
        }
        st.cur_line["decisions"]
            .as_array_mut()
            .expect("a list")
            .push(d);
        // the raw reads beside the model's view, for a person to check before acting (advisory only)
        let reads = plan.observe.then(|| {
            inputs.pot_bb = adv.view["pot_bb"].as_f64();
            advisory::reads(&r, &inputs)
        });
        if plan.observe {
            // paper-trading log: the advised action + its options and the spot as the model saw it.
            // The outcome is the subsequent decisions (next advancing `key`) and the hand's record
            // in hands.jsonl, joined on `hand`.
            append(
                &format!("{}/observe.jsonl", plan.out_dir),
                &json!({"type": "decision", "observe": true, "hand": hand, "key": acted_at.clone(),
                        "street": street, "chose": chose, "options": opts, "hole": hole,
                        "spot": adv.view, "model": plan.model, "reads": reads}),
            );
        }
        if plan.store.is_some() && !adv.embedding.is_empty() {
            // the spot as the network saw it, for finding similar spots later
            st.cur_spots.push(Spot {
                street,
                pos: value_str(&adv.view, "pos", "")?,
                chose: chose.clone(),
                vec: adv.embedding.clone(),
            });
        }
        let summary: Vec<String> = st.cur_line["decisions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|d| d["chose"].as_str().unwrap_or("").to_string())
            .collect();
        st.cur_line["action"] = json!(summary.join(", "));
        let mut ev = if adv.view.is_object() {
            adv.view.clone()
        } else {
            json!({})
        };
        if let (Some(book), Some(Value::Array(seats))) = (plan.opponents, ev.get_mut("seats")) {
            // each seat's statistics so far, and its username
            for seat in seats {
                let u = username(&id_of(get(seat, "name")));
                set_key(seat, "name", json!(u))?;
                if u != st.seen_me {
                    set_key(seat, "hud", json!(book.hud(&spec.name, &u)))?;
                }
            }
        }
        let places: Vec<Value> = sum
            .tournaments
            .as_array()
            .into_iter()
            .flatten()
            .map(|x| x["place"].clone())
            .collect();
        let n_t = sum.tournaments.as_array().map_or(0, Vec::len) as i32;
        let upd = json!({"type": "decision", "table9": true, "hand": hand, "hole": hole, "options": opts,
                         "chose": chose, "to": pick.to, "translated": adv.translated, "value_bb": adv.value_bb,
                         "model": plan.model, "error": adv.error, "street": street, "board": sp.board,
                         "tournament": n_t + 1, "think_ms": think_ms, "act_ms": act_ms});
        for (k, v) in upd.as_object().expect("an object") {
            ev[k.as_str()] = v.clone();
        }
        if adv.field_players > 0 {
            ev["field_players"] = json!(adv.field_players);
        }
        ev["places"] = json!(places);
        if let Some(reads) = reads {
            ev["reads"] = reads;
        }
        st.waiting.clear(); // the next wait is news again, whatever its reason
        tag_observe_decision(
            &mut ev,
            plan.observe,
            &acted_at,
            adv.searched,
            adv.resolve_delta.as_ref(),
        );
        st.emit(ev);
    }
    sum.outages = outages.load(Ordering::Relaxed);
    sum.db_errors = st.db.errors.count;
    sum.hands = st.results.len() as i32;
    let (m, lo, hi) = bootstrap(&st.results);
    sum.bb100 = m * 100.0;
    sum.ci_lo = lo * 100.0;
    sum.ci_hi = hi * 100.0;
    let mut j = sum.to_json();
    j["decisions"] = json!(decisions);
    j["translated_sizes"] = json!(translated);
    write_summary(&plan.out_dir, &j);
    st.db.end(&j);
    Ok(sum)
}

/// &mut j[ptr] when it is there
fn ptr_mut<'a>(j: &'a mut Value, p: &str) -> Option<&'a mut Value> {
    if p.is_empty() {
        return Some(j);
    }
    j.pointer_mut(p)
}

#[cfg(test)]
mod observe_tests {
    use super::*;

    #[test]
    fn session_plan_defaults_observe_false() {
        let plan = SessionPlan::default();
        assert!(
            !plan.observe,
            "observe must default to false (no accidental dry-run)"
        );
    }

    #[test]
    fn is_simulated_detects_marker() {
        assert!(is_simulated(&json!({"simulated": true})));
        assert!(!is_simulated(&json!({"simulated": false})));
        assert!(!is_simulated(&json!({"ok": true})));
    }

    #[test]
    fn observe_decision_event_is_tagged() {
        // not observing: the event is untouched (additive — a non-observe stream is unchanged)
        let mut ev = json!({"type": "decision", "chose": "call"});
        tag_observe_decision(&mut ev, false, "3/2", true, None);
        assert!(ev.get("observe").is_none());
        assert!(ev.get("key").is_none());
        assert!(ev.get("searched").is_none());
        assert!(ev.get("resolve_ev_delta_bb").is_none());

        // observing, not re-solved: observe/key/searched added, no resolve_* fields, fields preserved
        let mut ev = json!({"type": "decision", "chose": "call"});
        tag_observe_decision(&mut ev, true, "3/2", false, None);
        assert_eq!(ev["observe"], json!(true));
        assert_eq!(ev["key"], json!("3/2"));
        assert_eq!(ev["searched"], json!(false));
        assert_eq!(ev["chose"], json!("call"));
        assert!(ev.get("resolve_ev_delta_bb").is_none());

        // observing + re-solved: the per-spot delta fields appear
        let d = ResolveDelta {
            policy_shift: 0.4,
            top_changed: true,
            ev_delta_bb: 1.5,
        };
        let mut ev = json!({"type": "decision"});
        tag_observe_decision(&mut ev, true, "4/3", true, Some(&d));
        assert_eq!(ev["searched"], json!(true));
        assert_eq!(ev["resolve_policy_shift"], json!(0.4));
        assert_eq!(ev["resolve_top_changed"], json!(true));
        assert_eq!(ev["resolve_ev_delta_bb"], json!(1.5));
    }
}

#[cfg(test)]
mod db_log_tests {
    use super::*;

    fn log(tag: &str) -> (Arc<Store>, DbLog) {
        let dir = std::env::temp_dir().join(format!("ksession-dblog-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let st = Arc::new(Store::open(dir.join("t.db").to_str().unwrap()).unwrap());
        let plan = SessionPlan {
            store: Some(st.clone()),
            out_dir: dir.to_str().unwrap().to_string(),
            ..SessionPlan::default()
        };
        let d = DbLog::new(&plan, "slumbot");
        (st, d)
    }

    #[test]
    fn every_lost_hand_is_counted_and_reported_and_the_rest_are_stored() {
        let (st, mut d) = log("lost");
        assert!(d.hand(&json!({"hand": 1})) > 0);
        st.fail_next_hands(100); // the file stays busy past every retry
        assert_eq!(d.hand(&json!({"hand": 2})), 0);
        assert_eq!(d.hand(&json!({"hand": 3})), 0);
        assert_eq!(
            d.errors.count, 2,
            "each failed write counts, not just the first"
        );
        st.fail_next_hands(1); // a moment's contention: the retry stores it
        assert!(d.hand(&json!({"hand": 4})) > 0);
        assert_eq!(d.errors.count, 2);
        let sum = SessionSummary {
            db_errors: d.errors.count,
            ..Default::default()
        };
        assert_eq!(sum.to_json()["db_errors"], 2);
    }

    #[test]
    fn a_missing_session_row_counts_every_hand_as_lost() {
        let (_st, mut d) = log("norow");
        d.id = 0; // as when the session's insert failed
        assert_eq!(d.hand(&json!({"hand": 1})), 0);
        assert_eq!(d.errors.count, 1);
    }
}
