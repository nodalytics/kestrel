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
