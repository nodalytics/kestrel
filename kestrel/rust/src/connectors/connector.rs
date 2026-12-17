//! Connector files (`connector.cpp`): a platform described in YAML (or JSON): its routes, which route plays each step
//! of a hand, and where each answer sits in the responses; and the transports that carry the requests (HTTP, a
//! WebSocket), with a patient wrapper that waits out an outage.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Map, Value};

use super::json_util::{contains, get_i64, pairs, parse, size, value_i64, value_int, value_str};
use super::yaml::from_yaml;
use crate::core::random::std_sort;

pub type Vars = BTreeMap<String, String>;

#[derive(Clone, Debug, PartialEq)]
pub struct ConnectorSpec {
    pub name: String,
    pub codec: String,
    pub path: String,
    pub raw: Value,
    pub variant: String,
    pub players: i32,
    pub big: i64,
    pub stack: i64,
    pub env: Vec<String>,
    pub hosts: Vec<String>,
}

impl Default for ConnectorSpec {
    fn default() -> Self {
        ConnectorSpec {
            name: String::new(),
            codec: String::new(),
            path: String::new(),
            raw: Value::Null,
            variant: "nlhe".into(),
            players: 2,
            big: 100,
            stack: 20000,
            env: vec![],
            hosts: vec![],
        }
    }
}

const NAME_CHARS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._-";

fn read_raw(path: &str) -> Result<Value, String> {
    if path.ends_with(".json") {
        let text = std::fs::read_to_string(path).map_err(|_| format!("cannot read {path}"))?;
        return serde_json::from_str(&text).map_err(|e| format!("json: {e}"));
    }
    let text = std::fs::read(path).map_err(|_| format!("bad file: {path}"))?;
    from_yaml(&String::from_utf8_lossy(&text))
}

pub fn load_connector(path: &str) -> Result<ConnectorSpec, String> {
    let mut c = ConnectorSpec {
        path: path.to_string(),
        raw: read_raw(path)?,
        ..Default::default()
    };
    let r = &c.raw;
    c.name = value_str(r, "name", "")?;
    if c.name.is_empty() {
        return Err(format!("{path}: no name"));
    }
    if c.name.len() > 64
        || c.name.contains("..")
        || c.name.chars().any(|ch| !NAME_CHARS.contains(ch))
    {
        return Err(format!(
            "{path}: name may use letters, digits, '.', '_' and '-' only"
        ));
    }
    c.codec = value_str(r, "codec", "")?;
    if c.codec.is_empty() {
        return Err(format!("{}: no codec", c.name));
    }
    if let Some(g) = r.get("game") {
        c.variant = value_str(g, "variant", &c.variant)?;
        c.players = value_int(g, "players", c.players)?;
        if let Some(b) = g.get("blinds").filter(|b| size(b) == 2) {
            match b {
                Value::Array(a) => c.big = get_i64(&a[1])?,
                Value::Object(_) => {
                    return Err("[json.exception.type_error.305] cannot use operator[] with a numeric argument with object".into())
                }
                _ => {}
            }
        }
        c.stack = value_i64(g, "stack", c.stack)?;
    }
    if c.variant != "nlhe" {
        return Err(format!("{}: Texas hold'em (nlhe) only", c.name));
    }
    for k in ["transport", "routes", "flow", "fields"] {
        if !contains(r, k) {
            return Err(format!("{}: no {k}", c.name));
        }
    }
    for (step, route) in pairs(&r["flow"]) {
        if !route.as_str().is_some_and(|n| contains(&r["routes"], n)) {
            return Err(format!("{}: flow.{step} names no route in routes", c.name));
        }
    }
    for k in ["start", "act"] {
        if !contains(&r["flow"], k) {
            return Err(format!("{}: flow.{k} is required", c.name));
        }
    }
    for (name, rt) in pairs(&r["routes"]) {
        if !contains(rt, "path") && !contains(rt, "message") {
            return Err(format!(
                "{}: routes.{name} has no path (HTTP) or message (WebSocket)",
                c.name
            ));
        }
        let m = value_str(rt, "method", "POST")?;
        if !["GET", "POST", "PUT", "PATCH", "DELETE"].contains(&m.as_str()) {
            return Err(format!("{}: routes.{name}: method {m}", c.name));
        }
    }
    fn scan(j: &Value, name: &str, env: &mut Vec<String>) -> Result<(), String> {
        match j {
            Value::String(s) => {
                let mut from = 0;
                while let Some(a) = s[from..].find("${env:").map(|i| i + from) {
                    let rest = &s[a + 6..];
                    let var = rest.find('}').map_or(rest, |b| &rest[..b]);
                    if !var.starts_with("KESTREL_") {
                        return Err(format!(
                            "{name}: ${{env:{var}}}: connectors may read KESTREL_* variables only"
                        ));
                    }
                    if !env.iter().any(|e| e == var) {
                        env.push(var.to_string());
                    }
                    from = a + 1;
                }
            }
            Value::Object(o) => {
                for v in o.values() {
                    scan(v, name, env)?;
                }
            }
            Value::Array(a) => {
                for v in a {
                    scan(v, name, env)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut env = vec![];
    scan(r, &c.name, &mut env)?;
    c.env = env;
    let tr = &r["transport"];
    let ws = value_str(tr, "websocket", "")?; // the default is worked out first, as the C++ argument is
    c.hosts.push(value_str(tr, "base_url", &ws)?);
    for (_, rt) in pairs(&r["routes"]) {
        let p = value_str(rt, "path", "")?;
        if p.contains("://") {
            c.hosts.push(p);
        }
    }
    Ok(c)
}

/// every connector file in a folder (.yaml, .yml, .json), sorted by name; the files that fail go into errors
pub fn load_connectors(dir: &str, mut errors: Option<&mut Vec<String>>) -> Vec<ConnectorSpec> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = Path::new(dir).join(e.file_name()).display().to_string();
        if !(p.ends_with(".yaml") || p.ends_with(".yml") || p.ends_with(".json")) {
            continue;
        }
        match load_connector(&p) {
            Ok(c) => out.push(c),
            Err(x) => {
                if let Some(errs) = errors.as_deref_mut() {
                    errs.push(format!("{p}: {x}"));
                }
            }
        }
    }
    // std::sort by name (not stable: files of one name keep the C++'s order, from the same directory order)
    let mut order: Vec<usize> = (0..out.len()).collect();
    std_sort(&mut order, |&a, &b| out[a].name < out[b].name);
    let mut slots: Vec<Option<ConnectorSpec>> = out.into_iter().map(Some).collect();
    order
        .iter()
        .map(|&i| slots[i].take().expect("each index once"))
        .collect()
}

/// Add a connector (its YAML or JSON text) to a folder as <name>.yaml, after the same checks as loading one. Refuses a
/// name already in `taken` (connectors in other folders) and, unless `replace`, one already in the folder. Written to a
/// temporary file and renamed, so a half-written connector is never loaded.
pub fn install_connector(
    text: &str,
    dir: &str,
    taken: &[String],
    replace: bool,
) -> Result<ConnectorSpec, String> {
    if text.len() > 256 * 1024 {
        return Err("a connector file is at most 256 KB".into());
    }
    let _ = std::fs::create_dir_all(dir);
    let tmp = Path::new(dir)
        .join(format!(".adding-{}.yaml.part", rand_u32()))
        .display()
        .to_string();
    std::fs::write(&tmp, text).map_err(|_| format!("cannot write in {dir}"))?;
    let mut c = match load_connector(&tmp) {
        Ok(c) => c,
        Err(why) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(match why.strip_prefix(tmp.as_str()) {
                Some(rest) => format!("the file{rest}"),
                None => why,
            });
        }
    };
    let fail = |why: String| {
        let _ = std::fs::remove_file(&tmp);
        Err(why)
    };
    if taken.contains(&c.name) {
        return fail(format!(
            "a connector named {} comes with Kestrel or another folder; give yours another name",
            c.name
        ));
    }
    let mut old = String::new();
    for x in load_connectors(dir, None) {
        if x.name == c.name && x.path != tmp {
            old = x.path;
        }
    }
    if !old.is_empty() && !replace {
        return fail(format!(
            "a connector named {} is already added (replace it to update it)",
            c.name
        ));
    }
    let dest = Path::new(dir).join(format!("{}.yaml", c.name));
    if !old.is_empty() && Path::new(&old) != dest {
        let _ = std::fs::remove_file(&old);
    }
    if let Err(e) = std::fs::rename(&tmp, &dest) {
        return fail(format!("cannot save {}: {}", dest.display(), strerror(&e)));
    }
    c.path = dest.display().to_string();
    Ok(c)
}

/// an io error's text as std::error_code::message() gives it (strerror, without Rust's "(os error N)")
fn strerror(e: &std::io::Error) -> String {
    let s = e.to_string();
    match s.rfind(" (os error ") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

fn rand_u32() -> u32 {
    let mut b = [0u8; 4];
    if getrandom(&mut b).is_err() {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        return t as u32 ^ std::process::id();
    }
    u32::from_ne_bytes(b)
}

fn getrandom(b: &mut [u8]) -> std::io::Result<()> {
    use std::io::Read;
    std::fs::File::open("/dev/urandom")?.read_exact(b)
}

/// Remove the connector of that name from a folder; false if the folder has none.
pub fn remove_connector(name: &str, dir: &str) -> bool {
    let mut gone = false;
    for x in load_connectors(dir, None) {
        if x.name == name {
            gone = std::fs::remove_file(&x.path).is_ok() || gone;
        }
    }
    gone
}

/// a route's template with ${name} filled from vars and ${env:KESTREL_*} from the environment; "${num:name}" alone is
/// sent as a number; in an object, a key whose value is a lone placeholder with no value is left out
pub fn render(t: &Value, vars: &Vars) -> Result<Value, String> {
    match t {
        Value::String(s) => {
            if s.starts_with("${num:") && s.ends_with('}') && s.find('}') == Some(s.len() - 1) {
                return Ok(match vars.get(&s[6..s.len() - 1]) {
                    None => json!(""),
                    Some(v) if v.is_empty() => json!(""),
                    Some(v) => match parse(v) {
                        Some(n @ Value::Number(_)) => n,
                        _ => json!(v),
                    },
                });
            }
            let mut out = String::new();
            let mut k = 0;
            while k < s.len() {
                let Some(a) = s[k..].find("${").map(|i| i + k) else {
                    out += &s[k..];
                    break;
                };
                let Some(b) = s[a..].find('}').map(|i| i + a) else {
                    return Err(format!("unclosed ${{ in {s}"));
                };
                out += &s[k..a];
                let key = &s[a + 2..b];
                if let Some(name) = key.strip_prefix("env:") {
                    if !name.starts_with("KESTREL_") {
                        return Err(format!(
                            "${{env:{name}}}: connectors may read KESTREL_* variables only"
                        ));
                    }
                    out += &std::env::var(name).unwrap_or_default();
                } else if let Some(v) = vars.get(key) {
                    out += v;
                }
                k = b + 1;
            }
            Ok(Value::String(out))
        }
        Value::Object(o) => {
            let mut m = Map::new();
            for (k, v) in o {
                if let Value::String(s) = v {
                    if s.len() > 3
                        && s.starts_with("${")
                        && s.ends_with('}')
                        && !s[2..].contains("${")
                    {
                        let r = render(v, vars)?;
                        if r.as_str() == Some("") {
                            continue;
                        }
                    }
                }
                m.insert(k.clone(), render(v, vars)?);
            }
            Ok(Value::Object(m))
        }
        Value::Array(a) => Ok(Value::Array(
            a.iter()
                .map(|v| render(v, vars))
                .collect::<Result<_, _>>()?,
        )),
        x => Ok(x.clone()),
    }
}

/// a spec as JSON, for the checks
pub fn spec_json(c: &ConnectorSpec) -> Value {
    json!({"name": c.name, "codec": c.codec, "path": c.path, "raw": c.raw, "variant": c.variant, "players": c.players,
           "big": c.big, "stack": c.stack, "env": c.env, "hosts": c.hosts})
}
