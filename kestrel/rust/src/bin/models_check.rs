//! The Rust side of the model checks: does what `kestrel_models_dump` does with a plan from tools/models_fixtures.py
//! (tools/compare_json.py compares the two).
//!   models_check --plan PLAN.json --dest DIR --dump OUT.json

use std::path::Path;

use serde_json::{json, Value};

use kestrel::core::models::{install_model, list_models, sha256_file, ModelInfo};

/// paths relative to root, so two runs in different folders compare
fn rel(p: &str, root: &str) -> String {
    match p.strip_prefix(root) {
        Some(r) => format!("<root>{r}"),
        None => p.to_string(),
    }
}

fn info(m: &ModelInfo, root: &str) -> Value {
    json!({"name": m.name, "version": m.version, "game": m.game, "about": m.about, "dir": rel(&m.dir, root),
           "players": m.players, "verified": m.verified, "problem": rel(&m.problem, root)})
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |k: &str| {
        args.iter()
            .position(|a| a == k)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let (Some(plan_path), Some(dest), Some(out)) = (arg("--plan"), arg("--dest"), arg("--dump"))
    else {
        eprintln!("usage: models_check --plan PLAN.json --dest DIR --dump OUT.json");
        std::process::exit(2);
    };
    let plan: Value = serde_json::from_str(&std::fs::read_to_string(&plan_path).expect("plan"))
        .expect("plan json");
    let root = Path::new(&plan_path)
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let list = |k: &str| plan[k].as_array().cloned().unwrap_or_default();
    let mut res = serde_json::Map::new();
    let sha: Vec<Value> = list("sha")
        .iter()
        .map(|f| match sha256_file(Path::new(f.as_str().unwrap_or(""))) {
            Ok(h) => json!(h),
            Err(e) => json!({"throw": rel(&e, &root)}),
        })
        .collect();
    res.insert("sha".into(), json!(sha));
    let lists: Vec<Value> = list("list")
        .iter()
        .map(|d| {
            json!(list_models(Path::new(d.as_str().unwrap_or("")))
                .iter()
                .map(|m| info(m, &root))
                .collect::<Vec<_>>())
        })
        .collect();
    res.insert("list".into(), json!(lists));
    let inst: Vec<Value> = list("install")
        .iter()
        .map(
            |p| match install_model(Path::new(p.as_str().unwrap_or("")), Path::new(&dest)) {
                Ok(m) => info(&m, &dest),
                Err(e) => json!({"throw": rel(&e, &root)}),
            },
        )
        .collect();
    res.insert("install".into(), json!(inst));
    let after: Vec<Value> = list_models(Path::new(&dest))
        .iter()
        .map(|m| info(m, &dest))
        .collect();
    res.insert("installed".into(), json!(after));
    std::fs::write(
        &out,
        serde_json::to_string_pretty(&Value::Object(res)).unwrap() + "\n",
    )
    .expect("write");
    println!("done");
}
