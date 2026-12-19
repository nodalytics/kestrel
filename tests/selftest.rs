//! Every network against its test vectors (Python-Rust parity), and server_check.sh against a local kestreld: the
//! programs run as ctest ran them for the C++, with the same arguments.

mod common;

use std::path::PathBuf;
use std::process::Command;

fn run(program: &str, args: &[String]) {
    let out = Command::new(program)
        .args(args)
        .output()
        .expect("the program runs");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    print!("{text}");
    assert!(out.status.success(), "{program} {args:?} failed:\n{text}");
}

/// kestrel_selftest on one network: its vectors (nine_max), the shared heads-up vectors, and the pack
fn selftest(model: &str, nine_max: Option<&str>, mined: Option<&str>) {
    let data = common::testdata();
    let mut args = vec!["--vectors".into(), common::s(&data)];
    if let Some(v) = nine_max {
        args.extend(["--nine-max".into(), common::s(&data.join(v))]);
    }
    args.extend(["--model".into(), common::s(&common::model(model))]);
    args.extend(["--pack".into(), common::s(&common::pack())]);
    if let Some(m) = mined {
        args.extend(["--mined".into(), common::s(&data.join(m))]);
    }
    run(env!("CARGO_BIN_EXE_kestrel_selftest"), &args);
}

#[test]
fn selftest_heads_up() {
    selftest("nm17", None, None);
}

#[test]
fn selftest_pko() {
    selftest("nm30", Some("vectors_nm30.json"), None); // progressive knockouts: bounty features and equity
}

#[test]
fn selftest_default() {
    selftest("nm51", Some("vectors_nm51.json"), None);
}

#[test]
fn selftest_pro() {
    selftest("nm51-pro", Some("vectors_nm51-pro.json"), None); // the network and the pro's rule set
}

#[test]
fn selftest_mined() {
    selftest(
        "nm51-pro",
        Some("vectors_nm51-pro-mined.json"),
        Some("mined_rules_test.json"),
    );
}

#[test]
fn selftest_nm25_pro() {
    selftest("nm25-pro", Some("vectors_nm25-pro.json"), None);
}

#[test]
fn selftest_nm46_pro() {
    selftest("nm46-pro", Some("vectors_nm46-pro.json"), None);
}

#[test]
fn selftest_nm51_pro2() {
    selftest("nm51-pro2", Some("vectors_nm51-pro2.json"), None);
}

#[test]
fn selftest_nm46() {
    selftest("nm46", Some("vectors_nm46.json"), None);
}

#[test]
fn selftest_cash6() {
    selftest("nm37", Some("vectors_nm37.json"), None); // 6-max cash: no ICM, deep stacks, three empty seats
}

/// the shell probes of a running kestreld (malformed input, payload cap, MCP, shutdown from a public Host, the token's
/// mode); Unix only, as they need curl and bash
#[cfg(unix)]
#[test]
fn server_check() {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/server_check.sh");
    run(
        "bash",
        &[common::s(&script), env!("CARGO_BIN_EXE_kestreld").into()],
    );
}
