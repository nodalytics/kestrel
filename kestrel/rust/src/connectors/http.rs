//! A small HTTP/1.1 server and client, for the REST API and its gateway. The server follows cpp-httplib 0.18.3 (what
//! the C++ serves with) where a client can see it: the path is URL-decoded before routing, query parameters keep the
//! first of a repeated key, a pre-routing check sees every request, mounted folders answer GET and HEAD before any
//! route, an unmatched request is a 404 with an empty body, and connections are kept alive (5 requests, 5 seconds).
//! A response can be streamed: each piece goes out as one chunk at once (server-sent events).

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub struct Request {
    pub method: String,
    /// the path, URL-decoded (no query)
    pub path: String,
    pub params: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// "127.0.0.1", "::1", ...
    pub remote_addr: String,
    /// a route's captures, [0] the whole path
    pub matches: Vec<String>,
}

impl Request {
    pub fn header(&self, k: &str) -> String {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    }
    pub fn has_header(&self, k: &str) -> bool {
        self.headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(k))
    }
    pub fn param(&self, k: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    }
    pub fn has_param(&self, k: &str) -> bool {
        self.param(k).is_some()
    }
    pub fn body_str(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// what a streamed response sends next: Some(bytes) a chunk, None the end
pub type Stream = Box<dyn FnMut() -> Option<Vec<u8>> + Send>;

pub struct Response {
    pub status: i32,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub content_type: String,
    pub stream: Option<Stream>,
}

impl Default for Response {
    fn default() -> Self {
        Response {
            status: -1,
            headers: vec![],
            body: vec![],
            content_type: String::new(),
            stream: None,
        }
    }
}

impl Response {
    pub fn set_content(&mut self, body: impl Into<Vec<u8>>, content_type: &str) {
        self.body = body.into();
        self.content_type = content_type.to_string();
    }
    pub fn set_header(&mut self, k: &str, v: &str) {
        self.headers.push((k.to_string(), v.to_string()));
    }
    /// as httplib's set_redirect: 302 unless given, with Location
    pub fn set_redirect(&mut self, url: &str, status: i32) {
        self.set_header("Location", url);
        self.status = status;
    }
}

/// the pre-routing check: true when it answered the request itself
pub type PreRouting = Box<dyn Fn(&Request, &mut Response) -> bool + Send + Sync>;
pub type Handler = Box<dyn Fn(&mut Request, &mut Response) + Send + Sync>;

struct Route {
    method: &'static str,
    /// a literal path, or a pattern with one capture: prefix, a character class, suffix
    pattern: Pattern,
    handler: Handler,
}

enum Pattern {
    Exact(String),
    /// prefix (capture: chars matching `ok`, between min and max of them) suffix
    Capture {
        prefix: String,
        ok: fn(char) -> bool,
        min: usize,
        max: usize,
        suffix: String,
    },
}

impl Pattern {
    fn matches(&self, path: &str) -> Option<Vec<String>> {
        match self {
            Pattern::Exact(p) => (p == path).then(|| vec![path.to_string()]),
            Pattern::Capture {
                prefix,
                ok,
                min,
                max,
                suffix,
            } => {
                let rest = path
                    .strip_prefix(prefix.as_str())?
                    .strip_suffix(suffix.as_str())?;
                let n = rest.chars().count();
                (n >= *min && n <= *max && rest.chars().all(ok))
                    .then(|| vec![path.to_string(), rest.to_string()])
            }
        }
    }
}

pub struct Server {
    routes: Vec<Route>,
    mounts: Vec<(String, String)>,
    pre: Option<PreRouting>,
    stop: Arc<AtomicBool>,
    addr: Mutex<Option<std::net::SocketAddr>>,
}

impl Default for Server {
    fn default() -> Self {
        Server::new()
    }
}

impl Server {
    pub fn new() -> Server {
        Server {
            routes: vec![],
            mounts: vec![],
            pre: None,
            stop: Arc::new(AtomicBool::new(false)),
            addr: Mutex::new(None),
        }
    }
    pub fn route(&mut self, method: &'static str, path: &str, h: Handler) {
        self.routes.push(Route {
            method,
            pattern: Pattern::Exact(path.to_string()),
            handler: h,
        });
    }
    /// prefix(capture)suffix: the capture is min..=max characters, each passing ok
    pub fn route_capture(
        &mut self,
        method: &'static str,
        prefix: &str,
        ok: fn(char) -> bool,
        (min, max): (usize, usize),
        suffix: &str,
        h: Handler,
    ) {
        let pattern = Pattern::Capture {
            prefix: prefix.into(),
            ok,
            min,
            max,
            suffix: suffix.into(),
        };
        self.routes.push(Route {
            method,
            pattern,
            handler: h,
        });
    }
    pub fn mount(&mut self, mount_point: &str, dir: &str) {
        self.mounts.push((mount_point.to_string(), dir.to_string()));
    }
    pub fn pre_routing(&mut self, p: PreRouting) {
        self.pre = Some(p);
    }
    /// a handle that stops listen() from another thread
    pub fn stopper(&self) -> Stopper {
        Stopper {
            stop: self.stop.clone(),
            addr: *self.addr.lock().unwrap_or_else(|e| e.into_inner()),
        }
    }

    pub fn bind(&self, host: &str, port: u16) -> Result<TcpListener, String> {
        let l = TcpListener::bind((host, port)).map_err(|e| e.to_string())?;
        *self.addr.lock().unwrap_or_else(|e| e.into_inner()) = l.local_addr().ok();
        Ok(l)
    }

    /// serves until stopped, 16 connections at a time (httplib's thread pool); true when it stopped cleanly
    pub fn listen(self: Arc<Self>, l: TcpListener) -> bool {
        let queue: Arc<(Mutex<VecDeque<TcpStream>>, Condvar)> = Arc::default();
        let mut workers = vec![];
        for _ in 0..16 {
            let (q, srv) = (queue.clone(), self.clone());
            workers.push(std::thread::spawn(move || loop {
                let c = {
                    let (m, cv) = &*q;
                    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if let Some(c) = g.pop_front() {
                            break Some(c);
                        }
                        if srv.stop.load(Ordering::Relaxed) {
                            break None;
                        }
                        g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
                    }
                };
                match c {
                    Some(c) => srv.connection(c),
                    None => return,
                }
            }));
        }
        for c in l.incoming() {
            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            if let Ok(c) = c {
                let (m, cv) = &*queue;
                m.lock().unwrap_or_else(|e| e.into_inner()).push_back(c);
                cv.notify_one();
            }
        }
        queue.1.notify_all();
        for w in workers {
            let _ = w.join();
        }
        true
    }

    fn connection(&self, c: TcpStream) {
        let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = c.set_write_timeout(Some(Duration::from_secs(5)));
        let _ = c.set_nodelay(true);
        let remote = match c.peer_addr() {
            Ok(a) => a.ip().to_string(),
            Err(_) => return,
        };
        let Ok(w) = c.try_clone() else { return };
        let mut r = BufReader::new(c);
        let mut w = w;
        for count in (0..5).rev() {
            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            let Some(mut req) = read_request(&mut r, &mut w, &remote) else {
                break;
            };
            let mut close = count == 0 || req.header("Connection").eq_ignore_ascii_case("close");
            let mut res = Response::default();
            // as httplib: the security check and the files before the body is read, so a refused request's body never
            // is (its connection closes instead, the body unread)
            if self.before_body(&mut req, &mut res) {
                close |= has_body(&req.headers);
            } else {
                match read_body(&mut r, &req.headers) {
                    Ok(b) => {
                        req.body = b;
                        self.routes(&mut req, &mut res);
                    }
                    Err(0) => break,
                    Err(status) => {
                        res.status = status;
                        close = true;
                    }
                }
            }
            if res.status == -1 {
                res.status = 404;
            }
            if !write_response(&mut w, &req, res, close) || close {
                break;
            }
        }
        let _ = w.shutdown(Shutdown::Both);
    }

    /// the pre-routing check, then the files: true when either answered
    fn before_body(&self, req: &mut Request, res: &mut Response) -> bool {
        if let Some(pre) = &self.pre {
            if pre(req, res) {
                return true;
            }
        }
        (req.method == "GET" || req.method == "HEAD") && self.file(req, res)
    }

    fn routes(&self, req: &mut Request, res: &mut Response) {
        let method = if req.method == "HEAD" {
            "GET"
        } else {
            req.method.as_str()
        };
        for r in &self.routes {
            if r.method != method {
                continue;
            }
            if let Some(m) = r.pattern.matches(&req.path) {
                req.matches = m;
                (r.handler)(req, res);
                if res.status == -1 {
                    res.status = 200;
                }
                return;
            }
        }
    }

    // httplib's handle_file_request
    fn file(&self, req: &Request, res: &mut Response) -> bool {
        for (mount, dir) in &self.mounts {
            let Some(rest) = req.path.strip_prefix(mount.as_str()) else {
                continue;
            };
            let sub = format!("/{rest}");
            if !valid_path(&sub) {
                continue;
            }
            let mut path = format!("{dir}{sub}");
            if path.ends_with('/') {
                path.push_str("index.html");
            }
            let p = Path::new(&path);
            if p.is_dir() {
                res.set_redirect(&format!("{sub}/"), 301);
                return true;
            }
            if p.is_file() {
                let Ok(body) = std::fs::read(p) else {
                    return false;
                };
                res.set_content(body, content_type(&path));
                res.status = 200;
                return true;
            }
        }
        false
    }
}

pub struct Stopper {
    stop: Arc<AtomicBool>,
    addr: Option<std::net::SocketAddr>,
}

impl Stopper {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(mut a) = self.addr {
            if a.ip().is_unspecified() {
                a.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
            }
            let _ = TcpStream::connect_timeout(&a, Duration::from_secs(1)); // wakes the accept loop
        }
    }
}

/// httplib's is_valid_path: no NUL or backslash, never above the root
fn valid_path(path: &str) -> bool {
    let mut level = 0usize;
    for comp in path.split('/').filter(|c| !c.is_empty()) {
        if comp.contains('\0') || comp.contains('\\') {
            return false;
        }
        match comp {
            "." => {}
            ".." => {
                if level == 0 {
                    return false;
                }
                level -= 1;
            }
            _ => level += 1,
        }
    }
    true
}

/// httplib's find_content_type
fn content_type(path: &str) -> &'static str {
    let ext = match path.rfind('.') {
        Some(k) if !path[k + 1..].contains('/') => &path[k + 1..],
        _ => "",
    };
    match ext {
        "css" => "text/css",
        "csv" => "text/csv",
        "htm" | "html" => "text/html",
        "js" | "mjs" => "text/javascript",
        "txt" => "text/plain",
        "vtt" => "text/vtt",
        "apng" => "image/apng",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "gif" => "image/gif",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "tif" | "tiff" => "image/tiff",
        "jpg" | "jpeg" => "image/jpeg",
        "mp4" => "video/mp4",
        "mpeg" => "video/mpeg",
        "webm" => "video/webm",
        "mp3" => "audio/mp3",
        "mpga" => "audio/mpeg",
        "weba" => "audio/webm",
        "wav" => "audio/wave",
        "otf" => "font/otf",
        "ttf" => "font/ttf",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "7z" => "application/x-7z-compressed",
        "atom" => "application/atom+xml",
        "pdf" => "application/pdf",
        "json" => "application/json",
        "rss" => "application/rss+xml",
        "tar" => "application/x-tar",
        "xht" | "xhtml" => "application/xhtml+xml",
        "xslt" => "application/xslt+xml",
        "xml" => "application/xml",
        "gz" => "application/gzip",
        "zip" => "application/zip",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn hex(b: u8) -> Option<u32> {
    (b as char).to_digit(16)
}

/// httplib's decode_url: %XX, %uXXXX (as UTF-8), and + as a space when asked
pub fn decode_url(s: &str, plus_to_space: bool) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = vec![];
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 1 < b.len() {
            if b[i + 1] == b'u' {
                let v = (i + 6 <= b.len())
                    .then(|| {
                        b[i + 2..i + 6]
                            .iter()
                            .try_fold(0u32, |a, &c| hex(c).map(|h| a * 16 + h))
                    })
                    .flatten();
                match v {
                    Some(v) => {
                        if let Some(ch) = char::from_u32(v) {
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        i += 6;
                        continue;
                    }
                    None => out.push(b[i]),
                }
            } else {
                let v = (i + 3 <= b.len())
                    .then(|| Some(hex(b[i + 1])? * 16 + hex(b[i + 2])?))
                    .flatten();
                match v {
                    Some(v) => {
                        out.push(v as u8);
                        i += 3;
                        continue;
                    }
                    None => out.push(b[i]),
                }
            }
        } else if plus_to_space && b[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(b[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// httplib's parse_query_text: a repeated "k=v" once, an empty key dropped
fn parse_query(q: &str) -> Vec<(String, String)> {
    let mut seen = std::collections::HashSet::new();
    let mut out = vec![];
    for kv in q.split('&') {
        if kv.is_empty() || !seen.insert(kv) {
            continue;
        }
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        if !k.is_empty() {
            out.push((decode_url(k, true), decode_url(v, true)));
        }
    }
    out
}

fn read_line(r: &mut impl BufRead) -> Option<String> {
    let mut line = Vec::new();
    let n = r.by_ref().take(8192).read_until(b'\n', &mut line).ok()?;
    if n == 0 || !line.ends_with(b"\n") {
        return None;
    }
    while line.last().is_some_and(|c| *c == b'\n' || *c == b'\r') {
        line.pop();
    }
    Some(String::from_utf8_lossy(&line).into_owned())
}

fn read_headers(r: &mut impl BufRead) -> Option<Vec<(String, String)>> {
    let mut headers = vec![];
    loop {
        let line = read_line(r)?;
        if line.is_empty() {
            return Some(headers);
        }
        let (k, v) = line.split_once(':')?;
        headers.push((k.trim().to_string(), v.trim().to_string()));
        if headers.len() > 100 {
            return None;
        }
    }
}

/// the largest request body read; past it, 413 (httplib's payload limit, set to the same in the C++)
pub const MAX_BODY: u64 = 16 << 20;

fn header<'a>(headers: &'a [(String, String)], k: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(k))
        .map(|(_, v)| v.as_str())
}

fn chunked(headers: &[(String, String)]) -> bool {
    header(headers, "Transfer-Encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked"))
}

/// Content-Length as strtoull reads it: leading spaces, a sign (a negative wraps), digits; 0 when there are none
fn content_length(headers: &[(String, String)]) -> u64 {
    let v = header(headers, "Content-Length").unwrap_or("").trim_start();
    let (neg, v) = match v.as_bytes().first() {
        Some(b'-') => (true, &v[1..]),
        Some(b'+') => (false, &v[1..]),
        _ => (false, v),
    };
    let digits = v.bytes().take_while(u8::is_ascii_digit);
    let n = digits.fold(0u64, |a, d| {
        a.checked_mul(10)
            .and_then(|a| a.checked_add((d - b'0') as u64))
            .unwrap_or(u64::MAX)
    });
    if neg {
        n.wrapping_neg()
    } else {
        n
    }
}

fn has_body(headers: &[(String, String)]) -> bool {
    chunked(headers) || content_length(headers) > 0
}

/// the body, read in pieces up to MAX_BODY; Err(413) past it, Err(400) for a malformed chunk, Err(0) when the
/// connection broke
fn read_body(r: &mut impl BufRead, headers: &[(String, String)]) -> Result<Vec<u8>, i32> {
    let mut body = vec![];
    if chunked(headers) {
        loop {
            let line = read_line(r).ok_or(0)?;
            let size = line.split(';').next().unwrap_or("").trim();
            let n = u64::from_str_radix(size, 16).map_err(|_| 400)?;
            if n == 0 {
                read_headers(r).ok_or(0)?; // trailers
                return Ok(body);
            }
            if n > MAX_BODY - body.len() as u64 {
                // the space left: a sum could wrap (body never exceeds MAX_BODY)
                return Err(413);
            }
            let got = r.by_ref().take(n).read_to_end(&mut body).map_err(|_| 0)?;
            if got as u64 != n {
                return Err(0);
            }
            read_line(r).ok_or(0)?;
        }
    }
    let n = content_length(headers);
    if n > MAX_BODY {
        return Err(413);
    }
    let got = r.by_ref().take(n).read_to_end(&mut body).map_err(|_| 0)?;
    if got as u64 != n {
        return Err(0);
    }
    Ok(body)
}

fn read_request(r: &mut impl BufRead, w: &mut impl Write, remote: &str) -> Option<Request> {
    let line = read_line(r)?;
    let mut parts = line.split(' ');
    let (method, target) = (parts.next()?.to_string(), parts.next()?.to_string());
    let headers = read_headers(r)?;
    let expects = headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("Expect") && v.eq_ignore_ascii_case("100-continue"));
    if expects {
        w.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").ok()?;
    }
    let target = target.split('#').next().unwrap_or("").to_string();
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    Some(Request {
        method,
        path: decode_url(path, false),
        params: parse_query(query),
        headers,
        body: vec![],
        remote_addr: remote.to_string(),
        matches: vec![],
    })
}

fn reason(status: i32) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        301 => "Moved Permanently",
        302 => "Found",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        _ => "",
    }
}

fn write_response(w: &mut impl Write, req: &Request, mut res: Response, close: bool) -> bool {
    let mut head = format!("HTTP/1.1 {} {}\r\n", res.status, reason(res.status));
    head += if close {
        "Connection: close\r\n"
    } else {
        "Connection: Keep-Alive\r\nKeep-Alive: timeout=5, max=5\r\n"
    };
    if !res.content_type.is_empty() {
        head += &format!("Content-Type: {}\r\n", res.content_type);
    }
    for (k, v) in &res.headers {
        head += &format!("{k}: {v}\r\n");
    }
    let head_only = req.method == "HEAD";
    if let Some(mut s) = res.stream.take() {
        head += "Transfer-Encoding: chunked\r\n\r\n";
        if w.write_all(head.as_bytes())
            .and_then(|_| w.flush())
            .is_err()
        {
            return false;
        }
        while let Some(chunk) = s() {
            if chunk.is_empty() {
                continue;
            }
            let mut out = format!("{:x}\r\n", chunk.len()).into_bytes();
            out.extend_from_slice(&chunk);
            out.extend_from_slice(b"\r\n");
            if w.write_all(&out).and_then(|_| w.flush()).is_err() {
                return false;
            }
        }
        return w.write_all(b"0\r\n\r\n").and_then(|_| w.flush()).is_ok();
    }
    head += &format!("Content-Length: {}\r\n\r\n", res.body.len());
    let mut out = head.into_bytes();
    if !head_only {
        out.extend_from_slice(&res.body);
    }
    w.write_all(&out).and_then(|_| w.flush()).is_ok()
}

// ---- the client: one request to 127.0.0.1 ----

/// sees a response body as it arrives; false stops reading
pub type OnChunk<'a> = &'a mut dyn FnMut(&[u8]) -> bool;

/// a request to 127.0.0.1:port, with (connect, read) timeouts; (status, body). on_chunk, when given, sees the body as it arrives and returns false to
/// stop reading (server-sent events)
pub fn request(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<(&[u8], &str)>,
    (connect_timeout, read_timeout): (Duration, Duration),
    mut on_chunk: Option<OnChunk>,
) -> Result<(i32, Vec<u8>), String> {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let c = TcpStream::connect_timeout(&addr, connect_timeout).map_err(|e| e.to_string())?;
    let _ = c.set_read_timeout(Some(read_timeout));
    let _ = c.set_nodelay(true);
    let mut w = c.try_clone().map_err(|e| e.to_string())?;
    let mut head =
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    for (k, v) in headers {
        head += &format!("{k}: {v}\r\n");
    }
    match body {
        Some((b, ct)) => {
            head += &format!("Content-Type: {ct}\r\nContent-Length: {}\r\n\r\n", b.len())
        }
        None => head += "\r\n",
    }
    let mut out = head.into_bytes();
    if let Some((b, _)) = body {
        out.extend_from_slice(b);
    }
    w.write_all(&out).map_err(|e| e.to_string())?;
    let mut r = BufReader::new(c);
    let status_line = read_line(&mut r).ok_or("no response")?;
    let status: i32 = status_line
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or("bad status line")?;
    let hs = read_headers(&mut r).ok_or("bad headers")?;
    let get = |k: &str| {
        hs.iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.clone())
    };
    let chunked = get("Transfer-Encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked"));
    let mut body = vec![];
    if method == "HEAD" {
        return Ok((status, body));
    }
    if chunked {
        loop {
            let line = read_line(&mut r).ok_or("connection closed")?;
            let n = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
                .map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            let mut chunk = vec![0u8; n];
            r.read_exact(&mut chunk).map_err(|e| e.to_string())?;
            read_line(&mut r);
            match on_chunk.as_deref_mut() {
                Some(f) => {
                    if !f(&chunk) {
                        return Ok((status, body));
                    }
                }
                None => body.extend_from_slice(&chunk),
            }
        }
    } else if let Some(n) = get("Content-Length").and_then(|v| v.parse::<usize>().ok()) {
        body.resize(n, 0);
        r.read_exact(&mut body).map_err(|e| e.to_string())?;
    } else {
        r.read_to_end(&mut body).map_err(|e| e.to_string())?;
    }
    if let Some(f) = on_chunk {
        f(&body);
    }
    Ok((status, body))
}
