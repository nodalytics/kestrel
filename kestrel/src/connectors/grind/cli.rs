//! `kestreld grind` argument parsing (Phase 1a: dry-run only).

/// Parsed `grind` arguments.
#[derive(Clone, Debug, PartialEq)]
pub struct GrindArgs {
    pub connector: String,
    pub dry_run: bool,
    pub db: Option<String>,
    pub max_cycles: u32,
    pub floor: f64,
}

/// Parse `grind <connector> [--dry-run] [--db PATH] [--max-cycles N] [--floor F]`.
/// Phase 1a refuses a live grind: `--dry-run` is required.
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
    if !out.dry_run {
        return Err("live grind is not available until Phase 1b; pass --dry-run".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grind_requires_dry_run_in_phase_1a() {
        assert!(parse_grind_args(&["grind".into(), "c.yaml".into()]).is_err()); // live not allowed yet
        let a = parse_grind_args(&["grind".into(), "c.yaml".into(), "--dry-run".into()]).unwrap();
        assert!(a.dry_run && a.connector == "c.yaml");
    }
}
