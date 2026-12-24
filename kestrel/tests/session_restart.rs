//! A platform session's Restart, on a real kestreld against a fake heads-up platform in this process (Slumbot's
//! routes, the opponent folding every hand): the session stops, a new one starts with the body the old one was
//! started with, and the old session's hands stay in the database with its row ended.

mod common;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::{pack, s};
use serde_json::{json, Value};

/// a Slumbot-shaped platform: every new hand comes back already over (the small blind folded), a little slowly so
/// a session is still playing when it is restarted
fn fake_platform() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("a port for the platform");
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            std::thread::spawn(move || {
                let _ = c.set_read_timeout(Some(Duration::from_secs(10)));
                let mut got = vec![];
                let mut buf = [0u8; 4096];
                let head_end = loop {
                    match c.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => got.extend_from_slice(&buf[..n]),
                    }
                    if let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                        break i + 4;
                    }
                };
                let head = String::from_utf8_lossy(&got[..head_end]).to_ascii_lowercase();
                let len: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                while got.len() < head_end + len {
                    match c.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => got.extend_from_slice(&buf[..n]),
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
                let body = json!({"token": "t", "action": "f", "client_pos": 0, "hole_cards": ["As", "Kd"],
                                  "board": [], "winnings": 50})
                .to_string();
                let r = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = c.write_all(r.as_bytes());
            });
        }
    });
    port
}

fn connector(name: &str, port: u16, extra: &str) -> String {
    format!(
        "name: {name}\n{extra}game: {{variant: nlhe, players: 2, blinds: [50, 100], stack: 20000, reset_every_hand: true}}\n\
         codec: acpc\ntransport: {{base_url: \"http://127.0.0.1:{port}/api/\", rate_limit_per_s: 0}}\n\
         routes:\n  new_hand: {{method: POST, path: new_hand, request: {{body: {{token: \"${{token}}\"}}}}}}\n\
         \x20 act: {{method: POST, path: act, request: {{body: {{token: \"${{token}}\", incr: \"${{action}}\"}}}}}}\n\
         flow: {{start: new_hand, act: act}}\nsession: {{token_field: /token}}\n\
         fields: {{action: /action, my_seat: /client_pos, hole: /hole_cards, board: /board, result: /winnings, \
         error: /error_msg}}\n"
    )
}

struct Server {
    child: Child,
    dir: PathBuf,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if std::thread::panicking() {
            let log = std::fs::read_to_string(self.dir.join("server.log")).unwrap_or_default();
            eprintln!("kestreld's output:\n{log}");
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Server {
    fn start(platform: u16) -> Server {
        // the tests in a file run at once: a counter keeps their servers apart where the clock may not
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "kestrel-restart-test-{}-{n}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let conns = dir.join("connectors");
        std::fs::create_dir_all(&conns).unwrap();
        std::fs::write(
            conns.join("fakebot.yaml"),
            connector("fakebot", platform, ""),
        )
        .unwrap();
        std::fs::write(
            conns.join("fakebot-real.yaml"),
            connector("fakebot-real", platform, "real_money: true\n"),
        )
        .unwrap();
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("a free port")
            .port();
        let log = std::fs::File::create(dir.join("server.log")).unwrap();
        let d = |x: &str| dir.join(x).to_string_lossy().into_owned();
        let child = Command::new(env!("CARGO_BIN_EXE_kestreld"))
            .args(["serve", "--port", &port.to_string(), "--lan", "off"])
            .args([
                "--config",
                &d("cfg"),
                "--out",
                &d("out"),
                "--db",
                &d("k.db"),
            ])
            .args(["--ws-port", "0", "--pack", &s(&pack())])
            .args(["--connectors", &d("connectors")])
            .env("HOME", dir.join("home"))
            .env("XDG_CONFIG_HOME", dir.join("xdg"))
            .env("XDG_DATA_HOME", dir.join("data"))
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .expect("kestreld starts");
        let srv = Server { child, dir, port };
        for _ in 0..100 {
            if srv.req("GET", "/v1/health", None).0 == 200 {
                return srv;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("kestreld did not answer on port {}", srv.port)
    }

    /// one request (Connection: close); (status, the body as JSON, null when it is not)
    fn req(&self, method: &str, path: &str, json: Option<&Value>) -> (u16, Value) {
        let Ok(mut c) = TcpStream::connect(("127.0.0.1", self.port)) else {
            return (0, Value::Null);
        };
        let _ = c.set_read_timeout(Some(Duration::from_secs(60)));
        let body = json.map_or(String::new(), Value::to_string);
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nConnection: close\r\nHost: 127.0.0.1:{}\r\n",
            self.port
        );
        if json.is_some() {
            head += &format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                body.len()
            );
        }
        head += "\r\n";
        if c.write_all((head + &body).as_bytes()).is_err() {
            return (0, Value::Null);
        }
        let mut out = vec![];
        let _ = c.read_to_end(&mut out);
        let text = String::from_utf8_lossy(&out).into_owned();
        let status = text
            .split(' ')
            .nth(1)
            .and_then(|x| x.parse().ok())
            .unwrap_or(0);
        let body = text.split_once("\r\n\r\n").map_or("", |x| x.1);
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    /// a table's hands so far, once it has played at least `n` (panics after a minute)
    fn wait_hands(&self, id: i64, n: i64) -> i64 {
        let t0 = Instant::now();
        loop {
            let (st, t) = self.req("GET", &format!("/v1/sessions/{id}"), None);
            assert_eq!(st, 200, "table {id}: {t}");
            let h = t["hands"].as_i64().unwrap_or(0);
            if h >= n {
                return h;
            }
            assert!(
                t0.elapsed() < Duration::from_secs(60),
                "table {id} played {h} hands: {t}"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// the database's session row for a table (its folder ends in <id>-<connector>)
    fn db_session(&self, id: i64, connector: &str) -> Value {
        let (_, j) = self.req("GET", "/v1/db/sessions", None);
        let tail = format!("/{id}-{connector}");
        j["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|x| x["out_dir"].as_str().is_some_and(|d| d.ends_with(&tail)))
            .cloned()
            .unwrap_or(Value::Null)
    }
}

#[test]
fn restart_starts_a_platform_session_again_and_keeps_its_hands() {
    let _ = pack(); // fails with the reason when the data pack is missing
    let srv = Server::start(fake_platform());
    let (_, cs) = srv.req("GET", "/v1/connectors", None);
    let flag = |n: &str| {
        cs["connectors"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|c| c["name"] == n)
            .map(|c| c["restart"].clone())
    };
    assert_eq!(flag("fakebot"), Some(json!(true)), "{cs}");
    assert_eq!(flag("fakebot-real"), Some(json!(false)), "{cs}");

    let body =
        json!({"connector": "fakebot", "model": "hu-blueprint", "solver": "none", "hands": 100000});
    let (st, r) = srv.req("POST", "/v1/sessions", Some(&body));
    assert_eq!(st, 201, "{r}");
    let old = r["id"].as_i64().expect("an id");
    let played = srv.wait_hands(old, 5);

    let (st, r) = srv.req(
        "POST",
        &format!("/v1/sessions/{old}/restart"),
        Some(&json!({})),
    );
    assert_eq!(st, 201, "{r}");
    let new = r["id"].as_i64().expect("a new id");
    assert_ne!(new, old);
    assert_eq!(r["restart"], old);
    assert_eq!(
        r["config"], body,
        "the new session starts from the same body"
    );

    let (st, t) = srv.req("GET", &format!("/v1/sessions/{new}"), None);
    assert_eq!(st, 200, "{t}");
    assert_eq!(t["kind"], "session");
    assert_eq!(t["connector"], "fakebot");
    assert_eq!(t["model"], "hu-blueprint");
    assert_eq!(t["solver"], "none");
    assert_eq!(t["hands_target"], 100000);
    // the old session leaves the dashboard; its hands stay in the database, its row ended
    assert_eq!(srv.req("GET", &format!("/v1/sessions/{old}"), None).0, 404);
    let o = srv.db_session(old, "fakebot");
    let folder = srv.dir.join(format!("out/{old}-fakebot"));
    let read = |f: &str| std::fs::read_to_string(folder.join(f)).unwrap_or_default();
    assert!(
        o["hands"].as_i64().unwrap_or(0) >= played,
        "the old session's hands in the database: {o} (it had played {played}; hands.jsonl has {} lines; \
         summary.json: {})",
        read("hands.jsonl").lines().count(),
        read("summary.json")
    );
    assert!(!o["ended"].is_null(), "the old session ended: {o}");

    srv.wait_hands(new, 1);
    let n = srv.db_session(new, "fakebot");
    assert!(
        n["hands"].as_i64().unwrap_or(0) >= 1,
        "the new session records its own hands: {n}"
    );
    assert_ne!(n["id"], o["id"], "a session row of its own");

    // an unknown id, a real-money connector and a practice table are refused
    let restart = |id: i64| {
        srv.req(
            "POST",
            &format!("/v1/sessions/{id}/restart"),
            Some(&json!({})),
        )
    };
    assert_eq!(restart(999999).0, 404);
    let (st, r) = srv.req(
        "POST",
        "/v1/sessions",
        Some(&json!({"connector": "fakebot-real", "hands": 100000})),
    );
    assert_eq!(st, 201, "{r}");
    let real = r["id"].as_i64().unwrap();
    let (st, r) = restart(real);
    assert_eq!(st, 400, "{r}");
    assert_eq!(
        srv.req("GET", &format!("/v1/sessions/{real}"), None).0,
        200,
        "a refused restart leaves the session in place"
    );
    let (st, r) = srv.req(
        "POST",
        "/v1/practice",
        Some(&json!({"model": "hu-blueprint", "hands": 1000, "pace_ms": 0})),
    );
    assert_eq!(st, 201, "{r}");
    let practice = r["id"].as_i64().unwrap();
    let (st, r) = restart(practice);
    assert_eq!(st, 400, "{r}");
    assert!(
        r["error"].as_str().is_some_and(|e| e.contains("reset")),
        "{r}"
    );
    for id in [new, real, practice] {
        let _ = srv.req("DELETE", &format!("/v1/sessions/{id}"), None);
    }
}

#[test]
fn two_restarts_at_once_make_one_session() {
    let _ = pack();
    let srv = Server::start(fake_platform());
    let body = json!({"connector": "fakebot", "hands": 100000});
    let (st, r) = srv.req("POST", "/v1/sessions", Some(&body));
    assert_eq!(st, 201, "{r}");
    let old = r["id"].as_i64().expect("an id");
    srv.wait_hands(old, 3);
    let go = std::sync::Barrier::new(2);
    let mut got: Vec<(u16, Value)> = std::thread::scope(|sc| {
        let a: Vec<_> = (0..2)
            .map(|_| {
                sc.spawn(|| {
                    go.wait();
                    srv.req(
                        "POST",
                        &format!("/v1/sessions/{old}/restart"),
                        Some(&json!({})),
                    )
                })
            })
            .collect();
        a.into_iter().map(|h| h.join().unwrap()).collect()
    });
    got.sort_by_key(|x| x.0);
    assert_eq!(
        got.iter().map(|x| x.0).collect::<Vec<_>>(),
        [201, 409],
        "{got:?}"
    );
    let (_, list) = srv.req("GET", "/v1/sessions", None);
    let tables: Vec<i64> = list["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["id"].as_i64())
        .collect();
    assert_eq!(tables, [got[0].1["id"].as_i64().unwrap()], "{list}");
    let _ = srv.req("DELETE", &format!("/v1/sessions/{}", tables[0]), None);
}
