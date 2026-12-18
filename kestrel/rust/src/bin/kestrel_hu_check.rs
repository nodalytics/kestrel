//! Heads-up engine checks that the parity vectors cannot see, as tools/hu_check.cpp:
//!  1. an off-tree bet keeps one mapping for the whole hand with deterministic=false (production);
//!  2. the TexasSolver spot's effective stack is the smaller of the two players' (a stand-in console_solver records
//!     the input script Kestrel writes; unix only);
//!  3. the defence floor on re-solved river spots can be switched off (set_resolve_floor), and is on by default.
//!
//! Usage: kestrel_hu_check --pack PACK_DIR [--resolve-iters N]   (100 by default; ctest runs 30)

use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;
use std::time::Instant;

use serde_json::Value;

use kestrel::connectors::codec_acpc::{spot, Game};
use kestrel::core::cfmt;
use kestrel::core::headsup::{HUAnswer, HUBlueprint};
#[cfg(unix)]
use kestrel::core::texassolver::TexasSolverConfig;

struct Checks {
    failures: i32,
    t0: Instant,
}

impl Checks {
    fn check(&mut self, ok: bool, what: &str) {
        println!(
            "  {:<4} {what}  [{:.1}s]",
            if ok { "ok" } else { "FAIL" },
            self.t0.elapsed().as_secs_f64()
        );
        let _ = std::io::stdout().flush();
        self.failures += i32::from(!ok);
    }
}

/// as the C++'s ostream writes it (doubles as %g)
fn describe(a: &HUAnswer) -> String {
    let mut o = format!("node {} bucket {} strategy", a.node, a.bucket);
    for v in &a.strategy {
        o += &format!(" {}", cfmt("%g", *v));
    }
    o += " options";
    for x in &a.options {
        o += &format!(" {}:{}:{}", x.kind as char, x.to, cfmt("%g", x.prob));
    }
    o
}

fn deck() -> Vec<String> {
    let mut d = vec![];
    for r in "23456789TJQKA".chars() {
        for s in "cdhs".chars() {
            d.push(format!("{r}{s}"));
        }
    }
    d
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|x| x.as_str().unwrap_or("").to_string())
        .collect()
}

fn run() -> Result<i32, String> {
    let args: Vec<String> = std::env::args().collect();
    let mut pack = String::new();
    let mut resolve_iters = 100;
    let mut k = 1;
    while k + 1 < args.len() {
        match args[k].as_str() {
            "--pack" => pack = args[k + 1].clone(),
            "--resolve-iters" => resolve_iters = args[k + 1].trim().parse().unwrap_or(0), // atoi
            _ => {}
        }
        k += 2;
    }
    if pack.is_empty() {
        eprintln!("usage: kestrel_hu_check --pack PACK_DIR [--resolve-iters N]");
        return Ok(2);
    }
    let mut c = Checks {
        failures: 0,
        t0: Instant::now(),
    };
    let g = Game::default();
    let board: Vec<String> = ["7h", "4s", "4h", "Td"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let kd8h = vec!["Kd".to_string(), "8h".to_string()];
    let pack = Path::new(&pack);

    // 1. off-tree bet mappings, replayed with deterministic=false
    println!("off-tree mappings, deterministic=false:");
    {
        let mut bp = HUBlueprint::new(pack, 0.05, 0.9, None)?;
        let (mut unstable, mut spots, mut varied) = (0, 0, 0);
        let mut first_bad = String::new();
        let d = deck();
        for x in (230..=1900).step_by(30) {
            // the opponent's flop bet, off the tree's sizes for most x
            let action = format!("b200c/kb{x}c/");
            let Some(sp) = spot(&action, 0, &kd8h, &board, &g)? else {
                continue;
            };
            spots += 1;
            let want = describe(&bp.decide(&sp, false, 50));
            let mut same = true;
            for _ in 0..25 {
                let got = describe(&bp.decide(&sp, false, 50));
                if got != want {
                    same = false;
                    if first_bad.is_empty() {
                        first_bad = format!("{action}: {want}  vs  {got}");
                    }
                    break;
                }
            }
            unstable += i32::from(!same);
            // other hands with the same betting: the mapping is still drawn, not fixed (some x land on two nodes)
            let mut nodes = BTreeSet::new();
            for h in 0..40 {
                let (a, b) = (d[h].clone(), d[51 - h].clone());
                if board.contains(&a) || board.contains(&b) {
                    continue;
                }
                if let Some(o) = spot(&action, 0, &[a, b], &board, &g)? {
                    nodes.insert(bp.decide(&o, false, 50).node);
                }
            }
            varied += i32::from(nodes.len() > 1);
        }
        c.check(
            unstable == 0,
            &format!(
                "the same hand replayed 26 times decides from the same node with the same options ({} of {spots} bet \
                 sizes stable){}",
                spots - unstable,
                if first_bad.is_empty() { String::new() } else { format!("\n         first: {first_bad}") }
            ),
        );
        c.check(
            varied > 0,
            &format!("across hands the mapping is still randomised ({varied} bet sizes reach two or more nodes)"),
        );
    }

    #[cfg(unix)]
    {
        // 2. the TexasSolver effective stack: a stand-in solver copies Kestrel's input script and fails
        use std::os::unix::fs::PermissionsExt;
        println!("TexasSolver effective stack:");
        let dir = std::env::temp_dir().join(format!("kestrel-hu-check-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("res").join("compairer")).map_err(|e| e.to_string())?;
        std::fs::write(
            dir.join("res")
                .join("compairer")
                .join("card5_dic_sorted.txt"),
            "\n",
        )
        .map_err(|e| e.to_string())?;
        let (bin, capture) = (dir.join("console_solver"), dir.join("captured.txt"));
        std::fs::write(
            &bin,
            format!("#!/bin/sh\ncp \"$2\" '{}'\nexit 1\n", capture.display()),
        )
        .map_err(|e| e.to_string())?;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
        let mut bp = HUBlueprint::new(pack, 0.05, 0.9, None)?;
        bp.set_texassolver(TexasSolverConfig {
            bin: bin.display().to_string(),
            resources: dir.join("res").display().to_string(),
            timeout_s: 10,
            ..Default::default()
        });
        let effective = || {
            let text = std::fs::read_to_string(&capture).unwrap_or_default();
            let mut eff = String::new();
            for line in text.lines() {
                if let Some(r) = line.strip_prefix("set_effective_stack ") {
                    eff = r.to_string();
                }
            }
            eff
        };
        let mut sp = spot("b200c/kk/", 0, &kd8h, &board, &g)?.ok_or("b200c/kk/ is not our turn")?;
        // unequal stacks (a cash table after earlier hands): we have 19,800 behind, the opponent 4,800
        sp.their_stack = 4800;
        bp.decide(&sp, false, 50);
        let eff = effective();
        c.check(
            eff == "96",
            &format!("set_effective_stack is min(19800, 4800) / 50 = 96 (got '{eff}')"),
        );
        // equal stacks: unchanged
        sp.their_stack = sp.my_stack;
        let _ = std::fs::remove_file(&capture);
        bp.decide(&sp, true, 50);
        let eff = effective();
        c.check(
            eff == "396",
            &format!("equal stacks: set_effective_stack 19800 / 50 = 396 (got '{eff}')"),
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 3. the defence floor on re-solved river spots: on by default, off with set_resolve_floor(false)
    println!("defence floor on re-solved spots ({resolve_iters} iterations):");
    {
        let file = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../testdata/vectors_headsup_floor.json"
        );
        let text = std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
        let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        // one engine: a spot is re-solved once (cached by its river history) and decided with the floor on, then off
        let mut bp = HUBlueprint::new(pack, 0.05, 0.9, None)?;
        bp.set_resolve(resolve_iters, 0.02);
        c.check(bp.resolve_floor(), "the floor is on in a new engine");
        let (mut resolved, mut floored_on, mut floored_off, mut tried) = (0, 0, 0, 0);
        for cs in v["cases"].as_array().into_iter().flatten() {
            if cs["board"].as_array().map_or(0, Vec::len) != 5
                || cs["legal"]["facing"] != Value::Bool(true)
            {
                continue;
            }
            let pos = cs["pos"].as_i64().unwrap_or(0) as i32;
            let Some(sp) = spot(
                cs["action"].as_str().unwrap_or(""),
                pos,
                &strings(&cs["hole"]),
                &strings(&cs["board"]),
                &g,
            )?
            else {
                continue;
            };
            bp.set_resolve_floor(true);
            let a = bp.decide(&sp, true, 50);
            bp.set_resolve_floor(false);
            let b = bp.decide(&sp, true, 50);
            if !a.resolved {
                continue;
            }
            resolved += 1;
            floored_on += i32::from(a.floored);
            floored_off += i32::from(b.resolved && b.floored);
            tried += 1;
            if tried >= 40 {
                break;
            }
        }
        c.check(
            floored_on > 0,
            &format!("floor on (default): {floored_on} of {resolved} re-solved spots floored"),
        );
        c.check(
            floored_off == 0,
            &format!("floor off: {floored_off} re-solved spots floored"),
        );
    }
    println!("{}", if c.failures > 0 { "FAIL" } else { "PASS" });
    Ok(if c.failures > 0 { 1 } else { 0 })
}

fn main() {
    let code = run().unwrap_or_else(|e| {
        eprintln!("kestrel_hu_check: {e}");
        1
    });
    std::process::exit(code);
}
