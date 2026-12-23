//! The bounded dry-run director: one cycle = read balance → (halt on unreadable
//! / below floor) → scan the lobby → score + gate every candidate → pick the
//! best `Enter` by growth score → log the intended buy-in. It commits nothing
//! (only `list`/`scroll` reads) and is bounded by a hard circuit breaker.

use crate::connectors::connector::Transport;
use crate::connectors::grind::ledger::GameLedger;
use crate::connectors::grind::policy::GrindRiskPolicy;
use crate::connectors::grind::scan::{scan_lobby, LobbyCfg};
use crate::core::game_select::bankroll::{gate, Balance, BankrollPolicy, Gate, PolicyBook};
use crate::core::game_select::candidate::GameCandidate;
use crate::core::game_select::edge::EdgeBook;
use crate::core::game_select::score::growth_score;

/// The hard circuit breaker: the loop runs at most `max_cycles` and stops once
/// `max_session_secs` of wall-clock have passed.
pub struct Breaker {
    pub max_cycles: u32,
    pub max_session_secs: u64,
}

/// Everything one director run needs besides the transport, ledger, balance
/// source and clock. `edges` prices each candidate by its game format (spin /
/// MTT / SNG / …), `policy` is the per-entry bankroll gate, `breaker` the
/// cycle/time circuit breaker, and `risk` the session-level money limits
/// enforced across cycles by `run_live` (ignored by the no-commit `run_dry`).
pub struct DirectorCfg<'a> {
    pub lobby: LobbyCfg,
    /// the default/global bankroll policy: gates the pre-scan bankroll floor and
    /// is the fallback for any format with no per-format override in `policies`.
    pub policy: BankrollPolicy,
    /// per-format bankroll policies (a high-variance format can carry a tighter
    /// cap than spin without loosening spin); falls back to `policy`.
    pub policies: PolicyBook,
    pub breaker: Breaker,
    pub edges: EdgeBook<'a>,
    pub risk: GrindRiskPolicy,
    /// edge-prior pseudo-count passed to `GameLedger::prior_edge` (how fast realized
    /// results override the 0-centred prior); `prior::PRIOR_N` unless `KESTREL_PRIOR_N`.
    pub prior_n: f64,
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
        match pick_entry(&candidates, &bal, bankroll, cfg, ledger) {
            Pick::Enter {
                cand, buyin, score, ..
            } => {
                ledger.record_intent(cand.format, &cand.name, buyin, score, now_secs() as i64)?;
                outcomes.push(Outcome::WouldEnter {
                    name: cand.name.clone(),
                    buyin,
                });
            }
            Pick::None => outcomes.push(Outcome::Idle),
            Pick::Halt(reason) => {
                outcomes.push(Outcome::Halted { reason });
                break;
            }
        }
    }
    Ok(outcomes)
}

/// The best gate-clearing candidate from a scanned set, plus what the callers log.
enum Pick<'c> {
    Enter {
        cand: &'c GameCandidate,
        buyin: f64,
        score: f64,
        base_ev: f64,
    },
    None,
    Halt(String),
}

/// Score + gate every candidate and return the best `Enter` by growth score.
/// Shared by `run_dry` and `run_live`; issues nothing to the transport. `score`
/// is what `record_intent` logs; `base_ev` is the model's ev at `prior_edge = 0`
/// (`eval.ev_per_entry − prior`), the unit `record_result` compares against.
fn pick_entry<'c>(
    candidates: &'c [GameCandidate],
    bal: &Balance,
    bankroll: f64,
    cfg: &DirectorCfg,
    ledger: &GameLedger,
) -> Pick<'c> {
    let mut best: Option<Pick<'c>> = None;
    let mut best_score = f64::NEG_INFINITY;
    for c in candidates {
        // price each candidate with its format's model; a format with no model is
        // left unpriced and skipped (fail-closed — never play what we can't price).
        let model = match cfg.edges.model_for(c.format) {
            Some(m) => m,
            None => continue,
        };
        let prior = ledger.prior_edge(c.format, cfg.prior_n);
        let eval = model.evaluate(c, prior);
        // gate each candidate with ITS format's bankroll policy (a tighter cap
        // for a high-variance format), falling back to the default policy.
        match gate(&eval, bal, cfg.policies.policy_for(c.format)) {
            Gate::Enter { buyin } => {
                let score = growth_score(&eval, bankroll);
                if score > best_score {
                    best_score = score;
                    best = Some(Pick::Enter {
                        cand: c,
                        buyin,
                        score,
                        base_ev: eval.ev_per_entry - prior,
                    });
                }
            }
            Gate::Skip => {}
            Gate::Halt { reason } => return Pick::Halt(reason),
        }
    }
    best.unwrap_or(Pick::None)
}

/// What one live cycle did.
#[derive(Clone, Debug, PartialEq)]
pub enum LiveOutcome {
    Entered { name: String, buyin: f64, net: f64 },
    Idle,
    Halted { reason: String },
}

/// The bounded LIVE loop: per cycle, pick → log the intent → buy in + play +
/// leave (the injected `play_entry`) → measure the balance delta → record the
/// realized result. `play_entry`, `read_balance` and `now_secs` are injected so
/// the loop is deterministic under test (no model, pack, client or money). A
/// committed entry always has an intent trace (logged BEFORE the buy-in); an
/// unreadable balance (before buy-in or after leave) or a play error Halts with
/// a surfaced reason and leaves the intent as the only durable record.
pub fn run_live<P, B>(
    t: &mut dyn Transport,
    cfg: &DirectorCfg,
    ledger: &GameLedger,
    mut play_entry: P,
    mut read_balance: B,
    now_secs: &dyn Fn() -> u64,
) -> Result<Vec<LiveOutcome>, String>
where
    P: FnMut(&mut dyn Transport, &GameCandidate) -> Result<(), String>,
    B: FnMut(&mut dyn Transport) -> Balance,
{
    let start = now_secs();
    let mut outcomes = Vec::new();
    // session-level money-safety state, enforced across cycles (stop-loss /
    // take-profit / entry cap). `session_net` is cumulative realized net this
    // session; `entries` is how many games have been played.
    let mut session_net = 0.0f64;
    let mut entries = 0u32;
    for _cycle in 0..cfg.breaker.max_cycles {
        if now_secs().saturating_sub(start) >= cfg.breaker.max_session_secs {
            outcomes.push(LiveOutcome::Halted {
                reason: format!("session time cap {}s reached", cfg.breaker.max_session_secs),
            });
            break;
        }
        // session risk gate: stop before committing another entry once a limit is
        // hit. Checked here so the trip is a surfaced `Halted`, never a silent stop.
        if let Some(reason) = cfg.risk.trip(session_net, entries) {
            outcomes.push(LiveOutcome::Halted { reason });
            break;
        }
        let bal0 = read_balance(&mut *t);
        let bankroll = match bal0 {
            Balance::Unreadable => {
                outcomes.push(LiveOutcome::Halted {
                    reason: "balance unreadable".into(),
                });
                break;
            }
            Balance::Known(v) if v < cfg.policy.floor => {
                outcomes.push(LiveOutcome::Halted {
                    reason: format!("bankroll {v:.2} below floor {:.2}", cfg.policy.floor),
                });
                break;
            }
            Balance::Known(v) => v,
        };
        let candidates = scan_lobby(t, &cfg.lobby)?;
        match pick_entry(&candidates, &bal0, bankroll, cfg, ledger) {
            Pick::None => outcomes.push(LiveOutcome::Idle),
            Pick::Halt(reason) => {
                outcomes.push(LiveOutcome::Halted { reason });
                break;
            }
            Pick::Enter {
                cand,
                buyin,
                score,
                base_ev,
            } => {
                // trace the commit BEFORE buying in, so an entry that then Halts is never invisible.
                ledger.record_intent(cand.format, &cand.name, buyin, score, now_secs() as i64)?;
                // play_entry brackets buy-in + play + leave (it holds the connector routes);
                // a play error leaves the intent as the trace, no fabricated result.
                if let Err(reason) = play_entry(&mut *t, cand) {
                    outcomes.push(LiveOutcome::Halted { reason });
                    break;
                }
                let net = match read_balance(&mut *t) {
                    Balance::Known(v) => v - bankroll,
                    Balance::Unreadable => {
                        outcomes.push(LiveOutcome::Halted {
                            reason: "post-leave balance unreadable".into(),
                        });
                        break;
                    }
                };
                ledger.record_result(
                    cand.format,
                    &cand.name,
                    buyin,
                    net,
                    base_ev,
                    now_secs() as i64,
                )?;
                // fold the realized result into the session risk state for the next
                // cycle's stop-loss / take-profit / entry-cap check.
                session_net += net;
                entries += 1;
                outcomes.push(LiveOutcome::Entered {
                    name: cand.name.clone(),
                    buyin,
                    net,
                });
            }
        }
    }
    Ok(outcomes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectors::connector::{CallError, Vars};
    use crate::connectors::store::Store;
    use crate::core::game_select::candidate::Format;
    use crate::core::game_select::edge::{EdgeBook, SpinEv, TournamentEv};
    use crate::core::game_select::prior::PRIOR_N;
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
            policies: PolicyBook::default(),
            breaker: Breaker {
                max_cycles,
                max_session_secs: 3600,
            },
            edges: EdgeBook::new().with(Format::Spin, edge),
            risk: GrindRiskPolicy::default(),
            prior_n: PRIOR_N,
        }
    }

    /// `cfg` with an explicit session risk policy (for the stop-loss / cap tests).
    fn cfg_risk<'a>(edge: &'a SpinEv, max_cycles: u32, risk: GrindRiskPolicy) -> DirectorCfg<'a> {
        DirectorCfg {
            risk,
            ..cfg(edge, max_cycles)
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
            policies: PolicyBook::default(),
            breaker: Breaker {
                max_cycles: 5,
                max_session_secs: 3600,
            },
            edges: EdgeBook::new().with(Format::Spin, &edge),
            risk: GrindRiskPolicy::default(),
            prior_n: PRIOR_N,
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

    // --- run_live (Phase 1b-i) ---

    // profitable_spin: mu = 1.25, rake 0.05 → base_ev = 1.25*0.95 - 1 = 0.1875.
    // A +5 net on a 5.0 buy-in ⇒ realized edge = 5/5 - 0.1875 = 0.8125.
    const BASE_EV: f64 = 0.1875;

    #[test]
    fn run_live_plays_one_entry_and_records() {
        let edge = profitable_spin();
        let mut t = FakeTable::with(json!({"rows":[{"name":"spin-5","buyin":5.0,"field":3}]}));
        let st = temp_store("live-one");
        let ledger = GameLedger { store: &st };
        let bal = std::cell::Cell::new(1000.0);
        let read = |_t: &mut dyn Transport| Balance::Known(bal.get());
        let play = |_t: &mut dyn Transport, _c: &GameCandidate| {
            bal.set(bal.get() + 5.0); // a win
            Ok(())
        };
        let clock = || 0u64;
        let out = run_live(&mut t, &cfg(&edge, 1), &ledger, play, read, &clock).unwrap();
        assert_eq!(
            out,
            vec![LiveOutcome::Entered {
                name: "spin-5".into(),
                buyin: 5.0,
                net: 5.0
            }]
        );
        assert_eq!(st.game_intent_count().unwrap(), 1);
        let edges = st.game_result_edges("spin").unwrap();
        assert_eq!(edges.len(), 1);
        assert!(
            (edges[0] - (1.0 - BASE_EV)).abs() < 1e-9,
            "edge={}",
            edges[0]
        );
        assert_eq!(t.commits, 0); // run_live issues no commit ops directly
    }

    #[test]
    fn run_live_records_a_loss_with_negative_edge() {
        let edge = profitable_spin();
        let mut t = FakeTable::with(json!({"rows":[{"name":"spin-5","buyin":5.0,"field":3}]}));
        let st = temp_store("live-loss");
        let ledger = GameLedger { store: &st };
        let bal = std::cell::Cell::new(1000.0);
        let read = |_t: &mut dyn Transport| Balance::Known(bal.get());
        let play = |_t: &mut dyn Transport, _c: &GameCandidate| {
            bal.set(bal.get() - 5.0); // a loss
            Ok(())
        };
        let clock = || 0u64;
        let out = run_live(&mut t, &cfg(&edge, 1), &ledger, play, read, &clock).unwrap();
        assert_eq!(
            out,
            vec![LiveOutcome::Entered {
                name: "spin-5".into(),
                buyin: 5.0,
                net: -5.0
            }]
        );
        let edges = st.game_result_edges("spin").unwrap();
        assert!(
            (edges[0] - (-1.0 - BASE_EV)).abs() < 1e-9,
            "edge={}",
            edges[0]
        );
        assert!(edges[0] < 0.0);
    }

    #[test]
    fn run_live_base_ev_stable_across_cycles() {
        // After cycle 1 records a result the prior moves off 0, but base_ev
        // (eval.ev_per_entry − prior) stays the zero-prior ev, so both cycles'
        // stored edges are identical — the stored unit does not drift.
        let edge = profitable_spin();
        let mut t = FakeTable::with(json!({"rows":[{"name":"spin-5","buyin":5.0,"field":3}]}));
        let st = temp_store("live-stable");
        let ledger = GameLedger { store: &st };
        let bal = std::cell::Cell::new(1000.0);
        let read = |_t: &mut dyn Transport| Balance::Known(bal.get());
        let play = |_t: &mut dyn Transport, _c: &GameCandidate| {
            bal.set(bal.get() + 5.0);
            Ok(())
        };
        let clock = || 0u64;
        let out = run_live(&mut t, &cfg(&edge, 2), &ledger, play, read, &clock).unwrap();
        assert_eq!(out.len(), 2);
        assert!(ledger.prior_edge(Format::Spin, PRIOR_N) > 0.0); // a win moved the prior up
        let edges = st.game_result_edges("spin").unwrap();
        assert_eq!(edges.len(), 2);
        assert!((edges[0] - edges[1]).abs() < 1e-9, "edges={edges:?}");
        assert!((edges[0] - (1.0 - BASE_EV)).abs() < 1e-9);
    }

    #[test]
    fn run_live_unreadable_pre_buyin_halts() {
        let edge = profitable_spin();
        let mut t = FakeTable::with(json!({"rows":[{"name":"spin-5","buyin":5.0,"field":3}]}));
        let st = temp_store("live-pre");
        let ledger = GameLedger { store: &st };
        let read = |_t: &mut dyn Transport| Balance::Unreadable;
        let play = |_t: &mut dyn Transport, _c: &GameCandidate| -> Result<(), String> {
            panic!("must not play on an unreadable balance")
        };
        let clock = || 0u64;
        let out = run_live(&mut t, &cfg(&edge, 5), &ledger, play, read, &clock).unwrap();
        assert_eq!(out.len(), 1);
        assert!(matches!(out[0], LiveOutcome::Halted { .. }));
        assert_eq!(st.game_intent_count().unwrap(), 0);
        assert!(st.game_result_edges("spin").unwrap().is_empty());
    }

    #[test]
    fn run_live_play_error_leaves_intent_no_result() {
        let edge = profitable_spin();
        let mut t = FakeTable::with(json!({"rows":[{"name":"spin-5","buyin":5.0,"field":3}]}));
        let st = temp_store("live-playerr");
        let ledger = GameLedger { store: &st };
        let read = |_t: &mut dyn Transport| Balance::Known(1000.0);
        let play =
            |_t: &mut dyn Transport, _c: &GameCandidate| Err::<(), String>("table closed".into());
        let clock = || 0u64;
        let out = run_live(&mut t, &cfg(&edge, 5), &ledger, play, read, &clock).unwrap();
        assert_eq!(
            out.last().unwrap(),
            &LiveOutcome::Halted {
                reason: "table closed".into()
            }
        );
        assert_eq!(st.game_intent_count().unwrap(), 1); // intent logged before the buy-in
        assert!(st.game_result_edges("spin").unwrap().is_empty()); // no fabricated result
    }

    #[test]
    fn run_live_unreadable_post_leave_halts_with_intent() {
        let edge = profitable_spin();
        let mut t = FakeTable::with(json!({"rows":[{"name":"spin-5","buyin":5.0,"field":3}]}));
        let st = temp_store("live-post");
        let ledger = GameLedger { store: &st };
        let n = std::cell::Cell::new(0u32);
        let read = |_t: &mut dyn Transport| {
            let i = n.get();
            n.set(i + 1);
            if i == 0 {
                Balance::Known(1000.0)
            } else {
                Balance::Unreadable
            }
        };
        let play = |_t: &mut dyn Transport, _c: &GameCandidate| Ok(());
        let clock = || 0u64;
        let out = run_live(&mut t, &cfg(&edge, 5), &ledger, play, read, &clock).unwrap();
        assert_eq!(
            out.last().unwrap(),
            &LiveOutcome::Halted {
                reason: "post-leave balance unreadable".into()
            }
        );
        assert_eq!(st.game_intent_count().unwrap(), 1);
        assert!(st.game_result_edges("spin").unwrap().is_empty());
    }

    #[test]
    fn run_live_idle_writes_nothing() {
        let edge = profitable_spin();
        let mut t = FakeTable::with(json!({ "rows": [] }));
        let st = temp_store("live-idle");
        let ledger = GameLedger { store: &st };
        let read = |_t: &mut dyn Transport| Balance::Known(1000.0);
        let play = |_t: &mut dyn Transport, _c: &GameCandidate| Ok(());
        let clock = || 0u64;
        let out = run_live(&mut t, &cfg(&edge, 1), &ledger, play, read, &clock).unwrap();
        assert_eq!(out, vec![LiveOutcome::Idle]);
        assert_eq!(st.game_intent_count().unwrap(), 0);
        assert!(st.game_result_edges("spin").unwrap().is_empty());
        assert_eq!(t.commits, 0);
    }

    #[test]
    fn run_live_time_breaker_surfaces_reason() {
        let edge = profitable_spin();
        let mut t = FakeTable::with(json!({"rows":[{"name":"spin-5","buyin":5.0,"field":3}]}));
        let st = temp_store("live-time");
        let ledger = GameLedger { store: &st };
        let bal = std::cell::Cell::new(1000.0);
        let read = |_t: &mut dyn Transport| Balance::Known(bal.get());
        let play = |_t: &mut dyn Transport, _c: &GameCandidate| {
            bal.set(bal.get() + 5.0);
            Ok(())
        };
        // start = 0; cycle 0 runs; cycle 1's top-of-loop check sees the clock past the cap.
        let ticks = std::cell::Cell::new(0u64);
        let clock = || {
            let i = ticks.get();
            ticks.set(i + 1);
            if i < 2 {
                0
            } else {
                10_000
            }
        };
        let out = run_live(&mut t, &cfg(&edge, 5), &ledger, play, read, &clock).unwrap();
        match out.last().unwrap() {
            LiveOutcome::Halted { reason } => assert!(reason.contains("time cap"), "{reason}"),
            other => panic!("expected a time-cap Halt, got {other:?}"),
        }
    }

    // --- session risk gates (stop-loss / entry cap / take-profit) ---

    fn entered_count(out: &[LiveOutcome]) -> usize {
        out.iter()
            .filter(|o| matches!(o, LiveOutcome::Entered { .. }))
            .count()
    }

    #[test]
    fn run_live_stop_loss_halts_before_next_entry() {
        let edge = profitable_spin();
        let mut t = FakeTable::with(json!({"rows":[{"name":"spin-5","buyin":5.0,"field":3}]}));
        let st = temp_store("live-stoploss");
        let ledger = GameLedger { store: &st };
        let bal = std::cell::Cell::new(1000.0);
        let read = |_t: &mut dyn Transport| Balance::Known(bal.get());
        let play = |_t: &mut dyn Transport, _c: &GameCandidate| {
            bal.set(bal.get() - 5.0); // every entry loses 5
            Ok(())
        };
        let clock = || 0u64;
        // stop-loss 7.0: two 5.0 losses (net −10) trip the 3rd cycle's top-of-loop check.
        let risk = GrindRiskPolicy {
            stop_loss: 7.0,
            take_profit: None,
            max_entries: u32::MAX,
        };
        let out = run_live(
            &mut t,
            &cfg_risk(&edge, 5, risk),
            &ledger,
            play,
            read,
            &clock,
        )
        .unwrap();
        assert!(
            matches!(out.last(), Some(LiveOutcome::Halted { reason }) if reason.contains("stop-loss")),
            "{out:?}"
        );
        assert_eq!(entered_count(&out), 2); // halted BEFORE committing a third entry
    }

    #[test]
    fn run_live_entry_cap_halts() {
        let edge = profitable_spin();
        let mut t = FakeTable::with(json!({"rows":[{"name":"spin-5","buyin":5.0,"field":3}]}));
        let st = temp_store("live-cap");
        let ledger = GameLedger { store: &st };
        let bal = std::cell::Cell::new(1000.0);
        let read = |_t: &mut dyn Transport| Balance::Known(bal.get());
        let play = |_t: &mut dyn Transport, _c: &GameCandidate| {
            bal.set(bal.get() + 5.0);
            Ok(())
        };
        let clock = || 0u64;
        let risk = GrindRiskPolicy {
            stop_loss: f64::INFINITY,
            take_profit: None,
            max_entries: 2,
        };
        let out = run_live(
            &mut t,
            &cfg_risk(&edge, 10, risk),
            &ledger,
            play,
            read,
            &clock,
        )
        .unwrap();
        assert_eq!(entered_count(&out), 2);
        assert!(
            matches!(out.last(), Some(LiveOutcome::Halted { reason }) if reason.contains("entry cap")),
            "{out:?}"
        );
    }

    #[test]
    fn run_live_take_profit_halts() {
        let edge = profitable_spin();
        let mut t = FakeTable::with(json!({"rows":[{"name":"spin-5","buyin":5.0,"field":3}]}));
        let st = temp_store("live-tp");
        let ledger = GameLedger { store: &st };
        let bal = std::cell::Cell::new(1000.0);
        let read = |_t: &mut dyn Transport| Balance::Known(bal.get());
        let play = |_t: &mut dyn Transport, _c: &GameCandidate| {
            bal.set(bal.get() + 5.0);
            Ok(())
        };
        let clock = || 0u64;
        // take-profit 8.0: two +5 wins (net +10) trip the 3rd cycle.
        let risk = GrindRiskPolicy {
            stop_loss: f64::INFINITY,
            take_profit: Some(8.0),
            max_entries: u32::MAX,
        };
        let out = run_live(
            &mut t,
            &cfg_risk(&edge, 5, risk),
            &ledger,
            play,
            read,
            &clock,
        )
        .unwrap();
        assert!(
            matches!(out.last(), Some(LiveOutcome::Halted { reason }) if reason.contains("take-profit")),
            "{out:?}"
        );
        assert_eq!(entered_count(&out), 2);
    }

    #[test]
    fn director_selects_a_tournament_when_its_model_is_best() {
        // mixed lobby: a −EV fair spin and a +EV tournament. The director must pick
        // the tournament — proof of per-format dispatch, not a spin-only pilot.
        let fair_spin = SpinEv {
            multipliers: vec![(0.5, 2.0), (0.5, 0.0)], // ev −0.05 → Skip
            rake: 0.05,
            avg_secs: 180.0,
        };
        let good_tourney = TournamentEv {
            base_roi: 0.20,
            variance: 1.0,
            avg_secs: 600.0,
        };
        let mut t = FakeTable::with(json!({"rows":[
            {"name":"Spin & Go","buyin":5.0,"field":3},
            {"name":"Daily MTT","buyin":5.0,"field":500}
        ]}));
        let st = temp_store("mix");
        let ledger = GameLedger { store: &st };
        let edges = EdgeBook::new()
            .with(Format::Spin, &fair_spin)
            .with(Format::Mtt, &good_tourney);
        let cfg = DirectorCfg {
            lobby: LobbyCfg {
                rows_per_page: 1,
                max_pages: 1,
                action_budget: 10,
            },
            policy: BankrollPolicy::default(),
            policies: PolicyBook::default(),
            breaker: Breaker {
                max_cycles: 1,
                max_session_secs: 3600,
            },
            edges,
            risk: GrindRiskPolicy::default(),
            prior_n: PRIOR_N,
        };
        let clock = || 0u64;
        let out = run_dry(
            &mut t,
            &cfg,
            &ledger,
            |_t: &mut dyn Transport| Balance::Known(1000.0),
            &clock,
        )
        .unwrap();
        assert_eq!(
            out,
            vec![Outcome::WouldEnter {
                name: "Daily MTT".into(),
                buyin: 5.0
            }]
        );
    }

    #[test]
    fn director_applies_tighter_mtt_cap() {
        // a spin and an MTT, both +EV and both under the default (spin) cap; the
        // MTT would out-score the spin, BUT a tighter per-format MTT policy caps
        // its buy-in below the MTT's 15.0 ⇒ the MTT is gated out and the director
        // picks the spin. Proof the per-format PolicyBook gate is consulted.
        let spin = profitable_spin();
        let good_tourney = TournamentEv {
            base_roi: 0.20,
            variance: 1.0,
            avg_secs: 300.0, // short + big stake ⇒ higher growth score than the spin
        };
        let mut t = FakeTable::with(json!({"rows":[
            {"name":"Spin & Go","buyin":5.0,"field":3},
            {"name":"Daily MTT","buyin":15.0,"field":500}
        ]}));
        let st = temp_store("mtt-cap");
        let ledger = GameLedger { store: &st };
        let edges = EdgeBook::new()
            .with(Format::Spin, &spin)
            .with(Format::Mtt, &good_tourney);
        // tighter MTT cap: 0.5% of 1000 = 5.0 < the MTT's 15.0 buy-in ⇒ Skip.
        let mtt_policy = BankrollPolicy {
            max_buyin_frac: 0.005,
            ..Default::default()
        };
        let cfg = DirectorCfg {
            lobby: LobbyCfg {
                rows_per_page: 1,
                max_pages: 1,
                action_budget: 10,
            },
            policy: BankrollPolicy::default(),
            policies: PolicyBook::default().with(Format::Mtt, mtt_policy),
            breaker: Breaker {
                max_cycles: 1,
                max_session_secs: 3600,
            },
            edges,
            risk: GrindRiskPolicy::default(),
            prior_n: PRIOR_N,
        };
        let clock = || 0u64;
        let out = run_dry(
            &mut t,
            &cfg,
            &ledger,
            |_t: &mut dyn Transport| Balance::Known(1000.0),
            &clock,
        )
        .unwrap();
        assert_eq!(
            out,
            vec![Outcome::WouldEnter {
                name: "Spin & Go".into(),
                buyin: 5.0
            }],
            "the MTT must be gated out by its tighter cap, leaving the spin"
        );
    }
}
