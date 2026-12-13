// SPDX-License-Identifier: Apache-2.0
//! `core/mmserve.py`: foreground, loopback-only hosting of cached monitoring data (MONITORING.md). No collection or
//! control endpoints, no writes, no subprocesses, no outbound requests.
//!
//! The request handling follows Python's `http.server.BaseHTTPRequestHandler` (protocol HTTP/1.0, one request per
//! connection) as `mmserve.Handler` uses it: the same status lines, headers, bodies and refusals.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use mm_base::settings::SettingsFile;
use mm_base::{MmError, Settings, pyjson};
use serde_json::{Map, Value};

use crate::fleet::{self, MachineConfig};
use crate::prometheus::{self, mapping};
use crate::storage_fleet;

/// The default port.
pub const PORT: u16 = 9877;
/// The most connections handled at once; more are closed at once.
pub const CONNECTIONS: usize = 4;
/// The socket timeout of one connection (each read and write).
pub const TIMEOUT_S: f64 = 3.0;
/// The wall deadline of one connection.
pub const CONNECTION_WALL_S: f64 = 10.0;
/// The largest response body.
pub const RESPONSE_BYTES: usize = 16 << 20;
/// The /metrics content type.
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";
/// The readings /status.json publishes.
pub const READINGS: [&str; 12] = [
    "free_pct",
    "swap_used_mb",
    "swap_total_mb",
    "comp_mb",
    "pressure",
    "seg_pct",
    "load1",
    "load5",
    "sys_pct",
    "cpu_pct",
    "psi_some_pct",
    "psi_full_pct",
];
const STATUS_KEYS: [&str; 13] = [
    "kind",
    "schema_version",
    "machine_id",
    "time",
    "state",
    "mode",
    "slots",
    "slots_would",
    "busy",
    "waiting",
    "calls",
    "disk_gb",
    "idle_minutes",
];
const FACT_KEYS: [&str; 5] = ["cores", "p_cores", "e_cores", "ram_mb", "disk_gb_total"];
const PATHS: [&str; 4] = ["/metrics", "/status.json", "/storage.json", "/-/healthy"];
const METHODS: [&str; 7] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];
/// `request_queue_size`: the listen backlog, as Python's server uses it.
pub const BACKLOG: i32 = 4;

/// `settings()`: like `mm metrics`, never save settings or change their last-good file on a read; the defaults
/// when no settings can be read.
pub fn settings() -> Settings {
    let loaded = SettingsFile::new(None, None)
        .ok()
        .and_then(|mut f| f.peek().cloned());
    loaded.unwrap_or_else(|| {
        Settings::from_flat(mm_base::settings::resolve(&mm_base::settings::defaults()))
            .unwrap_or_else(|_| Settings::defaults())
    })
}

/// `public_status(profile, s, now)`: a small field allowlist of status.json in `data`, validated as a peer would
/// (never reason text, heartbeat notes, arbitrary keys or raw files); None when unavailable.
pub fn public_status(
    profile: &Map<String, Value>,
    data: &std::path::Path,
    s: &Settings,
    now: f64,
) -> Option<Value> {
    let doc = prometheus::read_snapshot(&data.join("status.json"), prometheus::STATUS_BYTES)?;
    let ident = mm_base::profile::machine_id(Some(profile));
    if !prometheus::valid_status(&doc, &ident) {
        return None;
    }
    let mut out = Map::new();
    for k in STATUS_KEYS {
        if let Some(v) = doc.get(k) {
            out.insert(k.into(), v.clone());
        }
    }
    let pick = |key: &str, keys: &[&str]| -> Value {
        Value::Object(
            mapping(doc.get(key))
                .into_iter()
                .filter(|(k, _)| keys.contains(&k.as_str()))
                .collect(),
        )
    };
    out.insert("readings".into(), pick("readings", &READINGS));
    out.insert("facts".into(), pick("facts", &FACT_KEYS));
    out.insert(
        "alerts".into(),
        pick("alerts", &["ACTION", "ATTENTION", "INFO"]),
    );
    let stale = s
        .get("other.status_fresh_s")
        .and_then(crate::json::number)?;
    let cfg = MachineConfig::for_status(&ident, "http://localhost/status.json", stale);
    fleet::validate_status(&Value::Object(out), &cfg, now).ok()
}

/// What the server publishes. [`Files`] reads the data folder; tests may supply their own.
pub trait Source: Send + Sync {
    /// The clock (`time.time()`).
    fn now(&self) -> f64 {
        mm_base::time::now()
    }
    /// The /metrics text (`mmprometheus.export`).
    fn metrics(&self, now: f64) -> Result<String, MmError>;
    /// The /status.json document (`public_status`), None when unavailable.
    fn status(&self, now: f64) -> Result<Option<Value>, MmError>;
    /// The /storage.json document (`mmstorage_fleet.local`), None when unavailable.
    fn storage(&self, now: f64) -> Result<Option<Value>, MmError>;
}

/// The files of one profile: the data folder (None: `mm_base::paths::data_dir()` at each request).
#[derive(Debug, Clone)]
pub struct Files {
    pub profile: Map<String, Value>,
    pub data: Option<PathBuf>,
}

impl Files {
    fn data(&self) -> Result<PathBuf, MmError> {
        match &self.data {
            Some(d) => Ok(d.clone()),
            None => mm_base::paths::data_dir(),
        }
    }
}

impl Source for Files {
    fn metrics(&self, now: f64) -> Result<String, MmError> {
        let data = self.data()?;
        prometheus::export(&self.profile, &data, &settings(), now).map(|(text, _)| text)
    }

    fn status(&self, now: f64) -> Result<Option<Value>, MmError> {
        let data = self.data()?;
        Ok(public_status(&self.profile, &data, &settings(), now))
    }

    fn storage(&self, now: f64) -> Result<Option<Value>, MmError> {
        let data = self.data()?;
        Ok(storage_fleet::local(&self.profile, &data, now))
    }
}

/// A refused bind address or port (Python `ValueError`), or a failed bind (`OSError`).
#[derive(Debug)]
pub enum ServeError {
    Invalid,
    Io(std::io::Error),
}

impl std::fmt::Display for ServeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServeError::Invalid => f.write_str("invalid loopback address or port"),
            ServeError::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for ServeError {}

/// Stops a running [`Server::serve`] from another thread (or a signal handler thread).
#[derive(Debug, Clone)]
pub struct Stopper {
    stop: Arc<AtomicBool>,
    addr: SocketAddr,
}

impl Stopper {
    /// Ask the server to stop; it finishes the connections it holds.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        // wake the blocking accept
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
    }
}

/// The loopback listener (`mmserve.Server`).
pub struct Server {
    listener: TcpListener,
    source: Arc<dyn Source>,
    free: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    /// The wall deadline of each connection (tests shorten it).
    pub wall: Duration,
    /// The socket timeout of each connection.
    pub timeout: Duration,
    /// Test seam: the GET /storage.json re-serialization bound (`mmstorage_fleet.SNAPSHOT_BYTES`, which the
    /// Python tests patch); [`storage_fleet::SNAPSHOT_BYTES`] by default.
    #[doc(hidden)]
    pub snapshot_bytes: usize,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("listener", &self.listener)
            .finish_non_exhaustive()
    }
}

impl Server {
    /// `Server(profile, bind, port)`: bind `127.0.0.1` or `::1` only, port 0..65535 (0: any free port).
    pub fn bind(source: Arc<dyn Source>, bind: &str, port: i64) -> Result<Server, ServeError> {
        if !matches!(bind, "127.0.0.1" | "::1") {
            return Err(ServeError::Invalid);
        }
        let port = u16::try_from(port).map_err(|_| ServeError::Invalid)?;
        let ip: std::net::IpAddr = bind.parse().map_err(|_| ServeError::Invalid)?;
        let listener = listen(SocketAddr::new(ip, port)).map_err(ServeError::Io)?;
        Ok(Server {
            listener,
            source,
            free: Arc::new(AtomicUsize::new(CONNECTIONS)),
            stop: Arc::new(AtomicBool::new(false)),
            threads: Mutex::new(Vec::new()),
            wall: Duration::from_secs_f64(CONNECTION_WALL_S),
            timeout: Duration::from_secs_f64(TIMEOUT_S),
            snapshot_bytes: storage_fleet::SNAPSHOT_BYTES,
        })
    }

    /// The bound port.
    pub fn port(&self) -> u16 {
        self.listener.local_addr().map(|a| a.port()).unwrap_or(0)
    }

    /// The number of free connection workers (`workers._value`).
    pub fn free_workers(&self) -> usize {
        self.free.load(Ordering::SeqCst)
    }

    /// A handle that stops [`Server::serve`].
    pub fn stopper(&self) -> Stopper {
        let addr = self
            .listener
            .local_addr()
            .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], 0)));
        Stopper {
            stop: Arc::clone(&self.stop),
            addr,
        }
    }

    /// Accept connections until stopped; then wait for the connection threads (`block_on_close`).
    pub fn serve(&self) {
        while !self.stop.load(Ordering::SeqCst) {
            let Ok((stream, _)) = self.listener.accept() else {
                continue;
            };
            if self.stop.load(Ordering::SeqCst) {
                break;
            }
            let _ = stream.set_read_timeout(Some(self.timeout));
            let _ = stream.set_write_timeout(Some(self.timeout));
            let took = self
                .free
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok();
            if !took {
                let _ = stream.shutdown(Shutdown::Write);
                continue;
            }
            let free = Arc::clone(&self.free);
            let source = Arc::clone(&self.source);
            let wall = self.wall;
            let snapshot_bytes = self.snapshot_bytes;
            let handle = std::thread::spawn(move || {
                connection(stream, source.as_ref(), wall, snapshot_bytes);
                free.fetch_add(1, Ordering::SeqCst);
            });
            if let Ok(mut threads) = self.threads.lock() {
                threads.retain(|t| !t.is_finished());
                threads.push(handle);
            }
        }
        let threads = match self.threads.lock() {
            Ok(mut t) => std::mem::take(&mut *t),
            Err(_) => Vec::new(),
        };
        for t in threads {
            let _ = t.join();
        }
    }
}

/// `socketserver.TCPServer` binding: a TCP socket (close-on-exec), SO_REUSEADDR (`allow_reuse_address`), bind,
/// listen with [`BACKLOG`].
fn listen(addr: SocketAddr) -> std::io::Result<TcpListener> {
    use rustix::net::{AddressFamily, SocketType};
    let family = if addr.is_ipv6() {
        AddressFamily::INET6
    } else {
        AddressFamily::INET
    };
    let fd = rustix::net::socket(family, SocketType::STREAM, None)?;
    rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC)?;
    rustix::net::sockopt::set_socket_reuseaddr(&fd, true)?;
    rustix::net::bind(&fd, &addr)?;
    rustix::net::listen(&fd, BACKLOG)?;
    Ok(TcpListener::from(fd))
}

/// `run(profile, bind, port)`: print `serve=ready bind=... port=...` to `out`, then serve until `stopper()` of the
/// server (given to `on_ready`) is called. The binary connects SIGINT/SIGTERM to that stopper. Returns 0.
pub fn run(
    source: Arc<dyn Source>,
    bind: &str,
    port: i64,
    out: &mut dyn Write,
    on_ready: &dyn Fn(Stopper),
) -> Result<i32, ServeError> {
    let server = Server::bind(source, bind, port)?;
    writeln!(out, "serve=ready bind={bind} port={}", server.port()).map_err(ServeError::Io)?;
    out.flush().map_err(ServeError::Io)?;
    on_ready(server.stopper());
    server.serve();
    Ok(0)
}

// ------------------------------------------------------------------------------------------------ one connection

/// Handle one connection under a wall deadline: socket timeouts alone reset on each byte; the deadline also stops
/// slow or dripping clients (both halves shut down).
fn connection(stream: TcpStream, source: &dyn Source, wall: Duration, snapshot_bytes: usize) {
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let watcher = stream.try_clone().ok().map(|guard| {
        std::thread::spawn(move || {
            if let Err(mpsc::RecvTimeoutError::Timeout) = done_rx.recv_timeout(wall) {
                let _ = guard.shutdown(Shutdown::Both);
            }
        })
    });
    if let Ok(reader) = stream.try_clone() {
        let mut handler = Handler {
            reader: BufReader::new(reader),
            writer: &stream,
            request_version: "HTTP/0.9".into(),
            command: None,
            requestline: String::new(),
            snapshot_bytes,
        };
        handler.handle(source);
    }
    // TCPServer.shutdown_request: shut down writes, then close
    let _ = stream.shutdown(Shutdown::Write);
    let _ = done_tx.send(());
    if let Some(w) = watcher {
        let _ = w.join();
    }
}

struct Handler<'a> {
    /// The /storage.json body bound.
    snapshot_bytes: usize,
    reader: BufReader<TcpStream>,
    writer: &'a TcpStream,
    request_version: String,
    /// None before the request line is read; "" after a too-long request line.
    command: Option<String>,
    requestline: String,
}

/// A request line or header line read with Python's `readline(limit)`.
enum Line {
    Bytes(Vec<u8>),
    Failed,
}

const MAX_LINE: usize = 65536;

fn latin1(b: &[u8]) -> String {
    b.iter().map(|c| char::from(*c)).collect()
}

fn phrase(code: u16) -> &'static str {
    match code {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        414 => "Request-URI Too Long",
        431 => "Request Header Fields Too Large",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        _ => "",
    }
}

/// `email.utils.formatdate(t, usegmt=True)`: `Thu, 06 Nov 2026 11:53:00 GMT` (years 0001..9999).
#[allow(clippy::arithmetic_side_effects)] // secs is clamped below, so no step can overflow an i64
pub fn http_date(t: f64) -> String {
    #[allow(clippy::cast_possible_truncation)]
    let secs = (t.floor() as i64).clamp(-62_135_596_800, 253_402_300_799);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // civil_from_days (H. Hinnant)
    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let weekday = (days.rem_euclid(7) + 4) % 7; // 1970-01-01 was a Thursday
    let wd = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let mo = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let wd = wd
        .get(usize::try_from(weekday).unwrap_or(0))
        .unwrap_or(&"Thu");
    let mo = mo
        .get(usize::try_from(month - 1).unwrap_or(0))
        .unwrap_or(&"Jan");
    format!("{wd}, {d:02} {mo} {year:04} {h:02}:{m:02}:{s:02} GMT")
}

/// `headerRE`: `^(From |[\041-\071\073-\176]*:|[\t ])`.
fn header_like(line: &str) -> bool {
    if line.starts_with("From ") || line.starts_with([' ', '\t']) {
        return true;
    }
    for c in line.chars() {
        if c == ':' {
            return true;
        }
        if !matches!(u32::from(c), 0x21..=0x39 | 0x3b..=0x7e) {
            return false;
        }
    }
    false
}

/// Split at `\r\n`, `\r` or `\n`, keeping each line end (`NLCRE_crack`).
fn split_lines_keep(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let b = text.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while let Some(&c) = b.get(i) {
        if c == b'\n' || c == b'\r' {
            let end = if c == b'\r' && b.get(i.saturating_add(1)) == Some(&b'\n') {
                i.saturating_add(2)
            } else {
                i.saturating_add(1)
            };
            out.push(text.get(start..end).unwrap_or(""));
            start = end;
            i = end;
        } else {
            i = i.saturating_add(1);
        }
    }
    if start < b.len() {
        out.push(text.get(start..).unwrap_or(""));
    }
    out
}

/// `http.client.parse_headers` + the compat32 email parser: (name, value) pairs as `get_all` sees them.
fn parse_header_block(lines: &[Vec<u8>]) -> Vec<(String, String)> {
    let text: String = lines.iter().map(|l| latin1(l)).collect();
    let all = split_lines_keep(&text);
    let mut header_lines = Vec::new();
    for line in all {
        if !header_like(line) {
            break; // the blank separator or the first body line
        }
        header_lines.push(line);
    }
    let mut out: Vec<(String, String)> = Vec::new();
    let mut last: Vec<&str> = Vec::new();
    let flush = |last: &mut Vec<&str>, out: &mut Vec<(String, String)>| {
        if let Some((first, rest)) = last.split_first()
            && let Some((name, value)) = first.split_once(':')
        {
            let mut v = value.to_string();
            for r in rest {
                v.push_str(r);
            }
            let v = v
                .trim_start_matches([' ', '\t', '\r', '\n'])
                .trim_end_matches(['\r', '\n']);
            out.push((name.to_string(), v.to_string()));
        }
        last.clear();
    };
    let n = header_lines.len();
    for (lineno, line) in header_lines.iter().enumerate() {
        if line.starts_with([' ', '\t']) {
            if !last.is_empty() {
                last.push(line);
            }
            continue;
        }
        flush(&mut last, &mut out);
        if line.starts_with("From ") {
            if lineno == 0 || lineno.saturating_add(1) < n {
                continue;
            }
            return out;
        }
        match line.find(':') {
            Some(0) | None => continue,
            Some(_) => last.push(line),
        }
    }
    flush(&mut last, &mut out);
    out
}

impl Handler<'_> {
    fn read_line(&mut self, limit: usize) -> Line {
        let mut line = Vec::new();
        match self
            .reader
            .by_ref()
            .take(u64::try_from(limit).unwrap_or(u64::MAX))
            .read_until(b'\n', &mut line)
        {
            Ok(_) => Line::Bytes(line),
            Err(_) => Line::Failed,
        }
    }

    fn handle(&mut self, source: &dyn Source) {
        let raw = match self.read_line(MAX_LINE + 1) {
            Line::Bytes(b) => b,
            Line::Failed => return, // a timeout or reset closes the connection without a response
        };
        if raw.len() > MAX_LINE {
            self.requestline.clear();
            self.request_version.clear();
            self.command = Some(String::new());
            self.reply(414, b"request rejected\n", "text/plain; charset=utf-8");
            return;
        }
        if raw.is_empty() {
            return;
        }
        let Some(headers) = self.parse_request(&raw) else {
            return;
        };
        let command = self.command.clone().unwrap_or_default();
        if !METHODS.contains(&command.as_str()) {
            self.reply(501, b"request rejected\n", "text/plain; charset=utf-8");
            return;
        }
        if command == "GET" || command == "HEAD" {
            self.do_get(source, &headers);
        } else {
            self.reply(405, b"method not allowed\n", "text/plain; charset=utf-8");
        }
    }

    /// `parse_request()`: the headers, or None after an error reply (or none, for an empty line).
    fn parse_request(&mut self, raw: &[u8]) -> Option<Vec<(String, String)>> {
        self.command = None;
        self.request_version = "HTTP/0.9".into();
        let requestline = latin1(raw).trim_end_matches(['\r', '\n']).to_string();
        self.requestline = requestline.clone();
        let words: Vec<String> = mm_base::py::split_ws(&requestline)
            .into_iter()
            .map(str::to_string)
            .collect();
        if words.is_empty() {
            return None;
        }
        if words.len() >= 3 {
            let version = words.last().cloned().unwrap_or_default();
            let parsed = version.strip_prefix("HTTP/").and_then(|base| {
                let parts: Vec<&str> = base.split('.').collect();
                match parts.as_slice() {
                    [a, b]
                        if [a, b]
                            .iter()
                            .all(|p| mm_base::py::isdigit(p) && mm_base::py::str_len(p) <= 10) =>
                    {
                        Some((digits(a)?, digits(b)?))
                    }
                    _ => None,
                }
            });
            let Some(number) = parsed else {
                self.send_error(400);
                return None;
            };
            if number >= (2, 0) {
                self.send_error(505);
                return None;
            }
            self.request_version = version;
        }
        if !(2..=3).contains(&words.len()) {
            self.send_error(400);
            return None;
        }
        let command = words.first().cloned().unwrap_or_default();
        if words.len() == 2 && command != "GET" {
            self.send_error(400);
            return None;
        }
        self.command = Some(command);
        let mut lines = Vec::new();
        loop {
            let line = match self.read_line(MAX_LINE + 1) {
                Line::Bytes(b) => b,
                Line::Failed => return None,
            };
            if line.len() > MAX_LINE {
                self.send_error(431);
                return None;
            }
            let end = matches!(line.as_slice(), b"\r\n" | b"\n" | b"");
            lines.push(line);
            if lines.len() > 100 {
                self.send_error(431);
                return None;
            }
            if end {
                break;
            }
        }
        Some(parse_header_block(&lines))
    }

    /// The request target as `self.path` holds it (a leading `//` reduced to `/`).
    fn path(&self) -> String {
        let words = mm_base::py::split_ws(&self.requestline);
        let path = words.get(1).copied().unwrap_or("");
        if path.starts_with("//") {
            format!("/{}", path.trim_start_matches('/'))
        } else {
            path.to_string()
        }
    }

    fn do_get(&mut self, source: &dyn Source, headers: &[(String, String)]) {
        let hosts: Vec<&str> = headers
            .iter()
            .filter(|(k, _)| k.to_lowercase() == "host")
            .map(|(_, v)| v.as_str())
            .collect();
        // Reject browser DNS rebinding; tunnels and reverse proxies must retain/set a loopback Host.
        if hosts.len() != 1 || !hosts.first().is_some_and(|h| loopback_host(h)) {
            self.reply(
                403,
                b"loopback Host required\n",
                "text/plain; charset=utf-8",
            );
            return;
        }
        let path = self.path();
        let original = mm_base::py::split_ws(&self.requestline)
            .get(1)
            .copied()
            .unwrap_or("")
            .to_string();
        if !PATHS.contains(&path.as_str()) || original != path {
            self.reply(404, b"not found\n", "text/plain; charset=utf-8");
            return;
        }
        if path == "/-/healthy" {
            self.reply(200, b"ok\n", "text/plain; charset=utf-8"); // process health, independent of freshness
            return;
        }
        let now = source.now();
        let unavailable = b"monitoring data unavailable\n";
        match path.as_str() {
            "/metrics" => match source.metrics(now) {
                Ok(text) => self.reply(200, text.as_bytes(), CONTENT_TYPE),
                Err(_) => self.reply(503, unavailable, "text/plain; charset=utf-8"),
            },
            "/storage.json" => match source.storage(now) {
                // The local snapshot only (valid, this machine, fresh), re-serialized; never peer caches or raw files.
                Ok(Some(doc)) => {
                    let body = storage_fleet::dumps(&doc);
                    if body.len() > self.snapshot_bytes {
                        self.reply(
                            503,
                            b"storage snapshot unavailable\n",
                            "text/plain; charset=utf-8",
                        );
                    } else {
                        self.reply(200, body.as_bytes(), "application/json");
                    }
                }
                Ok(None) => self.reply(
                    503,
                    b"storage snapshot unavailable\n",
                    "text/plain; charset=utf-8",
                ),
                Err(_) => self.reply(503, unavailable, "text/plain; charset=utf-8"),
            },
            _ => match source.status(now) {
                Ok(Some(status)) => {
                    let mut body = pyjson::dumps_default(&status);
                    body.push('\n');
                    self.reply(200, body.as_bytes(), "application/json");
                }
                Ok(None) => self.reply(
                    503,
                    b"machine status unavailable\n",
                    "text/plain; charset=utf-8",
                ),
                Err(_) => self.reply(503, unavailable, "text/plain; charset=utf-8"),
            },
        }
    }

    /// `send_error(code)`: every refusal has the same small body.
    fn send_error(&mut self, code: u16) {
        self.reply(code, b"request rejected\n", "text/plain; charset=utf-8");
    }

    fn reply(&mut self, code: u16, body: &[u8], content_type: &str) {
        let (code, body, content_type) = if body.len() > RESPONSE_BYTES {
            (
                503,
                &b"monitoring data unavailable\n"[..],
                "text/plain; charset=utf-8",
            )
        } else {
            (code, body, content_type)
        };
        let mut out: Vec<u8> = Vec::new();
        if self.request_version != "HTTP/0.9" {
            let mut head = format!("HTTP/1.0 {code} {}\r\n", phrase(code));
            head.push_str("Server: machine-manager \r\n");
            head.push_str(&format!("Date: {}\r\n", http_date(mm_base::time::now())));
            head.push_str(&format!("Content-Type: {content_type}\r\n"));
            head.push_str(&format!("Content-Length: {}\r\n", body.len()));
            head.push_str("Cache-Control: no-store\r\n");
            head.push_str("X-Content-Type-Options: nosniff\r\n");
            head.push_str("Connection: close\r\n");
            if code == 405 {
                head.push_str("Allow: GET, HEAD\r\n");
            }
            head.push_str("\r\n");
            out.extend_from_slice(head.as_bytes());
        }
        if self.command.as_deref() != Some("HEAD") {
            out.extend_from_slice(body);
        }
        let mut w = self.writer;
        let _ = w.write_all(&out);
        let _ = w.flush();
    }
}

/// `int(component)` of a Unicode-digit text (Python's `int` reads every decimal digit).
fn digits(s: &str) -> Option<u64> {
    let mut n: u64 = 0;
    for c in s.chars() {
        let d = mm_base::py::decimal_value(c)?;
        n = n.checked_mul(10)?.checked_add(u64::from(d))?;
    }
    Some(n)
}

/// `(?:127\.0\.0\.1|localhost|\[::1\])(?::[0-9]{1,5})?`, fullmatch, ignoring case.
pub fn loopback_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    let rest = ["127.0.0.1", "localhost", "[::1]"]
        .iter()
        .find_map(|h| lower.strip_prefix(h));
    match rest {
        Some("") => true,
        Some(port) => port
            .strip_prefix(':')
            .is_some_and(|p| (1..=5).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit())),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(http_date(0.0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(http_date(1_800_000_000.5), "Fri, 15 Jan 2027 08:00:00 GMT");
        assert_eq!(http_date(951_782_400.0), "Tue, 29 Feb 2000 00:00:00 GMT");
    }

    #[test]
    fn hosts() {
        for ok in [
            "localhost",
            "LOCALHOST:9877",
            "127.0.0.1",
            "[::1]:1",
            "127.0.0.1:99999",
        ] {
            assert!(loopback_host(ok), "{ok}");
        }
        for bad in [
            "public.example",
            "localhost.evil",
            "127.0.0.1.evil",
            "user@localhost",
            "0.0.0.0",
            "",
            "localhost:",
            "localhost:123456",
            "localhost ",
        ] {
            assert!(!loopback_host(bad), "{bad}");
        }
    }

    #[test]
    fn header_block() {
        let lines: Vec<Vec<u8>> = ["Host: localhost\r\n", "X: a\r\n", " b\r\n", "\r\n"]
            .iter()
            .map(|s| s.as_bytes().to_vec())
            .collect();
        let h = parse_header_block(&lines);
        assert_eq!(
            h,
            vec![
                ("Host".into(), "localhost".into()),
                ("X".into(), "a\r\n b".into())
            ]
        );
        let lines: Vec<Vec<u8>> = ["Host: localhost\rbad\r\n", "Host: x\r\n", "\r\n"]
            .iter()
            .map(|s| s.as_bytes().to_vec())
            .collect();
        assert_eq!(
            parse_header_block(&lines),
            vec![("Host".into(), "localhost".into())]
        );
    }
}
