//! Paper-trading scorer for observe mode. A pure accumulator fed the session's emitted events
//! (decision + hand-close). It computes, honestly, how Kestrel's *advice* is doing without any
//! action being taken — see docs/superpowers/specs/2026-12-20-observe-ui-paper-trading-design.md.
//!
//! Because a poker hand's outcome depends on the action actually taken (which in observe mode is
//! the human's/replay's, not Kestrel's), the scoreboard measures only what is observable:
//!   - agreement rate (did the actual play match the advice, by type + ±SIZE_TOL on bet size),
//!   - Kestrel's own EV estimate (value_bb; the model grading itself),
//!   - realized result on fully-concordant hands only,
//!   - solver/blueprint delta (re-solve rate, population EV diff, and per-spot policy/EV deltas).
//!
//! A spot whose actual action can't be recovered is counted `unknown`, never as agreement.

use serde_json::{json, Value};

/// bet-size match tolerance: an aggressive action matches the advice when the size is within
/// ±SIZE_TOL of the advised size (fraction of the advised `to`).
pub const SIZE_TOL: f64 = 0.20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Fold,
    Check,
    Call,
    Aggressive,
    Other,
}

fn parse_kind(s: &str) -> Kind {
    match s
        .trim()
        .to_ascii_lowercase()
        .split_whitespace()
        .next()
        .unwrap_or("")
    {
        "fold" | "f" => Kind::Fold,
        "check" | "x" | "k" => Kind::Check,
        "call" | "c" => Kind::Call,
        "bet" | "b" | "raise" | "r" | "allin" | "all-in" | "shove" | "jam" => Kind::Aggressive,
        _ => Kind::Other,
    }
}

/// the trailing number of an action string ("raise 11" -> 11.0, "fold" -> None)
fn trailing_num(s: &str) -> Option<f64> {
    s.split_whitespace()
        .last()
        .and_then(|w| w.parse::<f64>().ok())
}

#[derive(Default)]
struct Advised {
    kind: Option<Kind>,
    size: Option<f64>,
}

#[derive(Default)]
struct Hand {
    advised: Vec<Advised>, // one per hero decision, in order
    hero: String,          // raw hero id (decision event "name"), to read sized log entries
    log: Vec<Value>,       // richest (latest) sized action log seen for the hand
}

#[derive(Default)]
pub struct PaperTrade {
    /// decisions accumulated for the hand in progress; paired and cleared at the hand-close. Keyed
    /// by event order, not a hand id — the decision and hand-close `hand` fields don't share a type
    /// (decision = platform String via id_of; hand-close = sequential i32), and order is reliable.
    pending: Hand,
    // closed-hand / decision accumulators
    hands: i64,
    decisions: i64,
    agree: i64,
    disagree: i64,
    unknown: i64,
    type_only: i64,
    self_ev_sum: f64,
    concordant_hands: i64,
    concordant_exact: i64, // concordant hands with every spot size-verified (no type_only)
    realized_bb: f64,
    searched: i64,
    searched_ev_sum: f64,
    unsearched_ev_sum: f64,
    unsearched: i64,
    policy_shift_sum: f64,
    ev_delta_sum: f64,
    per_spot_n: i64,
}

impl PaperTrade {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold one emitted session event into the running score.
    pub fn observe(&mut self, ev: &Value) {
        match ev.get("type").and_then(Value::as_str) {
            Some("decision") if ev.get("observe").and_then(Value::as_bool) == Some(true) => {
                self.on_decision(ev)
            }
            Some("hand") => self.on_hand(ev),
            _ => {}
        }
    }

    fn on_decision(&mut self, ev: &Value) {
        self.decisions += 1;
        let value_bb = ev.get("value_bb").and_then(Value::as_f64).unwrap_or(0.0);
        self.self_ev_sum += value_bb;

        // solver / blueprint stats (per-decision, no pairing needed)
        if ev.get("searched").and_then(Value::as_bool) == Some(true) {
            self.searched += 1;
            self.searched_ev_sum += value_bb;
            if let Some(s) = ev.get("resolve_policy_shift").and_then(Value::as_f64) {
                self.policy_shift_sum += s;
            }
            if let Some(d) = ev.get("resolve_ev_delta_bb").and_then(Value::as_f64) {
                self.ev_delta_sum += d;
            }
            self.per_spot_n += 1;
        } else {
            self.unsearched += 1;
            self.unsearched_ev_sum += value_bb;
        }

        let h = &mut self.pending;
        h.advised.push(Advised {
            kind: ev.get("chose").and_then(Value::as_str).map(parse_kind),
            size: ev.get("to").and_then(Value::as_f64),
        });
        if let Some(name) = ev.get("name").and_then(Value::as_str) {
            h.hero = name.to_string();
        }
        // the log grows each decision; keep the richest (longest) one for the hand
        if let Some(log) = ev.get("log").and_then(Value::as_array) {
            if log.len() >= h.log.len() {
                h.log = log.clone();
            }
        }
    }

    fn on_hand(&mut self, ev: &Value) {
        self.hands += 1;
        // the decisions buffered since the last close belong to this hand (events arrive in order
        // per table). Take and reset for the next hand — no hand-id join.
        let h = std::mem::take(&mut self.pending);
        if h.advised.is_empty() {
            return; // a hand with no observed hero decisions: nothing to pair
        }

        // actual hero action kinds, complete, in order: table.actions where player == table.me
        let me = ev
            .pointer("/table/me")
            .and_then(Value::as_str)
            .unwrap_or("");
        let actual_kinds: Vec<Kind> = ev
            .pointer("/table/actions")
            .and_then(Value::as_array)
            .map(|acts| {
                acts.iter()
                    .filter(|a| a.get(0).and_then(Value::as_str) == Some(me))
                    .filter_map(|a| a.get(2).and_then(Value::as_str).map(parse_kind))
                    .collect()
            })
            .unwrap_or_default();

        // actual sizes (for aggressive size matching), by order, from the sized log hero entries
        let actual_sizes: Vec<Option<f64>> = h
            .log
            .iter()
            .filter(|e| e.get("name").and_then(Value::as_str) == Some(h.hero.as_str()))
            .map(|e| {
                e.get("action")
                    .and_then(Value::as_str)
                    .and_then(trailing_num)
            })
            .collect();

        let mut concordant = true;
        let mut any_type_only = false;
        for (i, adv) in h.advised.iter().enumerate() {
            let Some(actual_kind) = actual_kinds.get(i).copied() else {
                self.unknown += 1;
                concordant = false;
                continue;
            };
            let Some(adv_kind) = adv.kind else {
                self.unknown += 1;
                concordant = false;
                continue;
            };
            if adv_kind != actual_kind {
                self.disagree += 1;
                concordant = false;
                continue;
            }
            // kinds match; for aggressive, apply the size tolerance when both sizes are known
            if adv_kind == Kind::Aggressive {
                let actual_size = actual_sizes.get(i).copied().flatten();
                match (adv.size, actual_size) {
                    (Some(a), Some(b)) if a > 0.0 => {
                        if (b - a).abs() <= SIZE_TOL * a {
                            self.agree += 1;
                        } else {
                            self.disagree += 1;
                            concordant = false;
                        }
                    }
                    _ => {
                        // no size available: match on type alone, flagged (and not size-verified)
                        self.agree += 1;
                        self.type_only += 1;
                        any_type_only = true;
                    }
                }
            } else {
                self.agree += 1;
            }
        }

        if concordant {
            self.concordant_hands += 1;
            self.realized_bb += ev.get("result_bb").and_then(Value::as_f64).unwrap_or(0.0);
            if !any_type_only {
                self.concordant_exact += 1;
            }
        }
    }

    /// The current scoreboard (the caller adds `type`/`table`).
    pub fn snapshot(&self) -> Value {
        let decided = self.agree + self.disagree;
        let rate = (decided > 0).then_some(self.agree as f64 / decided as f64);
        let self_ev_mean = (self.decisions > 0).then_some(self.self_ev_sum / self.decisions as f64);
        let bb_per_100 = (self.concordant_hands > 0)
            .then_some(self.realized_bb / self.concordant_hands as f64 * 100.0);
        let resolved_rate =
            (self.decisions > 0).then_some(self.searched as f64 / self.decisions as f64);
        let population_ev_bb = (self.searched > 0 && self.unsearched > 0).then_some(
            self.searched_ev_sum / self.searched as f64
                - self.unsearched_ev_sum / self.unsearched as f64,
        );
        let per_spot_mean_bb =
            (self.per_spot_n > 0).then_some(self.ev_delta_sum / self.per_spot_n as f64);
        let per_spot_policy_shift =
            (self.per_spot_n > 0).then_some(self.policy_shift_sum / self.per_spot_n as f64);
        json!({
            "hands": self.hands,
            "decisions": self.decisions,
            "agreement": {"agree": self.agree, "disagree": self.disagree, "unknown": self.unknown,
                          "type_only": self.type_only, "rate": rate},
            "self_ev_bb": {"mean": self_ev_mean, "n": self.decisions},
            "realized": {"concordant_hands": self.concordant_hands, "exact_hands": self.concordant_exact,
                         "bb": self.realized_bb, "bb_per_100": bb_per_100},
            "solver_delta": {"resolved_rate": resolved_rate, "population_ev_bb": population_ev_bb,
                             "per_spot_mean_bb": per_spot_mean_bb, "per_spot_policy_shift": per_spot_policy_shift,
                             "per_spot_n": self.per_spot_n},
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(hand: i64, chose: &str, to: f64, value_bb: f64, log: Value) -> Value {
        json!({"type": "decision", "observe": true, "hand": hand, "chose": chose, "to": to,
               "value_bb": value_bb, "name": "H", "log": log, "searched": false})
    }

    fn hand_ev(hand: i64, actions: Value, result_bb: f64) -> Value {
        json!({"type": "hand", "hand": hand, "result_bb": result_bb,
               "table": {"me": "H", "actions": actions}})
    }

    fn log(entries: &[&str]) -> Value {
        json!(entries
            .iter()
            .map(|a| json!({"name": "H", "action": a}))
            .collect::<Vec<_>>())
    }

    #[test]
    fn agreement_buckets() {
        let mut pt = PaperTrade::new();
        // H1: raise 10 -> actual raise 11 (within 20%) agree; call -> call agree; last raise -> type_only
        pt.observe(&dec(1, "raise", 10.0, 0.0, log(&[])));
        pt.observe(&dec(1, "call", 0.0, 0.0, log(&["raise 11"])));
        pt.observe(&dec(1, "raise", 5.0, 0.0, log(&["raise 11", "call 2"])));
        pt.observe(&hand_ev(
            1,
            json!([["H", 0, "raise"], ["H", 1, "call"], ["H", 2, "raise"]]),
            5.0,
        ));
        // H2: raise 10 -> actual raise 20 (outside 20%) disagree; last fold -> fold agree
        pt.observe(&dec(2, "raise", 10.0, 0.0, log(&[])));
        pt.observe(&dec(2, "fold", 0.0, 0.0, log(&["raise 20"])));
        pt.observe(&hand_ev(
            2,
            json!([["H", 0, "raise"], ["H", 1, "fold"]]),
            -3.0,
        ));
        // H3: advised call -> actual fold: kind disagree
        pt.observe(&dec(3, "call", 0.0, 0.0, log(&[])));
        pt.observe(&hand_ev(3, json!([["H", 0, "fold"]]), -1.0));
        // H4: two advised but only one actual -> second unknown; first raise type_only
        pt.observe(&dec(4, "raise", 10.0, 0.0, log(&[])));
        pt.observe(&dec(4, "call", 0.0, 0.0, log(&[])));
        pt.observe(&hand_ev(4, json!([["H", 0, "raise"]]), 0.0));

        let s = pt.snapshot();
        assert_eq!(
            s["agreement"]["agree"], 5,
            "H1:3 H2:1(fold) H3:0 H4:1(raise type_only)"
        );
        assert_eq!(s["agreement"]["disagree"], 2, "H2 size + H3 kind");
        assert_eq!(s["agreement"]["type_only"], 2, "H1 last raise + H4 raise");
        assert_eq!(s["agreement"]["unknown"], 1, "H4 second decision");
        assert_eq!(s["agreement"]["rate"], 5.0 / 7.0);
    }

    #[test]
    fn production_hand_id_shapes() {
        // the REAL shapes: a decision carries a STRING platform hand id (id_of), the hand-close
        // carries an integer sequential count. Pairing must still work across that mismatch.
        let mut pt = PaperTrade::new();
        pt.observe(
            &json!({"type": "decision", "observe": true, "hand": "H7", "chose": "call",
                           "to": 0.0, "value_bb": 1.0, "name": "H", "log": []}),
        );
        pt.observe(&json!({"type": "hand", "hand": 1, "result_bb": 4.0,
                           "table": {"me": "H", "actions": [["H", 0, "call"]]}}));
        let s = pt.snapshot();
        assert_eq!(
            s["agreement"]["agree"], 1,
            "a call advised and a call played must agree"
        );
        assert_eq!(s["realized"]["concordant_hands"], 1);
        assert_eq!(s["realized"]["bb"], 4.0);
    }

    #[test]
    fn self_ev_mean() {
        let mut pt = PaperTrade::new();
        pt.observe(&dec(1, "call", 0.0, 1.0, log(&[])));
        pt.observe(&dec(1, "call", 0.0, 3.0, log(&[])));
        let s = pt.snapshot();
        assert_eq!(s["self_ev_bb"]["mean"], 2.0);
        assert_eq!(s["self_ev_bb"]["n"], 2);
    }

    #[test]
    fn realized_concordant_only() {
        let mut pt = PaperTrade::new();
        // concordant hand (single call matched): counts
        pt.observe(&dec(1, "call", 0.0, 0.0, log(&[])));
        pt.observe(&hand_ev(1, json!([["H", 0, "call"]]), 4.0));
        // non-concordant (kind disagree): excluded
        pt.observe(&dec(2, "call", 0.0, 0.0, log(&[])));
        pt.observe(&hand_ev(2, json!([["H", 0, "fold"]]), 9.0));
        let s = pt.snapshot();
        assert_eq!(s["realized"]["concordant_hands"], 1);
        assert_eq!(s["realized"]["bb"], 4.0);
        assert_eq!(s["realized"]["bb_per_100"], 400.0);
    }

    #[test]
    fn realized_exact_vs_type_only() {
        let mut pt = PaperTrade::new();
        // exact: a plain call needs no size → exact concordant
        pt.observe(&dec(1, "call", 0.0, 0.0, log(&[])));
        pt.observe(&hand_ev(1, json!([["H", 0, "call"]]), 2.0));
        // type-only: a final raise whose size is never observed → concordant but NOT size-verified
        pt.observe(&dec(2, "raise", 10.0, 0.0, log(&[])));
        pt.observe(&hand_ev(2, json!([["H", 0, "raise"]]), 5.0));
        let s = pt.snapshot();
        assert_eq!(
            s["realized"]["concordant_hands"], 2,
            "both lines matched (one via type-only)"
        );
        assert_eq!(
            s["realized"]["exact_hands"], 1,
            "only the call was fully size-verified"
        );
        assert_eq!(s["agreement"]["type_only"], 1);
    }

    #[test]
    fn solver_delta() {
        let mut pt = PaperTrade::new();
        // one re-solved decision, one not
        pt.observe(&json!({"type": "decision", "observe": true, "hand": 1, "chose": "call", "to": 0.0,
                           "value_bb": 2.0, "name": "H", "log": [], "searched": true,
                           "resolve_policy_shift": 0.4, "resolve_top_changed": true, "resolve_ev_delta_bb": 1.5}));
        pt.observe(
            &json!({"type": "decision", "observe": true, "hand": 1, "chose": "call", "to": 0.0,
                           "value_bb": 0.5, "name": "H", "log": [], "searched": false}),
        );
        let s = pt.snapshot();
        assert_eq!(s["solver_delta"]["resolved_rate"], 0.5);
        assert_eq!(s["solver_delta"]["population_ev_bb"], 1.5); // mean searched 2.0 - mean unsearched 0.5
        assert_eq!(s["solver_delta"]["per_spot_mean_bb"], 1.5);
        assert_eq!(s["solver_delta"]["per_spot_n"], 1);
    }

    #[test]
    fn empty_is_null_not_nan() {
        let s = PaperTrade::new().snapshot();
        assert_eq!(s["hands"], 0);
        assert_eq!(s["decisions"], 0);
        assert!(s["agreement"]["rate"].is_null());
        assert!(s["self_ev_bb"]["mean"].is_null());
        assert!(s["realized"]["bb_per_100"].is_null());
        assert!(s["solver_delta"]["resolved_rate"].is_null());
        assert!(s["solver_delta"]["per_spot_mean_bb"].is_null());
    }
}
