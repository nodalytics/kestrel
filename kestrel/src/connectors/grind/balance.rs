//! Adapter: a desktop digit reading → the decision core's `Balance`.
//!
//! This is the connection-specific half of the bankroll read; the policy and
//! gate that consume `Balance` live in `core::game_select::bankroll`, so an
//! API connector supplies its own `Balance` without touching the core.

use crate::connectors::digit_vision::NumberReading;
use crate::core::game_select::bankroll::Balance;

/// Map a digit reading to a `Balance`: `Known` only when confidently read
/// (reliable and a value present), else `Unreadable` (money-safe).
pub fn balance_of(r: &NumberReading) -> Balance {
    match (r.reliable, r.value) {
        (true, Some(v)) => Balance::Known(v),
        _ => Balance::Unreadable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn balance_of_requires_reliable_and_value() {
        let good = NumberReading {
            value: Some(5.0),
            text: "5".into(),
            reliable: true,
        };
        assert_eq!(balance_of(&good), Balance::Known(5.0));
        let unreliable = NumberReading {
            value: Some(5.0),
            text: "5".into(),
            reliable: false,
        };
        assert_eq!(balance_of(&unreliable), Balance::Unreadable);
        let novalue = NumberReading {
            value: None,
            text: "".into(),
            reliable: true,
        };
        assert_eq!(balance_of(&novalue), Balance::Unreadable);
    }
}
