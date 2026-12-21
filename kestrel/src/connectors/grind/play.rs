//! The live play bracket: seat → play → leave through the connector `Transport`.
//!
//! This is the production `play_entry` that `run_live` injects. It integrates at
//! the `Transport` boundary (route calls + vars), NOT the connector internals,
//! so the desktop *operate* half (seat/click/act), built in parallel behind the
//! `Transport` trait, plugs in without a change here. The function is generic
//! over the session driver (`play`), so it unit-tests against a mock transport
//! with no model/pack/client/money — production wires `play` to
//! `run_ninemax_session`.
//!
//! ## Transport contract this expects (for the operate half)
//! The connector spec declares two flow steps naming two routes:
//! ```yaml
//! flow:
//!   seat: seat_route     # sit down + buy in to the game named by vars.game, for vars.buyin
//!   leave: leave_route   # leave the current table (cash out / unregister)
//! routes:
//!   seat_route:  { op: ... }   # the operate half decides what this does
//!   leave_route: { op: ... }
//! ```
//! Each route is issued once via `t.call(route, &vars)` with
//! `vars = {game, buyin, format}`. The connector returns `Ok` on success or a
//! `CallError` on failure; this bracket maps any failure to a fail-closed `Err`
//! that `run_live` turns into a `Halted` (ledgered via the pre-buy-in intent).

use crate::connectors::connector::{Transport, Vars};
use crate::core::game_select::candidate::GameCandidate;
use serde_json::Value;

/// The resolved connector routes the live bracket issues, from the spec's
/// `flow.seat` / `flow.leave`. Resolving keeps the director decoupled from the
/// desktop op set: the operate half decides what a seat/leave route *does*; the
/// director only issues it.
#[derive(Clone, Debug)]
pub struct SeatRoutes {
    pub seat: Value,
    pub leave: Value,
}

/// Resolve the seat/buy-in and leave route bodies from a connector spec's `raw`
/// (`{flow:{seat|register|buyin, leave, …}, routes:{…}}`). The seat step accepts
/// `flow.seat`, `flow.register` (the SNG/MTT name for sit-down + buy-in) or
/// `flow.buyin` (the operate half may name it any of these).
/// Fail-closed: a missing flow step or an unknown route name errors — never a
/// silent no-op seat that would let the loop "play" without sitting down.
pub fn resolve_seat_routes(raw: &Value) -> Result<SeatRoutes, String> {
    let resolve = |names: &[&str]| -> Result<Value, String> {
        for name in names {
            if let Some(route_name) = raw["flow"][name].as_str() {
                let body = raw["routes"].get(route_name).ok_or_else(|| {
                    format!("flow.{name} names route '{route_name}', but routes has no body for it")
                })?;
                return Ok(body.clone());
            }
        }
        Err(format!(
            "none of flow.{} is defined (the live grind needs a seat/buy-in route and a leave route)",
            names.join(" / flow.")
        ))
    };
    Ok(SeatRoutes {
        seat: resolve(&["seat", "register", "buyin"])?,
        leave: resolve(&["leave"])?,
    })
}

/// The vars a seat/leave route is given: which game and how much to buy in, as
/// the connector's route template substitutes (`{game}` / `{buyin}` / `{format}`).
pub fn seat_vars(cand: &GameCandidate) -> Vars {
    let mut v = Vars::new();
    v.insert("game".into(), cand.name.clone());
    v.insert("buyin".into(), format!("{}", cand.buyin));
    v.insert("format".into(), cand.format.tag().to_string());
    v
}

/// Issue seat → play → leave for one candidate against the `Transport`.
/// Fail-closed money-safety, in order:
/// - a non-positive / non-finite buy-in is refused before any route is issued;
/// - a **seat** error aborts before play (nothing is committed to measure);
/// - a **play** error still attempts a best-effort **leave** (so the bot never
///   sits idle at a live table bleeding blinds) and then surfaces the play error;
/// - a **leave** error after a clean session surfaces the error — `run_live`
///   then Halts WITHOUT recording a result (a balance delta can't be trusted
///   while the table may still be open), leaving the intent row as the trace.
///
/// Every `Err` here becomes a `run_live` `Halted` (money-safe; the entry already
/// has its pre-buy-in intent row).
pub fn seat_play_leave<P>(
    t: &mut dyn Transport,
    cand: &GameCandidate,
    routes: &SeatRoutes,
    mut play: P,
) -> Result<(), String>
where
    P: FnMut(&GameCandidate) -> Result<(), String>,
{
    if !(cand.buyin > 0.0 && cand.buyin.is_finite()) {
        return Err(format!(
            "refusing to seat '{}': non-positive/non-finite buy-in {}",
            cand.name, cand.buyin
        ));
    }
    let vars = seat_vars(cand);
    // SEAT (sit + buy in): a failure aborts before any play — nothing committed.
    t.call(&routes.seat, &vars)
        .map_err(|e| format!("seat '{}': {e}", cand.name))?;
    // PLAY the session (injected; production = run_ninemax_session, its own transport).
    if let Err(e) = play(cand) {
        // best-effort leave so we never sit idle at a live table; keep the play error.
        let _ = t.call(&routes.leave, &vars);
        return Err(format!("play '{}': {e}", cand.name));
    }
    // LEAVE: a clean session must leave cleanly before the net is measured.
    t.call(&routes.leave, &vars)
        .map_err(|e| format!("leave '{}': {e}", cand.name))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectors::connector::CallError;
    use crate::core::game_select::candidate::Format;
    use serde_json::json;

    /// a mock transport that records the op of every route it is called with and
    /// can be told to fail a specific op, so a test sees the exact seat/play/leave
    /// ordering and fail-closed behaviour.
    struct MockTable {
        ops: Vec<String>,
        fail_op: Option<String>,
    }
    impl MockTable {
        fn new() -> Self {
            MockTable {
                ops: Vec::new(),
                fail_op: None,
            }
        }
        fn failing(op: &str) -> Self {
            MockTable {
                ops: Vec::new(),
                fail_op: Some(op.into()),
            }
        }
    }
    impl Transport for MockTable {
        fn call(&mut self, route: &Value, _vars: &Vars) -> Result<Value, CallError> {
            let op = route
                .get("op")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            self.ops.push(op.clone());
            if self.fail_op.as_deref() == Some(op.as_str()) {
                return Err(CallError::Other(format!("{op} route failed")));
            }
            Ok(json!({"ok": true}))
        }
    }

    fn routes() -> SeatRoutes {
        SeatRoutes {
            seat: json!({"op": "seat"}),
            leave: json!({"op": "leave"}),
        }
    }

    fn cand(buyin: f64) -> GameCandidate {
        GameCandidate {
            format: Format::Spin,
            name: "spin-5".into(),
            buyin,
            field: 3,
            speed: None,
            extra: Value::Null,
        }
    }

    #[test]
    fn issues_seat_play_leave_in_order() {
        let mut t = MockTable::new();
        let mut played = false;
        let r = seat_play_leave(&mut t, &cand(0.25), &routes(), |_c| {
            played = true;
            Ok(())
        });
        assert!(r.is_ok());
        assert!(played);
        assert_eq!(t.ops, vec!["seat", "leave"]); // play is not a transport op here
    }

    #[test]
    fn seat_error_aborts_before_play() {
        let mut t = MockTable::failing("seat");
        let r = seat_play_leave(&mut t, &cand(0.25), &routes(), |_c| {
            panic!("play must not run when seating failed");
        });
        let e = r.unwrap_err();
        assert!(e.contains("seat"), "{e}");
        assert_eq!(t.ops, vec!["seat"]); // no leave: we never sat down
    }

    #[test]
    fn play_error_still_leaves_then_surfaces() {
        let mut t = MockTable::new();
        let r = seat_play_leave(&mut t, &cand(0.25), &routes(), |_c| {
            Err::<(), String>("table crashed mid-hand".into())
        });
        let e = r.unwrap_err();
        assert!(e.contains("play"), "{e}");
        assert!(e.contains("table crashed"), "{e}");
        // best-effort leave was issued so we don't sit idle at a live table.
        assert_eq!(t.ops, vec!["seat", "leave"]);
    }

    #[test]
    fn leave_error_after_clean_play_surfaces() {
        let mut t = MockTable::failing("leave");
        let r = seat_play_leave(&mut t, &cand(0.25), &routes(), |_c| Ok(()));
        let e = r.unwrap_err();
        assert!(e.contains("leave"), "{e}");
        assert_eq!(t.ops, vec!["seat", "leave"]);
    }

    #[test]
    fn non_positive_buyin_refused_before_any_route() {
        for bad in [0.0, -0.25, f64::NAN, f64::INFINITY] {
            let mut t = MockTable::new();
            let r = seat_play_leave(&mut t, &cand(bad), &routes(), |_c| {
                panic!("must not play on a bad buy-in")
            });
            assert!(r.is_err(), "buyin={bad}");
            assert!(
                t.ops.is_empty(),
                "no route issued for buyin={bad}, got {:?}",
                t.ops
            );
        }
    }

    #[test]
    fn seat_vars_carry_game_and_buyin() {
        let v = seat_vars(&cand(0.25));
        assert_eq!(v.get("game").map(String::as_str), Some("spin-5"));
        assert_eq!(v.get("buyin").map(String::as_str), Some("0.25"));
        assert_eq!(v.get("format").map(String::as_str), Some("spin"));
    }

    #[test]
    fn resolve_seat_routes_reads_flow_and_bodies() {
        let raw = json!({
            "flow": {"seat": "sit", "leave": "stand"},
            "routes": {"sit": {"op": "click", "action": "buyin"}, "stand": {"op": "click", "action": "leave"}}
        });
        let r = resolve_seat_routes(&raw).unwrap();
        assert_eq!(r.seat["action"], json!("buyin"));
        assert_eq!(r.leave["action"], json!("leave"));
    }

    #[test]
    fn resolve_seat_routes_missing_flow_is_fail_closed() {
        let raw = json!({"flow": {"leave": "stand"}, "routes": {"stand": {"op": "x"}}});
        let e = resolve_seat_routes(&raw).unwrap_err();
        assert!(e.contains("flow.seat"), "{e}");
    }

    #[test]
    fn resolve_seat_routes_accepts_buyin_alias() {
        // the operate half may name the seat step `flow.buyin` instead of `flow.seat`.
        let raw = json!({
            "flow": {"buyin": "sit", "leave": "stand"},
            "routes": {"sit": {"op": "click", "action": "buyin"}, "stand": {"op": "x"}}
        });
        let r = resolve_seat_routes(&raw).unwrap();
        assert_eq!(r.seat["action"], json!("buyin"));
    }

    #[test]
    fn resolve_seat_routes_dangling_route_name_is_fail_closed() {
        let raw =
            json!({"flow": {"seat": "nope", "leave": "stand"}, "routes": {"stand": {"op": "x"}}});
        let e = resolve_seat_routes(&raw).unwrap_err();
        assert!(e.contains("nope"), "{e}");
    }

    // --- SNG lifecycle (Phase 2a / Task 5): register → play-to-bust → leave ---

    fn sng_cand() -> GameCandidate {
        GameCandidate {
            format: Format::Sng,
            name: "Hyper SNG 6-max".into(),
            buyin: 1.0,
            field: 6,
            speed: Some("hyper".into()),
            extra: Value::Null,
        }
    }

    #[test]
    fn resolve_seat_routes_accepts_register_alias() {
        // an SNG connector names the seat step `flow.register` (sit down =
        // register + buy-in); it must resolve exactly like `flow.seat`/`flow.buyin`.
        let raw = json!({
            "flow": {"register": "reg", "leave": "stand"},
            "routes": {"reg": {"op": "register"}, "stand": {"op": "leave"}}
        });
        let r = resolve_seat_routes(&raw).unwrap();
        assert_eq!(r.seat["op"], json!("register"));
        assert_eq!(r.leave["op"], json!("leave"));
    }

    #[test]
    fn sng_register_play_leave_in_order() {
        // the SNG lifecycle reuses the SAME fail-closed bracket as a spin:
        // register(seat) is issued, the session plays (to bust), then leave — in
        // order, with no new engine code (the session already plays to bust).
        let mut t = MockTable::new();
        let routes = SeatRoutes {
            seat: json!({"op": "register"}),
            leave: json!({"op": "leave"}),
        };
        let mut played = false;
        let r = seat_play_leave(&mut t, &sng_cand(), &routes, |_c| {
            played = true;
            Ok(())
        });
        assert!(r.is_ok());
        assert!(played);
        assert_eq!(t.ops, vec!["register", "leave"]);
    }

    #[test]
    fn sng_register_failure_aborts_before_play() {
        // a failed registration aborts before any play — nothing is committed to
        // measure, so no fabricated SNG result can follow.
        let mut t = MockTable::failing("register");
        let routes = SeatRoutes {
            seat: json!({"op": "register"}),
            leave: json!({"op": "leave"}),
        };
        let r = seat_play_leave(&mut t, &sng_cand(), &routes, |_c| {
            panic!("play must not run after a failed register")
        });
        assert!(r.unwrap_err().contains("seat"));
        assert_eq!(t.ops, vec!["register"]); // no leave: never registered
    }
}
