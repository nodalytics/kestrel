//! The same methods over JSON-RPC 2.0 on three more interfaces (`gateway.cpp`), each a front door to the REST API (so
//! the same checks apply): WebSocket (with pushed events), plain TCP (one request per line) and MCP over stdio.

use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tungstenite::handshake::server::{Request as WsRequest, Response as WsResponse};
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::CloseFrame;
use tungstenite::Message;

use super::http;
use super::json_util::{contains, dump_indent1, get_str, value_str};

fn obj_schema(props: Value, required: Value) -> Value {
    json!({"type": "object", "properties": props, "required": required})
}

struct Method {
    name: &'static str,
    about: &'static str,
    /// GET POST DELETE, or "" for local
    http: &'static str,
    /// {id} is filled from params.id
    path: &'static str,
    schema: Value,
}

fn methods() -> Vec<Method> {
    let none = || obj_schema(json!({}), json!([]));
    let id = || obj_schema(json!({"id": {"type": "integer"}}), json!(["id"]));
    vec![
        Method { name: "health", about: "Kestrel's version and how many tables are playing", http: "GET", path: "/v1/health", schema: none() },
        Method { name: "list_connectors", about: "the platforms Kestrel can play (connector files), what each talks to", http: "GET", path: "/v1/connectors", schema: none() },
        Method { name: "list_engines", about: "the models and solvers a table can play with", http: "GET", path: "/v1/engines", schema: none() },
        Method {
            name: "start_session",
            about: "start a table on a platform: connector, hands, model, solver",
            http: "POST",
            path: "/v1/sessions",
            schema: obj_schema(
                json!({"connector": {"type": "string"}, "hands": {"type": "integer"}, "model": {"type": "string"},
                       "solver": {"type": "string"}}),
                json!(["connector"]),
            ),
        },
        Method { name: "list_sessions", about: "every table: kind, status, hands, results", http: "GET", path: "/v1/sessions", schema: none() },
        Method { name: "session_status", about: "one table: its live state and last hands", http: "GET", path: "/v1/sessions/{id}", schema: id() },
        Method { name: "stop_session", about: "stop a table after the hand in play", http: "DELETE", path: "/v1/sessions/{id}", schema: id() },
        Method {
            name: "start_practice",
            about: "a practice tournament with a 9-max model: watch it, or play (human: true); or models against each other: \
                    seats (the table in order, a model's name or \"you\" a seat) or models (cycled over players), rotate (one \
                    seat on each tournament, default true)",
            http: "POST",
            path: "/v1/practice",
            schema: obj_schema(
                json!({"model": {"type": "string"}, "players": {"type": "integer"},
                       "seats": {"type": "array", "items": {"type": "string"}},
                       "models": {"type": "array", "items": {"type": "string"}},
                       "rotate": {"type": "boolean"}, "player": {"type": "string"}, "avg_bb": {"type": "number"},
                       "hands": {"type": "integer"}, "pace_ms": {"type": "integer"}, "human": {"type": "boolean"}}),
                json!([]),
            ),
        },
        Method {
            name: "practice_act",
            about: "your move at a practice table: one of the slots it offered",
            http: "POST",
            path: "/v1/practice/{id}/act",
            schema: obj_schema(json!({"id": {"type": "integer"}, "slot": {"type": "integer"}}), json!(["id", "slot"])),
        },
        Method {
            name: "decide",
            about: "Kestrel's advice for a spot: game headsup (ACPC action string) or ninemax (table state)",
            http: "POST",
            path: "/v1/decide",
            schema: obj_schema(json!({"game": {"type": "string"}}), json!(["game"])),
        },
        Method {
            name: "icm_equity",
            about: "ICM prize equity for stacks and payouts (place 1 first); model mh (Malmuth-Harville, default) or mw (Malmuth-Weitzman)",
            http: "",
            path: "",
            schema: obj_schema(
                json!({"stacks": {"type": "array", "items": {"type": "number"}},
                       "payouts": {"type": "array", "items": {"type": "number"}},
                       "model": {"type": "string", "enum": ["mh", "mw"]}}),
                json!(["stacks", "payouts"]),
            ),
        },
    ]
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn rpc_error(id: &Value, code: i32, msg: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}})
}

/// the methods, with a one-line description and a JSON schema for their parameters (MCP's tools/list)
pub fn rpc_methods() -> Value {
    Value::Array(
        methods()
            .into_iter()
            .map(|m| json!({"name": m.name, "description": m.about, "inputSchema": m.schema}))
            .collect(),
    )
}

fn dispatch(api_port: u16, req: &Value) -> Result<Value, String> {
    let id = if contains(req, "id") {
        req["id"].clone()
    } else {
        Value::Null
    };
    let notify = !contains(req, "id");
    if !req.is_object() || !req.get("method").is_some_and(Value::is_string) {
        return Ok(rpc_error(&id, -32600, "invalid request"));
    }
    let name = get_str(&req["method"])?;
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
    if !params.is_object() {
        return Ok(rpc_error(&id, -32602, "params must be an object"));
    }
    let ms = methods();
    let Some(m) = ms.iter().find(|x| x.name == name) else {
        return Ok(if notify {
            Value::Null
        } else {
            rpc_error(&id, -32601, &format!("no method {name}"))
        });
    };
    let result;
    if name == "icm_equity" {
        match super::server::icm_equity(&params) {
            Ok(Ok(j)) => result = j,
            Ok(Err(e)) | Err(e) => return Ok(rpc_error(&id, -32602, &e)),
        }
    } else {
        let mut path = m.path.to_string();
        if let Some(k) = path.find("{id}") {
            let Some(n) = params
                .get("id")
                .and_then(|v| v.as_i64().or_else(|| v.as_u64().map(|u| u as i64)))
            else {
                return Ok(rpc_error(&id, -32602, "needs an integer id"));
            };
            path.replace_range(k..k + 4, &n.to_string());
        }
        let origin = format!("http://127.0.0.1:{api_port}");
        let body = params.to_string();
        let r = http::request(
            api_port,
            m.http,
            &path,
            &[("Origin", &origin)],
            (m.http == "POST").then_some((body.as_bytes(), "application/json")),
            (Duration::from_secs(300), Duration::from_secs(120)),
            None,
        );
        let Ok((status, b)) = r else {
            return Ok(rpc_error(
                &id,
                -32000,
                &format!("Kestrel is not answering on port {api_port}"),
            ));
        };
        let Ok(j) = serde_json::from_slice::<Value>(&b) else {
            return Ok(rpc_error(&id, -32000, "unreadable answer"));
        };
        if status >= 400 {
            return Ok(rpc_error(
                &id,
                -32000,
                &value_str(&j, "error", &format!("HTTP {status}"))?,
            ));
        }
        result = j;
    }
    if notify {
        return Ok(Value::Null);
    }
    Ok(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// one JSON-RPC request -> its response (null for a notification), served by the REST API on api_port
pub fn rpc_dispatch(api_port: u16, req: &Value) -> Value {
    dispatch(api_port, req).unwrap_or_else(|e| rpc_error(&Value::Null, -32603, &e))
}

/// a browser page may only use the gateway from Kestrel's own pages; programs send no Origin
fn origin_ok(origin: &str, api_port: u16) -> bool {
    origin.is_empty()
        || ["127.0.0.1", "localhost", "[::1]"]
            .iter()
            .any(|h| origin == format!("http://{h}:{api_port}"))
}

type Subscribers = Arc<Mutex<Vec<Sender<String>>>>;

/// WebSocket: JSON-RPC, plus {"method": "subscribe"} for the live events of every table
pub fn start_websocket(api_port: u16, ws_port: u16, quit: Arc<AtomicBool>) {
    let l = match TcpListener::bind(("127.0.0.1", ws_port)) {
        Ok(l) => l,
        Err(_) => {
            eprintln!("kestreld: WebSocket port {ws_port} is busy; WebSocket is off");
            return;
        }
    };
    let subs: Subscribers = Arc::default();
    {
        // the live events: read the server-sent event stream and push each event to the subscribers
        let (subs, quit) = (subs.clone(), quit.clone());
        std::thread::spawn(move || {
            while !quit.load(Ordering::Relaxed) {
                let mut buf: Vec<u8> = vec![];
                let mut on = |d: &[u8]| -> bool {
                    buf.extend_from_slice(d);
                    while let Some(k) = buf.windows(2).position(|w| w == b"\n\n") {
                        let block = String::from_utf8_lossy(&buf[..k]).into_owned();
                        buf.drain(..k + 2);
                        let Some(p) = block.find("data: ") else {
                            continue;
                        };
                        let params: Value =
                            serde_json::from_str(&block[p + 6..]).unwrap_or(Value::Null);
                        let ev = json!({"jsonrpc": "2.0", "method": "event", "params": params})
                            .to_string();
                        lock(&subs).retain(|s| s.send(ev.clone()).is_ok());
                    }
                    !quit.load(Ordering::Relaxed)
                };
                let _ = http::request(
                    api_port,
                    "GET",
                    "/v1/events",
                    &[],
                    None,
                    (Duration::from_secs(5), Duration::from_secs(30)),
                    Some(&mut on),
                );
                if !quit.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        });
    }
    let _ = l.set_nonblocking(true);
    std::thread::spawn(move || {
        while !quit.load(Ordering::Relaxed) {
            match l.accept() {
                Ok((c, _)) => {
                    let (subs, quit) = (subs.clone(), quit.clone());
                    std::thread::spawn(move || ws_client(c, api_port, subs, quit));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    });
}

fn ws_client(c: TcpStream, api_port: u16, subs: Subscribers, quit: Arc<AtomicBool>) {
    let _ = c.set_nonblocking(false);
    let _ = c.set_nodelay(true);
    let mut origin = String::new();
    let cb = |req: &WsRequest, res: WsResponse| {
        if let Some(o) = req.headers().get("Origin") {
            origin = o.to_str().unwrap_or("").to_string();
        }
        Ok(res)
    };
    let Ok(mut ws) = tungstenite::accept_hdr(c, cb) else {
        return;
    };
    if !origin_ok(&origin, api_port) {
        let reason = "this origin may not use Kestrel";
        let _ = ws.close(Some(CloseFrame {
            code: CloseCode::Policy,
            reason: reason.into(),
        }));
        let _ = ws.flush();
        return;
    }
    let _ = ws
        .get_mut()
        .set_read_timeout(Some(Duration::from_millis(5)));
    let (tx, rx): (Sender<String>, Receiver<String>) = channel();
    let mut subscribed = false;
    while !quit.load(Ordering::Relaxed) {
        while let Ok(ev) = rx.try_recv() {
            if ws.send(Message::text(ev)).is_err() {
                return;
            }
        }
        let text = match ws.read() {
            Ok(Message::Text(t)) => t.as_str().to_string(),
            Ok(Message::Binary(b)) => String::from_utf8_lossy(&b).into_owned(),
            Ok(Message::Close(_)) => return,
            Ok(_) => continue,
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(_) => return,
        };
        let Ok(req) = serde_json::from_str::<Value>(&text) else {
            let _ = ws.send(Message::text(
                rpc_error(&Value::Null, -32700, "parse error").to_string(),
            ));
            continue;
        };
        if req.is_object() && req.get("method").and_then(Value::as_str) == Some("subscribe") {
            if !subscribed {
                lock(&subs).push(tx.clone());
                subscribed = true;
            }
            if contains(&req, "id") {
                let r = json!({"jsonrpc": "2.0", "id": req["id"], "result": {"subscribed": true}});
                let _ = ws.send(Message::text(r.to_string()));
            }
            continue;
        }
        let resp = rpc_dispatch(api_port, &req);
        if !resp.is_null() && ws.send(Message::text(resp.to_string())).is_err() {
            return;
        }
    }
    let _ = ws.close(None);
}

/// TCP: one JSON-RPC request per line, one response per line
pub fn start_tcp(api_port: u16, tcp_port: u16, quit: Arc<AtomicBool>) {
    let l = match TcpListener::bind(("127.0.0.1", tcp_port)) {
        Ok(l) => l,
        Err(_) => {
            eprintln!("kestreld: TCP port {tcp_port} is busy; TCP is off");
            return;
        }
    };
    let _ = l.set_nonblocking(true);
    std::thread::spawn(move || {
        while !quit.load(Ordering::Relaxed) {
            match l.accept() {
                Ok((c, _)) => {
                    std::thread::spawn(move || tcp_client(c, api_port));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(200)),
            }
        }
    });
}

fn tcp_client(mut c: TcpStream, api_port: u16) {
    let _ = c.set_nonblocking(false);
    let mut buf: Vec<u8> = vec![];
    let mut first = true;
    let mut tmp = [0u8; 4096];
    loop {
        let n = match c.read(&mut tmp) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > (1 << 20) {
            break; // a line longer than 1 MB: not a client of ours
        }
        while let Some(k) = buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buf.drain(..=k).take(k).collect();
            if line.is_empty() {
                continue;
            }
            let req = serde_json::from_slice::<Value>(&line);
            if first && !req.as_ref().is_ok_and(Value::is_object) {
                return;
            }
            first = false;
            let resp = match req {
                Err(_) => rpc_error(&Value::Null, -32700, "parse error"),
                Ok(r) => rpc_dispatch(api_port, &r),
            };
            if resp.is_null() {
                continue;
            }
            if c.write_all(format!("{resp}\n").as_bytes()).is_err() {
                return;
            }
        }
    }
}

/// MCP over stdin/stdout until stdin closes (newline-delimited JSON-RPC)
pub fn mcp_stdio(api_port: u16, version: &str) -> i32 {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    let mut say = |v: Value| {
        let _ = writeln!(out, "{v}");
        let _ = out.flush();
    };
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(&line) else {
            say(rpc_error(&Value::Null, -32700, "parse error"));
            continue;
        };
        if !req.is_object() {
            say(rpc_error(&Value::Null, -32600, "invalid request"));
            continue;
        }
        if !contains(&req, "id") {
            continue; // notifications (initialized, cancelled): nothing to answer
        }
        let Ok(m) = value_str(&req, "method", "") else {
            say(rpc_error(&req["id"], -32600, "invalid request"));
            continue;
        };
        let id = req["id"].clone();
        let r = (|| -> Result<Option<Value>, String> {
            Ok(Some(match m.as_str() {
                "initialize" => {
                    let pv = match req.get("params") {
                        Some(p) => value_str(p, "protocolVersion", "2025-06-18")?,
                        None => "2025-06-18".into(),
                    };
                    json!({"protocolVersion": pv, "capabilities": {"tools": {}},
                           "serverInfo": {"name": "kestrel", "version": version},
                           "instructions": "Kestrel plays poker (heads-up against platforms, 9-max tournament practice) and \
                                            gives advice. Use list_engines and list_connectors first."})
                }
                "ping" => json!({}),
                "tools/list" => json!({"tools": rpc_methods()}),
                "tools/call" => {
                    let p = req.get("params").cloned().unwrap_or_else(|| json!({}));
                    let name = value_str(&p, "name", "")?;
                    let args = match p.as_object() {
                        Some(o) => o.get("arguments").cloned().unwrap_or_else(|| json!({})),
                        None => {
                            value_str(&p, "arguments", "")?;
                            json!({})
                        }
                    };
                    let r = rpc_dispatch(
                        api_port,
                        &json!({"jsonrpc": "2.0", "id": 1, "method": name, "params": args}),
                    );
                    let err = contains(&r, "error");
                    let shown = if err {
                        &r["error"]["message"]
                    } else {
                        &r["result"]
                    };
                    let text = String::from_utf8_lossy(&dump_indent1(shown)).into_owned();
                    json!({"content": [{"type": "text", "text": text}], "isError": err})
                }
                _ => return Ok(None),
            }))
        })();
        match r {
            Ok(Some(result)) => say(json!({"jsonrpc": "2.0", "id": id, "result": result})),
            Ok(None) => say(rpc_error(&id, -32601, &format!("no method {m}"))),
            Err(e) => say(rpc_error(&id, -32602, &e)),
        }
    }
    0
}
