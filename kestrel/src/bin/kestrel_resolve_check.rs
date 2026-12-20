//! kestrel_resolve_check --vectors FILE --run DIR [--abs DIR] [--iters 500]: Kestrel's safe river re-solve against
//! the Python bot's (libresolve) on the same logged river decisions (research/scripts/kestrel_hu_vectors.py
//! --resolve). As tools/resolve_check.cpp: the re-solved strategy at our hand, action by action, within 5e-3.

use std::io::Write;
use std::path::Path;
use std::time::Instant;

use serde_json::Value;

use kestrel::connectors::codec_acpc::{spot, Game};
use kestrel::core::cfmt;
use kestrel::core::headsup::HUBlueprint;
use kestrel::core::texassolver::TexasSolverConfig;

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|x| x.as_str().unwrap_or("").to_string())
        .collect()
}

fn run() -> Result<i32, String> {
    let args: Vec<String> = std::env::args().collect();
    let (mut vectors, mut run, mut abs, mut ts_bin, mut ts_res) = (
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
    );
    let (mut iters, mut limit) = (500, 1i32 << 30);
    let mut secs = 0.0;
    let mut k = 1;
    while k + 1 < args.len() {
        let (a, v) = (args[k].as_str(), args[k + 1].clone());
        let int = |v: &str| v.trim().parse::<i32>().map_err(|_| "stoi".to_string());
        match a {
            "--vectors" => vectors = v,
            "--run" => run = v,
            "--abs" => abs = v,
            "--iters" => iters = int(&v)?,
            "--limit" => limit = int(&v)?,
            "--texassolver" => ts_bin = v,
            "--resources" => ts_res = v,
            _ => {}
        }
        k += 2;
    }
    if vectors.is_empty() || run.is_empty() {
        eprintln!("usage: kestrel_resolve_check --vectors FILE --run DIR [--abs DIR] [--iters N]");
        return Ok(2);
    }
    let text = std::fs::read_to_string(&vectors).map_err(|e| format!("{vectors}: {e}"))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let abs_path = (!abs.is_empty()).then(|| Path::new(&abs));
    let mut bp = HUBlueprint::new(Path::new(&run), 0.05, 0.0, abs_path)?;
    if ts_bin.is_empty() {
        bp.set_resolve(iters, 0.02);
    } else {
        let c = TexasSolverConfig {
            bin: ts_bin,
            resources: ts_res,
            threads: 1,
            ..Default::default()
        };
        if let Err(why) = c.usable() {
            eprintln!("{why}");
            return Ok(2);
        }
        bp.set_texassolver(c);
    }
    let g = Game::default();
    let (mut cases, mut resolved, mut bad, mut skipped) = (0, 0, 0, 0);
    let mut worst = 0.0f64;
    // every re-solved strategy's exact bits, hashed: a change that should not move the solve must keep this
    let mut fp = 0xcbf2_9ce4_8422_2325u64;
    for c in v["cases"].as_array().into_iter().flatten() {
        if c["resolve"].is_null() || cases >= limit {
            continue;
        }
        let action = c["action"].as_str().unwrap_or("");
        let pos = c["pos"].as_i64().unwrap_or(0) as i32;
        let Some(sp) = spot(action, pos, &strings(&c["hole"]), &strings(&c["board"]), &g)? else {
            skipped += 1;
            continue;
        };
        cases += 1;
        let t0 = Instant::now();
        let ans = bp.decide(&sp, true, 50);
        secs += t0.elapsed().as_secs_f64();
        if !ans.resolved {
            bad += 1;
            println!("not re-solved: {action}");
            continue;
        }
        resolved += 1;
        for x in &ans.strategy {
            fp = (fp ^ x.to_bits()).wrapping_mul(0x100_0000_01b3);
        }
        let mut e = 0.0f64;
        if let Some(m) = c["resolve"].as_object() {
            // TexasSolver: probabilities by action name
            for (name, p) in m {
                let mut got = 0.0;
                for o in &ans.options {
                    if o.label == format!("texassolver {name}") {
                        got = o.prob;
                    }
                }
                e = e.max((got - p.as_f64().unwrap_or(0.0)).abs());
            }
        } else {
            for (a, w) in c["resolve"].as_array().into_iter().flatten().enumerate() {
                if a < ans.strategy.len() {
                    e = e.max((ans.strategy[a] - w.as_f64().unwrap_or(0.0)).abs());
                }
            }
        }
        worst = worst.max(e);
        if e > 5e-3 {
            bad += 1;
            println!("differs by {e:.4}: {action}");
        }
        if cases % 20 == 0 {
            println!("{cases} cases, worst {}", cfmt("%.2e", worst));
            let _ = std::io::stdout().flush();
        }
    }
    println!(
        "{cases} decisions, {resolved} re-solved, {bad} differ by more than 5e-3, worst difference {}{}",
        cfmt("%.2e", worst),
        if skipped > 0 { " (some skipped)" } else { "" }
    );
    println!("fingerprint {fp:016x}");
    println!(
        "mean {:.2} s per decision",
        if cases > 0 { secs / cases as f64 } else { 0.0 }
    );
    println!("{}", if bad > 0 { "FAIL" } else { "PASS" });
    Ok(if bad > 0 { 1 } else { 0 })
}

fn main() {
    let code = run().unwrap_or_else(|e| {
        eprintln!("kestrel_resolve_check: {e}");
        1
    });
    std::process::exit(code);
}
