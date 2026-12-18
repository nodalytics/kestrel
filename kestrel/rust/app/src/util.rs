//! Reading the server's JSON as Qt's QJsonValue does (a missing key or a wrong type gives the default), and the
//! number formats the Qt app shows.

use serde_json::Value;

static EMPTY: Vec<Value> = Vec::new();

/// v[k] as an array, or none
pub fn arr<'a>(v: &'a Value, k: &str) -> &'a Vec<Value> {
    v.get(k).and_then(Value::as_array).unwrap_or(&EMPTY)
}

/// v[k] as a string, or ""
pub fn string(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

/// v[k] as a string, or the default when it is missing or not a string (QJsonValue::toString(default))
pub fn string_or(v: &Value, k: &str, default: &str) -> String {
    v.get(k)
        .and_then(Value::as_str)
        .unwrap_or(default)
        .to_string()
}

/// v[k] as a number, or the default
pub fn num(v: &Value, k: &str, default: f64) -> f64 {
    v.get(k).and_then(Value::as_f64).unwrap_or(default)
}

/// v[k] as an integer (QJsonValue::toInt: a whole double counts), or the default
pub fn int(v: &Value, k: &str, default: i64) -> i64 {
    match v.get(k) {
        Some(x) => x
            .as_i64()
            .or_else(|| x.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64))
            .unwrap_or(default),
        None => default,
    }
}

pub fn boolean(v: &Value, k: &str, default: bool) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(default)
}

/// a JSON value as QVariant::toString shows it
pub fn variant(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        x => x.to_string(),
    }
}

/// a stack or a bet in big blinds: whole numbers without a decimal, others to one
pub fn bb_text(x: f64) -> String {
    if (x - x.round()).abs() < 1e-9 {
        format!("{x:.0}")
    } else {
        format!("{x:.1}")
    }
}

/// +1.5, -0.3
pub fn sign(x: f64) -> String {
    format!("{}{x:.1}", if x >= 0.0 { "+" } else { "" })
}
