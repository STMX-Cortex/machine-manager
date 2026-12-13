// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_notify_send.py (core/mmnotify_send.py; crate mm-notify, C10).
//!
//! read_secret: strict secret files. check_url: the URL rules. render: the exact ntfy and Pushover requests,
//! bounds, cleaning, no header injection. deliver: a local fake HTTP server on 127.0.0.1 port 0 (never the internet,
//! never a real service: mm notify is live): status mapping, no redirects, total timeout, capped reads, a detail
//! without secrets. The Python file's assumptions A1-A28 apply; each test names the ones it rests on.
//! Tests that need their own environment (proxy variables, SSL_CERT_FILE, MM_PROFILE, HOME) run in a child process
//! of this test binary (`mm_tests_ext::run_child`). NOT-PORTED.md lists the Python cases that patch Python internals.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::io::Write;
use std::net::TcpStream;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mm_base::MmError;
use mm_base::text::{CUT_MARK, clean, mask, text_line_max};
use mm_tests_ext::{
    FakeHttp, Release, Request, Respond, Rng, TempDir, chars_slice, clen, form_first, has_bad,
    is_child, parse_qs, parts, reply, run_child, unquote_plus,
};
use regex::Regex;
use serde_json::{Map, Value, json};

/// The adapter: the only place that names the mm-notify API. Unwired functions panic.
mod api {
    use mm_base::MmError;
    use serde_json::{Map, Value};
    use std::path::Path;

    /// `render()`'s (url, headers, body).
    #[derive(Debug, Clone)]
    pub struct Rendered {
        pub url: String,
        pub headers: Vec<(String, String)>,
        pub body: Vec<u8>,
    }

    /// A JSON map, or None for Null (Python None); another kind is a test bug.
    fn opt_map(v: &Value) -> Option<&Map<String, Value>> {
        match v {
            Value::Null => None,
            Value::Object(m) => Some(m),
            other => panic!("the test passes {other} where Python passes a dict or None"),
        }
    }

    /// `render()`'s view of a message text: None is "", a str is itself. Python's str() of other kinds is not
    /// used by these tests, so it is a test bug here.
    fn text(m: &Map<String, Value>, key: &str) -> String {
        match m.get(key) {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(other) => {
                panic!("msg[{key}] = {other}: str() of a non-string is not mapped by this adapter")
            }
        }
    }

    /// The message dict as `render()` reads it: a non-dict is {}, a non-str level is no level (E_USAGE), a
    /// non-list tags is [], non-str tags are dropped (as `_tags` drops them).
    fn msg(v: &Value) -> mm_notify::Msg {
        let empty = Map::new();
        let m = v.as_object().unwrap_or(&empty);
        mm_notify::Msg {
            title: text(m, "title"),
            text: text(m, "text"),
            level: m
                .get("level")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            sender: text(m, "sender"),
            tags: m
                .get("tags")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    fn cfg(v: &Value) -> Map<String, Value> {
        opt_map(v).cloned().unwrap_or_default()
    }

    /// `mmnotify_send.read_secret(path, service)`.
    pub fn read_secret(path: &Path, service: Option<&str>) -> Result<Map<String, Value>, MmError> {
        let path = path.to_str().expect("a UTF-8 temp path");
        mm_notify::read_secret(path, service)
    }

    /// `mmnotify_send.check_url(url)`.
    pub fn check_url(url: &str) -> bool {
        mm_notify::check_url(url)
    }

    /// `mmnotify_send.render(cfg, secret, msg)`; secret Null = None.
    pub fn render(cfg: &Value, secret: &Value, msg: &Value) -> Result<Rendered, MmError> {
        let r = mm_notify::render(&self::cfg(cfg), opt_map(secret), &self::msg(msg))?;
        Ok(Rendered {
            url: r.url,
            headers: r.headers,
            body: r.body,
        })
    }

    /// `mmnotify_send.deliver(cfg, secret, msg, timeout_s)`: the result dict {ok, status, error, detail}.
    pub fn deliver(
        cfg: &Value,
        secret: &Value,
        msg: &Value,
        timeout_s: f64,
    ) -> Result<Value, MmError> {
        let r = mm_notify::deliver(&self::cfg(cfg), opt_map(secret), &self::msg(msg), timeout_s)?;
        Ok(
            serde_json::json!({"ok": r.ok, "status": r.status, "error": r.error, "detail": r.detail}),
        )
    }
}

const NTFY_TOKEN: &str = "tk_QzSecretMarker9x8w7v6u5t4s3";
const PO_APP: &str = "AppMarkerQz7Wx3Vy5Ut1Sr9Pq2";
const PO_USER: &str = "UserMarkerKj2Hg4Fd6Sa8Lm0Np";
const MARKER: &str = "Zq9FileContentMarker";
const BODY_MARK: &str = "BodyMarkerZq7";
const TITLE_MARK: &str = "TitleMarkerWv4";
const REASON_TOKEN: &str = "tk_q7ZxW9vB2nM4kP8lR3tY6hJ1";
const TAG_TOKEN: &str = "tk_aB3dE5fG7hJ9kL1mN2pQ4rS6tU8vW"; // 32 characters: also a valid tag
const ALL_SECRETS: [&str; 5] = [NTFY_TOKEN, PO_APP, PO_USER, REASON_TOKEN, TAG_TOKEN];
const PUSHOVER_DEFAULT: &str = "https://api.pushover.net/1/messages.json";

fn tag_re() -> Regex {
    Regex::new(r"^[A-Za-z0-9_-]{1,32}$").unwrap()
}

fn ntfy_cfg(url: &str, over: &[(&str, Value)]) -> Value {
    let mut cfg = json!({"enabled": true, "service": "ntfy", "url": url, "topic": "mm-alerts",
        "alert_levels": ["ATTENTION", "ACTION"], "ring_levels": ["ACTION"], "send_cleared": true,
        "alerts_per_hour": 30, "timeout_s": 10, "ring_retry_s": 60, "ring_expire_s": 1800});
    for (k, v) in over {
        cfg[*k] = v.clone();
    }
    cfg
}

fn ntfy() -> Value {
    ntfy_cfg("https://ntfy.example.net", &[])
}

fn pushover_cfg(url: Option<&str>) -> Value {
    let mut cfg = json!({"enabled": true, "service": "pushover",
        "secret_file": "~/.config/machine-manager/notify-secret.json",
        "alert_levels": ["ATTENTION", "ACTION"], "ring_levels": ["ACTION"], "send_cleared": true,
        "alerts_per_hour": 30, "timeout_s": 10, "ring_retry_s": 45, "ring_expire_s": 900});
    if let Some(u) = url {
        cfg["url"] = json!(u);
    }
    cfg
}

fn po_secret() -> Value {
    json!({"app_token": PO_APP, "user_key": PO_USER})
}

fn tok(t: &str) -> Value {
    json!({ "token": t })
}

fn msg(over: &[(&str, Value)]) -> Value {
    let mut m = json!({"title": "Build done", "text": "All 12 checks passed.", "level": "normal",
        "sender": "agent-x", "tags": ["ci", "build"]});
    for (k, v) in over {
        m[*k] = v.clone();
    }
    m
}

/// Every value of the header `name` (case-insensitive) (A5).
fn header(headers: &[(String, String)], name: &str) -> Vec<String> {
    headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.clone())
        .collect()
}

fn latin1(v: &str) -> bool {
    v.chars().all(|c| u32::from(c) <= 0xff)
}

/// 4e.1 (A28): the input was `head` (whole words) and one word past the pre-mask cut. The message is `head` (white
/// space at the end may go), or `head` and CUT_MARK, or empty with no head.
fn assert_cut_at_word(head: &str, message: &str) {
    assert!(clen(message) <= 1000);
    let run = message.strip_suffix(CUT_MARK).unwrap_or(message);
    assert_eq!(
        mm_base::py::rstrip(run, None),
        mm_base::py::rstrip(head, None),
        "the message keeps a piece of the cut word or loses whole words: {:?}",
        chars_slice(message, clen(message).saturating_sub(40), clen(message))
    );
}

/// One word of n lowercase letters.
fn distinct_word(rng: &mut Rng, n: usize) -> String {
    rng.string(mm_tests_ext::LOWER, n)
}

fn fields_of(service: &str, body: &[u8]) -> Map<String, Value> {
    if service == "ntfy" {
        serde_json::from_slice::<Value>(body)
            .unwrap()
            .as_object()
            .unwrap()
            .clone()
    } else {
        form_first(body)
    }
}

// --------------------------------------------------------------------------------------------- read_secret

fn refused(path: &Path, service: Option<&str>, marker: Option<&str>) -> MmError {
    let e = api::read_secret(path, service).expect_err("read_secret must refuse this file");
    assert_eq!(e.code, "E_NOTIFY_SECRET");
    let text = e.to_string();
    assert!(text.starts_with("E_NOTIFY_SECRET "), "{text}");
    assert!(text.contains("; fix: "), "{text}");
    if let Some(m) = marker {
        assert!(
            !text.contains(m),
            "the error text never includes file content: {text}"
        );
    }
    e
}

fn refused_marker(path: &Path, service: &str) -> MmError {
    refused(path, Some(service), Some(MARKER))
}

fn token_of(path: &Path, service: &str, key: &str) -> String {
    api::read_secret(path, Some(service)).unwrap()[key]
        .as_str()
        .unwrap()
        .to_string()
}

/// Python `json.dumps` of a small secret document (", " and ": " separators).
fn dumps(v: &Value) -> String {
    mm_base::pyjson::dumps_default(v)
}

/// test_notify_send.py ReadSecret.test_regular_files_are_read (A3)
#[test]
fn read_secret_regular_files_are_read() {
    let d = TempDir::new("notify-send");
    let p = d.write("secret.json", dumps(&tok(NTFY_TOKEN)).as_bytes(), 0o600);
    assert_eq!(token_of(&p, "ntfy", "token"), NTFY_TOKEN);
    let p = d.write("po.json", dumps(&po_secret()).as_bytes(), 0o600);
    let got = api::read_secret(&p, Some("pushover")).unwrap();
    assert_eq!(
        (got["app_token"].as_str(), got["user_key"].as_str()),
        (Some(PO_APP), Some(PO_USER))
    );
}

/// test_notify_send.py ReadSecret.test_owner_only_modes_are_accepted
#[test]
fn read_secret_owner_only_modes_are_accepted() {
    let d = TempDir::new("notify-send");
    for mode in [0o600, 0o400, 0o700] {
        let p = d.write(
            &format!("m{mode:o}.json"),
            dumps(&tok("abc")).as_bytes(),
            mode,
        );
        assert_eq!(token_of(&p, "ntfy", "token"), "abc", "mode {mode:o}");
    }
}

/// test_notify_send.py ReadSecret.test_group_or_other_bits_are_refused
#[test]
fn read_secret_group_or_other_bits_are_refused() {
    let d = TempDir::new("notify-send");
    for mode in [0o640, 0o604, 0o620, 0o602, 0o610, 0o601, 0o644, 0o666] {
        let p = d.write(
            &format!("m{mode:o}.json"),
            dumps(&tok(MARKER)).as_bytes(),
            mode,
        );
        refused_marker(&p, "ntfy");
    }
}

/// test_notify_send.py ReadSecret.test_symlink_is_refused_even_to_a_good_file
#[test]
fn read_secret_symlink_is_refused_even_to_a_good_file() {
    let d = TempDir::new("notify-send");
    let good = d.write("secret.json", dumps(&tok(MARKER)).as_bytes(), 0o600);
    let link = d.join("link.json");
    std::os::unix::fs::symlink(&good, &link).unwrap();
    refused_marker(&link, "ntfy");
}

/// test_notify_send.py ReadSecret.test_directory_is_refused
#[test]
fn read_secret_directory_is_refused() {
    use std::os::unix::fs::DirBuilderExt;
    let d = TempDir::new("notify-send");
    let dir = d.join("dir.json");
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    refused_marker(&dir, "ntfy");
}

/// test_notify_send.py ReadSecret.test_missing_file_is_refused (A1)
#[test]
fn read_secret_missing_file_is_refused() {
    let d = TempDir::new("notify-send");
    refused_marker(&d.join("absent.json"), "ntfy");
}

/// test_notify_send.py ReadSecret.test_fifo_is_refused_without_blocking
#[test]
fn read_secret_fifo_is_refused_without_blocking() {
    let d = TempDir::new("notify-send");
    let p = d.join("fifo.json");
    let made = std::process::Command::new("mkfifo")
        .args(["-m", "600"])
        .arg(&p)
        .status()
        .unwrap();
    assert!(made.success(), "mkfifo");
    let (tx, rx) = std::sync::mpsc::channel();
    let p2 = p.clone();
    std::thread::spawn(move || {
        let _ = tx.send(api::read_secret(&p2, Some("ntfy")));
    });
    match rx.recv_timeout(Duration::from_secs(3)) {
        Ok(r) => assert_eq!(r.expect_err("a FIFO is refused").code, "E_NOTIFY_SECRET"),
        Err(_) => {
            // the reader sees end of file and returns
            let _ = std::fs::OpenOptions::new().write(true).open(&p);
            panic!("read_secret blocked on a FIFO");
        }
    }
}

/// test_notify_send.py ReadSecret.test_other_owner_is_refused (A2). Python fakes another uid with mock; Rust cannot,
/// so it reads a regular file that root owns (/etc/hosts), with the same result. Skipped when run as root.
#[test]
fn read_secret_other_owner_is_refused() {
    use std::os::unix::fs::MetadataExt;
    let hosts = Path::new("/etc/hosts");
    let Ok(meta) = std::fs::metadata(hosts) else {
        eprintln!("skipped: no /etc/hosts");
        return;
    };
    let mine = TempDir::new("notify-send");
    let own = std::fs::metadata(mine.path()).unwrap().uid();
    if own == 0 || meta.uid() == own {
        eprintln!("skipped: running as the owner of /etc/hosts");
        return;
    }
    refused(hosts, Some("ntfy"), None);
}

/// test_notify_send.py ReadSecret.test_size_limit_is_4096_bytes
#[test]
fn read_secret_size_limit_is_4096_bytes() {
    let d = TempDir::new("notify-send");
    let doc = dumps(&tok("abc"));
    let exact = format!("{doc}{}", " ".repeat(4096 - doc.len()));
    let p = d.write("exact.json", exact.as_bytes(), 0o600);
    assert_eq!(std::fs::metadata(&p).unwrap().len(), 4096);
    assert_eq!(token_of(&p, "ntfy", "token"), "abc");
    let over = format!("{doc}{}", " ".repeat(4097 - doc.len()));
    let p = d.write("over.json", over.as_bytes(), 0o600);
    refused(&p, Some("ntfy"), None);
    let big = dumps(&json!({"token": MARKER, "pad": "x".repeat(5000)}));
    refused_marker(&d.write("big.json", big.as_bytes(), 0o600), "ntfy");
}

/// test_notify_send.py ReadSecret.test_bad_json_is_refused
#[test]
fn read_secret_bad_json_is_refused() {
    let d = TempDir::new("notify-send");
    let mut not_utf8 = b"{\"token\": \"\xff\xfe".to_vec();
    not_utf8.extend_from_slice(MARKER.as_bytes());
    not_utf8.extend_from_slice(b"\"}");
    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "truncated",
            format!("{{\"token\": \"{MARKER}\"").into_bytes(),
        ),
        ("not json", format!("token={MARKER}").into_bytes()),
        (
            "duplicate keys",
            format!("{{\"token\": \"abc\", \"token\": \"{MARKER}\"}}").into_bytes(),
        ),
        (
            "nan",
            format!("{{\"token\": NaN, \"x\": \"{MARKER}\"}}").into_bytes(),
        ),
        (
            "infinity",
            format!("{{\"token\": Infinity, \"x\": \"{MARKER}\"}}").into_bytes(),
        ),
        (
            "minus infinity",
            format!("{{\"token\": -Infinity, \"x\": \"{MARKER}\"}}").into_bytes(),
        ),
        ("array", format!("[\"{MARKER}\"]").into_bytes()),
        ("string", format!("\"{MARKER}\"").into_bytes()),
        ("number", b"12345".to_vec()),
        ("null", b"null".to_vec()),
        ("empty", b"".to_vec()),
        ("not utf-8", not_utf8),
    ];
    for (name, content) in cases {
        let p = d.write(&format!("{}.json", name.replace(' ', "-")), &content, 0o600);
        let e = api::read_secret(&p, Some("ntfy")).expect_err(name);
        assert_eq!(e.code, "E_NOTIFY_SECRET", "{name}");
        assert!(!e.to_string().contains(MARKER), "{name}: {e}");
        assert!(e.to_string().contains("; fix: "), "{name}");
    }
}

/// test_notify_send.py ReadSecret.test_unknown_keys_are_refused
#[test]
fn read_secret_unknown_keys_are_refused() {
    let d = TempDir::new("notify-send");
    let cases = [
        ("ntfy", json!({"token": "abc", "extra": MARKER})),
        (
            "ntfy",
            json!({"app_token": PO_APP, "user_key": PO_USER, "x": MARKER}),
        ),
        ("ntfy", json!({"app_token": MARKER, "user_key": PO_USER})),
        (
            "pushover",
            json!({"app_token": PO_APP, "user_key": PO_USER, "extra": MARKER}),
        ),
        (
            "pushover",
            json!({"token": MARKER, "app_token": PO_APP, "user_key": PO_USER}),
        ),
    ];
    for (i, (service, doc)) in cases.iter().enumerate() {
        refused_marker(
            &d.write(&format!("u{i}.json"), dumps(doc).as_bytes(), 0o600),
            service,
        );
    }
}

/// test_notify_send.py ReadSecret.test_ntfy_token_forms (A4)
#[test]
fn read_secret_ntfy_token_forms() {
    let d = TempDir::new("notify-send");
    let good = [
        "a".to_string(),
        "abc123".to_string(),
        format!("tk_{}", "A1b2C3".repeat(4)),
        "abc-def_ghi".to_string(),
        "tk_x".to_string(),
        "T".repeat(128),
        format!("tk_{}", "z".repeat(125)),
    ];
    for (i, t) in good.iter().enumerate() {
        let p = d.write(&format!("g{i}.json"), dumps(&tok(t)).as_bytes(), 0o600);
        assert_eq!(&token_of(&p, "ntfy", "token"), t);
    }
    let bad = [
        String::new(),
        format!("{MARKER}{}", "a".repeat(120)),
        format!("tk_{MARKER}{}", "z".repeat(117)),
        format!("{MARKER} space"),
        format!("{MARKER}.dot"),
        format!("{MARKER}/slash"),
        format!("{MARKER}t\u{f6}k"),
        format!("{MARKER}\nline"),
        format!("{MARKER}\r"),
        format!("{MARKER}+plus"),
        format!("{MARKER}="),
        format!("{MARKER}:"),
    ];
    for (i, t) in bad.iter().enumerate() {
        refused_marker(
            &d.write(&format!("b{i}.json"), dumps(&tok(t)).as_bytes(), 0o600),
            "ntfy",
        );
    }
    for (i, value) in [
        json!(12345),
        Value::Null,
        json!(true),
        json!(["x"]),
        json!({"t": "x"}),
    ]
    .iter()
    .enumerate()
    {
        let doc = json!({ "token": value });
        refused_marker(
            &d.write(&format!("t{i}.json"), dumps(&doc).as_bytes(), 0o600),
            "ntfy",
        );
    }
}

/// test_notify_send.py ReadSecret.test_pushover_key_forms
#[test]
fn read_secret_pushover_key_forms() {
    let d = TempDir::new("notify-send");
    let good = [
        ("a".to_string(), "b".to_string()),
        ("A".repeat(64), "z9".repeat(32)),
        (PO_APP.to_string(), PO_USER.to_string()),
    ];
    for (i, (app, user)) in good.iter().enumerate() {
        let p = d.write(
            &format!("g{i}.json"),
            dumps(&json!({"app_token": app, "user_key": user})).as_bytes(),
            0o600,
        );
        let got = api::read_secret(&p, Some("pushover")).unwrap();
        assert_eq!(
            (
                got["app_token"].as_str().unwrap(),
                got["user_key"].as_str().unwrap()
            ),
            (app.as_str(), user.as_str())
        );
    }
    let bad_values = [
        json!(""),
        json!(format!("{MARKER}{}", "a".repeat(50))),
        json!(format!("{MARKER}-dash")),
        json!(format!("{MARKER}_under")),
        json!(format!("{MARKER} sp")),
        json!(format!("tk_{MARKER}")),
        json!(format!("{MARKER}\u{e9}")),
        json!(123),
        Value::Null,
    ];
    let mut n = 0;
    for value in &bad_values {
        for (field, other) in [("app_token", "user_key"), ("user_key", "app_token")] {
            let mut doc = Map::new();
            doc.insert(field.into(), value.clone());
            doc.insert(other.into(), json!("Good123"));
            n += 1;
            let p = d.write(
                &format!("b{n}.json"),
                dumps(&Value::Object(doc)).as_bytes(),
                0o600,
            );
            refused_marker(&p, "pushover");
        }
    }
    for (i, doc) in [
        json!({"app_token": PO_APP}),
        json!({"user_key": PO_USER}),
        json!({}),
    ]
    .iter()
    .enumerate()
    {
        let p = d.write(&format!("m{i}.json"), dumps(doc).as_bytes(), 0o600);
        refused(&p, Some("pushover"), None);
    }
}

// --------------------------------------------------------------------------------------------- check_url

/// test_notify_send.py CheckUrl.test_accepted
#[test]
fn check_url_accepted() {
    for url in [
        "https://ntfy.example.net",
        "https://ntfy.example.net/",
        "https://ntfy.example.net:8443/base",
        "https://api.pushover.net/1/messages.json",
        "https://[2001:db8::1]:8443",
        "http://127.0.0.1",
        "http://127.0.0.1:8080",
        "http://127.0.0.1:8080/ntfy",
        "http://[::1]",
        "http://[::1]:8080/",
        "http://localhost",
        "http://localhost:2586",
        "https://127.0.0.1:8443",
        "https://localhost",
    ] {
        assert!(api::check_url(url), "{url}");
    }
}

/// test_notify_send.py CheckUrl.test_refused (the last three: A15)
#[test]
fn check_url_refused() {
    for url in [
        "http://ntfy.example.net",
        "http://10.0.0.1",
        "http://192.168.1.10:8080",
        "http://0.0.0.0",
        "http://localhost.example.net",
        "http://127.0.0.1.example.net",
        "http://[2001:db8::1]",
        "https://user:pw@example.com",
        "https://user@example.com",
        "http://127.0.0.1@example.com",
        "https://:pw@example.com",
        "http://localhost:80@example.com",
        "https://ntfy.example.net/?a=1",
        "https://ntfy.example.net/path?x",
        "https://ntfy.example.net/#f",
        "https://ntfy.example.net#frag",
        "https://",
        "https:///path",
        "http://:8080",
        "ntfy.example.net",
        "//ntfy.example.net",
        "ftp://ntfy.example.net",
        "file:///etc/hosts",
        "ws://localhost",
        "wss://ntfy.example.net",
        "javascript:alert(1)",
        "data:text/plain,hi",
        "",
        "https://ntfy.example.net/a\r\nX-Evil: 1",
        "https://ntfy.example.net/a\nb",
        "https://ntfy.example.net/\tb",
    ] {
        assert!(!api::check_url(url), "{url:?}");
    }
}

/// test_notify_send.py CheckUrl.test_length_limit_512
#[test]
fn check_url_length_limit_512() {
    let base = "https://ntfy.example.net/";
    assert!(api::check_url(&format!(
        "{base}{}",
        "a".repeat(512 - base.len())
    )));
    assert!(!api::check_url(&format!(
        "{base}{}",
        "a".repeat(513 - base.len())
    )));
    assert!(!api::check_url(&format!("{base}{}", "a".repeat(5000))));
}

// --------------------------------------------------------------------------------------------- render

/// RenderNtfy.render: (url, headers, body as JSON); no CR/LF in a header, every header latin-1.
fn render_ntfy(
    cfg: Option<Value>,
    secret: Value,
    m: Option<Value>,
) -> (String, Vec<(String, String)>, Value) {
    let r = api::render(
        &cfg.unwrap_or_else(ntfy),
        &secret,
        &m.unwrap_or_else(|| msg(&[])),
    )
    .unwrap();
    for (k, v) in &r.headers {
        assert!(
            !format!("{k}{v}").contains(['\r', '\n']),
            "no CR/LF in a header"
        );
        assert!(latin1(v), "{v:?}");
    }
    let doc: Value = serde_json::from_slice(&r.body).unwrap();
    (r.url, r.headers, doc)
}

fn keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

fn sorted(v: &[&str]) -> Vec<String> {
    let mut k: Vec<String> = v.iter().map(|s| s.to_string()).collect();
    k.sort();
    k
}

/// test_notify_send.py RenderNtfy.test_exact_request_per_level (A6, A7)
#[test]
fn render_ntfy_exact_request_per_level() {
    for (level, prio) in [("quiet", 2), ("normal", 3), ("ring", 5)] {
        let (url, headers, doc) =
            render_ntfy(None, tok(NTFY_TOKEN), Some(msg(&[("level", json!(level))])));
        assert!(
            ["https://ntfy.example.net", "https://ntfy.example.net/"].contains(&url.as_str()),
            "{url}"
        );
        assert_eq!(
            keys(&doc),
            sorted(&["topic", "title", "message", "priority", "tags"])
        );
        assert_eq!(doc["topic"], "mm-alerts");
        assert_eq!(doc["title"], "[agent-x] Build done");
        assert_eq!(doc["message"], "All 12 checks passed.");
        assert_eq!(doc["priority"], json!(prio));
        assert!(doc["priority"].is_i64(), "priority is a JSON integer");
        assert_eq!(doc["tags"], json!(["ci", "build"]));
        assert_eq!(
            header(&headers, "Authorization"),
            vec![format!("Bearer {NTFY_TOKEN}")]
        );
        let ctype = header(&headers, "Content-Type");
        assert_eq!(ctype.len(), 1);
        assert_eq!(
            ctype[0].split(';').next().unwrap().trim().to_lowercase(),
            "application/json"
        );
    }
}

/// test_notify_send.py RenderNtfy.test_no_authorization_without_a_token
#[test]
fn render_ntfy_no_authorization_without_a_token() {
    for secret in [Value::Null, json!({})] {
        let (_, headers, doc) = render_ntfy(None, secret, None);
        assert!(header(&headers, "Authorization").is_empty());
        assert_eq!(doc["title"], "[agent-x] Build done");
    }
}

/// test_notify_send.py RenderNtfy.test_base_path_is_kept (A6)
#[test]
fn render_ntfy_base_path_is_kept() {
    let (url, _, _) = render_ntfy(
        Some(ntfy_cfg("http://127.0.0.1:2586/ntfy", &[])),
        Value::Null,
        None,
    );
    assert!(
        ["http://127.0.0.1:2586/ntfy", "http://127.0.0.1:2586/ntfy/"].contains(&url.as_str()),
        "{url}"
    );
}

/// test_notify_send.py RenderNtfy.test_title_text_sender_bounds (A8)
#[test]
fn render_ntfy_title_text_sender_bounds() {
    let m = msg(&[
        ("title", json!("T ".repeat(150))),
        ("text", json!("x ".repeat(2500))),
        ("sender", json!("s ".repeat(50))),
    ]);
    let (_, _, doc) = render_ntfy(None, Value::Null, Some(m));
    let title = doc["title"].as_str().unwrap();
    let caps = Regex::new(r"(?s)^\[([^\]]*)\] (.*)$")
        .unwrap()
        .captures(title)
        .expect(title);
    let (sender, rest) = (&caps[1], &caps[2]);
    assert!(clen(sender) > 0 && clen(sender) <= 40, "{}", clen(sender));
    assert!(sender.matches('s').count() > 0);
    assert!(rest.matches('T').count() <= 100);
    assert!(rest.matches('T').count() > 0);
    assert!(clen(title) <= 100 + 40 + 3);
    let message = doc["message"].as_str().unwrap();
    assert!(clen(message) <= 1000);
    assert!(message.matches('x').count() > 0);
}

/// test_notify_send.py RenderNtfy.test_single_overlong_word_is_dropped_or_replaced (4e.1, A24, A28)
#[test]
fn render_single_overlong_word_is_dropped_or_replaced() {
    let mut rng = Rng::new(28);
    for (service, cfg, sec) in [
        ("ntfy", ntfy(), tok(NTFY_TOKEN)),
        ("pushover", pushover_cfg(None), po_secret()),
    ] {
        for before in [0usize, 1, 2, 7, 500, 980, 990] {
            let mut head = String::new();
            while head.len() < before {
                let hi = rng.randint(1, 9);
                let n = hi.min(1.max(before as i64 - head.len() as i64 - 1) as usize);
                let w = distinct_word(&mut rng, n);
                head = if head.is_empty() {
                    w
                } else {
                    format!("{head} {w}")
                };
            }
            for length in [10001usize, 12000] {
                let word = distinct_word(&mut rng, length);
                let text = if head.is_empty() {
                    word
                } else {
                    format!("{head} {word}")
                };
                let r = api::render(
                    &cfg,
                    &sec,
                    &msg(&[("title", json!("Build done")), ("text", json!(text))]),
                )
                .unwrap();
                let fields = fields_of(service, &r.body);
                assert_cut_at_word(&head, fields["message"].as_str().unwrap());
                assert_eq!(
                    fields["title"],
                    "[agent-x] Build done",
                    "{service} head={} word={length}",
                    head.len()
                );
            }
        }
    }
}

/// test_notify_send.py RenderNtfy.test_text_that_fits_is_unchanged (4e.1)
#[test]
fn render_ntfy_text_that_fits_is_unchanged() {
    let mut rng = Rng::new(29);
    for n in [1, 999, 1000] {
        let text = distinct_word(&mut rng, n);
        let (_, _, doc) = render_ntfy(None, Value::Null, Some(msg(&[("text", json!(text))])));
        assert_eq!(doc["message"], json!(text), "length {n}");
    }
}

/// test_notify_send.py RenderNtfy.test_exact_bounds_pass_unchanged
#[test]
fn render_ntfy_exact_bounds_pass_unchanged() {
    let m = msg(&[
        ("title", json!("T".repeat(100))),
        ("text", json!("x".repeat(1000))),
        ("sender", json!("s".repeat(40))),
    ]);
    let (_, _, doc) = render_ntfy(None, Value::Null, Some(m));
    assert_eq!(
        doc["title"],
        json!(format!("[{}] {}", "s".repeat(40), "T".repeat(100)))
    );
    assert_eq!(doc["message"], json!("x".repeat(1000)));
}

/// test_notify_send.py RenderNtfy.test_tags_bounded_and_charset (A8)
#[test]
fn render_ntfy_tags_bounded_and_charset() {
    let (_, _, doc) = render_ntfy(
        None,
        Value::Null,
        Some(msg(&[("tags", json!(["a", "b-c", "d_e", "F9"]))])),
    );
    assert_eq!(doc["tags"], json!(["a", "b-c", "d_e", "F9"]));
    let x33 = "x".repeat(33);
    let given = json!([
        "ok1", "bad tag", "ok_2", "a/b", x33, "\u{e9}", "", "ok-3", "t\r\n", "t5", "t6"
    ]);
    let (_, _, doc) = render_ntfy(None, Value::Null, Some(msg(&[("tags", given.clone())])));
    let tags = doc.get("tags").cloned().unwrap_or(json!([]));
    let tags = tags.as_array().unwrap();
    assert!(tags.len() <= 4);
    for t in tags {
        assert!(tag_re().is_match(t.as_str().unwrap()), "{t}");
        assert!(given.as_array().unwrap().contains(t), "{t}");
    }
    let ten: Vec<String> = (0..10).map(|i| format!("t{i}")).collect();
    let (_, _, doc) = render_ntfy(None, Value::Null, Some(msg(&[("tags", json!(ten))])));
    assert!(
        doc.get("tags")
            .and_then(Value::as_array)
            .map_or(0, Vec::len)
            <= 4
    );
    let (_, _, doc) = render_ntfy(
        None,
        Value::Null,
        Some(msg(&[("tags", json!(["y".repeat(32)]))])),
    );
    assert_eq!(doc["tags"], json!(["y".repeat(32)]));
}

/// test_notify_send.py RenderNtfy.test_control_characters_are_stripped (A9)
#[test]
fn render_ntfy_control_characters_are_stripped() {
    let dirty = "a\x00b\x1b[31mc\u{202e}d\u{2028}e\x7f\u{85}f\r\ng\u{200b}h";
    let m = msg(&[
        ("title", json!(dirty)),
        ("text", json!(dirty)),
        ("sender", json!("ag\x07ent")),
    ]);
    let (_, _, doc) = render_ntfy(None, Value::Null, Some(m));
    let shape = Regex::new(r"a.?b.?\[31mc.?d.?e.?.?f.?.?g.?h").unwrap();
    for field in ["title", "message"] {
        let v = doc[field].as_str().unwrap();
        assert!(!has_bad(v), "{field}: {v:?}");
        assert!(shape.is_match(v), "{field}: {v:?}");
    }
    assert!(!doc["title"].as_str().unwrap().contains('\x07'));
}

/// test_notify_send.py RenderNtfy.test_header_injection_never_reaches_a_header (A10)
#[test]
fn render_ntfy_header_injection_never_reaches_a_header() {
    let cases = [
        ("crlf token", tok("abc\r\nX-Evil: 1"), msg(&[])),
        ("lf token", tok("abc\nX-Evil: 1"), msg(&[])),
        ("non-latin-1 token", tok("t\u{f6}ken\u{20ac}"), msg(&[])),
        (
            "crlf title",
            tok(NTFY_TOKEN),
            msg(&[
                ("title", json!("hi\r\nX-Evil: 1")),
                ("sender", json!("a\r\nX-Evil: 2")),
            ]),
        ),
        (
            "unicode title",
            tok(NTFY_TOKEN),
            msg(&[("title", json!("Pr\u{fc}fung \u{2603} \u{65e5}\u{672c}"))]),
        ),
    ];
    for (name, secret, m) in cases {
        let Ok(r) = api::render(&ntfy(), &secret, &m) else {
            continue;
        };
        for (k, v) in &r.headers {
            assert_ne!(k.to_lowercase(), "x-evil", "{name}");
            assert!(
                !format!("{k}{v}").contains(['\r', '\n']),
                "{name}: {k}: {v:?}"
            );
            assert!(latin1(v), "{name}");
            assert!(!v.contains('\u{20ac}'), "{name}");
        }
    }
}

/// test_notify_send.py RenderNtfy.test_unicode_survives_in_the_body
#[test]
fn render_ntfy_unicode_survives_in_the_body() {
    let text = "Gr\u{fc}\u{df}e \u{2603} \u{65e5}\u{672c}\u{8a9e} \u{1F680} ok";
    let title = "Pr\u{fc}fung \u{2603} \u{65e5}\u{672c}";
    let (_, _, doc) = render_ntfy(
        None,
        tok(NTFY_TOKEN),
        Some(msg(&[("title", json!(title)), ("text", json!(text))])),
    );
    assert_eq!(doc["message"], json!(text));
    assert_eq!(doc["title"], json!(format!("[agent-x] {title}")));
}

/// test_notify_send.py RenderNtfy.test_render_does_no_network. Python patches the socket calls; here render() gets
/// the URL of a live loopback fake, which must see no connection request.
#[test]
fn render_does_no_network() {
    let f = FakeHttp::start(reply(200, b"ok", &[]));
    render_ntfy(Some(ntfy_cfg(&f.url, &[])), tok(NTFY_TOKEN), None);
    api::render(
        &pushover_cfg(Some(&format!("{}/1/messages.json", f.url))),
        &po_secret(),
        &msg(&[]),
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(f.requests().is_empty());
}

/// (url, headers, first values, all values).
type PoRendered = (
    String,
    Vec<(String, String)>,
    Map<String, Value>,
    Vec<(String, Vec<String>)>,
);

/// RenderPushover.render: (url, headers, first values, all values).
fn render_po(cfg: Option<Value>, m: Option<Value>) -> PoRendered {
    let r = api::render(
        &cfg.unwrap_or_else(|| pushover_cfg(None)),
        &po_secret(),
        &m.unwrap_or_else(|| msg(&[])),
    )
    .unwrap();
    for (k, v) in &r.headers {
        assert!(!format!("{k}{v}").contains(['\r', '\n']));
        assert!(latin1(v));
    }
    (r.url, r.headers, form_first(&r.body), parse_qs(&r.body))
}

/// test_notify_send.py RenderPushover.test_default_url_without_url_key
#[test]
fn render_pushover_default_url_without_url_key() {
    assert_eq!(render_po(None, None).0, PUSHOVER_DEFAULT);
}

/// test_notify_send.py RenderPushover.test_url_override
#[test]
fn render_pushover_url_override() {
    let url = render_po(
        Some(pushover_cfg(Some("http://127.0.0.1:9999/1/messages.json"))),
        None,
    )
    .0;
    assert_eq!(url, "http://127.0.0.1:9999/1/messages.json");
}

/// test_notify_send.py RenderPushover.test_exact_fields_per_level (A7)
#[test]
fn render_pushover_exact_fields_per_level() {
    for (level, prio) in [("quiet", "-1"), ("normal", "0"), ("ring", "2")] {
        let (_, headers, f, raw) = render_po(None, Some(msg(&[("level", json!(level))])));
        assert!(raw.iter().all(|(_, v)| v.len() == 1), "{raw:?}");
        let mut want = vec!["token", "user", "title", "message", "priority"];
        if level == "ring" {
            want.extend(["retry", "expire"]);
        }
        assert_eq!(keys(&Value::Object(f.clone())), sorted(&want));
        assert_eq!(f["token"], PO_APP);
        assert_eq!(f["user"], PO_USER);
        assert_eq!(f["title"], "[agent-x] Build done");
        assert_eq!(f["message"], "All 12 checks passed.");
        assert_eq!(f["priority"], prio);
        if level == "ring" {
            assert_eq!(
                (f["retry"].as_str(), f["expire"].as_str()),
                (Some("45"), Some("900"))
            );
        }
        assert!(header(&headers, "Authorization").is_empty());
        for ctype in header(&headers, "Content-Type") {
            assert_eq!(
                ctype.split(';').next().unwrap().trim().to_lowercase(),
                "application/x-www-form-urlencoded"
            );
        }
    }
}

/// test_notify_send.py RenderPushover.test_bounds_and_cleaning (A8, A9)
#[test]
fn render_pushover_bounds_and_cleaning() {
    let m = msg(&[
        ("title", json!(format!("{}\x1b\r\n", "T ".repeat(150)))),
        ("text", json!(format!("{}\x00", "x ".repeat(2500)))),
        ("sender", json!("s ".repeat(50))),
    ]);
    let (_, _, f, _) = render_po(None, Some(m));
    let title = f["title"].as_str().unwrap();
    let caps = Regex::new(r"(?s)^\[([^\]]*)\] (.*)$")
        .unwrap()
        .captures(title)
        .expect(title);
    assert!(clen(&caps[1]) > 0 && clen(&caps[1]) <= 40);
    assert!(caps[2].matches('T').count() <= 100);
    let message = f["message"].as_str().unwrap();
    assert!(clen(message) <= 1000);
    assert!(!(has_bad(title) || has_bad(message)));
}

/// test_notify_send.py RenderPushover.test_unicode_survives_in_the_body
#[test]
fn render_pushover_unicode_survives_in_the_body() {
    let text = "Gr\u{fc}\u{df}e \u{2603} \u{65e5}\u{672c}\u{8a9e} \u{1F680} ok";
    let (_, _, f, _) = render_po(
        None,
        Some(msg(&[("text", json!(text)), ("title", json!("\u{2603}"))])),
    );
    assert_eq!(f["message"], json!(text));
    assert_eq!(f["title"], "[agent-x] \u{2603}");
}

/// test_notify_send.py RenderPushover.test_form_injection_stays_in_its_field
#[test]
fn render_pushover_form_injection_stays_in_its_field() {
    let m = msg(&[
        ("title", json!("a&priority=2&user=x")),
        ("text", json!("b=c&token=y")),
    ]);
    let (_, _, f, raw) = render_po(None, Some(m));
    let get = |k: &str| {
        raw.iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
            .unwrap()
    };
    assert_eq!(get("priority"), vec!["0"]);
    assert_eq!(get("user"), vec![PO_USER]);
    assert_eq!(get("token"), vec![PO_APP]);
    assert!(f["title"].as_str().unwrap().contains("a&priority=2&user=x"));
}

// --------------------------------------------------------------------------------------------- 4d hardening

/// test_notify_send.py RenderHardening.test_secret_and_mask_changing_tags_are_dropped (4d.2, A18)
#[test]
fn render_secret_and_mask_changing_tags_are_dropped() {
    let rand32 = "a1B2c3D4e5F6g7H8i9J0kLmNoPqRsTuV";
    // built at run time: test_public forbids these shapes in source
    let known = [
        format!("{}{}{}", "gh", "p_", "Ab1Cd2Ef3Gh4Ij5Kl6Mn"),
        format!("{}{}{}", "AK", "IA", "Z7Y6X5W4V3U2T1S0"),
        format!("{}{}{}", "s", "k-", "Ab1Cd2Ef3Gh4Ij5Kl6Mn"),
    ];
    let mut cases = vec![
        ("equals the token", tok(TAG_TOKEN), TAG_TOKEN.to_string()),
        (
            "contains the token",
            tok("Qx7Lm2Np9"),
            "pre-Qx7Lm2Np9-x".to_string(),
        ),
        ("random 32", tok(NTFY_TOKEN), rand32.to_string()),
    ];
    for k in known {
        cases.push(("known prefix", tok(NTFY_TOKEN), k));
    }
    assert_eq!(TAG_TOKEN.len(), 32);
    for (name, secret, bad) in cases {
        assert!(tag_re().is_match(&bad), "{bad}");
        if !bad.contains(secret["token"].as_str().unwrap()) {
            assert_ne!(mask(&bad), bad, "precondition: mask() changes this tag");
        }
        let r = api::render(
            &ntfy(),
            &secret,
            &msg(&[("tags", json!(["ci", bad, "build"]))]),
        )
        .unwrap();
        let doc: Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(
            doc.get("tags").cloned().unwrap_or(json!([])),
            json!(["ci", "build"]),
            "{name}"
        );
        assert!(!String::from_utf8_lossy(&r.body).contains(&bad), "{name}");
    }
}

/// test_notify_send.py RenderHardening.test_secret_cut_short_never_survives (4e.1, A24)
#[test]
fn render_secret_cut_short_never_survives() {
    use mm_tests_ext::{DIGITS, LETTERS, LOWER, PUNCTUATION, UPPER};
    let mut rng = Rng::new(4);
    let tail = rng.string(&format!("{UPPER}{DIGITS}"), 36);
    let shapes = [
        ("ghp", format!(":{}{}{tail}", "gh", "p_")),
        (
            "github_pat",
            format!("/{}{}{tail}_{}", "github", "_pat_", &tail[..22]),
        ),
        ("sk", format!(":{}{}{tail}", "s", "k-")),
        ("akia", format!("={}{}{}", "AK", "IA", &tail[..16])),
        ("xoxb", format!(":{}{}{tail}", "xo", "xb-")),
    ];
    let lower = rng.string(LOWER, 5000);
    let words: Vec<String> = (0..5000)
        .step_by(7)
        .map(|i| lower[i..(i + 7).min(5000)].to_string())
        .collect();
    let fillers = [
        ("lower", lower.clone()),
        ("words", words.join(" ")),
        ("alnum", rng.string(&format!("{LETTERS}{DIGITS}"), 5000)),
        (
            "printable",
            rng.string(&format!("{LETTERS}{DIGITS}{PUNCTUATION}"), 5000),
        ),
    ];
    let line_cut = text_line_max();
    let cm = clen(CUT_MARK);
    let cuts: [(&str, Vec<usize>); 2] = [
        ("title", vec![90, 100, 110, line_cut - cm, line_cut]),
        ("text", vec![1000, line_cut - cm, line_cut]),
    ];
    let services = [
        ("ntfy", ntfy(), tok(NTFY_TOKEN)),
        ("pushover", pushover_cfg(None), po_secret()),
    ];
    for (name, shape) in &shapes {
        let pieces = parts(&shape[1..], 6);
        let check = |service: &str,
                     cfg: &Value,
                     sec: &Value,
                     field: &str,
                     text: &str,
                     start: usize,
                     style: &str| {
            let r = api::render(cfg, sec, &msg(&[(field, json!(text))])).unwrap();
            let fields = fields_of(service, &r.body);
            let message = fields["message"].as_str().unwrap();
            let shown = format!("{}\n{}", fields["title"].as_str().unwrap(), message);
            let found: Vec<&String> = pieces
                .iter()
                .filter(|p| shown.contains(p.as_str()))
                .collect();
            assert!(
                found.is_empty(),
                "{name} {service} {field} start={start} {style}: {found:?}"
            );
            if field == "text" && style == "lower" && clen(text) > 1000 {
                let kept = chars_slice(text, 0, (start - 1).min(1000));
                assert!(
                    message.is_empty() || message == CUT_MARK || message.starts_with(&kept),
                    "a piece of the cut word was kept: {:?}",
                    chars_slice(message, 0, 40)
                );
            }
        };
        let svc: &[(&str, Value, Value)] = if *name == "ghp" {
            &services
        } else {
            &services[..1]
        };
        for (service, cfg, sec) in svc {
            for (field, points) in &cuts {
                for &point in points {
                    let mut start = point - clen(shape);
                    while start < point + 2 {
                        for (style, filler) in &fillers {
                            let text = format!("{}{shape}", chars_slice(filler, 0, start - 1));
                            check(service, cfg, sec, field, &text, start, style);
                        }
                        start += 3;
                    }
                }
                for start in 3940..4110 {
                    for (style, filler) in fillers.iter().filter(|(s, _)| *s != "words") {
                        let text = format!("{}{shape}", chars_slice(filler, 0, start - 1));
                        check(service, cfg, sec, field, &text, start, style);
                    }
                }
            }
        }
    }
}

/// test_notify_send.py RenderHardening.test_short_secret_inside_a_tag_is_dropped (4e.2)
#[test]
fn render_short_secret_inside_a_tag_is_dropped() {
    for t in ["x", "xq", "xqz", "xqz7", "xqz7k"] {
        for tag in [
            t.to_string(),
            format!("pre-{t}-post"),
            format!("{t}post"),
            format!("pre{t}"),
        ] {
            let r = api::render(
                &ntfy(),
                &tok(t),
                &msg(&[("tags", json!(["ci", tag, "build"]))]),
            )
            .unwrap();
            let doc: Value = serde_json::from_slice(&r.body).unwrap();
            assert_eq!(
                doc.get("tags").cloned().unwrap_or(json!([])),
                json!(["ci", "build"]),
                "{t} {tag}"
            );
        }
    }
}

const SAMPLES: [(&str, &str); 4] = [
    ("Secret123abcXYZ", "deploy Bearer\tSecret123abcXYZ done"),
    ("FlagSecret99x", "run --token\tFlagSecret99x now"),
    ("Pass2Secret55z", "login --password\tPass2Secret55z"),
    ("PwSecret77y", "PASSWORD\t=\tPwSecret77y"),
];

/// test_notify_send.py RenderHardening.test_samples_need_mask_before_clean (A19): each sample tells the two orders
/// apart. This checks mm-base (mmtext) only, so it runs now.
#[test]
fn render_samples_need_mask_before_clean() {
    for (secret, sample) in SAMPLES {
        assert!(!mask(sample).contains(secret), "{sample}");
        assert!(mask(&clean(sample, "")).contains(secret), "{sample}");
    }
}

/// test_notify_send.py RenderHardening.test_mask_runs_before_control_characters_are_replaced (4d.3)
#[test]
fn render_mask_runs_before_control_characters_are_replaced() {
    for (service, cfg, sec) in [
        ("ntfy", ntfy(), tok(NTFY_TOKEN)),
        ("pushover", pushover_cfg(None), po_secret()),
    ] {
        for (secret, sample) in SAMPLES {
            for field in ["title", "text"] {
                let r = api::render(&cfg, &sec, &msg(&[(field, json!(sample))])).unwrap();
                let raw = String::from_utf8(r.body.clone()).unwrap();
                let shown = if service == "ntfy" {
                    serde_json::to_string(&serde_json::from_str::<Value>(&raw).unwrap()).unwrap()
                } else {
                    unquote_plus(&raw)
                };
                assert!(!raw.contains(secret), "{service} {field} {sample}");
                assert!(!shown.contains(secret), "{service} {field} {sample}");
                assert!(
                    !has_bad(&shown.replace('\n', "")),
                    "control characters are still replaced"
                );
            }
        }
    }
}

// --------------------------------------------------------------------------------------------- deliver

/// The result shape every deliver call returns (contract section 3).
fn check(r: Value) -> Value {
    let o = r.as_object().expect("a dict");
    assert_eq!(keys(&r), sorted(&["ok", "status", "error", "detail"]));
    assert!(o["ok"].is_boolean());
    assert!(
        o["status"].is_null() || o["status"].is_i64(),
        "{}",
        o["status"]
    );
    let error = o["error"].as_str();
    assert!(
        [
            None,
            Some("E_NOTIFY_HTTP"),
            Some("E_NOTIFY_NET"),
            Some("E_NOTIFY_REFUSED")
        ]
        .contains(&error),
        "{}",
        o["error"]
    );
    assert!(o["error"].is_null() || o["error"].is_string());
    assert_eq!(o["ok"].as_bool().unwrap(), o["error"].is_null());
    let detail = o["detail"].as_str().expect("detail is a str");
    assert!(clen(detail) <= 120);
    assert!(!has_bad(detail), "{detail:?}");
    for secret in ALL_SECRETS {
        let leaked: Vec<String> = parts(secret, 6)
            .into_iter()
            .filter(|p| detail.contains(p.as_str()))
            .collect();
        assert!(leaked.is_empty(), "{detail}");
    }
    for mark in [BODY_MARK, TITLE_MARK] {
        assert!(!detail.contains(mark));
    }
    r
}

fn deliver(cfg: &Value, secret: &Value, m: Option<Value>, timeout_s: f64) -> Value {
    check(api::deliver(cfg, secret, &m.unwrap_or_else(|| msg(&[])), timeout_s).unwrap())
}

fn triple(r: &Value) -> (Value, Value, Value) {
    (r["ok"].clone(), r["status"].clone(), r["error"].clone())
}

fn respond(f: impl Fn(&mut TcpStream, &Request, &Release) + Send + Sync + 'static) -> Respond {
    Arc::new(f)
}

/// test_notify_send.py Deliver.test_ntfy_ok_and_request_seen (A14)
#[test]
fn deliver_ntfy_ok_and_request_seen() {
    let m = msg(&[
        ("title", json!(TITLE_MARK)),
        ("text", json!(format!("{BODY_MARK} \u{2603}"))),
        ("tags", json!(["ci"])),
    ]);
    for status in [200u16, 204] {
        let body: &[u8] = if status == 204 { b"" } else { b"{}" };
        let f = FakeHttp::start(reply(status, body, &[]));
        let r = deliver(
            &ntfy_cfg(&f.url, &[]),
            &tok(NTFY_TOKEN),
            Some(m.clone()),
            5.0,
        );
        assert_eq!(triple(&r), (json!(true), json!(status), Value::Null));
        let reqs = f.requests();
        assert_eq!(reqs.len(), 1);
        let rec = &reqs[0];
        assert_eq!(rec.method, "POST");
        assert_eq!(rec.path, "/");
        assert_eq!(
            rec.header("authorization"),
            Some(format!("Bearer {NTFY_TOKEN}").as_str())
        );
        assert_eq!(
            rec.header("content-type")
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap()
                .trim()
                .to_lowercase(),
            "application/json"
        );
        let doc: Value = serde_json::from_slice(&rec.body).unwrap();
        assert_eq!(
            doc,
            json!({"topic": "mm-alerts", "title": format!("[agent-x] {TITLE_MARK}"),
                   "message": format!("{BODY_MARK} \u{2603}"), "priority": 3, "tags": ["ci"]})
        );
        let rendered = api::render(&ntfy_cfg(&f.url, &[]), &tok(NTFY_TOKEN), &m).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&rendered.body).unwrap(),
            doc
        );
    }
}

/// test_notify_send.py Deliver.test_ntfy_without_token_sends_no_authorization (A6)
#[test]
fn deliver_ntfy_without_token_sends_no_authorization() {
    let f = FakeHttp::start(reply(200, b"ok", &[]));
    let r = deliver(
        &ntfy_cfg(&format!("{}/ntfy", f.url), &[]),
        &Value::Null,
        Some(msg(&[("level", json!("ring"))])),
        5.0,
    );
    assert_eq!(r["ok"], true);
    let rec = &f.requests()[0];
    assert!(rec.header("authorization").is_none());
    assert_eq!(rec.path.trim_end_matches('/'), "/ntfy");
    assert_eq!(
        serde_json::from_slice::<Value>(&rec.body).unwrap()["priority"],
        5
    );
}

/// test_notify_send.py Deliver.test_pushover_request_seen
#[test]
fn deliver_pushover_request_seen() {
    let f = FakeHttp::start(reply(200, br#"{"status":1}"#, &[]));
    let cfg = pushover_cfg(Some(&format!("{}/1/messages.json", f.url)));
    let r = deliver(
        &cfg,
        &po_secret(),
        Some(msg(&[("level", json!("ring")), ("text", json!(BODY_MARK))])),
        5.0,
    );
    assert_eq!(
        (r["ok"].clone(), r["status"].clone()),
        (json!(true), json!(200))
    );
    let rec = &f.requests()[0];
    assert_eq!(
        (rec.method.as_str(), rec.path.as_str()),
        ("POST", "/1/messages.json")
    );
    assert!(rec.header("authorization").is_none());
    assert_eq!(
        Value::Object(form_first(&rec.body)),
        json!({"token": PO_APP, "user": PO_USER, "title": "[agent-x] Build done", "message": BODY_MARK,
               "priority": "2", "retry": "45", "expire": "900"})
    );
}

/// test_notify_send.py Deliver.test_refused_statuses (A12)
#[test]
fn deliver_refused_statuses() {
    for status in [400u16, 401, 403] {
        let f = FakeHttp::start(reply(status, br#"{"error":"no"}"#, &[]));
        let r = deliver(&ntfy_cfg(&f.url, &[]), &tok(NTFY_TOKEN), None, 5.0);
        assert_eq!(
            triple(&r),
            (json!(false), json!(status), json!("E_NOTIFY_REFUSED"))
        );
        assert_eq!(f.requests().len(), 1);
    }
}

/// test_notify_send.py Deliver.test_server_errors
#[test]
fn deliver_server_errors() {
    for status in [500u16, 503] {
        let mut body = b"<html>".to_vec();
        body.extend(std::iter::repeat_n(b'x', 4000));
        let f = FakeHttp::start(reply(status, &body, &[]));
        let r = deliver(&ntfy_cfg(&f.url, &[]), &tok(NTFY_TOKEN), None, 5.0);
        assert_eq!(
            triple(&r),
            (json!(false), json!(status), json!("E_NOTIFY_HTTP"))
        );
        assert!(!f.requests().is_empty());
    }
}

/// test_notify_send.py Deliver.test_redirects_are_never_followed (A12)
#[test]
fn deliver_redirects_are_never_followed() {
    for status in [301u16, 302, 303, 307, 308] {
        let second = FakeHttp::start(reply(200, b"ok", &[]));
        let target = format!("{}/stolen", second.url);
        {
            let first = FakeHttp::start(reply(status, b"moved", &[("Location", &target)]));
            let r = deliver(
                &ntfy_cfg(&first.url, &[]),
                &tok(NTFY_TOKEN),
                Some(msg(&[("text", json!(BODY_MARK))])),
                5.0,
            );
            assert_eq!(
                (r["ok"].clone(), r["error"].clone()),
                (json!(false), json!("E_NOTIFY_HTTP"))
            );
            assert_eq!(r["status"], json!(status));
            assert_eq!(first.requests().len(), 1);
        }
        assert!(
            second.requests().is_empty(),
            "the redirect target got a request"
        );
        let second = FakeHttp::start(reply(200, b"ok", &[]));
        {
            let first = FakeHttp::start(reply(status, b"", &[("Location", &second.url)]));
            let r = deliver(&pushover_cfg(Some(&first.url)), &po_secret(), None, 5.0);
            assert_eq!(
                (r["ok"].clone(), r["error"].clone()),
                (json!(false), json!("E_NOTIFY_HTTP"))
            );
        }
        assert!(second.requests().is_empty());
    }
}

/// test_notify_send.py Deliver.test_slow_server_is_a_network_error_in_bounded_time (A11)
#[test]
fn deliver_slow_server_is_a_network_error_in_bounded_time() {
    let ok = reply(200, b"ok", &[]);
    let f = FakeHttp::start(respond(move |w, rec, rel| {
        if rel.wait(Duration::from_secs(10)) {
            return;
        }
        ok(w, rec, rel);
    }));
    let t0 = Instant::now();
    let r = deliver(
        &ntfy_cfg(&f.url, &[("timeout_s", json!(30))]),
        &tok(NTFY_TOKEN),
        None,
        1.0,
    );
    let took = t0.elapsed();
    assert_eq!(
        triple(&r),
        (json!(false), Value::Null, json!("E_NOTIFY_NET"))
    );
    assert!(took < Duration::from_millis(2500), "{took:?}");
}

/// test_notify_send.py Deliver.test_trickling_headers_hit_the_total_timeout (A11)
#[test]
fn deliver_trickling_headers_hit_the_total_timeout() {
    let f = FakeHttp::start(respond(|w, _rec, rel| {
        let _ = w.write_all(b"HTTP/1.0 200 OK\r\n");
        let _ = w.flush();
        for i in 0..60 {
            // 6 s of headers, one line each 0.1 s: no single read waits for a second
            if rel.wait(Duration::from_millis(100)) {
                return;
            }
            let _ = w.write_all(format!("X-Pad-{i}: a\r\n").as_bytes());
            let _ = w.flush();
        }
        let _ = w.write_all(b"Content-Length: 2\r\n\r\nok");
    }));
    let t0 = Instant::now();
    let r = deliver(&ntfy_cfg(&f.url, &[]), &tok(NTFY_TOKEN), None, 1.0);
    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "timeout_s is a total limit, not a per-read one"
    );
    assert_eq!(
        (r["ok"].clone(), r["error"].clone()),
        (json!(false), json!("E_NOTIFY_NET"))
    );
}

/// test_notify_send.py Deliver.test_connection_refused_is_a_network_error
#[test]
fn deliver_connection_refused_is_a_network_error() {
    let port = mm_tests_ext::closed_port();
    let t0 = Instant::now();
    let r = deliver(
        &ntfy_cfg(&format!("http://127.0.0.1:{port}"), &[]),
        &tok(NTFY_TOKEN),
        None,
        2.0,
    );
    assert_eq!(
        triple(&r),
        (json!(false), Value::Null, json!("E_NOTIFY_NET"))
    );
    assert!(t0.elapsed() < Duration::from_millis(3500));
    let r = deliver(
        &pushover_cfg(Some(&format!("http://127.0.0.1:{port}/1/messages.json"))),
        &po_secret(),
        None,
        2.0,
    );
    assert_eq!(
        (r["ok"].clone(), r["error"].clone()),
        (json!(false), json!("E_NOTIFY_NET"))
    );
}

/// A response with a large body: `length` bytes (Content-Length), or close-delimited, or chunked; written until the
/// client hangs up or the test leaves the fake.
fn big(status: u16, length: Option<usize>, chunked: bool) -> Respond {
    respond(move |w, _rec, rel| {
        let mut head = format!("HTTP/1.0 {status} {}\r\n", mm_tests_ext::reason(status));
        if let Some(n) = length {
            head.push_str(&format!("Content-Length: {n}\r\n"));
        }
        if chunked {
            head.push_str("Transfer-Encoding: chunked\r\n");
        }
        head.push_str("\r\n");
        if w.write_all(head.as_bytes()).is_err() {
            return;
        }
        let chunk = vec![b'z'; 65536];
        let mut sent = 0usize;
        while sent < length.unwrap_or(256 << 20) && !rel.is_set() {
            let res = if chunked {
                w.write_all(b"10000\r\n")
                    .and_then(|()| w.write_all(&chunk))
                    .and_then(|()| w.write_all(b"\r\n"))
            } else {
                w.write_all(&chunk)
            };
            if res.is_err() {
                return;
            }
            sent += chunk.len();
        }
    })
}

/// test_notify_send.py Deliver.test_oversize_body_read_is_at_most_65537_bytes (4d.6, A13). The byte counts inside
/// http.client (A21) are not ported (NOT-PORTED.md); the result and the time bound are.
#[test]
fn deliver_oversize_body_is_capped_and_still_counts() {
    let cases = [
        (
            "200 content-length",
            200u16,
            Some(16usize << 20),
            false,
            true,
        ),
        ("200 close-delimited", 200, None, false, true),
        ("200 chunked", 200, None, true, true),
        ("400 content-length", 400, Some(16 << 20), false, false),
        ("500 close-delimited", 500, None, false, false),
    ];
    for (name, status, length, chunked, ok) in cases {
        let f = FakeHttp::start(big(status, length, chunked));
        let t0 = Instant::now();
        let r = deliver(&ntfy_cfg(&f.url, &[]), &tok(NTFY_TOKEN), None, 3.0);
        assert!(t0.elapsed() < Duration::from_millis(4500), "{name}");
        assert_eq!(
            (r["ok"].clone(), r["status"].clone()),
            (json!(ok), json!(status)),
            "{name}"
        );
    }
}

/// test_notify_send.py Deliver.test_detail_never_holds_secrets_or_the_request
#[test]
fn deliver_detail_never_holds_secrets_or_the_request() {
    let echo = |status: u16| {
        respond(move |w, rec, rel| {
            let mut body = b"\x1b[31m\r\n".to_vec();
            body.extend(rec.header("authorization").unwrap_or("").bytes());
            body.push(b' ');
            body.extend(&rec.body);
            body.push(b' ');
            body.extend(std::iter::repeat_n(b'y', 500));
            reply(status, &body, &[])(w, rec, rel);
        })
    };
    let m = msg(&[("title", json!(TITLE_MARK)), ("text", json!(BODY_MARK))]);
    for status in [200u16, 400, 401, 500] {
        let f = FakeHttp::start(echo(status));
        deliver(
            &ntfy_cfg(&f.url, &[]),
            &tok(NTFY_TOKEN),
            Some(m.clone()),
            5.0,
        );
        let f = FakeHttp::start(echo(status));
        deliver(
            &pushover_cfg(Some(&f.url)),
            &po_secret(),
            Some(m.clone()),
            5.0,
        );
    }
}

/// test_notify_send.py Deliver.test_header_injection_never_reaches_the_server (A10)
#[test]
fn deliver_header_injection_never_reaches_the_server() {
    let f = FakeHttp::start(reply(200, b"ok", &[]));
    for secret in [
        tok("abc\r\nX-Evil: 1"),
        tok("t\u{f6}ken\u{20ac}"),
        tok(NTFY_TOKEN),
    ] {
        let m = msg(&[
            ("title", json!("a\r\nX-Evil: 2")),
            ("sender", json!("b\r\nX-Evil: 3")),
        ]);
        match api::deliver(&ntfy_cfg(&f.url, &[]), &secret, &m, 5.0) {
            Ok(r) => {
                check(r);
            }
            Err(e) => assert_eq!(e.code, "E_NOTIFY_SECRET"),
        }
    }
    let reqs = f.requests();
    assert!(!reqs.is_empty(), "the valid token must still deliver");
    for rec in reqs {
        assert!(rec.header("x-evil").is_none());
    }
}

/// test_notify_send.py Deliver.test_https_to_a_plain_server_is_a_network_error
#[test]
fn deliver_https_to_a_plain_server_is_a_network_error() {
    let f = FakeHttp::start(reply(200, b"ok", &[]));
    let r = deliver(
        &ntfy_cfg(&format!("https://127.0.0.1:{}", f.port), &[]),
        &tok(NTFY_TOKEN),
        None,
        2.0,
    );
    assert_eq!(
        triple(&r),
        (json!(false), Value::Null, json!("E_NOTIFY_NET"))
    );
    assert!(f.posts().is_empty());
}

/// test_notify_send.py Deliver.test_untrusted_certificate_is_refused. The TLS server is `openssl s_server`.
#[test]
fn deliver_untrusted_certificate_is_refused() {
    let Some(openssl) = mm_tests_ext::openssl() else {
        eprintln!("skipped: needs the openssl command for a self-signed certificate");
        return;
    };
    let d = TempDir::new("notify-send");
    let made = mm_tests_ext::run_openssl(
        &openssl,
        d.path(),
        &[
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            "key.pem",
            "-out",
            "cert.pem",
            "-days",
            "1",
            "-subj",
            "/CN=127.0.0.1",
            "-addext",
            "subjectAltName=IP:127.0.0.1",
        ],
    );
    if !made {
        eprintln!("skipped: openssl could not make a certificate");
        return;
    }
    let Some(server) =
        mm_tests_ext::TlsServer::start(&openssl, &d.join("cert.pem"), &d.join("key.pem"))
    else {
        eprintln!("skipped: openssl s_server did not start");
        return;
    };
    let r = deliver(
        &ntfy_cfg(&format!("https://127.0.0.1:{}", server.port), &[]),
        &tok(NTFY_TOKEN),
        None,
        3.0,
    );
    assert_eq!(
        (r["ok"].clone(), r["error"].clone()),
        (json!(false), json!("E_NOTIFY_NET"))
    );
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        !server.seen().contains("POST"),
        "TLS verification is always on"
    );
}

/// test_notify_send.py Deliver.test_deliver_reads_no_profile. Python traps load_profile; here the child run names a
/// damaged profile in MM_PROFILE and an empty HOME: deliver must still succeed.
#[test]
fn deliver_reads_no_profile() {
    const NAME: &str = "deliver_reads_no_profile";
    if is_child(NAME) {
        let f = FakeHttp::start(reply(200, b"ok", &[]));
        let r = deliver(&ntfy_cfg(&f.url, &[]), &tok(NTFY_TOKEN), None, 5.0);
        assert_eq!(r["ok"], true);
        return;
    }
    let d = TempDir::new("notify-send");
    let profile = d.write(
        "profile.toml",
        b"name = [ this is not toml\n[notify\n",
        0o600,
    );
    std::fs::create_dir(d.join("home")).unwrap();
    let (ok, out) = run_child(
        NAME,
        &[
            ("MM_PROFILE", profile.display().to_string()),
            ("HOME", d.join("home").display().to_string()),
            ("no_proxy", "127.0.0.1,localhost,::1".into()),
            ("NO_PROXY", "127.0.0.1,localhost,::1".into()),
        ],
        &mm_tests_ext::PROXY_VARS,
        None,
    );
    assert!(ok, "{out}");
}

/// A response with the given reason phrase (Python `send_response(status, text)`).
fn with_reason(status: u16, text: String) -> Respond {
    respond(move |w, _rec, _rel| {
        let _ = w.write_all(
            format!("HTTP/1.0 {status} {text}\r\nContent-Length: 2\r\n\r\nno").as_bytes(),
        );
    })
}

/// test_notify_send.py Deliver.test_reason_phrase_never_leaks_a_secret (4d.1, A17)
#[test]
fn deliver_reason_phrase_never_leaks_a_secret() {
    let t = REASON_TOKEN;
    let placements = [
        (
            "password= then 950 x",
            format!("password={} {t}", "x".repeat(950)),
        ),
        ("at the start", format!("{t} not allowed")),
        ("after words", format!("denied for {t}")),
        ("across a 120 cut", format!("{}{t}", "x".repeat(100))),
        ("after a tab", format!("Bearer\t{t}")),
        ("twice", format!("{t} and {t}")),
    ];
    for (status, error) in [
        (400u16, "E_NOTIFY_REFUSED"),
        (401, "E_NOTIFY_REFUSED"),
        (500, "E_NOTIFY_HTTP"),
    ] {
        for (name, text) in &placements {
            let f = FakeHttp::start(with_reason(status, text.clone()));
            let r = deliver(&ntfy_cfg(&f.url, &[]), &tok(t), None, 5.0);
            assert_eq!(
                triple(&r),
                (json!(false), json!(status), json!(error)),
                "{name}"
            );
        }
    }
    let po = [
        ("both keys", format!("app {PO_APP} user {PO_USER}")),
        ("across a 120 cut", format!("{}{PO_USER}", "x".repeat(100))),
        (
            "password=",
            format!("password={} {PO_APP}", "x".repeat(950)),
        ),
    ];
    for (name, text) in po {
        let f = FakeHttp::start(with_reason(400, text));
        let r = deliver(&pushover_cfg(Some(&f.url)), &po_secret(), None, 5.0);
        assert_eq!(
            triple(&r),
            (json!(false), json!(400), json!("E_NOTIFY_REFUSED")),
            "{name}"
        );
    }
}

/// test_notify_send.py Deliver.test_secret_tag_is_never_published (4d.2)
#[test]
fn deliver_secret_tag_is_never_published() {
    let f = FakeHttp::start(reply(200, b"ok", &[]));
    let r = deliver(
        &ntfy_cfg(&f.url, &[]),
        &tok(TAG_TOKEN),
        Some(msg(&[("tags", json!(["ci", TAG_TOKEN]))])),
        5.0,
    );
    assert_eq!(r["ok"], true);
    let body = String::from_utf8(f.requests()[0].body.clone()).unwrap();
    assert!(!body.contains(TAG_TOKEN));
    let doc: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(doc.get("tags").cloned().unwrap_or(json!([])), json!(["ci"]));
}

/// test_notify_send.py Deliver.test_no_late_send_control_without_delay (4e.4): the same path with no delay: one
/// POST, on time. The delayed half (test_no_late_send_after_a_timeout) patches socket calls: NOT-PORTED.md.
#[test]
fn deliver_no_late_send_control_without_delay() {
    for host in ["127.0.0.1", "localhost"] {
        let f = FakeHttp::start(reply(200, b"ok", &[]));
        let t0 = Instant::now();
        let r = deliver(
            &ntfy_cfg(&format!("http://{host}:{}", f.port), &[]),
            &tok(NTFY_TOKEN),
            None,
            1.0,
        );
        let took = t0.elapsed();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(
            (r["ok"].clone(), r["status"].clone()),
            (json!(true), json!(200)),
            "{host}"
        );
        assert!(took < Duration::from_millis(1500), "{host}: {took:?}");
        assert_eq!(f.posts().len(), 1, "{host}");
    }
}

/// test_notify_send.py Deliver.test_reads_that_raise_are_counted_and_bounded (4d.6). The byte counts (A27) are not
/// ported (NOT-PORTED.md); the status and the time bound are.
#[test]
fn deliver_reads_that_raise_are_bounded() {
    let chunk = vec![b'c'; 16384];
    let mut frames = Vec::new();
    for _ in 0..10 {
        frames.extend(b"4000\r\n");
        frames.extend(&chunk);
        frames.extend(b"\r\n");
    }
    let chunked = |after: Vec<u8>| {
        respond(move |w, _rec, _rel| {
            let _ = w.write_all(b"HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
            let _ = w.write_all(&after);
        })
    };
    let truncated = respond(|w, _rec, _rel| {
        let _ = w.write_all(
            format!("HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n", 1 << 20).as_bytes(),
        );
        let _ = w.write_all(&vec![b't'; 200 << 10]); // then the connection closes: 1 MiB promised
    });
    let cat = |a: &[u8], b: &[u8]| [a, b].concat();
    let cases = [
        (
            "bad size line after 160 KiB",
            chunked(cat(&frames, b"zz\r\n")),
        ),
        (
            "bad size line at 64 KiB",
            chunked(cat(&cat(b"10000\r\n", &vec![b'c'; 65536]), b"\r\nzz\r\n")),
        ),
        (
            "chunk cut short after 160 KiB",
            chunked(cat(&frames, &cat(b"4000\r\n", &[b'c'; 100]))),
        ),
        (
            "first chunk cut short",
            chunked(cat(b"100000\r\n", &vec![b'c'; 200 << 10])),
        ),
        ("content-length cut short", truncated),
    ];
    for (name, resp) in cases {
        let f = FakeHttp::start(resp);
        let t0 = Instant::now();
        let r = deliver(&ntfy_cfg(&f.url, &[]), &tok(NTFY_TOKEN), None, 3.0);
        assert!(t0.elapsed() < Duration::from_millis(4500), "{name}");
        assert!(
            r["status"] == json!(200) || r["status"].is_null(),
            "{name}: {r}"
        );
    }
}

/// test_notify_send.py Deliver.test_every_3xx_is_an_http_error_and_no_location_is_followed (4d.5)
#[test]
fn deliver_every_3xx_is_an_http_error_and_no_location_is_followed() {
    let other = FakeHttp::start(reply(200, b"ok", &[]));
    let other_x = format!("{}/x", other.url);
    let locations: [(&str, Option<&str>); 5] = [
        ("other server", Some(&other_x)),
        ("same server", Some("/again")),
        ("malformed", Some("http://[bad")),
        ("absent", None),
        ("empty", Some("")),
    ];
    for status in [300u16, 301, 302, 303, 304, 305, 307, 308] {
        for (name, loc) in &locations {
            let headers: Vec<(&str, &str)> = loc.map(|l| vec![("Location", l)]).unwrap_or_default();
            let first = FakeHttp::start(reply(status, b"", &headers));
            let r = deliver(&ntfy_cfg(&first.url, &[]), &tok(NTFY_TOKEN), None, 5.0);
            assert_eq!(
                triple(&r),
                (json!(false), json!(status), json!("E_NOTIFY_HTTP")),
                "{status} {name}"
            );
            assert_eq!(first.requests().len(), 1, "{status} {name}");
        }
    }
    for name in ["malformed", "absent"] {
        let headers: Vec<(&str, &str)> = if name == "malformed" {
            vec![("Location", "http://[bad")]
        } else {
            vec![]
        };
        let first = FakeHttp::start(reply(302, b"", &headers));
        let r = deliver(&pushover_cfg(Some(&first.url)), &po_secret(), None, 5.0);
        assert_eq!(
            triple(&r),
            (json!(false), json!(302), json!("E_NOTIFY_HTTP")),
            "pushover {name}"
        );
        assert_eq!(first.requests().len(), 1);
    }
    assert!(other.requests().is_empty());
}

/// test_notify_send.py Deliver.test_loopback_http_never_uses_an_environment_proxy (4d.7). The parent runs the trap;
/// a child run with every proxy variable set to the trap delivers to a second fake.
#[test]
fn deliver_loopback_http_never_uses_an_environment_proxy() {
    const NAME: &str = "deliver_loopback_http_never_uses_an_environment_proxy";
    if is_child(NAME) {
        let f = FakeHttp::start(reply(200, b"ok", &[]));
        let cases = [
            ("ntfy 127.0.0.1", ntfy_cfg(&f.url, &[]), tok(NTFY_TOKEN)),
            (
                "ntfy localhost",
                ntfy_cfg(&format!("http://localhost:{}", f.port), &[]),
                tok(NTFY_TOKEN),
            ),
            (
                "pushover 127.0.0.1",
                pushover_cfg(Some(&format!("{}/1/messages.json", f.url))),
                po_secret(),
            ),
        ];
        for (name, cfg, sec) in &cases {
            let r = deliver(cfg, sec, None, 5.0);
            assert_eq!(
                (r["ok"].clone(), r["status"].clone()),
                (json!(true), json!(200)),
                "{name}"
            );
        }
        assert_eq!(f.posts().len(), cases.len());
        return;
    }
    let trap = FakeHttp::start(reply(200, b"trapped", &[]));
    let env: Vec<(&str, String)> = [
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
    ]
    .into_iter()
    .map(|k| (k, trap.url.clone()))
    .collect();
    let (ok, out) = run_child(NAME, &env, &["no_proxy", "NO_PROXY"], None);
    assert!(ok, "{out}");
    assert!(
        trap.requests().is_empty(),
        "a loopback delivery went to the proxy"
    );
}

/// test_notify_send.py Deliver.test_trusted_certificate_for_another_host_name_is_refused (4d.7, A23). The child run
/// sets SSL_CERT_FILE to a test CA; when the control (a CA-signed certificate for IP 127.0.0.1) does not deliver,
/// the module's TLS setup does not take SSL_CERT_FILE and the test skips, as the Python one does.
#[test]
fn deliver_trusted_certificate_for_another_host_name_is_refused() {
    const NAME: &str = "deliver_trusted_certificate_for_another_host_name_is_refused";
    let Some(openssl) = mm_tests_ext::openssl() else {
        eprintln!("skipped: needs the openssl command to make a test CA");
        return;
    };
    if is_child(NAME) {
        let pki = std::path::PathBuf::from(std::env::var("MM_T5_PKI").unwrap());
        let ip = mm_tests_ext::TlsServer::start(&openssl, &pki.join("ip.pem"), &pki.join("ip.key"))
            .unwrap();
        let r = deliver(
            &ntfy_cfg(&format!("https://127.0.0.1:{}", ip.port), &[]),
            &tok(NTFY_TOKEN),
            None,
            3.0,
        );
        if r["ok"] != true {
            println!(
                "SKIP: the module's TLS context did not take the test CA (A23): {}",
                r["detail"]
            );
            return;
        }
        let other = mm_tests_ext::TlsServer::start(
            &openssl,
            &pki.join("other.pem"),
            &pki.join("other.key"),
        )
        .unwrap();
        let r = deliver(
            &ntfy_cfg(&format!("https://127.0.0.1:{}", other.port), &[]),
            &tok(NTFY_TOKEN),
            None,
            3.0,
        );
        assert_eq!(
            triple(&r),
            (json!(false), Value::Null, json!("E_NOTIFY_NET"))
        );
        std::thread::sleep(Duration::from_millis(200));
        assert!(!other.seen().contains("POST"), "TLS checks the host name");
        return;
    }
    let d = TempDir::new("notify-pki");
    let dir = d.path();
    let run = |args: &[&str]| mm_tests_ext::run_openssl(&openssl, dir, args);
    let mut ok = run(&[
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-keyout",
        "ca.key",
        "-out",
        "ca.pem",
        "-days",
        "1",
        "-subj",
        "/CN=notify test CA",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
        "-addext",
        "keyUsage=critical,keyCertSign,cRLSign",
    ]);
    for (name, cn, san) in [
        ("ip", "127.0.0.1", "IP:127.0.0.1"),
        ("other", "other.example", "DNS:other.example"),
    ] {
        std::fs::write(
            dir.join(format!("{name}.ext")),
            format!("subjectAltName={san}\nbasicConstraints=critical,CA:FALSE\n\
                     keyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n\
                     subjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid,issuer\n"),
        )
        .unwrap();
        let (key, csr, pem, ext) = (
            format!("{name}.key"),
            format!("{name}.csr"),
            format!("{name}.pem"),
            format!("{name}.ext"),
        );
        let subj = format!("/CN={cn}");
        ok =
            ok && run(&[
                "req", "-newkey", "rsa:2048", "-nodes", "-keyout", &key, "-out", &csr, "-subj",
                &subj,
            ]) && run(&[
                "x509",
                "-req",
                "-in",
                &csr,
                "-CA",
                "ca.pem",
                "-CAkey",
                "ca.key",
                "-CAcreateserial",
                "-out",
                &pem,
                "-days",
                "1",
                "-extfile",
                &ext,
            ]);
    }
    if !ok {
        eprintln!("skipped: openssl could not make the test CA");
        return;
    }
    let (ok, out) = run_child(
        NAME,
        &[
            ("SSL_CERT_FILE", dir.join("ca.pem").display().to_string()),
            ("MM_T5_PKI", dir.display().to_string()),
        ],
        &mm_tests_ext::PROXY_VARS,
        None,
    );
    assert!(ok, "{out}");
    if out.contains("SKIP:") {
        eprintln!(
            "skipped: {}",
            out.lines().find(|l| l.contains("SKIP:")).unwrap_or("")
        );
    }
}

// --------------------------------------------------------------------------------------------- import

/// test_notify_send.py ImportSideEffects.test_import_and_use_write_nothing_and_touch_no_network_or_profile. The
/// Python audit hook (every open, socket and process call) is not ported; the child run uses check_url, read_secret
/// and render with HOME, MM_DATA, MM_BASE, MM_PROFILE and XDG folders inside a temporary root, from a working folder
/// inside it, and the root's tree must not change.
#[test]
fn use_writes_nothing() {
    const NAME: &str = "use_writes_nothing";
    if is_child(NAME) {
        let secret = std::env::var("MM_T5_SECRET").unwrap();
        assert_eq!(
            (
                api::check_url("https://ntfy.example.net"),
                api::check_url("http://ntfy.example.net")
            ),
            (true, false)
        );
        let sec = api::read_secret(Path::new(&secret), Some("ntfy")).unwrap();
        let cfg = json!({"enabled": true, "service": "ntfy", "url": "https://ntfy.example.net", "topic": "mm-alerts",
            "alert_levels": ["ACTION"], "ring_levels": ["ACTION"], "send_cleared": true, "alerts_per_hour": 30,
            "timeout_s": 10, "ring_retry_s": 60, "ring_expire_s": 1800});
        let m = json!({"title": "t", "text": "x", "level": "normal", "sender": "mm", "tags": []});
        api::render(&cfg, &Value::Object(sec), &m).unwrap();
        return;
    }
    let root = TempDir::new("notify-import");
    for d in ["home", "data", "base", "cwd", "config", "secrets"] {
        std::fs::create_dir(root.join(d)).unwrap();
    }
    let profile = root.write(
        "profile.toml",
        b"name = \"import-test\"\n[notify]\nenabled = true\n",
        0o644,
    );
    let secret = root.write(
        "secrets/notify-secret.json",
        dumps(&tok("abc")).as_bytes(),
        0o600,
    );
    let before = root.tree();
    let p = |n: &str| root.join(n).display().to_string();
    let (ok, out) = run_child(
        NAME,
        &[
            ("HOME", p("home")),
            ("MM_DATA", p("data")),
            ("MM_BASE", p("base")),
            ("MM_PROFILE", profile.display().to_string()),
            ("XDG_CONFIG_HOME", p("config")),
            ("XDG_DATA_HOME", p("data")),
            ("MM_T5_SECRET", secret.display().to_string()),
        ],
        &mm_tests_ext::PROXY_VARS,
        Some(&root.join("cwd")),
    );
    assert!(ok, "{out}");
    assert_eq!(
        root.tree(),
        before,
        "no file written under HOME, data, base or cwd"
    );
}
