//! Store-backed game-selection ledger: logs intents (what the dry-run selector
//! would buy) and, from Phase 1b, realized results. The edge prior math is the
//! reusable `core::game_select::prior`; this only sources the rows from SQLite.

use crate::connectors::store::Store;
use crate::core::game_select::candidate::Format;
use crate::core::game_select::prior;

/// A thin store-backed ledger of game intents and (later) realized results.
pub struct GameLedger<'a> {
    pub store: &'a Store,
}

impl GameLedger<'_> {
    /// log an intended entry (dry-run logs what it would buy; commits nothing).
    pub fn record_intent(
        &self,
        format: Format,
        name: &str,
        buyin: f64,
        score: f64,
        ts: i64,
    ) -> Result<(), String> {
        self.store
            .add_game_intent(format.tag(), name, buyin, score, ts)
    }

    /// record a realized entry result (Phase 1b). `net` is the scraped-balance
    /// delta; `base_ev` the model's ev at `prior_edge = 0`. Stores the realized
    /// ev adjustment `edge = net/buyin - base_ev` — the same unit the prior
    /// feeds back into `EdgeModel::evaluate`.
    pub fn record_result(
        &self,
        format: Format,
        name: &str,
        buyin: f64,
        net: f64,
        base_ev: f64,
        ts: i64,
    ) -> Result<(), String> {
        let edge = net / buyin - base_ev;
        self.store
            .add_game_result(format.tag(), name, buyin, net, edge, ts)
    }

    /// the learned edge prior for a format (0.0 when no results yet).
    pub fn prior_edge(&self, format: Format) -> f64 {
        let results = self
            .store
            .game_result_edges(format.tag())
            .unwrap_or_default();
        prior::prior_edge(&results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_and_read_prior_roundtrip() {
        let dir = std::env::temp_dir().join(format!("kgl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let st = Store::open(dir.join("t.db").to_str().unwrap()).unwrap();
        let l = GameLedger { store: &st };
        l.record_intent(Format::Spin, "spin-5", 5.0, 0.01, 1)
            .unwrap();
        assert_eq!(l.prior_edge(Format::Spin), 0.0); // intents don't move the prior; results would
    }

    #[test]
    fn record_result_stores_adjustment_and_moves_prior() {
        let dir = std::env::temp_dir().join(format!("kgl-res-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let st = Store::open(dir.join("t.db").to_str().unwrap()).unwrap();
        let l = GameLedger { store: &st };
        // a win: net = +5 on a 5.0 buy-in, base_ev = -0.05 ⇒ edge = 1.0 - (-0.05) = 1.05
        l.record_result(Format::Spin, "spin-5", 5.0, 5.0, -0.05, 1).unwrap();
        let after_win = l.prior_edge(Format::Spin);
        assert!(
            (after_win - prior::posterior_edge(0.0, 20.0, &[1.05])).abs() < 1e-9,
            "after_win={after_win}"
        );
        // a loss: edge = -1.0 + 0.05 = -0.95 ⇒ prior drops below the win-only value
        l.record_result(Format::Spin, "spin-5", 5.0, -5.0, -0.05, 2).unwrap();
        assert!(l.prior_edge(Format::Spin) < after_win);
    }
}
