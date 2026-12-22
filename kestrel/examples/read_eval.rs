//! Offline accuracy gate for the desktop reader (Phase 1b-ii, Milestone 1).
//!
//! Grades the connector's reads on saved frames against hand-verified labels, headless (it
//! builds the gui-free `StateReader`, never the full transport, so it runs on the lab).
//!
//! Run:
//!   cargo run -p kestrel-poker --example read_eval -- <spec.yaml> <fixtures-dir>
//!
//! Fixtures: for each `<name>.png` a sibling `<name>.label.json`:
//!   { "fields": { "hole": ["4h","Ad"], "sb": 10, ... },
//!     "raw":    { "numbers/pot/value": 50 } }
//! `fields` keys are mapped through the spec's `fields:`; `raw` keys are JSON pointers into the
//! read doc. Exits non-zero if ANY field read a WRONG (non-null, mismatched) value — the
//! zero-wrong gate. A `null`/empty read against a labelled value is a safe reject (reported).

use std::path::Path;
use std::process::exit;

use kestrel::connectors::desktop::StateReader;
use kestrel::connectors::read_eval::{grade_frame, summarize, FrameReport};
use kestrel::connectors::yaml::from_yaml;

fn fail(msg: String) -> ! {
    eprintln!("{msg}");
    exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        fail("usage: read_eval <spec.yaml> <fixtures-dir>".into());
    }
    // The M1 reading spec is not a full playable connector (no codec/routes yet), so load the
    // YAML directly — the gate only needs transport + fields.
    let text = std::fs::read_to_string(&args[1]).unwrap_or_else(|e| fail(format!("spec: {e}")));
    let raw = from_yaml(&text).unwrap_or_else(|e| fail(format!("spec: {e}")));
    let name = raw
        .get("name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("spec");
    let tr = raw
        .get("transport")
        .and_then(|t| t.as_object())
        .unwrap_or_else(|| fail(format!("{name}: no transport object")));
    let reader =
        StateReader::from_transport(tr, name).unwrap_or_else(|e| fail(format!("reader: {e}")));
    let fields = raw
        .get("fields")
        .cloned()
        .unwrap_or(serde_json::Value::Null);

    let dir = Path::new(&args[2]);
    let mut pngs: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| fail(format!("fixtures: {e}")))
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "png"))
        .collect();
    pngs.sort();
    if pngs.is_empty() {
        fail(format!("no .png fixtures in {}", dir.display()));
    }

    let mut reports: Vec<FrameReport> = Vec::new();
    for png in &pngs {
        let label_path = png.with_extension("label.json");
        let Ok(text) = std::fs::read_to_string(&label_path) else {
            eprintln!("skip {} (no label)", png.display());
            continue;
        };
        let label: serde_json::Value = serde_json::from_str(&text)
            .unwrap_or_else(|e| fail(format!("{}: {e}", label_path.display())));
        let frame = image::open(png)
            .unwrap_or_else(|e| fail(format!("{}: {e}", png.display())))
            .to_rgb8();
        let doc = reader.read_from_rgb(&frame);
        let rep = grade_frame(&doc, &fields, &label)
            .unwrap_or_else(|e| fail(format!("grade {}: {e}", png.display())));
        let name = png.file_name().unwrap().to_string_lossy();
        for m in &rep.wrong {
            println!("WRONG [{name}] {}: got {} want {}", m.field, m.got, m.want);
        }
        if !rep.rejected.is_empty() {
            println!("reject [{name}]: {:?}", rep.rejected);
        }
        reports.push(rep);
    }

    let s = summarize(&reports);
    println!(
        "--- {} frames, {} fields graded: {} wrong, reject rate {:.1}% ---",
        reports.len(),
        s.fields,
        s.wrong,
        s.reject_rate * 100.0
    );
    if s.wrong > 0 {
        eprintln!("GATE FAILED: {} wrong read(s)", s.wrong);
        exit(1);
    }
    println!("GATE PASSED (zero wrong)");
}
