//! The Rust side of the heads-up checks: decides every spot `kestrel_hu_dump --make` wrote, with its settings, and
//! writes the answers as the C++ does (tools/compare_json.py compares the two).
//!   hu_check --pack DIR --spots SPOTS.json --dump OUT.json [--texassolver BIN --resources DIR]

use std::path::Path;

use serde_json::{json, Value};

use kestrel::core::headsup::{HUAction, HUBlueprint, HUSpot};
use kestrel::core::texassolver::TexasSolverConfig;

fn spot(j: &Value) -> HUSpot {
    let i = |k: &str| j[k].as_i64().unwrap_or(0);
    let b = |k: &str| j[k].as_bool().unwrap_or(false);
    let streets = j["streets"]
        .as_array()
        .map(|v| {
            v.iter()
                .map(|st| {
                    st.as_array()
                        .map(|a| {
                            a.iter()
                                .map(|h| HUAction {
                                    player: h[0].as_i64().unwrap_or(0) as i32,
                                    kind: h[1].as_str().unwrap_or("k").as_bytes()[0],
                                    to: h[2].as_i64().unwrap_or(0),
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                })
                .collect()
        })
        .unwrap_or_default();
    let cards = |k: &str| -> Vec<i32> {
        j[k].as_array()
            .map(|v| v.iter().map(|c| c.as_i64().unwrap_or(0) as i32).collect())
            .unwrap_or_default()
    };
    let hole = cards("hole");
    HUSpot {
        streets,
        me: i("me") as i32,
        hole: [hole[0], hole[1]],
        board: cards("board"),
        min_to: i("min_to"),
        max_to: i("max_to"),
        can_raise: b("can_raise"),
        facing: b("facing"),
        pot: i("pot"),
        my_bet: i("my_bet"),
        their_bet: i("their_bet"),
        my_stack: i("my_stack"),
        their_stack: i("their_stack"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |k: &str| {
        args.iter()
            .position(|a| a == k)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let (Some(pack), Some(spots), Some(out)) = (arg("--pack"), arg("--spots"), arg("--dump"))
    else {
        eprintln!("usage: hu_check --pack DIR --spots SPOTS.json --dump OUT.json");
        std::process::exit(2);
    };
    let pack = Path::new(&pack);
    let mut eng: Vec<HUBlueprint> = [(0.05, 0.9), (0.0, 0.5), (0.15, 0.0), (0.05, 0.9)]
        .iter()
        .map(|&(p, f)| HUBlueprint::new(pack, p, f, None).unwrap_or_else(|e| panic!("{e}")))
        .collect();
    let ts = arg("--texassolver");
    if let Some(bin) = &ts {
        // one thread and few iterations: the solver's own threads would make it vary run to run
        eng[3].set_texassolver(TexasSolverConfig {
            bin: bin.clone(),
            resources: arg("--resources").unwrap_or_default(),
            threads: 1,
            river_iters: 30,
            turn_iters: 10,
            timeout_s: 120,
        });
    }
    let spots: Value =
        serde_json::from_str(&std::fs::read_to_string(&spots).expect("spots")).expect("spots json");
    let mut res = vec![];
    let mut times: Vec<String> = vec![]; // seconds per spot, with --times FILE
    for j in spots.as_array().expect("a list of spots") {
        let c = &j["_cfg"];
        let use_ts = ts.is_some() && c["ts"].as_bool().unwrap_or(false);
        let bp = &mut eng[if use_ts {
            3
        } else {
            c["engine"].as_u64().unwrap_or(0) as usize
        }];
        bp.set_salt(c["salt"].as_u64().unwrap_or(0));
        bp.set_resolve(
            c["resolve"].as_i64().unwrap_or(0) as i32,
            c["min_reach"].as_f64().unwrap_or(0.02),
        );
        bp.set_resolve_floor(c["resolve_floor"].as_bool().unwrap_or(true));
        let t0 = std::time::Instant::now();
        let a = bp.decide(
            &spot(j),
            c["det"].as_bool().unwrap_or(false),
            c["round_to"].as_i64().unwrap_or(0),
        );
        times.push(format!("{:.6}", t0.elapsed().as_secs_f64()));
        let opts: Vec<Value> = a
            .options
            .iter()
            .map(|x| json!([(x.kind as char).to_string(), x.to, x.prob, x.label]))
            .collect();
        res.push(json!({
            "on_tree": a.on_tree, "node": a.node, "bucket": a.bucket, "floored": a.floored,
            "resolved": a.resolved, "strategy": a.strategy, "options": opts,
        }));
    }
    std::fs::write(
        &out,
        serde_json::to_string_pretty(&Value::Array(res.clone())).unwrap() + "\n",
    )
    .expect("write");
    if let Some(f) = arg("--times") {
        std::fs::write(f, times.join("\n") + "\n").expect("write the times");
    }
    println!("decided {} spots", res.len());
}
