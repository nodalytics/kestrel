//! Bounded, single-pass lobby scan for the selection dry-run.
//!
//! `scan_lobby` drives the connector's `list` and `scroll` ops to read the
//! first few pages of the lobby into `GameCandidate`s; `parse_lobby_rows` is
//! the pure row→candidate step. The scan is a single pass under an action
//! budget — it never loops the lobby hunting for a better game.

use crate::connectors::connector::{Transport, Vars};
use crate::core::game_select::candidate::{Format, GameCandidate};
use serde_json::{json, Value};

/// How far a single scan pass may go.
pub struct LobbyCfg {
    pub rows_per_page: u32,
    pub max_pages: u32,
    pub action_budget: u32,
}

/// Classify a lobby row into a game format (kind). Prefers an explicit
/// `kind`/`format`/`type` field, then falls back to keywords in the game name.
/// Returns `None` when the row cannot be categorised — fail-closed: a game we
/// cannot even classify is not enumerated (the director would have no model for
/// it anyway). Spin / jackpot SNGs → `Spin`; single-table sit-and-gos → `Sng`;
/// multi-table tournaments → `Mtt`; ring games → `Cash`.
pub fn classify_row(row: &Value) -> Option<Format> {
    let tag = |s: &str| -> Option<Format> {
        let s = s.to_ascii_lowercase();
        if s.contains("spin") || s.contains("jackpot") || s.contains("windfall") {
            Some(Format::Spin)
        } else if s.contains("mtt")
            || s.contains("tourney")
            || s.contains("tournament")
            || s.contains("multi")
        {
            Some(Format::Mtt)
        } else if s.contains("sng")
            || s.contains("sit & go")
            || s.contains("sit and go")
            || s.contains("sit-and-go")
            || s.contains("sit n go")
            || s.contains("sitngo")
        {
            Some(Format::Sng)
        } else if s.contains("cash") || s.contains("ring") {
            Some(Format::Cash)
        } else {
            None
        }
    };
    // 1) an explicit kind/format/type column wins.
    for key in ["kind", "format", "type"] {
        if let Some(s) = row.get(key).and_then(Value::as_str) {
            if let Some(f) = tag(s) {
                return Some(f);
            }
        }
    }
    // 2) otherwise infer from the game name's keywords.
    if let Some(name) = row.get("name").and_then(Value::as_str) {
        if let Some(f) = tag(name) {
            return Some(f);
        }
    }
    None
}

/// Map a `list` op's `{rows:[{name,buyin,field,...}]}` to candidates, each
/// classified to its game format (spin / MTT / SNG / cash) so tournaments are
/// enumerated alongside spins. A row whose buy-in is missing/unreadable (null)
/// is skipped — money-safe, a game we cannot price is not a candidate; a row we
/// cannot classify is also skipped (fail-closed). The whole row is kept in
/// `extra`, so a format's EV model (e.g. a tournament's fee / prize pool /
/// late-reg / field) reads what it needs without a schema change here.
pub fn parse_lobby_rows(raw: &Value) -> Vec<GameCandidate> {
    let mut out = Vec::new();
    let rows = match raw.get("rows").and_then(Value::as_array) {
        Some(r) => r,
        None => return out,
    };
    for row in rows {
        let name = row
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if name.is_empty() {
            continue;
        }
        // buy-in is required and must be a readable number; skip the row otherwise (money-safe).
        let buyin = match row.get("buyin").and_then(Value::as_f64) {
            Some(b) => b,
            None => continue,
        };
        // classify the format; an unclassifiable row is not a candidate (fail-closed).
        let format = match classify_row(row) {
            Some(f) => f,
            None => continue,
        };
        let field = row.get("field").and_then(Value::as_u64).unwrap_or(0) as u32;
        out.push(GameCandidate {
            format,
            name,
            buyin,
            field,
            speed: row.get("speed").and_then(Value::as_str).map(str::to_string),
            extra: row.clone(),
        });
    }
    out
}

/// One bounded single pass: `list`, then up to `max_pages-1` `scroll`+`list`,
/// de-duplicating by game name, stopping at `max_pages`, when the action budget
/// is spent, or when a page adds nothing new.
pub fn scan_lobby(t: &mut dyn Transport, cfg: &LobbyCfg) -> Result<Vec<GameCandidate>, String> {
    let vars = Vars::new();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut actions: u32 = 0;
    for page in 0..cfg.max_pages {
        if actions >= cfg.action_budget {
            break;
        }
        let listed = t
            .call(&json!({"op": "list"}), &vars)
            .map_err(|e| e.to_string())?;
        actions += 1;
        let mut new_on_page = 0;
        for c in parse_lobby_rows(&listed) {
            if seen.insert(c.name.clone()) {
                out.push(c);
                new_on_page += 1;
            }
        }
        // end the pass early once a page (after the first) adds nothing new.
        if page > 0 && new_on_page == 0 {
            break;
        }
        // scroll to the next page unless this was the last allowed page or the budget is spent.
        if page + 1 < cfg.max_pages && actions < cfg.action_budget {
            t.call(
                &json!({"op": "scroll", "dir": "down", "amount": cfg.rows_per_page as i64}),
                &vars,
            )
            .map_err(|e| e.to_string())?;
            actions += 1;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectors::connector::CallError;

    struct FakeLobby {
        lists: u32,
        scrolls: u32,
    }
    impl FakeLobby {
        fn returning_same_row() -> Self {
            FakeLobby {
                lists: 0,
                scrolls: 0,
            }
        }
        fn list_calls(&self) -> u32 {
            self.lists
        }
        fn scroll_calls(&self) -> u32 {
            self.scrolls
        }
    }
    impl Transport for FakeLobby {
        fn call(&mut self, route: &Value, _vars: &Vars) -> Result<Value, CallError> {
            match route.get("op").and_then(Value::as_str).unwrap_or("") {
                "list" => {
                    self.lists += 1;
                    Ok(json!({"rows":[{"name":"spin-5","buyin":5.0,"field":3}]}))
                }
                "scroll" => {
                    self.scrolls += 1;
                    Ok(json!({"ok": true}))
                }
                other => Err(CallError::Other(format!("unexpected op {other}"))),
            }
        }
    }

    #[test]
    fn parse_skips_unreadable_rows() {
        let raw = json!({"rows":[
            {"name":"spin-5","buyin":5.0,"field":3},
            {"name":"spin-?","buyin":null,"field":3}   // unreadable buyin → skipped
        ]});
        let got = parse_lobby_rows(&raw);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name, "spin-5");
    }

    #[test]
    fn classify_covers_spin_mtt_sng_cash_and_unknown() {
        assert_eq!(
            classify_row(&json!({"name":"Spin & Go $5"})),
            Some(Format::Spin)
        );
        assert_eq!(
            classify_row(&json!({"name":"$1 Jackpot"})),
            Some(Format::Spin)
        );
        assert_eq!(
            classify_row(&json!({"name":"Daily Deepstack MTT"})),
            Some(Format::Mtt)
        );
        assert_eq!(
            classify_row(&json!({"name":"Hyper Sit & Go"})),
            Some(Format::Sng)
        );
        assert_eq!(
            classify_row(&json!({"name":"NLHE Cash 6-max"})),
            Some(Format::Cash)
        );
        // an explicit kind column overrides a misleading name.
        assert_eq!(
            classify_row(&json!({"name":"The Big One","kind":"mtt"})),
            Some(Format::Mtt)
        );
        // an unclassifiable row is None (fail-closed → not enumerated).
        assert_eq!(classify_row(&json!({"name":"Mystery Game 7"})), None);
    }

    #[test]
    fn parse_enumerates_tournaments_alongside_spins() {
        let raw = json!({"rows":[
            {"name":"Spin & Go","buyin":0.25,"field":3},
            {"name":"Daily MTT","buyin":1.0,"field":500,"speed":"turbo"},
            {"name":"Hyper SNG","buyin":0.50,"field":6},
            {"name":"NLHE Cash","buyin":0.10},        // cash: classified but unpriced downstream
            {"name":"Mystery 7","buyin":0.25}          // unknown → skipped (fail-closed)
        ]});
        let got = parse_lobby_rows(&raw);
        let kinds: Vec<_> = got.iter().map(|c| (c.name.as_str(), c.format)).collect();
        assert_eq!(
            kinds,
            vec![
                ("Spin & Go", Format::Spin),
                ("Daily MTT", Format::Mtt),
                ("Hyper SNG", Format::Sng),
                ("NLHE Cash", Format::Cash),
            ]
        );
    }

    #[test]
    fn scan_is_bounded_and_dedups() {
        // fake transport returns the same single row on every `list`; scroll is a no-op.
        let mut t = FakeLobby::returning_same_row();
        let cfg = LobbyCfg {
            rows_per_page: 1,
            max_pages: 5,
            action_budget: 100,
        };
        let got = scan_lobby(&mut t, &cfg).unwrap();
        assert_eq!(got.len(), 1); // de-duped across pages
        assert!(t.list_calls() <= 5); // never exceeds max_pages
        assert!(t.scroll_calls() <= 4);
    }
}
