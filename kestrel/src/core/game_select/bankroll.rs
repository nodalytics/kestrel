//! Bankroll policy and the entry gate — connection-agnostic.
//!
//! The bankroll is whatever the connection reports (scraped balance on the
//! desktop, an account field over an API). An unreadable balance must never be
//! sized or gated off — it Halts. Policy numbers are design defaults (tunable).

use super::candidate::Format;
use super::edge::Eval;
use super::score::KELLY_FRACTION;
use std::collections::HashMap;

/// The reported bankroll: a confident amount, or an unreadable/garbled read.
/// Connection-specific adapters (e.g. `connectors::grind::balance`) produce it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Balance {
    Known(f64),
    Unreadable,
}

/// Buy-in cap as a fraction of bankroll (design default; tunable).
pub const MAX_BUYIN_FRAC: f64 = 0.02;

/// The bankroll rules an entry must satisfy. Both a relative cap
/// (`max_buyin_frac` of bankroll) and an absolute cap (`max_buyin_abs`, account
/// currency) apply; a candidate over either is Skipped. The absolute cap is the
/// live-grind money-safety ceiling (e.g. "smallest tier only"), and it gates
/// tournament buy-ins exactly as it gates spins.
#[derive(Clone, Copy, Debug)]
pub struct BankrollPolicy {
    pub kelly_fraction: f64,
    pub max_buyin_frac: f64,
    /// absolute per-entry buy-in ceiling (account currency); `INFINITY` = no
    /// absolute cap (the default; the live CLI sets a conservative value).
    pub max_buyin_abs: f64,
    pub floor: f64,
}

impl Default for BankrollPolicy {
    fn default() -> Self {
        BankrollPolicy {
            kelly_fraction: KELLY_FRACTION,
            max_buyin_frac: MAX_BUYIN_FRAC,
            max_buyin_abs: f64::INFINITY,
            floor: 0.0,
        }
    }
}

/// A per-format registry of [`BankrollPolicy`]s, mirroring `edge::EdgeBook`: the
/// director looks up the policy for each candidate's format, so a high-variance
/// format (MTT) can carry a tighter buy-in cap / smaller Kelly fraction than
/// spin WITHOUT loosening spin's. A format with no registered policy falls back
/// to the book's default (the global/spin policy). `gate` is unchanged — it just
/// receives the format's policy.
#[derive(Clone, Debug)]
pub struct PolicyBook {
    default: BankrollPolicy,
    per_format: HashMap<Format, BankrollPolicy>,
}

impl Default for PolicyBook {
    /// A book whose fallback is the default (spin) policy and which has no
    /// per-format overrides — i.e. every format gates exactly as before.
    fn default() -> Self {
        PolicyBook {
            default: BankrollPolicy::default(),
            per_format: HashMap::new(),
        }
    }
}

impl PolicyBook {
    /// A book whose fallback is `default` (the global/spin policy that
    /// unregistered formats use).
    pub fn new(default: BankrollPolicy) -> Self {
        PolicyBook {
            default,
            per_format: HashMap::new(),
        }
    }

    /// Register `policy` for `format` (builder style).
    pub fn with(mut self, format: Format, policy: BankrollPolicy) -> Self {
        self.per_format.insert(format, policy);
        self
    }

    /// The policy for a format, or the default fallback when none is registered.
    pub fn policy_for(&self, format: Format) -> &BankrollPolicy {
        self.per_format.get(&format).unwrap_or(&self.default)
    }
}

/// The gate's decision for one candidate.
#[derive(Clone, Debug, PartialEq)]
pub enum Gate {
    Enter { buyin: f64 },
    Skip,
    Halt { reason: String },
}

/// Decide whether to enter, skip, or halt for one evaluated candidate.
pub fn gate(e: &Eval, bal: &Balance, p: &BankrollPolicy) -> Gate {
    let bankroll = match bal {
        Balance::Unreadable => {
            return Gate::Halt {
                reason: "balance unreadable".into(),
            };
        }
        Balance::Known(v) => *v,
    };
    if bankroll < p.floor {
        return Gate::Halt {
            reason: format!("bankroll {bankroll:.2} below floor {:.2}", p.floor),
        };
    }
    if e.ev_per_entry <= 0.0 {
        return Gate::Skip;
    }
    // a non-positive or non-finite buy-in cannot be sized or recorded (the realized
    // edge divides by it) — never Enter one, so `record_result` can rely on buyin > 0.
    if !(e.buyin > 0.0 && e.buyin.is_finite()) {
        return Gate::Skip;
    }
    if e.buyin > p.max_buyin_frac * bankroll {
        return Gate::Skip;
    }
    // absolute buy-in ceiling (the live-grind money-safety cap): applies to every
    // format, so a tournament buy-in above it is refused exactly like a spin.
    if e.buyin > p.max_buyin_abs {
        return Gate::Skip;
    }
    Gate::Enter { buyin: e.buyin }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_book_dispatches_and_defaults() {
        // a book with a tighter MTT policy returns it for Mtt, and the default
        // (spin) policy for any format with no registered override.
        let mtt = BankrollPolicy {
            kelly_fraction: 0.10,
            max_buyin_frac: 0.005,
            ..Default::default()
        };
        let book = PolicyBook::default().with(Format::Mtt, mtt);
        assert_eq!(book.policy_for(Format::Mtt).max_buyin_frac, 0.005);
        assert_eq!(book.policy_for(Format::Mtt).kelly_fraction, 0.10);
        // unregistered formats fall back to the default policy.
        let def = BankrollPolicy::default();
        assert_eq!(
            book.policy_for(Format::Spin).max_buyin_frac,
            def.max_buyin_frac
        );
        assert_eq!(
            book.policy_for(Format::Sng).max_buyin_frac,
            def.max_buyin_frac
        );
    }

    #[test]
    fn unreadable_balance_halts() {
        let e = Eval {
            ev_per_entry: 0.1,
            variance: 1.0,
            buyin: 5.0,
            duration_secs: 180.0,
        };
        assert!(matches!(
            gate(&e, &Balance::Unreadable, &BankrollPolicy::default()),
            Gate::Halt { .. }
        ));
    }

    #[test]
    fn non_positive_buyin_skips() {
        // a +EV row with a 0 (freeroll) or garbled non-positive buy-in must not Enter:
        // sizing/recording it divides by the buy-in and would poison the learned prior.
        for bad in [0.0, -5.0] {
            let e = Eval {
                ev_per_entry: 0.5,
                variance: 1.0,
                buyin: bad,
                duration_secs: 180.0,
            };
            assert_eq!(
                gate(&e, &Balance::Known(1000.0), &BankrollPolicy::default()),
                Gate::Skip,
                "buyin={bad}"
            );
        }
    }

    #[test]
    fn buyin_over_cap_skips() {
        let e = Eval {
            ev_per_entry: 0.1,
            variance: 1.0,
            buyin: 50.0,
            duration_secs: 180.0,
        };
        // 50 > 2% of 1000 = 20 ⇒ Skip even though +EV.
        assert_eq!(
            gate(&e, &Balance::Known(1000.0), &BankrollPolicy::default()),
            Gate::Skip
        );
    }

    #[test]
    fn buyin_over_abs_cap_skips_even_when_affordable() {
        // a +EV, bankroll-affordable buy-in (5 < 2% of 10000 = 200) is still Skipped
        // when it exceeds the absolute ceiling — the "smallest tier only" money cap.
        let e = Eval {
            ev_per_entry: 0.1,
            variance: 1.0,
            buyin: 5.0,
            duration_secs: 180.0,
        };
        let p = BankrollPolicy {
            max_buyin_abs: 0.25,
            ..Default::default()
        };
        assert_eq!(gate(&e, &Balance::Known(10000.0), &p), Gate::Skip);
        // at/under the cap it Enters.
        let small = Eval { buyin: 0.25, ..e };
        assert!(matches!(
            gate(&small, &Balance::Known(10000.0), &p),
            Gate::Enter { .. }
        ));
    }

    #[test]
    fn below_floor_halts() {
        let e = Eval {
            ev_per_entry: 0.1,
            variance: 1.0,
            buyin: 5.0,
            duration_secs: 180.0,
        };
        let p = BankrollPolicy {
            floor: 100.0,
            ..Default::default()
        };
        assert!(matches!(
            gate(&e, &Balance::Known(50.0), &p),
            Gate::Halt { .. }
        ));
    }

    #[test]
    fn negative_ev_skips() {
        let e = Eval {
            ev_per_entry: -0.1,
            variance: 1.0,
            buyin: 5.0,
            duration_secs: 180.0,
        };
        assert_eq!(
            gate(&e, &Balance::Known(1000.0), &BankrollPolicy::default()),
            Gate::Skip
        );
    }

    #[test]
    fn affordable_positive_ev_enters() {
        let e = Eval {
            ev_per_entry: 0.1,
            variance: 1.0,
            buyin: 5.0,
            duration_secs: 180.0,
        };
        assert!(matches!(
            gate(&e, &Balance::Known(1000.0), &BankrollPolicy::default()),
            Gate::Enter { .. }
        ));
    }
}
