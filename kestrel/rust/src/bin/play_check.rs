//! `kestreld play` in Rust, for comparing sessions with the C++ on the test platforms: the same arguments, the same
//! files written (hands.jsonl, summary.json, opponents.json, the database), the same summary line printed.
//!   play_check CONNECTOR.yaml --hands N --out DIR [--pack DIR] [--model M] [--seed S] [--salt S] [--max-errors E]
//!              [--tournaments T] [--solver S] [--resolve-iters N] [--resolve-floor on|off] [--search-samples N]
//!              [--db PATH|off] [--texassolver BIN --texassolver-resources DIR]

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use serde_json::Value;

use kestrel::connectors::connector::load_connector;
use kestrel::connectors::opponents::OpponentBook;
use kestrel::connectors::session::{run_ninemax_session, run_session, SessionPlan};
use kestrel::connectors::store::Store;
use kestrel::core::buckets::buckets_init;
use kestrel::core::headsup::HUBlueprint;
use kestrel::core::net::Net;
use kestrel::core::texassolver::TexasSolverConfig;

fn usage() -> ! {
    eprintln!("usage: play_check CONNECTOR --hands N --out DIR [--pack DIR] [--model M] [--seed S] ... (as kestreld play)");
    std::process::exit(2);
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        usage();
    }
    let spec = load_connector(&args[1])?;
    let mut plan = SessionPlan::default();
    let mut pack = "blueprint/pack".to_string();
    let (mut iters, mut samples) = (500, 1024);
    let mut db_path = "kestrel.db".to_string();
    let mut ts = TexasSolverConfig::default();
    let mut resolve_floor = true;
    let mut salt: Option<u64> = None;
    let mut k = 2;
    while k + 1 < args.len() {
        let (a, v) = (args[k].as_str(), args[k + 1].clone());
        let int = |v: &str| {
            v.parse::<i32>()
                .map_err(|_| format!("{a}: {v} is not a number"))
        };
        match a {
            "--hands" => plan.hands = int(&v)?,
            "--out" => plan.out_dir = v,
            "--pack" => pack = v,
            "--seed" => plan.seed = v.parse().map_err(|_| format!("--seed: {v}"))?,
            "--salt" => salt = Some(v.parse().map_err(|_| format!("--salt: {v}"))?),
            "--max-errors" => plan.max_errors = int(&v)?,
            "--model" => plan.model = v,
            "--tournaments" => plan.tournaments = int(&v)?,
            "--solver" => plan.solver = v,
            "--resolve-iters" => iters = int(&v)?,
            "--resolve-floor" => resolve_floor = v == "on" || v == "1" || v == "true",
            "--search-samples" => samples = int(&v)?.clamp(1024, 4096),
            "--db" => db_path = if v == "off" { String::new() } else { v },
            "--texassolver" => ts.bin = v,
            "--texassolver-resources" => ts.resources = v,
            _ => usage(),
        }
        k += 2;
    }
    if plan.out_dir.is_empty() {
        usage();
    }
    let opponents = OpponentBook::new(&format!("{}/opponents.json", plan.out_dir));
    if !db_path.is_empty() {
        match Store::open(&db_path) {
            Ok(s) => {
                let s = Arc::new(s);
                opponents.set_store(Some(s.clone()));
                plan.store = Some(s);
            }
            Err(e) => eprintln!("kestreld: {e}; continuing with files only"),
        }
    }
    let plan = SessionPlan {
        opponents: Some(&opponents),
        ..plan
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (mut n, mut total) = (0, 0.0);
    let mut progress = |h: &Value| {
        total += h["result_bb"].as_f64().unwrap_or(0.0);
        n += 1;
        if n % 50 == 0 {
            println!("{n} hands, {:+.1} bb/100 so far", total / n as f64 * 100.0);
        }
    };
    if spec.codec == "structured" {
        if plan.model == "hu-blueprint" {
            return Err("this connector needs --model <9-max model folder>".into());
        }
        if !["none", "search", "search-robust", "search-exploit"].contains(&plan.solver.as_str()) {
            return Err(
                "9-max tables take --solver none, search, search-robust or search-exploit".into(),
            );
        }
        let mut plan = plan;
        if plan.solver != "none" {
            plan.search_samples = samples;
            plan.search_robust = plan.solver == "search-robust";
            plan.search_exploit = plan.solver == "search-exploit";
        }
        buckets_init(Path::new(&pack))?;
        let net = Net::load(&plan.model)?;
        let on_event: kestrel::connectors::session::OnEvent = Arc::new(|e: Value| {
            if e["type"] == "replay_error" {
                eprintln!(
                    "hand {}: could not replay: {}",
                    e["hand"],
                    e["error"].as_str().unwrap_or("")
                );
            }
            if e["type"] == "tournament" {
                println!("tournament {}: place {}", e["tournaments"], e["place"]);
            }
        });
        let s = run_ninemax_session(
            &spec,
            &plan,
            &net,
            Some(&mut progress),
            Some(stop),
            Some(on_event),
        )?;
        opponents.flush();
        println!("{}", s.to_json());
        return Ok(());
    }
    if plan.model != "hu-blueprint" {
        return Err(format!("model {} cannot play this connector", plan.model));
    }
    if plan.solver == "texassolver" {
        ts.usable()?;
    }
    if !["none", "kestrel-river", "texassolver"].contains(&plan.solver.as_str()) {
        return Err(format!("solver {} is not available", plan.solver));
    }
    let mut engine = HUBlueprint::new(Path::new(&pack), 0.05, 0.9, None)?;
    if let Some(s) = salt {
        engine.set_salt(s);
    }
    if plan.solver == "kestrel-river" {
        engine.set_resolve(iters, 0.02);
        engine.set_resolve_floor(resolve_floor);
    }
    if plan.solver == "texassolver" {
        engine.set_texassolver(ts);
    }
    let s = run_session(
        &spec,
        &plan,
        &mut engine,
        Some(&mut progress),
        Some(stop),
        None,
    )?;
    opponents.flush();
    println!("{}", s.to_json());
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("kestreld: {e}");
        std::process::exit(1);
    }
}
