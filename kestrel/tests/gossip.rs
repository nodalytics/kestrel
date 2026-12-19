//! Gossip between real kestreld processes (docs/gossip.md): two holding the same fleet key share an idea and their
//! health within seconds, and one installs the other's model; a third holding another key gets nothing and is refused by both.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Node {
    child: Child,
    port: u16,
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// a free UDP port for gossip's QUIC
fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// a kestreld on HTTP `port`, gossiping over QUIC on `gport` with the Kestrels on `peers` (their gossip ports)
fn start(dir: &Path, name: &str, port: u16, gport: u16, key: &Path, peers: &[u16]) -> Node {
    let d = dir.join(name);
    std::fs::create_dir_all(&d).unwrap();
    let s = |x: &str| d.join(x).to_string_lossy().into_owned();
    let peers: Vec<String> = peers.iter().map(|p| format!("127.0.0.1:{p}")).collect();
    let log = std::fs::File::create(d.join("server.log")).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_kestreld"))
        .args([
            "serve",
            "--port",
            &port.to_string(),
            "--lan",
            "off",
            "--ws-port",
            "0",
        ])
        .args([
            "--config",
            &s("cfg"),
            "--out",
            &s("out"),
            "--db",
            "off",
            "--pack",
            &s("nopack"),
        ])
        .args([
            "--gossip-key",
            &key.to_string_lossy(),
            "--gossip-db",
            &s("gossip.db"),
        ])
        .args([
            "--gossip-listen",
            &format!("127.0.0.1:{gport}"),
            "--gossip-peers",
            &peers.join(","),
        ])
        .env("KESTREL_GOSSIP_INTERVAL_MS", "300")
        .env("HOME", d.join("home"))
        .env("XDG_CONFIG_HOME", d.join("xdg"))
        .env("XDG_DATA_HOME", d.join("data"))
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .expect("kestreld starts");
    let n = Node { child, port };
    for _ in 0..100 {
        if n.req("GET", "/v1/health", None).0 == 200 {
            return n;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("{name} did not answer");
}

impl Node {
    fn req(&self, method: &str, path: &str, body: Option<&str>) -> (u16, String) {
        let Ok(mut s) = TcpStream::connect(("127.0.0.1", self.port)) else {
            return (0, String::new());
        };
        let host = format!("127.0.0.1:{}", self.port);
        let b = body.unwrap_or("");
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{b}",
            b.len()
        );
        let _ = s.write_all(head.as_bytes());
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        let status = out.get(9..12).and_then(|x| x.parse().ok()).unwrap_or(0);
        let body = out.split_once("\r\n\r\n").map_or("", |x| x.1).to_string();
        (status, body)
    }

    fn json(&self, path: &str) -> serde_json::Value {
        serde_json::from_str(&self.req("GET", path, None).1).unwrap_or(serde_json::Value::Null)
    }
}

fn until(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(secs) {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

fn key(dir: &Path, name: &str) -> PathBuf {
    let f = dir.join(name);
    let out = Command::new(env!("CARGO_BIN_EXE_kestreld"))
        .args(["gossip", "key", &f.to_string_lossy()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    f
}

#[test]
fn a_fleet_shares_and_an_outsider_is_refused() {
    let dir = std::env::temp_dir().join(format!("kestrel-gossip-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (fleet, other) = (key(&dir, "fleet.key"), key(&dir, "other.key"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&fleet).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the fleet key is its owner's only");
    }
    // a tiny model, installed on a before it starts (its models folder: XDG_DATA_HOME/kestrel/models)
    let src = dir.join("pkg/tiny");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("w.bin"), b"weights").unwrap();
    let sha = kestrel::core::models::sha256_file(&src.join("w.bin")).unwrap();
    std::fs::write(
        src.join("model.json"),
        format!(r#"{{"name": "tiny", "version": "1", "files": {{"w.bin": "{sha}"}}}}"#),
    )
    .unwrap();
    let pkg = dir.join("tiny.tar.gz");
    let ok = Command::new("tar")
        .args([
            "-czf",
            &pkg.to_string_lossy(),
            "-C",
            &dir.join("pkg").to_string_lossy(),
            "tiny",
        ])
        .status()
        .unwrap();
    assert!(ok.success());
    let psha = kestrel::core::models::sha256_file(&pkg).unwrap();
    std::fs::write(dir.join("tiny.tar.gz.sha256"), format!("{psha}\n")).unwrap();
    kestrel::core::models::install_model(&pkg, &dir.join("a/data/kestrel/models")).unwrap();

    let (pa, pb, pc) = (free_port(), free_port(), free_port());
    let (ga, gb, gc) = (free_udp_port(), free_udp_port(), free_udp_port());
    let a = start(&dir, "a", pa, ga, &fleet, &[gb]);
    let b = start(&dir, "b", pb, gb, &fleet, &[]); // learns of a only from a's calls
    let c = start(&dir, "c", pc, gc, &other, &[ga, gb]);

    let (st, body) = a.req("POST", "/v1/gossip/ideas", Some(r#"{"title": "fold more on wet boards", "text": "measure it first", "tags": ["postflop"]}"#));
    assert_eq!(st, 200, "{body}");
    let shared = until(20, || {
        b.json("/v1/gossip/ideas")["ideas"]
            .as_array()
            .is_some_and(|i| {
                i.iter()
                    .any(|x| x["body"]["title"] == "fold more on wet boards")
            })
    });
    assert!(shared, "the idea did not reach b");
    // b's health reaches a, and a's reaches b
    let both = until(20, || {
        let n = |x: &Node| {
            x.json("/v1/fleet")["members"]
                .as_array()
                .map_or(0, Vec::len)
        };
        n(&a) >= 2 && n(&b) >= 2
    });
    assert!(both, "health did not spread both ways");

    // a's model: announced to b, installed by b from a, verified file by file
    let origin = a.json("/v1/fleet")["node"].as_str().unwrap().to_string();
    let announced = until(20, || {
        b.json("/v1/gossip/models")["models"]
            .as_array()
            .is_some_and(|m| {
                m.iter()
                    .any(|x| x["key"] == "tiny" && x["origin"] == origin.as_str())
            })
    });
    assert!(announced, "a's model was not announced to b");
    let (st, body) = b.req(
        "POST",
        "/v1/gossip/models/install",
        Some(&format!(r#"{{"origin": "{origin}", "name": "tiny"}}"#)),
    );
    assert_eq!(st, 200, "{body}");
    let got = kestrel::core::models::verify_model(&dir.join("b/data/kestrel/models/tiny"));
    assert!(got.verified, "b's copy: {}", got.problem);

    // the outsider: nothing reached it, and its calls were refused
    std::thread::sleep(Duration::from_secs(2));
    let ideas = c.json("/v1/gossip/ideas")["ideas"]
        .as_array()
        .map_or(0, Vec::len);
    assert_eq!(ideas, 0, "an idea reached a Kestrel with another key");
    let fleet_c = c.json("/v1/fleet");
    let refused = fleet_c["peers"].as_array().is_some_and(Vec::is_empty)
        && fleet_c["dials"].as_array().is_some_and(|d| {
            !d.is_empty()
                && d.iter()
                    .all(|x| !x["error"].as_str().unwrap_or("").is_empty())
        });
    assert!(refused, "the outsider was not refused: {fleet_c}");
    // and nothing from it reached the fleet
    let members = a.json("/v1/fleet")["members"]
        .as_array()
        .map_or(0, Vec::len);
    assert_eq!(members, 2, "the outsider's health reached the fleet");

    drop((a, b, c));
    let _ = std::fs::remove_dir_all(&dir);
}
