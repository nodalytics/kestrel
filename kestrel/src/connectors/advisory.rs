//! What advisory (observe) mode tells the person who clicks: the raw table reads beside the recommended move,
//! and why there is no advice when there is none. Output only: nothing here sends, gates or loosens a read.

use serde_json::{json, Value};

use super::desktop::observe_only_flag;

/// what the session handed the model from this state, so a read that became 0 or a seat left out shows
#[derive(Clone, Debug, Default)]
pub struct ModelInputs {
    pub sb: f64,
    pub bb: f64,
    pub ante: f64,
    /// the model's pot, once it has replayed the spot
    pub pot_bb: Option<f64>,
    /// seats in the state that the model was not given: their stack read null or 0
    pub dropped: Vec<String>,
}

/// why a poll gave no advice
#[derive(Clone, Debug, PartialEq)]
pub enum Stall {
    PlatformError(String),
    NoHand { have_players: bool },
    NotOurTurn { to_act_unread: bool },
    NoHole { read: usize },
    AlreadyAdvised,
}

/// said with every piece of advice (see the known limitation on `HandTracker::observe`)
const CHECK: &str = "CHECK who is still in the hand before acting: a false \"folded\" read can leak into the log \
                     unnoticed (it moves no chips). Advice is given once per hand and action count: a corrected \
                     read will not refresh it.";

fn field(j: &Value, k: &str) -> Value {
    j.get(k).cloned().unwrap_or(Value::Null)
}

/// the named fields of every entry of an object, `shape` applied to each
fn entries(j: &Value, shape: impl Fn(&Value) -> Value) -> Value {
    let map = j.as_object().into_iter().flatten();
    Value::Object(map.map(|(k, v)| (k.clone(), shape(v))).collect())
}

/// the named fields of a read, and its error when it has one
fn keep(j: &Value, keys: &[&str]) -> serde_json::Map<String, Value> {
    let mut o: serde_json::Map<String, Value> =
        keys.iter().map(|&k| (k.to_string(), field(j, k))).collect();
    if let Some(e) = j.get("error") {
        o.insert("error".into(), e.clone());
    }
    o
}

/// the raw reads of a state document, as the reader left them. Only the listed fields are copied, so nothing else a
/// platform puts beside them (a player's name) is repeated
pub fn reads(doc: &Value, inputs: &ModelInputs) -> Value {
    let cards = entries(&doc["cards"], |c| {
        let mut o = keep(c, &["code", "rank_confidence", "suit_confidence"]);
        o.insert("abstained".into(), json!(c["abstained"] == true));
        Value::Object(o)
    });
    let numbers = entries(&doc["numbers"], |n| {
        Value::Object(keep(n, &["value", "text", "reliable", "precision"]))
    });
    let players: Vec<Value> = doc["players"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| Value::Object(keep(p, &["id", "stack", "bet", "in_hand", "start_stack"])))
        .collect();
    let pot = match doc["numbers"].get("pot") {
        Some(p) => field(p, "value"),
        None => field(doc, "pot"),
    };
    json!({
        "hole": field(doc, "hole"),
        "board": field(doc, "board"),
        "hole_abstained": doc["hole_abstained"] == true,
        "cards": cards,
        "numbers": numbers,
        "players": players,
        "button": field(doc, "button"),
        "to_act": field(doc, "to_act"),
        "tracker": field(doc, "tracker"),
        "pot": pot,
        "pot_bb": inputs.pot_bb,
        "sb": inputs.sb,
        "bb": inputs.bb,
        "ante": inputs.ante,
        "dropped_seats": inputs.dropped,
    })
}

/// what the model was not told, or was told as 0
fn notes(dropped: &[String], sb: f64, bb: f64, ante: f64) -> Vec<String> {
    let mut v: Vec<String> = dropped
        .iter()
        .map(|id| format!("seat {id} left out of the model (stack read as null or 0)"))
        .collect();
    for (name, x, why) in [
        ("small blind", sb, "unread or unmapped"),
        ("big blind", bb, "unread or unmapped"),
        ("ante", ante, "none, or unread"),
    ] {
        if x <= 0.0 {
            v.push(format!("{name} 0 ({why})"));
        }
    }
    v
}

/// read text and platform messages go to a terminal: no line breaks or escape sequences
fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// the reason a person is told for getting no advice
pub fn waiting_reason(stall: &Stall, doc: &Value, inputs: &ModelInputs) -> String {
    let (mut why, with_notes) = match stall {
        Stall::PlatformError(e) => (format!("the platform reported an error: {e}"), false),
        Stall::NoHand { have_players } => {
            let cause = match doc["tracker"].as_str() {
                Some("failed") => "chip reconciliation failed (the log contradicts the felt)",
                Some("inconclusive") => {
                    "the frame could not be verified (a felt read is missing or partial)"
                }
                Some("no_hand") => {
                    "no tracked hand (waiting for a clean deal, or chip reconciliation rejected it)"
                }
                Some("board_unread") => {
                    "the board did not read in full, so the street is unknown"
                }
                _ if !have_players => "no players list in the table state",
                _ => "no hand id in the table state",
            };
            (
                format!("no hand: {cause}. The session stops after 2400 such polls in a row"),
                false,
            )
        }
        Stall::NotOurTurn { to_act_unread: true } => (
            "to_act was not read, so it cannot be told whether it is our turn".to_string(),
            true,
        ),
        Stall::NotOurTurn { .. } => ("not our turn".to_string(), true),
        Stall::NoHole { read } => {
            let abstained = if doc["hole_abstained"] == true {
                " (the reader abstained)"
            } else {
                ""
            };
            (
                format!("our cards did not read: {read} of 2{abstained}"),
                true,
            )
        }
        Stall::AlreadyAdvised => (
            "already advised for this hand and action count; that advice will not refresh, even if a read is \
             corrected"
                .to_string(),
            true,
        ),
    };
    if with_notes {
        for n in notes(&inputs.dropped, inputs.sb, inputs.bb, inputs.ante) {
            why.push_str("; ");
            why.push_str(&n);
        }
    }
    one_line(&why)
}

/// a value as it was read: UNREAD when it was not
fn shown(v: &Value) -> String {
    match v {
        Value::Null => "UNREAD".into(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.as_f64().map_or_else(|| n.to_string(), |x| x.to_string()),
        other => other.to_string(),
    }
}

fn yes_no(v: &Value, no: &str) -> String {
    match v.as_bool() {
        Some(true) => "yes".into(),
        Some(false) => no.into(),
        None => "UNREAD".into(),
    }
}

fn card_list(v: &Value) -> String {
    match v.as_array() {
        Some(a) => format!("[{}]", a.iter().map(shown).collect::<Vec<_>>().join(" ")),
        None => shown(v),
    }
}

/// the reads of [`reads`] as text, every flag with them
fn reads_text(r: &Value) -> String {
    let mut out = vec![format!(
        "hole={} board={}{}",
        card_list(&r["hole"]),
        card_list(&r["board"]),
        if r["hole_abstained"] == true {
            " HOLE ABSTAINED"
        } else {
            ""
        }
    )];
    let conf = |v: &Value| v.as_f64().map_or("?".into(), |x| format!("{x:.2}"));
    let error = |v: &Value| {
        v.get("error")
            .map_or(String::new(), |e| format!(" ERROR: {}", shown(e)))
    };
    let cards: Vec<String> = r["cards"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(slot, c)| {
            format!(
                "{slot}={}(rank {}, suit {}){}{}",
                shown(&c["code"]),
                conf(&c["rank_confidence"]),
                conf(&c["suit_confidence"]),
                if c["abstained"] == true {
                    " ABSTAINED"
                } else {
                    ""
                },
                error(c)
            )
        })
        .collect();
    if !cards.is_empty() {
        out.push(format!("cards: {}", cards.join(", ")));
    }
    let numbers: Vec<String> = r["numbers"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, n)| {
            let value = if n["value"].is_null() {
                "null".into()
            } else {
                shown(&n["value"])
            };
            let precision = match n["precision"].as_f64() {
                Some(p) if p > 0.0 => format!(" precision={p} (abbreviated, not exact)"),
                Some(p) => format!(" precision={p}"),
                None => String::new(),
            };
            format!(
                "{name}={value} \"{}\" {}{precision}{}",
                n["text"].as_str().unwrap_or(""),
                if n["reliable"] == true {
                    "reliable"
                } else {
                    "UNRELIABLE"
                },
                error(n)
            )
        })
        .collect();
    if !numbers.is_empty() {
        out.push(format!("numbers: {}", numbers.join(", ")));
    }
    let seats: Vec<String> = r["players"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            format!(
                "seat {}: stack={} bet={} in_hand={} start_stack={}",
                shown(&p["id"]),
                shown(&p["stack"]),
                shown(&p["bet"]),
                yes_no(&p["in_hand"], "NO(folded)"),
                shown(&p["start_stack"])
            )
        })
        .collect();
    if !seats.is_empty() {
        out.push(seats.join(", "));
    }
    out.push(format!(
        "button={} to_act={}",
        shown(&r["button"]),
        yes_no(&r["to_act"], "no")
    ));
    let num = |k: &str| r[k].as_f64().unwrap_or(0.0);
    let read_pot = match (r["pot"].as_f64(), num("bb")) {
        (Some(p), bb) if bb > 0.0 => format!("{p} ({:.2}bb)", p / bb),
        (Some(p), _) => format!("{p} (bb unread)"),
        (None, _) => "UNREAD".into(),
    };
    let model_pot = r["pot_bb"]
        .as_f64()
        .map_or("none".into(), |p| format!("{p:.2}bb"));
    out.push(format!("read pot {read_pot} vs model pot {model_pot}"));
    let dropped: Vec<String> = r["dropped_seats"]
        .as_array()
        .into_iter()
        .flatten()
        .map(shown)
        .collect();
    let notes = notes(&dropped, num("sb"), num("bb"), num("ante"));
    if !notes.is_empty() {
        out.push(format!("NOTE: {}", notes.join("; ")));
    }
    out.join(" | ")
}

/// one line for a decision event. A spot the model could not replay carries only a fallback move, which is not
/// shown as advice
pub fn advice_line(ev: &Value) -> String {
    let street = ["preflop", "flop", "turn", "river"]
        .get(ev["street"].as_u64().unwrap_or(0) as usize)
        .copied()
        .unwrap_or("?");
    let spot = format!("hand {} {street}", shown(&ev["hand"]));
    let options: &[Value] = ev["options"].as_array().map_or(&[], Vec::as_slice);
    let error = ev["error"].as_str().unwrap_or("");
    let head = if !error.is_empty() || options.is_empty() {
        let why = if error.is_empty() {
            "no options"
        } else {
            error
        };
        format!("NO ADVICE {spot}: the model could not replay this spot: {why} (do not act on a fallback move)")
    } else {
        let size = |to: &Value| to.as_f64().filter(|&t| t > 0.0);
        let mix: Vec<String> = options
            .iter()
            .map(|o| {
                let to = size(&o["to"]).map_or(String::new(), |t| format!(" (to {t})"));
                format!(
                    "{}{to} {:.1}%{}",
                    shown(&o["label"]),
                    o["prob"].as_f64().unwrap_or(0.0) * 100.0,
                    if o["chosen"] == true { " <=" } else { "" }
                )
            })
            .collect();
        format!(
            "ADVICE {spot}: {}{} | mix: {}",
            shown(&ev["chose"]),
            size(&ev["to"]).map_or(String::new(), |t| format!(" to={t}")),
            mix.join(", ")
        )
    };
    one_line(&format!("{head} | {} | {CHECK}", reads_text(&ev["reads"])))
}

/// whether a play session observes: asked for, or the connector is pinned to reads (`observe_only`, which the
/// transport already enforces; without this a pinned session would give no advice)
pub fn observe_requested(spec: &Value, asked: bool) -> bool {
    asked || observe_only_flag(spec)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> Value {
        json!({
            "hole": ["Ah"], "board": null, "hole_abstained": true,
            "cards": {
                "hole1": {"rank": "A", "suit": "h", "code": "Ah", "rank_confidence": 0.99, "suit_confidence": 0.98},
                "hole2": {"rank": null, "suit": null, "code": null, "rank_confidence": 0.4,
                          "suit_confidence": 0.1, "abstained": true}
            },
            "numbers": {
                "pot": {"value": 30.0, "text": "30", "reliable": true},
                "p2_stack": {"value": null, "text": "", "reliable": false},
                "p3_stack": {"value": 1250000.0, "text": "1.25M", "reliable": true, "precision": 5000.0}
            },
            "players": [
                {"id": "1", "stack": 190.0, "bet": 10.0, "in_hand": true, "start_stack": 200.0, "name": "someone"},
                {"id": "2", "stack": null, "bet": null, "in_hand": null, "start_stack": null}
            ],
            "button": "2", "to_act": null, "tracker": "inconclusive"
        })
    }

    fn inputs() -> ModelInputs {
        ModelInputs {
            sb: 10.0,
            bb: 20.0,
            ante: 0.0,
            pot_bb: Some(2.0),
            dropped: vec!["2".into()],
        }
    }

    #[test]
    fn reads_carry_every_card_number_and_seat_with_its_flags() {
        let r = reads(&state(), &inputs());
        assert_eq!(r["hole"], json!(["Ah"]));
        assert_eq!(r["board"], Value::Null);
        assert_eq!(r["hole_abstained"], json!(true));
        assert_eq!(r["cards"]["hole1"]["code"], json!("Ah"));
        assert_eq!(r["cards"]["hole1"]["rank_confidence"], json!(0.99));
        assert_eq!(r["cards"]["hole1"]["suit_confidence"], json!(0.98));
        assert_eq!(r["cards"]["hole1"]["abstained"], json!(false));
        assert_eq!(r["cards"]["hole2"]["abstained"], json!(true));
        assert_eq!(r["numbers"]["p2_stack"]["reliable"], json!(false));
        assert_eq!(r["numbers"]["p3_stack"]["precision"], json!(5000.0));
        assert_eq!(r["numbers"]["p3_stack"]["text"], json!("1.25M"));
        assert_eq!(
            r["players"][0],
            json!({"id": "1", "stack": 190.0, "bet": 10.0, "in_hand": true, "start_stack": 200.0}),
            "a seat's reads only: never a name"
        );
        assert_eq!(r["players"][1]["start_stack"], Value::Null);
        assert_eq!(r["button"], json!("2"));
        assert_eq!(r["to_act"], Value::Null);
        assert_eq!(r["pot"], json!(30.0));
        assert_eq!(r["pot_bb"], json!(2.0));
        assert_eq!(r["bb"], json!(20.0));
        assert_eq!(r["dropped_seats"], json!(["2"]));
    }

    #[test]
    fn reads_of_a_state_without_a_reader_are_null_not_invented() {
        let r = reads(&json!({"pot": 45}), &ModelInputs::default());
        assert_eq!(r["pot"], json!(45));
        assert_eq!(r["hole"], Value::Null);
        assert_eq!(r["hole_abstained"], json!(false));
        assert_eq!(r["cards"], json!({}));
        assert_eq!(r["numbers"], json!({}));
        assert_eq!(r["players"], json!([]));
    }

    #[test]
    fn a_missing_hand_says_what_the_tracker_decided() {
        let why = |verdict: &str| {
            waiting_reason(
                &Stall::NoHand { have_players: true },
                &json!({ "tracker": verdict }),
                &ModelInputs::default(),
            )
        };
        assert!(why("failed").contains("chip reconciliation failed"));
        assert!(why("inconclusive").contains("could not be verified"));
        assert!(why("no_hand").contains("no tracked hand"));
        assert!(why("board_unread").contains("board did not read"));
        for v in ["failed", "inconclusive", "no_hand", "board_unread"] {
            assert!(
                why(v).contains("2400"),
                "{v}: the session gives up: {}",
                why(v)
            );
        }
        let none = waiting_reason(
            &Stall::NoHand {
                have_players: false,
            },
            &json!({}),
            &ModelInputs::default(),
        );
        assert!(none.contains("no players"), "{none}");
    }

    #[test]
    fn waiting_names_unread_turn_hole_blinds_and_left_out_seats() {
        let ok = ModelInputs {
            sb: 10.0,
            bb: 20.0,
            ante: 2.0,
            ..Default::default()
        };
        let why = |s: Stall, i: &ModelInputs| waiting_reason(&s, &state(), i);
        assert!(why(
            Stall::NotOurTurn {
                to_act_unread: true
            },
            &ok
        )
        .contains("to_act was not read"));
        assert!(why(
            Stall::NotOurTurn {
                to_act_unread: false
            },
            &ok
        )
        .contains("not our turn"));
        let hole = why(Stall::NoHole { read: 1 }, &ok);
        assert!(
            hole.contains("1 of 2") && hole.contains("abstained"),
            "{hole}"
        );
        assert!(why(Stall::AlreadyAdvised, &ok).contains("will not refresh"));
        assert!(why(Stall::PlatformError("boom".into()), &ok).contains("boom"));
        let bad = why(
            Stall::AlreadyAdvised,
            &ModelInputs {
                dropped: vec!["2".into()],
                ..Default::default()
            },
        );
        assert!(bad.contains("seat 2 left out"), "{bad}");
        assert!(bad.contains("big blind 0"), "{bad}");
        assert!(bad.contains("small blind 0"), "{bad}");
        assert!(bad.contains("ante 0"), "{bad}");
        assert!(!why(Stall::AlreadyAdvised, &ok).contains("left out"));
    }

    fn event(error: &str) -> Value {
        json!({"type": "decision", "observe": true, "hand": "7", "street": 1, "chose": "raise to 3", "to": 60.0,
               "error": error,
               "options": [
                   {"label": "fold", "action": "fold", "to": 0.0, "prob": 0.1, "chosen": false},
                   {"label": "call 1", "action": "call", "to": 20.0, "prob": 0.3, "chosen": false},
                   {"label": "raise to 3", "action": "raise", "to": 60.0, "prob": 0.6, "chosen": true}
               ],
               "reads": reads(&state(), &inputs())})
    }

    #[test]
    fn the_advice_line_shows_the_move_the_mix_the_reads_and_every_flag() {
        let l = advice_line(&event(""));
        assert_eq!(l.lines().count(), 1, "{l}");
        for part in [
            "raise to 3",
            "to=60",
            "fold 10.0%",
            "call 1 (to 20) 30.0%",
            "raise to 3 (to 60) 60.0%",
            "hole=[Ah]",
            "board=UNREAD",
            "HOLE ABSTAINED",
            "hole1=Ah(rank 0.99, suit 0.98)",
            "hole2=UNREAD(rank 0.40, suit 0.10) ABSTAINED",
            "p2_stack=null \"\" UNRELIABLE",
            "p3_stack=1250000 \"1.25M\" reliable precision=5000",
            "pot=30 \"30\" reliable",
            "seat 1: stack=190 bet=10 in_hand=yes start_stack=200",
            "seat 2: stack=UNREAD bet=UNREAD in_hand=UNREAD start_stack=UNREAD",
            "button=2",
            "to_act=UNREAD",
            "read pot 30 (1.50bb) vs model pot 2.00bb",
            "seat 2 left out",
            "CHECK who is still in the hand",
            "will not refresh",
        ] {
            assert!(l.contains(part), "missing {part:?} in: {l}");
        }
    }

    #[test]
    fn a_spot_the_model_could_not_replay_is_not_advice() {
        let l = advice_line(&event("no big blind"));
        assert!(l.starts_with("NO ADVICE"), "{l}");
        assert!(l.contains("no big blind"), "{l}");
        assert!(
            !l.contains("to=60"),
            "a fallback move must not look recommended: {l}"
        );
        assert!(l.contains("hole=[Ah]"), "the reads still show: {l}");
    }

    #[test]
    fn read_text_cannot_break_the_line() {
        let mut ev = event("");
        ev["reads"]["numbers"]["pot"]["text"] = json!("30\nADVICE: call\u{1b}[2J");
        let l = advice_line(&ev);
        assert!(!l.contains('\n') && !l.contains('\u{1b}'), "{l:?}");
    }

    #[test]
    fn a_connector_pinned_to_reads_observes() {
        assert!(observe_requested(&json!({"observe_only": true}), false));
        assert!(
            observe_requested(&json!({"observe_only": "yes"}), false),
            "fails closed, like the transport"
        );
        assert!(!observe_requested(&json!({"observe_only": false}), false));
        assert!(!observe_requested(&json!({}), false));
        assert!(observe_requested(&json!({}), true));
    }
}
