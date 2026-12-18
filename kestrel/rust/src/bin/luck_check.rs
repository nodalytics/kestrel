//! The Rust side of the luck checks: reads the lines `kestrel_luck_dump --make` wrote and writes what the C++ does
//! (tools/compare_json.py compares the two).
//!   luck_check --lines LINES.json --dump OUT.json

use serde_json::{json, Map, Value};

use kestrel::core::luck::{luck_estimate, luck_hand};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |k: &str| {
        args.iter()
            .position(|a| a == k)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let (Some(lines), Some(out)) = (arg("--lines"), arg("--dump")) else {
        eprintln!("usage: luck_check --lines LINES.json --dump OUT.json");
        std::process::exit(2);
    };
    let lines: Value =
        serde_json::from_str(&std::fs::read_to_string(&lines).expect("lines")).expect("lines json");
    let lines = lines.as_array().expect("a list of lines");
    let (mut per, mut got) = (vec![], vec![]);
    for l in lines {
        let mut o = Map::new();
        match luck_hand(l, 100, 20000) {
            Err(e) => {
                o.insert("throw".into(), json!(e));
            }
            Ok(None) => {
                o.insert("ok".into(), json!(false));
            }
            Ok(Some(h)) => {
                o.insert("ok".into(), json!(true));
                for (k, v) in [
                    ("raw", json!(h.raw)),
                    ("adjusted", json!(h.adjusted)),
                    ("pre", json!(h.pre)),
                    ("board", json!(h.board)),
                    ("pos", json!(h.pos)),
                    ("allin", json!(h.allin)),
                ] {
                    o.insert(k.into(), v);
                }
                got.push(h);
            }
        }
        per.push(Value::Object(o));
    }
    let res = json!({
        "hands": per,
        "estimate": luck_estimate(&got, 1).to_json(),
        "estimate_seed7": luck_estimate(&got, 7).to_json(),
    });
    std::fs::write(&out, serde_json::to_string_pretty(&res).unwrap() + "\n").expect("write");
    println!("read {} lines, {} hands", lines.len(), got.len());
}
