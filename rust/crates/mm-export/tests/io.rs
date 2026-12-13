// SPDX-License-Identifier: Apache-2.0
//! Files, processes and loopback sockets: the monitoring server (127.0.0.1 port 0 only), the fetch client against
//! it, the fetch worker with a fake shell command, fleet and storage collection with fake fetchers. No network, no
//! ssh, no tailnet; every file lives in its own temporary folder.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)] // test code (PORT.md)

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use mm_base::{MmError, Settings};
use mm_export::fleet::{self, FleetError, MachineConfig};
use mm_export::serve::{self, Files, Server, Source, Stopper};
use mm_export::{prometheus, storage_fleet};
use serde_json::{Map, Value, json};

const NOW: f64 = 1_800_000_000.0;

fn cases() -> Value {
    serde_json::from_str(include_str!("data/cases.json")).expect("cases.json")
}

fn code_env() {
    let root = std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."))
        .expect("root");
    mm_base::paths::set_env("MM_CODE", &root.to_string_lossy());
}

static DIRS: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let n = DIRS.fetch_add(1, Ordering::SeqCst);
        let p = std::env::temp_dir().join(format!("mm-c12-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("temp dir");
        TempDir(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn settings() -> Settings {
    let all = cases();
    Settings::from_flat(all["settings"].as_object().cloned().expect("settings")).expect("settings")
}

fn status_doc(ident: &str, time: f64) -> Value {
    json!({"kind": "machine", "schema_version": 1, "machine_id": ident, "time": time, "state": "GREEN",
        "reasons": ["private reason"], "red_since": null, "mode": "act", "slots": 6, "slots_would": 6, "busy": 3,
        "waiting": 0, "readings": {"free_pct": 50, "cpu_pct": 41.27, "custom": 1}, "disk_gb": 210.4,
        "sampler": "fast", "alerts": {"ACTION": 0, "ATTENTION": 0, "INFO": 0},
        "facts": {"ram_mb": 32768, "cores": 10, "cpu_model": "private"}, "calls": 2, "idle_minutes": null,
        "heartbeat": {"pid": 1, "tick": 3, "note": "private note"}, "capacity": {"private": "secret"}})
}

fn profile(ident: &str) -> Map<String, Value> {
    json!({"machine_id": ident})
        .as_object()
        .cloned()
        .expect("profile")
}

// ------------------------------------------------------------------------------------------------ server

struct Fake {
    metrics: Result<String, MmError>,
}

impl Source for Fake {
    fn now(&self) -> f64 {
        NOW
    }
    fn metrics(&self, _now: f64) -> Result<String, MmError> {
        self.metrics.clone()
    }
    fn status(&self, _now: f64) -> Result<Option<Value>, MmError> {
        Ok(Some(json!({"kind": "machine", "é": 1})))
    }
    fn storage(&self, _now: f64) -> Result<Option<Value>, MmError> {
        Ok(None)
    }
}

struct Running {
    port: u16,
    stopper: Stopper,
    server: Arc<Server>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stopper.stop();
        if let Some(t) = self.thread.take() {
            t.join().expect("server thread");
        }
    }
}

fn host(source: Arc<dyn Source>, wall: Option<Duration>) -> Running {
    let mut server = Server::bind(source, "127.0.0.1", 0).expect("bind 127.0.0.1:0");
    if let Some(w) = wall {
        server.wall = w;
    }
    let server = Arc::new(server);
    let port = server.port();
    let stopper = server.stopper();
    let s2 = Arc::clone(&server);
    let thread = std::thread::spawn(move || s2.serve());
    Running {
        port,
        stopper,
        server,
        thread: Some(thread),
    }
}

fn fake(metrics: Result<String, MmError>) -> Running {
    host(Arc::new(Fake { metrics }), None)
}

/// Send raw bytes, read the whole answer.
fn raw(port: u16, request: &[u8]) -> Vec<u8> {
    let mut c = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    c.set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    c.write_all(request).expect("send");
    let mut out = Vec::new();
    let _ = c.read_to_end(&mut out);
    out
}

struct Reply {
    code: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn parse(answer: &[u8]) -> Reply {
    let split = answer
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or_else(|| panic!("no header end in {:?}", String::from_utf8_lossy(answer)));
    let head = String::from_utf8_lossy(&answer[..split]).into_owned();
    let mut lines = head.split("\r\n");
    let status = lines.next().expect("status line");
    assert!(status.starts_with("HTTP/1.0 "), "{status}");
    let code = status[9..12].parse().expect("code");
    let headers = lines
        .map(|l| {
            let (k, v) = l.split_once(": ").expect("header");
            (k.to_string(), v.to_string())
        })
        .collect();
    Reply {
        code,
        headers,
        body: answer[split + 4..].to_vec(),
    }
}

fn get(port: u16, method: &str, path: &str, host_header: Option<&str>) -> Reply {
    let mut req = format!("{method} {path} HTTP/1.1\r\n");
    if let Some(h) = host_header {
        req.push_str(&format!("Host: {h}\r\n"));
    }
    req.push_str("\r\n");
    parse(&raw(port, req.as_bytes()))
}

#[test]
fn health_headers_and_head() {
    let s = fake(Ok("metric 1\n".into()));
    let r = get(s.port, "GET", "/-/healthy", Some("localhost"));
    assert_eq!((r.code, r.body.as_slice()), (200, &b"ok\n"[..]));
    assert_eq!(r.header("Content-Type"), Some("text/plain; charset=utf-8"));
    assert_eq!(r.header("Cache-Control"), Some("no-store"));
    assert_eq!(r.header("X-Content-Type-Options"), Some("nosniff"));
    assert_eq!(r.header("Connection"), Some("close"));
    assert_eq!(r.header("Content-Length"), Some("3"));
    assert_eq!(r.header("Server"), Some("machine-manager "));
    assert!(r.header("Date").is_some_and(|d| d.ends_with(" GMT")));
    let names: Vec<&str> = r.headers.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        names,
        [
            "Server",
            "Date",
            "Content-Type",
            "Content-Length",
            "Cache-Control",
            "X-Content-Type-Options",
            "Connection"
        ]
    );
    let r = get(s.port, "GET", "/metrics", Some("127.0.0.1:9877"));
    assert_eq!((r.code, r.body.as_slice()), (200, &b"metric 1\n"[..]));
    assert_eq!(r.header("Content-Type"), Some(serve::CONTENT_TYPE));
    let r = get(s.port, "HEAD", "/metrics", Some("[::1]"));
    assert_eq!(
        (r.code, r.header("Content-Length"), r.body.len()),
        (200, Some("9"), 0)
    );
    let r = get(s.port, "GET", "/status.json", Some("localhost"));
    assert_eq!(
        (r.code, r.body.as_slice()),
        (200, &b"{\"kind\": \"machine\", \"\\u00e9\": 1}\n"[..])
    );
    assert_eq!(r.header("Content-Type"), Some("application/json"));
    let r = get(s.port, "GET", "/storage.json", Some("localhost"));
    assert_eq!(
        (r.code, r.body.as_slice()),
        (503, &b"storage snapshot unavailable\n"[..])
    );
}

#[test]
fn refusals() {
    let s = fake(Ok("m 1\n".into()));
    for h in [
        "public.example",
        "localhost.evil",
        "127.0.0.1.evil",
        "user@localhost",
        "0.0.0.0",
    ] {
        let r = get(s.port, "GET", "/-/healthy", Some(h));
        assert_eq!(
            (r.code, r.body.as_slice()),
            (403, &b"loopback Host required\n"[..]),
            "{h}"
        );
    }
    assert_eq!(get(s.port, "GET", "/-/healthy", None).code, 403);
    let two = parse(&raw(
        s.port,
        b"GET /-/healthy HTTP/1.1\r\nHost: localhost\r\nhost: localhost\r\n\r\n",
    ));
    assert_eq!(two.code, 403);
    for path in [
        "/",
        "/settings.toml",
        "/resources.json",
        "/fleet.json",
        "/../status.json",
        "/%73tatus.json",
        "//metrics",
        "//status.json",
        "/metrics?file=settings.toml",
        "/status.json?token=secret",
    ] {
        let r = get(s.port, "GET", path, Some("localhost"));
        assert_eq!(
            (r.code, r.body.as_slice()),
            (404, &b"not found\n"[..]),
            "{path}"
        );
    }
    for method in ["POST", "PUT", "PATCH", "DELETE", "OPTIONS"] {
        let r = get(s.port, method, "/metrics", Some("localhost"));
        assert_eq!(
            (r.code, r.header("Allow")),
            (405, Some("GET, HEAD")),
            "{method}"
        );
        assert_eq!(r.body, b"method not allowed\n");
    }
    let r = get(s.port, "TRACE", "/metrics", Some("localhost"));
    assert_eq!(
        (r.code, r.body.as_slice()),
        (501, &b"request rejected\n"[..])
    );
    // exactly 65537 bytes without a line end: the server reads all of it, so the close is clean (no reset)
    let long = format!("GET /{}", "a".repeat(65_532));
    let r = parse(&raw(s.port, long.as_bytes()));
    assert_eq!(
        (r.code, r.body.as_slice()),
        (414, &b"request rejected\n"[..])
    );
    let mut many = String::from("GET /-/healthy HTTP/1.1\r\n");
    for i in 0..100 {
        many.push_str(&format!("X-{i}: y\r\n"));
    }
    many.push_str("\r\n");
    assert_eq!(parse(&raw(s.port, many.as_bytes())).code, 431);
    // four words with a valid version: 400 with a status line; an invalid last word leaves HTTP/0.9 (body only)
    let r = parse(&raw(
        s.port,
        b"GET /-/healthy extra HTTP/1.1\r\nHost: localhost\r\n\r\n",
    ));
    assert_eq!(
        (r.code, r.body.as_slice()),
        (400, &b"request rejected\n"[..])
    );
    assert_eq!(
        raw(s.port, b"GET /-/healthy HTTP/1.1 extra\r\n\r\n"),
        b"request rejected\n"
    );
    // HTTP/0.9 and refused versions: Python writes the body alone (no status line, no headers)
    assert_eq!(
        raw(s.port, b"GET /-/healthy\r\nHost: localhost\r\n\r\n"),
        b"ok\n"
    );
    assert_eq!(
        raw(s.port, b"GET /-/healthy HTTP/x\r\n\r\n"),
        b"request rejected\n"
    );
    assert_eq!(
        raw(s.port, b"GET /-/healthy HTTP/2.0\r\n\r\n"),
        b"request rejected\n"
    );
    assert_eq!(
        raw(s.port, b"POST /-/healthy\r\n\r\n"),
        b"request rejected\n"
    );
    assert_eq!(raw(s.port, b"\r\n"), b"");
}

#[test]
fn errors_and_oversized_answers_do_not_disclose_details() {
    let s = fake(Err(MmError::new(
        "E_PROFILE",
        "private/path and token",
        "fix",
    )));
    let r = get(s.port, "GET", "/metrics", Some("localhost"));
    assert_eq!(
        (r.code, r.body.as_slice()),
        (503, &b"monitoring data unavailable\n"[..])
    );
    let s = fake(Ok("x".repeat(serve::RESPONSE_BYTES + 1)));
    let r = get(s.port, "GET", "/metrics", Some("localhost"));
    assert_eq!(
        (r.code, r.body.as_slice()),
        (503, &b"monitoring data unavailable\n"[..])
    );
}

#[test]
fn connection_cap_and_wall_deadline() {
    let s = host(
        Arc::new(Fake {
            metrics: Ok("m 1\n".into()),
        }),
        Some(Duration::from_millis(300)),
    );
    let mut held = Vec::new();
    for _ in 0..serve::CONNECTIONS {
        let mut c = TcpStream::connect(("127.0.0.1", s.port)).expect("connect");
        c.write_all(b"GET /metrics HTTP/1.1\r\n").expect("send");
        held.push(c);
    }
    let until = Instant::now() + Duration::from_secs(2);
    while s.server.free_workers() > 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(s.server.free_workers(), 0);
    let mut excess = TcpStream::connect(("127.0.0.1", s.port)).expect("connect");
    excess
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    let mut one = [0u8; 1];
    assert_eq!(excess.read(&mut one).unwrap_or(0), 0);
    // the wall deadline (shortened to 0.3 s) ends the held connections; the workers come back
    let start = Instant::now();
    for c in &mut held {
        c.set_read_timeout(Some(Duration::from_secs(3)))
            .expect("timeout");
        let _ = c.write_all(b"x");
        let _ = c.read(&mut one);
    }
    assert!(start.elapsed() < Duration::from_secs(2));
    let until = Instant::now() + Duration::from_secs(2);
    while s.server.free_workers() < serve::CONNECTIONS && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(s.server.free_workers(), serve::CONNECTIONS);
    assert_eq!(
        get(s.port, "GET", "/-/healthy", Some("localhost")).code,
        200
    );
    for c in held {
        let _ = c.shutdown(Shutdown::Both);
    }
}

#[test]
fn bind_refuses_non_loopback() {
    for (bind, port) in [
        ("0.0.0.0", 0),
        ("localhost", 0),
        ("127.0.0.1", -1),
        ("127.0.0.1", 65_536),
    ] {
        assert!(
            matches!(
                Server::bind(
                    Arc::new(Fake {
                        metrics: Ok(String::new())
                    }),
                    bind,
                    port
                ),
                Err(serve::ServeError::Invalid)
            ),
            "{bind} {port}"
        );
    }
}

#[test]
fn files_source_serves_filtered_status_and_metrics() {
    code_env();
    let dir = TempDir::new("files");
    let now = mm_base::time::now();
    std::fs::write(
        dir.0.join("status.json"),
        status_doc("lab1", now).to_string(),
    )
    .expect("status");
    let src = Files {
        profile: profile("lab1"),
        data: Some(dir.0.clone()),
    };
    let s = host(Arc::new(src), None);
    let r = get(s.port, "GET", "/status.json", Some("localhost"));
    assert_eq!(r.code, 200, "{}", String::from_utf8_lossy(&r.body));
    let body = String::from_utf8(r.body).expect("utf-8");
    for private in ["private", "heartbeat", "capacity", "cpu_model", "custom"] {
        assert!(!body.contains(private), "{private} in {body}");
    }
    let public: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(public["reasons"], json!([]));
    assert_eq!(public["facts"], json!({"ram_mb": 32768, "cores": 10}));
    let r = get(s.port, "GET", "/metrics", Some("localhost"));
    assert_eq!(r.code, 200);
    assert!(
        String::from_utf8_lossy(&r.body)
            .contains("machine_manager_memory_available_ratio{machine_id=\"lab1\"} 0.5")
    );
    // a link or a missing file fails closed
    std::fs::remove_file(dir.0.join("status.json")).expect("rm");
    assert_eq!(
        get(s.port, "GET", "/status.json", Some("localhost")).code,
        503
    );
    std::os::unix::fs::symlink(dir.0.join("elsewhere.json"), dir.0.join("status.json"))
        .expect("link");
    std::fs::write(
        dir.0.join("elsewhere.json"),
        status_doc("lab1", now).to_string(),
    )
    .expect("target");
    assert_eq!(
        get(s.port, "GET", "/status.json", Some("localhost")).code,
        503
    );
}

#[test]
fn read_snapshot_is_strict_and_bounded() {
    let dir = TempDir::new("snap");
    let p = dir.0.join("x.json");
    let read = |text: &str, limit: usize| {
        std::fs::write(&p, text).expect("write");
        prometheus::read_snapshot(&p, limit)
    };
    assert_eq!(read("{\"a\": 1}", 100), Some(json!({"a": 1})));
    assert_eq!(read("{\"a\": 1, \"a\": 2}", 100), None);
    assert_eq!(read("{\"a\": NaN}", 100), None);
    assert_eq!(read("{\"a\": 1}", 5), None);
    // the outer value is level 0: 32 nested lists are allowed, 33 are not (Python DEPTH_MAX)
    assert_eq!(
        read(&format!("{}1{}", "[".repeat(33), "]".repeat(33)), 1000),
        None
    );
    assert!(read(&format!("{}1{}", "[".repeat(32), "]".repeat(32)), 1000).is_some());
}

// ------------------------------------------------------------------------------------------------ HTTP client

/// A one-shot loopback server that answers with `answer` and records the request.
fn one_shot(answer: Vec<u8>) -> (u16, std::thread::JoinHandle<String>) {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = l.local_addr().expect("addr").port();
    let t = std::thread::spawn(move || {
        let (mut c, _) = l.accept().expect("accept");
        c.set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        let mut req = Vec::new();
        let mut buf = [0u8; 4096];
        while !req.windows(4).any(|w| w == b"\r\n\r\n") {
            match c.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => req.extend_from_slice(&buf[..n]),
            }
        }
        let _ = c.write_all(&answer);
        String::from_utf8_lossy(&req).into_owned()
    });
    (port, t)
}

#[test]
fn http_client_reads_plain_and_chunked_bodies_and_refuses_the_rest() {
    let ok = |answer: &str| {
        let (port, t) = one_shot(answer.as_bytes().to_vec());
        let got = fleet::http_get(
            &format!("http://127.0.0.1:{port}/status.json?a=1"),
            5.0,
            100,
        );
        (got, t.join().expect("server"))
    };
    let (got, req) = ok("HTTP/1.0 200 OK\r\nContent-Length: 5\r\n\r\nhello");
    assert_eq!(got, Ok(b"hello".to_vec()));
    assert!(
        req.starts_with("GET /status.json?a=1 HTTP/1.1\r\nHost: 127.0.0.1:"),
        "{req}"
    );
    assert!(
        req.contains("Accept: application/json\r\n")
            && req.contains("Accept-Encoding: identity\r\n")
    );
    assert!(req.contains("Connection: close\r\n"));
    assert_eq!(ok("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;x\r\nde\r\n0\r\n\r\n").0,
        Ok(b"abcde".to_vec()));
    assert_eq!(
        ok("HTTP/1.0 200 OK\r\n\r\nuntil close").0,
        Ok(b"until close".to_vec())
    );
    assert_eq!(
        ok("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").0,
        Ok(b"ok".to_vec())
    );
    for refused in [
        "HTTP/1.0 302 Found\r\nLocation: http://127.0.0.1:1/\r\n\r\n",
        "HTTP/1.0 204 No Content\r\n\r\n",
        "HTTP/1.0 200 OK\r\nContent-Encoding: gzip\r\n\r\nx",
        "HTTP/1.0 200 OK\r\nContent-Encoding: identity \r\n\r\nx",
        "HTTP/1.0 200 OK\r\nContent-Length: 101\r\n\r\nx",
        "HTTP/1.0 200 OK\r\nContent-Length: -1\r\n\r\nx",
        "ICY 200 OK\r\n\r\nx",
    ] {
        assert!(ok(refused).0.is_err(), "{refused}");
    }
    let (got, _) = ok(&format!("HTTP/1.0 200 OK\r\n\r\n{}", "x".repeat(101)));
    assert_eq!(got, Err(FleetError::new("status response too large")));
    assert!(fleet::http_get("https://127.0.0.1:1/x", 1.0, 10).is_err());
    assert_eq!(
        fleet::http_get("http://127.0.0.1:1/x", 1.0, 0),
        Err(FleetError::new("invalid response limit"))
    );
    assert!(fleet::http_get("http://u@127.0.0.1:1/x", 1.0, 10).is_err());
}

#[test]
fn http_client_reads_the_real_server() {
    let s = fake(Ok("m 1\n".into()));
    let got = fleet::http_get(&format!("http://127.0.0.1:{}/metrics", s.port), 5.0, 100);
    assert_eq!(got, Ok(b"m 1\n".to_vec()));
    let got = fleet::http_get(&format!("http://localhost:{}/metrics", s.port), 5.0, 100);
    assert_eq!(got, Ok(b"m 1\n".to_vec()));
}

// ------------------------------------------------------------------------------------------------ fetch worker

fn sh(script: &str) -> Vec<String> {
    vec!["/bin/sh".into(), "-c".into(), script.into()]
}

#[test]
fn worker_runs_bounded_with_the_request_on_stdin() {
    let req = json!({"url": "http://127.0.0.1/x", "timeout": 1});
    assert_eq!(
        fleet::worker(&sh("cat"), &req, 5.0, 100),
        Ok(b"{\"url\": \"http://127.0.0.1/x\", \"timeout\": 1}".to_vec())
    );
    assert_eq!(
        fleet::worker(&sh("cat >/dev/null; exit 1"), &req, 5.0, 100),
        Err(FleetError::new("status request failed"))
    );
    assert_eq!(
        fleet::worker(&sh("cat >/dev/null; printf 12345"), &req, 5.0, 4),
        Err(FleetError::new("status request failed"))
    );
    let start = Instant::now();
    assert_eq!(
        fleet::worker(&sh("exec sleep 5"), &req, 0.3, 4),
        Err(FleetError::new("status request timed out"))
    );
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(fleet::worker(&["/nonexistent/worker".to_string()], &req, 1.0, 4).is_err());
}

#[test]
fn worker_main_fetches_the_status() {
    let s = fake(Ok("m 1\n".into()));
    let req = format!(
        "{{\"url\": \"http://127.0.0.1:{}/metrics\", \"timeout\": 5}}",
        s.port
    );
    assert_eq!(fleet::worker_main(req.as_bytes()), Ok(b"m 1\n".to_vec()));
    assert!(fleet::worker_main(b"not json").is_err());
}

// ------------------------------------------------------------------------------------------------ fleet

fn fleet_profile(storage: bool) -> Map<String, Value> {
    let mut a = json!({"id": "remote-a", "status_url": "https://example.invalid/status.json",
        "kinds": {"go-test": 8}, "start_argv": ["run-job", "{kind}"]});
    if storage {
        a["storage_url"] = json!("http://127.0.0.1:1/storage.json");
    }
    let mut b = a.clone();
    b["id"] = json!("remote-b");
    json!({"machine_id": "test-machine", "machines": [a, b]})
        .as_object()
        .cloned()
        .expect("profile")
}

fn peer_status(ident: &str) -> Value {
    json!({"kind": "machine", "schema_version": 1, "machine_id": ident, "time": NOW, "state": "GREEN",
        "mode": "act", "reasons": ["fine"], "slots": 4, "busy": 0, "waiting": 0, "readings": {"free_pct": 80}})
}

#[test]
fn fleet_collect_writes_and_rereads_the_cache() {
    code_env();
    let dir = TempDir::new("fleet");
    let p = fleet_profile(false);
    let fetcher = |cfg: &MachineConfig| -> Result<Vec<u8>, FleetError> {
        if cfg.id == "remote-a" {
            Ok(peer_status("remote-a").to_string().into_bytes())
        } else {
            Err(FleetError::new("down"))
        }
    };
    let rec = fleet::collect(&p, &dir.0, &settings(), Some(NOW), &fetcher).expect("collect");
    assert_eq!(rec["kind"], "fleet");
    assert_eq!(rec["machine_id"], "test-machine");
    assert_eq!(rec["schema_version"], 1);
    assert_eq!(rec["machines"][0]["error"], Value::Null);
    assert_eq!(
        rec["machines"][1],
        json!({"id": "remote-b", "collected_at": NOW, "status": null,
        "error": fleet::ROW_ERROR})
    );
    let text = std::fs::read_to_string(dir.0.join("fleet.json")).expect("fleet.json");
    assert_eq!(
        text,
        mm_base::pyjson::dumps(
            &rec,
            &mm_base::pyjson::DumpOpts {
                ensure_ascii: false,
                sort_keys: true,
                ..Default::default()
            }
        )
    );
    let cached = fleet::cached_statuses(&p, &dir.0, NOW + 1.0).expect("cached");
    assert_eq!(
        cached[0].1.as_ref().map(|s| s["machine_id"].clone()),
        Some(json!("remote-a"))
    );
    assert_eq!(cached[1].1, None);
    // stale collection: nothing is revived
    assert!(
        fleet::cached_statuses(&p, &dir.0, NOW + 61.0)
            .expect("cached")
            .iter()
            .all(|(_, s)| s.is_none())
    );
}

#[test]
fn fleet_cache_refuses_links_and_oversized_files() {
    code_env();
    let dir = TempDir::new("fleetlink");
    let p = fleet_profile(false);
    let doc = json!({"kind": "fleet", "schema_version": 1, "machines": [
        {"id": "remote-a", "collected_at": NOW, "status": peer_status("remote-a"), "error": null}]});
    std::fs::write(dir.0.join("real.json"), doc.to_string()).expect("write");
    std::os::unix::fs::symlink(dir.0.join("real.json"), dir.0.join("fleet.json")).expect("link");
    assert_eq!(
        fleet::cached_statuses(&p, &dir.0, NOW).expect("cached")[0].1,
        None
    );
    std::fs::remove_file(dir.0.join("fleet.json")).expect("rm");
    std::fs::rename(dir.0.join("real.json"), dir.0.join("fleet.json")).expect("mv");
    assert!(
        fleet::cached_statuses(&p, &dir.0, NOW).expect("cached")[0]
            .1
            .is_some()
    );
}

// ------------------------------------------------------------------------------------------------ storage fleet

fn snapshots() -> (Value, Value) {
    let all = cases();
    (
        all["build"][0]["out"].clone(),
        all["valid"][9]["in"]["doc"].clone(),
    )
}

fn relabel(doc: &Value, ident: &str) -> Value {
    let text = doc.to_string().replace("peer-1", ident);
    serde_json::from_str(&text).expect("relabel")
}

#[test]
fn storage_collect_and_export_read_back() {
    code_env();
    storage_fleet::reset_cache();
    let dir = TempDir::new("sfleet");
    let p = fleet_profile(true);
    let (local, peer) = snapshots();
    storage_fleet::write_local(&dir.0, &local).expect("write_local");
    let mode = std::fs::metadata(dir.0.join(storage_fleet::FILE)).map(|m| {
        use std::os::unix::fs::PermissionsExt;
        m.permissions().mode() & 0o777
    });
    assert_eq!(mode.expect("mode"), 0o600);
    assert_eq!(
        storage_fleet::local(&profile("test-machine"), &dir.0, NOW + 1.0),
        Some(local.clone())
    );
    assert_eq!(
        storage_fleet::local(&profile("test-machine"), &dir.0, NOW + 301.0),
        None
    );
    assert_eq!(
        storage_fleet::local(&profile("other"), &dir.0, NOW + 1.0),
        None
    );
    let peer_a = relabel(&peer, "remote-a");
    let fetcher = |cfg: &MachineConfig| -> Result<Vec<u8>, FleetError> {
        if cfg.id == "remote-a" {
            Ok(storage_fleet::dumps(&peer_a).into_bytes())
        } else {
            Ok(b"{}".to_vec())
        }
    };
    let got = storage_fleet::collect(&p, &dir.0, Some(NOW + 2.0), &fetcher).expect("collect");
    assert_eq!(
        got,
        vec![
            ("remote-a".to_string(), true),
            ("remote-b".to_string(), false)
        ]
    );
    let cache: Value = serde_json::from_str(
        &std::fs::read_to_string(dir.0.join(storage_fleet::PEER_DIR).join("remote-b.json"))
            .expect("cache"),
    )
    .expect("json");
    assert_eq!(cache["error"], storage_fleet::PEER_ERROR);
    let entries = storage_fleet::exported_snapshots(&p, &dir.0, NOW + 3.0).expect("exported");
    let view: Vec<(String, bool, bool)> = entries
        .iter()
        .map(|e| (e.machine_id.clone(), e.snapshot.is_some(), e.fresh))
        .collect();
    assert_eq!(
        view,
        vec![
            ("test-machine".into(), true, true),
            ("remote-a".into(), true, true),
            ("remote-b".into(), false, false)
        ]
    );
    // the same files read again come from the check cache, with the same answer
    let again = storage_fleet::exported_snapshots(&p, &dir.0, NOW + 3.0).expect("exported");
    assert_eq!(again, entries);
    // a newer attempt marker makes the older peer entries stale
    let failing =
        |_: &MachineConfig| -> Result<Vec<u8>, FleetError> { Err(FleetError::new("down")) };
    let marker_only =
        storage_fleet::collect(&p, &dir.0, Some(NOW + 10.0), &failing).expect("collect");
    assert!(marker_only.iter().all(|(_, ok)| !ok));
    let after = storage_fleet::exported_snapshots(&p, &dir.0, NOW + 11.0).expect("exported");
    assert!(after.iter().skip(1).all(|e| !e.fresh));
    // the cache folder as a link: nothing is read
    std::fs::rename(dir.0.join(storage_fleet::PEER_DIR), dir.0.join("moved")).expect("mv");
    std::os::unix::fs::symlink(dir.0.join("moved"), dir.0.join(storage_fleet::PEER_DIR))
        .expect("link");
    let linked = storage_fleet::exported_snapshots(&p, &dir.0, NOW + 11.0).expect("exported");
    assert!(linked.iter().skip(1).all(|e| e.snapshot.is_none()));
    // the exporter renders all of it
    let (text, _) = prometheus::export(&p, &dir.0, &settings(), NOW + 3.0).expect("export");
    assert!(
        text.contains("machine_manager_storage_snapshot_fresh{machine_id=\"test-machine\"} 1"),
        "{text}"
    );
}

#[test]
fn storage_worker_output_validates() {
    let (_, peer) = snapshots();
    let body = storage_fleet::dumps(&peer);
    let out =
        storage_fleet::worker_output(body.as_bytes(), "peer-1", 300.0, NOW + 1.0).expect("valid");
    assert_eq!(out, body.as_bytes());
    assert!(storage_fleet::worker_output(body.as_bytes(), "peer-2", 300.0, NOW + 1.0).is_err());
    assert!(storage_fleet::worker_output(body.as_bytes(), "peer-1", 300.0, NOW + 400.0).is_err());
    assert!(storage_fleet::worker_output(b"{\"a\":1,\"a\":1}", "peer-1", 300.0, NOW).is_err());
}

#[test]
fn run_prints_ready_and_stops() {
    let mut out: Vec<u8> = Vec::new();
    let source: Arc<dyn Source> = Arc::new(Fake {
        metrics: Ok(String::new()),
    });
    let rc = serve::run(source, "127.0.0.1", 0, &mut out, &|stopper: Stopper| {
        stopper.stop()
    })
    .expect("run");
    assert_eq!(rc, 0);
    let text = String::from_utf8(out).expect("utf-8");
    assert!(
        text.starts_with("serve=ready bind=127.0.0.1 port=") && text.ends_with('\n'),
        "{text}"
    );
    let port: u16 = text
        .trim_end()
        .rsplit('=')
        .next()
        .expect("port")
        .parse()
        .expect("number");
    assert_ne!(port, 0);
    let refused = serve::run(
        Arc::new(Fake {
            metrics: Ok(String::new()),
        }),
        "0.0.0.0",
        0,
        &mut Vec::new(),
        &|_| {},
    );
    assert!(matches!(refused, Err(serve::ServeError::Invalid)));
}
