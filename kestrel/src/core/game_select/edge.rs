//! Per-format expected-value models behind the `EdgeModel` trait.
//!
//! Phase 1a ships `SpinEv`; cash/MTT/SNG are later plans.

use super::candidate::{Format, GameCandidate};
use std::collections::HashMap;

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

/// Expected value for a tournament entry (MTT or single-table SNG) — the
/// Phase-2 tournament `EdgeModel`, landed here as a conservative, LEARNABLE
/// seed so tournaments are first-class candidates now, not a spin-only pilot.
///
/// This increment: the per-entry EV is a configured net-ROI **seed** plus the
/// additive learned prior — structurally identical to [`SpinEv`], honouring the
/// Bayesian loop (`base_ev + prior_edge`; realized `net/buyin − base_ev` fed
/// back). `base_roi` defaults to `−fee_frac` (a break-even field minus the entry
/// fee), so an un-seeded tournament is **fail-closed**: the gate Skips it
/// (ev ≤ 0) until either the ledger learns a positive edge or the connector
/// config seeds a positive modeled ROI.
///
/// NEXT INCREMENT (clearly scoped — deliberately NOT a parallel ICM invented
/// here): replace the flat `base_roi` seed with a proper **field-ICM ROI**
/// computed from the live tournament field state — the prize ladder,
/// players-left, blinds/ante and our stack from the connector's tournament HUD
/// — via the EXISTING [`crate::core::icm`] machinery (`icm`, `icm_mw`,
/// `field_icm`). That turns `base_roi` from a config seed into a per-tournament
/// model value, without changing this trait or the director.
pub struct TournamentEv {
    /// modeled net ROI per entry in buy-ins at `prior_edge = 0` (sim/ICM-seeded;
    /// conservative default ≤ 0). This is the `base_ev`.
    pub base_roi: f64,
    /// per-entry variance proxy (tournaments are high-variance; it scales the
    /// Kelly risk term in the scorer). A placeholder until the ICM increment
    /// derives it from the prize ladder + field size.
    pub variance: f64,
    /// typical entry duration in seconds (for the per-hour common currency).
    pub avg_secs: f64,
}

impl TournamentEv {
    /// A fail-closed default from the entry fee alone: `base_roi = −fee_frac`
    /// (a break-even field, minus the fee), a high variance proxy, and a long
    /// typical duration. Priced this way a tournament only clears the gate once
    /// the ledger learns a positive edge (or the config seeds one).
    pub fn from_fee(fee_frac: f64, avg_secs: f64) -> Self {
        TournamentEv {
            base_roi: -fee_frac,
            variance: 1.0,
            avg_secs,
        }
    }
}

impl EdgeModel for TournamentEv {
    fn evaluate(&self, c: &GameCandidate, prior_edge: f64) -> Eval {
        // additive prior in ev-per-entry units (the EdgeModel contract), as SpinEv.
        Eval {
            ev_per_entry: self.base_roi + prior_edge,
            variance: self.variance.max(0.0),
            buyin: c.buyin,
            duration_secs: self.avg_secs,
        }
    }
}

/// A per-format registry of [`EdgeModel`]s so the director prices spin, MTT,
/// SNG (and later cash) candidates each with the RIGHT model, then compares
/// them on the one common growth-score currency. A format with no registered
/// model is left **unpriced**: the director Skips it (fail-closed — never play a
/// game we cannot price). This is the game-type-extensibility seam — adding a
/// format is registering a model, not special-casing the loop.
#[derive(Default)]
pub struct EdgeBook<'a> {
    models: HashMap<Format, &'a dyn EdgeModel>,
}

impl<'a> EdgeBook<'a> {
    pub fn new() -> Self {
        EdgeBook {
            models: HashMap::new(),
        }
    }

    /// Register `model` for `format` (builder style).
    pub fn with(mut self, format: Format, model: &'a dyn EdgeModel) -> Self {
        self.models.insert(format, model);
        self
    }

    /// The model for a format, or `None` if that format is unpriced.
    pub fn model_for(&self, format: Format) -> Option<&'a dyn EdgeModel> {
        self.models.get(&format).copied()
    }

    /// True when no format has a model (the director then enters nothing).
    pub fn is_empty(&self) -> bool {
        self.models.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::game_select::candidate::{Format, GameCandidate};

    fn tourney_cand(buyin: f64) -> GameCandidate {
        GameCandidate {
            format: Format::Mtt,
            name: "Daily $1".into(),
            buyin,
            field: 500,
            speed: Some("turbo".into()),
            extra: serde_json::Value::Null,
        }
    }

    #[test]
    fn tournament_ev_prior_is_additive() {
        let m = TournamentEv {
            base_roi: 0.05,
            variance: 2.0,
            avg_secs: 3600.0,
        };
        let c = tourney_cand(1.0);
        let base = m.evaluate(&c, 0.0).ev_per_entry;
        assert!((base - 0.05).abs() < 1e-9);
        let tilted = m.evaluate(&c, 0.20).ev_per_entry;
        assert!(
            (tilted - (base + 0.20)).abs() < 1e-9,
            "not additive: {tilted}"
        );
    }

    #[test]
    fn tournament_from_fee_is_fail_closed_negative() {
        // an un-seeded tournament (base = −fee) has ev ≤ 0 at prior 0, so the gate
        // Skips it until the ledger learns an edge: we never play on a guess.
        let m = TournamentEv::from_fee(0.09, 3600.0);
        assert!(m.evaluate(&tourney_cand(1.0), 0.0).ev_per_entry < 0.0);
    }

    #[test]
    fn edge_book_dispatches_by_format_and_leaves_cash_unpriced() {
        let spin = SpinEv {
            multipliers: vec![(0.5, 2.0), (0.5, 0.0)],
            rake: 0.05,
            avg_secs: 180.0,
        };
        let tourney = TournamentEv::from_fee(0.09, 3600.0);
        let book = EdgeBook::new()
            .with(Format::Spin, &spin)
            .with(Format::Mtt, &tourney)
            .with(Format::Sng, &tourney);
        assert!(book.model_for(Format::Spin).is_some());
        assert!(book.model_for(Format::Mtt).is_some());
        assert!(book.model_for(Format::Sng).is_some());
        assert!(book.model_for(Format::Cash).is_none()); // no model → unpriced → Skipped
        assert!(!book.is_empty());
    }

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
