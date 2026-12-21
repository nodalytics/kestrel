//! Offline accuracy gate for the desktop reader (Phase 1b-ii, Milestone 1).
//!
//! Grades a read state doc against a hand-verified label. The acceptance bar is
//! **zero-wrong**: a non-null value that differs from the label is a WRONG read (the cardinal
//! sin), while a `null`/empty read against a non-null label is a safe REJECT. Reject rate is
//! reported so the ceiling can be calibrated (a human-legible field must read, not null).

use serde_json::{json, Value};

use super::session::at;

/// one field that read a non-null value different from its label.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldMiss {
    pub field: String,
    pub got: Value,
    pub want: Value,
}

/// the grade of a single frame.
#[derive(Debug, Default)]
pub struct FrameReport {
    pub wrong: Vec<FieldMiss>,
    pub rejected: Vec<String>,
    pub ok: usize,
}

/// aggregate over a fixture set.
#[derive(Debug, Default)]
pub struct EvalSummary {
    pub wrong: usize,
    pub reject_rate: f64,
    pub fields: usize,
}

/// null, an empty array, or an empty string — a read that declined to commit a value.
fn is_empty(v: &Value) -> bool {
    v.is_null()
        || v.as_array().is_some_and(|a| a.is_empty())
        || v.as_str().is_some_and(str::is_empty)
}

/// How one read grades against its label.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Grade {
    Ok,
    /// a safe under-read (null / a strict subset) — never a wrong value, just less of it
    Reject,
    /// a present value that differs from the label — the cardinal sin
    Wrong,
}

impl Grade {
    /// the worse of two grades (Wrong dominates Reject dominates Ok), so a composite is WRONG if
    /// any element is wrong, else REJECT if any element under-read, else OK.
    fn worse(self, o: Grade) -> Grade {
        match (self, o) {
            (Grade::Wrong, _) | (_, Grade::Wrong) => Grade::Wrong,
            (Grade::Reject, _) | (_, Grade::Reject) => Grade::Reject,
            _ => Grade::Ok,
        }
    }
}

/// Grade a card group (order-insensitive string arrays). Equal multiset ⇒ Ok; a strict subset of
/// the label (every present card correct, fewer present — e.g. a chip-obscured board card the
/// reader safely dropped) ⇒ Reject; anything else (a card not in the label, or too many) ⇒ Wrong.
fn grade_card_set(got: &[Value], want: &[Value]) -> Grade {
    let mut g: Vec<&str> = got.iter().filter_map(Value::as_str).collect();
    let mut w: Vec<&str> = want.iter().filter_map(Value::as_str).collect();
    g.sort_unstable();
    w.sort_unstable();
    if g == w {
        return Grade::Ok;
    }
    // subset? walk the sorted label consuming each got card in order.
    let mut wi = 0usize;
    for card in &g {
        while wi < w.len() && &w[wi] != card {
            wi += 1;
        }
        if wi == w.len() {
            return Grade::Wrong; // a got card not covered by the (remaining) label
        }
        wi += 1;
    }
    Grade::Reject // every got card present in the label, but fewer than labelled
}

/// Grade a read against its label element-wise, so a safe partial read (a dropped card, an
/// under-read stack) is a REJECT while any present mismatch is WRONG. String arrays are card
/// groups (order-insensitive); object/other arrays and objects recurse per element/field;
/// scalars compare exactly (null/empty vs a labelled value is a reject).
fn grade_value(got: &Value, want: &Value) -> Grade {
    if let (Some(ga), Some(wa)) = (got.as_array(), want.as_array()) {
        let all_str = |x: &[Value]| x.iter().all(Value::is_string);
        if all_str(ga) && all_str(wa) {
            return grade_card_set(ga, wa);
        }
        // object/other arrays (e.g. players): align by index (label is written in seat order).
        let mut grade = Grade::Ok;
        for (i, w) in wa.iter().enumerate() {
            grade = grade.worse(match ga.get(i) {
                Some(g) => grade_value(g, w),
                None => Grade::Reject, // a seat the reader did not report — under-read
            });
        }
        if ga.len() > wa.len() {
            grade = grade.worse(Grade::Wrong); // more elements than labelled
        }
        return grade;
    }
    if let (Some(go), Some(wo)) = (got.as_object(), want.as_object()) {
        let mut grade = Grade::Ok;
        for (k, w) in wo {
            grade = grade.worse(grade_value(go.get(k).unwrap_or(&Value::Null), w));
        }
        return grade;
    }
    if is_empty(got) && !is_empty(want) {
        Grade::Reject
    } else if got == want {
        Grade::Ok
    } else {
        Grade::Wrong
    }
}

fn classify(field: &str, got: Value, want: &Value, rep: &mut FrameReport) {
    match grade_value(&got, want) {
        Grade::Ok => rep.ok += 1,
        Grade::Reject => rep.rejected.push(field.to_string()),
        Grade::Wrong => rep.wrong.push(FieldMiss {
            field: field.to_string(),
            got,
            want: want.clone(),
        }),
    }
}

/// Grade one frame's reads against its label. `label.fields` is mapped through the spec's
/// `fields:` via [`at`]; `label.raw` is read by JSON pointer (raw bet/pot/… for Milestone 2's
/// benefit). Returns an error only when the spec's `fields:` mapping is itself malformed.
pub fn grade_frame(doc: &Value, fields: &Value, label: &Value) -> Result<FrameReport, String> {
    let mut rep = FrameReport::default();
    if let Some(f) = label.get("fields").and_then(Value::as_object) {
        for (key, want) in f {
            let got = at(doc, fields, key)?;
            classify(key, got, want, &mut rep);
        }
    }
    if let Some(r) = label.get("raw").and_then(Value::as_object) {
        for (key, want) in r {
            let ptr = if key.starts_with('/') {
                key.clone()
            } else {
                format!("/{key}")
            };
            let got = doc.pointer(&ptr).cloned().unwrap_or(Value::Null);
            classify(key, got, want, &mut rep);
        }
    }
    Ok(rep)
}

/// Aggregate frame reports: total wrong (gate fails if > 0) and reject rate over all graded fields.
pub fn summarize(reports: &[FrameReport]) -> EvalSummary {
    let (mut wrong, mut rejected, mut fields) = (0usize, 0usize, 0usize);
    for r in reports {
        wrong += r.wrong.len();
        rejected += r.rejected.len();
        fields += r.ok + r.rejected.len() + r.wrong.len();
    }
    EvalSummary {
        wrong,
        reject_rate: if fields == 0 {
            0.0
        } else {
            rejected as f64 / fields as f64
        },
        fields,
    }
}

/// Build a `{"fields": {key: <current read>}}` label template: one entry per field the spec's
/// `fields:` maps, pre-filled with the current `at()` read for a human to verify/correct. An
/// unreadable field is `null` but still present, so every field gets hand-checked.
pub fn label_template(doc: &Value, fields: &Value) -> Value {
    let mut out = serde_json::Map::new();
    if let Some(obj) = fields.as_object() {
        for key in obj.keys() {
            let got = at(doc, fields, key).unwrap_or(Value::Null);
            out.insert(key.clone(), got);
        }
    }
    json!({ "fields": Value::Object(out) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grade_counts_wrong_reject_ok() {
        let doc = json!({"stack": 20.0, "pot": null, "board": ["4h", "Kd"]});
        let fields = json!({"stack": "/stack", "pot": "/pot", "board": "/board"});
        let label = json!({"fields": {"stack": 20.0, "pot": 50.0, "board": ["4h", "Ad"]}});
        let rep = grade_frame(&doc, &fields, &label).unwrap();
        assert_eq!(rep.ok, 1); // stack read correctly
        assert_eq!(rep.rejected.len(), 1); // pot null vs labelled 50
        assert_eq!(rep.wrong.len(), 1); // board Kd vs labelled Ad
    }

    #[test]
    fn wrong_card_is_not_a_reject() {
        let doc = json!({"hole": ["4h", "Kd"]});
        let fields = json!({"hole": "/hole"});
        let label = json!({"fields": {"hole": ["4h", "Ad"]}});
        let rep = grade_frame(&doc, &fields, &label).unwrap();
        assert_eq!(rep.wrong.len(), 1);
        assert!(rep.rejected.is_empty());
    }

    #[test]
    fn raw_pointer_fields_are_graded() {
        let fields = json!({});
        let label = json!({"raw": {"numbers/pot/value": 50.0}});
        let ok = grade_frame(
            &json!({"numbers": {"pot": {"value": 50.0}}}),
            &fields,
            &label,
        )
        .unwrap();
        assert_eq!(ok.ok, 1);
        let wrong = grade_frame(
            &json!({"numbers": {"pot": {"value": 60.0}}}),
            &fields,
            &label,
        )
        .unwrap();
        assert_eq!(wrong.wrong.len(), 1);
        let rej = grade_frame(
            &json!({"numbers": {"pot": {"value": null}}}),
            &fields,
            &label,
        )
        .unwrap();
        assert_eq!(rej.rejected.len(), 1);
    }

    #[test]
    fn short_card_array_is_reject_not_wrong() {
        // a chip-obscured board card is safely dropped -> shorter, all-correct array -> REJECT
        let doc = json!({"board": ["Kc", "Qc"]});
        let fields = json!({"board": "/board"});
        let label = json!({"fields": {"board": ["3h", "Kc", "Qc"]}});
        let rep = grade_frame(&doc, &fields, &label).unwrap();
        assert_eq!(rep.rejected.len(), 1);
        assert!(rep.wrong.is_empty());
    }

    #[test]
    fn player_under_read_is_reject_wrong_stack_is_wrong() {
        let fields =
            json!({"players": {"at": "/players", "items": {"id": "/id", "stack": "/stack"}}});
        // seat 2 stack under-read to null -> REJECT (no stack read wrong)
        let under = json!({"players": [{"id": "1", "stack": 20.0}, {"id": "2", "stack": null}]});
        let label = json!({"fields": {"players": [{"id": "1", "stack": 20.0}, {"id": "2", "stack": 30.0}]}});
        let rep = grade_frame(&under, &fields, &label).unwrap();
        assert_eq!(rep.rejected.len(), 1);
        assert!(rep.wrong.is_empty());
        // seat 2 stack read to a WRONG non-null value -> WRONG
        let wrong = json!({"players": [{"id": "1", "stack": 20.0}, {"id": "2", "stack": 25.0}]});
        let rep2 = grade_frame(&wrong, &fields, &label).unwrap();
        assert_eq!(rep2.wrong.len(), 1);
        assert!(rep2.rejected.is_empty());
    }

    #[test]
    fn button_to_act_finished_grade_under_zero_wrong() {
        // the M1 follow-up fields: `button` (a seat string) and `to_act`/`finished` (booleans) are
        // graded by the SAME zero-wrong contract — a present mismatch is WRONG (gate fails), a
        // null read is a safe REJECT.
        let fields = json!({
            "button": "/button",
            "to_act": "/to_act",
            "finished": "/finished",
        });
        let label = json!({"fields": {"button": "2", "to_act": true, "finished": false}});

        // all correct (incl. a correctly-read `false`) => OK, nothing wrong or rejected.
        let right = json!({"button": "2", "to_act": true, "finished": false});
        let rep = grade_frame(&right, &fields, &label).unwrap();
        assert_eq!(rep.ok, 3);
        assert!(rep.wrong.is_empty() && rep.rejected.is_empty());

        // a WRONG button seat (non-null, != label) is the cardinal sin => gate fails.
        let wrong_seat = json!({"button": "3", "to_act": true, "finished": false});
        let rep = grade_frame(&wrong_seat, &fields, &label).unwrap();
        assert_eq!(rep.wrong.len(), 1);
        assert_eq!(rep.wrong[0].field, "button");

        // to_act read `false` when the label is `true` is a WRONG read (acting-out-of-turn risk),
        // never a reject — a present boolean mismatch must fail the gate.
        let wrong_turn = json!({"button": "2", "to_act": false, "finished": false});
        let rep = grade_frame(&wrong_turn, &fields, &label).unwrap();
        assert_eq!(rep.wrong.len(), 1);
        assert_eq!(rep.wrong[0].field, "to_act");

        // null reads (slot unseen / puck not found) are safe REJECTs, never wrong.
        let unseen = json!({"button": null, "to_act": null, "finished": null});
        let rep = grade_frame(&unseen, &fields, &label).unwrap();
        assert!(rep.wrong.is_empty());
        assert_eq!(rep.rejected.len(), 3);
    }

    #[test]
    fn label_template_has_entry_per_field() {
        let doc = json!({"a": 5, "hole": ["4h", "Ad"]});
        let fields = json!({"a": "/a", "hole": "/hole", "missing": "/nope"});
        let t = label_template(&doc, &fields);
        let f = t["fields"].as_object().unwrap();
        assert_eq!(f.len(), 3); // one entry per mapped field
        assert_eq!(f["a"], json!(5)); // pre-filled with the current read
        assert_eq!(f["hole"], json!(["4h", "Ad"]));
        assert_eq!(f["missing"], json!(null)); // unreadable -> null, still present to hand-fill
    }
}
