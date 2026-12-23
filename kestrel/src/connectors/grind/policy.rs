//! Live-grind risk policy: the session-level money-safety limits that gate
//! autonomous real-money play.
//!
//! Every limit is a NAMED, OVERRIDABLE constant — CLI flags (and, later, the
//! connector `grind` config) override the defaults; none is hard-wired deep in
//! the loop. The defaults are deliberately conservative (smallest SPINZ tier,
//! tight stop-loss, small session cap) and are pending the user's final
//! risk-appetite sign-off. `--live` is an explicit opt-in (never a default) and
//! the real buy-in path additionally requires `--arm`, so real money never
//! auto-fires unattended.
//!
//! Two layers of limit, kept apart by concern:
//! - per-entry sizing/affordability lives in `core::game_select::bankroll`
//!   (`BankrollPolicy`: floor, Kelly fraction, max buy-in fraction, and the
//!   absolute buy-in ceiling `max_buyin_abs`);
//! - session aggregates across cycles live here (`GrindRiskPolicy`: stop-loss,
//!   take-profit, entry cap).

use crate::connectors::grind::cli::GrindArgs;
use crate::core::game_select::bankroll::BankrollPolicy;

/// The smallest SPINZ buy-in tier (account currency). The live loop is scoped to
/// this single tier by default (one table, lowest stakes).
pub const DEFAULT_BUYIN_TIER: f64 = 0.25;

/// Absolute per-entry buy-in ceiling (account currency): never seat a single
/// game above this, independent of the bankroll-fraction cap. Default = the
/// smallest tier, so only ~$0.25 SPINZ qualify. Feeds
/// `BankrollPolicy::max_buyin_abs`.
pub const DEFAULT_MAX_BUYIN: f64 = DEFAULT_BUYIN_TIER;

/// Per-session stop-loss, in buy-ins: halt once cumulative session net is at or
/// below `-(this × tier)`. Default 10 buy-ins (≈ $2.50 at the $0.25 tier).
pub const DEFAULT_STOP_LOSS_BUYINS: f64 = 10.0;

/// Total session volume cap, in entries: play at most this many games per
/// session. Default 20 (≈ 20 buy-ins of total action at one table).
pub const DEFAULT_SESSION_CAP_ENTRIES: u32 = 20;

/// Hard bankroll floor (account currency): halt the loop if the balance is below
/// this, before sizing or seating anything. Default $5. Feeds
/// `BankrollPolicy::floor`.
pub const DEFAULT_BANKROLL_FLOOR: f64 = 5.0;

/// Tables played at once. The live loop is strictly sequential — one
/// seat→play→leave bracket completes before the next cycle begins — so
/// single-table is an invariant of the loop's shape, not a runtime knob. Pinned
/// here for the record and so a future multi-table change is a deliberate edit.
pub const DEFAULT_MAX_TABLES: u32 = 1;

/// Per-format bankroll risk appetite for single-table SNGs (Phase 2a), pending
/// the user's sign-off. SNGs are spin-like variance at the smallest tier, so the
/// starting point matches the signed-off spin constants (Kelly `0.25`,
/// `max_buyin_frac` `0.02` ≈ a 50-buy-in bankroll); the global floor and the
/// absolute buy-in ceiling still apply unchanged. A tighter, high-variance
/// policy (MTT) is a later phase.
pub const DEFAULT_SNG_KELLY: f64 = 0.25;
/// Buy-in cap as a fraction of bankroll for SNGs (design default; see above).
pub const DEFAULT_SNG_MAX_BUYIN_FRAC: f64 = 0.02;

/// Session-level risk limits for the live grind, enforced across cycles by
/// `run_live`. Constructed permissively for dry-run and the deterministic loop
/// tests (`Default`), or from the conservative constants for live money
/// (`conservative`); CLI flags override individual fields.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GrindRiskPolicy {
    /// halt once cumulative session net ≤ `-stop_loss` (account currency).
    pub stop_loss: f64,
    /// halt once cumulative session net ≥ `take_profit` (account currency);
    /// `None` disables it (the default — no automatic win-locking).
    pub take_profit: Option<f64>,
    /// halt once this many entries have been played this session.
    pub max_entries: u32,
}

impl Default for GrindRiskPolicy {
    /// Permissive: no session limits. Used by the dry-run and by the
    /// deterministic `run_live` loop tests, which assert the mechanics without a
    /// risk trip. The live CLI never uses this — it uses `conservative`.
    fn default() -> Self {
        GrindRiskPolicy {
            stop_loss: f64::INFINITY,
            take_profit: None,
            max_entries: u32::MAX,
        }
    }
}

impl GrindRiskPolicy {
    /// The conservative real-money defaults (pending final sign-off): a
    /// 10-buy-in stop-loss (at the smallest tier), no take-profit, and a
    /// 20-entry session cap. The absolute buy-in ceiling and bankroll floor are
    /// enforced by `BankrollPolicy` (see `DEFAULT_MAX_BUYIN` /
    /// `DEFAULT_BANKROLL_FLOOR`).
    pub fn conservative() -> Self {
        GrindRiskPolicy {
            stop_loss: DEFAULT_STOP_LOSS_BUYINS * DEFAULT_BUYIN_TIER,
            take_profit: None,
            max_entries: DEFAULT_SESSION_CAP_ENTRIES,
        }
    }

    /// Why the loop must stop before committing another entry, given the running
    /// session state (`net` = cumulative realized net this session, `entries` =
    /// entries played so far). `None` means "clear to continue". Checked at the
    /// top of each cycle so a trip is surfaced as a `Halted` with a reason, never
    /// a silent stop.
    pub fn trip(&self, net: f64, entries: u32) -> Option<String> {
        if entries >= self.max_entries {
            return Some(format!("session entry cap {} reached", self.max_entries));
        }
        if net <= -self.stop_loss {
            return Some(format!(
                "session stop-loss {:.2} reached (net {:+.2})",
                self.stop_loss, net
            ));
        }
        if let Some(tp) = self.take_profit {
            if net >= tp {
                return Some(format!(
                    "session take-profit {tp:.2} reached (net {net:+.2})"
                ));
            }
        }
        None
    }
}

/// Read a `KESTREL_*` override as f64; `None` if unset or unparseable (keep the default).
fn env_f64(var: &str) -> Option<f64> {
    std::env::var(var)
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
}

/// Read a `KESTREL_*` override as u32; `None` if unset or unparseable.
fn env_u32(var: &str) -> Option<u32> {
    std::env::var(var)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
}

/// Build the conservative live-grind policies, letting `KESTREL_*` environment variables override
/// the pinned defaults where no CLI flag was given. Precedence per field is **CLI flag > KESTREL_*
/// env > pinned default**: an explicit flag always wins, an env var configures an ambient default,
/// and the conservative constant is the floor. Used by `kestreld grind --live`.
///
/// Env: `KESTREL_BANKROLL_FLOOR`, `KESTREL_MAX_BUYIN`, `KESTREL_MAX_BUYIN_FRAC`, `KESTREL_KELLY`
/// (bankroll sizing); `KESTREL_STOP_LOSS`, `KESTREL_TAKE_PROFIT`, `KESTREL_MAX_ENTRIES` (session
/// risk). An unparseable value is ignored (the default is kept).
pub fn resolve_live_policies(ga: &GrindArgs) -> (BankrollPolicy, GrindRiskPolicy) {
    use crate::core::game_select::bankroll::MAX_BUYIN_FRAC;
    use crate::core::game_select::score::KELLY_FRACTION;

    // `floor` is a non-Option CLI field (0.0 ⇒ unset), so its precedence uses the >0 sentinel.
    let floor = if ga.floor > 0.0 {
        ga.floor
    } else {
        env_f64("KESTREL_BANKROLL_FLOOR").unwrap_or(DEFAULT_BANKROLL_FLOOR)
    };
    let policy = BankrollPolicy {
        floor,
        max_buyin_abs: ga
            .max_buyin
            .or_else(|| env_f64("KESTREL_MAX_BUYIN"))
            .unwrap_or(DEFAULT_MAX_BUYIN),
        max_buyin_frac: env_f64("KESTREL_MAX_BUYIN_FRAC").unwrap_or(MAX_BUYIN_FRAC),
        kelly_fraction: env_f64("KESTREL_KELLY").unwrap_or(KELLY_FRACTION),
    };

    let mut risk = GrindRiskPolicy::conservative();
    risk.stop_loss = ga
        .stop_loss
        .or_else(|| env_f64("KESTREL_STOP_LOSS"))
        .unwrap_or(risk.stop_loss);
    if let Some(v) = ga.take_profit.or_else(|| env_f64("KESTREL_TAKE_PROFIT")) {
        risk.take_profit = Some(v);
    }
    risk.max_entries = ga
        .max_entries
        .or_else(|| env_u32("KESTREL_MAX_ENTRIES"))
        .unwrap_or(risk.max_entries);
    (policy, risk)
}

/// The edge-prior pseudo-count for the live loop, from `KESTREL_PRIOR_N` if set to a positive
/// value, else the pinned `prior::PRIOR_N`. A non-positive or unparseable value is rejected: a
/// zero count would make the shrink-to-prior posterior divide by zero on an empty result history.
pub fn resolve_prior_n() -> f64 {
    env_f64("KESTREL_PRIOR_N")
        .filter(|v| *v > 0.0)
        .unwrap_or(crate::core::game_select::prior::PRIOR_N)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sng_policy_constants_match_signed_off_spin_appetite() {
        // SNG starts at the signed-off spin risk appetite (Kelly 0.25, 2% cap);
        // pinned so a change is deliberate and re-reviewed, not accidental.
        assert_eq!(DEFAULT_SNG_KELLY, 0.25);
        assert_eq!(DEFAULT_SNG_MAX_BUYIN_FRAC, 0.02);
    }

    #[test]
    fn default_is_permissive() {
        let p = GrindRiskPolicy::default();
        // nothing trips: a huge win or loss, many entries, all clear.
        assert_eq!(p.trip(-1_000_000.0, 1_000_000), None);
        assert_eq!(p.trip(1_000_000.0, 0), None);
    }

    #[test]
    fn conservative_values_match_the_constants() {
        let p = GrindRiskPolicy::conservative();
        assert!((p.stop_loss - 2.50).abs() < 1e-9); // 10 buy-ins × $0.25
        assert_eq!(p.max_entries, 20);
        assert_eq!(p.take_profit, None);
    }

    #[test]
    fn stop_loss_trips_at_or_below_threshold() {
        let p = GrindRiskPolicy::conservative();
        assert_eq!(p.trip(-2.49, 0), None); // just above the stop-loss
        assert!(p.trip(-2.50, 0).is_some()); // exactly at it trips
        assert!(p.trip(-3.00, 0).unwrap().contains("stop-loss"));
    }

    #[test]
    fn entry_cap_trips_at_the_limit() {
        let p = GrindRiskPolicy::conservative();
        assert_eq!(p.trip(0.0, 19), None);
        assert!(p.trip(0.0, 20).unwrap().contains("entry cap"));
    }

    #[test]
    fn take_profit_trips_when_enabled() {
        let p = GrindRiskPolicy {
            take_profit: Some(5.0),
            ..GrindRiskPolicy::conservative()
        };
        assert_eq!(p.trip(4.99, 0), None);
        assert!(p.trip(5.0, 0).unwrap().contains("take-profit"));
    }
}

#[cfg(test)]
mod resolve_tests {
    use super::*;
    use crate::connectors::grind::cli::GrindArgs;
    use crate::core::game_select::bankroll::MAX_BUYIN_FRAC;
    use crate::core::game_select::score::KELLY_FRACTION;

    // resolve_live_policies reads process-global KESTREL_* env vars; serialize the tests that
    // touch them so parallel runs don't race on the shared environment.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    const VARS: &[&str] = &[
        "KESTREL_BANKROLL_FLOOR",
        "KESTREL_MAX_BUYIN",
        "KESTREL_MAX_BUYIN_FRAC",
        "KESTREL_KELLY",
        "KESTREL_STOP_LOSS",
        "KESTREL_TAKE_PROFIT",
        "KESTREL_MAX_ENTRIES",
    ];

    fn clear() {
        for v in VARS {
            std::env::remove_var(v);
        }
    }

    fn live_args() -> GrindArgs {
        GrindArgs {
            connector: "c.yaml".into(),
            dry_run: false,
            live: true,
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
        }
    }

    #[test]
    fn defaults_when_no_cli_no_env() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear();
        let (p, r) = resolve_live_policies(&live_args());
        clear();
        assert_eq!(p.floor, DEFAULT_BANKROLL_FLOOR);
        assert_eq!(p.max_buyin_abs, DEFAULT_MAX_BUYIN);
        assert_eq!(p.kelly_fraction, KELLY_FRACTION);
        assert_eq!(p.max_buyin_frac, MAX_BUYIN_FRAC);
        assert!((r.stop_loss - 2.50).abs() < 1e-9);
        assert_eq!(r.max_entries, DEFAULT_SESSION_CAP_ENTRIES);
        assert_eq!(r.take_profit, None);
    }

    #[test]
    fn env_overrides_defaults() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear();
        std::env::set_var("KESTREL_BANKROLL_FLOOR", "10");
        std::env::set_var("KESTREL_MAX_BUYIN", "1.0");
        std::env::set_var("KESTREL_MAX_BUYIN_FRAC", "0.05");
        std::env::set_var("KESTREL_KELLY", "0.5");
        std::env::set_var("KESTREL_STOP_LOSS", "4.0");
        std::env::set_var("KESTREL_TAKE_PROFIT", "8.0");
        std::env::set_var("KESTREL_MAX_ENTRIES", "30");
        let (p, r) = resolve_live_policies(&live_args());
        clear();
        assert_eq!(p.floor, 10.0);
        assert_eq!(p.max_buyin_abs, 1.0);
        assert_eq!(p.max_buyin_frac, 0.05);
        assert_eq!(p.kelly_fraction, 0.5);
        assert_eq!(r.stop_loss, 4.0);
        assert_eq!(r.take_profit, Some(8.0));
        assert_eq!(r.max_entries, 30);
    }

    #[test]
    fn cli_beats_env() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear();
        std::env::set_var("KESTREL_BANKROLL_FLOOR", "10");
        std::env::set_var("KESTREL_MAX_BUYIN", "1.0");
        std::env::set_var("KESTREL_STOP_LOSS", "4.0");
        std::env::set_var("KESTREL_MAX_ENTRIES", "30");
        let mut ga = live_args();
        ga.floor = 7.0;
        ga.max_buyin = Some(0.5);
        ga.stop_loss = Some(3.0);
        ga.max_entries = Some(12);
        let (p, r) = resolve_live_policies(&ga);
        clear();
        assert_eq!(p.floor, 7.0);
        assert_eq!(p.max_buyin_abs, 0.5);
        assert_eq!(r.stop_loss, 3.0);
        assert_eq!(r.max_entries, 12);
    }

    #[test]
    fn garbage_env_falls_back_to_default() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear();
        std::env::set_var("KESTREL_STOP_LOSS", "not-a-number");
        let (_p, r) = resolve_live_policies(&live_args());
        clear();
        assert!((r.stop_loss - 2.50).abs() < 1e-9); // unparseable env ignored → default
    }

    #[test]
    fn prior_n_env_override_and_guard() {
        use crate::core::game_select::prior::PRIOR_N;
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::env::remove_var("KESTREL_PRIOR_N");
        let default_n = resolve_prior_n();
        std::env::set_var("KESTREL_PRIOR_N", "5");
        let five = resolve_prior_n();
        std::env::set_var("KESTREL_PRIOR_N", "0"); // must be rejected: 0 ⇒ NaN posterior
        let zero = resolve_prior_n();
        std::env::set_var("KESTREL_PRIOR_N", "garbage");
        let garbage = resolve_prior_n();
        std::env::remove_var("KESTREL_PRIOR_N");
        assert_eq!(default_n, PRIOR_N);
        assert_eq!(five, 5.0);
        assert_eq!(zero, PRIOR_N); // non-positive rejected → default
        assert_eq!(garbage, PRIOR_N);
    }
}
