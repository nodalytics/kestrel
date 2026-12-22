//! Capture harness for the desktop reader (Phase 1b-ii, Milestone 1).
//!
//! Read-only (observe mode). For each tick it captures one screen frame and, from THAT SAME
//! frame, the reader's state doc, then writes three files so the frame and its reads always
//! correspond:
//!   frame_NNN.png         the captured frame
//!   frame_NNN.raw.json    the reader's raw state doc (reference / debugging)
//!   frame_NNN.label.json  a label template pre-filled from the current reads, for a human to
//!                         correct, then fed to the `read_eval` gate.
//!
//! Run on the VM (needs a display for screen capture):
//!   cargo run -p kestrel-poker --example read_capture -- <spec.yaml> <out-dir> [count] [interval_ms]
//!
//! Frames hold other players' data — keep the out-dir under .secrets, never commit it.

use std::path::Path;
use std::process::exit;
use std::time::Duration;

use kestrel::connectors::connector::ConnectorSpec;
use kestrel::connectors::desktop::DesktopTransport;
use kestrel::connectors::read_eval::label_template;
use kestrel::connectors::yaml::from_yaml;

fn fail(msg: String) -> ! {
    eprintln!("{msg}");
    exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        fail("usage: read_capture <spec.yaml> <out-dir> [count] [interval_ms]".into());
    }
    let count: usize = args.get(3).map_or(5, |s| s.parse().unwrap_or(5));
    let interval_ms: u64 = args.get(4).map_or(1500, |s| s.parse().unwrap_or(1500));

    // M1 reading spec: load the YAML directly (not a full playable connector yet) and wrap it in
    // a minimal ConnectorSpec so the desktop transport can build from it.
    let text = std::fs::read_to_string(&args[1]).unwrap_or_else(|e| fail(format!("spec: {e}")));
    let raw = from_yaml(&text).unwrap_or_else(|e| fail(format!("spec: {e}")));
    let name = raw
        .get("name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("spec")
        .to_string();
    let fields = raw
        .get("fields")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let spec = ConnectorSpec {
        name,
        raw,
        ..Default::default()
    };
    // observe mode: reads only, never a commit on the live client
    let mut t =
        DesktopTransport::new(&spec, true).unwrap_or_else(|e| fail(format!("transport: {e}")));

    let out = Path::new(&args[2]);
    std::fs::create_dir_all(out).unwrap_or_else(|e| fail(format!("out-dir: {e}")));

    for i in 0..count {
        let frame = t
            .capture_frame()
            .unwrap_or_else(|e| fail(format!("capture: {e}")));
        let doc = t.reader().read_from_rgb(&frame);
        let base = out.join(format!("frame_{i:03}"));
        frame
            .save(base.with_extension("png"))
            .unwrap_or_else(|e| fail(format!("save png: {e}")));
        let write = |ext: &str, v: &serde_json::Value| {
            let p = base.with_extension(ext);
            if let Err(e) = std::fs::write(&p, serde_json::to_string_pretty(v).unwrap()) {
                fail(format!("write {}: {e}", p.display()));
            }
        };
        write("raw.json", &doc);
        write("label.json", &label_template(&doc, &fields));
        println!("captured {}", base.with_extension("png").display());
        if i + 1 < count {
            std::thread::sleep(Duration::from_millis(interval_ms));
        }
    }
    println!("{count} frame(s) -> {}", out.display());
}
