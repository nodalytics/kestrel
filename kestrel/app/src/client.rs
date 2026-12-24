//! The desktop app's link to Kestrel (app/client.cpp): the same local REST API and live event stream the web app
//! uses, the user's folders (settings, connectors, models), and the kestreld process it starts when no server runs.
//! Requests run on threads; their answers come back to the UI as messages, each with the tag it was sent with.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use kestrel::connectors::http;

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

pub fn home_dir() -> String {
    home()
}

fn home() -> String {
    env("HOME")
        .or_else(|| env("USERPROFILE"))
        .unwrap_or_else(|| ".".into())
}

/// the folders kestreld reads (kestreld.rs: config_dir, default_dir, default_models_dir)
pub fn config_dir() -> String {
    env("XDG_CONFIG_HOME").map_or_else(
        || format!("{}/.config/kestrel", home()),
        |x| format!("{x}/kestrel"),
    )
}

pub fn settings_path() -> String {
    format!("{}/settings.json", config_dir())
}

pub fn connectors_dir() -> String {
    format!("{}/connectors", config_dir())
}

pub fn models_dir() -> String {
    env("XDG_DATA_HOME").map_or_else(
        || format!("{}/.local/share/kestrel/models", home()),
        |x| format!("{x}/kestrel/models"),
    )
}

/// where kestreld writes session logs: settings sessions_dir, else the data folder
pub fn sessions_dir() -> String {
    if let Some(s) = read_settings()
        .get("sessions_dir")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return s.to_string();
    }
    let base = env("XDG_DATA_HOME").unwrap_or_else(|| format!("{}/.local/share", home()));
    format!("{base}/kestrel/sessions")
}

/// kestreld beside this program, else in bin/ beside a macOS bundle, else on PATH
pub fn kestreld_path() -> PathBuf {
    let exe = if cfg!(windows) {
        "kestreld.exe"
    } else {
        "kestreld"
    };
    let here = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    let beside = here.join(exe);
    if beside.exists() {
        return beside;
    }
    let bundled = here.join("../../../bin").join(exe);
    if bundled.exists() {
        return bundled.canonicalize().unwrap_or(bundled);
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for d in std::env::split_paths(&paths) {
            if d.join(exe).is_file() {
                return d.join(exe);
            }
        }
    }
    beside
}

pub fn read_settings() -> Map<String, Value> {
    std::fs::read(settings_path())
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// written whole or not at all (a temporary file renamed over the old one)
pub fn write_settings(s: &Map<String, Value>) -> Result<(), String> {
    std::fs::create_dir_all(config_dir()).map_err(|e| e.to_string())?;
    let path = settings_path();
    let tmp = format!("{path}.tmp");
    let text =
        serde_json::to_string_pretty(&Value::Object(s.clone())).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text + "\n").map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

/// what a request was for, so its answer goes to the right place
#[derive(Clone, Debug, PartialEq)]
pub enum Tag {
    Health,
    Sessions,
    SessionState(i64),
    Engines,
    Connectors,
    Network,
    StopTable,
    ResetTable,
    RestartSession,
    Act(i64),
    NewSession,
    NewPractice {
        human: bool,
    },
    Shutdown,
    Opponents,
    /// the totals for one kind filter ("" any)
    Results(String),
    OpponentsPlatform(String),
    OpponentsLike {
        platform: String,
        player: String,
    },
    SpotDecide(u64),
    TrainerDecide(u64),
    /// an equity table for the spot page or the trainer (its request number), one of mh, mw
    Icm {
        trainer: bool,
        seq: u64,
        model: &'static str,
    },
}

pub struct Reply {
    pub tag: Tag,
    pub status: i32,
    pub body: Value,
    pub err: String,
}

/// what kestreld was run for (the commands with no REST route)
#[derive(Clone, Debug)]
pub enum Run {
    InstallModel,
    CheckThenAdd(String),
    Check,
    Luck,
}

pub enum Msg {
    Reply(Reply),
    Event(Value),
    Log(String),
    StreamEnded,
    Ran(Run, i32, String),
}

pub struct Client {
    pub port: u16,
    pub online: bool,
    pub starting: bool,
    pub tx: Sender<Msg>,
    pub rx: Receiver<Msg>,
    ctx: eframe::egui::Context,
    child: Option<Child>,
    streaming: bool,
    /// the newest event number seen (-1 before any): a reconnect resumes after it, so nothing between is lost
    seq: Arc<AtomicI64>,
    health_in_flight: bool,
    last_poll: Option<Instant>,
    restart: Option<Restart>,
}

/// a restart: the old server is stopped on its own port, then one is started on the port the settings now name
struct Restart {
    next: u16,
    at: Instant,
    switched: bool,
    tries: u32,
}

impl Client {
    pub fn new(ctx: eframe::egui::Context) -> Client {
        let (tx, rx) = channel();
        let port = read_settings()
            .get("port")
            .and_then(Value::as_u64)
            .unwrap_or(8790) as u16;
        Client {
            port,
            online: false,
            starting: false,
            tx,
            rx,
            ctx,
            child: None,
            streaming: false,
            seq: Arc::new(AtomicI64::new(-1)),
            health_in_flight: false,
            last_poll: None,
            restart: None,
        }
    }

    pub fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn owned(&mut self) -> bool {
        self.child
            .as_mut()
            .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }

    fn send(&self, method: &'static str, path: String, body: Option<Value>, tag: Tag) {
        let (tx, ctx, port, origin) = (self.tx.clone(), self.ctx.clone(), self.port, self.base());
        std::thread::spawn(move || {
            let bytes = body.map(|b| b.to_string().into_bytes());
            // the server takes writes only from its own origin
            let r = http::request(
                port,
                method,
                &path,
                &[("Origin", &origin)],
                bytes.as_deref().map(|b| (b, "application/json")),
                (Duration::from_secs(2), Duration::from_secs(30)),
                None,
            );
            let reply = match r {
                Err(e) => Reply {
                    tag,
                    status: 0,
                    body: Value::Null,
                    err: e,
                },
                Ok((status, b)) => {
                    let body: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
                    let err = if status >= 400 {
                        body.get("error")
                            .and_then(Value::as_str)
                            .map_or(format!("HTTP {status}"), String::from)
                    } else {
                        String::new()
                    };
                    Reply {
                        tag,
                        status,
                        body,
                        err,
                    }
                }
            };
            let _ = tx.send(Msg::Reply(reply));
            ctx.request_repaint();
        });
    }

    pub fn get(&self, path: impl Into<String>, tag: Tag) {
        self.send("GET", path.into(), None, tag);
    }

    pub fn post(&self, path: impl Into<String>, body: Value, tag: Tag) {
        self.send("POST", path.into(), Some(body), tag);
    }

    pub fn del(&self, path: impl Into<String>, tag: Tag) {
        self.send("DELETE", path.into(), None, tag);
    }

    pub fn poll(&mut self) {
        if !self.health_in_flight {
            self.health_in_flight = true;
            self.get("/v1/health", Tag::Health);
        }
    }

    /// every frame: the health check every 2 s, the child's exit, a restart's next step
    pub fn tick(&mut self) {
        let now = Instant::now();
        if self
            .last_poll
            .is_none_or(|t| now - t >= Duration::from_secs(2))
        {
            self.last_poll = Some(now);
            self.poll();
        }
        self.reap();
        if let Some(r) = self.restart.as_mut() {
            if now >= r.at {
                if !r.switched {
                    r.switched = true;
                    self.port = r.next;
                    r.at = now + Duration::from_millis(250);
                    self.poll();
                } else if (!self
                    .child
                    .as_mut()
                    .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
                    && !self.online)
                    || r.tries >= 20
                {
                    self.restart = None;
                    self.ensure_server();
                } else {
                    r.tries += 1;
                    r.at = now + Duration::from_millis(250);
                }
            }
        }
        self.ctx
            .request_repaint_after(Duration::from_millis(if self.restart.is_some() {
                250
            } else {
                2000
            }));
    }

    /// the health check's answer: whether the server is up, and if it just changed
    pub fn on_health(&mut self, r: &Reply) -> Option<bool> {
        self.health_in_flight = false;
        let up = r.status == 200 && r.body.get("ok").and_then(Value::as_bool) == Some(true);
        if up {
            self.starting = false;
            self.listen();
        }
        if up != self.online {
            self.online = up;
            return Some(up);
        }
        None
    }

    pub fn stream_ended(&mut self) {
        self.streaming = false; // reconnected by the next health check
    }

    /// the live events (server-sent events), one JSON object per "data:" line
    fn listen(&mut self) {
        if self.streaming {
            return;
        }
        self.streaming = true;
        let (tx, ctx, port) = (self.tx.clone(), self.ctx.clone(), self.port);
        let seq = self.seq.clone();
        let path = match seq.load(Ordering::Relaxed) {
            n if n >= 0 => format!("/v1/events?from={n}"),
            _ => "/v1/events".to_string(),
        };
        std::thread::spawn(move || {
            let mut buf: Vec<u8> = vec![];
            let mut on_chunk = |c: &[u8]| -> bool {
                buf.extend_from_slice(c);
                while let Some(k) = buf.windows(2).position(|w| w == b"\n\n") {
                    let block: Vec<u8> = buf.drain(..k + 2).collect();
                    let text = String::from_utf8_lossy(&block[..k]);
                    if let Some(n) = text
                        .lines()
                        .find_map(|l| l.strip_prefix("id: "))
                        .and_then(|n| n.trim().parse::<i64>().ok())
                    {
                        seq.store(n, Ordering::Relaxed);
                    }
                    if let Some(p) = text.find("data: ") {
                        if let Ok(v @ Value::Object(_)) =
                            serde_json::from_str::<Value>(&text[p + 6..])
                        {
                            if tx.send(Msg::Event(v)).is_err() {
                                return false;
                            }
                            ctx.request_repaint();
                        }
                    }
                }
                true
            };
            let _ = http::request(
                port,
                "GET",
                &path,
                &[],
                None,
                (Duration::from_secs(2), Duration::from_secs(60)),
                Some(&mut on_chunk),
            );
            let _ = tx.send(Msg::StreamEnded);
            ctx.request_repaint();
        });
    }

    fn log(&self, line: String) {
        let _ = self.tx.send(Msg::Log(line));
        self.ctx.request_repaint();
    }

    /// the server: one already running is used; otherwise the app starts `kestreld start` and owns it
    pub fn ensure_server(&mut self) {
        if self.online || self.starting || self.owned() {
            return;
        }
        self.starting = true;
        let path = kestreld_path();
        self.log(format!("starting {} start", path.display()));
        match Command::new(&path)
            .arg("start")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(mut child) => {
                for out in [
                    child
                        .stdout
                        .take()
                        .map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
                    child
                        .stderr
                        .take()
                        .map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
                ]
                .into_iter()
                .flatten()
                {
                    let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
                    std::thread::spawn(move || {
                        for line in BufReader::new(out).lines().map_while(Result::ok) {
                            if !line.is_empty() && tx.send(Msg::Log(line)).is_err() {
                                return;
                            }
                            ctx.request_repaint();
                        }
                    });
                }
                self.child = Some(child);
            }
            Err(e) => {
                self.log(format!("could not start kestreld: {e}"));
                self.starting = false;
            }
        }
    }

    /// the child's exit, once: logged, and the server checked again
    pub fn reap(&mut self) {
        if let Some(c) = self.child.as_mut() {
            if let Ok(Some(st)) = c.try_wait() {
                self.log(format!(
                    "kestreld stopped (exit {})",
                    st.code().unwrap_or(-1)
                ));
                self.child = None;
                self.starting = false;
                self.poll();
            }
        }
    }

    pub fn shutdown(&mut self) {
        self.post("/v1/admin/shutdown", json!({}), Tag::Shutdown);
        self.last_poll = Some(Instant::now() - Duration::from_millis(1200)); // checked again 800 ms on
    }

    pub fn restart_server(&mut self) {
        let next = read_settings()
            .get("port")
            .and_then(Value::as_u64)
            .unwrap_or(8790) as u16;
        self.shutdown();
        self.restart = Some(Restart {
            next,
            at: Instant::now() + Duration::from_millis(800),
            switched: false,
            tries: 0,
        });
    }

    /// on closing the app: a server it started stops with it (SIGTERM, then a kill after 3 s)
    pub fn stop_owned(&mut self) {
        let Some(mut c) = self.child.take() else {
            return;
        };
        #[cfg(unix)]
        {
            extern "C" {
                fn kill(pid: i32, sig: i32) -> i32;
            }
            // SAFETY: a signal to our own child's process id
            unsafe { kill(c.id() as i32, 15) };
            for _ in 0..30 {
                if matches!(c.try_wait(), Ok(Some(_))) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        let _ = c.kill();
        let _ = c.wait();
    }

    /// kestreld for the commands with no REST route (models install, check, luck): its output when it ends
    pub fn run_kestreld(&self, args: Vec<String>, what: Run) {
        self.log(format!("kestreld {}", args.join(" ")));
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let (code, text) = match Command::new(kestreld_path()).args(&args).output() {
                Ok(o) => (
                    o.status.code().unwrap_or(-1),
                    String::from_utf8_lossy(&o.stdout).into_owned()
                        + &String::from_utf8_lossy(&o.stderr),
                ),
                Err(e) => (-1, format!("could not run kestreld: {e}")),
            };
            let _ = tx.send(Msg::Ran(what, code, text));
            ctx.request_repaint();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_save_whole_and_read_back_with_the_folders() {
        // the only test that sets the environment: the folders all follow XDG_CONFIG_HOME and XDG_DATA_HOME
        let root =
            std::env::temp_dir().join(format!("kestrel-app-settings-{}", std::process::id()));
        std::env::set_var("XDG_CONFIG_HOME", root.join("c"));
        std::env::set_var("XDG_DATA_HOME", root.join("d"));
        assert!(read_settings().is_empty()); // no file yet
        assert_eq!(
            sessions_dir(),
            format!("{}/kestrel/sessions", root.join("d").display())
        );
        let mut s = Map::new();
        s.insert("port".into(), json!(18000));
        s.insert("sessions_dir".into(), json!("/elsewhere"));
        write_settings(&s).unwrap();
        assert_eq!(read_settings(), s);
        assert!(!std::path::Path::new(&format!("{}.tmp", settings_path())).exists()); // renamed into place
        assert_eq!(sessions_dir(), "/elsewhere");
        assert_eq!(
            connectors_dir(),
            format!("{}/kestrel/connectors", root.join("c").display())
        );
        assert_eq!(
            models_dir(),
            format!("{}/kestrel/models", root.join("d").display())
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
