//! The Rust side of the connector-file checks: load_connector on every file tools/connector_cases.py wrote, the
//! folder as a whole, render() on its templates, and installing and removing connectors, written as
//! `kestrel_connector_dump` writes them.
//!   connector_check --cases CASES_DIR --dir EMPTY_DIR --dump OUT.json   (run with KESTREL_T set)

use serde_json::{json, Map, Value};

use kestrel::connectors::connector::{
    install_connector, load_connector, load_connectors, remove_connector, render, spec_json, Vars,
};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |k: &str| {
        args.iter()
            .position(|a| a == k)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let (Some(cases), Some(dir), Some(out)) = (arg("--cases"), arg("--dir"), arg("--dump")) else {
        eprintln!("usage: connector_check --cases CASES_DIR --dir EMPTY_DIR --dump OUT.json");
        std::process::exit(2);
    };
    let files = format!("{cases}/files");
    let mut o = Map::new();
    let mut names: Vec<String> = std::fs::read_dir(&files)
        .expect("cases")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let mut load = Map::new();
    for n in &names {
        let v = match load_connector(&format!("{files}/{n}")) {
            Ok(c) => spec_json(&c),
            Err(e) => json!({"error": e}),
        };
        load.insert(n.clone(), v);
    }
    o.insert("load".into(), Value::Object(load));
    let mut errs = vec![];
    let all: Vec<Value> = load_connectors(&files, Some(&mut errs))
        .iter()
        .map(|c| json!([c.name, c.path]))
        .collect();
    errs.sort();
    o.insert("folder".into(), json!(all));
    o.insert("folder_errors".into(), json!(errs));
    o.insert(
        "folder_missing".into(),
        json!(load_connectors(&format!("{files}/none"), None).len()),
    );

    let r: Value =
        serde_json::from_str(&std::fs::read_to_string(format!("{cases}/render.json")).unwrap())
            .unwrap();
    let mut rr = vec![];
    for vs in r["vars"].as_array().unwrap() {
        let vars: Vars = vs
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
            .collect();
        for t in r["templates"].as_array().unwrap() {
            rr.push(match render(t, &vars) {
                Ok(v) => json!({"ok": v}),
                Err(e) => json!({"error": e}),
            });
        }
    }
    o.insert("render".into(), Value::Array(rr));

    let mut steps = vec![];
    let mut install = |text: &str, taken: &[&str], replace: bool| {
        let taken: Vec<String> = taken.iter().map(|s| s.to_string()).collect();
        steps.push(match install_connector(text, &dir, &taken, replace) {
            Ok(c) => json!({"ok": spec_json(&c)}),
            Err(e) => json!({"error": e}),
        });
    };
    let slurp = |n: &str| std::fs::read_to_string(format!("{files}/{n}")).unwrap();
    let first = slurp(&names[0]);
    install(&first, &[], false);
    install(&first, &[], false);
    install(&first, &[], true);
    install(&first, &["openpoker"], true);
    for n in &names {
        if n.contains("drop-name")
            || n.contains("drop-codec")
            || n.contains("name-bad")
            || n == "plain.json"
            || n.contains("bad-syntax")
            || n.contains("min.yml")
            || n.contains("empty.yaml")
        {
            install(&slurp(n), &[], false);
        }
    }
    install(&"x".repeat(256 * 1024 + 1), &[], false);
    steps.push(json!({"removed": remove_connector("openpoker", &dir)}));
    steps.push(json!({"removed": remove_connector("openpoker", &dir)}));
    steps.push(json!({"removed": remove_connector("nobody", &dir)}));
    let left: Vec<Value> = load_connectors(&dir, None).iter().map(spec_json).collect();
    steps.push(json!({"left": left}));
    o.insert("install".into(), Value::Array(steps));
    std::fs::write(out, Value::Object(o).to_string()).unwrap();
}
