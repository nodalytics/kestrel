//! nlohmann::json's habits that the core and the connectors rely on, so the Rust reads the same records the same way.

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

/// nlohmann's name for a value's type, as its error messages give it
pub fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// the pairs a C++ `for (auto& [k, v] : j.items())` visits: an object's keys, an array's indices as text, nothing for
/// null, and any other value once under ""
pub fn pairs(v: &Value) -> Vec<(String, &Value)> {
    match v {
        Value::Object(o) => o.iter().map(|(k, x)| (k.clone(), x)).collect(),
        Value::Array(a) => a
            .iter()
            .enumerate()
            .map(|(i, x)| (i.to_string(), x))
            .collect(),
        Value::Null => vec![],
        x => vec![(String::new(), x)],
    }
}

/// j.contains(key): false for anything but an object
pub fn contains(j: &Value, key: &str) -> bool {
    j.as_object().is_some_and(|o| o.contains_key(key))
}

/// j.get<std::string>()
pub fn get_str(v: &Value) -> Result<String, String> {
    v.as_str().map(String::from).ok_or_else(|| {
        format!(
            "[json.exception.type_error.302] type must be string, but is {}",
            type_name(v)
        )
    })
}

/// j.get<double>(): a number; a boolean is refused, as nlohmann's number_float_t is
pub fn get_f64(v: &Value) -> Result<f64, String> {
    match v {
        Value::Number(n) => Ok(n.as_f64().unwrap_or(0.0)),
        x => Err(format!(
            "[json.exception.type_error.302] type must be number, but is {}",
            type_name(x)
        )),
    }
}

/// j.get<int64_t>(): a number (a float truncates); a boolean is refused, as nlohmann's number_integer_t is
pub fn get_i64(v: &Value) -> Result<i64, String> {
    match v {
        Value::Number(n) => Ok(n
            .as_i64()
            .or_else(|| n.as_u64().map(|u| u as i64))
            .unwrap_or_else(|| n.as_f64().unwrap_or(0.0) as i64)),
        x => Err(format!(
            "[json.exception.type_error.302] type must be number, but is {}",
            type_name(x)
        )),
    }
}

/// j.get<int>(): a number or a boolean (nlohmann's generic arithmetic conversion takes both)
pub fn get_int(v: &Value) -> Result<i32, String> {
    match v {
        Value::Bool(b) => Ok(*b as i32),
        x => get_i64(x).map(|n| n as i32),
    }
}

fn value_of<'a>(j: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    match j {
        Value::Object(o) => Ok(o.get(key)),
        x => Err(format!(
            "[json.exception.type_error.306] cannot use value() with {}",
            type_name(x)
        )),
    }
}

/// j.value(key, default) for a string
pub fn value_str(j: &Value, key: &str, default: &str) -> Result<String, String> {
    value_of(j, key)?.map_or(Ok(default.to_string()), get_str)
}

/// j.value(key, default) for an integer
pub fn value_i64(j: &Value, key: &str, default: i64) -> Result<i64, String> {
    value_of(j, key)?.map_or(Ok(default), get_i64)
}

/// j.value(key, default) for an int
pub fn value_int(j: &Value, key: &str, default: i32) -> Result<i32, String> {
    value_of(j, key)?.map_or(Ok(default), get_int)
}

/// j.value(key, default) for a double
pub fn value_f64(j: &Value, key: &str, default: f64) -> Result<f64, String> {
    value_of(j, key)?.map_or(Ok(default), get_f64)
}

/// j.at(key)
pub fn at<'a>(j: &'a Value, key: &str) -> Result<&'a Value, String> {
    match j {
        Value::Object(o) => o
            .get(key)
            .ok_or_else(|| format!("[json.exception.out_of_range.403] key '{key}' not found")),
        x => Err(format!(
            "[json.exception.type_error.304] cannot use at() with {}",
            type_name(x)
        )),
    }
}

/// j.size()
pub fn size(j: &Value) -> usize {
    match j {
        Value::Null => 0,
        Value::Array(a) => a.len(),
        Value::Object(o) => o.len(),
        _ => 1,
    }
}

/// json::parse(text, nullptr, false): None where nlohmann would give a discarded value
pub fn parse(text: &str) -> Option<Value> {
    serde_json::from_str(text).ok()
}

/// a JSON pointer's tokens, as nlohmann's json_pointer parses one (its errors when it would throw)
pub fn pointer_tokens(p: &str) -> Result<Vec<String>, String> {
    if p.is_empty() {
        return Ok(vec![]);
    }
    if !p.starts_with('/') {
        return Err(format!(
            "[json.exception.parse_error.107] parse error at byte 1: JSON pointer must be empty or begin with '/' - was: '{p}'"
        ));
    }
    let mut out = vec![];
    for tok in p[1..].split('/') {
        let b = tok.as_bytes();
        for (i, &c) in b.iter().enumerate() {
            if c == b'~' && !matches!(b.get(i + 1), Some(b'0') | Some(b'1')) {
                return Err("[json.exception.parse_error.108] parse error: escape character '~' must be followed with '0' or '1'".into());
            }
        }
        out.push(tok.replace("~1", "/").replace("~0", "~"));
    }
    Ok(out)
}

/// j.contains(ptr) ? &j[ptr] : None, with the pointer's syntax errors
pub fn ptr<'a>(j: &'a Value, p: &str) -> Result<Option<&'a Value>, String> {
    let toks = pointer_tokens(p)?;
    let mut cur = j;
    for t in &toks {
        cur = match cur {
            Value::Object(o) => match o.get(t) {
                Some(v) => v,
                None => return Ok(None),
            },
            Value::Array(a) => {
                let ok = !t.is_empty()
                    && t.bytes().all(|c| c.is_ascii_digit())
                    && (t == "0" || !t.starts_with('0'));
                match ok
                    .then(|| t.parse::<usize>().ok())
                    .flatten()
                    .and_then(|i| a.get(i))
                {
                    Some(v) => v,
                    None => return Ok(None),
                }
            }
            _ => return Ok(None),
        };
    }
    Ok(Some(cur))
}

/// nlohmann's ==: numbers by value whatever their kind (1 == 1.0)
pub fn json_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            if x.is_f64() || y.is_f64() {
                x.as_f64() == y.as_f64()
            } else {
                x == y
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| json_eq(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| json_eq(v, w)))
        }
        _ => a == b,
    }
}

/// a value as an id: a string as itself, null as "", anything else as its JSON
pub fn id_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        x => x.to_string(),
    }
}

/// nlohmann's dump(1): one space per level
pub fn dump_indent1(j: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(
        &mut out,
        serde_json::ser::PrettyFormatter::with_indent(b" "),
    );
    serde::Serialize::serialize(j, &mut ser).expect("a json value serialises");
    out
}

/// j.value(key, default) for a boolean
pub fn value_bool(j: &Value, key: &str, default: bool) -> Result<bool, String> {
    match value_of(j, key)? {
        None => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(x) => Err(format!(
            "[json.exception.type_error.302] type must be boolean, but is {}",
            type_name(x)
        )),
    }
}

/// j[key] = v, refused (as nlohmann throws) when j is neither an object nor null; serde would panic
pub fn set_key(j: &mut Value, key: &str, v: Value) -> Result<(), String> {
    match j {
        Value::Null => {
            *j = Value::Object(Default::default());
            set_key(j, key, v)
        }
        Value::Object(o) => {
            o.insert(key.to_string(), v);
            Ok(())
        }
        x => Err(format!(
            "[json.exception.type_error.305] cannot use operator[] with a string argument with {}",
            type_name(x)
        )),
    }
}
