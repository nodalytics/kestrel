//! The server's hardening, probed on a real kestreld as tools/server_check.sh did: malformed input is a 400 (not a 500),
//! the shutdown route refuses a request through a public host name even from this computer (a reverse proxy on the same
//! machine), a refused session leaves no table, and connectors are added and removed from this computer only, checked,
//! never under a shipped name, and seen at once.

mod common;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use common::Checks;

/// the server and its scratch folder; dropped (a check panicking included), the server is killed and the folder removed
struct Server {
    child: Child,
    dir: PathBuf,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// the repo's connector files (slumbot, a heads-up one), beside the crate or one folder up
fn shipped_connectors() -> PathBuf {
    let m = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for p in [m.join("connectors"), m.join("../connectors")] {
        if p.join("slumbot.yaml").exists() {
            return p;
        }
    }
    panic!("no connectors/slumbot.yaml beside the crate")
}

fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("a free port");
    l.local_addr().unwrap().port()
}

fn start() -> Server {
    let dir = std::env::temp_dir().join(format!(
        "kestrel-server-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let port = free_port();
    let log = std::fs::File::create(dir.join("server.log")).unwrap();
    let d = |x: &str| dir.join(x).to_string_lossy().into_owned();
    let child = Command::new(env!("CARGO_BIN_EXE_kestreld"))
        .args([
            "serve",
            "--port",
            &port.to_string(),
            "--lan",
            "on",
            "--public-host",
            "kestrel.test",
        ])
        .args([
            "--config",
            &d("cfg"),
            "--out",
            &d("out"),
            "--db",
            "off",
            "--ws-port",
            "0",
            "--tcp-port",
            "0",
        ])
        .args([
            "--pack",
            &d("nopack"),
            "--connectors",
            &shipped_connectors().to_string_lossy(),
        ])
        .env("HOME", dir.join("home"))
        .env("XDG_CONFIG_HOME", dir.join("xdg"))
        .env("XDG_DATA_HOME", dir.join("data"))
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .expect("kestreld starts");
    let s = Server { child, dir, port };
    for _ in 0..100 {
        if s.req("GET", "/v1/health", &[], None).0 == 200 {
            return s;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("kestreld did not answer on port {}", s.port)
}

impl Server {
    /// one request (Connection: close), as curl sends it: Host 127.0.0.1:PORT unless a header names another; (status, body)
    fn req(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        json: Option<&str>,
    ) -> (u16, String) {
        let Ok(mut c) = TcpStream::connect(("127.0.0.1", self.port)) else {
            return (0, String::new());
        };
        let _ = c.set_read_timeout(Some(Duration::from_secs(3)));
        let mut head = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n");
        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("Host")) {
            head += &format!("Host: 127.0.0.1:{}\r\n", self.port);
        }
        for (k, v) in headers {
            head += &format!("{k}: {v}\r\n");
        }
        let body = json.unwrap_or("");
        if let Some(b) = json {
            head += &format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                b.len()
            );
        }
        head += "\r\n";
        if c.write_all((head + body).as_bytes()).is_err() {
            return (0, String::new());
        }
        // to the end or the timeout (an event stream that opened never ends by itself)
        let mut out = vec![];
        let mut buf = [0u8; 4096];
        while let Ok(n) = c.read(&mut buf) {
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        let text = String::from_utf8_lossy(&out).into_owned();
        let status = text
            .split(' ')
            .nth(1)
            .and_then(|x| x.parse().ok())
            .unwrap_or(0);
        let body = text.split_once("\r\n\r\n").map_or("", |x| x.1).to_string();
        (status, body)
    }

    fn token(&self) -> String {
        std::fs::read_to_string(self.dir.join("cfg/token"))
            .unwrap_or_default()
            .trim()
            .to_string()
    }

    fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

/// a status check, printed as the script printed it (with the start of the body when it fails)
fn expect(c: &mut Checks, got: &(u16, String), want: u16, what: &str) {
    let line = if got.0 == want {
        format!("{}: {what}", got.0)
    } else {
        format!(
            "{} (want {want}): {what}  {}",
            got.0,
            got.1.chars().take(160).collect::<String>()
        )
    };
    c.check(got.0 == want, &line);
}

fn body(text: &str) -> String {
    serde_json::json!({ "text": text }).to_string()
}

#[test]
fn server_hardening() {
    let mut s = start();
    let token = s.token();
    let mut c = Checks::new();
    let big = "99999999999999999999";
    println!(
        "kestreld on port {} (--lan on --public-host kestrel.test):",
        s.port
    );

    expect(
        &mut c,
        &s.req("GET", "/v1/health", &[], None),
        200,
        "GET /v1/health",
    );
    expect(
        &mut c,
        &s.req("GET", &format!("/v1/sessions/{big}"), &[], None),
        400,
        "GET /v1/sessions/<20 digits> (int overflow)",
    );
    expect(
        &mut c,
        &s.req("DELETE", &format!("/v1/sessions/{big}"), &[], None),
        400,
        "DELETE /v1/sessions/<20 digits>",
    );
    let r = s.req(
        "POST",
        &format!("/v1/practice/{big}/act"),
        &[],
        Some(r#"{"slot":1}"#),
    );
    expect(&mut c, &r, 400, "POST /v1/practice/<20 digits>/act");
    let r = s.req("GET", "/v1/events", &[("Last-Event-ID", "abc")], None);
    expect(&mut c, &r, 400, "GET /v1/events, Last-Event-ID: abc");
    expect(
        &mut c,
        &s.req("GET", "/v1/events?from=abc", &[], None),
        400,
        "GET /v1/events?from=abc",
    );
    for (b, what) in [
        (r#"{"connector":5}"#, r#"POST /v1/sessions {"connector":5}"#),
        (
            r#"{"connector":"x","hands":"lots"}"#,
            r#"POST /v1/sessions {"connector":"x","hands":"lots"}"#,
        ),
        (
            r#"{"connector":"x","model":7}"#,
            r#"POST /v1/sessions {"connector":"x","model":7}"#,
        ),
    ] {
        expect(
            &mut c,
            &s.req("POST", "/v1/sessions", &[], Some(b)),
            400,
            what,
        );
    }
    expect(
        &mut c,
        &s.req("POST", "/v1/practice", &[], Some(r#"{"model":[]}"#)),
        400,
        r#"POST /v1/practice {"model":[]}"#,
    );
    expect(
        &mut c,
        &s.req("POST", "/v1/decide", &[], Some(r#"{"game":5}"#)),
        400,
        r#"POST /v1/decide {"game":5}"#,
    );

    // a session refused after its checks (here: no data pack) must leave no table behind
    let r = s.req(
        "POST",
        "/v1/sessions",
        &[],
        Some(r#"{"connector":"slumbot"}"#),
    );
    expect(
        &mut c,
        &r,
        400,
        r#"POST /v1/sessions {"connector":"slumbot"}, no data pack"#,
    );
    let list = s.req("GET", "/v1/sessions", &[], None).1;
    let none = r.1.contains("data pack") && list.contains(r#""sessions":[]"#);
    c.check(
        none,
        &if none {
            "the refused session left no table".to_string()
        } else {
            format!(
                "a refused session left a table, or was refused before the pack check: {}",
                &list[..list.len().min(160)]
            )
        },
    );

    let public = [
        ("Host", "kestrel.test"),
        ("X-Kestrel-Token", token.as_str()),
    ];
    let r = s.req(
        "GET",
        "/v1/health",
        &[("Host", "kestrel.test"), ("X-Kestrel-Token", "0000")],
        None,
    );
    expect(&mut c, &r, 403, "public host, wrong token");
    expect(
        &mut c,
        &s.req("GET", "/v1/health", &public, None),
        200,
        "public host, the token",
    );
    let r = s.req("POST", "/v1/admin/shutdown", &public, Some("{}"));
    expect(
        &mut c,
        &r,
        403,
        "POST /v1/admin/shutdown through the public host (a proxy on this computer)",
    );

    let conn =
        "name: probe-conn\ncodec: structured\ntransport: {base_url: \"http://127.0.0.1:9/\"}\n\
                routes: {s: {path: /a}}\nflow: {start: s, act: s}\nfields: {}\n";
    expect(
        &mut c,
        &s.req("POST", "/v1/connectors", &[], Some(r#"{"text":5}"#)),
        400,
        r#"POST /v1/connectors {"text":5}"#,
    );
    let r = s.req(
        "POST",
        "/v1/connectors",
        &[],
        Some(&body("name: x\ncodec: structured\n")),
    );
    expect(&mut c, &r, 400, "POST /v1/connectors, no routes");
    let r = s.req("POST", "/v1/connectors", &public, Some(&body(conn)));
    expect(
        &mut c,
        &r,
        403,
        "POST /v1/connectors through the public host, with the token",
    );
    let r = s.req(
        "POST",
        "/v1/connectors",
        &[("Origin", "http://evil.test")],
        Some(&body(conn)),
    );
    expect(&mut c, &r, 403, "POST /v1/connectors from another site");
    expect(
        &mut c,
        &s.req("POST", "/v1/connectors", &[], Some(&body(conn))),
        200,
        "POST /v1/connectors (add)",
    );
    let r = s.req("POST", "/v1/connectors", &[], Some(&body(conn)));
    expect(&mut c, &r, 400, "POST /v1/connectors, the same name again");
    let replace = serde_json::json!({ "text": conn, "replace": true }).to_string();
    expect(
        &mut c,
        &s.req("POST", "/v1/connectors", &[], Some(&replace)),
        200,
        "POST /v1/connectors, replace",
    );

    // a file copied into the user's folder by hand, seen on a reload without a restart
    let mine = s.dir.join("xdg/kestrel/connectors");
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::write(
        Path::new(&mine).join("dropped.yaml"),
        "name: dropped-conn\ncodec: structured\ntransport: {base_url: \"http://127.0.0.1:9/\"}\n\
         routes: {s: {path: /a}}\nflow: {start: s, act: s}\nfields: {}\n",
    )
    .unwrap();
    let r = s.req("POST", "/v1/connectors/reload", &[], Some("{}"));
    expect(&mut c, &r, 200, "POST /v1/connectors/reload");
    let seen = r.1.contains(r#""dropped-conn""#) && r.1.contains(r#""probe-conn""#);
    c.check(
        seen,
        if seen {
            "a file copied into the folder is listed without a restart"
        } else {
            "the added or copied connector is not listed"
        },
    );
    let r = s.req("DELETE", "/v1/connectors/probe-conn", &[], None);
    expect(&mut c, &r, 200, "DELETE /v1/connectors/probe-conn");
    let r = s.req("DELETE", "/v1/connectors/probe-conn", &[], None);
    expect(&mut c, &r, 404, "DELETE /v1/connectors/probe-conn again");

    std::thread::sleep(Duration::from_millis(500)); // the shutdown route stops the server 200 ms after replying
    expect(
        &mut c,
        &s.req("GET", "/v1/health", &[], None),
        200,
        "still serving after that",
    );
    let r = s.req("POST", "/v1/admin/shutdown", &[], Some("{}"));
    expect(
        &mut c,
        &r,
        200,
        "POST /v1/admin/shutdown from this computer",
    );
    let mut stopped = false;
    for _ in 0..50 {
        if !s.running() {
            stopped = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    c.check(
        stopped,
        if stopped {
            "stopped"
        } else {
            "the server did not stop after the local shutdown"
        },
    );
    c.finish();
}
