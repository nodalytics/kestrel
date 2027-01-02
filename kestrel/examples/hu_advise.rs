//! Kestrel's heads-up engine as a line server, so tools outside Rust (research's LBR) play exactly what kestreld plays.
//! hu_advise --pack DIR [--solver none|kestrel-river] [--resolve-iters 500] [--resolve-floor on|off]
//!           [--resolve-gadget br|blueprint|none] [--salt N] [--big 100] [--stack 20000]
//! In: {"action": ACPC (b = street total), "pos": 0 big blind | 1 button, "board": [..], "holes": [[c, c], ..]}.
//! Out: {"answers": [{"on_tree", "node", "resolved", "floored", "strategy", "options": [[kind, to, p]]}]}, a line each.

use std::io::{BufRead, Write};
use std::path::Path;

use kestrel::connectors::codec_acpc::{spot, Game};
use kestrel::core::headsup::HUBlueprint;
use serde_json::{json, Value};

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(String::from))
        .collect()
}

fn answer(e: &mut HUBlueprint, g: &Game, r: &Value) -> Result<Value, String> {
    let action = r["action"].as_str().ok_or("no action")?;
    let pos = r["pos"].as_i64().ok_or("no pos")? as i32;
    let board = strs(&r["board"]);
    let mut out = vec![];
    for hole in r["holes"].as_array().ok_or("no holes")? {
        let Some(s) = spot(action, pos, &strs(hole), &board, g)? else {
            return Err(format!("{action}: not position {pos}'s turn"));
        };
        let a = e.decide(&s, false, 0);
        let options: Vec<Value> = a
            .options
            .iter()
            .map(|o| json!([(o.kind as char).to_string(), o.to, o.prob]))
            .collect();
        out.push(json!({"on_tree": a.on_tree, "node": a.node, "resolved": a.resolved, "floored": a.floored,
            "strategy": a.strategy, "options": options}));
    }
    Ok(json!({ "answers": out }))
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let (mut pack, mut solver, mut iters, mut floor) =
        (String::new(), "none".to_string(), 500, true);
    let (mut gadget, mut salt, mut g) = (None, 7u64, Game::default());
    let mut k = 1;
    while k + 1 < args.len() {
        let v = args[k + 1].clone();
        let bad = |what: &str| format!("bad {what}: {v}");
        match args[k].as_str() {
            "--pack" => pack = v,
            "--solver" => solver = v,
            "--resolve-iters" => iters = v.parse().map_err(|_| bad("--resolve-iters"))?,
            "--resolve-floor" => floor = v == "on" || v == "1" || v == "true",
            "--resolve-gadget" => {
                gadget = Some(match v.as_str() {
                    "br" => 0,
                    "blueprint" => 1,
                    "none" => 2,
                    _ => return Err(bad("--resolve-gadget")),
                })
            }
            "--salt" => salt = v.parse().map_err(|_| bad("--salt"))?,
            "--big" => g.big = v.parse().map_err(|_| bad("--big"))?,
            "--stack" => g.stack = v.parse().map_err(|_| bad("--stack"))?,
            a => return Err(format!("unknown argument {a}")),
        }
        k += 2;
    }
    if pack.is_empty() || !["none", "kestrel-river"].contains(&solver.as_str()) {
        return Err("usage: hu_advise --pack DIR [--solver none|kestrel-river] ...".into());
    }
    // as kestreld play builds its engine (purify 0.05, defence floor from 0.9 x pot, range floor 0.02); the salt is
    // fixed so that off-tree mappings repeat across runs
    let mut e = HUBlueprint::new(Path::new(&pack), 0.05, 0.9, None)?;
    e.set_salt(salt);
    if solver == "kestrel-river" {
        e.set_resolve(iters, 0.02);
        e.set_resolve_floor(floor);
        if let Some(x) = gadget {
            e.set_resolve_gadget(x);
        }
    }
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        let reply = serde_json::from_str::<Value>(&line)
            .map_err(|e| e.to_string())
            .and_then(|r| answer(&mut e, &g, &r))
            .unwrap_or_else(|err| json!({ "error": err }));
        writeln!(out, "{reply}").map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
    }
    Ok(())
}
