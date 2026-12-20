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
}
