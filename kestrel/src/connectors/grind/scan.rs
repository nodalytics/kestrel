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

/// Map a `list` op's `{rows:[{name,buyin,field,...}]}` to candidates. A row
/// whose buy-in is missing/unreadable (null) is skipped — money-safe, a game we
/// cannot price is not a candidate. Phase 1a treats every lobby row as a Spin.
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
        let field = row.get("field").and_then(Value::as_u64).unwrap_or(0) as u32;
        out.push(GameCandidate {
            format: Format::Spin,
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
