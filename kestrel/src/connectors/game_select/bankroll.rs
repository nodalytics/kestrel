//! Bankroll policy and the entry gate.
//!
//! The bankroll is the scraped live balance; an unreadable balance must never
//! be sized or gated off — it Halts. Policy numbers are design defaults (tunable).

use super::edge::Eval;
use super::score::KELLY_FRACTION;
use crate::connectors::digit_vision::NumberReading;

/// The scraped bankroll: a confident amount, or an unreadable/garbled read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Balance {
    Known(f64),
    Unreadable,
}

/// Buy-in cap as a fraction of bankroll (design default; tunable).
pub const MAX_BUYIN_FRAC: f64 = 0.02;

/// The bankroll rules an entry must satisfy.
#[derive(Clone, Copy, Debug)]
pub struct BankrollPolicy {
    pub kelly_fraction: f64,
    pub max_buyin_frac: f64,
    pub floor: f64,
}

impl Default for BankrollPolicy {
    fn default() -> Self {
        BankrollPolicy {
            kelly_fraction: KELLY_FRACTION,
            max_buyin_frac: MAX_BUYIN_FRAC,
            floor: 0.0,
        }
    }
}

/// The gate's decision for one candidate.
#[derive(Clone, Debug, PartialEq)]
pub enum Gate {
    Enter { buyin: f64 },
    Skip,
    Halt { reason: String },
}

/// Map a digit reading to a `Balance`: `Known` only when confidently read.
pub fn balance_of(r: &NumberReading) -> Balance {
    match (r.reliable, r.value) {
        (true, Some(v)) => Balance::Known(v),
        _ => Balance::Unreadable,
    }
}

/// Decide whether to enter, skip, or halt for one evaluated candidate.
pub fn gate(e: &Eval, bal: &Balance, p: &BankrollPolicy) -> Gate {
    let bankroll = match bal {
        Balance::Unreadable => {
            return Gate::Halt { reason: "balance unreadable".into() };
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
    if e.buyin > p.max_buyin_frac * bankroll {
        return Gate::Skip;
    }
    Gate::Enter { buyin: e.buyin }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_balance_halts() {
        let e = Eval { ev_per_entry: 0.1, variance: 1.0, buyin: 5.0, duration_secs: 180.0 };
        assert!(matches!(gate(&e, &Balance::Unreadable, &BankrollPolicy::default()), Gate::Halt { .. }));
    }

    #[test]
    fn buyin_over_cap_skips() {
        let e = Eval { ev_per_entry: 0.1, variance: 1.0, buyin: 50.0, duration_secs: 180.0 };
        // 50 > 2% of 1000 = 20 ⇒ Skip even though +EV.
        assert_eq!(gate(&e, &Balance::Known(1000.0), &BankrollPolicy::default()), Gate::Skip);
    }

    #[test]
    fn below_floor_halts() {
        let e = Eval { ev_per_entry: 0.1, variance: 1.0, buyin: 5.0, duration_secs: 180.0 };
        let p = BankrollPolicy { floor: 100.0, ..Default::default() };
        assert!(matches!(gate(&e, &Balance::Known(50.0), &p), Gate::Halt { .. }));
    }

    #[test]
    fn negative_ev_skips() {
        let e = Eval { ev_per_entry: -0.1, variance: 1.0, buyin: 5.0, duration_secs: 180.0 };
        assert_eq!(gate(&e, &Balance::Known(1000.0), &BankrollPolicy::default()), Gate::Skip);
    }

    #[test]
    fn affordable_positive_ev_enters() {
        let e = Eval { ev_per_entry: 0.1, variance: 1.0, buyin: 5.0, duration_secs: 180.0 };
        assert!(matches!(gate(&e, &Balance::Known(1000.0), &BankrollPolicy::default()), Gate::Enter { .. }));
    }

    #[test]
    fn balance_of_requires_reliable_and_value() {
        let good = NumberReading { value: Some(5.0), text: "5".into(), reliable: true };
        assert_eq!(balance_of(&good), Balance::Known(5.0));
        let unreliable = NumberReading { value: Some(5.0), text: "5".into(), reliable: false };
        assert_eq!(balance_of(&unreliable), Balance::Unreadable);
        let novalue = NumberReading { value: None, text: "".into(), reliable: true };
        assert_eq!(balance_of(&novalue), Balance::Unreadable);
    }
}
