//! Per-format expected-value models behind the `EdgeModel` trait.
//!
//! Phase 1a ships `SpinEv`; cash/MTT/SNG are later plans.

use super::candidate::GameCandidate;

/// A candidate's economics reduced to the quantities the scorer needs.
/// `ev_per_entry` is in buy-ins, net of rake; `variance` is the per-entry
/// variance of the prize multiple; `duration_secs` is one game's length.
#[derive(Clone, Copy, Debug)]
pub struct Eval {
    pub ev_per_entry: f64,
    pub variance: f64,
    pub buyin: f64,
    pub duration_secs: f64,
}

/// Turns a candidate (plus a learned edge prior) into an `Eval`.
///
/// CONTRACT: `prior_edge` is an ADDITIVE adjustment in ev-per-entry units —
/// `evaluate(c, x).ev_per_entry == evaluate(c, 0.0).ev_per_entry + x` must hold.
/// The director/ledger depend on this: they recover `base_ev` (the zero-prior ev)
/// as `eval.ev_per_entry − prior` and store the realized edge as `net/buyin − base_ev`,
/// then feed that back as the next `prior_edge`. A model that treated `prior_edge`
/// non-additively (e.g. a multiplier) would store wrong-unit edges and corrupt the
/// learned prior. A new format's model (cash/MTT in Phase 2) must honour this.
pub trait EdgeModel {
    fn evaluate(&self, c: &GameCandidate, prior_edge: f64) -> Eval;
}

/// Spin / jackpot-SNG EV from a configured multiplier distribution.
///
/// `multipliers` is `(probability, prize-multiple)` pairs — the ACR spin
/// payout table, configured (not scraped) in Phase 1a. `rake` is the fraction
/// taken from the pool; `avg_secs` is a typical spin's length.
pub struct SpinEv {
    pub multipliers: Vec<(f64, f64)>,
    pub rake: f64,
    pub avg_secs: f64,
}

impl EdgeModel for SpinEv {
    fn evaluate(&self, c: &GameCandidate, prior_edge: f64) -> Eval {
        // mean prize multiple of the distribution
        let mu: f64 = self.multipliers.iter().map(|(p, m)| p * m).sum();
        // base ev of the fair pool share (= mu buy-ins), net of rake, in buy-ins;
        // prior_edge is an ADDITIVE adjustment in those same ev-per-entry units, so
        // the realized ledger (net/buyin − base_ev) and the prior share one unit.
        let base_ev = mu * (1.0 - self.rake) - 1.0;
        let ev_per_entry = base_ev + prior_edge;
        let variance: f64 = self
            .multipliers
            .iter()
            .map(|(p, m)| p * (m - mu).powi(2))
            .sum();
        Eval {
            ev_per_entry,
            variance,
            buyin: c.buyin,
            duration_secs: self.avg_secs,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::game_select::candidate::{Format, GameCandidate};

    #[test]
    fn spin_ev_is_multiplier_dist_times_equity_minus_rake() {
        // 2-outcome synthetic spin: 50% pays 2x, 50% pays 0x; 3-max so fair equity share = 1/3.
        let m = SpinEv {
            multipliers: vec![(0.5, 2.0), (0.5, 0.0)],
            rake: 0.05,
            avg_secs: 180.0,
        };
        let c = GameCandidate {
            format: Format::Spin,
            name: "spin".into(),
            buyin: 5.0,
            field: 3,
            speed: None,
            extra: serde_json::Value::Null,
        };
        // prior_edge = 0.0 → fair: expected prize multiple = 0.5*2 + 0.5*0 = 1.0 of the 3-way pot;
        // our fair share = 1.0 of our own buy-in before rake, minus 5% rake ⇒ ev_per_entry = -0.05.
        let e = m.evaluate(&c, 0.0);
        assert!(
            (e.ev_per_entry - (-0.05)).abs() < 1e-9,
            "ev={}",
            e.ev_per_entry
        );
        assert_eq!(e.buyin, 5.0);
        assert_eq!(e.duration_secs, 180.0);
        assert!(e.variance > 0.0);
    }

    #[test]
    fn spin_ev_edge_raises_ev() {
        let m = SpinEv {
            multipliers: vec![(0.5, 2.0), (0.5, 0.0)],
            rake: 0.05,
            avg_secs: 180.0,
        };
        let c = GameCandidate {
            format: Format::Spin,
            name: "s".into(),
            buyin: 5.0,
            field: 3,
            speed: None,
            extra: serde_json::Value::Null,
        };
        assert!(m.evaluate(&c, 0.10).ev_per_entry > m.evaluate(&c, 0.0).ev_per_entry);
    }

    #[test]
    fn spin_ev_prior_is_additive_in_ev_units() {
        // prior_edge must be an additive adjustment in ev-per-entry units, so the
        // realized ledger (net/buyin − base_ev) and the prior share one unit.
        let m = SpinEv {
            multipliers: vec![(0.5, 2.0), (0.5, 0.0)],
            rake: 0.05,
            avg_secs: 180.0,
        };
        let c = GameCandidate {
            format: Format::Spin,
            name: "s".into(),
            buyin: 5.0,
            field: 3,
            speed: None,
            extra: serde_json::Value::Null,
        };
        let base = m.evaluate(&c, 0.0).ev_per_entry; // -0.05
        let tilted = m.evaluate(&c, 0.20).ev_per_entry;
        assert!(
            (tilted - (base + 0.20)).abs() < 1e-9,
            "prior_edge not additive: base={base} tilted={tilted}"
        );
    }
}
