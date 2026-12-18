//! What every test that reads Kestrel's data shares: where the data is, and a list of checks that reports each one
//! (as the check programs printed them) and fails the test once, at the end, naming every check that failed.
#![allow(dead_code)] // each test file uses part of this

use std::path::{Path, PathBuf};
use std::time::Instant;

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// research/'s data (models/ninemax/, blueprint/pack/): $KESTREL_DATA, else the repo's research/
pub fn data() -> PathBuf {
    if let Some(d) = std::env::var_os("KESTREL_DATA") {
        return PathBuf::from(d);
    }
    for up in ["../research", "../../research"] {
        let p = manifest().join(up);
        if p.join("models").is_dir() {
            return p;
        }
    }
    panic!("no research/ data beside the crate: set KESTREL_DATA to the folder holding models/ and blueprint/pack/")
}

/// a 9-max network's folder
pub fn model(name: &str) -> PathBuf {
    data().join("models/ninemax").join(name)
}

/// the heads-up data pack: $KESTREL_PACK, else research/blueprint/pack
pub fn pack() -> PathBuf {
    let p = std::env::var_os("KESTREL_PACK")
        .map_or_else(|| data().join("blueprint/pack"), PathBuf::from);
    assert!(
        p.join("tree.tsv").exists(),
        "no heads-up data pack at {} (gh release download headsup-pack-run2; or set KESTREL_PACK)",
        p.display()
    );
    p
}

/// the test vectors (testdata/, beside the crate or one folder up)
pub fn testdata() -> PathBuf {
    for p in [manifest().join("testdata"), manifest().join("../testdata")] {
        if p.join("vectors_nm51.json").exists() {
            return p;
        }
    }
    panic!("no testdata/ beside the crate")
}

pub fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// checks, printed as they run (cargo test shows them for a failing test, or with --nocapture)
pub struct Checks {
    t0: Instant,
    failed: Vec<String>,
    count: usize,
}

impl Checks {
    pub fn new() -> Checks {
        Checks {
            t0: Instant::now(),
            failed: vec![],
            count: 0,
        }
    }

    pub fn check(&mut self, ok: bool, what: &str) {
        self.count += 1;
        println!(
            "  {:<4} {what}  [{:.1}s]",
            if ok { "ok" } else { "FAIL" },
            self.t0.elapsed().as_secs_f64()
        );
        if !ok {
            self.failed.push(what.to_string());
        }
    }

    pub fn ok(&self) -> bool {
        self.failed.is_empty()
    }

    /// fails the test, naming every check that failed
    pub fn finish(self) {
        assert!(
            self.failed.is_empty(),
            "{} of {} checks failed:\n  {}",
            self.failed.len(),
            self.count,
            self.failed.join("\n  ")
        );
    }
}
