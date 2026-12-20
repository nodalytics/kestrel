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

/// Arrays of strings (card groups) compare order-insensitively; everything else exactly.
fn values_equal(a: &Value, b: &Value) -> bool {
    if let (Some(aa), Some(bb)) = (a.as_array(), b.as_array()) {
        let all_str = |x: &[Value]| x.iter().all(Value::is_string);
        if all_str(aa) && all_str(bb) {
            if aa.len() != bb.len() {
                return false;
            }
            let mut aa: Vec<&str> = aa.iter().filter_map(Value::as_str).collect();
            let mut bb: Vec<&str> = bb.iter().filter_map(Value::as_str).collect();
            aa.sort_unstable();
            bb.sort_unstable();
            return aa == bb;
        }
    }
    a == b
}

fn classify(field: &str, got: Value, want: &Value, rep: &mut FrameReport) {
    if is_empty(&got) && !is_empty(want) {
        rep.rejected.push(field.to_string());
    } else if values_equal(&got, want) {
        rep.ok += 1;
    } else {
        rep.wrong.push(FieldMiss { field: field.to_string(), got, want: want.clone() });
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
            let ptr = if key.starts_with('/') { key.clone() } else { format!("/{key}") };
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
        reject_rate: if fields == 0 { 0.0 } else { rejected as f64 / fields as f64 },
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
        let ok = grade_frame(&json!({"numbers": {"pot": {"value": 50.0}}}), &fields, &label).unwrap();
        assert_eq!(ok.ok, 1);
        let wrong =
            grade_frame(&json!({"numbers": {"pot": {"value": 60.0}}}), &fields, &label).unwrap();
        assert_eq!(wrong.wrong.len(), 1);
        let rej =
            grade_frame(&json!({"numbers": {"pot": {"value": null}}}), &fields, &label).unwrap();
        assert_eq!(rej.rejected.len(), 1);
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
