//! Diagnostic: for each logged hand that reached the river, re-solve the river from its root and value it exactly for
//! each player against the blueprint (both on the blueprint's own ranges): the re-solve's strategy against the
//! blueprint's, in bb per reached subgame, with the re-solve's range floor at 0.02 (as shipped) and at 0.
//! kestrel_hu_rivereval --pack DIR [--resolve-iters 500] [--max N] FILE...

use std::io::BufRead;
use std::path::Path;

use kestrel::connectors::codec_acpc::{spot, Game};
use kestrel::core::headsup::HUBlueprint;

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let (mut pack, mut iters, mut max, mut files) = (String::new(), 500, usize::MAX, vec![]);
    let mut k = 1;
    while k < args.len() {
        match args[k].as_str() {
            "--pack" => {
                k += 1;
                pack = args[k].clone();
            }
            "--resolve-iters" => {
                k += 1;
                iters = args[k].parse().map_err(|_| "bad --resolve-iters")?;
            }
            "--max" => {
                k += 1;
                max = args[k].parse().map_err(|_| "bad --max")?;
            }
            f => files.push(f.to_string()),
        }
        k += 1;
    }
    let mut e = HUBlueprint::new(Path::new(&pack), 0.05, 0.9, None)?;
    e.set_salt(7);
    e.set_resolve(iters, 0.02);
    let g = Game::default();
    println!("file\thand\tus\tgadget\tfloor\tresolve\tblueprint\tdiff_bb");
    // [us: 0 first to act, 1 second][floor 0.02, 0]
    let mut acc = [[[(0usize, 0.0f64, 0.0f64); 2]; 3]; 2];
    let mut done = 0;
    'files: for f in &files {
        let rd = std::io::BufReader::new(std::fs::File::open(f).map_err(|e| format!("{f}: {e}"))?);
        for (h, line) in rd.lines().enumerate() {
            let line = line.map_err(|e| e.to_string())?;
            let Ok(r) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            let strs = |k: &str| -> Vec<String> {
                r[k].as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            };
            let (hole, board, theirs) = (strs("hole"), strs("board"), strs("their_hole"));
            let (Some(action), Some(pos)) = (r["action"].as_str(), r["pos"].as_i64()) else {
                continue;
            };
            if board.len() != 5 || action.split('/').count() < 4 || theirs.len() != 2 {
                continue;
            }
            let prefix: String = action.split('/').take(3).collect::<Vec<_>>().join("/") + "/";
            // the big blind (ACPC position 0) acts first on the river
            let bb_hole = if pos == 0 { &hole } else { &theirs };
            let Ok(Some(s)) = spot(&prefix, 0, bb_hole, &board, &g) else {
                continue;
            };
            for (ui, other) in [false, true].into_iter().enumerate() {
                for gi in 0..3u8 {
                    for (fi, floor) in [0.02, 0.0].into_iter().enumerate() {
                        e.set_resolve_gadget(gi);
                        let Some((re, bp)) = e.river_eval_last(&s, other, floor) else {
                            continue;
                        };
                        let d = (re - bp) / 100.0;
                        println!("{f}\t{h}\t{ui}\t{gi}\t{floor}\t{re:.2}\t{bp:.2}\t{d:.4}");
                        let a = &mut acc[ui][gi as usize][fi];
                        a.0 += 1;
                        a.1 += d;
                        a.2 += d * d;
                    }
                }
            }
            done += 1;
            if done >= max {
                break 'files;
            }
        }
    }
    for (ui, who) in ["first to act (big blind)", "second (button)"]
        .iter()
        .enumerate()
    {
        for (gi, gname) in ["best response", "blueprint values", "none"]
            .iter()
            .enumerate()
        {
            for (fi, floor) in [0.02, 0.0].iter().enumerate() {
                let (n, s, s2) = acc[ui][gi][fi];
                let m = s / n.max(1) as f64;
                let se = ((s2 / n.max(1) as f64 - m * m).max(0.0) / (n.max(2) - 1) as f64).sqrt();
                eprintln!("{who}, gadget {gname}, floor {floor}: re-solve minus blueprint {m:+.4} bb a river (se {se:.4}, n {n})");
            }
        }
    }
    Ok(())
}
