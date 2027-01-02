//! Heads-up engine checks that the parity vectors cannot see, as tools/hu_check.cpp:
//!  1. an off-tree bet keeps one mapping for the whole hand with deterministic=false (production);
//!  2. the TexasSolver spot's effective stack is the smaller of the two players' (a stand-in console_solver records
//!     the input script Kestrel writes; unix only);
//!  3. the defence floor on re-solved river spots can be switched off (set_resolve_floor), and is on by default;
//!  4. the re-solve's gadget values decide whether it gives back value to the blueprint it re-solves, and a new
//!     engine uses the blueprint's own (mode 1);
//!  5. the defence floor answers alike however many spots and holdings one engine is asked in between (its memo).

mod common;

use std::collections::BTreeSet;

use serde_json::Value;

use common::Checks;
use kestrel::connectors::codec_acpc::{spot, Game};
use kestrel::core::cfmt;
use kestrel::core::headsup::{HUAnswer, HUBlueprint};
#[cfg(unix)]
use kestrel::core::texassolver::TexasSolverConfig;

/// re-solve iterations for the floor check (ctest ran hu_check with --resolve-iters 30)
const RESOLVE_ITERS: i32 = 30;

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

fn board() -> Vec<String> {
    ["7h", "4s", "4h", "Td"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// 1. off-tree bet mappings, replayed with deterministic=false
#[test]
fn off_tree_mapping_is_fixed_for_the_hand() -> Result<(), String> {
    println!("off-tree mappings, deterministic=false:");
    let mut c = Checks::new();
    let g = Game::default();
    let board = board();
    let kd8h = vec!["Kd".to_string(), "8h".to_string()];
    let pack = common::pack();
    let pack = pack.as_path();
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

    c.finish();
    Ok(())
}

/// 2. the TexasSolver effective stack: a stand-in solver copies Kestrel's input script and fails
#[cfg(unix)]
#[test]
fn texassolver_effective_stack_is_the_smaller() -> Result<(), String> {
    println!("TexasSolver effective stack:");
    let mut c = Checks::new();
    let g = Game::default();
    let board = board();
    let kd8h = vec!["Kd".to_string(), "8h".to_string()];
    let pack = common::pack();
    let pack = pack.as_path();
    {
        // 2. the TexasSolver effective stack: a stand-in solver copies Kestrel's input script and fails
        use std::os::unix::fs::PermissionsExt;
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

    c.finish();
    Ok(())
}

/// 3. the defence floor on re-solved river spots: on by default, off with set_resolve_floor(false)
#[test]
fn resolve_floor_is_on_by_default_and_switches_off() -> Result<(), String> {
    println!("defence floor on re-solved spots ({RESOLVE_ITERS} iterations):");
    let mut c = Checks::new();
    let g = Game::default();
    let pack = common::pack();
    let pack = pack.as_path();
    let resolve_iters = RESOLVE_ITERS;
    {
        let file = common::testdata().join("vectors_headsup_floor.json");
        let text =
            std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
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
    c.finish();
    Ok(())
}

/// check 4, the gadget's alternative values: with the opponent's best response to the blueprint (mode 0) the
/// re-solve gives back value against the blueprint itself; with the blueprint's own values (mode 1) it does not.
/// Exact subgame values on the floor vectors' river spots, both seats, no card luck
#[test]
fn blueprint_gadget_values_beat_best_response_values_against_the_blueprint() -> Result<(), String> {
    let mut c = Checks::new();
    let g = Game::default();
    let pack = common::pack();
    let file = common::testdata().join("vectors_headsup_floor.json");
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let mut bp = HUBlueprint::new(pack.as_path(), 0.05, 0.9, None)?;
    c.check(
        bp.resolve_gadget() == 1,
        "a new engine values the gadget by the blueprint (mode 1)",
    );
    // a fixed salt: off-tree bets on the way to a river map by it, and a random one changed the roots valued
    bp.set_salt(7);
    bp.set_resolve(200, 0.02);
    let (mut sum, mut n, mut seen) = ([0.0f64; 2], 0, BTreeSet::new());
    for cs in v["cases"].as_array().into_iter().flatten() {
        let action = cs["action"].as_str().unwrap_or("");
        let streets: Vec<&str> = action.split('/').collect();
        if cs["board"].as_array().map_or(0, Vec::len) != 5 || streets.len() < 4 {
            continue;
        }
        // the river's root: the line before the river, the big blind (ACPC 0) to act
        let pre = streets[..3].join("/") + "/";
        if !seen.insert((pre.clone(), strings(&cs["board"]))) {
            continue;
        }
        let Ok(Some(sp)) = spot(&pre, 0, &strings(&cs["hole"]), &strings(&cs["board"]), &g) else {
            continue;
        };
        let mut got = [[0.0f64; 2]; 2];
        let mut ok = true;
        for mode in 0..2u8 {
            bp.set_resolve_gadget(mode);
            for (k, other) in [false, true].into_iter().enumerate() {
                match bp.river_eval_last(&sp, other, 0.02) {
                    Some((re, blue)) => got[mode as usize][k] = (re - blue) / 100.0,
                    None => ok = false,
                }
            }
        }
        if !ok {
            continue;
        }
        for m in 0..2 {
            sum[m] += got[m][0] + got[m][1];
        }
        n += 2;
        if n >= 24 {
            break;
        }
    }
    let (br, blue) = (sum[0] / n.max(1) as f64, sum[1] / n.max(1) as f64);
    c.check(n >= 12, &format!("{n} river roots valued (12 at least)"));
    c.check(
        blue > br,
        &format!("re-solve minus blueprint, bb a river: blueprint values {blue:+.3}, best-response values {br:+.3}"),
    );
    c.check(
        blue > -0.05,
        &format!("blueprint values do not lose to the blueprint ({blue:+.3} bb a river)"),
    );
    c.finish();
    Ok(())
}

/// check 5: one engine asked every holding at many facing spots in turn (so its floor memo fills and evicts) answers
/// each as a new engine asked only that spot does
#[test]
fn defence_floor_memo_keeps_every_answer() -> Result<(), String> {
    let mut c = Checks::new();
    let g = Game::default();
    let pack = common::pack();
    let pack = pack.as_path();
    let file = common::testdata().join("vectors_headsup_floor.json");
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let mut spots = vec![];
    for cs in v["cases"].as_array().into_iter().flatten() {
        if cs["board"].as_array().map_or(0, Vec::len) < 3
            || cs["legal"]["facing"] != Value::Bool(true)
        {
            continue;
        }
        let pos = cs["pos"].as_i64().unwrap_or(0) as i32;
        let (action, board) = (cs["action"].as_str().unwrap_or(""), strings(&cs["board"]));
        let holes: Vec<Vec<String>> = deck()
            .iter()
            .enumerate()
            .flat_map(|(i, a)| {
                deck()[i + 1..]
                    .iter()
                    .map(|b| vec![a.clone(), b.clone()])
                    .collect::<Vec<_>>()
            })
            .filter(|h| !board.contains(&h[0]) && !board.contains(&h[1]))
            .step_by(37)
            .collect();
        let mut sp = vec![];
        for h in &holes {
            if let Some(s) = spot(action, pos, h, &board, &g)? {
                sp.push(s);
            }
        }
        if !sp.is_empty() {
            spots.push(sp);
        }
        if spots.len() >= 12 {
            break;
        }
    }
    let mut shared = HUBlueprint::new(pack, 0.05, 0.9, None)?;
    let most = spots.iter().map(Vec::len).max().unwrap_or(0);
    let mut got: Vec<Vec<String>> = vec![vec![]; spots.len()];
    for k in 0..most {
        for (sp, g) in spots.iter().zip(got.iter_mut()) {
            if let Some(s) = sp.get(k) {
                g.push(describe(&shared.decide(s, true, 50)));
            }
        }
    }
    let (mut same, mut asked, mut floored) = (0, 0, 0);
    for (j, sp) in spots.iter().enumerate() {
        let mut fresh = HUBlueprint::new(pack, 0.05, 0.9, None)?;
        for (k, s) in sp.iter().enumerate().rev() {
            let a = fresh.decide(s, true, 50);
            floored += i32::from(a.floored);
            same += i32::from(describe(&a) == got[j][k]);
            asked += 1;
        }
    }
    c.check(
        spots.len() > 8,
        &format!("{} facing spots (more than the memo keeps)", spots.len()),
    );
    c.check(
        floored > 0,
        &format!("{floored} of {asked} answers floored"),
    );
    c.check(
        same == asked,
        &format!("{same} of {asked} answers as a new engine gives them"),
    );
    c.finish();
    Ok(())
}
