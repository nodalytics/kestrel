//! Common-currency scorer: reduce an `Eval` to risk-adjusted expected
//! bankroll growth **per hour**, so spins / cash / MTT / SNG compare on one
//! axis. v1 heuristic — the coefficients are design defaults, tunable.

use super::edge::Eval;

/// Fractional-Kelly multiplier applied to the raw edge (design default; tunable).
pub const KELLY_FRACTION: f64 = 0.25;

/// Risk-adjusted expected bankroll growth **per hour** for one candidate:
/// per-entry fractional-Kelly log-growth, scaled by entries/hour.
pub fn growth_score(e: &Eval, bankroll: f64) -> f64 {
    if bankroll <= 0.0 || e.duration_secs <= 0.0 {
        return 0.0;
    }
    let frac = e.buyin / bankroll; // stake as a fraction of bankroll
    let edge_bb = e.ev_per_entry * frac; // expected bankroll fraction gained per entry
    let var_frac = e.variance * frac * frac; // variance in (bankroll fraction)^2
    let k = KELLY_FRACTION * edge_bb;
    let per_entry = k - 0.5 * k * k * var_frac;
    let entries_per_hour = 3600.0 / e.duration_secs;
    per_entry * entries_per_hour
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn higher_ev_scores_higher_same_shape() {
        let lo = Eval {
            ev_per_entry: 0.02,
            variance: 1.0,
            buyin: 5.0,
            duration_secs: 180.0,
        };
        let hi = Eval {
            ev_per_entry: 0.10,
            variance: 1.0,
            buyin: 5.0,
            duration_secs: 180.0,
        };
        assert!(growth_score(&hi, 1000.0) > growth_score(&lo, 1000.0));
    }

    #[test]
    fn faster_game_scores_higher_same_edge() {
        let slow = Eval {
            ev_per_entry: 0.05,
            variance: 1.0,
            buyin: 5.0,
            duration_secs: 600.0,
        };
        let fast = Eval {
            ev_per_entry: 0.05,
            variance: 1.0,
            buyin: 5.0,
            duration_secs: 120.0,
        };
        assert!(growth_score(&fast, 1000.0) > growth_score(&slow, 1000.0));
    }

    #[test]
    fn negative_ev_scores_below_zero() {
        let neg = Eval {
            ev_per_entry: -0.05,
            variance: 1.0,
            buyin: 5.0,
            duration_secs: 180.0,
        };
        assert!(growth_score(&neg, 1000.0) < 0.0);
    }
}
