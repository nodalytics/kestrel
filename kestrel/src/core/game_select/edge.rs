//! Per-format expected-value models behind the `EdgeModel` trait.
//!
//! Phase 1a ships `SpinEv`; cash/MTT/SNG are later plans.

use super::candidate::{Format, GameCandidate};
use crate::core::icm::icm;
use serde_json::Value;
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

/// Single-table SNG EV from the payout ladder, priced through single-table ICM
/// ([`crate::core::icm::icm`]) — NOT a parallel ICM invented here.
///
/// `evaluate` reads the prize `payouts` ladder and `seats` from the candidate's
/// `extra` (normalised by the lobby scan's `sng_economics`) and computes the
/// per-entry EV as our starting-stack ICM equity, in buy-ins, net of the entry:
/// `base_ev = icm(equal_start_stacks(seats), payouts)[0] / buyin − 1`. The
/// additive learned prior is added on top (the [`EdgeModel`] contract), so the
/// realized ledger (`net/buyin − base_ev`) and the prior share one unit.
///
/// IDENTITY (pinned as a test): with equal starting stacks every seat's ICM
/// equity is `sum(payouts)/seats` by symmetry, so for a ladder that sums to the
/// prize pool net of fee (`seats·buyin·(1−fee_frac)`) the enter-at-start ROI is
/// exactly `−fee_frac`. The flat fail-closed seed is therefore already the
/// correct enter-at-start `base_ev`; the ladder read's selection-time job is the
/// **variance** estimate (a top-heavy ladder is higher-variance). A learned
/// prior carries the real skill edge.
///
/// FAIL-CLOSED: a missing / invalid ladder (or a non-positive buy-in, or a seat
/// count ICM cannot handle) prices `base_ev = −fee_frac ≤ 0`, so the gate Skips
/// the SNG until the ledger learns an edge — never a priced guess.
pub struct SngEv {
    /// floor on the per-entry variance proxy (the ladder-spread estimate is used
    /// when it is larger); scales the Kelly risk term in the scorer.
    pub variance_floor: f64,
    /// typical single-table SNG duration in seconds (for the per-hour currency).
    pub avg_secs: f64,
}

/// Equal starting chips for `seats` players. ICM equity is scale-invariant in
/// the chip total, so the magnitude cancels in the share — any positive constant
/// works; `1.0` each keeps the ICM sums well-conditioned.
pub fn equal_start_stacks(seats: u32) -> Vec<f64> {
    vec![1.0; seats as usize]
}

/// A clean prize ladder from `extra.payouts`: a non-empty array of finite,
/// non-negative numbers, or `None` (so the model fail-closes). Rejecting any bad
/// entry (NaN/∞/negative) is deliberate — a garbled ladder must not price a game.
fn payouts_from(extra: &Value) -> Option<Vec<f64>> {
    let arr = extra.get("payouts")?.as_array()?;
    if arr.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(arr.len());
    for v in arr {
        let x = v.as_f64()?;
        if !x.is_finite() || x < 0.0 {
            return None;
        }
        out.push(x);
    }
    Some(out)
}

/// Fail-closed sanity check on a scraped prize ladder before it is priced. A
/// malformed ladder — wrong units (cents read as dollars, fractions), too many
/// places, a non-monotone payout, or a pool larger than the entrants could fund
/// — must NOT compute a `base_ev`, or a mis-read could make a −EV SNG look +EV
/// and be entered for real money. A ladder is accepted only when ALL hold:
///  - it has at least one and at most `seats` paid places;
///  - every payout is finite and non-negative, and it is **non-increasing**
///    (a higher finish never pays less than a lower one);
///  - its sum is positive and no greater than the fee-net prize pool
///    (`seats·buyin·(1−fee_frac)`, plus a rounding tolerance) — i.e. the field
///    cannot pay out more than it paid in net of the fee.
///
/// The sum bound also guarantees, via the equal-stack ICM identity
/// (equity = sum/seats), that the enter-at-start `base_ev ≤ −fee_frac ≤ 0`, so
/// an SNG only ever clears the gate once the learned prior exceeds the fee.
fn valid_ladder(payouts: &[f64], seats: u32, buyin: f64, fee_frac: f64) -> bool {
    let p = seats as usize;
    if payouts.is_empty() || payouts.len() > p || !(buyin > 0.0 && buyin.is_finite()) {
        return false;
    }
    let mut sum = 0.0f64;
    let mut prev = f64::INFINITY;
    for &x in payouts {
        if !x.is_finite() || x < 0.0 || x > prev {
            return false; // non-finite, negative, or increasing ⇒ malformed
        }
        sum += x;
        prev = x;
    }
    if !(sum > 0.0 && sum.is_finite()) {
        return false;
    }
    let cap = seats as f64 * buyin * (1.0 - fee_frac);
    // reject a pool that exceeds the net buy-ins (catches cents/oversized units),
    // with a small relative tolerance for a legitimately full ladder's rounding.
    sum <= cap + 1e-9 * cap.max(1.0)
}

/// Per-entry variance of the prize multiple under the equal-stack finishing
/// distribution: by ICM symmetry each of the `seats` finishing positions is
/// equally likely (`1/seats`), paying `payouts[k]` (0 for unpaid places). Returns
/// the variance of `payouts[k]/buyin` over that uniform distribution — a
/// top-heavy ladder spreads the multiples further ⇒ higher variance.
fn ladder_variance(payouts: &[f64], seats: u32, buyin: f64) -> f64 {
    let p = seats as usize;
    if p == 0 || !(buyin > 0.0 && buyin.is_finite()) {
        return 0.0;
    }
    let inv = 1.0 / p as f64;
    let (mut mean, mut mean_sq) = (0.0f64, 0.0f64);
    for k in 0..p {
        let m = payouts.get(k).copied().unwrap_or(0.0) / buyin;
        mean += inv * m;
        mean_sq += inv * m * m;
    }
    (mean_sq - mean * mean).max(0.0)
}

impl EdgeModel for SngEv {
    fn evaluate(&self, c: &GameCandidate, prior_edge: f64) -> Eval {
        // seat count: the SNG table size (extra.seats, else the candidate field);
        // ICM is exact only up to 20 seats and needs at least 2 to have a ladder.
        let seats = c
            .extra
            .get("seats")
            .and_then(Value::as_u64)
            .map(|s| s as u32)
            .filter(|&s| s >= 2)
            .unwrap_or(c.field);
        let fee_frac = c
            .extra
            .get("fee_frac")
            .and_then(Value::as_f64)
            .filter(|f| f.is_finite())
            .unwrap_or(0.0)
            .max(0.0);

        // Main path: equal-stack single-table ICM over the scanned ladder. Any
        // missing/invalid input falls through to the fail-closed −fee seed.
        let priced: Option<(f64, f64)> = (|| {
            if !(c.buyin > 0.0 && c.buyin.is_finite()) || !(2..=20).contains(&seats) {
                return None;
            }
            let payouts = payouts_from(&c.extra)?;
            // fail-closed: a ladder that fails the sanity check is dropped, so the
            // model falls back to the −fee seed (never a mis-priced +EV entry).
            if !valid_ladder(&payouts, seats, c.buyin, fee_frac) {
                return None;
            }
            let equity = *icm(&equal_start_stacks(seats), &payouts).ok()?.first()?;
            let base_ev = equity / c.buyin - 1.0;
            let variance = ladder_variance(&payouts, seats, c.buyin).max(self.variance_floor);
            Some((base_ev, variance))
        })();

        let (base_ev, variance) = priced.unwrap_or((-fee_frac, self.variance_floor.max(1.0)));
        Eval {
            // additive prior in ev-per-entry units (the EdgeModel contract).
            ev_per_entry: base_ev + prior_edge,
            variance,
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
    use serde_json::json;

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

    // --- SngEv (Phase 2a / Task 1): single-table ICM ladder EV ---

    fn sng_cand(
        buyin: f64,
        seats: u32,
        payouts: Option<Vec<f64>>,
        fee_frac: Option<f64>,
    ) -> GameCandidate {
        let mut extra = serde_json::Map::new();
        extra.insert("seats".into(), json!(seats));
        if let Some(p) = payouts {
            extra.insert("payouts".into(), json!(p));
        }
        if let Some(f) = fee_frac {
            extra.insert("fee_frac".into(), json!(f));
        }
        GameCandidate {
            format: Format::Sng,
            name: "Hyper SNG 6-max".into(),
            buyin,
            field: seats,
            speed: Some("hyper".into()),
            extra: Value::Object(extra),
        }
    }

    #[test]
    fn sng_equal_stacks_roi_is_minus_fee() {
        // 6 equal-stack seats; a top-3 ladder summing to the prize pool net of the
        // fee (seats·buyin·(1−fee)) ⇒ enter-at-start ICM ROI is exactly −fee
        // (every seat's ICM equity is sum(payouts)/seats by symmetry).
        let (fee, seats, buyin) = (0.09, 6u32, 1.0);
        let pool = seats as f64 * buyin * (1.0 - fee); // 5.46
        let payouts = vec![0.5 * pool, 0.3 * pool, 0.2 * pool];
        let m = SngEv {
            variance_floor: 0.0,
            avg_secs: 600.0,
        };
        let c = sng_cand(buyin, seats, Some(payouts), Some(fee));
        let base = m.evaluate(&c, 0.0).ev_per_entry;
        assert!(
            (base - (-fee)).abs() < 1e-6,
            "enter-at-start ROI should be −fee ({}), got {base}",
            -fee
        );
    }

    #[test]
    fn sng_ev_prior_is_additive() {
        let (fee, seats, buyin) = (0.09, 6u32, 1.0);
        let pool = seats as f64 * buyin * (1.0 - fee);
        let payouts = vec![0.65 * pool, 0.35 * pool];
        let m = SngEv {
            variance_floor: 0.5,
            avg_secs: 600.0,
        };
        let c = sng_cand(buyin, seats, Some(payouts), Some(fee));
        let base = m.evaluate(&c, 0.0).ev_per_entry;
        let tilted = m.evaluate(&c, 0.20).ev_per_entry;
        assert!(
            (tilted - (base + 0.20)).abs() < 1e-9,
            "prior_edge not additive: base={base} tilted={tilted}"
        );
    }

    #[test]
    fn sng_missing_ladder_is_fail_closed() {
        // no `payouts` in extra ⇒ base_ev = −fee_frac ≤ 0, so the gate Skips it.
        let m = SngEv {
            variance_floor: 0.0,
            avg_secs: 600.0,
        };
        let c = sng_cand(1.0, 6, None, Some(0.09));
        assert!(
            m.evaluate(&c, 0.0).ev_per_entry <= 0.0,
            "a ladderless SNG must not price positive"
        );
    }

    #[test]
    fn sng_steeper_ladder_has_higher_variance() {
        // same pool, same buy-in: winner-take-all is higher-variance than a flat
        // top-3 split (the ladder-spread proxy, floor out of the way at 0).
        let (seats, buyin) = (6u32, 1.0);
        let pool = seats as f64 * buyin * (1.0 - 0.09);
        let m = SngEv {
            variance_floor: 0.0,
            avg_secs: 600.0,
        };
        let wta = sng_cand(buyin, seats, Some(vec![pool]), Some(0.09));
        let flat = sng_cand(
            buyin,
            seats,
            Some(vec![pool / 3.0, pool / 3.0, pool / 3.0]),
            Some(0.09),
        );
        assert!(
            m.evaluate(&wta, 0.0).variance > m.evaluate(&flat, 0.0).variance,
            "winner-take-all should have higher variance than a flat ladder"
        );
    }

    // --- fail-closed ladder validation (money-safety: a malformed ladder must
    //     never price a spurious +EV that would enter a real-money SNG) ---

    #[test]
    fn sng_percentage_ladder_is_never_positive_ev() {
        // a ladder read as fractions (≈1.0 total) instead of currency: well under
        // the pool, so it prices deeply −EV — never a spurious +EV.
        let m = SngEv {
            variance_floor: 0.0,
            avg_secs: 600.0,
        };
        let c = sng_cand(1.0, 6, Some(vec![0.5, 0.3, 0.2]), Some(0.09));
        assert!(
            m.evaluate(&c, 0.0).ev_per_entry <= 0.0,
            "a percentage ladder must not price +EV"
        );
    }

    #[test]
    fn sng_cents_ladder_falls_back_fail_closed() {
        // a $1 SNG whose ladder is misread in CENTS ($2.73 → 273) sums to 546,
        // far above the fee-net pool (5.46) ⇒ rejected ⇒ the −fee seed, NOT the
        // catastrophic +90 a naive equity/buyin − 1 would give.
        let fee = 0.09;
        let m = SngEv {
            variance_floor: 0.0,
            avg_secs: 600.0,
        };
        let c = sng_cand(1.0, 6, Some(vec![273.0, 164.0, 109.0]), Some(fee));
        let e = m.evaluate(&c, 0.0).ev_per_entry;
        assert!(
            (e - (-fee)).abs() < 1e-9,
            "a cents-unit ladder must fall back to the −fee seed, got {e}"
        );
    }

    #[test]
    fn sng_oversized_sum_ladder_falls_back_fail_closed() {
        // sum (18) exceeds the fee-net pool (5.46) ⇒ rejected ⇒ fail-closed seed.
        let fee = 0.09;
        let m = SngEv {
            variance_floor: 0.0,
            avg_secs: 600.0,
        };
        let c = sng_cand(1.0, 6, Some(vec![10.0, 5.0, 3.0]), Some(fee));
        assert!((m.evaluate(&c, 0.0).ev_per_entry - (-fee)).abs() < 1e-9);
    }

    #[test]
    fn sng_non_monotonic_ladder_falls_back_fail_closed() {
        // a ladder that pays a LOWER finish MORE than a higher one is malformed
        // (real prize ladders are non-increasing) ⇒ rejected ⇒ fail-closed seed.
        let fee = 0.09;
        let m = SngEv {
            variance_floor: 0.0,
            avg_secs: 600.0,
        };
        let c = sng_cand(1.0, 6, Some(vec![0.5, 1.0, 1.5]), Some(fee));
        assert!((m.evaluate(&c, 0.0).ev_per_entry - (-fee)).abs() < 1e-9);
    }
}
