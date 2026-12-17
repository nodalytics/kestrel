//! The Rust side of the spot checks: decides every spot `kestrel_spot_dump --make` wrote and writes the advice as the
//! C++ does (tools/compare_json.py compares the two).
//!   spot_check --model DIR --pack DIR --spots SPOTS.json --dump OUT.json

use std::path::Path;

use serde_json::{json, Value};

use kestrel::core::buckets::buckets_init;
use kestrel::core::net::Net;
use kestrel::core::ninemax_spot::{ninemax_decide, NMSpot};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |k: &str| {
        args.iter()
            .position(|a| a == k)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let (Some(model), Some(pack), Some(spots), Some(out)) =
        (arg("--model"), arg("--pack"), arg("--spots"), arg("--dump"))
    else {
        eprintln!("usage: spot_check --model DIR --pack DIR --spots FILE --dump OUT");
        std::process::exit(2);
    };
    buckets_init(Path::new(&pack)).unwrap_or_else(|e| panic!("{e}"));
    let net = Net::load(&model).unwrap_or_else(|e| panic!("{e}"));
    let s: Value = serde_json::from_str(&std::fs::read_to_string(&spots).unwrap()).unwrap();
    let mut res = Vec::new();
    for j in s.as_array().unwrap() {
        match NMSpot::from_json(j).and_then(|sp| ninemax_decide(&net, &sp)) {
            Ok(adv) => {
                let e: Vec<f64> = adv.embedding.iter().map(|&x| x as f64).collect();
                res.push(json!({"advice": adv.to_json(), "embedding": e}));
            }
            Err(e) => res.push(json!({"throw": e})),
        }
    }
    std::fs::write(&out, serde_json::to_string_pretty(&res).unwrap()).unwrap();
    println!("decided {} spots", res.len());
}
