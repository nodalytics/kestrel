//! Connector files (`connector.cpp`): a platform described in YAML (or JSON): its routes, which route plays each step
//! of a hand, and where each answer sits in the responses; and the transports that carry the requests (HTTP, a
//! WebSocket), with a patient wrapper that waits out an outage.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Map, Value};

use super::json_util::{contains, get_i64, pairs, parse, size, value_i64, value_int, value_str};
use super::model_fetch::{check_transport_paths, url_host};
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

/// Disclosure suffix for the raw (unrendered) `insecure` flag on a vnc transport. Kept in step with
/// the consumer `desktop::vnc_fields`, which treats a bool `true` or the trimmed string "true" as
/// insecure and renders `${env:...}` before the check. An env placeholder cannot be resolved here
/// (its variable may be set only at run time), so it is disclosed as conditionally insecure rather
/// than silently omitted — `kestreld check` must never report a cleartext link as secure.
fn vnc_insecure_disclosure(tr: &Value) -> &'static str {
    match tr.get("insecure") {
        Some(Value::Bool(true)) => " (insecure: no TLS)",
        Some(Value::String(s)) => {
            let s = s.trim();
            if s == "true" {
                " (insecure: no TLS)"
            } else if s.contains("${") {
                " (insecure: no TLS if its env var is set)"
            } else {
                ""
            }
        }
        _ => "",
    }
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
    // Desktop/VNC connectors declare routes by an `op` (state/find/click/type/act/capture/list) that
    // the desktop transport builder runs, not by an HTTP `path` or a WebSocket `message`. Accept an
    // `op` route ONLY on a desktop/vnc transport, and only for a known op, so an `op` field can never
    // bypass the HTTP/WS route checks on an ordinary connector.
    let transport_type = value_str(&r["transport"], "type", "")?;
    let desktop = transport_type == "desktop" || transport_type == "vnc";
    // `observe_only` pins a connector to reads — a hard safety gate — so fail CLOSED: reject anything
    // but a real boolean (a YAML `yes`/`True`/quoted string parses as non-bool here and must NOT be
    // silently ignored), and reject it on a transport that cannot enforce it (only the desktop/vnc
    // transport forces Observe; see DesktopTransport::build).
    if let Some(v) = r.get("observe_only").filter(|v| !v.is_null()) {
        if !v.is_boolean() {
            return Err(format!("{}: observe_only must be true or false", c.name));
        }
        if !desktop {
            return Err(format!(
                "{}: observe_only needs a desktop or vnc transport (nothing else enforces it)",
                c.name
            ));
        }
    }
    const DESKTOP_OPS: &[&str] = &["state", "find", "click", "type", "act", "capture", "list"];
    for (name, rt) in pairs(&r["routes"]) {
        if let Some(op) = rt.get("op").and_then(Value::as_str) {
            if !desktop {
                return Err(format!(
                    "{}: routes.{name}: an `op` route needs a desktop or vnc transport",
                    c.name
                ));
            }
            if !DESKTOP_OPS.contains(&op) {
                return Err(format!("{}: routes.{name}: unknown op `{op}`", c.name));
            }
            continue;
        }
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
    if desktop {
        // A desktop/vnc connector drives a screen/keyboard, not an HTTP endpoint. Disclose THAT as its
        // only host — base_url/websocket are meaningless here and are deliberately not listed, so a
        // stray one cannot mask the real control surface in `kestreld check` or a review. The vnc
        // entry also flags `insecure` (cleartext, no TLS) when set.
        let host = value_str(tr, "host", "")?;
        c.hosts
            .push(if transport_type == "vnc" && !host.is_empty() {
                format!(
                    "vnc://{host}:{}{}",
                    value_i64(tr, "port", 5900)?,
                    vnc_insecure_disclosure(tr)
                )
            } else {
                "desktop: this computer's screen, mouse and keyboard".to_string()
            });
        let model = tr.get("cards").and_then(|cards| cards.get("model"));
        // a path on another machine (UNC) would be an undisclosed host
        check_transport_paths(tr).map_err(|e| format!("{}: {e}", c.name))?;
        // a card model named by URL is downloaded from there: disclose that host too
        if let Some(url) = model
            .and_then(|model| model.get("url"))
            .and_then(Value::as_str)
        {
            c.hosts.push(
                url_host(url).unwrap_or_else(|| "a card model url that cannot be read".into()),
            );
        }
        // a NUMBER model named by URL is fetched the same way: disclose its host too
        if let Some(url) = tr
            .get("numbers")
            .and_then(|numbers| numbers.get("model"))
            .and_then(|model| model.get("url"))
            .and_then(Value::as_str)
        {
            c.hosts.push(
                url_host(url).unwrap_or_else(|| "a number model url that cannot be read".into()),
            );
        }
        // a `reader.source: vlm` connector POSTs the captured frame + token to a sidecar: refuse a
        // non-loopback endpoint at check/install time (not only at play), and disclose the host.
        if tr
            .get("reader")
            .and_then(|r| r.get("source"))
            .and_then(Value::as_str)
            == Some("vlm")
        {
            let endpoint = tr
                .get("reader")
                .and_then(|r| r.get("endpoint"))
                .and_then(Value::as_str)
                .unwrap_or("http://127.0.0.1:8807");
            if !super::desktop::vlm_endpoint_is_loopback(endpoint) {
                return Err(format!(
                    "{}: transport.reader.endpoint must be a loopback http URL \
                     (e.g. http://127.0.0.1:8807), got {endpoint:?}",
                    c.name
                ));
            }
            c.hosts
                .push(url_host(endpoint).unwrap_or_else(|| "the vlm sidecar endpoint".into()));
        }
        // a `control.source: vlm` connector POSTs the captured frame + token to the grounder
        // sidecar: same refusal + disclosure as the reader source above.
        if tr
            .get("control")
            .and_then(|c| c.get("source"))
            .and_then(Value::as_str)
            == Some("vlm")
        {
            let endpoint = tr
                .get("control")
                .and_then(|c| c.get("endpoint"))
                .and_then(Value::as_str)
                .unwrap_or("http://127.0.0.1:8807");
            if !super::desktop::vlm_endpoint_is_loopback(endpoint) {
                return Err(format!(
                    "{}: transport.control.endpoint must be a loopback http URL \
                     (e.g. http://127.0.0.1:8807), got {endpoint:?}",
                    c.name
                ));
            }
            c.hosts
                .push(url_host(endpoint).unwrap_or_else(|| "the vlm grounder endpoint".into()));
        }
    } else {
        let ws = value_str(tr, "websocket", "")?; // default worked out first, as the C++ argument is
        let base = value_str(tr, "base_url", &ws)?;
        if !base.is_empty() {
            c.hosts.push(base);
        }
    }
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

fn getrandom(b: &mut [u8]) -> Result<(), ring::error::Unspecified> {
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), b)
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

/// a route or transport template with ${name} filled from vars and ${env:KESTREL_*} from the environment (the desktop
/// vnc transport renders its host/port/password/insecure through this); "${num:name}" alone is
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

// ---- transports ----

/// a call that failed: Transport when the platform could not be reached (or kept answering 5xx) after the transport's
/// own retries, which the patient wrapper waits out; Other for anything else (a template, a refusal, bad JSON)
#[derive(Debug, Clone)]
pub enum CallError {
    Transport(String),
    Other(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Transport(s) | CallError::Other(s) => f.write_str(s),
        }
    }
}

impl From<String> for CallError {
    fn from(s: String) -> Self {
        CallError::Other(s)
    }
}

pub trait Transport: Send {
    /// request and response (HTTP)
    fn call(&mut self, route: &Value, vars: &Vars) -> Result<Value, CallError>;
    /// a stream of messages (WebSocket): the platform pushes, Kestrel sends a route's message template
    fn streaming(&self) -> bool {
        false
    }
    fn send(&mut self, _route: &Value, _vars: &Vars) -> Result<(), CallError> {
        Ok(())
    }
    /// the next message, None if none came in time
    fn next(&mut self, _timeout_ms: u64) -> Option<Value> {
        None
    }
}

/// httplib's encode_query_param: everything but letters, digits and -_.!~*'() as %XX
fn encode_query_param(v: &str) -> String {
    let mut out = String::new();
    for b in v.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out += &format!("%{b:02X}");
        }
    }
    out
}

/// httplib's encode_url, which the client applies to the whole path and query
fn encode_url(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b' ' => out += "%20",
            b'+' => out += "%2B",
            b'\r' => out += "%0D",
            b'\n' => out += "%0A",
            b'\'' => out += "%27",
            b',' => out += "%2C",
            b';' => out += "%3B",
            0 => break,
            c if c >= 0x80 => out += &format!("%{c:02X}"),
            c => out.push(c as char),
        }
    }
    out
}

/// a whitespace-free check, as std::string::find_first_not_of(" \t\r\n") == npos
fn blank(s: &str) -> bool {
    s.bytes().all(|b| b" \t\r\n".contains(&b))
}

pub struct HttpTransport {
    origin: String,
    prefix: String,
    tries: i32,
    backoff: f64,
    gap: std::time::Duration,
    headers: Value,
    content_type: String,
    next: Option<std::time::Instant>,
    agent: ureq::Agent,
}

impl HttpTransport {
    pub fn new(tr: &Value) -> Result<HttpTransport, String> {
        use super::json_util::{at, get_str, value_f64};
        let base = get_str(at(tr, "base_url")?)?;
        let Some(p) = base.find("://") else {
            return Err(format!("transport.base_url needs a scheme: {base}"));
        };
        let q = base[p + 3..].find('/').map(|i| i + p + 3);
        let origin = q.map_or(base.clone(), |q| base[..q].to_string());
        let mut prefix = q.map_or("/".to_string(), |q| base[q..].to_string());
        if !prefix.ends_with('/') {
            prefix.push('/');
        }
        let retry = tr.get("retry");
        let tries = match retry {
            Some(r) => value_int(r, "tries", 6)?,
            None => 6,
        };
        let backoff = match retry {
            Some(r) => value_f64(r, "backoff_s", 2.0)?,
            None => 2.0,
        };
        let rate = value_f64(tr, "rate_limit_per_s", 2.0)?;
        let gap = std::time::Duration::from_millis(if rate > 0.0 {
            (1000.0 / rate) as i32 as u64
        } else {
            0
        });
        // ureq runs rustls with no built-in provider (see Cargo.toml), so install the ring crypto
        // provider as this process's default once before the first TLS request. Idempotent: it
        // returns Err if a default is already set, which we ignore. ring (deprecated alias, allowed
        // as in gossip's net.rs): aws-lc-rs's post-quantum support needs cmake + nasm on Windows,
        // which is exactly the C build this change drops.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            // no redirects: the connector's headers (an API key) would go wherever the platform pointed; a 3xx comes
            // back like any other answer that is not a 2xx
            .max_redirects(0)
            .timeout_connect(Some(std::time::Duration::from_secs(10)))
            .timeout_recv_response(Some(std::time::Duration::from_secs(30)))
            .timeout_recv_body(Some(std::time::Duration::from_secs(30)))
            .build()
            .new_agent();
        Ok(HttpTransport {
            origin,
            prefix,
            tries,
            backoff,
            gap,
            headers: tr.get("headers").cloned().unwrap_or(Value::Null),
            content_type: value_str(tr, "content_type", "application/json")?,
            next: None,
            agent,
        })
    }

    fn once(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: &str,
        ctype: &str,
    ) -> Result<(u16, String), String> {
        let full = format!("{}{}", self.origin, encode_url(url));
        macro_rules! with_headers {
            ($b:expr) => {{
                let mut b = $b;
                for (k, v) in headers {
                    b = b.header(k.as_str(), v.as_str());
                }
                b
            }};
        }
        let res = match method {
            "GET" => with_headers!(self.agent.get(&full)).call(),
            m => {
                let b = match m {
                    "DELETE" => with_headers!(self.agent.delete(&full)).force_send_body(),
                    "PUT" => with_headers!(self.agent.put(&full)),
                    "PATCH" => with_headers!(self.agent.patch(&full)),
                    _ => with_headers!(self.agent.post(&full)),
                };
                b.header("Content-Type", ctype).send(body)
            }
        };
        match res {
            Ok(mut r) => {
                let status = r.status().as_u16();
                let text = r
                    .body_mut()
                    .with_config()
                    .limit(64 << 20)
                    .read_to_string()
                    .unwrap_or_default();
                Ok((status, text))
            }
            Err(e) => Err(match e {
                ureq::Error::Timeout(_) => "Read timeout".to_string(),
                ureq::Error::ConnectionFailed | ureq::Error::HostNotFound => {
                    "Could not establish connection".into()
                }
                e => e.to_string(),
            }),
        }
    }
}

impl Transport for HttpTransport {
    fn call(&mut self, route_in: &Value, vars: &Vars) -> Result<Value, CallError> {
        use super::json_util::{at, get_str};
        let mut route = route_in.clone();
        if let Some(req) = route_in.get("request") {
            for (k, v) in pairs(req) {
                route[k.as_str()] = v.clone();
            }
        }
        let mut path = get_str(&render(at(&route, "path")?, vars)?)?;
        if !path.starts_with('/') {
            path = format!("{}{}", self.prefix, path);
        }
        let method = value_str(&route, "method", "POST")?;
        let body = match route.get("body") {
            Some(b) => render(b, vars)?.to_string(),
            None => String::new(),
        };
        let mut headers: Vec<(String, String)> = vec![];
        let mut add = |src: &Value| -> Result<(), String> {
            if !src.is_object() {
                return Ok(());
            }
            for (k, v) in pairs(&render(src, vars)?) {
                headers.push((k, get_str(v)?));
            }
            Ok(())
        };
        add(&self.headers.clone())?;
        if let Some(h) = route.get("headers") {
            add(h)?;
        }
        let mut query: Vec<(String, String)> = vec![];
        if let Some(q) = route.get("query") {
            for (k, v) in pairs(&render(q, vars)?) {
                query.push((k, v.as_str().map_or_else(|| v.to_string(), String::from)));
            }
        }
        let ctype = value_str(&route, "content_type", &self.content_type)?;
        let url = if query.is_empty() {
            path.clone()
        } else {
            // httplib's append_query_params: '&' when the path already has a query, keys as given, values encoded
            let delim = match path.find('?') {
                Some(i) if i > 0 => '&',
                _ => '?',
            };
            let q: Vec<String> = query
                .iter()
                .map(|(k, v)| format!("{k}={}", encode_query_param(v)))
                .collect();
            format!("{path}{delim}{}", q.join("&"))
        };
        let mut err = String::new();
        let mut wait = self.backoff;
        for _ in 0..self.tries {
            if let Some(t) = self.next {
                let now = std::time::Instant::now();
                if now < t {
                    std::thread::sleep(t - now);
                }
            }
            self.next = Some(std::time::Instant::now() + self.gap);
            match self.once(&method, &url, &headers, &body, &ctype) {
                Ok((status, _)) if (300..400).contains(&status) => {
                    // not followed (above); a redirect's empty body must not read as "nothing yet"
                    return Err(CallError::Transport(format!(
                        "HTTP {status}: the platform redirected {method} {path}, and redirects are not followed" // no query: it may hold a key
                    )));
                }
                Ok((status, text)) if status < 500 => {
                    if blank(&text) {
                        return Ok(json!({})); // 204: nothing yet
                    }
                    match serde_json::from_str::<Value>(&text) {
                        Ok(v) => return Ok(v),
                        Err(_) => {
                            let cut = &text.as_bytes()[..text.len().min(200)];
                            err = format!(
                                "not JSON (HTTP {status}): {}",
                                String::from_utf8_lossy(cut)
                            );
                        }
                    }
                }
                Ok((status, _)) => err = format!("HTTP {status}"),
                Err(e) => err = e,
            }
            std::thread::sleep(std::time::Duration::from_secs_f64(wait.max(0.0)));
            wait *= 2.0;
        }
        Err(CallError::Transport(format!(
            "{}{} failed: {err}",
            self.origin, path
        )))
    }
}

type Queue = std::sync::Arc<(
    std::sync::Mutex<std::collections::VecDeque<Value>>,
    std::sync::Condvar,
)>;

/// a WebSocket: messages in a queue as they arrive; reconnects on its own, no faster than reconnect_s
pub struct WsTransport {
    queue: Queue,
    out: std::sync::mpsc::Sender<String>,
    /// a byte here wakes the worker from poll(): a queued message goes out at once
    wake: WakeTx,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
    gap: std::time::Duration,
    next: Option<std::time::Instant>,
}

fn push(q: &Queue, ev: Value) {
    let (m, cv) = &**q;
    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
    g.push_back(ev);
    if g.len() > 10000 {
        g.pop_front();
    }
    cv.notify_one();
}

impl WsTransport {
    pub fn new(tr: &Value) -> Result<WsTransport, String> {
        use super::json_util::{at, get_str, value_f64};
        let url = get_str(at(tr, "websocket")?)?;
        let headers = tr.get("headers").cloned().unwrap_or(Value::Null);
        let rate = value_f64(tr, "rate_limit_per_s", 10.0)?;
        let gap = std::time::Duration::from_millis(if rate > 0.0 {
            (1000.0 / rate) as i32 as u64
        } else {
            0
        });
        let mut extra: Vec<(String, String)> = vec![];
        for (k, v) in pairs(&render(&headers, &Vars::new())?) {
            extra.push((k, get_str(v)?));
        }
        let back = (value_f64(tr, "reconnect_s", 6.0)? * 1000.0) as i32 as u64;
        let max_back = back.max(60000);
        let queue: Queue = Default::default();
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (q, st) = (queue.clone(), stop.clone());
        let (wake, wake_rx) = wake_pair().map_err(|e| format!("no wake-up channel: {e}"))?;
        let worker = std::thread::spawn(move || {
            ws_loop(&url, &extra, back, max_back, &q, &rx, &wake_rx, &st)
        });
        Ok(WsTransport {
            queue,
            out: tx,
            wake,
            stop,
            worker: Some(worker),
            gap,
            next: None,
        })
    }
}

#[cfg(unix)]
type WakeTx = std::os::unix::net::UnixStream;
#[cfg(not(unix))]
type WakeTx = std::net::TcpStream;

/// the wake-up channel's two ends, non-blocking (a socket pair; loopback TCP where there are no Unix sockets)
fn wake_pair() -> std::io::Result<(WakeTx, WakeTx)> {
    #[cfg(unix)]
    let (a, b) = std::os::unix::net::UnixStream::pair()?;
    #[cfg(not(unix))]
    let (a, b) = {
        let l = std::net::TcpListener::bind("127.0.0.1:0")?;
        let a = std::net::TcpStream::connect(l.local_addr()?)?;
        loop {
            let (b, peer) = l.accept()?;
            if peer == a.local_addr()? {
                break (a, b);
            }
        }
    };
    a.set_nonblocking(true)?;
    b.set_nonblocking(true)?;
    Ok((a, b))
}

/// waits until the socket can be read (or written, when want_write), the wake-up channel has a byte, or timeout
#[cfg(unix)]
fn wait_ready(sock: i32, wake: &WakeTx, want_write: bool, timeout: std::time::Duration) {
    use std::os::fd::AsRawFd;
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    extern "C" {
        fn poll(fds: *mut PollFd, n: std::os::raw::c_ulong, timeout_ms: i32) -> i32;
    }
    const POLLIN: i16 = 1;
    const POLLOUT: i16 = 4;
    let mut fds = [
        PollFd {
            fd: sock,
            events: POLLIN | if want_write { POLLOUT } else { 0 },
            revents: 0,
        },
        PollFd {
            fd: wake.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        },
    ];
    // SAFETY: two valid pollfd records, alive for the call; poll only writes their revents
    unsafe {
        poll(
            fds.as_mut_ptr(),
            2,
            timeout.as_millis().min(i32::MAX as u128) as i32,
        );
    }
}

/// without poll(): a short sleep, the reads being non-blocking
#[cfg(not(unix))]
fn wait_ready(_: i32, _: &WakeTx, _: bool, timeout: std::time::Duration) {
    std::thread::sleep(timeout.min(std::time::Duration::from_millis(1)));
}

fn is_would_block(e: &tungstenite::Error) -> bool {
    matches!(e, tungstenite::Error::Io(e) if e.kind() == std::io::ErrorKind::WouldBlock)
}

/// the socket's life: connect, read and write until it closes, wait, connect again; until stop. Between messages the
/// worker sleeps in poll() on the socket and the wake-up channel, so a move goes out as soon as it is queued
#[allow(clippy::too_many_arguments)]
fn ws_loop(
    url: &str,
    extra: &[(String, String)],
    back: u64,
    max_back: u64,
    q: &Queue,
    rx: &std::sync::mpsc::Receiver<String>,
    wake: &WakeTx,
    stop: &std::sync::atomic::AtomicBool,
) {
    use std::io::Read;
    use std::sync::atomic::Ordering::Relaxed;
    use std::time::{Duration, Instant};
    use tungstenite::client::IntoClientRequest;
    use tungstenite::stream::MaybeTlsStream;
    use tungstenite::Message;
    let drain_wake = || {
        let mut b = [0u8; 64];
        while (&*wake).read(&mut b).is_ok_and(|n| n > 0) {}
    };
    let mut wait = back;
    while !stop.load(Relaxed) {
        let req = url
            .into_client_request()
            .map_err(|e| e.to_string())
            .and_then(|mut r| {
                for (k, v) in extra {
                    let name = tungstenite::http::HeaderName::from_bytes(k.as_bytes())
                        .map_err(|e| e.to_string())?;
                    let value =
                        tungstenite::http::HeaderValue::from_str(v).map_err(|e| e.to_string())?;
                    r.headers_mut().insert(name, value);
                }
                Ok(r)
            });
        let conn = req.and_then(|r| tungstenite::connect(r).map_err(|e| e.to_string()));
        match conn {
            Err(e) => push(q, json!({"$transport": "error", "reason": e})),
            Ok((mut ws, _)) => {
                wait = back;
                let tcp = match ws.get_mut() {
                    MaybeTlsStream::Plain(s) => Some(&*s),
                    MaybeTlsStream::Rustls(s) => Some(s.get_ref()),
                    _ => None,
                };
                #[cfg(unix)]
                let fd = tcp.map_or(-1, std::os::fd::AsRawFd::as_raw_fd);
                #[cfg(not(unix))]
                let fd = -1;
                if let Some(t) = tcp {
                    let _ = t.set_nodelay(true); // a move is one small frame: send it now, not after the next ack
                    let _ = t.set_nonblocking(true);
                }
                while rx.try_recv().is_ok() {} // what was sent while closed is lost, as with IXWebSocket
                drain_wake();
                push(q, json!({"$transport": "open"}));
                let mut last_ping = Instant::now();
                let mut unflushed = false;
                let closed = |q: &Queue, code: u16, reason: String| {
                    push(
                        q,
                        json!({"$transport": "closed", "code": code, "reason": reason}),
                    );
                };
                'conn: loop {
                    if stop.load(Relaxed) {
                        let _ = ws.close(None);
                        let _ = ws.flush();
                        return;
                    }
                    drain_wake();
                    while let Ok(m) = rx.try_recv() {
                        match ws.send(Message::text(m)) {
                            Ok(()) => {}
                            Err(e) if is_would_block(&e) => unflushed = true, // queued in tungstenite
                            Err(e) => {
                                closed(q, 1006, e.to_string());
                                break 'conn;
                            }
                        }
                    }
                    if last_ping.elapsed() >= Duration::from_secs(30) {
                        match ws.send(Message::Ping(Default::default())) {
                            Err(e) if is_would_block(&e) => unflushed = true,
                            _ => {}
                        }
                        last_ping = Instant::now();
                    }
                    if unflushed {
                        match ws.flush() {
                            Ok(()) => unflushed = false,
                            Err(e) if is_would_block(&e) => {}
                            Err(e) => {
                                closed(q, 1006, e.to_string());
                                break 'conn;
                            }
                        }
                    }
                    // everything readable now, including frames already buffered (by tungstenite or rustls)
                    loop {
                        match ws.read() {
                            Ok(Message::Text(t)) => {
                                if let Ok(v) = serde_json::from_str::<Value>(t.as_str()) {
                                    push(q, v);
                                }
                            }
                            Ok(Message::Binary(b)) => {
                                if let Ok(v) = serde_json::from_slice::<Value>(&b) {
                                    push(q, v);
                                }
                            }
                            Ok(Message::Close(f)) => {
                                let (code, reason) = f.map_or((1005u16, String::new()), |f| {
                                    (f.code.into(), f.reason.to_string())
                                });
                                closed(q, code, reason);
                                break 'conn;
                            }
                            Ok(_) => {}
                            Err(e) if is_would_block(&e) => break,
                            Err(e) => {
                                closed(q, 1006, e.to_string());
                                break 'conn;
                            }
                        }
                    }
                    let to_ping = Duration::from_secs(30).saturating_sub(last_ping.elapsed());
                    wait_ready(fd, wake, unflushed, to_ping.min(Duration::from_millis(500)));
                }
            }
        }
        let until = Instant::now() + Duration::from_millis(wait);
        while Instant::now() < until && !stop.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
        }
        wait = (wait * 2).min(max_back);
    }
}

impl Drop for WsTransport {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = std::io::Write::write(&mut self.wake, &[1]);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

impl Transport for WsTransport {
    fn streaming(&self) -> bool {
        true
    }
    fn call(&mut self, route: &Value, vars: &Vars) -> Result<Value, CallError> {
        self.send(route, vars)?;
        Ok(json!({}))
    }
    fn send(&mut self, route: &Value, vars: &Vars) -> Result<(), CallError> {
        let Some(m) = route.get("message").filter(|_| route.is_object()) else {
            return Err(CallError::Other("a WebSocket route needs a message".into()));
        };
        if let Some(t) = self.next {
            let now = std::time::Instant::now();
            if now < t {
                std::thread::sleep(t - now);
            }
        }
        self.next = Some(std::time::Instant::now() + self.gap);
        let _ = self.out.send(render(m, vars)?.to_string());
        let _ = std::io::Write::write(&mut self.wake, &[1]); // full (already woken) is fine
        Ok(())
    }
    fn next(&mut self, timeout_ms: u64) -> Option<Value> {
        let (m, cv) = &*self.queue;
        let g = m.lock().unwrap_or_else(|e| e.into_inner());
        let (mut g, _) = cv
            .wait_timeout_while(g, std::time::Duration::from_millis(timeout_ms), |q| {
                q.is_empty()
            })
            .unwrap_or_else(|e| e.into_inner());
        g.pop_front()
    }
}

pub type OnChange = Box<dyn FnMut(&Value) + Send>;

/// Waits out an outage instead of ending the session: a request that fails with CallError::Transport is sent again
/// after a pause that doubles from first_s to max_s, until it gets an answer, stop is set, or the platform has been
/// unreachable for limit_s in a row (then the error is returned). on_change hears {"state": "down"|"up", "reason",
/// "down_s"}. Polls are safe to repeat, and a repeated move is refused as not our turn.
pub struct PatientTransport {
    inner: Box<dyn Transport>,
    stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    limit_s: f64,
    on_change: Option<OnChange>,
    first_s: f64,
    max_s: f64,
}

pub fn patient(
    inner: Box<dyn Transport>,
    stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    limit_s: f64,
    on_change: Option<OnChange>,
    first_s: f64,
    max_s: f64,
) -> Box<dyn Transport> {
    Box::new(PatientTransport {
        inner,
        stop,
        limit_s,
        on_change,
        first_s,
        max_s,
    })
}

impl PatientTransport {
    fn stopped(&self) -> bool {
        self.stop
            .as_ref()
            .is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed))
    }
}

impl Transport for PatientTransport {
    fn call(&mut self, route: &Value, vars: &Vars) -> Result<Value, CallError> {
        let mut down_since: Option<std::time::Instant> = None;
        let mut wait = self.first_s;
        loop {
            match self.inner.call(route, vars) {
                Ok(r) => {
                    if let (Some(t), Some(f)) = (down_since, self.on_change.as_mut()) {
                        f(&json!({"state": "up", "down_s": t.elapsed().as_secs_f64()}));
                    }
                    return Ok(r);
                }
                Err(CallError::Transport(why)) => {
                    let now = std::time::Instant::now();
                    if down_since.is_none() {
                        down_since = Some(now);
                        if let Some(f) = self.on_change.as_mut() {
                            f(&json!({"state": "down", "reason": why}));
                        }
                    }
                    let down = (now - down_since.unwrap_or(now)).as_secs_f64();
                    if down >= self.limit_s || self.stopped() {
                        return Err(CallError::Transport(why));
                    }
                    let mut t = 0.0;
                    while t < wait && !self.stopped() {
                        std::thread::sleep(std::time::Duration::from_secs(1));
                        t += 1.0;
                    }
                    if self.stopped() {
                        return Err(CallError::Transport(why));
                    }
                    wait = (wait * 2.0).min(self.max_s);
                }
                Err(e) => return Err(e),
            }
        }
    }
    fn streaming(&self) -> bool {
        self.inner.streaming()
    }
    fn send(&mut self, r: &Value, v: &Vars) -> Result<(), CallError> {
        self.inner.send(r, v)
    }
    fn next(&mut self, timeout_ms: u64) -> Option<Value> {
        self.inner.next(timeout_ms)
    }
}

pub fn make_transport(spec: &ConnectorSpec, observe: bool) -> Result<Box<dyn Transport>, String> {
    let tr = super::json_util::at(&spec.raw, "transport")?;
    let ty = value_str(tr, "type", "")?;
    // `desktop` = in-guest rustautogui; `vnc` = out-of-guest RFB — both build the desktop
    // transport (same reader/geometry), differing only in the capture/input backend.
    if ty == "desktop" || ty == "vnc" {
        return super::desktop::DesktopTransport::new(spec, observe)
            .map(|t| Box::new(t) as Box<dyn Transport>);
    }
    if contains(tr, "base_url") {
        return Ok(Box::new(HttpTransport::new(tr)?));
    }
    if contains(tr, "websocket") {
        return Ok(Box::new(WsTransport::new(tr)?));
    }
    if contains(tr, "tcp") || contains(tr, "mcp") {
        return Err(format!(
            "{}: tcp and mcp transports are not built yet",
            spec.name
        ));
    }
    Err(format!(
        "{}: transport needs base_url (http/https)",
        spec.name
    ))
}

/// Build a transport in an explicit run mode. Phase 1a's selection dry-run uses this with
/// `RunMode::DryRun` on a desktop connector; non-desktop transports have no run mode yet.
pub fn make_transport_mode(
    spec: &ConnectorSpec,
    mode: super::desktop::RunMode,
) -> Result<Box<dyn Transport>, String> {
    let tr = super::json_util::at(&spec.raw, "transport")?;
    let ty = value_str(tr, "type", "")?;
    if ty == "desktop" || ty == "vnc" {
        return super::desktop::DesktopTransport::new_with_mode(spec, mode)
            .map(|t| Box::new(t) as Box<dyn Transport>);
    }
    Err(format!(
        "{}: run-mode transports are only built for the desktop connector in Phase 1a",
        spec.name
    ))
}

#[cfg(test)]
mod redirect_tests {
    use super::*;
    use std::io::{Read, Write};

    /// a platform that redirects every request elsewhere: the call fails, and the connector's headers never reach the
    /// redirect's target (a second listener that must see no connection)
    #[test]
    fn redirects_are_not_followed() {
        let elsewhere = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        elsewhere.set_nonblocking(true).unwrap();
        let target = format!("http://{}/stolen", elsewhere.local_addr().unwrap());
        let platform = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/api/", platform.local_addr().unwrap());
        std::thread::spawn(move || {
            for c in platform.incoming().take(1) {
                let mut c = c.unwrap();
                let mut buf = [0u8; 4096];
                let _ = c.read(&mut buf);
                let r = format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let _ = c.write_all(r.as_bytes());
            }
        });
        let tr = serde_json::json!({"base_url": base, "headers": {"X-Api-Key": "secret"}, "retry": {"tries": 1}});
        let mut t = HttpTransport::new(&tr).unwrap();
        let route = serde_json::json!({"method": "GET", "path": "state"});
        match t.call(&route, &Vars::new()) {
            Err(CallError::Transport(e)) => assert!(e.contains("HTTP 302"), "{e}"),
            other => panic!(
                "a redirect must fail the call, got {:?}",
                other.map_err(|_| ())
            ),
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            elsewhere.accept().is_err(),
            "the redirect's target was contacted"
        );
    }
}

#[cfg(test)]
mod desktop_route_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// write `yaml` to a unique temp file, load it, clean up, and return the result
    fn load_yaml(yaml: &str) -> Result<ConnectorSpec, String> {
        static N: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "kestrel_route_test_{}_{}.yaml",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, yaml).unwrap();
        let r = load_connector(path.to_str().unwrap());
        let _ = std::fs::remove_file(&path);
        r
    }

    const DESKTOP_YAML: &str = r#"
name: test-desktop-op
codec: structured
game: {variant: nlhe, players: 3}
transport:
  type: desktop
routes:
  state: { op: state }
  act: { op: act, move: "${action}", size: "${num:amount}" }
flow:
  start: state
  state: state
  act: act
fields:
  me: { value: "1" }
"#;

    /// A desktop connector declares its routes with an `op` field (not an HTTP `path` or a
    /// WebSocket `message`); the desktop transport builder is what validates those ops, so
    /// `load_connector` must accept such a connector rather than reject it for "no path".
    #[test]
    fn desktop_op_routes_load() {
        let r = load_yaml(DESKTOP_YAML);
        assert!(
            r.is_ok(),
            "a desktop op-route connector should load, got {:?}",
            r.err()
        );
    }

    /// Regression guard on the SHIPPED data file: connectors/acr-desktop/spin3max.yaml is the
    /// desktop (in-guest / local-capture) PLAY connector. It must load as a playable structured
    /// connector, not regress to the codec-less read-only scaffold that `kestreld check`/`play`
    /// reject with "no codec". Also pins the money-safety invariants the file must keep: the
    /// in-guest desktop transport and the fail-closed `observe_only`.
    #[test]
    fn shipped_desktop_spin3max_loads() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../connectors/acr-desktop/spin3max.yaml"
        );
        let c = load_connector(path).expect(
            "shipped connectors/acr-desktop/spin3max.yaml must load as a playable connector",
        );
        assert_eq!(
            c.codec, "structured",
            "desktop spin3max must declare a structured codec, not the read-only scaffold"
        );
        assert_eq!(c.name, "acr-spin3max");
        assert_eq!(c.variant, "nlhe");
        assert_eq!(c.players, 3);
        assert_eq!(
            c.raw["transport"]["type"].as_str(),
            Some("desktop"),
            "must use the in-guest desktop transport"
        );
        assert_eq!(
            c.raw.get("observe_only").and_then(|v| v.as_bool()),
            Some(true),
            "must stay observe_only (fail-closed reads)"
        );
    }

    /// An `op` route must NOT be a back door around the HTTP/WS route checks on an ordinary
    /// connector: it is rejected unless the transport is desktop/vnc.
    #[test]
    fn op_route_rejected_on_http_transport() {
        let yaml = r#"
name: test-http-op
codec: structured
game: {variant: nlhe, players: 3}
transport:
  base_url: http://127.0.0.1:9/
routes:
  state: { op: state }
  act: { op: act }
flow:
  start: state
  act: act
fields:
  me: { value: "1" }
"#;
        assert!(
            load_yaml(yaml).is_err(),
            "an op route on an HTTP transport must be rejected"
        );
    }

    /// Only the known desktop ops are accepted; an unknown op is rejected at load time.
    #[test]
    fn unknown_op_is_rejected() {
        let yaml = DESKTOP_YAML.replace("op: state", "op: wipe_disk");
        assert!(
            load_yaml(&yaml).is_err(),
            "an unknown op must be rejected at load time"
        );
    }

    /// `observe_only` is a safety gate: load fails CLOSED on a non-boolean value (a quoted string or
    /// a number) rather than silently treating it as "not pinned".
    #[test]
    fn observe_only_must_be_boolean() {
        for bad in ["\"true\"", "maybe", "1"] {
            let yaml =
                DESKTOP_YAML.replace("players: 3}", &format!("players: 3}}\nobserve_only: {bad}"));
            assert!(
                load_yaml(&yaml).is_err(),
                "observe_only: {bad} (non-boolean) must be rejected"
            );
        }
    }

    /// A real boolean `observe_only` loads on a desktop transport.
    #[test]
    fn observe_only_true_loads_on_desktop() {
        let yaml = DESKTOP_YAML.replace("players: 3}", "players: 3}\nobserve_only: true");
        assert!(
            load_yaml(&yaml).is_ok(),
            "observe_only: true should load on desktop"
        );
    }

    /// The `kestreld check` control-surface disclosure must flag a cleartext VNC link for EVERY
    /// `insecure` form the consumer (`desktop::vnc_fields`) honours — a bool `true`, the string
    /// "true" (how an env-rendered value arrives), and an unresolved `${env:...}` placeholder that
    /// may resolve to true at run time — so a reviewer is never told a connector is secure when it
    /// will actually connect without TLS.
    #[test]
    fn vnc_insecure_is_disclosed_for_every_consumer_form() {
        let vnc_yaml = |ins: &str| {
            format!(
                r#"
name: test-vnc
codec: structured
game: {{variant: nlhe, players: 3}}
transport:
  type: vnc
  host: 203.0.113.9
  port: 5900
  insecure: {ins}
routes:
  state: {{ op: state }}
  act: {{ op: act }}
flow:
  start: state
  act: act
fields:
  me: {{ value: "1" }}
"#
            )
        };
        let disclosure = |ins: &str| load_yaml(&vnc_yaml(ins)).unwrap().hosts.join(" ");
        // disclosed as insecure (the consumer would connect over cleartext):
        assert!(disclosure("true").contains("insecure"), "bool true");
        assert!(
            disclosure(r#""true""#).contains("insecure"),
            "string \"true\""
        );
        assert!(
            disclosure(r#""${env:KESTREL_VNC_INSECURE}""#).contains("insecure"),
            "env placeholder"
        );
        // secure default — NOT flagged:
        assert!(!disclosure("false").contains("insecure"), "bool false");
        assert!(
            !disclosure(r#""false""#).contains("insecure"),
            "string false"
        );
    }

    /// A card model named by URL is downloaded from there, so `kestreld check` names that host:
    /// without the URL's credentials, path or query. A local model file adds nothing.
    #[test]
    fn a_card_model_url_is_disclosed_as_a_host() {
        let hosts = |model: &str| {
            let cards = format!("type: desktop\n  cards: {{engine: neural, model: {model}}}");
            let yaml = DESKTOP_YAML.replace("type: desktop", &cards);
            assert_ne!(yaml, DESKTOP_YAML);
            load_yaml(&yaml).unwrap().hosts
        };
        let local = hosts(r#""cards.onnx""#);
        assert_eq!(local.len(), 1, "{local:?}");
        let remote = hosts(
            r#"{url: "https://user:s3cret@models.example:8443/m.onnx?sig=s3cret", sha256: "00"}"#,
        );
        assert_eq!(remote[0], local[0]);
        assert_eq!(remote[1..], ["models.example:8443".to_string()]);
    }

    /// A NUMBER model named by URL is downloaded from there too, so `kestreld check` must name that
    /// host (credentials, path and query stripped) — just as it does for a card model.
    #[test]
    fn a_number_model_url_is_disclosed_as_a_host() {
        let hosts = |model: &str| {
            let numbers = format!("type: desktop\n  numbers: {{model: {model}}}");
            let yaml = DESKTOP_YAML.replace("type: desktop", &numbers);
            assert_ne!(yaml, DESKTOP_YAML);
            load_yaml(&yaml).unwrap().hosts
        };
        let local = hosts(r#""numbers.onnx""#);
        assert_eq!(local.len(), 1, "{local:?}");
        let remote = hosts(
            r#"{url: "https://user:s3cret@weights.example:9443/n.onnx?sig=s3cret", sha256: "00"}"#,
        );
        assert_eq!(remote[0], local[0]);
        assert_eq!(remote[1..], ["weights.example:9443".to_string()]);
    }

    /// `observe_only` is rejected on a transport that cannot enforce it (HTTP), so it can never give
    /// a false sense of safety on a connector that would still act.
    #[test]
    fn observe_only_rejected_on_non_desktop() {
        let yaml = r#"
name: test-http-observe
codec: structured
game: {variant: nlhe, players: 3}
observe_only: true
transport:
  base_url: http://127.0.0.1:9/
routes:
  state: { path: /state, method: GET }
  act: { path: /act }
flow:
  start: state
  act: act
fields:
  me: { value: "1" }
"#;
        assert!(
            load_yaml(yaml).is_err(),
            "observe_only on an HTTP transport must be rejected"
        );
    }
}
