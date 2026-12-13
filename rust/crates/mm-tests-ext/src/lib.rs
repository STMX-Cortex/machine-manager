// SPDX-License-Identifier: Apache-2.0
//! Shared helpers for the ported tests (work group T5): temporary folders, a loopback fake HTTP server (127.0.0.1
//! port 0 only, never the network), form decoding, a small deterministic random source and text checks.
//! The Python tests use `tempfile`, `http.server`, `urllib.parse` and `random` for the same jobs.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

// ------------------------------------------------------------------------------------------------ temp folders

/// A fresh folder under the system temporary folder, removed on drop (Python `tempfile.mkdtemp` + cleanup).
#[derive(Debug)]
pub struct TempDir {
    path: PathBuf,
}

static SEQ: AtomicU64 = AtomicU64::new(0);

impl TempDir {
    pub fn new(prefix: &str) -> TempDir {
        let base = std::env::temp_dir();
        loop {
            let n = SEQ.fetch_add(1, Ordering::SeqCst);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            let path = base.join(format!("mm-t5-{prefix}-{}-{n}-{nanos}", std::process::id()));
            match std::fs::create_dir(&path) {
                Ok(()) => {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
                        .unwrap();
                    // the real path: macOS temp folders sit behind a link (/var -> /private/var)
                    let path = std::fs::canonicalize(&path).unwrap();
                    return TempDir { path };
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("cannot make a temporary folder: {e}"),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    /// Write `content` to `name` with `mode`; returns the path.
    pub fn write(&self, name: &str, content: &[u8], mode: u32) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = self.path.join(name);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&p, content).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        p
    }

    /// Every path below the folder (Python `os.walk` in the import test).
    pub fn tree(&self) -> Vec<PathBuf> {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            if let Ok(rd) = std::fs::read_dir(dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    out.push(p.clone());
                    if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                        walk(&p, out);
                    }
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.path, &mut out);
        out.sort();
        out
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

// ------------------------------------------------------------------------------------------------ text checks

/// A character in one of mmtext.BAD_CATEGORIES (Cc, Cf, Zl, Zp) (Python `has_bad`).
pub fn has_bad(text: &str) -> bool {
    text.chars().any(mm_base::py::is_bad_category)
}

/// Every n-character part of a secret (Python `parts`, code points).
pub fn parts(secret: &str, n: usize) -> Vec<String> {
    let chars: Vec<char> = secret.chars().collect();
    if chars.len() < n {
        return Vec::new();
    }
    let mut out: Vec<String> = (0..=chars.len() - n)
        .map(|i| chars[i..i + n].iter().collect())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// `s[a:b]` by code points (non-negative bounds, clamped).
pub fn chars_slice(s: &str, a: usize, b: usize) -> String {
    s.chars().skip(a).take(b.saturating_sub(a)).collect()
}

/// Length in code points.
pub fn clen(s: &str) -> usize {
    s.chars().count()
}

// ------------------------------------------------------------------------------------------------ forms

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// `urllib.parse.unquote_plus` (utf-8; a bad escape is kept as it is).
pub fn unquote_plus(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push(h * 16 + l);
                    i += 3;
                }
                _ => {
                    out.push(b'%');
                    i += 1;
                }
            },
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `urllib.parse.parse_qs(body, keep_blank_values=True, strict_parsing=True)`: (name, values) in first-seen order.
/// Panics where strict parsing raises (a field without `=`).
pub fn parse_qs(body: &[u8]) -> Vec<(String, Vec<String>)> {
    let text = std::str::from_utf8(body).expect("form body is utf-8");
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for field in text.split('&') {
        let (k, v) = field
            .split_once('=')
            .expect("strict_parsing: every field has '='");
        let (k, v) = (unquote_plus(k), unquote_plus(v));
        match out.iter_mut().find(|(name, _)| *name == k) {
            Some((_, vals)) => vals.push(v),
            None => out.push((k, vec![v])),
        }
    }
    out
}

/// `{k: v[0] for k, v in parse_qs(body).items()}`.
pub fn form_first(body: &[u8]) -> serde_json::Map<String, serde_json::Value> {
    parse_qs(body)
        .into_iter()
        .map(|(k, v)| (k, serde_json::Value::String(v[0].clone())))
        .collect()
}

// ------------------------------------------------------------------------------------------------ random

/// A small deterministic random source (splitmix64). The Python tests use `random.Random(seed)`; the cases are
/// properties, so another stream of values tests the same rule.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// `randint(low, high)` (both ends included).
    pub fn randint(&mut self, low: usize, high: usize) -> usize {
        low + (self.next_u64() % ((high - low + 1) as u64)) as usize
    }

    /// `choice(chars)`.
    pub fn choice(&mut self, chars: &str) -> char {
        let v: Vec<char> = chars.chars().collect();
        v[self.randint(0, v.len() - 1)]
    }

    /// n characters of `chars`.
    pub fn string(&mut self, chars: &str, n: usize) -> String {
        (0..n).map(|_| self.choice(chars)).collect()
    }
}

pub const LOWER: &str = "abcdefghijklmnopqrstuvwxyz";
pub const UPPER: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
pub const DIGITS: &str = "0123456789";
pub const LETTERS: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
pub const PUNCTUATION: &str = "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~";

// ------------------------------------------------------------------------------------------------ fake HTTP

/// One request the fake server saw (Python `rec`): header names in lower case.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    /// `dict(rec["headers"]).get(name)` (the last value wins, as `dict()` does).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// The fake's release event (Python `threading.Event`): set when the test leaves the fake.
#[derive(Debug, Default)]
pub struct Release {
    set: Mutex<bool>,
    cv: Condvar,
}

impl Release {
    /// `release.wait(timeout)`: true when set, false after the timeout.
    pub fn wait(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut set = self.set.lock().unwrap();
        while !*set {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            set = self.cv.wait_timeout(set, deadline - now).unwrap().0;
        }
        true
    }

    pub fn is_set(&self) -> bool {
        *self.set.lock().unwrap()
    }

    pub fn set(&self) {
        *self.set.lock().unwrap() = true;
        self.cv.notify_all();
    }
}

/// How the fake answers one request: write the whole answer (status line included) to the stream.
pub type Respond = Arc<dyn Fn(&mut TcpStream, &Request, &Release) + Send + Sync>;

/// A loopback HTTP/1.0 server on 127.0.0.1 port 0 (Python `Deliver.fake`). It records each request (method, path,
/// headers, body up to Content-Length, at most 1 MiB) before it calls `respond`, then closes the connection.
#[derive(Debug)]
pub struct FakeHttp {
    pub port: u16,
    pub url: String,
    requests: Arc<Mutex<Vec<Request>>>,
    release: Arc<Release>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// `reply(status, body, headers)`: a status line, the headers, Content-Length and the body.
pub fn reply(status: u16, body: &[u8], headers: &[(&str, &str)]) -> Respond {
    let body = body.to_vec();
    let headers: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    Arc::new(move |w: &mut TcpStream, _rec: &Request, _rel: &Release| {
        let mut head = format!("HTTP/1.0 {status} {}\r\n", reason(status));
        for (k, v) in &headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
        let _ = w.write_all(head.as_bytes());
        if !body.is_empty() {
            let _ = w.write_all(&body);
        }
    })
}

/// The reason phrase Python's http.server sends for a status.
pub fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        300 => "Multiple Choices",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        305 => "Use Proxy",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Unknown",
    }
}

fn read_request(stream: &TcpStream) -> Option<Request> {
    let mut r = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    let mut it = line.trim_end().splitn(3, ' ');
    let method = it.next()?.to_string();
    let path = it.next()?.to_string();
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        if r.read_line(&mut h).ok()? == 0 {
            break;
        }
        let h = h.trim_end_matches(['\r', '\n']);
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    let n: usize = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; n.min(1 << 20)];
    if !body.is_empty() {
        r.read_exact(&mut body).ok()?;
    }
    Some(Request {
        method,
        path,
        headers,
        body,
    })
}

impl FakeHttp {
    pub fn start(respond: Respond) -> FakeHttp {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind 127.0.0.1:0");
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let release = Arc::new(Release::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (rq, rl, st) = (requests.clone(), release.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            for conn in listener.incoming() {
                if st.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut conn) = conn else { continue };
                let (rq, rl, respond) = (rq.clone(), rl.clone(), respond.clone());
                std::thread::spawn(move || {
                    let _ = conn.set_read_timeout(Some(Duration::from_secs(10)));
                    if let Some(rec) = read_request(&conn) {
                        rq.lock().unwrap().push(rec.clone());
                        respond(&mut conn, &rec, &rl);
                    }
                    let _ = conn.flush();
                    let _ = conn.shutdown(Shutdown::Both);
                });
            }
        });
        FakeHttp {
            port,
            url: format!("http://127.0.0.1:{port}"),
            requests,
            release,
            stop,
            thread: Some(thread),
        }
    }

    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    pub fn posts(&self) -> Vec<Request> {
        self.requests()
            .into_iter()
            .filter(|r| r.method == "POST")
            .collect()
    }
}

impl Drop for FakeHttp {
    fn drop(&mut self) {
        self.release.set();
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port)); // wake the accept loop
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A port on 127.0.0.1 that nothing listens on (Python `closed_port`).
pub fn closed_port() -> u16 {
    let l = TcpListener::bind(("127.0.0.1", 0)).expect("bind 127.0.0.1:0");
    l.local_addr().unwrap().port()
}

// ------------------------------------------------------------------------------------------------ openssl

/// The `openssl` command, if this machine has one (Python `shutil.which("openssl")`).
pub fn openssl() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join("openssl"))
        .find(|p| p.is_file())
}

/// A TLS server (`openssl s_server`) on 127.0.0.1 with `cert`/`key`. Whatever a client sends after the handshake is
/// printed on its stdout; `seen()` returns it. When one whole HTTP request (head and Content-Length body) has
/// arrived, it answers `HTTP/1.1 200 OK` with the body "ok" (through s_server's stdin), as the Python test's fake
/// HTTPS server does. Killed on drop.
#[derive(Debug)]
pub struct TlsServer {
    pub port: u16,
    child: std::process::Child,
    out: Arc<Mutex<Vec<u8>>>,
}

impl TlsServer {
    pub fn start(openssl: &Path, cert: &Path, key: &Path) -> Option<TlsServer> {
        use std::process::{Command, Stdio};
        let port = closed_port();
        let mut child = Command::new(openssl)
            .args(["s_server", "-quiet", "-tls1_2", "-accept"])
            .arg(format!("127.0.0.1:{port}"))
            .arg("-cert")
            .arg(cert)
            .arg("-key")
            .arg(key)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let out = Arc::new(Mutex::new(Vec::new()));
        let mut stdout = child.stdout.take()?;
        let mut stdin = child.stdin.take()?;
        let o = out.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            let mut answered = false;
            while let Ok(n) = stdout.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let mut seen = o.lock().unwrap();
                seen.extend_from_slice(&buf[..n]);
                if !answered && whole_http_request(&seen) {
                    answered = true;
                    let reply = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                    let _ = stdin.write_all(reply).and_then(|()| stdin.flush());
                }
            }
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return Some(TlsServer { port, child, out });
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
        None
    }

    pub fn seen(&self) -> String {
        String::from_utf8_lossy(&self.out.lock().unwrap()).into_owned()
    }
}

/// True when `b` starts with a whole HTTP request: the head and as many body bytes as its Content-Length says.
fn whole_http_request(b: &[u8]) -> bool {
    let Some(end) = b.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&b[..end]);
    let length = head
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    b.len() >= end + 4 + length
}

impl Drop for TlsServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Run openssl with args in dir; false when it fails.
pub fn run_openssl(openssl: &Path, dir: &Path, args: &[&str]) -> bool {
    std::process::Command::new(openssl)
        .args(args)
        .current_dir(dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

// ------------------------------------------------------------------------------------------------ child runs

/// The env name that marks a child run of this test binary (the value is the test's name).
pub const CHILD_ENV: &str = "MM_T5_CHILD";

/// True inside the child run of `test` (see `run_child`).
pub fn is_child(test: &str) -> bool {
    std::env::var(CHILD_ENV).is_ok_and(|v| v == test)
}

/// Run this test binary again for the one test `test`, with extra environment and an optional working folder.
/// Rust 2024 makes `set_var` unsafe (and this crate forbids unsafe code), so a test that needs its own environment
/// (Python `mock.patch.dict(os.environ)`) does its work in a child process. Returns (success, stdout + stderr).
pub fn run_child(
    test: &str,
    env: &[(&str, String)],
    remove: &[&str],
    cwd: Option<&Path>,
) -> (bool, String) {
    let exe = std::env::current_exe().unwrap();
    let mut cmd = std::process::Command::new(exe);
    cmd.args([
        test,
        "--exact",
        "--nocapture",
        "--include-ignored",
        "--test-threads=1",
    ])
    .env(CHILD_ENV, test);
    for k in remove {
        cmd.env_remove(k);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let out = cmd.output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success() && text.contains("1 passed"), text)
}

/// The proxy variables Python's tests remove (A16).
pub const PROXY_VARS: [&str; 8] = [
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "ftp_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "FTP_PROXY",
];

// ------------------------------------------------------------------------------------------------ TempData

/// The checkout (the folder that holds core/, tests/, schemas/).
pub fn code_dir() -> PathBuf {
    std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")).unwrap()
}

/// tests/fixtures/<name> in the checkout (shared with the Python tests; read, never copied).
pub fn fixture(name: &str) -> PathBuf {
    code_dir().join("tests").join("fixtures").join(name)
}

/// Python `mmtest.TempData` for one test: a data folder with the test profile; HOME, MM_BASE, XDG_CONFIG_HOME, a
/// systemctl fixture and a fake gh (`--version` works, every other call fails and is logged) all inside the test's
/// own root. Because the environment cannot change inside a Rust test, the parent run makes the root and runs the
/// test body in a child run with that environment (`data_test!`).
#[derive(Debug)]
pub struct TempData {
    pub root: PathBuf,
    pub data: PathBuf,
}

const ROOT_ENV: &str = "MM_T5_ROOT";

impl TempData {
    /// Inside the child run of `test`: the TempData its parent made.
    pub fn child(test: &str) -> Option<TempData> {
        if !is_child(test) {
            return None;
        }
        let root = PathBuf::from(std::env::var(ROOT_ENV).unwrap());
        let data = root.join("data");
        Some(TempData { root, data })
    }

    /// The parent half: make the root, run the child with the environment (`{root}` in a value names the root),
    /// fail with the child's output when it fails, then remove the root.
    pub fn run(test: &str, extra: &[(&str, &str)]) {
        let dir = TempDir::new(&test.chars().take(30).collect::<String>());
        let root = dir.path().to_path_buf();
        let data = root.join("data");
        std::fs::create_dir_all(data.join("state")).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        let systemctl = dir.write("systemctl-fixture", b"#!/bin/sh\nexit 0\n", 0o700);
        let log = root.join("gh-calls.log");
        let gh = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n[ \"$1\" = \"--version\" ] && {{ echo \"gh version 0.0 (fake)\"; exit 0; }}\nexit 1\n",
            log.display()
        );
        let fake_gh = dir.write("fake-gh", gh.as_bytes(), 0o700);
        let t = TempData {
            root: root.clone(),
            data: data.clone(),
        };
        t.write_settings(&[]);
        let r = root.display().to_string();
        let mut env: Vec<(&str, String)> = vec![
            (ROOT_ENV, r.clone()),
            ("MM_DATA", data.display().to_string()),
            ("MM_BASE", root.join("base").display().to_string()),
            (
                "MM_PROFILE",
                fixture("profile-test.toml").display().to_string(),
            ),
            ("HOME", root.join("home").display().to_string()),
            ("XDG_CONFIG_HOME", root.join("config").display().to_string()),
            ("MM_SYSTEMCTL", systemctl.display().to_string()),
            ("MM_GH", fake_gh.display().to_string()),
            ("MM_CODE", code_dir().display().to_string()),
        ];
        for (k, v) in extra {
            env.push((k, v.replace("{root}", &r)));
        }
        let (ok, out) = run_child(test, &env, &["MM_GUARD", "MM_LAUNCHCTL"], None);
        assert!(ok, "child run of {test} failed:\n{out}");
    }

    /// settings.toml in the data folder: the fixed machine values (cores 10, floor 3, ceiling 10) and these flat
    /// overrides (Python `write_settings`), with its mtime one second later so a loaded Settings sees the change.
    pub fn write_settings(&self, over: &[(&str, serde_json::Value)]) {
        let mut all: Vec<(String, serde_json::Value)> = vec![
            ("slots.cores".into(), 10.into()),
            ("slots.floor".into(), 3.into()),
            ("slots.ceiling".into(), 10.into()),
        ];
        for (k, v) in over {
            match all.iter_mut().find(|(n, _)| n == k) {
                Some(e) => e.1 = v.clone(),
                None => all.push((k.to_string(), v.clone())),
            }
        }
        let mut secs: Vec<(String, Vec<(String, serde_json::Value)>)> = Vec::new();
        for (k, v) in all {
            let (sec, key) = k.split_once('.').unwrap();
            match secs.iter_mut().find(|(s, _)| s == sec) {
                Some(e) => e.1.push((key.to_string(), v)),
                None => secs.push((sec.to_string(), vec![(key.to_string(), v)])),
            }
        }
        let mut lines = Vec::new();
        for (sec, body) in secs {
            lines.push(format!("[{sec}]"));
            for (k, v) in body {
                lines.push(format!("{k} = {}", mm_base::pyjson::dumps_default(&v)));
            }
        }
        let p = self.data.join("settings.toml");
        let old = std::fs::metadata(&p).ok().and_then(|m| m.modified().ok());
        std::fs::write(&p, lines.join("\n") + "\n").unwrap();
        let when = old.unwrap_or_else(std::time::SystemTime::now) + Duration::from_secs(1);
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        f.set_modified(when).unwrap();
    }

    /// `mmcore.Settings().load()`.
    pub fn s(&self) -> mm_base::Settings {
        let mut st = mm_base::settings::SettingsFile::new(None, None).unwrap();
        st.load(true).cloned().expect("the test settings load")
    }

    /// `mmcore.load_profile()` (the test profile).
    pub fn profile(&self) -> serde_json::Map<String, serde_json::Value> {
        mm_base::profile::load_profile(None).unwrap()
    }

    /// `mmcore.path(*parts)`.
    pub fn path(&self, parts: &[&str]) -> PathBuf {
        let mut p = self.data.clone();
        for x in parts {
            p.push(x);
        }
        p
    }

    /// `mmcore.write_atomic(path, text)`, making the parent folders first.
    pub fn write(&self, path: &Path, text: &str) {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).unwrap();
        }
        mm_base::fs::write_atomic(path, text).unwrap();
    }

    /// `mmcore.read_json(path)`.
    pub fn read_json(&self, path: &Path) -> Option<serde_json::Value> {
        mm_base::fs::read_json(path)
    }

    /// Python `queue_dir(slots)`: the queue folder with launcher.py, slots, load.log and history.log.
    pub fn queue_dir(&self, slots: u32) -> PathBuf {
        let q = self.data.join("queue");
        std::fs::create_dir_all(q.join("queue")).unwrap();
        std::fs::copy(fixture("launcher.py"), q.join("launcher.py")).unwrap();
        std::fs::write(q.join("slots"), format!("{slots}\n")).unwrap();
        for f in ["load.log", "history.log"] {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(q.join(f))
                .unwrap();
        }
        q
    }

    /// The fake gh's calls (one line of arguments each), `--version` left out.
    pub fn gh_calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.root.join("gh-calls.log"))
            .unwrap_or_default()
            .lines()
            .filter(|l| *l != "--version")
            .map(str::to_string)
            .collect()
    }

    /// An executable script in the root (a fake command).
    pub fn script(&self, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = self.root.join(name);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
        p
    }
}

/// `time.time()`.
pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

/// A test whose body runs with a TempData environment in a child run:
/// `data_test!(#[ignore = "..."] name, env = [("MM_GUARD", "{root}/guard")], |t| { ... });`
#[macro_export]
macro_rules! data_test {
    ($(#[$m:meta])* $name:ident, env = [$(($k:expr, $v:expr)),* $(,)?], |$t:ident| $body:block) => {
        $(#[$m])*
        #[test]
        fn $name() {
            const NAME: &str = stringify!($name);
            if let Some($t) = $crate::TempData::child(NAME) {
                #[allow(unused_variables)]
                let $t = $t;
                $body
                return;
            }
            $crate::TempData::run(NAME, &[$(($k, $v)),*]);
        }
    };
    ($(#[$m:meta])* $name:ident, |$t:ident| $body:block) => {
        $crate::data_test!($(#[$m])* $name, env = [], |$t| $body);
    };
}

// ------------------------------------------------------------------------------------------------ shell words

/// `shlex.split(text)` (POSIX mode): white space splits words; single quotes keep everything; double quotes keep all
/// but `\"`, `\\`, `\$`, `` \` ``; a backslash outside quotes escapes the next character. Panics on an open quote.
pub fn shlex_split(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match it.next() {
                        Some('\'') => break,
                        Some(x) => word.push(x),
                        None => panic!("shlex: no closing quotation"),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match it.next() {
                        Some('"') => break,
                        Some('\\') => match it.peek() {
                            Some(&n) if "\"\\$`".contains(n) => {
                                word.push(n);
                                it.next();
                            }
                            _ => word.push('\\'),
                        },
                        Some(x) => word.push(x),
                        None => panic!("shlex: no closing quotation"),
                    }
                }
            }
            '\\' => {
                in_word = true;
                match it.next() {
                    Some(n) => word.push(n),
                    None => panic!("shlex: no escaped character"),
                }
            }
            c if c.is_whitespace() => {
                if in_word {
                    out.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        out.push(word);
    }
    out
}

/// `shlex.quote(s)`.
pub fn shlex_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".into();
    }
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c))
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

// ------------------------------------------------------------------------------------------------ fixtures

/// `mmtest.base_settings(**over)` as a flat map: the defaults with cores 10, floor 3, ceiling 10, and `over`.
pub fn base_flat(over: &[(&str, serde_json::Value)]) -> serde_json::Map<String, serde_json::Value> {
    let mut flat = mm_base::settings::defaults();
    for (k, v) in [
        ("slots.cores", 10),
        ("slots.floor", 3),
        ("slots.ceiling", 10),
    ] {
        flat.insert(k.into(), v.into());
    }
    for (k, v) in over {
        flat.insert(k.to_string(), v.clone());
    }
    flat
}

/// `mmtest.base_settings(**over)` as Settings.
pub fn base_settings(over: &[(&str, serde_json::Value)]) -> mm_base::Settings {
    mm_base::Settings::from_flat(base_flat(over)).unwrap()
}

/// `mmcore.stamp(record, mid=mid)`.
pub fn stamp(record: serde_json::Value, mid: &str) -> serde_json::Value {
    serde_json::Value::Object(mm_base::profile::stamp(
        record.as_object().unwrap(),
        None,
        Some(mid),
    ))
}

/// Set top-level keys of a JSON object (Python `dict(rec, **over)` / `rec.update(over)`).
pub fn with(mut v: serde_json::Value, over: &[(&str, serde_json::Value)]) -> serde_json::Value {
    for (k, x) in over {
        v[*k] = x.clone();
    }
    v
}

/// test_resources.FACTS.
pub fn facts() -> serde_json::Value {
    serde_json::json!({"cores": 12, "p_cores": 8, "e_cores": 4, "cpu_model": "Example M1 Pro", "ram_mb": 32768,
                       "disk_gb_total": 994.7})
}

/// test_resources.status_rec(now, **over).
pub fn status_rec(now: f64, over: &[(&str, serde_json::Value)]) -> serde_json::Value {
    let rec = stamp(
        serde_json::json!({
            "kind": "machine", "time": now, "state": "GREEN", "reasons": ["all readings in the green band"],
            "red_since": null, "mode": "observe", "slots": 6, "slots_would": 6, "busy": 3, "waiting": 0,
            "readings": {"free_pct": 50, "swap_used_mb": 100.0, "swap_total_mb": 2048.0, "comp_mb": 300.0,
                         "pressure": 1, "load5": 2.0, "sys_pct": 8.0, "cpu_pct": 41.27},
            "disk_gb": 210.4, "sampler": "fast", "alerts": {"ACTION": 0, "ATTENTION": 0, "INFO": 0},
            "facts": facts(), "calls": 2, "idle_minutes": null, "heartbeat": {"pid": 1, "tick": 3, "note": "ok"}}),
        "lab1",
    );
    with(rec, over)
}

/// test_resources.resources_doc(now, recs, **over): each record gets time=now.
pub fn resources_doc(
    now: f64,
    recs: &[serde_json::Value],
    over: &[(&str, serde_json::Value)],
) -> serde_json::Value {
    let recs: Vec<serde_json::Value> = recs
        .iter()
        .map(|r| with(r.clone(), &[("time", now.into())]))
        .collect();
    let doc = stamp(
        serde_json::json!({"kind": "resources", "time": now, "resources": recs}),
        "lab1",
    );
    with(doc, over)
}

/// test_fleet.machine_config(ident, **over).
pub fn machine_config(ident: &str, over: &[(&str, serde_json::Value)]) -> serde_json::Value {
    with(
        serde_json::json!({"id": ident, "status_url": "https://example.invalid/status.json",
            "kinds": {"go-test": 8, "other": 1}, "ssh_argv": ["ssh", ident],
            "start_argv": ["run-job", "--kind", "{kind}", "--shards", "{shards}"]}),
        over,
    )
}

// ------------------------------------------------------------------------------------------------ storage fixtures

/// Port of tests/storage_fixtures.py: valid fleet storage snapshots built only from the storage contract helpers
/// (mm-storage) and vectors/storage_*. Every record passes `mm_storage::model::valid` / `io::valid`.
pub mod fx {
    use serde_json::{Map, Value, json};

    pub const MID: &str = "test-machine";
    pub const NOW: f64 = 1_800_000_000.0;
    pub const BOOT: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
    pub const TICK: i64 = 100_000_000_000;
    pub const IO_CASES: [&str; 5] = [
        "actual-interval",
        "idle",
        "reset",
        "invalid-interval",
        "first-sample",
    ];

    /// The input of vectors/FUNCTION/CASE.json.
    pub fn vector(function: &str, case: &str) -> Value {
        let p = super::code_dir()
            .join("vectors")
            .join(function)
            .join(format!("{case}.json"));
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
        doc["input"].clone()
    }

    /// `mmstorage.storage_id(kind, "native", value)`.
    pub fn sid(kind: &str, value: &str) -> String {
        mm_storage::model::storage_id(kind, "native", value).unwrap()
    }

    pub fn disk() -> String {
        sid("device", "fixture-disk")
    }

    /// GROUP: the shared capacity container.
    pub fn group() -> String {
        sid("capacity", "fixture-container")
    }

    /// The options of `filesystem()` (Python keyword arguments).
    #[derive(Debug, Clone)]
    pub struct Fs<'a> {
        pub case: &'a str,
        pub fs_type: &'a str,
        pub read_only: Value,
        pub group: Value,
        pub reason: Option<&'a str>,
        pub category: &'a str,
        pub device_ids: Vec<String>,
    }

    impl Default for Fs<'_> {
        fn default() -> Self {
            Fs {
                case: "reserved-space",
                fs_type: "ext4",
                read_only: json!(false),
                group: Value::Null,
                reason: None,
                category: "local",
                device_ids: Vec::new(),
            }
        }
    }

    /// `filesystem(name, mounts, ...)`: capacity from vectors/storage_capacity/CASE; missing values get a reason.
    pub fn filesystem(name: &str, mounts: &[&str], o: Fs<'_>) -> Value {
        let i = vector("storage_capacity", o.case);
        let cap = mm_storage::model::capacity_value(
            &i["total_bytes"],
            &i["free_bytes"],
            &i["available_bytes"],
        )
        .unwrap()
        .to_value();
        let mut reason = o.reason.map(Value::from).unwrap_or(Value::Null);
        if cap.as_object().unwrap().values().any(Value::is_null) && reason.is_null() {
            reason = json!("unsupported");
        }
        let mut mounts: Vec<&str> = mounts.to_vec();
        mounts.sort();
        let mut ids = o.device_ids.clone();
        ids.sort();
        json!({"id": sid("filesystem", name), "fs_type": o.fs_type, "category": o.category, "mounts": mounts,
               "read_only": o.read_only, "device_ids": ids, "capacity_group": o.group, "capacity": cap,
               "capacity_reason": reason})
    }

    /// `filesystem(name, mounts)` with the defaults.
    pub fn fs(name: &str, mounts: &[&str]) -> Value {
        filesystem(name, mounts, Fs::default())
    }

    pub fn filesystems() -> Vec<Value> {
        let g = json!(group());
        vec![
            filesystem(
                "root",
                &["/"],
                Fs {
                    device_ids: vec![disk()],
                    ..Fs::default()
                },
            ),
            filesystem(
                "data",
                &["/data", "/Volumes/Data"],
                Fs {
                    fs_type: "apfs",
                    read_only: Value::Null,
                    group: g.clone(),
                    ..Fs::default()
                },
            ),
            filesystem(
                "other",
                &["/Volumes/Other"],
                Fs {
                    case: "full",
                    fs_type: "apfs",
                    read_only: json!(true),
                    group: g,
                    ..Fs::default()
                },
            ),
            filesystem(
                "remote",
                &["/mnt/remote"],
                Fs {
                    case: "unknown",
                    fs_type: "nfs",
                    category: "network",
                    ..Fs::default()
                },
            ),
            filesystem(
                "partial",
                &["/srv"],
                Fs {
                    case: "partial",
                    reason: Some("read_failed"),
                    ..Fs::default()
                },
            ),
            filesystem(
                "zero",
                &["/boot/efi"],
                Fs {
                    case: "zero",
                    fs_type: "vfat",
                    ..Fs::default()
                },
            ),
            filesystem(
                "large",
                &["/large"],
                Fs {
                    case: "exact-large-integer",
                    fs_type: "xfs",
                    ..Fs::default()
                },
            ),
        ]
    }

    /// `capacity_record(machine_id, time, rows, state, reason)`.
    pub fn capacity_record(
        machine_id: &str,
        time: f64,
        rows: Option<Vec<Value>>,
        state: &str,
        reason: Option<&str>,
    ) -> Value {
        let mut rows = rows.unwrap_or_else(filesystems);
        if state == "UNKNOWN" {
            rows.clear();
        }
        let devices = if rows.is_empty() {
            json!([])
        } else {
            json!([{"id": disk(), "name": "disk0", "kind": "block", "size_bytes": 1000}])
        };
        rows.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        let record = json!({"schema_version": 1, "machine_id": machine_id, "time": time, "state": state,
                            "reason": reason, "devices": devices, "filesystems": rows});
        assert!(mm_storage::model::valid(&record), "invalid storage fixture");
        record
    }

    pub fn capacity_default() -> Value {
        capacity_record(MID, NOW, None, "OK", None)
    }

    /// `mmstorage_io.counters(**v)`: the four counters in order.
    fn counters(v: &Value) -> Value {
        assert!(
            mm_storage::io::Counters::from_value(v).is_some(),
            "invalid counters {v}"
        );
        let mut m = Map::new();
        for k in mm_storage::io::COUNTERS {
            m.insert(k.into(), v[k].clone());
        }
        Value::Object(m)
    }

    fn num(v: f64) -> mm_storage::num::Num {
        mm_storage::num::Num::from_value(&json!(v)).unwrap()
    }

    /// `io_record(machine_id, time, cases, state, reason)`: device rates from vectors/storage_io_rates/CASE.
    pub fn io_record(
        machine_id: &str,
        time: f64,
        cases: &[&str],
        state: &str,
        reason: Option<&str>,
    ) -> Value {
        let mut record = if state == "UNKNOWN" {
            mm_storage::io::envelope(
                machine_id,
                num(time),
                mm_storage::num::Num::Int(1),
                Some(reason.unwrap_or("unsupported")),
            )
        } else {
            let (mut before, mut after) = (Vec::new(), Vec::new());
            for (index, case) in cases.iter().enumerate() {
                let data = vector("storage_io_rates", case);
                let elapsed = data["elapsed_s"].as_f64().unwrap();
                let end = TICK + (elapsed * 1e9) as i64;
                let row = json!({"key": format!("8:{}", 16 * index), "generation": "1", "name": case,
                                 "scope": "whole_device", "time": time, "monotonic_ns": end,
                                 "counters": counters(&data["after"]), "reason": null});
                after.push(row.clone());
                if !data["before"].is_null() {
                    let mut b = row;
                    b["time"] = json!(time - elapsed);
                    b["monotonic_ns"] = json!(TICK);
                    b["counters"] = counters(&data["before"]);
                    before.push(b);
                }
            }
            let source = |t: f64, mono: i64, devices: Vec<Value>| {
                json!({"boot": BOOT, "domain": "fixture-v1", "state": "OK", "reason": null, "time": t,
                       "monotonic_ns": mono, "devices": devices})
            };
            let b = source(time - 1.0, TICK, before);
            let a = source(time, TICK + 1_000_000_000, after);
            let mut r = mm_storage::io::observation(
                machine_id,
                Some(&b),
                &a,
                mm_storage::num::Num::Int(1),
                None,
            )
            .unwrap();
            if state != "OK" {
                r["state"] = json!(state);
                r["reason"] = json!(reason.unwrap_or("timeout"));
            }
            r
        };
        assert!(
            mm_storage::io::valid(&record),
            "invalid storage I/O fixture"
        );
        if record.get("machine_id").is_none() {
            record["machine_id"] = json!(machine_id);
        }
        record
    }

    pub fn io_default() -> Value {
        io_record(MID, NOW, &IO_CASES, "OK", None)
    }

    /// `snapshot(machine_id, time, capacity, io)`.
    pub fn snapshot_of(
        machine_id: &str,
        time: f64,
        capacity: Option<Value>,
        io: Option<Value>,
    ) -> Value {
        let capacity =
            capacity.unwrap_or_else(|| capacity_record(machine_id, time, None, "OK", None));
        let io = io.unwrap_or_else(|| io_record(machine_id, time, &IO_CASES, "OK", None));
        let t = capacity["time"]
            .as_f64()
            .unwrap()
            .min(io["time"].as_f64().unwrap());
        json!({"kind": "storage_snapshot", "schema_version": 1, "machine_id": machine_id, "time": t,
               "capacity": capacity, "io": io})
    }

    /// `snapshot()`.
    pub fn snapshot() -> Value {
        snapshot_of(MID, NOW, None, None)
    }

    /// `device_id(name)`: the id of the device named `name` in the default I/O record.
    pub fn device_id(name: &str) -> String {
        io_default()["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["name"] == name)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    }
}

// ------------------------------------------------------------------------------------------------ Prometheus helpers

/// The helpers of tests/test_metrics.py, shared by the metrics and storage-metrics ports.
pub mod prom {
    use std::collections::BTreeMap;

    use serde_json::{Value, json};

    pub const NOW: f64 = 1_800_000_000.0;
    pub const MID: &str = "test-machine";

    /// `machine(**over)`: a status record of MID.
    pub fn machine(over: &[(&str, Value)]) -> Value {
        super::with(super::status_rec(NOW, &[("machine_id", json!(MID))]), over)
    }

    /// `resource(**over)`.
    pub fn resource(over: &[(&str, Value)]) -> Value {
        super::with(
            json!({"resource": "pool", "id": "workers", "location": "cloud", "state": "GREEN", "read_time": NOW,
                   "stale_after_s": 60, "capacity": {"unit": "credits", "total": 100, "left": 80, "reserve": 10},
                   "load": {"running": 2, "queued": 3}, "values": [{"key": "busy", "value": true}]}),
            over,
        )
    }

    /// `document(*records, **over)`: `resources_doc(NOW, records, machine_id=MID, **over)`.
    pub fn document(records: &[Value], over: &[(&str, Value)]) -> Value {
        let mut all: Vec<(&str, Value)> = vec![("machine_id", json!(MID))];
        all.extend(over.iter().cloned());
        super::resources_doc(NOW, records, &all)
    }

    /// `samples(text)`: series -> value text.
    pub fn samples(text: &str) -> BTreeMap<String, String> {
        text.lines()
            .filter(|l| !l.starts_with('#'))
            .map(|l| {
                let (k, v) = l.rsplit_once(' ').unwrap();
                (k.to_string(), v.to_string())
            })
            .collect()
    }

    /// `metric(text, name, **labels)`: the value of one series (labels sorted by name).
    pub fn metric(text: &str, name: &str, labels: &[(&str, &str)]) -> f64 {
        let mut labels = labels.to_vec();
        labels.sort();
        let inner: Vec<String> = labels.iter().map(|(k, v)| format!("{k}=\"{v}\"")).collect();
        let key = format!("machine_manager_{name}{{{}}}", inner.join(","));
        samples(text)
            .get(&key)
            .unwrap_or_else(|| panic!("no series {key}"))
            .parse()
            .unwrap()
    }
}

// ------------------------------------------------------------------------------------------------ HTTP client

/// One HTTP response as `http.client` returns it: status, headers in order (names as sent), body.
#[derive(Debug, Clone)]
pub struct HttpReply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpReply {
    /// `dict(res.getheaders())[name]`: exact name, the last one wins.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

fn host_port(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Send raw request bytes to host:port (5 s timeout), read to EOF and parse the response. A HEAD reply has no body,
/// as in `http.client`.
pub fn http_send(host: &str, port: u16, raw: &[u8]) -> HttpReply {
    use std::io::{Read, Write};
    let addr = host_port(host, port);
    let mut conn = std::net::TcpStream::connect(&addr).unwrap();
    conn.set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    conn.set_write_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    conn.write_all(raw).unwrap();
    let mut data = Vec::new();
    conn.read_to_end(&mut data).unwrap();
    let head = data
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("no end of headers");
    let text = String::from_utf8_lossy(&data[..head]).to_string();
    let mut lines = text.split("\r\n");
    let status_line = lines.next().unwrap();
    let status: u16 = status_line.split(' ').nth(1).unwrap().parse().unwrap();
    let headers = lines
        .map(|l| {
            let (k, v) = l.split_once(':').unwrap();
            (k.to_string(), v.trim().to_string())
        })
        .collect();
    let body = if raw.starts_with(b"HEAD ") {
        Vec::new()
    } else {
        data[head + 4..].to_vec()
    };
    HttpReply {
        status,
        headers,
        body,
    }
}

/// `http.client.HTTPConnection(host, port).request(method, path, headers=headers)`: HTTP/1.1 with
/// `Host: host:port` (unless `headers` holds a Host) and `Accept-Encoding: identity`.
pub fn http_request(
    host: &str,
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
) -> HttpReply {
    let mut raw = format!("{method} {path} HTTP/1.1\r\n");
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
        raw.push_str(&format!("Host: {}\r\n", host_port(host, port)));
    }
    raw.push_str("Accept-Encoding: identity\r\n");
    for (k, v) in headers {
        raw.push_str(&format!("{k}: {v}\r\n"));
    }
    raw.push_str("\r\n");
    http_send(host, port, raw.as_bytes())
}

/// Every file under `dir` (relative path -> bytes), as `{p.relative_to(dir): p.read_bytes() for p in rglob("*")}`.
pub fn file_tree(dir: &std::path::Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    fn walk(
        base: &std::path::Path,
        dir: &std::path::Path,
        out: &mut std::collections::BTreeMap<String, Vec<u8>>,
    ) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            let Ok(meta) = std::fs::metadata(&p) else {
                continue;
            };
            if meta.is_dir() {
                if !std::fs::symlink_metadata(&p)
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(false)
                {
                    walk(base, &p, out);
                }
            } else if meta.is_file() {
                let rel = p.strip_prefix(base).unwrap().to_string_lossy().to_string();
                out.insert(rel, std::fs::read(&p).unwrap());
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

// ------------------------------------------------------------------------------------------------ plist

/// `plistlib.loads(data)` for the flat XML plists in monitoring/: one `<dict>` of string, integer, true/false and
/// string-array values. Panics on anything else (a shape the tests do not expect).
pub fn plist_dict(text: &str) -> serde_json::Map<String, serde_json::Value> {
    let unescape = |s: &str| {
        s.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&amp;", "&")
    };
    let body = text
        .split_once("<plist version=\"1.0\">")
        .and_then(|(_, rest)| rest.trim_start().strip_prefix("<dict>"))
        .and_then(|rest| rest.rsplit_once("</dict>"))
        .map(|(inner, _)| inner)
        .expect("an XML plist with one dict");
    let item = regex::Regex::new(
        r"(?s)\A\s*<key>([^<]*)</key>\s*(?:<string>([^<]*)</string>|<integer>(-?[0-9]+)</integer>|<(true|false)/>|<array>(.*?)</array>)",
    )
    .unwrap();
    let string = regex::Regex::new(r"(?s)\A\s*<string>([^<]*)</string>").unwrap();
    let mut out = serde_json::Map::new();
    let mut rest = body;
    while !rest.trim().is_empty() {
        let c = item
            .captures(rest)
            .unwrap_or_else(|| panic!("unexpected plist text: {:.60}", rest.trim()));
        let value = if let Some(s) = c.get(2) {
            serde_json::Value::from(unescape(s.as_str()))
        } else if let Some(i) = c.get(3) {
            serde_json::Value::from(i.as_str().parse::<i64>().unwrap())
        } else if let Some(b) = c.get(4) {
            serde_json::Value::from(b.as_str() == "true")
        } else {
            let mut items = Vec::new();
            let mut a = c.get(5).unwrap().as_str();
            while !a.trim().is_empty() {
                let s = string
                    .captures(a)
                    .unwrap_or_else(|| panic!("unexpected plist array text: {:.60}", a.trim()));
                items.push(serde_json::Value::from(unescape(&s[1])));
                a = &a[s.get(0).unwrap().end()..];
            }
            serde_json::Value::from(items)
        };
        assert!(
            out.insert(unescape(&c[1]), value).is_none(),
            "duplicate plist key"
        );
        rest = &rest[c.get(0).unwrap().end()..];
    }
    out
}
