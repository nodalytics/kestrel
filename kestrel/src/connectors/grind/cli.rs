//! `kestreld grind` argument parsing: `--dry-run` (selection, no money) or
//! `--live` (the execution loop). `--live` runs the loop fail-safe by default
//! (logs intents, never buys in); real-money seat/play requires the explicit
//! `--arm` acknowledgement AND `--model`/`--pack`, so money never auto-fires
//! from a default. The conservative risk limits are overridable here.

/// Parsed `grind` arguments.
#[derive(Clone, Debug, PartialEq)]
pub struct GrindArgs {
    pub connector: String,
    pub dry_run: bool,
    pub live: bool,
    /// explicit real-money arming: `--live` alone proves the loop fail-safe
    /// (halts before any buy-in); `--live --arm` performs real seat/play/leave.
    pub arm: bool,
    pub db: Option<String>,
    pub max_cycles: u32,
    pub floor: f64,
    /// risk overrides (None ⇒ the conservative default); apply to `--live`.
    pub stop_loss: Option<f64>,
    pub take_profit: Option<f64>,
    pub max_entries: Option<u32>,
    pub max_buyin: Option<f64>,
    /// the 9-max model folder + data pack the armed play engine needs.
    pub model: Option<String>,
    pub pack: Option<String>,
}

/// Parse `grind <connector> (--dry-run | --live) [--arm] [--db PATH]
/// [--max-cycles N] [--floor F] [--stop-loss F] [--take-profit F]
/// [--max-entries N] [--max-buyin F] [--model DIR] [--pack DIR]`.
/// Exactly one mode is required; `--dry-run` and `--live` are mutually
/// exclusive; `--arm` is only meaningful with `--live`.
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
    let num = |i: usize| -> Result<f64, String> {
        val(i)?
            .parse()
            .map_err(|_| format!("grind: {} needs a number", args[i]))
    };
    let int = |i: usize| -> Result<u32, String> {
        val(i)?
            .parse()
            .map_err(|_| format!("grind: {} needs an integer", args[i]))
    };
    let mut out = GrindArgs {
        connector,
        dry_run: false,
        live: false,
        arm: false,
        db: None,
        max_cycles: 1,
        floor: 0.0,
        stop_loss: None,
        take_profit: None,
        max_entries: None,
        max_buyin: None,
        model: None,
        pack: None,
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
            "--arm" => {
                out.arm = true;
                i += 1;
            }
            "--db" => {
                out.db = Some(val(i)?);
                i += 2;
            }
            "--max-cycles" => {
                out.max_cycles = int(i)?;
                i += 2;
            }
            "--floor" => {
                out.floor = num(i)?;
                i += 2;
            }
            "--stop-loss" => {
                out.stop_loss = Some(num(i)?);
                i += 2;
            }
            "--take-profit" => {
                out.take_profit = Some(num(i)?);
                i += 2;
            }
            "--max-entries" => {
                out.max_entries = Some(int(i)?);
                i += 2;
            }
            "--max-buyin" => {
                out.max_buyin = Some(num(i)?);
                i += 2;
            }
            "--model" => {
                out.model = Some(val(i)?);
                i += 2;
            }
            "--pack" => {
                out.pack = Some(val(i)?);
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
    if out.arm && !out.live {
        return Err("grind: --arm is only valid with --live".into());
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
        assert!(!a.arm); // not armed by default: fail-safe, no real money
                         // both modes at once is rejected
        assert!(parse_grind_args(&[
            "grind".into(),
            "c.yaml".into(),
            "--dry-run".into(),
            "--live".into()
        ])
        .is_err());
    }

    #[test]
    fn grind_arm_requires_live() {
        // --arm only means something with --live (money arming), else it's rejected.
        assert!(parse_grind_args(&[
            "grind".into(),
            "c.yaml".into(),
            "--dry-run".into(),
            "--arm".into()
        ])
        .is_err());
        let a = parse_grind_args(&[
            "grind".into(),
            "c.yaml".into(),
            "--live".into(),
            "--arm".into(),
        ])
        .unwrap();
        assert!(a.live && a.arm);
    }

    #[test]
    fn grind_parses_risk_and_model_overrides() {
        let a = parse_grind_args(&[
            "grind".into(),
            "c.yaml".into(),
            "--live".into(),
            "--stop-loss".into(),
            "3.0".into(),
            "--take-profit".into(),
            "6.0".into(),
            "--max-entries".into(),
            "15".into(),
            "--max-buyin".into(),
            "0.50".into(),
            "--model".into(),
            "models/nm51".into(),
            "--pack".into(),
            "blueprint/pack".into(),
        ])
        .unwrap();
        assert_eq!(a.stop_loss, Some(3.0));
        assert_eq!(a.take_profit, Some(6.0));
        assert_eq!(a.max_entries, Some(15));
        assert_eq!(a.max_buyin, Some(0.50));
        assert_eq!(a.model.as_deref(), Some("models/nm51"));
        assert_eq!(a.pack.as_deref(), Some("blueprint/pack"));
    }
}
