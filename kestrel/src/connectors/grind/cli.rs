//! `kestreld grind` argument parsing: `--dry-run` (Phase 1a) or `--live` (Phase 1b).

/// Parsed `grind` arguments.
#[derive(Clone, Debug, PartialEq)]
pub struct GrindArgs {
    pub connector: String,
    pub dry_run: bool,
    pub live: bool,
    pub db: Option<String>,
    pub max_cycles: u32,
    pub floor: f64,
}

/// Parse `grind <connector> (--dry-run | --live) [--db PATH] [--max-cycles N] [--floor F]`.
/// Exactly one mode is required; `--dry-run` and `--live` are mutually exclusive.
pub fn parse_grind_args(args: &[String]) -> Result<GrindArgs, String> {
    // args[0] == "grind"; args[1] == connector file; the rest are flags.
    let connector = match args.get(1) {
        Some(c) if !c.starts_with("--") => c.clone(),
        _ => return Err("grind needs a connector file".into()),
    };
    let val = |i: usize| -> Result<String, String> {
        args.get(i + 1)
            .cloned()
            .ok_or_else(|| format!("grind: {} needs a value", args[i]))
    };
    let mut out = GrindArgs {
        connector,
        dry_run: false,
        live: false,
        db: None,
        max_cycles: 1,
        floor: 0.0,
    };
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--dry-run" => {
                out.dry_run = true;
                i += 1;
            }
            "--live" => {
                out.live = true;
                i += 1;
            }
            "--db" => {
                out.db = Some(val(i)?);
                i += 2;
            }
            "--max-cycles" => {
                out.max_cycles = val(i)?
                    .parse()
                    .map_err(|_| "grind: --max-cycles needs an integer".to_string())?;
                i += 2;
            }
            "--floor" => {
                out.floor = val(i)?
                    .parse()
                    .map_err(|_| "grind: --floor needs a number".to_string())?;
                i += 2;
            }
            other => return Err(format!("grind: unknown argument {other}")),
        }
    }
    if out.dry_run && out.live {
        return Err("grind: pass only one of --dry-run / --live".into());
    }
    if !out.dry_run && !out.live {
        return Err("grind needs a mode: --dry-run or --live".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grind_requires_a_mode() {
        assert!(parse_grind_args(&["grind".into(), "c.yaml".into()]).is_err()); // a mode is required
        let a = parse_grind_args(&["grind".into(), "c.yaml".into(), "--dry-run".into()]).unwrap();
        assert!(a.dry_run && a.connector == "c.yaml");
    }

    #[test]
    fn grind_live_flag_and_mode_exclusivity() {
        // --live alone is valid now that Phase 1b exists
        let a = parse_grind_args(&["grind".into(), "c.yaml".into(), "--live".into()]).unwrap();
        assert!(a.live && !a.dry_run);
        // both modes at once is rejected
        assert!(parse_grind_args(&[
            "grind".into(),
            "c.yaml".into(),
            "--dry-run".into(),
            "--live".into()
        ])
        .is_err());
    }
}
