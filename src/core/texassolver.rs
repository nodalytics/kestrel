//! TexasSolver (github.com/bupticybee/TexasSolver, AGPL-3.0) as an external program (`texassolver.cpp`): Kestrel writes
//! its input script, runs console_solver, reads the solved tree back. Run as a separate process, never linked, so
//! Kestrel's licence stays its own.

use std::path::{Path, PathBuf};

use serde_json::Value;

#[derive(Clone, Debug)]
pub struct TexasSolverConfig {
    /// console_solver
    pub bin: String,
    /// its resources/ (the hand-ranking tables; without them every hand ranks equal)
    pub resources: String,
    pub threads: i32,
    pub river_iters: i32,
    pub turn_iters: i32,
    pub timeout_s: i32,
}

impl Default for TexasSolverConfig {
    fn default() -> Self {
        TexasSolverConfig {
            bin: String::new(),
            resources: String::new(),
            threads: 8,
            river_iters: 200,
            turn_iters: 60,
            timeout_s: 90,
        }
    }
}

impl TexasSolverConfig {
    /// Err with the reason when the program or its tables are missing
    pub fn usable(&self) -> Result<(), String> {
        if self.bin.is_empty() || !Path::new(&self.bin).exists() {
            return Err(format!("console_solver not found: {}", self.bin));
        }
        if !Path::new(&self.resources)
            .join("compairer")
            .join("card5_dic_sorted.txt")
            .exists()
        {
            return Err(format!(
                "TexasSolver's hand-ranking tables missing under {}",
                self.resources
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
pub struct TexasSolverSpot {
    /// 4 or 5 cards, "As"
    pub board: Vec<String>,
    /// "AsKc:1.000,2c2d:0.250,..."
    pub range_oop: String,
    pub range_ip: String,
    /// at the start of the street, in the solver's units
    pub pot: f64,
    pub eff: f64,
}

#[cfg(not(windows))]
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(windows)]
fn quote(s: &str) -> String {
    format!("\"{s}\"")
}

/// a double as a C++ ostream writes it by default (printf's %g, six significant digits)
pub(crate) fn fmt_g(x: f64) -> String {
    if x == 0.0 {
        return if x.is_sign_negative() {
            "-0".into()
        } else {
            "0".into()
        };
    }
    if !x.is_finite() {
        return if x.is_nan() {
            "nan".into()
        } else if x > 0.0 {
            "inf".into()
        } else {
            "-inf".into()
        };
    }
    let e = format!("{x:.5e}");
    let (mant, exp) = e.split_once('e').unwrap_or((&e, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let trim = |s: &str| -> String {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s.to_string()
        }
    };
    if !(-4..6).contains(&exp) {
        format!(
            "{}e{}{:02}",
            trim(mant),
            if exp < 0 { '-' } else { '+' },
            exp.abs()
        )
    } else {
        trim(&format!("{:.*}", (5 - exp) as usize, x))
    }
}

/// std::stod: the longest number at the start of the string (after spaces), NaN when there is none
pub(crate) fn stod(s: &str) -> f64 {
    let s = s.trim_start();
    let b = s.as_bytes();
    let mut best = f64::NAN;
    for end in 1..=b.len() {
        if let Ok(v) = s[..end].parse::<f64>() {
            best = v;
        } else if !matches!(b[end - 1], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-') {
            break;
        }
    }
    best
}

/// a fresh name for the solver's temporary folder
fn fresh() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    );
    h.write_u32(std::process::id());
    h.finish()
}

/// the solved tree of the street, or None on failure (missing program, timeout, unreadable output)
pub fn texassolver_solve(c: &TexasSolverConfig, s: &TexasSolverSpot) -> Option<Value> {
    if c.usable().is_err() || (s.board.len() != 4 && s.board.len() != 5) {
        return None;
    }
    let river = s.board.len() == 5;
    let street = if river { "river" } else { "turn" };
    let dir: PathBuf = std::env::temp_dir().join(format!("kestrel-ts-{}", fresh()));
    std::fs::create_dir_all(&dir).ok()?;
    let mut inp = format!(
        "set_pot {}\nset_effective_stack {}\nset_board {}\nset_range_oop {}\nset_range_ip {}\n",
        fmt_g(s.pot),
        fmt_g(s.eff),
        s.board.join(","),
        s.range_oop,
        s.range_ip
    );
    for p in ["oop", "ip"] {
        inp += &format!("set_bet_sizes {p},{street},bet,66\n");
        inp += &format!("set_bet_sizes {p},{street},raise,100\n");
        if s.eff <= 4.0 * s.pot {
            inp += &format!("set_bet_sizes {p},{street},allin\n");
        }
    }
    let out = dir.join("out.json");
    inp += &format!(
        "set_allin_threshold 0.67\nbuild_tree\nset_thread_num {}\nset_accuracy 1.0\nset_max_iteration {}\n\
         set_print_interval 20\nset_use_isomorphism 1\nstart_solve\nset_dump_rounds 1\ndump_result {}\n",
        c.threads,
        if river { c.river_iters } else { c.turn_iters },
        out.display()
    );
    let tree = (|| {
        std::fs::write(dir.join("in.txt"), &inp).ok()?;
        // run inside the temporary folder: TexasSolver writes its progress log (tmp_log.txt) to the working directory
        let mut cmd = String::new();
        #[cfg(not(windows))]
        {
            // a time limit: coreutils' timeout (gtimeout from Homebrew), else perl's alarm, which macOS has
            let secs = c.timeout_s.to_string();
            cmd += &format!(
                "T=$(command -v timeout || command -v gtimeout); if [ -n \"$T\" ]; then set -- \"$T\" {secs}; \
                 else set -- perl -e 'alarm shift; exec @ARGV or exit 127' {secs}; fi; "
            );
        }
        cmd += &format!("cd {} && ", quote(&dir.display().to_string()));
        #[cfg(not(windows))]
        {
            cmd += "\"$@\" nice -n 10 ";
        }
        cmd += &format!(
            "{} --input_file {} --resource_dir {}",
            quote(&c.bin),
            quote(&dir.join("in.txt").display().to_string()),
            quote(&c.resources)
        );
        #[cfg(windows)]
        let status = {
            cmd += " > NUL 2>&1";
            std::process::Command::new("cmd")
                .arg("/C")
                .arg(&cmd)
                .status()
        };
        #[cfg(not(windows))]
        let status = {
            cmd += " > /dev/null 2>&1";
            std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(&cmd)
                .status()
        };
        if !status.ok()?.success() {
            return None;
        }
        let v: Value = serde_json::from_slice(&std::fs::read(&out).ok()?).ok()?;
        if v.is_null() {
            None
        } else {
            Some(v)
        }
    })();
    let _ = std::fs::remove_dir_all(&dir);
    tree
}

/// follow this street's actions down the tree: (kind "check"|"call"|"fold"|"bet"|"raise", amount added in units);
/// sized actions go to the nearest size. None off the tree.
pub fn texassolver_walk<'a>(tree: &'a Value, acts: &[(String, f64)]) -> Option<&'a Value> {
    let mut node = tree;
    for (kind, amount) in acts {
        if !node.is_object()
            || node.get("node_type").and_then(|v| v.as_str()).unwrap_or("") != "action_node"
        {
            return None;
        }
        let names = node
            .get("actions")
            .and_then(|v| v.as_array())
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let mut want: Option<&str> = None;
        let mut best = 1e300;
        for a in names {
            let n = a.as_str()?;
            let head = n.split(' ').next().unwrap_or("");
            if kind == "check" || kind == "call" || kind == "fold" {
                if head == kind.to_uppercase() {
                    want = Some(n);
                    break;
                }
            } else if head == "BET" || head == "RAISE" {
                let d = (stod(n.find(' ').map_or(n, |i| &n[i + 1..])) - amount).abs();
                if d < best {
                    best = d;
                    want = Some(n);
                }
            }
        }
        node = node.get("childrens")?.get(want?)?;
    }
    Some(node)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g_format() {
        for (x, s) in [
            (12.0, "12"),
            (0.5, "0.5"),
            (1234567.0, "1.23457e+06"),
            (100000.0, "100000"),
            (1e-5, "1e-05"),
        ] {
            assert_eq!(fmt_g(x), s);
        }
        assert_eq!(stod("12.000000"), 12.0);
        assert_eq!(stod(" 3.5 bb"), 3.5);
    }
}
