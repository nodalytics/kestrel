//! nlohmann::json's habits that the connectors rely on, so the Rust reads the same records the same way.

use serde_json::Value;

/// what a C++ range-for over a json value visits: an array's elements, an object's values, nothing for null, and any
/// other value once, itself
pub fn items(v: &Value) -> Vec<&Value> {
    match v {
        Value::Array(a) => a.iter().collect(),
        Value::Object(o) => o.values().collect(),
        Value::Null => vec![],
        x => vec![x],
    }
}

/// j.value(key, default) for an object; the default when the key is missing (or j is not an object)
pub fn get<'a>(j: &'a Value, key: &str) -> Option<&'a Value> {
    j.as_object().and_then(|o| o.get(key))
}
