//! `kestreld serve` and `kestreld mcp` in Rust, for comparing the servers with the C++: the same options, folders and
//! access token file.
//!   serve_check serve [--port N] [--pack DIR] [--connectors DIR]... [--web DIR] [--assets DIR] [--out DIR]
//!                     [--models DIR]... [--lan on|off] [--ws-port N] [--tcp-port N] [--db FILE|off] ... (as kestreld)
//!   serve_check mcp [--port N]

use std::path::PathBuf;
use std::time::Duration;

use kestrel::connectors::gateway::mcp_stdio;
use kestrel::connectors::server::{running, serve, ServeOptions, VERSION};
use kestrel::core::models::default_models_dir;

/// an environment variable that is unset or empty (the XDG spec treats both alike)
fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn home() -> String {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into())
}

fn config_dir() -> String {
    env("XDG_CONFIG_HOME").map_or_else(
        || format!("{}/.config/kestrel", home()),
        |x| format!("{x}/kestrel"),
    )
}

fn default_dir() -> String {
    format!("{}/connectors", config_dir())
}

fn usage() -> i32 {
    eprintln!("usage: serve_check serve [options as kestreld serve] | serve_check mcp [--port N]");
    2
}

fn int(v: &str) -> Result<i64, String> {
    v.trim().parse().map_err(|_| "stoi".to_string())
}

fn serve_command(args: &[String]) -> Result<i32, String> {
    let mut o = ServeOptions {
        pack: "blueprint/pack".into(),
        lan: true,
        ..Default::default()
    };
    let mut k = 2;
    while k + 1 < args.len() {
        let (a, v) = (args[k].as_str(), args[k + 1].clone());
        let on = v == "on" || v == "1" || v == "true";
        match a {
            "--port" => o.port = int(&v)? as u16,
            "--pack" => o.pack = v,
            "--connectors" => o.connectors.push(v),
            "--web" => o.web = v,
            "--assets" => o.assets = v,
            "--out" => o.out = v,
            "--models" => o.extra_models.push(v),
            "--resolve-iters" => o.resolve_iters = int(&v)? as i32,
            "--resolve-floor" => o.resolve_floor = on,
            "--search-samples" => o.search_samples = (int(&v)? as i32).clamp(1024, 4096),
            "--texassolver" => o.ts_bin = v,
            "--texassolver-resources" => o.ts_resources = v,
            "--lan" => o.lan = on,
            "--ws-port" => o.ws_port = int(&v)? as u16,
            "--default-model" => o.nine_max_default = v,
            "--salt" => o.salt = Some(v.parse().map_err(|_| "stoull".to_string())?),
            "--tcp-port" => o.tcp_port = int(&v)? as u16,
            "--db" => o.db = if v == "off" { String::new() } else { v },
            "--public-host" => o.public_hosts.push(v),
            "--connector-edits" => {
                if v != "local" && v != "token" {
                    return Ok(usage());
                }
                o.remote_connector_edits = v == "token";
            }
            "--config" => o.token_file = format!("{v}/token"),
            _ => return Ok(usage()),
        }
        k += 2;
    }
    o.connectors.push(default_dir());
    o.connectors_mine = default_dir();
    if o.token_file.is_empty() {
        o.token_file = format!("{}/token", config_dir());
    }
    if let Ok(ph) = std::env::var("KESTREL_PUBLIC_HOSTS") {
        o.public_hosts
            .extend(ph.split(',').filter(|s| !s.is_empty()).map(String::from));
    }
    serve(&o)
}

/// a double-click's options: everything beside the program (bin/ and share/kestrel/) and in the user's folders
fn defaults() -> ServeOptions {
    let exe = std::env::current_exe().unwrap_or_default();
    let share: PathBuf = exe
        .parent()
        .and_then(|p| p.parent())
        .unwrap_or(std::path::Path::new(""))
        .join("share/kestrel");
    let data = env("XDG_DATA_HOME").map_or_else(
        || format!("{}/.local/share/kestrel", home()),
        |x| format!("{x}/kestrel"),
    );
    let s = |p: &str| share.join(p).to_string_lossy().into_owned();
    ServeOptions {
        web: s("web"),
        assets: s("assets"),
        connectors: vec![s("connectors"), default_dir()],
        connectors_mine: default_dir(),
        models: default_models_dir(),
        extra_models: vec![s("models"), s("models/ninemax")],
        out: format!("{data}/sessions"),
        db: format!("{data}/kestrel.db"),
        pack: std::env::var("KESTREL_PACK").unwrap_or_else(|_| {
            if share.join("pack/tree.tsv").exists() {
                s("pack")
            } else {
                format!("{data}/pack")
            }
        }),
        ts_bin: std::env::var("TEXASSOLVER_BIN").unwrap_or_default(),
        ts_resources: std::env::var("TEXASSOLVER_RESOURCES").unwrap_or_default(),
        token_file: format!("{}/token", config_dir()),
        open_browser: true,
        lan: true,
        ..Default::default()
    }
}

fn mcp_command(args: &[String]) -> Result<i32, String> {
    let mut o = defaults();
    let mut k = 2;
    while k + 1 < args.len() {
        if args[k] == "--port" {
            o.port = int(&args[k + 1])? as u16;
        }
        k += 2;
    }
    if !running(o.port) {
        o.quiet = true;
        o.open_browser = false;
        o.lan = false; // a background server for an MCP client never listens on the network
        let o2 = o.clone();
        std::thread::spawn(move || {
            if let Err(e) = serve(&o2) {
                eprintln!("kestreld: {e}");
            }
        });
        for _ in 0..100 {
            if running(o.port) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    Ok(mcp_stdio(o.port, VERSION))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let r = match args.get(1).map(String::as_str) {
        Some("serve") => serve_command(&args),
        Some("mcp") => mcp_command(&args),
        _ => Ok(usage()),
    };
    match r {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("kestreld: {e}");
            std::process::exit(1);
        }
    }
}
