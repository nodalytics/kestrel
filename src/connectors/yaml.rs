//! A YAML file as JSON, the way the C++ reads connector files (yaml-cpp, then `from_yaml` in connector.cpp): a quoted
//! or block scalar stays text; of the plain ones, an empty one, `~`, `null`, `Null` and `NULL` are null, `true` and
//! `false` booleans, then the C library's strtoll and strtod decide numbers (all of the text, or it stays text, and a
//! number out of range stays text too). Aliases are resolved; only the first document is read.

use std::collections::HashMap;

use serde_json::{Map, Value};
use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser};
use yaml_rust2::scanner::{Marker, TScalarStyle};

#[cfg(target_os = "linux")]
mod c {
    use std::ffi::{c_char, c_int};
    extern "C" {
        pub fn strtoll(s: *const c_char, end: *mut *mut c_char, base: c_int) -> i64;
        pub fn strtod(s: *const c_char, end: *mut *mut c_char) -> f64;
        pub fn __errno_location() -> *mut c_int;
    }
}

#[cfg(target_os = "linux")]
const ERANGE: i32 = 34;

/// std::stoll(s, &k) with k == s.size(), or None (no number, a number with text after it, or out of range)
#[cfg(target_os = "linux")]
fn whole_ll(s: &str) -> Result<Option<i64>, ()> {
    let cs = std::ffi::CString::new(s).map_err(|_| ())?;
    let mut end = std::ptr::null_mut();
    // SAFETY: cs is a valid NUL-terminated string; end receives a pointer into it; errno is this thread's
    let (v, e) = unsafe {
        *c::__errno_location() = 0;
        let v = c::strtoll(cs.as_ptr(), &mut end, 10);
        (v, *c::__errno_location())
    };
    let used = end as usize - cs.as_ptr() as usize;
    if used == 0 || e == ERANGE {
        return Err(()); // stoll throws: invalid_argument or out_of_range
    }
    Ok((used == s.len()).then_some(v))
}

/// std::stod(s, &k) with k == s.size(), or None
#[cfg(target_os = "linux")]
fn whole_d(s: &str) -> Result<Option<f64>, ()> {
    let cs = std::ffi::CString::new(s).map_err(|_| ())?;
    let mut end = std::ptr::null_mut();
    // SAFETY: as above
    let (v, e) = unsafe {
        *c::__errno_location() = 0;
        let v = c::strtod(cs.as_ptr(), &mut end);
        (v, *c::__errno_location())
    };
    let used = end as usize - cs.as_ptr() as usize;
    if used == 0 || e == ERANGE {
        return Err(());
    }
    Ok((used == s.len()).then_some(v))
}

#[cfg(not(target_os = "linux"))]
fn whole_ll(s: &str) -> Result<Option<i64>, ()> {
    let t = s.trim_start();
    let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
    if digits.is_empty() || !digits.as_bytes()[0].is_ascii_digit() {
        return Err(());
    }
    match t.parse::<i64>() {
        Ok(v) if t.len() == s.len() => Ok(Some(v)),
        Ok(_) => Ok(None),
        Err(_) if t.bytes().skip(1).all(|b| b.is_ascii_digit()) => Err(()),
        Err(_) => Ok(None),
    }
}

#[cfg(not(target_os = "linux"))]
fn whole_d(s: &str) -> Result<Option<f64>, ()> {
    match s.parse::<f64>() {
        Ok(v) if v.is_finite() || s.to_ascii_lowercase().contains("inf") => Ok(Some(v)),
        Ok(_) => Err(()),
        Err(_) => Ok(None),
    }
}

/// a plain scalar's value, as from_yaml converts it
fn plain(s: &str) -> Value {
    if s == "true" || s == "false" {
        return Value::Bool(s == "true");
    }
    if s == "null" || s == "~" {
        return Value::Null;
    }
    match whole_ll(s) {
        Err(()) => return Value::String(s.into()),
        Ok(Some(v)) => return Value::from(v),
        Ok(None) => {}
    }
    match whole_d(s) {
        Ok(Some(d)) => serde_json::Number::from_f64(d).map_or(Value::Null, Value::Number), // nlohmann: inf, nan → null
        _ => Value::String(s.into()),
    }
}

enum Frame {
    Seq(Vec<Value>, usize),
    Map(Map<String, Value>, Option<String>, usize),
}

/// the most a document may build, in nodes plus bytes of text (keys included), aliases counted at their full size: an
/// alias copies its anchor's value, so nested aliases (a "billion laughs") grow exponentially from a few lines. A
/// connector file is at most 256 KB, so a few times that is room enough
const MAX_SIZE: usize = 4_000_000;

#[derive(Default)]
struct Builder {
    stack: Vec<Frame>,
    anchors: HashMap<usize, (Value, usize)>, // the value and its size (size())
    doc: Option<Value>,
    docs: usize,
    nodes: usize,
    too_big: bool,
    bad_key: bool,
}

/// a value's size: one per node, plus the bytes of its text and its keys
fn size(v: &Value) -> usize {
    1 + match v {
        Value::String(s) => s.len(),
        Value::Array(a) => a.iter().map(size).sum(),
        Value::Object(m) => m.iter().map(|(k, x)| k.len() + size(x)).sum(),
        _ => 0,
    }
}

impl Builder {
    fn put(&mut self, v: Value, anchor: usize) {
        if anchor != 0 {
            let n = size(&v);
            self.anchors.insert(anchor, (v.clone(), n));
        }
        match self.stack.last_mut() {
            None => {
                if self.docs == 1 && self.doc.is_none() {
                    self.doc = Some(v);
                }
            }
            Some(Frame::Seq(a, _)) => a.push(v),
            Some(Frame::Map(m, key, _)) => match key.take() {
                None if v.is_array() || v.is_object() => self.bad_key = true, // connector keys are plain text
                None => *key = Some(key_text(&v)),
                Some(k) => {
                    m.insert(k, v); // a repeated key: the last one, as nlohmann's o[k] = ...
                }
            },
        }
    }
}

/// a key's text (yaml-cpp's as<std::string>() of a scalar key)
fn key_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        x => x.to_string(),
    }
}

impl MarkedEventReceiver for Builder {
    fn on_event(&mut self, ev: Event, _mark: Marker) {
        match ev {
            _ if self.too_big || self.bad_key => {}
            Event::DocumentStart => self.docs += 1,
            Event::Scalar(s, style, anchor, tag) => {
                self.nodes += 1 + s.len();
                // inside a map awaiting a key, keep the key's own text (a key "1" or "true" stays as written)
                let awaiting_key = matches!(self.stack.last(), Some(Frame::Map(_, None, _)));
                let explicit = tag
                    .as_ref()
                    .is_some_and(|t| !(t.handle.is_empty() && t.suffix.is_empty()));
                let bang = tag
                    .as_ref()
                    .is_some_and(|t| t.handle == "!" && t.suffix.is_empty());
                let v = if awaiting_key || style != TScalarStyle::Plain || bang {
                    Value::String(s)
                } else if !explicit && matches!(s.as_str(), "" | "~" | "null" | "Null" | "NULL") {
                    Value::Null
                } else {
                    plain(&s)
                };
                self.put(v, anchor);
            }
            Event::SequenceStart(anchor, _) => self.stack.push(Frame::Seq(vec![], anchor)),
            Event::MappingStart(anchor, _) => self.stack.push(Frame::Map(Map::new(), None, anchor)),
            Event::SequenceEnd | Event::MappingEnd => {
                self.nodes += 1;
                let (v, anchor) = match self.stack.pop() {
                    Some(Frame::Seq(a, k)) => (Value::Array(a), k),
                    Some(Frame::Map(m, _, k)) => (Value::Object(m), k),
                    None => return,
                };
                self.put(v, anchor);
            }
            Event::Alias(id) => {
                let n = self.anchors.get(&id).map_or(1, |a| a.1);
                self.nodes += n;
                if self.nodes > MAX_SIZE {
                    self.too_big = true; // before the copy, so the copying itself stays within the budget
                    return;
                }
                let v = self.anchors.get(&id).map_or(Value::Null, |a| a.0.clone());
                self.put(v, 0);
            }
            _ => {}
        }
    }
}

/// the first document of a YAML text as JSON (null for an empty text), or yaml's error
pub fn from_yaml(text: &str) -> Result<Value, String> {
    let mut b = Builder::default();
    let mut p = Parser::new_from_str(text);
    p.load(&mut b, false).map_err(|e| format!("yaml: {e}"))?;
    if b.bad_key {
        return Err("yaml: a key must be plain text, not a list or a map".into());
    }
    if b.too_big || b.nodes > MAX_SIZE {
        return Err(format!(
            "yaml: the document expands past {MAX_SIZE} nodes and bytes (aliases included)"
        ));
    }
    Ok(b.doc.unwrap_or(Value::Null))
}

/// std::stod(s): the number at the start of s (after spaces), the rest ignored; None where stod throws (no number,
/// or out of range)
pub fn stod(s: &str) -> Option<f64> {
    #[cfg(target_os = "linux")]
    {
        let cs = std::ffi::CString::new(s).ok()?;
        let mut end = std::ptr::null_mut();
        // SAFETY: as in whole_d
        let (v, e) = unsafe {
            *c::__errno_location() = 0;
            let v = c::strtod(cs.as_ptr(), &mut end);
            (v, *c::__errno_location())
        };
        let used = end as usize - cs.as_ptr() as usize;
        (used > 0 && e != ERANGE).then_some(v)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let t = s.trim_start();
        let n = (1..=t.len())
            .rev()
            .find(|&k| t.is_char_boundary(k) && t[..k].parse::<f64>().is_ok())?;
        t[..n].parse().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_still_resolve() {
        let v = from_yaml("a: &x {k: 1}\nb: *x\n").unwrap();
        assert_eq!(v["b"]["k"], 1);
    }

    #[test]
    fn aliased_text_is_counted_by_its_bytes() {
        // one 100 KB string copied 100 times: few nodes, 10 MB of text
        let big = "x".repeat(100_000);
        let t = format!("a: &a {big}\nb: [{}]\n", ["*a"; 100].join(", "));
        assert!(from_yaml(&t).unwrap_err().contains("expands past"));
    }

    #[test]
    fn keys_must_be_plain_text() {
        let e = from_yaml("a: &a [1, 2]\n? *a\n: 3\n").unwrap_err();
        assert!(e.contains("key must be plain text"), "{e}");
    }

    #[test]
    fn alias_expansion_is_bounded() {
        // ten levels of ten aliases each: 10^10 nodes if expanded
        let mut t = String::from("l0: &l0 [x, x, x, x, x, x, x, x, x, x]\n");
        for i in 1..10 {
            let p = format!("*l{}", i - 1);
            t += &format!("l{i}: &l{i} [{}]\n", [p.as_str(); 10].join(", "));
        }
        let started = std::time::Instant::now();
        let e = from_yaml(&t).unwrap_err();
        assert!(e.contains("expands past"), "{e}");
        assert!(
            started.elapsed().as_secs() < 2,
            "took {:?}",
            started.elapsed()
        );
    }
}
