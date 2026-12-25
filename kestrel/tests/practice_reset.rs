//! A practice table's Reset, on a real kestreld: the table stops and starts again under a new id with the body it was
//! started with, and the old table's hands stay in the database.

mod common;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::{data, pack, s};
use serde_json::{json, Value};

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
    fn start() -> Server {
        // the tests in a file run at once: a counter keeps their servers apart where the clock may not
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "kestrel-reset-test-{}-{n}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).unwrap();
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
            .args(["--models", &s(&data().join("models/ninemax"))])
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
        let _ = c.set_read_timeout(Some(Duration::from_secs(30)));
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
                "table {id} played {h} hands"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// the database's session row for a practice table (its folder ends in <id>-practice)
    fn db_session(&self, id: i64) -> Value {
        let (_, j) = self.req("GET", "/v1/db/sessions", None);
        let tail = format!("/{id}-practice");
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
fn reset_restarts_a_practice_table_and_keeps_its_hands() {
    let _ = pack(); // fails with the reason when the data pack is missing
    let srv = Server::start();
    let (_, eng) = srv.req("GET", "/v1/engines", None);
    let model = eng["models"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| m["practice"] == true && m["players"] == 9)
        .and_then(|m| m["name"].as_str())
        .expect("a 9-max practice model")
        .to_string();
    let body = json!({"model": model, "players": 4, "avg_bb": 25, "hands": 400, "pace_ms": 0});
    let (st, r) = srv.req("POST", "/v1/practice", Some(&body));
    assert_eq!(st, 201, "{r}");
    let old = r["id"].as_i64().expect("an id");
    let played = srv.wait_hands(old, 5);

    let (st, r) = srv.req(
        "POST",
        &format!("/v1/practice/{old}/reset"),
        Some(&json!({})),
    );
    assert_eq!(st, 201, "{r}");
    let new = r["id"].as_i64().expect("a new id");
    assert_ne!(new, old);
    assert_eq!(r["reset"], old);
    assert_eq!(r["config"], body, "the new table starts from the same body");

    let (st, t) = srv.req("GET", &format!("/v1/sessions/{new}"), None);
    assert_eq!(st, 200, "{t}");
    assert_eq!(t["kind"], "practice");
    assert_eq!(t["model"], model.as_str());
    assert_eq!(t["players"], 4);
    assert_eq!(t["hands_target"], 400);
    // the old table leaves the dashboard; its hands stay in the database, its session ended
    assert_eq!(srv.req("GET", &format!("/v1/sessions/{old}"), None).0, 404);
    let o = srv.db_session(old);
    assert!(
        o["hands"].as_i64().unwrap_or(0) >= played,
        "the old table's hands in the database: {o} (it had played {played})"
    );
    assert!(!o["ended"].is_null(), "the old session ended: {o}");

    srv.wait_hands(new, 1);
    let n = srv.db_session(new);
    assert!(
        n["hands"].as_i64().unwrap_or(0) >= 1,
        "the new table records its own hands: {n}"
    );
    assert_ne!(n["id"], o["id"], "a session of its own");

    // a platform session or an unknown table is not reset
    assert_eq!(
        srv.req("POST", "/v1/practice/999999/reset", Some(&json!({})))
            .0,
        404
    );
    let _ = srv.req("DELETE", &format!("/v1/sessions/{new}"), None);
}

#[test]
fn two_resets_at_once_make_one_table() {
    let _ = pack();
    let srv = Server::start();
    let body = json!({"model": "hu-blueprint", "hands": 100000, "pace_ms": 0});
    let (st, r) = srv.req("POST", "/v1/practice", Some(&body));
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
                        &format!("/v1/practice/{old}/reset"),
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
