//! The bounded dry-run director: one cycle = read balance → (halt on unreadable
//! / below floor) → scan the lobby → score + gate every candidate → pick the
//! best `Enter` by growth score → log the intended buy-in. It commits nothing
//! (only `list`/`scroll` reads) and is bounded by a hard circuit breaker.

use crate::connectors::connector::Transport;
use crate::connectors::grind::ledger::GameLedger;
use crate::connectors::grind::scan::{scan_lobby, LobbyCfg};
use crate::core::game_select::bankroll::{gate, Balance, BankrollPolicy, Gate};
use crate::core::game_select::candidate::GameCandidate;
use crate::core::game_select::edge::EdgeModel;
use crate::core::game_select::score::growth_score;

/// The hard circuit breaker: the loop runs at most `max_cycles` and stops once
/// `max_session_secs` of wall-clock have passed.
pub struct Breaker {
    pub max_cycles: u32,
    pub max_session_secs: u64,
}

/// Everything one dry-run needs besides the transport, ledger, balance source and clock.
pub struct DirectorCfg<'a> {
    pub lobby: LobbyCfg,
    pub policy: BankrollPolicy,
    pub breaker: Breaker,
    pub edge: &'a dyn EdgeModel,
}

/// What one cycle decided.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    WouldEnter { name: String, buyin: f64 },
    Idle,
    Halted { reason: String },
}

/// Run the bounded dry-run loop. `read_balance` reads through the same transport
/// the director drives (so there is one connection); it and `now_secs` are
/// injected so the loop is deterministic under test. Returns one `Outcome` per
/// cycle, in order; a `Halted` outcome ends the run.
pub fn run_dry<F: FnMut(&mut dyn Transport) -> Balance>(
    t: &mut dyn Transport,
    cfg: &DirectorCfg,
    ledger: &GameLedger,
    mut read_balance: F,
    now_secs: &dyn Fn() -> u64,
) -> Result<Vec<Outcome>, String> {
    let start = now_secs();
    let mut outcomes = Vec::new();
    for _cycle in 0..cfg.breaker.max_cycles {
        // time circuit breaker: surface the trip (a silent break would be indistinguishable
        // from a clean finish — exit 0, no reason — and a cut-short session must be visible).
        if now_secs().saturating_sub(start) >= cfg.breaker.max_session_secs {
            outcomes.push(Outcome::Halted {
                reason: format!("session time cap {}s reached", cfg.breaker.max_session_secs),
            });
            break;
        }
        let bal = read_balance(&mut *t);
        // pre-scan safety: never scan or size on an unreadable balance or one below the floor.
        let bankroll = match bal {
            Balance::Unreadable => {
                outcomes.push(Outcome::Halted {
                    reason: "balance unreadable".into(),
                });
                break;
            }
            Balance::Known(v) if v < cfg.policy.floor => {
                outcomes.push(Outcome::Halted {
                    reason: format!("bankroll {v:.2} below floor {:.2}", cfg.policy.floor),
                });
                break;
            }
            Balance::Known(v) => v,
        };

        let candidates = scan_lobby(t, &cfg.lobby)?;
        let mut best: Option<(f64, &GameCandidate, f64)> = None; // (growth score, candidate, buyin)
        let mut halt: Option<String> = None;
        for c in &candidates {
            let prior = ledger.prior_edge(c.format);
            let eval = cfg.edge.evaluate(c, prior);
            match gate(&eval, &bal, &cfg.policy) {
                Gate::Enter { buyin } => {
                    let s = growth_score(&eval, bankroll);
                    if best.as_ref().map(|(bs, _, _)| s > *bs).unwrap_or(true) {
                        best = Some((s, c, buyin));
                    }
                }
                Gate::Skip => {}
                Gate::Halt { reason } => {
                    halt = Some(reason);
                    break;
                }
            }
        }
        if let Some(reason) = halt {
            outcomes.push(Outcome::Halted { reason });
            break;
        }
        match best {
            Some((score, cand, buyin)) => {
                ledger.record_intent(cand.format, &cand.name, buyin, score, now_secs() as i64)?;
                outcomes.push(Outcome::WouldEnter {
                    name: cand.name.clone(),
                    buyin,
                });
            }
            None => outcomes.push(Outcome::Idle),
        }
    }
    Ok(outcomes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectors::connector::{CallError, Vars};
    use crate::connectors::store::Store;
    use crate::core::game_select::edge::SpinEv;
    use serde_json::{json, Value};

    /// a fake lobby transport: `list` returns canned rows; `scroll` is a no-op;
    /// any other (commit-tier) op is an error and is counted — the dry-run must issue none.
    struct FakeTable {
        rows: Value,
        lists: u32,
        commits: u32,
    }
    impl FakeTable {
        fn with(rows: Value) -> Self {
            FakeTable {
                rows,
                lists: 0,
                commits: 0,
            }
        }
    }
    impl Transport for FakeTable {
        fn call(&mut self, route: &Value, _vars: &Vars) -> Result<Value, CallError> {
            match route.get("op").and_then(Value::as_str).unwrap_or("") {
                "list" => {
                    self.lists += 1;
                    Ok(self.rows.clone())
                }
                "scroll" => Ok(json!({"ok": true})),
                other => {
                    self.commits += 1;
                    Err(CallError::Other(format!("commit op {other} in dry-run")))
                }
            }
        }
    }

    fn profitable_spin() -> SpinEv {
        // mu = 1.25 → ev = 1.25*0.95 - 1 = +0.1875 (profitable), variance > 0
        SpinEv {
            multipliers: vec![(0.5, 2.5), (0.5, 0.0)],
            rake: 0.05,
            avg_secs: 180.0,
        }
    }

    fn temp_store(tag: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("kgd-{}-{}", tag, std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Store::open(dir.join("t.db").to_str().unwrap()).unwrap()
    }

    fn cfg<'a>(edge: &'a SpinEv, max_cycles: u32) -> DirectorCfg<'a> {
        DirectorCfg {
            lobby: LobbyCfg {
                rows_per_page: 1,
                max_pages: 1,
                action_budget: 10,
            },
            policy: BankrollPolicy::default(),
            breaker: Breaker {
                max_cycles,
                max_session_secs: 3600,
            },
            edge,
        }
    }

    #[test]
    fn picks_highest_growth_and_logs_intent() {
        let edge = profitable_spin();
        let mut t = FakeTable::with(json!({"rows":[
            {"name":"spin-5","buyin":5.0,"field":3},
            {"name":"spin-10","buyin":10.0,"field":3}
        ]}));
        let st = temp_store("pick");
        let ledger = GameLedger { store: &st };
        let clock = || 0u64;
        let out = run_dry(
            &mut t,
            &cfg(&edge, 1),
            &ledger,
            |_t: &mut dyn Transport| Balance::Known(1000.0),
            &clock,
        )
        .unwrap();
        assert_eq!(out.len(), 1);
        // higher buy-in → higher bankroll-fraction edge → higher growth score at equal +EV.
        assert_eq!(
            out[0],
            Outcome::WouldEnter {
                name: "spin-10".into(),
                buyin: 10.0
            }
        );
        assert_eq!(st.game_intent_count().unwrap(), 1);
        assert_eq!(t.commits, 0);
    }

    #[test]
    fn unreadable_balance_halts_immediately() {
        let edge = profitable_spin();
        let mut t = FakeTable::with(json!({"rows":[{"name":"spin-5","buyin":5.0,"field":3}]}));
        let st = temp_store("halt");
        let ledger = GameLedger { store: &st };
        let clock = || 0u64;
        let out = run_dry(
            &mut t,
            &cfg(&edge, 5),
            &ledger,
            |_t: &mut dyn Transport| Balance::Unreadable,
            &clock,
        )
        .unwrap();
        assert!(matches!(out.as_slice(), [Outcome::Halted { .. }]));
        assert_eq!(t.lists, 0); // halted before scanning
    }

    #[test]
    fn empty_lobby_idles_no_commit_no_rescan() {
        let edge = profitable_spin();
        let mut t = FakeTable::with(json!({"rows": []}));
        let st = temp_store("idle");
        let ledger = GameLedger { store: &st };
        let clock = || 0u64;
        let out = run_dry(
            &mut t,
            &cfg(&edge, 1),
            &ledger,
            |_t: &mut dyn Transport| Balance::Known(1000.0),
            &clock,
        )
        .unwrap();
        assert_eq!(out, vec![Outcome::Idle]);
        assert_eq!(t.commits, 0);
        assert_eq!(t.lists, 1); // one scan pass this cycle
    }

    #[test]
    fn time_breaker_halts_with_surfaced_reason() {
        let edge = profitable_spin();
        let mut t = FakeTable::with(json!({"rows":[{"name":"spin-5","buyin":5.0,"field":3}]}));
        let st = temp_store("time");
        let ledger = GameLedger { store: &st };
        // clock reads 0 for `start` and cycle-0's top check, then jumps past the cap.
        let ticks = std::cell::Cell::new(0u64);
        let clock = || {
            let n = ticks.get();
            ticks.set(n + 1);
            if n < 2 {
                0
            } else {
                10_000
            }
        };
        let cfg = DirectorCfg {
            lobby: LobbyCfg {
                rows_per_page: 1,
                max_pages: 1,
                action_budget: 10,
            },
            policy: BankrollPolicy::default(),
            breaker: Breaker {
                max_cycles: 5,
                max_session_secs: 3600,
            },
            edge: &edge,
        };
        let out = run_dry(
            &mut t,
            &cfg,
            &ledger,
            |_t: &mut dyn Transport| Balance::Known(1000.0),
            &clock,
        )
        .unwrap();
        // the time trip must surface a Halted reason (not a silent, exit-0 clean finish).
        assert!(
            matches!(out.last(), Some(Outcome::Halted { reason }) if reason.contains("time")),
            "time-breaker trip should surface a Halted reason, got {out:?}"
        );
    }

    #[test]
    fn breaker_bounds_cycles() {
        let edge = profitable_spin();
        let mut t = FakeTable::with(json!({"rows":[{"name":"spin-5","buyin":5.0,"field":3}]}));
        let st = temp_store("breaker");
        let ledger = GameLedger { store: &st };
        let clock = || 0u64;
        let out = run_dry(
            &mut t,
            &cfg(&edge, 2),
            &ledger,
            |_t: &mut dyn Transport| Balance::Known(1000.0),
            &clock,
        )
        .unwrap();
        assert_eq!(out.len(), 2); // max_cycles = 2
    }
}
