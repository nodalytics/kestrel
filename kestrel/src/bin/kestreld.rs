//! kestreld (`tools/kestreld.cpp`): the app's server and the command line. Every subcommand, its options, output and
//! exit status read as the C++'s; tools/compare_kestreld.py checks them against each other.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rayon::prelude::*;
use serde_json::Value;

use kestrel::connectors::advisory::{advice_line, observe_requested};
use kestrel::connectors::behaviour::soft_play;
use kestrel::connectors::connector::{
    install_connector, load_connector, load_connectors, remove_connector,
};
use kestrel::connectors::json_util::dump_indent1;
use kestrel::connectors::opponents::OpponentBook;
use kestrel::connectors::server::{hu_model_for, hu_packs, pack_label, serve, ServeOptions};
use kestrel::connectors::session::{run_ninemax_session, run_session, OnEvent, SessionPlan};
use kestrel::connectors::store::Store;
use kestrel::core::buckets::buckets_init;
use kestrel::core::headsup::HUBlueprint;
use kestrel::core::luck::{luck_estimate, luck_hand, LuckHand};
use kestrel::core::models::{default_models_dir, install_model, list_models, verify_model};
use kestrel::core::net::Net;
use kestrel::core::texassolver::TexasSolverConfig;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: i32) {
    STOP.store(true, Ordering::Relaxed);
}

extern "C" {
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}

fn usage() -> i32 {
    eprint!(
        "usage: kestreld list [DIR]
       kestreld luck DIR... [--big 100 --stack 20000]   luck-adjusted results of session logs
       kestreld models list|install PACKAGE.tar.gz|verify NAME [--dir DIR]
       kestreld check CONNECTOR
       kestreld connectors list | add FILE [--replace] | remove NAME   the connectors (yours are kept in
                     ~/.config/kestrel/connectors; add checks a file before copying it there)
       kestreld db [--db FILE] stats|sessions|backup FILE|import DIR...|collusion [CONNECTOR]   the database (default
                     ~/.local/share/kestrel/kestrel.db); import: session folders' hands.jsonl
       kestreld play CONNECTOR --hands N --out DIR [--pack DIR] [--model M]
                     heads-up: --model hu-blueprint (the pack, the default) or hu-blueprint-NAME (packs/NAME)
                     [--solver none|kestrel-river|texassolver] [--resolve-iters N] [--resolve-floor on|off]
                     [--hu-short-bb 40]  (hu-blueprint at a stack this short or shorter plays the shallowest
                     pack in packs/ trained no deeper, e.g. a 20bb one; 0: off)
                     [--resolve-gadget br|blueprint|none]  (kestrel-river's gadget values; blueprint by default)
                     (texassolver is the UNSAFE re-solve, LBR +996: for study, never for play)
                     [--texassolver BIN --texassolver-resources DIR] [--seed S] [--salt S] [--max-errors E]
                     table connectors (codec structured): --model <9-max model folder> [--tournaments N]
                     [--solver none|search|search-robust|search-exploit] [--search-samples 1024]
                     [--db FILE|off]   (every hand also goes into kestrel.db)
                     [--observe on|off]   (paper-trading: advise moves + log them, never execute; no desktop input;
                      always on for a connector with observe_only: true)
                     [--collude none|concede]   (co-seat collusion: concede = a hand strictly behind a
                     co-seated Kestrel's pinned hand commits no more chips, check if free; docs/gossip.md)
       kestreld grind CONNECTOR --dry-run | --live [--arm]   game-selection auto-pilot: scan the lobby,
                     size the entry by bankroll and play the best +EV game
                     [--model M] [--pack DIR] [--db FILE|off] [--max-cycles N]
                     [--floor F] [--max-buyin B] [--stop-loss L] [--take-profit P] [--max-entries N]
                     (dry-run logs intents and commits nothing; live needs --arm + --model + --pack)
       kestreld                         (no arguments: start the app and open it, as a double-click does)
       kestreld start                   the same without opening the browser (the desktop app runs it)
       kestreld serve [--port P] [--lan on|off] [--pack DIR] [--models DIR] [--connectors DIR]...
                      [--web DIR] [--assets DIR] [--default-model nm51]
                      [--out DIR] [--resolve-iters N] [--resolve-floor on|off] [--search-samples N]
                      [--hu-short-bb 40]   (the stack, in big blinds, at or below which a short pack plays)
                      [--collude none|concede]   (co-seat collusion model; docs/gossip.md)
                      [--db FILE|off] [--salt S]
                      [--texassolver BIN --texassolver-resources DIR]
                      [--public-host NAME]... (served under that domain: token only) [--config DIR]
                      [--connector-edits local|token]  who may add and remove connectors from the app
                      (local: this computer only, the default; token: any device with the access token)
                      [--gossip-key FILE [--gossip-listen HOST:PORT] [--gossip-peers HOST:PORT[,HOST:PORT]]
                      [--gossip-peers-file FILE]
                      [--gossip-advertise HOST:PORT] [--gossip-db FILE]]
                      talk to other Kestrels holding the same key, over QUIC (docs/gossip.md)
       kestreld gossip key FILE          make a fleet key (owner-only); copy the file to every Kestrel in the fleet
"
    );
    2
}

/// strtoll/strtoull as std::stoi, stoll and stoull read a number: leading spaces, a sign, digits, the rest ignored.
/// Err(name) when there are no digits or it is out of [lo, hi]; a negative wraps for stoull
fn cpp_int(v: &str, name: &str, lo: i128, hi: i128, wraps: bool) -> Result<i128, String> {
    let b = v.as_bytes();
    let mut i = 0;
    while i < b.len() && b" \t\n\x0b\x0c\r".contains(&b[i]) {
        i += 1;
    }
    let neg = i < b.len() && b[i] == b'-';
    if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
        i += 1;
    }
    let start = i;
    let mut n: i128 = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        n = (n * 10 + (b[i] - b'0') as i128).min(1 << 100);
        i += 1;
    }
    if i == start {
        return Err(name.into());
    }
    if wraps {
        if n > u64::MAX as i128 {
            return Err(name.into());
        }
        return Ok(if neg {
            (n as u64).wrapping_neg() as i128
        } else {
            n
        });
    }
    let n = if neg { -n } else { n };
    if n < lo || n > hi {
        return Err(name.into());
    }
    Ok(n)
}

fn stoi(v: &str) -> Result<i32, String> {
    cpp_int(v, "stoi", i32::MIN as i128, i32::MAX as i128, false).map(|x| x as i32)
}

fn stoll(v: &str) -> Result<i64, String> {
    cpp_int(v, "stoll", i64::MIN as i128, i64::MAX as i128, false).map(|x| x as i64)
}

fn stoull(v: &str) -> Result<u64, String> {
    cpp_int(v, "stoull", 0, 0, true).map(|x| x as u64)
}

/// an environment variable that is unset or empty (the XDG spec treats both alike)
fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn home() -> String {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into())
}

fn config_dir() -> String {
    env("XDG_CONFIG_HOME").map_or_else(
        || format!("{}/.config/kestrel", home()),
        |x| format!("{x}/kestrel"),
    )
}

fn default_dir() -> String {
    format!("{}/connectors", config_dir())
}

/// the user's data folder ($XDG_DATA_HOME/kestrel, else ~/.local/share/kestrel): sessions and kestrel.db
fn data_dir() -> PathBuf {
    env("XDG_DATA_HOME").map_or_else(
        || PathBuf::from(home()).join(".local/share/kestrel"),
        |x| PathBuf::from(x).join("kestrel"),
    )
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_default()
}

fn share_dir() -> PathBuf {
    exe_dir()
        .parent()
        .unwrap_or(Path::new(""))
        .join("share")
        .join("kestrel")
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn luck_command(args: &[String]) -> Result<i32, String> {
    let (mut big, mut stack) = (100i64, 20000i64);
    let mut dirs: Vec<String> = vec![];
    let mut k = 2;
    while k < args.len() {
        let a = args[k].as_str();
        if a == "--big" && k + 1 < args.len() {
            k += 1;
            big = stoll(&args[k])?;
        } else if a == "--stack" && k + 1 < args.len() {
            k += 1;
            stack = stoll(&args[k])?;
        } else {
            dirs.push(a.to_string());
        }
        k += 1;
    }
    if dirs.is_empty() {
        return Ok(usage());
    }
    let mut all: Vec<LuckHand> = vec![];
    for d in &dirs {
        let mut lines: Vec<Value> = vec![];
        for e in std::fs::read_dir(d).map_err(|e| {
            format!("filesystem error: directory iterator cannot open directory: {e} [{d}]")
        })? {
            let p = e.map_err(|e| e.to_string())?.path();
            let f = p
                .file_name()
                .map(|x| x.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !f.starts_with("hands") || p.extension().is_none_or(|x| x != "jsonl") {
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap_or_default();
            for l in text.split('\n') {
                if !l.is_empty() {
                    lines.push(
                        serde_json::from_str(l)
                            .map_err(|e| format!("[json.exception.parse_error.101] {e}"))?,
                    );
                }
            }
        }
        let hs: Vec<Option<LuckHand>> = lines
            .par_iter()
            .map(|l| luck_hand(l, big, stack))
            .collect::<Result<_, _>>()?;
        let got: Vec<LuckHand> = hs.into_iter().flatten().collect();
        println!("{d}: {}", luck_estimate(&got, 1).to_json());
        all.extend(got);
    }
    if dirs.len() > 1 {
        println!("pooled: {}", luck_estimate(&all, 1).to_json());
    }
    Ok(0)
}

fn models_command(args: &[String]) -> Result<i32, String> {
    let sub = args.get(2).map_or("list", String::as_str);
    let (mut dir, mut arg) = (default_models_dir(), String::new());
    let mut k = 3;
    while k < args.len() {
        if args[k] == "--dir" && k + 1 < args.len() {
            k += 1;
            dir = args[k].clone();
        } else {
            arg = args[k].clone();
        }
        k += 1;
    }
    let r = (|| -> Result<Option<i32>, String> {
        if sub == "list" {
            let all = list_models(Path::new(&dir));
            println!("{} models in {dir}", all.len());
            for m in all {
                println!(
                    "  {:<12} {:<6} {:<10} {}{}",
                    m.name,
                    m.version,
                    m.game,
                    if m.verified {
                        "verified"
                    } else {
                        "NOT VERIFIED: "
                    },
                    if m.verified { "" } else { m.problem.as_str() }
                );
            }
            return Ok(Some(0));
        }
        if sub == "install" && !arg.is_empty() {
            let m = install_model(Path::new(&arg), Path::new(&dir))?;
            println!(
                "installed {} {} ({}) in {}; every file matches model.json",
                m.name, m.version, m.game, m.dir
            );
            return Ok(Some(0));
        }
        if sub == "verify" && !arg.is_empty() {
            let m = verify_model(Path::new(&format!("{dir}/{arg}")));
            println!(
                "{arg}: {}",
                if m.verified {
                    "verified"
                } else {
                    m.problem.as_str()
                }
            );
            return Ok(Some(if m.verified { 0 } else { 1 }));
        }
        Ok(None)
    })();
    match r {
        Ok(Some(c)) => Ok(c),
        Ok(None) => Ok(usage()),
        Err(e) => {
            eprintln!("kestreld: {e}");
            Ok(1)
        }
    }
}

/// kestreld connectors list | add FILE [--replace] | remove NAME: Kestrel's own come with it (share/kestrel/connectors,
/// read-only); yours are kept in the connectors folder, where add copies a file after checking it and remove deletes it
fn connectors_command(args: &[String]) -> Result<i32, String> {
    let shipped = s(&share_dir().join("connectors"));
    let mine = default_dir();
    let cmd = args.get(2).map_or("list", String::as_str);
    let r = (|| -> Result<Option<i32>, String> {
        if cmd == "list" && args.len() <= 3 {
            let mut bad = 0;
            for (dir, label) in [(&shipped, "with Kestrel"), (&mine, "added by you")] {
                let mut errors = vec![];
                let all = load_connectors(dir, Some(&mut errors));
                println!("{label} ({dir}): {}", all.len());
                for c in &all {
                    println!(
                        "  {:<24} {:<10} {} players  {}",
                        c.name,
                        c.codec,
                        c.players,
                        c.hosts.first().map_or("", String::as_str)
                    );
                }
                for e in &errors {
                    println!("  not loaded: {e}");
                }
                bad += errors.len();
            }
            return Ok(Some(if bad > 0 { 1 } else { 0 }));
        }
        if cmd == "add" && args.len() >= 4 {
            let mut replace = false;
            for a in &args[4..] {
                if a == "--replace" {
                    replace = true;
                } else {
                    return Ok(None);
                }
            }
            let bytes = std::fs::read(&args[3]).map_err(|_| format!("cannot read {}", args[3]))?;
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let taken: Vec<String> = load_connectors(&shipped, None)
                .into_iter()
                .map(|c| c.name)
                .collect();
            let c = install_connector(&text, &mine, &taken, replace)?;
            println!(
                "added {} (codec {}, {} players) as {}",
                c.name, c.codec, c.players, c.path
            );
            for h in &c.hosts {
                println!("  talks to   {h}");
            }
            for e in &c.env {
                println!(
                    "  reads env  {e}{}",
                    if std::env::var_os(e).is_some() {
                        ""
                    } else {
                        "  (not set)"
                    }
                );
            }
            return Ok(Some(0));
        }
        if cmd == "remove" && args.len() == 4 {
            if remove_connector(&args[3], &mine) {
                println!("removed {}", args[3]);
                return Ok(Some(0));
            }
            if load_connectors(&shipped, None)
                .iter()
                .any(|c| c.name == args[3])
            {
                return Err(format!(
                    "{} comes with Kestrel and cannot be removed",
                    args[3]
                ));
            }
            return Err(format!("no connector named {} in {mine}", args[3]));
        }
        Ok(None)
    })();
    match r {
        Ok(Some(c)) => Ok(c),
        Ok(None) => Ok(usage()),
        Err(e) => {
            eprintln!("kestreld: {e}");
            Ok(1)
        }
    }
}

/// a double-click: serve with everything found beside the program (the release layout: bin/ and share/kestrel/) and
/// in the user's folders, with settings.json (written by the desktop app's Settings page) over the defaults
fn defaults() -> Result<ServeOptions, String> {
    let share = share_dir();
    let data = data_dir();
    let mut o = ServeOptions {
        web: s(&share.join("web")),
        assets: s(&share.join("assets")),
        connectors: vec![s(&share.join("connectors")), default_dir()],
        connectors_mine: default_dir(),
        models: default_models_dir(),
        extra_models: vec![
            s(&share.join("models")),
            s(&share.join("models").join("ninemax")),
        ],
        out: s(&data.join("sessions")),
        db: s(&data.join("kestrel.db")),
        pack: default_pack(false),
        token_file: format!("{}/token", config_dir()),
        lan: true,
        ..Default::default()
    };
    if let Ok(b) = std::env::var("TEXASSOLVER_BIN") {
        o.ts_bin = b;
    }
    if let Ok(r) = std::env::var("TEXASSOLVER_RESOURCES") {
        o.ts_resources = r;
    }
    let st: Value = std::fs::read(format!("{}/settings.json", config_dir()))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);
    if let Some(m) = st.as_object() {
        let str_ = |k: &str, v: &mut String| {
            if let Some(Value::String(x)) = m.get(k) {
                if !x.is_empty() {
                    *v = x.clone();
                }
            }
        };
        // is_number_integer, then get<int>: a wider integer wraps
        let num = |k: &str, v: &mut i32| match m.get(k) {
            Some(x) if x.is_i64() => *v = x.as_i64().unwrap_or(0) as i32,
            Some(x) if x.is_u64() => *v = x.as_u64().unwrap_or(0) as i32,
            _ => {}
        };
        o.lan = kestrel::connectors::json_util::value_bool(&st, "lan", true)?;
        let (mut port, mut ws) = (o.port as i32, o.ws_port as i32);
        num("port", &mut port);
        num("ws_port", &mut ws);
        (o.port, o.ws_port) = (port as u16, ws as u16);
        num("resolve_iters", &mut o.resolve_iters);
        num("search_samples", &mut o.search_samples);
        num("texassolver_threads", &mut o.ts_threads);
        o.search_samples = o.search_samples.clamp(1024, 4096); // fewer deals lose to the plain network
        str_("default_model", &mut o.nine_max_default);
        str_("collude", &mut o.collude);
        if o.collude != "none" && o.collude != "concede" {
            return Err("collude: none or concede".to_string());
        }
        str_("texassolver_bin", &mut o.ts_bin);
        str_("texassolver_resources", &mut o.ts_resources);
        str_("sessions_dir", &mut o.out);
        str_("pack", &mut o.pack);
        str_("db", &mut o.db);
        if m.get("db") == Some(&Value::Bool(false)) {
            o.db.clear();
        }
        if let Some(Value::Bool(b)) = m.get("resolve_floor") {
            o.resolve_floor = *b;
        }
        if let Some(x) = m.get("hu_short_bb").and_then(Value::as_i64) {
            o.hu_short_bb = x.max(0);
        }
    }
    Ok(o)
}

fn serve_or_report(o: &ServeOptions) -> i32 {
    match serve(o) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("kestreld: {e}");
            1
        }
    }
}

fn launch() -> Result<i32, String> {
    let mut o = defaults()?;
    o.open_browser = true;
    if !Path::new(&o.web).join("index.html").exists() {
        eprintln!(
            "kestreld: the web app is not beside the program ({})",
            o.web
        );
        return Ok(1);
    }
    Ok(serve_or_report(&o))
}

/// kestreld db: the database's size, its sessions, the soft-play read, or importing session folders recorded before it
/// existed (each folder once; a folder of folders imports every one with a hands.jsonl)
fn db_command(args: &[String]) -> Result<i32, String> {
    let mut path = s(&data_dir().join("kestrel.db"));
    let mut cmd = String::new();
    let mut dirs: Vec<String> = vec![];
    let mut k = 2;
    while k < args.len() {
        let a = &args[k];
        if a == "--db" && k + 1 < args.len() {
            k += 1;
            path = args[k].clone();
        } else if cmd.is_empty() {
            cmd = a.clone();
        } else {
            dirs.push(a.clone());
        }
        k += 1;
    }
    let r = (|| -> Result<i32, String> {
        let st = Store::open(&path)?;
        match cmd.as_str() {
            "stats" => {
                let mut out = std::io::stdout();
                let _ = out.write_all(&dump_indent1(&st.stats()?));
                println!();
            }
            "sessions" => {
                for x in st.sessions(1000, 0)?.as_array().into_iter().flatten() {
                    let txt = |k: &str| x[k].as_str().unwrap_or("").to_string();
                    let bb = match x["bb100"].as_f64() {
                        Some(b) => format!("{b:.6} bb/100"),
                        None => String::new(),
                    };
                    println!(
                        "{:>5}  {:<8} {:<18} {:<8} {:<14} {:>6} hands  {bb}",
                        x["id"].as_i64().unwrap_or(0),
                        txt("kind"),
                        txt("connector"),
                        txt("model"),
                        txt("solver"),
                        x["hands"].as_i64().unwrap_or(0)
                    );
                }
            }
            "collusion" => {
                let (t, me) = st.tables(dirs.first().map_or("", String::as_str))?;
                let pairs = soft_play(&t, &me);
                println!(
                    "{} hands with the whole table recorded; Kestrel is {me}",
                    t.len()
                );
                for r in pairs.iter().take(10) {
                    println!(
                        "  {:<28} aggression {:.2} (expected {:.2}, z {:+.2}) | folds to partner {:.2} (expected {:.2}, \
                         z {:+.2}, {} spots)  Holm p {:.4}{}",
                        format!("{} + {}", r.a, r.b),
                        r.aggression,
                        r.aggression_expected,
                        r.z_aggression,
                        r.fold,
                        r.fold_expected,
                        r.z_fold,
                        r.nf,
                        r.holm,
                        if r.holm < 0.05 { "  COLLUSION?" } else { "" }
                    );
                }
            }
            "backup" if dirs.len() == 1 => {
                st.backup(&dirs[0])?;
                println!("{}: a copy of {path}", dirs[0]);
            }
            "import" if !dirs.is_empty() => {
                let (mut total, mut folders) = (0usize, 0);
                let mut one = |d: &Path| -> Result<(), String> {
                    let n = st.import_dir(&s(d))?;
                    if n > 0 {
                        folders += 1;
                        total += n;
                        println!("{}: {n} hands", d.display());
                    }
                    Ok(())
                };
                for d in &dirs {
                    let p = Path::new(d);
                    if p.join("hands.jsonl").exists() {
                        one(p)?;
                    } else if p.is_dir() {
                        for e in std::fs::read_dir(p).map_err(|e| e.to_string())?.flatten() {
                            if e.path().is_dir() && e.path().join("hands.jsonl").exists() {
                                one(&e.path())?;
                            }
                        }
                    }
                }
                println!("imported {total} hands from {folders} folders into {path}");
            }
            _ => return Ok(usage()),
        }
        Ok(0)
    })();
    r.or_else(|e| {
        eprintln!("kestreld: {e}");
        Ok(1)
    })
}

fn list_command(args: &[String]) -> i32 {
    let dir = args.get(2).cloned().unwrap_or_else(default_dir);
    let mut errors = vec![];
    let all = load_connectors(&dir, Some(&mut errors));
    println!("{} connectors in {dir}", all.len());
    for c in &all {
        println!(
            "  {:<20} codec {:<8} {} players  {}",
            c.name, c.codec, c.players, c.path
        );
    }
    for e in &errors {
        println!("  not loaded: {e}");
    }
    if errors.is_empty() {
        0
    } else {
        1
    }
}

/// the heads-up pack when none is given: KESTREL_PACK, the release's (beside the program), for `serve` the research
/// layout's blueprint/pack under the current folder, else the user's data folder
fn default_pack(research: bool) -> String {
    if let Ok(p) = std::env::var("KESTREL_PACK") {
        return p;
    }
    let share = share_dir().join("pack");
    if share.join("tree.tsv").exists() {
        return s(&share);
    }
    if research && Path::new("blueprint/pack/tree.tsv").exists() {
        return "blueprint/pack".into();
    }
    s(&data_dir().join("pack"))
}

fn serve_command(args: &[String]) -> Result<i32, String> {
    let mut o = ServeOptions {
        pack: default_pack(true),
        lan: true,
        ..Default::default()
    };
    let mut k = 2;
    while k + 1 < args.len() {
        let (a, v) = (args[k].as_str(), args[k + 1].clone());
        let on = v == "on" || v == "1" || v == "true";
        match a {
            "--port" => o.port = stoi(&v)? as u16,
            "--pack" => o.pack = v,
            "--connectors" => o.connectors.push(v),
            "--web" => o.web = v,
            "--assets" => o.assets = v,
            "--out" => o.out = v,
            "--models" => o.extra_models.push(v),
            "--resolve-iters" => o.resolve_iters = stoi(&v)?,
            "--resolve-floor" => o.resolve_floor = on,
            "--hu-short-bb" => o.hu_short_bb = stoi(&v)?.max(0) as i64,
            "--search-samples" => o.search_samples = stoi(&v)?.clamp(1024, 4096),
            "--collude" => {
                if v != "none" && v != "concede" {
                    return Ok(usage());
                }
                o.collude = v;
            }
            "--texassolver" => o.ts_bin = v,
            "--texassolver-resources" => o.ts_resources = v,
            "--lan" => o.lan = on,
            "--ws-port" => o.ws_port = stoi(&v)? as u16,
            "--default-model" => o.nine_max_default = v,
            "--salt" => o.salt = Some(stoull(&v)?),
            "--db" => o.db = if v == "off" { String::new() } else { v },
            "--public-host" => o.public_hosts.push(v),
            "--connector-edits" => {
                if v != "local" && v != "token" {
                    return Ok(usage());
                }
                o.remote_connector_edits = v == "token";
            }
            "--config" => o.token_file = format!("{v}/token"),
            "--gossip-key" => o.gossip_key = v,
            "--gossip-listen" => o.gossip_listen = v,
            "--gossip-peers" => o.gossip_peers.extend(
                v.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
            ),
            "--gossip-peers-file" => o.gossip_peers_file = v,
            "--gossip-advertise" => o.gossip_advertise = v,
            "--gossip-db" => o.gossip_db = v,
            _ => return Ok(usage()),
        }
        k += 2;
    }
    o.connectors.push(default_dir());
    o.connectors_mine = default_dir();
    if o.token_file.is_empty() {
        o.token_file = format!("{}/token", config_dir());
    }
    if let Ok(ph) = std::env::var("KESTREL_PUBLIC_HOSTS") {
        // comma-separated, as --public-host (compose sets it)
        o.public_hosts
            .extend(ph.split(',').filter(|s| !s.is_empty()).map(String::from));
    }
    Ok(serve_or_report(&o))
}

/// read the live balance through the transport's `state` op (money-safe: an unreadable
/// or unreliable balance becomes `Unreadable`, which halts the loop rather than guessing).
fn read_balance_via_state(
    t: &mut dyn kestrel::connectors::connector::Transport,
) -> kestrel::core::game_select::bankroll::Balance {
    use kestrel::connectors::connector::Vars;
    use kestrel::connectors::digit_vision::NumberReading;
    let vars = Vars::new();
    let st = match t.call(&serde_json::json!({"op": "state"}), &vars) {
        Ok(v) => v,
        Err(_) => return kestrel::core::game_select::bankroll::Balance::Unreadable,
    };
    let b = &st["numbers"]["balance"];
    let reading = NumberReading {
        value: b["value"].as_f64(),
        text: b["text"].as_str().unwrap_or("").to_string(),
        reliable: b["reliable"].as_bool().unwrap_or(false),
    };
    kestrel::connectors::grind::balance::balance_of(&reading)
}

/// build the Spin EV model from the connector's configured spin payout table
/// (`grind.spin`): `{multipliers:[[prob,mult],…], rake, avg_secs}` — data, not
/// scraped. Returns `None` when `grind.spin` is absent (a tournament-only
/// connector), errors when it is present but malformed.
fn spin_ev_from_spec_opt(
    spec: &kestrel::connectors::connector::ConnectorSpec,
) -> Result<Option<kestrel::core::game_select::edge::SpinEv>, String> {
    let g = &spec.raw["grind"]["spin"];
    if g.is_null() {
        return Ok(None);
    }
    let arr = g["multipliers"]
        .as_array()
        .ok_or_else(|| format!("{}: grind.spin.multipliers missing", spec.name))?;
    let mut multipliers = Vec::new();
    for pm in arr {
        let a = pm.as_array().filter(|a| a.len() == 2).ok_or_else(|| {
            format!(
                "{}: grind.spin.multipliers entries must be [prob, mult]",
                spec.name
            )
        })?;
        let p = a[0]
            .as_f64()
            .ok_or_else(|| format!("{}: spin prob not a number", spec.name))?;
        let m = a[1]
            .as_f64()
            .ok_or_else(|| format!("{}: spin mult not a number", spec.name))?;
        multipliers.push((p, m));
    }
    Ok(Some(kestrel::core::game_select::edge::SpinEv {
        multipliers,
        rake: g["rake"].as_f64().unwrap_or(0.0),
        avg_secs: g["avg_secs"].as_f64().unwrap_or(180.0),
    }))
}

/// build the Tournament EV model (MTT + SNG) from `grind.tournament`:
/// `{base_roi?, fee?, variance?, avg_secs?}` — data, not scraped. `base_roi` is
/// the sim/ICM-seeded net ROI at prior 0 (defaults to `-fee`, fail-closed).
/// Returns `None` when `grind.tournament` is absent. The live field-ICM ROI
/// (from the tournament HUD prize ladder, via `core::icm`) is the next increment.
fn tournament_ev_from_spec_opt(
    spec: &kestrel::connectors::connector::ConnectorSpec,
) -> Result<Option<kestrel::core::game_select::edge::TournamentEv>, String> {
    let g = &spec.raw["grind"]["tournament"];
    if g.is_null() {
        return Ok(None);
    }
    let fee = g["fee"].as_f64().unwrap_or(0.0);
    Ok(Some(kestrel::core::game_select::edge::TournamentEv {
        base_roi: g["base_roi"].as_f64().unwrap_or(-fee),
        variance: g["variance"].as_f64().unwrap_or(1.0),
        avg_secs: g["avg_secs"].as_f64().unwrap_or(1800.0),
    }))
}

/// Build the per-format bankroll `PolicyBook` from the global `default` policy.
/// A format with no override gates exactly as `default`; per-format policies are
/// registered here as each format ships. SNG (Phase 2a) uses the signed-off
/// spin risk appetite (Kelly 0.25 / 2% cap) and inherits the global floor +
/// absolute buy-in ceiling from `default`.
fn policies_from(
    default: kestrel::core::game_select::bankroll::BankrollPolicy,
) -> kestrel::core::game_select::bankroll::PolicyBook {
    use kestrel::connectors::grind::policy::{DEFAULT_SNG_KELLY, DEFAULT_SNG_MAX_BUYIN_FRAC};
    use kestrel::core::game_select::candidate::Format;
    let sng = kestrel::core::game_select::bankroll::BankrollPolicy {
        kelly_fraction: DEFAULT_SNG_KELLY,
        max_buyin_frac: DEFAULT_SNG_MAX_BUYIN_FRAC,
        ..default
    };
    kestrel::core::game_select::bankroll::PolicyBook::new(default).with(Format::Sng, sng)
}

/// build the single-table SNG EV model from `grind.sng`:
/// `{variance_floor?, avg_secs?}` — data, not scraped. The ICM ladder EV reads
/// the prize ladder + seats from each candidate (scanned into `extra` by
/// `sng_economics`), so only the variance floor + typical duration are config
/// here. Returns `None` when `grind.sng` is absent (SNG then falls back to the
/// generic fail-closed `TournamentEv` seed, if `grind.tournament` is configured).
fn sng_ev_from_spec_opt(
    spec: &kestrel::connectors::connector::ConnectorSpec,
) -> Result<Option<kestrel::core::game_select::edge::SngEv>, String> {
    let g = &spec.raw["grind"]["sng"];
    if g.is_null() {
        return Ok(None);
    }
    Ok(Some(kestrel::core::game_select::edge::SngEv {
        variance_floor: g["variance_floor"].as_f64().unwrap_or(0.0).max(0.0),
        avg_secs: g["avg_secs"].as_f64().unwrap_or(600.0),
    }))
}

/// one `Outcome` as a JSON line for the `grind` CLI.
fn outcome_json(o: &kestrel::connectors::grind::director::Outcome) -> String {
    use kestrel::connectors::grind::director::Outcome::*;
    match o {
        WouldEnter { name, buyin } => {
            serde_json::json!({"outcome": "would_enter", "name": name, "buyin": buyin}).to_string()
        }
        Idle => serde_json::json!({"outcome": "idle"}).to_string(),
        Halted { reason } => serde_json::json!({"outcome": "halted", "reason": reason}).to_string(),
    }
}

/// one `LiveOutcome` as a JSON line for `grind --live`.
fn live_outcome_json(o: &kestrel::connectors::grind::director::LiveOutcome) -> String {
    use kestrel::connectors::grind::director::LiveOutcome::*;
    match o {
        Entered { name, buyin, net } => {
            serde_json::json!({"outcome": "entered", "name": name, "buyin": buyin, "net": net})
                .to_string()
        }
        Idle => serde_json::json!({"outcome": "idle"}).to_string(),
        Halted { reason } => serde_json::json!({"outcome": "halted", "reason": reason}).to_string(),
    }
}

/// print each `LiveOutcome` as a JSON line; exit non-zero on any `Halted`.
fn report_live(
    outcomes: &[kestrel::connectors::grind::director::LiveOutcome],
) -> Result<i32, String> {
    use kestrel::connectors::grind::director::LiveOutcome;
    let mut halted = false;
    for o in outcomes {
        println!("{}", live_outcome_json(o));
        if matches!(o, LiveOutcome::Halted { .. }) {
            halted = true;
        }
    }
    let _ = std::io::stdout().flush();
    Ok(if halted { 1 } else { 0 })
}

/// kestreld check CONNECTOR, and kestreld play CONNECTOR ...: a session against a platform
fn connector_command(args: &[String]) -> Result<i32, String> {
    if args.len() < 3 {
        return Ok(usage());
    }
    let (cmd, file) = (args[1].as_str(), args[2].as_str());
    let r = (|| -> Result<i32, String> {
        let spec = load_connector(file)?;
        if cmd == "check" {
            println!(
                "{}: ok (codec {}, {} players, blinds {}, stack {})",
                spec.name, spec.codec, spec.players, spec.big, spec.stack
            );
            for h in &spec.hosts {
                println!("  talks to   {h}");
            }
            for e in &spec.env {
                println!("  reads env  {e}");
            }
            return Ok(0);
        }
        if cmd == "grind" {
            use kestrel::connectors::connector::make_transport_mode;
            use kestrel::connectors::desktop::RunMode;
            use kestrel::connectors::grind::cli::parse_grind_args;
            use kestrel::connectors::grind::director::{
                run_dry, run_live, Breaker, DirectorCfg, Outcome,
            };
            use kestrel::connectors::grind::ledger::GameLedger;
            use kestrel::connectors::grind::play::{resolve_seat_routes, seat_play_leave};
            use kestrel::connectors::grind::policy::{
                resolve_live_policies, resolve_prior_n, GrindRiskPolicy,
            };
            use kestrel::connectors::grind::scan::LobbyCfg;
            use kestrel::core::game_select::bankroll::{Balance, BankrollPolicy};
            use kestrel::core::game_select::candidate::{Format, GameCandidate};
            use kestrel::core::game_select::edge::EdgeBook;

            let ga = parse_grind_args(&args[1..])?;

            // Per-format EV models (owned here so the EdgeBook can borrow them): spins
            // and/or tournaments (MTT + SNG), whichever the connector configures.
            let spin = spin_ev_from_spec_opt(&spec)?;
            let tourney = tournament_ev_from_spec_opt(&spec)?;
            let sng = sng_ev_from_spec_opt(&spec)?;
            let mut edges = EdgeBook::new();
            if let Some(ref s_) = spin {
                edges = edges.with(Format::Spin, s_);
            }
            if let Some(ref t_) = tourney {
                edges = edges.with(Format::Mtt, t_).with(Format::Sng, t_);
            }
            // SNG priced by the single-table ICM ladder model when configured; it
            // OVERRIDES the generic tournament seed for Format::Sng (MTT keeps the
            // seed until its own field-ICM model ships).
            if let Some(ref sng_) = sng {
                edges = edges.with(Format::Sng, sng_);
            }
            if edges.is_empty() {
                return Err(format!(
                    "{}: grind needs grind.spin, grind.sng and/or grind.tournament EV config",
                    spec.name
                ));
            }

            // Money arming: `--live --arm` performs real seat/play/leave; `--live`
            // alone (and `--dry-run`) commit nothing — the transport runs in a mode
            // that suppresses commits, so money never fires without the explicit flag.
            let armed = ga.live && ga.arm;
            let mode = if armed {
                RunMode::Live
            } else {
                RunMode::DryRun
            };
            let mut transport = make_transport_mode(&spec, mode)?;
            let db_path = ga
                .db
                .clone()
                .unwrap_or_else(|| s(&data_dir().join("kestrel.db")));
            let store = Store::open(&db_path)?;
            let ledger = GameLedger { store: &store };

            // Bankroll gate + session risk: conservative real-money defaults for live
            // (overridable by --flag or KESTREL_* env; see resolve_live_policies), permissive
            // for the no-money dry-run.
            let (policy, risk) = if ga.live {
                resolve_live_policies(&ga)
            } else {
                (
                    BankrollPolicy {
                        floor: ga.floor,
                        ..Default::default()
                    },
                    GrindRiskPolicy::default(),
                )
            };
            let cfg = DirectorCfg {
                lobby: LobbyCfg {
                    rows_per_page: 1,
                    max_pages: 8,
                    action_budget: 64,
                },
                policy,
                // per-format bankroll policies (default = the global `policy`);
                // the SNG policy is registered in `policies_from` once SNG ships.
                policies: policies_from(policy),
                breaker: Breaker {
                    max_cycles: ga.max_cycles,
                    max_session_secs: 3600,
                },
                edges,
                risk,
                prior_n: resolve_prior_n(),
            };
            let start = std::time::Instant::now();
            let clock = move || start.elapsed().as_secs();
            let read_balance = |t: &mut dyn kestrel::connectors::connector::Transport| -> Balance {
                read_balance_via_state(t)
            };

            if ga.live {
                if !armed {
                    // fail-safe loop-proof: logs the intent for a pick, then Halts BEFORE
                    // any buy-in. Real money requires `--arm` + `--model`/`--pack`.
                    eprintln!(
                        "grind --live is NOT armed: this run logs intents and halts before any \
                         buy-in (no money). To play for real add --arm with --model <9-max folder> \
                         and --pack <data pack>."
                    );
                    eprintln!(
                        "  risk limits (conservative defaults; override by flag): floor ${:.2}, \
                         max buy-in ${:.2}, stop-loss ${:.2}, session entry cap {}, take-profit {}",
                        cfg.policy.floor,
                        cfg.policy.max_buyin_abs,
                        cfg.risk.stop_loss,
                        cfg.risk.max_entries,
                        cfg.risk
                            .take_profit
                            .map_or("off".to_string(), |v| format!("${v:.2}"))
                    );
                    let play_entry = |_t: &mut dyn kestrel::connectors::connector::Transport,
                                      c: &GameCandidate|
                     -> Result<(), String> {
                        Err(format!(
                            "'{}' not played: grind --live is unarmed (add --arm to buy in for real)",
                            c.name
                        ))
                    };
                    let outcomes = run_live(
                        &mut *transport,
                        &cfg,
                        &ledger,
                        play_entry,
                        read_balance,
                        &clock,
                    )?;
                    return report_live(&outcomes);
                }

                // ARMED real-money play: structured connector + 9-max model + pack +
                // the operate half's seat/leave routes are all required (fail-closed).
                if spec.codec != "structured" {
                    return Err("grind --live --arm needs a structured connector".into());
                }
                let model = ga
                    .model
                    .clone()
                    .ok_or("grind --live --arm needs --model <9-max model folder>")?;
                let pack = ga
                    .pack
                    .clone()
                    .ok_or("grind --live --arm needs --pack <data pack>")?;
                let seat_routes = resolve_seat_routes(&spec.raw)?;
                buckets_init(Path::new(&pack))?;
                let net = Net::load(&model)?;
                let base_out = s(&data_dir().join("grind-live"));
                let entry_no = std::cell::Cell::new(0u32);
                // one entry = seat (buy-in) → one tournament/spin → leave, each entry in
                // its own out_dir so repeated cycles never clobber a prior hands log.
                let play_entry = |t: &mut dyn kestrel::connectors::connector::Transport,
                                  c: &GameCandidate|
                 -> Result<(), String> {
                    seat_play_leave(t, c, &seat_routes, |cand| {
                        let n = entry_no.get();
                        entry_no.set(n + 1);
                        let plan = SessionPlan {
                            hands: 2000,
                            out_dir: format!("{base_out}/{}-{}", cand.format.tag(), n),
                            tournaments: 1,
                            model: model.clone(),
                            solver: "none".into(),
                            ..SessionPlan::default()
                        };
                        run_ninemax_session(&spec, &plan, &net, None, None, None).map(|_| ())
                    })
                };
                let outcomes = run_live(
                    &mut *transport,
                    &cfg,
                    &ledger,
                    play_entry,
                    read_balance,
                    &clock,
                )?;
                return report_live(&outcomes);
            }

            let outcomes = run_dry(&mut *transport, &cfg, &ledger, read_balance, &clock)?;
            let mut halted = false;
            for o in &outcomes {
                println!("{}", outcome_json(o));
                if matches!(o, Outcome::Halted { .. }) {
                    halted = true;
                }
            }
            let _ = std::io::stdout().flush();
            return Ok(if halted { 1 } else { 0 });
        }
        if cmd != "play" {
            return Ok(usage());
        }
        let mut plan = SessionPlan::default();
        let mut pack = default_pack(true);
        let (mut iters, mut samples) = (500, 1024);
        let mut db_path = s(&data_dir().join("kestrel.db"));
        let mut ts = TexasSolverConfig::default();
        let mut resolve_floor = true;
        let mut short_bb = ServeOptions::default().hu_short_bb;
        let mut gadget: Option<u8> = None; // the engine's default unless given
        let mut salt: Option<u64> = None; // the off-tree mappings' salt: random unless fixed (to reproduce a session)
        let mut k = 3;
        while k + 1 < args.len() {
            let (a, v) = (args[k].as_str(), args[k + 1].clone());
            match a {
                "--hands" => plan.hands = stoi(&v)?,
                "--out" => plan.out_dir = v,
                "--pack" => pack = v,
                "--seed" => plan.seed = stoull(&v)?,
                "--salt" => salt = Some(stoull(&v)?),
                "--max-errors" => plan.max_errors = stoi(&v)?,
                "--model" => plan.model = v,
                "--tournaments" => plan.tournaments = stoi(&v)?,
                "--solver" => plan.solver = v,
                "--resolve-iters" => iters = stoi(&v)?,
                "--resolve-floor" => resolve_floor = v == "on" || v == "1" || v == "true",
                "--hu-short-bb" => short_bb = stoi(&v)?.max(0) as i64,
                "--resolve-gadget" => {
                    gadget = Some(match v.as_str() {
                        "br" => 0,
                        "blueprint" => 1,
                        "none" => 2,
                        _ => return Err(format!("--resolve-gadget {v}: br, blueprint or none")),
                    })
                }
                "--observe" => plan.observe = v == "on" || v == "1" || v == "true",
                "--search-samples" => samples = stoi(&v)?.clamp(1024, 4096),
                "--collude" => {
                    if v != "none" && v != "concede" {
                        return Ok(usage());
                    }
                    plan.collude_concede = v == "concede";
                }
                "--db" => db_path = if v == "off" { String::new() } else { v },
                "--texassolver" => ts.bin = v,
                "--texassolver-resources" => ts.resources = v,
                _ => return Ok(usage()),
            }
            k += 2;
        }
        if plan.out_dir.is_empty() {
            return Ok(usage());
        }
        // a connector pinned to reads can only advise: say so instead of staying silent
        plan.observe = observe_requested(&spec.raw, plan.observe);
        let opponents = OpponentBook::new(&format!("{}/opponents.json", plan.out_dir));
        if !db_path.is_empty() {
            match Store::open(&db_path) {
                Ok(st) => {
                    let st = Arc::new(st);
                    opponents.set_store(Some(st.clone()));
                    plan.store = Some(st);
                }
                Err(e) => eprintln!("kestreld: {e}; continuing with files only"),
            }
        }
        let mut plan = SessionPlan {
            opponents: Some(&opponents),
            ..plan
        };
        // SAFETY: the handler only stores to an atomic
        unsafe {
            signal(2, on_signal);
            signal(15, on_signal);
        }
        let stop = Arc::new(AtomicBool::new(false));
        {
            let stop = stop.clone();
            std::thread::spawn(move || loop {
                if STOP.load(Ordering::Relaxed) {
                    stop.store(true, Ordering::Relaxed);
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            });
        }
        let (mut n, mut total) = (0, 0.0);
        let mut progress = |h: &Value| {
            total += h["result_bb"].as_f64().unwrap_or(0.0);
            n += 1;
            if n % 50 == 0 {
                println!("{n} hands, {:+.1} bb/100 so far", total / n as f64 * 100.0);
                let _ = std::io::stdout().flush();
            }
        };
        if spec.codec == "structured" {
            // a 2-9 handed table: --model is a 9-max model folder (net.json, net.bin)
            if plan.model.starts_with("hu-blueprint") {
                return Err("this connector needs --model <9-max model folder>".into());
            }
            if !["none", "search", "search-robust", "search-exploit"]
                .contains(&plan.solver.as_str())
            {
                return Err(
                    "9-max tables take --solver none, search, search-robust or search-exploit"
                        .into(),
                );
            }
            if plan.solver != "none" {
                plan.search_samples = samples;
                plan.search_robust = plan.solver == "search-robust";
                plan.search_exploit = plan.solver == "search-exploit";
            }
            buckets_init(Path::new(&pack))?;
            let net = Net::load(&plan.model)?;
            let on_event: OnEvent = Arc::new(|e: Value| {
                if e["type"] == "replay_error" {
                    eprintln!(
                        "hand {}: could not replay: {}",
                        e["hand"],
                        e["error"].as_str().unwrap_or("")
                    );
                }
                if e["type"] == "tournament" {
                    println!("tournament {}: place {}", e["tournaments"], e["place"]);
                    let _ = std::io::stdout().flush();
                }
                if e["type"] == "decision" && e["observe"] == true {
                    println!("{}", advice_line(&e));
                    let _ = std::io::stdout().flush();
                }
                if e["type"] == "waiting" {
                    let why = e["reason"].as_str().unwrap_or("");
                    println!("WAITING (no new advice): {why}");
                    let _ = std::io::stdout().flush();
                }
            });
            let sum = run_ninemax_session(
                &spec,
                &plan,
                &net,
                Some(&mut progress),
                Some(stop),
                Some(on_event),
            )?;
            opponents.flush();
            println!("{}", sum.to_json());
            return Ok(0);
        }
        // the connector's stack fixes the depth: at or below --hu-short-bb the default plays a short pack (recorded
        // under that pack's name, so results never pool two depths under one name)
        plan.model = hu_model_for(
            &pack,
            short_bb,
            &plan.model,
            spec.stack * 100 / spec.big.max(1),
        );
        let Some((_, hu_dir, _)) = hu_packs(&pack)
            .into_iter()
            .find(|p| p.0 == plan.model && p.2)
        else {
            return Err(format!("model {} cannot play this connector", plan.model));
        };
        plan.label = pack_label(&plan.model, &pack).unwrap_or_default();
        if plan.solver == "texassolver" {
            ts.usable()?;
        }
        if !["none", "kestrel-river", "texassolver"].contains(&plan.solver.as_str()) {
            return Err(format!("solver {} is not available", plan.solver));
        }
        let mut engine = HUBlueprint::new(&hu_dir, 0.05, 0.9, None)?;
        if let Some(x) = salt {
            engine.set_salt(x);
        }
        if plan.solver == "kestrel-river" {
            engine.set_resolve(iters, 0.02);
            engine.set_resolve_floor(resolve_floor);
            if let Some(g) = gadget {
                engine.set_resolve_gadget(g);
            }
        }
        if plan.solver == "texassolver" {
            engine.set_texassolver(ts);
        }
        let engine = std::sync::Mutex::new(engine);
        let sum = run_session(&spec, &plan, &engine, Some(&mut progress), Some(stop), None)?;
        opponents.flush();
        println!("{}", sum.to_json());
        Ok(0)
    })();
    r.or_else(|e| {
        eprintln!("kestreld: {e}");
        Ok(1)
    })
}

fn run(args: &[String]) -> Result<i32, String> {
    if args.len() == 1 {
        return launch();
    }
    match args[1].as_str() {
        "start" => {
            // the desktop app's server: as a double-click, without opening the browser
            let o = defaults()?;
            Ok(serve_or_report(&o))
        }
        "luck" => luck_command(args),
        "models" => models_command(args),
        "connectors" => connectors_command(args),
        "list" => Ok(list_command(args)),
        "db" => db_command(args),
        "serve" => serve_command(args),
        "gossip" => gossip_command(args),
        _ => connector_command(args),
    }
}

/// kestreld gossip key FILE: the fleet key, made once and copied to every Kestrel in the fleet
fn gossip_command(args: &[String]) -> Result<i32, String> {
    if args.len() != 4 || args[2] != "key" {
        return Ok(usage());
    }
    let file = &args[3];
    let existed = Path::new(file).exists();
    kestrel::connectors::server::secret_file(file)?;
    println!(
        "{} {file} (readable by you only): copy it to every Kestrel in the fleet, and start each with --gossip-key",
        if existed { "kept" } else { "made" }
    );
    Ok(0)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let code = run(&args).unwrap_or_else(|e| {
        eprintln!("kestreld: {e}");
        1
    });
    let _ = std::io::stdout().flush();
    std::process::exit(code);
}
