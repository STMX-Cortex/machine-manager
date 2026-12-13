// SPDX-License-Identifier: Apache-2.0
//! End-to-end flows of mm-notify against a local fake ntfy/Pushover server on 127.0.0.1 (never a real service)
//! and a temporary data folder, after tests/test_notify.py and tests/test_notify_send.py. The tests share the
//! process-wide MM_DATA override, so they run one at a time (LOCK).
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::panic
)]

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use mm_notify::state::{self, Lock, RunLock};
use serde_json::{Map, Value, json};

static LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone)]
enum Answer {
    Status(u16),
    Hang(u64),
    /// Wait this many ms, then answer the status.
    Hold(u64, u16),
}

#[derive(Debug, Clone)]
struct Seen {
    head: String,
    body: Vec<u8>,
}

struct Fake {
    port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
    answers: Arc<Mutex<VecDeque<Answer>>>,
}

fn handle(mut s: TcpStream, seen: &Mutex<Vec<Seen>>, answers: &Mutex<VecDeque<Answer>>) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut head = String::new();
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        head.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    let len = head
        .lines()
        .find_map(|l| {
            l.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .map(|v| v.trim().parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).unwrap();
    seen.lock().unwrap().push(Seen { head, body });
    let answer = answers
        .lock()
        .unwrap()
        .pop_front()
        .unwrap_or(Answer::Status(200));
    let status = match answer {
        Answer::Status(c) => c,
        Answer::Hang(ms) => {
            std::thread::sleep(Duration::from_millis(ms));
            200
        }
        Answer::Hold(ms, c) => {
            std::thread::sleep(Duration::from_millis(ms));
            c
        }
    };
    let payload = b"{\"id\":\"fakeid\"}";
    let mut out = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        payload.len()
    );
    if (300..400).contains(&status) {
        out.push_str("Location: http://127.0.0.1:1/followed\r\n");
    }
    out.push_str("\r\n");
    let _ = s.write_all(out.as_bytes());
    let _ = s.write_all(payload);
}

impl Fake {
    fn start() -> Fake {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let answers = Arc::new(Mutex::new(VecDeque::new()));
        let (s2, a2) = (seen.clone(), answers.clone());
        std::thread::spawn(move || {
            for c in l.incoming() {
                let Ok(c) = c else { continue };
                let (s3, a3) = (s2.clone(), a2.clone());
                std::thread::spawn(move || handle(c, &s3, &a3));
            }
        });
        Fake {
            port,
            seen,
            answers,
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn answer(&self, a: Answer) {
        self.answers.lock().unwrap().push_back(a);
    }

    fn posts(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn ntfy(&self) -> Vec<Value> {
        self.posts()
            .iter()
            .map(|s| serde_json::from_slice(&s.body).unwrap())
            .collect()
    }
}

struct Env {
    _guard: MutexGuard<'static, ()>,
    root: PathBuf,
    fake: Fake,
}

impl Env {
    fn new() -> Env {
        let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir();
        let root = base.join(format!(
            "mm-c10-flow-{}-{}",
            std::process::id(),
            mm_notify_test_id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        mm_base::paths::set_env("MM_DATA", root.join("data").to_str().unwrap());
        Env {
            _guard: guard,
            root,
            fake: Fake::start(),
        }
    }

    fn profile(&self, over: Value) -> Map<String, Value> {
        let mut n = json!({"enabled": true, "service": "ntfy", "url": self.fake.url(), "topic": "mm-alerts"});
        for (k, v) in over.as_object().unwrap() {
            if v.is_null() {
                n.as_object_mut().unwrap().remove(k);
            } else {
                n[k] = v.clone();
            }
        }
        json!({"name": "notify-test", "machine_id": "test-machine", "notify": n})
            .as_object()
            .unwrap()
            .clone()
    }

    fn data(&self, parts: &[&str]) -> PathBuf {
        let mut p = self.root.join("data");
        for x in parts {
            p.push(x);
        }
        p
    }

    fn grant(&self, name: &str, level: &str, per_hour: i64) -> String {
        let g = mm_notify::grant(name, level, per_hour, None).unwrap();
        g["key_file"].as_str().unwrap().to_string()
    }

    fn sent(&self) -> Vec<Value> {
        std::fs::read_to_string(self.data(&["notify", "sent.jsonl"]))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn statuses(&self) -> Vec<String> {
        self.sent()
            .iter()
            .map(|r| r["status"].as_str().unwrap().to_string())
            .collect()
    }

    fn state(&self) -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(self.data(&["notify", "state.json"])).unwrap(),
        )
        .unwrap()
    }

    fn alerts(&self, recs: &[Value]) {
        let p = self.data(&["alerts.jsonl"]);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(p)
            .unwrap();
        for r in recs {
            writeln!(f, "{}", serde_json::to_string(r).unwrap()).unwrap();
        }
    }

    fn secret(&self, obj: Value, mode: u32) -> String {
        let p = self.root.join("secret.json");
        let _ = std::fs::remove_file(&p);
        std::fs::write(&p, serde_json::to_string(&obj).unwrap()).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        p.to_str().unwrap().to_string()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn mm_notify_test_id() -> u64 {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
}

fn now() -> f64 {
    mm_base::time::now()
}

fn send(
    _e: &Env,
    p: &Map<String, Value>,
    key: &str,
    level: &str,
    title: &str,
    text: &str,
) -> Result<Map<String, Value>, mm_base::MmError> {
    mm_notify::send(p, Some(key), level, title, text, &[], None)
}

fn alert(seq: i64, name: &str, level: &str) -> Value {
    json!({"seq": seq, "time": 1, "name": name, "key": name, "level": level, "text": format!("{name} text"),
           "why": "raised", "machine_id": "test-machine"})
}

#[test]
fn send_delivers_once_with_the_grant_name() {
    let e = Env::new();
    let p = e.profile(json!({}));
    let key = e.grant("ci-bot", "normal", 5);
    let r = mm_notify::send(
        &p,
        Some(&key),
        "normal",
        "PR 12 needs you",
        "line one\nline two",
        &["ci".into()],
        None,
    )
    .unwrap();
    assert_eq!(r["notify"], "delivered");
    let id = r["id"].as_str().unwrap();
    assert_eq!(id.len(), 12);
    let bodies = e.fake.ntfy();
    assert_eq!(bodies.len(), 1);
    assert_eq!(
        bodies[0],
        json!({"topic": "mm-alerts", "title": "[ci-bot] PR 12 needs you", "message": "line one line two", "priority": 3, "tags": ["ci"]})
    );
    let head = &e.fake.posts()[0].head;
    assert!(head.starts_with("POST / HTTP/1.1\r\n"), "{head}");
    assert!(head.contains(&format!("Host: 127.0.0.1:{}\r\n", e.fake.port)));
    assert!(!head.to_ascii_lowercase().contains("authorization"));
    let sent = e.sent();
    assert_eq!(sent.len(), 1);
    let keys: Vec<&String> = sent[0].as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        vec![
            "error", "id", "level", "sender", "source", "status", "time", "title"
        ]
    );
    assert_eq!(sent[0]["status"], "delivered");
    assert_eq!(sent[0]["sender"], "ci-bot");
    let st = e.state();
    assert_eq!(st["hour"].as_array().unwrap().len(), 1);
    assert_eq!(st["recent"].as_array().unwrap().len(), 1);
    assert!(st["last_delivery"].is_f64());
    assert!(st["queue"].as_array().unwrap().is_empty());
    let mode = std::fs::metadata(e.data(&["notify", "state.json"]))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
    let mode = std::fs::metadata(e.data(&["notify"]))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700);
}

#[test]
fn send_checks_in_order() {
    let e = Env::new();
    let p = e.profile(json!({}));
    let off = e.profile(json!({"enabled": false}));
    let key = e.grant("ci-bot", "normal", 2);
    assert_eq!(
        send(&e, &off, &key, "normal", "t", "").unwrap_err().code,
        "E_NOTIFY_OFF"
    );
    let bad = e.root.join("bad.key");
    std::fs::write(&bad, "0".repeat(64)).unwrap();
    assert_eq!(
        send(&e, &p, bad.to_str().unwrap(), "normal", "t", "")
            .unwrap_err()
            .code,
        "E_NOTIFY_KEY"
    );
    assert_eq!(
        send(&e, &p, &key, "ring", "t", "").unwrap_err().code,
        "E_NOTIFY_LEVEL"
    );
    assert_eq!(
        send(&e, &p, &key, "loud", "t", "").unwrap_err().code,
        "E_USAGE"
    );
    assert_eq!(
        send(&e, &p, &key, "normal", " \n ", "").unwrap_err().code,
        "E_USAGE"
    );
    assert_eq!(
        send(&e, &p, &key, "normal", "same", "x").unwrap()["notify"],
        "delivered"
    );
    let dup = send(&e, &p, &key, "normal", "same", "x").unwrap_err();
    assert_eq!(dup.code, "E_NOTIFY_DUPLICATE");
    assert_eq!(
        dup.to_string(),
        "E_NOTIFY_DUPLICATE the same message was sent in the last 600 s; fix: send it only once; change the title or text when something changed"
    );
    assert_eq!(
        send(&e, &p, &key, "normal", "other", "x").unwrap()["notify"],
        "delivered"
    );
    let lim = send(&e, &p, &key, "normal", "third", "x").unwrap_err();
    assert_eq!(
        lim.to_string(),
        "E_NOTIFY_LIMIT grant ci-bot reached its limit of 2 messages per hour; fix: wait, or ask the owner to raise --per-hour"
    );
    assert_eq!(e.fake.posts().len(), 2);
    assert_eq!(
        e.statuses(),
        vec!["delivered", "duplicate", "delivered", "limited"]
    );
    // a re-grant makes a new key; the old one stops working
    let key2 = e.grant("ci-bot", "normal", 2);
    assert_eq!(
        std::fs::read_to_string(&key).unwrap(),
        std::fs::read_to_string(&key2).unwrap()
    );
    assert!(mm_notify::revoke("ci-bot").unwrap());
    assert_eq!(
        send(&e, &p, &key2, "normal", "after revoke", "")
            .unwrap_err()
            .code,
        "E_NOTIFY_KEY"
    );
    assert!(!mm_notify::revoke("ci-bot").unwrap());
}

#[test]
fn send_failures_queue_or_refuse() {
    let e = Env::new();
    let p = e.profile(json!({}));
    let key = e.grant("ci-bot", "ring", 10);
    e.fake.answer(Answer::Status(500));
    let t0 = now();
    let r = send(&e, &p, &key, "ring", "server down", "").unwrap();
    assert_eq!(r["notify"], "queued");
    let st = e.state();
    let q = st["queue"].as_array().unwrap();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0]["tries"], 1);
    assert_eq!(q[0]["error"], "E_NOTIFY_HTTP");
    let next = q[0]["next"].as_f64().unwrap();
    assert!(next >= t0 + 29.0 && next <= now() + 31.0, "{next}");
    // a refusal is not retried and is no duplicate when sent again
    e.fake.answer(Answer::Status(403));
    let err = send(&e, &p, &key, "normal", "refused one", "").unwrap_err();
    assert_eq!(
        err.to_string(),
        "E_NOTIFY_REFUSED the service refused the message (HTTP 403): HTTP 403 refused; fix: ask the owner to check [notify] and the secret file; mm notify test"
    );
    assert_eq!(e.state()["queue"].as_array().unwrap().len(), 1);
    e.fake.answer(Answer::Status(403));
    assert_eq!(
        send(&e, &p, &key, "normal", "refused one", "")
            .unwrap_err()
            .code,
        "E_NOTIFY_REFUSED"
    );
    // a 3xx is never followed
    e.fake.answer(Answer::Status(302));
    assert_eq!(
        send(&e, &p, &key, "normal", "moved", "").unwrap()["notify"],
        "queued"
    );
    assert!(e.fake.posts().iter().all(|s| s.head.starts_with("POST / ")));
    assert_eq!(e.fake.posts().len(), 4);
    // the timer retries the due items
    let out = mm_notify::run(&p, Some(now() + 31.0)).unwrap();
    assert_eq!(out.rc, 0);
    assert_eq!(out.record["delivered"], 2);
    assert!(e.state()["queue"].as_array().unwrap().is_empty());
    assert_eq!(
        e.statuses(),
        vec![
            "queued",
            "refused",
            "refused",
            "queued",
            "delivered",
            "delivered"
        ]
    );
}

#[test]
fn deliver_has_one_deadline() {
    let e = Env::new();
    let p = e.profile(json!({"timeout_s": 1}));
    let key = e.grant("ci-bot", "normal", 10);
    e.fake.answer(Answer::Hang(3000));
    let t = Instant::now();
    assert_eq!(
        send(&e, &p, &key, "normal", "slow", "").unwrap()["notify"],
        "queued"
    );
    let took = t.elapsed().as_secs_f64();
    assert!(took < 2.5, "{took}");
    assert_eq!(e.state()["queue"][0]["error"], "E_NOTIFY_NET");
}

#[test]
fn https_to_a_plain_server_never_posts() {
    let e = Env::new();
    let p = e.profile(json!({"url": format!("https://127.0.0.1:{}", e.fake.port), "timeout_s": 1}));
    let err = mm_notify::test(&p, "normal").unwrap_err();
    assert_eq!(err.code, "E_NOTIFY_NET");
    assert!(e.fake.posts().is_empty());
}

#[test]
fn test_message_and_status() {
    let e = Env::new();
    let p = e.profile(json!({}));
    let st = mm_notify::status(&p).unwrap();
    let keys: Vec<&String> = st.keys().collect();
    assert_eq!(
        keys,
        vec![
            "notify",
            "service",
            "host",
            "secret",
            "cursor",
            "queued",
            "last_delivery",
            "grants"
        ]
    );
    assert_eq!(st["notify"], "on");
    assert_eq!(st["host"], "127.0.0.1");
    assert_eq!(st["secret"], "none");
    assert_eq!(st["cursor"], Value::Null);
    assert!(!e.data(&["notify"]).exists(), "status writes nothing");
    let r = mm_notify::test(&p, "quiet").unwrap();
    assert_eq!(r["notify"], "delivered");
    let b = &e.fake.ntfy()[0];
    assert_eq!(b["title"], "[mm] test");
    assert_eq!(b["message"], "machine-manager test from test-machine");
    assert_eq!(b["priority"], 2);
    let st = mm_notify::status(&p).unwrap();
    assert!(st["last_delivery"].is_string());
    e.fake.answer(Answer::Status(500));
    let err = mm_notify::test(&p, "normal").unwrap_err();
    assert_eq!(
        err.to_string(),
        "E_NOTIFY_HTTP test message not delivered (HTTP 500): HTTP 500 server error; fix: check [notify] url/topic and the secret file (NOTIFY.md)"
    );
    assert!(
        e.state()["queue"].as_array().unwrap().is_empty(),
        "a test is never queued"
    );
    let off = e.profile(json!({"enabled": false}));
    assert_eq!(mm_notify::status(&off).unwrap()["notify"], "off");
}

#[test]
fn run_sends_new_alerts_only() {
    let e = Env::new();
    let p = e.profile(json!({}));
    e.alerts(&[alert(1, "OLD", "ACTION"), alert(2, "OLDER", "ACTION")]);
    let r = mm_notify::run(&p, None).unwrap();
    assert_eq!(r.rc, 0);
    assert_eq!(r.record["cursor"], 2);
    let keys: Vec<&String> = r.record.keys().collect();
    assert_eq!(
        keys,
        vec![
            "notify",
            "delivered",
            "queued",
            "failed",
            "refused",
            "suppressed",
            "dropped",
            "cursor"
        ]
    );
    assert!(e.fake.posts().is_empty(), "the first run sends no history");
    let mut cleared = alert(5, "MEM_RED", "ACTION");
    cleared["why"] = json!("cleared");
    e.alerts(&[
        alert(3, "MEM_RED", "ACTION"),
        alert(4, "DISK", "ATTENTION"),
        alert(4, "DISK", "ATTENTION"),
        cleared,
        alert(6, "NOTE", "INFO"),
    ]);
    let r = mm_notify::run(&p, None).unwrap();
    assert_eq!(r.record["delivered"], 3);
    assert_eq!(r.record["cursor"], 6);
    let b = e.fake.ntfy();
    let got: Vec<(String, i64)> = b
        .iter()
        .map(|x| {
            (
                x["title"].as_str().unwrap().into(),
                x["priority"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            ("[mm] MEM_RED".into(), 5),
            ("[mm] DISK".into(), 3),
            ("[mm] MEM_RED".into(), 2)
        ]
    );
    assert_eq!(b[0]["message"], "MEM_RED text (machine test-machine)");
    // a new sequence (lower seq) restarts the cursor and sends nothing old
    std::fs::remove_file(e.data(&["alerts.jsonl"])).unwrap();
    e.alerts(&[alert(1, "NEW", "ACTION")]);
    let r = mm_notify::run(&p, None).unwrap();
    assert_eq!(r.record["cursor"], 1);
    assert_eq!(e.fake.posts().len(), 3);
    // a rotated log is read too
    std::fs::rename(e.data(&["alerts.jsonl"]), e.data(&["alerts.jsonl.1"])).unwrap();
    e.alerts(&[alert(2, "AFTER", "ACTION")]);
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(e.data(&["alerts.jsonl.1"]))
        .unwrap();
    writeln!(f, "{}", alert(2, "AFTER", "ACTION")).unwrap();
    drop(f);
    std::fs::write(e.data(&["alerts.jsonl"]), "").unwrap();
    let r = mm_notify::run(&p, None).unwrap();
    assert_eq!(r.record["delivered"], 1);
    assert_eq!(r.record["cursor"], 2);
}

#[test]
fn run_limits_and_the_suppressed_notice() {
    let e = Env::new();
    let p = e.profile(json!({"alerts_per_hour": 1}));
    e.alerts(&[alert(1, "START", "ACTION")]);
    mm_notify::run(&p, None).unwrap();
    e.alerts(&[
        alert(2, "A", "ACTION"),
        alert(3, "B", "ACTION"),
        alert(4, "C", "ACTION"),
    ]);
    let r = mm_notify::run(&p, None).unwrap();
    assert_eq!(
        (
            r.record["delivered"].clone(),
            r.record["suppressed"].clone()
        ),
        (json!(1), json!(2))
    );
    assert_eq!(e.state()["suppressed"], 2);
    let r = mm_notify::run(&p, None).unwrap();
    assert_eq!(r.record["delivered"], 0, "the hour slot is still taken");
    let r = mm_notify::run(&p, Some(now() + 3700.0)).unwrap();
    assert_eq!(r.record["delivered"], 1);
    let b = e.fake.ntfy();
    assert_eq!(b.len(), 2);
    assert_eq!(b[1]["title"], "[mm] alerts suppressed");
    assert_eq!(
        b[1]["message"],
        "2 alerts suppressed (machine test-machine)"
    );
    assert_eq!(b[1]["priority"], 2);
    assert_eq!(e.state()["suppressed"], 0);
}

#[test]
fn run_failures_back_off_and_expire() {
    let e = Env::new();
    let p = e.profile(json!({}));
    e.alerts(&[alert(1, "START", "ACTION")]);
    mm_notify::run(&p, None).unwrap();
    e.alerts(&[alert(2, "A", "ACTION")]);
    e.fake.answer(Answer::Status(503));
    let r = mm_notify::run(&p, None).unwrap();
    assert_eq!((r.rc, r.record["queued"].clone()), (1, json!(1)));
    let r = mm_notify::run(&p, None).unwrap();
    assert_eq!(r.record["delivered"], 0, "not due yet");
    e.fake.answer(Answer::Status(503));
    let r = mm_notify::run(&p, Some(now() + 31.0)).unwrap();
    assert_eq!((r.rc, r.record["failed"].clone()), (1, json!(1)));
    let q = e.state()["queue"][0].clone();
    assert_eq!(q["tries"], 2);
    let r = mm_notify::run(&p, Some(now() + 3700.0)).unwrap();
    assert_eq!((r.rc, r.record["dropped"].clone()), (1, json!(1)));
    assert!(e.state()["queue"].as_array().unwrap().is_empty());
    assert_eq!(e.statuses(), vec!["queued", "failed", "dropped"]);
    assert_eq!(e.sent()[2]["error"], "E_NOTIFY_HTTP");
}

#[test]
fn bad_state_stops_every_verb() {
    let e = Env::new();
    let p = e.profile(json!({}));
    let key = e.grant("ci-bot", "normal", 5);
    let sp = e.data(&["notify", "state.json"]);
    for bad in [
        "{",
        "[]",
        r#"{"schema_version": 2, "cursor": null, "suppressed": 0, "last_delivery": null, "queue": [], "hour": [], "recent": []}"#,
        r#"{"schema_version": 1, "cursor": null, "suppressed": 0, "last_delivery": null, "queue": [], "hour": [], "recent": [], "x": 1}"#,
        r#"{"schema_version": 1, "cursor": 1.0, "suppressed": 0, "last_delivery": null, "queue": [], "hour": [], "recent": []}"#,
        r#"{"schema_version": 1, "cursor": true, "suppressed": 0, "last_delivery": null, "queue": [], "hour": [], "recent": []}"#,
        r#"{"schema_version": 1, "cursor": 9007199254740993, "suppressed": 0, "last_delivery": null, "queue": [], "hour": [], "recent": []}"#,
        r#"{"schema_version": 1, "cursor": null, "suppressed": 0, "last_delivery": 1e12, "queue": [], "hour": [], "recent": []}"#,
        r#"{"schema_version": 1, "cursor": null, "cursor": null, "suppressed": 0, "last_delivery": null, "queue": [], "hour": [], "recent": []}"#,
        r#"{"schema_version": 1, "cursor": null, "suppressed": 0, "last_delivery": NaN, "queue": [], "hour": [], "recent": []}"#,
        r#"{"schema_version": 1, "cursor": null, "suppressed": 0, "last_delivery": null, "queue": [], "hour": [{"id": "abc", "source": "mm", "sender": "mm", "time": 1}], "recent": []}"#,
        // R3a B4: an object whose key is serde_json's private number token stays an object (not the integer 1)
        r#"{"schema_version":1,"cursor":{"$serde_json::private::Number":"1"},"suppressed":0,"last_delivery":null,"queue":[],"hour":[],"recent":[],"delivering":[]}"#,
    ] {
        std::fs::write(&sp, bad).unwrap();
        assert_eq!(
            send(&e, &p, &key, "normal", "t", "").unwrap_err().code,
            "E_NOTIFY_STATE",
            "{bad}"
        );
        assert_eq!(
            mm_notify::run(&p, None).unwrap_err().code,
            "E_NOTIFY_STATE",
            "{bad}"
        );
        assert_eq!(
            mm_notify::test(&p, "normal").unwrap_err().code,
            "E_NOTIFY_STATE",
            "{bad}"
        );
        assert_eq!(
            mm_notify::status(&p).unwrap_err().code,
            "E_NOTIFY_STATE",
            "{bad}"
        );
        assert_eq!(std::fs::read_to_string(&sp).unwrap(), bad, "the file stays");
    }
    assert!(e.fake.posts().is_empty());
    // without `delivering` (an older state) it loads
    std::fs::write(&sp, r#"{"schema_version": 1, "cursor": 3, "suppressed": 0, "last_delivery": 5, "queue": [], "hour": [], "recent": []}"#).unwrap();
    assert_eq!(mm_notify::status(&p).unwrap()["cursor"], 3);
}

#[test]
fn lock_files_must_be_own_regular_files() {
    let e = Env::new();
    let p = e.profile(json!({}));
    e.grant("ci-bot", "normal", 5);
    let lock = e.data(&["notify", "run.lock"]);
    std::os::unix::fs::symlink(e.root.join("elsewhere"), &lock).unwrap();
    let err = mm_notify::run(&p, None).unwrap_err();
    assert_eq!(
        err.to_string(),
        "E_NOTIFY_STATE notify/run.lock cannot be opened (a link, or not a file); fix: move it away; mm notify makes it again"
    );
    assert!(!e.root.join("elsewhere").exists());
    std::fs::remove_file(&lock).unwrap();
    // a second run while one holds run.lock is busy and does nothing
    let held = RunLock::try_acquire().unwrap().unwrap();
    let r = mm_notify::run(&p, None).unwrap();
    assert_eq!(r.rc, 0);
    assert_eq!(
        serde_json::Value::Object(r.record),
        json!({"notify": "busy"})
    );
    drop(held);
    let _l = Lock::acquire().unwrap();
    let mode = std::fs::metadata(e.data(&["notify", "notify.lock"]))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn secret_file_rules() {
    let e = Env::new();
    let token = "tk_abcdefghijklmnopqrstuvwxyz123";
    let sf = e.secret(json!({"token": token}), 0o600);
    assert_eq!(
        mm_notify::read_secret(&sf, Some("ntfy")).unwrap()["token"],
        token
    );
    let p = e.profile(json!({"secret_file": sf}));
    assert_eq!(mm_notify::status(&p).unwrap()["secret"], "ok");
    mm_notify::test(&p, "normal").unwrap();
    assert!(
        e.fake.posts()[0]
            .head
            .contains(&format!("Authorization: Bearer {token}\r\n"))
    );
    for (doc, mode, what) in [
        (
            json!({"token": token}),
            0o644,
            "is readable or writable by others (mode 644)",
        ),
        (
            json!({"token": "bad token"}),
            0o600,
            "has an invalid token value",
        ),
        (
            json!({"token": token, "x": 1}),
            0o600,
            "must hold exactly the keys {token}",
        ),
        (json!([1]), 0o600, "is not a JSON object"),
    ] {
        let sf = e.secret(doc, mode);
        let err = mm_notify::read_secret(&sf, Some("ntfy")).unwrap_err();
        assert_eq!(err.code, "E_NOTIFY_SECRET");
        assert_eq!(err.what, format!("notify secret file {what}"));
        assert!(!err.to_string().contains(token));
    }
    let sf = e.secret(json!({"token": token, "user_key": "u1"}), 0o600);
    let err = mm_notify::read_secret(&sf, None).unwrap_err();
    assert_eq!(
        err.what,
        "notify secret file must hold exactly the keys {token} or {app_token, user_key}"
    );
    let link = e.root.join("link.json");
    let sf = e.secret(json!({"token": token}), 0o600);
    std::os::unix::fs::symlink(&sf, &link).unwrap();
    assert_eq!(
        mm_notify::read_secret(link.to_str().unwrap(), None)
            .unwrap_err()
            .what,
        "notify secret file is a link"
    );
    assert_eq!(
        mm_notify::read_secret(e.root.join("none").to_str().unwrap(), None)
            .unwrap_err()
            .what,
        "notify secret file is missing"
    );
    std::fs::write(&sf, r#"{"token": "a", "token": "b"}"#).unwrap();
    assert_eq!(
        mm_notify::read_secret(&sf, None).unwrap_err().what,
        "notify secret file is not one strict JSON object"
    );
    std::fs::remove_file(&sf).unwrap();
    assert_eq!(mm_notify::status(&p).unwrap()["secret"], "missing");
}

#[test]
fn pushover_form() {
    let e = Env::new();
    let sf = e.secret(json!({"app_token": "a1b2c3", "user_key": "u9y8"}), 0o600);
    let p = e.profile(json!({"service": "pushover", "url": format!("{}/1/messages.json", e.fake.url()), "topic": null, "secret_file": sf, "ring_retry_s": 30}));
    mm_notify::test(&p, "ring").unwrap();
    let s = &e.fake.posts()[0];
    assert!(s.head.starts_with("POST /1/messages.json HTTP/1.1\r\n"));
    assert!(
        s.head
            .contains("Content-Type: application/x-www-form-urlencoded\r\n")
    );
    assert_eq!(
        String::from_utf8(s.body.clone()).unwrap(),
        "token=a1b2c3&user=u9y8&title=%5Bmm%5D+test&message=machine-manager+test+from+test-machine&priority=2&retry=30&expire=1800"
    );
}

#[test]
fn profile_section_rules() {
    let e = Env::new();
    let check = |over: Value| mm_notify::check_line(&e.profile(over)).map_err(|x| x.to_string());
    assert_eq!(check(json!({})), Ok(Some("notify=ok service=ntfy".into())));
    assert_eq!(
        check(json!({"enabled": false})),
        Ok(Some("notify=off".into()))
    );
    let none = json!({"name": "x"}).as_object().unwrap().clone();
    assert_eq!(mm_notify::check_line(&none).unwrap(), None);
    let fix = "; fix: correct [notify] in the profile (NOTIFY.md); mm check";
    for (over, what) in [
        (json!({"colour": 1}), "notify.colour is not a known key"),
        (
            json!({"enabled": 1}),
            "notify.enabled must be true or false",
        ),
        (
            json!({"service": "mail"}),
            "notify.service must be \"ntfy\" or \"pushover\"",
        ),
        (
            json!({"alert_levels": ["ACTION", "ACTION"]}),
            "notify.alert_levels must be a list of distinct levels from INFO, ATTENTION, ACTION",
        ),
        (
            json!({"alerts_per_hour": 601}),
            "notify.alerts_per_hour must be a whole number from 1 to 600",
        ),
        (
            json!({"alerts_per_hour": 5.0}),
            "notify.alerts_per_hour must be a whole number from 1 to 600",
        ),
        (
            json!({"timeout_s": 0.5}),
            "notify.timeout_s must be a number from 1 to 30",
        ),
        (
            json!({"topic": "a b"}),
            "notify.topic is required for ntfy: 1 to 64 of A-Z a-z 0-9 _ -",
        ),
        (
            json!({"url": null}),
            "notify.url is required for ntfy (the server's base URL)",
        ),
        (json!({"url": 5}), "notify.url must be text"),
        (
            json!({"secret_file": "rel/path"}),
            "notify.secret_file must be an absolute path (or start with ~)",
        ),
        (
            json!({"service": "pushover", "topic": null}),
            "notify.secret_file is required for pushover",
        ),
    ] {
        assert_eq!(
            check(over.clone()),
            Err(format!("E_PROFILE {what}{fix}")),
            "{over}"
        );
    }
    let c = mm_notify::config(&e.profile(json!({"timeout_s": 2.5})))
        .unwrap()
        .unwrap();
    assert_eq!(c.timeout(), 2.5);
    let c = mm_notify::config(&e.profile(
        json!({"service": "pushover", "url": null, "topic": null, "secret_file": "~/s.json"}),
    ))
    .unwrap()
    .unwrap();
    assert_eq!(c.url, "https://api.pushover.net/1/messages.json");
    assert!(c.secret_file.unwrap().ends_with("/s.json"));
}

#[test]
fn grants_list_and_limits() {
    let e = Env::new();
    assert!(mm_notify::list_grants().unwrap().is_empty());
    let g = mm_notify::grant("b-bot", "ring", 60, Some(1_700_000_000.0)).unwrap();
    let keys: Vec<&String> = g.keys().collect();
    assert_eq!(keys, vec!["grant", "key_file", "max_level", "per_hour"]);
    let kf = g["key_file"].as_str().unwrap();
    let key = std::fs::read_to_string(kf).unwrap();
    assert_eq!(key.len(), 65);
    assert!(Path::new(kf).starts_with(e.data(&["notify", "keys"])));
    mm_notify::grant("a-bot", "quiet", 1, None).unwrap();
    let rows = mm_notify::list_grants().unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| r["grant"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["a-bot", "b-bot"]
    );
    assert_eq!(
        rows[1]["created"],
        mm_base::time::now_local(Some(1_700_000_000.0))
    );
    let doc = std::fs::read_to_string(e.data(&["notify", "grants.json"])).unwrap();
    assert!(!doc.contains(key.trim()), "only the sha256 is stored");
    assert_eq!(
        mm_notify::grant("x", "loud", 5, None).unwrap_err().code,
        "E_USAGE"
    );
    assert_eq!(
        mm_notify::grant("x", "normal", 61, None).unwrap_err().code,
        "E_RANGE"
    );
    assert_eq!(
        mm_notify::grant("mm", "normal", 5, None).unwrap_err().code,
        "E_USAGE"
    );
}

#[test]
fn state_validation_values() {
    let ok = json!({"schema_version": 1, "cursor": 0, "suppressed": 0, "last_delivery": null, "queue": [
        {"id": "0123456789ab", "source": "agent", "sender": "ci-bot", "level": "normal", "title": "t", "text": "",
         "tags": ["a"], "first": 1.5, "next": 2, "tries": 9007199254740992i64, "error": "E_NOTIFY_NET"}],
        "hour": [{"id": "0123456789ab", "source": "agent", "sender": "ci-bot", "time": -5}],
        "recent": [{"id": "0123456789ab", "sender": "ci-bot", "digest": "", "time": 1}], "delivering": ["0123456789ab"]});
    assert!(state::valid_state(&ok));
    let st = state::parse_state(&ok).unwrap();
    assert_eq!(st.to_value(), ok, "ints stay ints, floats floats");
    let bad = |path: &[&str], v: Value| {
        let mut d = ok.clone();
        let mut x = &mut d;
        for p in &path[..path.len() - 1] {
            x = if let Ok(i) = p.parse::<usize>() {
                &mut x[i]
            } else {
                &mut x[*p]
            };
        }
        x[path[path.len() - 1]] = v;
        assert!(!state::valid_state(&d), "{path:?}");
    };
    bad(&["queue", "0", "tries"], json!(9007199254740993u64));
    bad(&["queue", "0", "tries"], json!(1.0));
    bad(&["queue", "0", "source"], json!("mm"));
    bad(&["queue", "0", "title"], json!(""));
    bad(&["queue", "0", "error"], json!("E_NOTIFY_REFUSED"));
    bad(&["queue", "0", "first"], json!(1e12));
    bad(&["queue", "0", "tags"], json!(["a", "b", "c", "d", "e"]));
    bad(&["hour", "0", "id"], json!("0123456789AB"));
    bad(&["recent", "0", "digest"], json!("x"));
    bad(&["delivering"], json!(["0123456789ab", "0123456789ab"]));
    bad(&["suppressed"], json!(-1));
}

fn write_state(e: &Env, st: &Value) {
    std::fs::create_dir_all(e.data(&["notify"])).unwrap();
    std::fs::write(
        e.data(&["notify", "state.json"]),
        serde_json::to_string(st).unwrap(),
    )
    .unwrap();
}

fn base_state() -> Value {
    json!({"schema_version": 1, "cursor": 1, "suppressed": 0, "last_delivery": null, "queue": [], "hour": [],
           "recent": [], "delivering": []})
}

fn hex12(i: usize) -> String {
    format!("{i:012x}")
}

#[test]
fn full_state_refuses_send_and_suppresses_alerts() {
    let e = Env::new();
    let p = e.profile(json!({}));
    let key = e.grant("ci-bot", "normal", 60);
    let t = now();
    let mut st = base_state();
    st["recent"] = Value::Array(
        (0..2000)
            .map(|i| json!({"id": hex12(i), "sender": "other", "digest": "", "time": t}))
            .collect(),
    );
    write_state(&e, &st);
    let before = std::fs::read_to_string(e.data(&["notify", "state.json"])).unwrap();
    let err = send(&e, &p, &key, "normal", "t", "").unwrap_err();
    assert_eq!(
        err.to_string(),
        "E_NOTIFY_LIMIT the notify state is full (10000 messages in the last hour or 2000 in the last 600 s, for all senders); fix: wait; the oldest entries leave after one hour"
    );
    assert_eq!(
        std::fs::read_to_string(e.data(&["notify", "state.json"])).unwrap(),
        before,
        "nothing written"
    );
    assert!(e.sent().is_empty(), "no audit line");
    // a full duplicate memory never silences mm alerts
    e.alerts(&[alert(1, "START", "ACTION"), alert(2, "A", "ACTION")]);
    assert_eq!(mm_notify::run(&p, None).unwrap().record["delivered"], 1);
    // full hour events: new mm alerts count as suppressed
    let mut st = base_state();
    st["cursor"] = json!(2);
    st["hour"] = Value::Array(
        (0..10000)
            .map(|i| json!({"id": hex12(i), "source": "agent", "sender": "other", "time": t}))
            .collect(),
    );
    write_state(&e, &st);
    e.alerts(&[alert(3, "B", "ACTION")]);
    let r = mm_notify::run(&p, None).unwrap();
    assert_eq!(
        (
            r.record["delivered"].clone(),
            r.record["suppressed"].clone()
        ),
        (json!(0), json!(1))
    );
    assert_eq!(e.state()["suppressed"], 1);
}

#[test]
fn overflow_drops_the_oldest_not_selected() {
    let e = Env::new();
    let p = e.profile(json!({}));
    let t = now();
    let mut st = base_state();
    st["queue"] = Value::Array(
        (0..100)
            .map(|i| {
                json!({"id": hex12(i), "source": "mm", "sender": "mm", "level": "normal", "title": format!("q{i}"),
                       "text": "", "tags": [], "first": t - 100.0 + (i as f64), "next": t + 500.0, "tries": 1,
                       "error": "E_NOTIFY_NET"})
            })
            .collect(),
    );
    // the oldest first attempt sits in the middle of the list
    st["queue"][50]["first"] = json!(t - 1000.0);
    write_state(&e, &st);
    e.alerts(&[alert(2, "NEW", "ACTION")]);
    e.fake.answer(Answer::Status(500));
    let r = mm_notify::run(&p, None).unwrap();
    assert_eq!(
        (r.record["queued"].clone(), r.record["dropped"].clone()),
        (json!(1), json!(1))
    );
    let sent = e.sent();
    assert_eq!(sent[0]["status"], "dropped");
    assert_eq!(sent[0]["title"], "q50");
    assert_eq!(sent[0]["error"], "E_NOTIFY_QUEUE_FULL");
    let q = e.state()["queue"].as_array().unwrap().clone();
    assert_eq!(q.len(), 100);
    assert!(q.iter().any(|x| x["title"] == "NEW"));
    assert!(e.state()["delivering"].as_array().unwrap().is_empty());
}

#[test]
fn a_failed_item_that_left_the_queue_is_queued_again() {
    let e = Env::new();
    let p = e.profile(json!({}));
    e.alerts(&[alert(1, "START", "ACTION")]);
    mm_notify::run(&p, None).unwrap();
    e.alerts(&[alert(2, "A", "ACTION")]);
    e.fake.answer(Answer::Hold(800, 500));
    let pp = p.clone();
    let runner = std::thread::spawn(move || mm_notify::run(&pp, None));
    let t = Instant::now();
    while e.fake.posts().is_empty() && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    {
        // another writer took the item out of the queue meanwhile
        let _l = Lock::acquire().unwrap();
        let mut st = e.state();
        assert_eq!(
            st["delivering"].as_array().unwrap().len(),
            1,
            "the run's first write holds the id"
        );
        st["queue"] = json!([]);
        write_state(&e, &st);
    }
    let r = runner.join().unwrap().unwrap();
    assert_eq!((r.rc, r.record["queued"].clone()), (1, json!(1)));
    let sent = e.sent();
    let got: Vec<(String, String)> = sent
        .iter()
        .map(|x| {
            (
                x["status"].as_str().unwrap().into(),
                x["error"].as_str().unwrap_or("").into(),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            ("queued".into(), "E_NOTIFY_REQUEUED".into()),
            ("queued".into(), "E_NOTIFY_HTTP".into())
        ]
    );
    assert_eq!(e.state()["queue"].as_array().unwrap().len(), 1);
}

/// R3a B4: a grant whose per_hour is an object with serde_json's private number key is not a grant (Python's
/// `type(g["per_hour"]) is int` is false), so its key is refused and the list is empty.
#[test]
fn a_number_token_object_is_no_per_hour() {
    use sha2::Digest;
    let e = Env::new();
    let p = e.profile(json!({}));
    let key = "ab".repeat(32);
    let digest: String = sha2::Sha256::digest(key.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    std::fs::create_dir_all(e.data(&["notify", "keys"])).unwrap();
    let doc = format!(
        r#"{{"schema_version":1,"grants":{{"ci-bot":{{"key_sha256":"{digest}","max_level":"normal","per_hour":{{"$serde_json::private::Number":"5"}},"created":1}}}}}}"#
    );
    std::fs::write(e.data(&["notify", "grants.json"]), doc).unwrap();
    let kf = e.root.join("agent.key");
    std::fs::write(&kf, &key).unwrap();
    assert!(mm_notify::list_grants().unwrap().is_empty());
    assert_eq!(
        send(&e, &p, kf.to_str().unwrap(), "normal", "t", "")
            .unwrap_err()
            .code,
        "E_NOTIFY_KEY"
    );
    // the same document with an int per_hour is a grant (the control)
    let doc = format!(
        r#"{{"schema_version":1,"grants":{{"ci-bot":{{"key_sha256":"{digest}","max_level":"normal","per_hour":5,"created":1}}}}}}"#
    );
    std::fs::write(e.data(&["notify", "grants.json"]), doc).unwrap();
    assert_eq!(mm_notify::list_grants().unwrap().len(), 1);
    assert_eq!(
        send(&e, &p, kf.to_str().unwrap(), "normal", "t", "").unwrap()["notify"],
        "delivered"
    );
}

/// R3a B3 (plain http): a server that sends the status line, then one header byte every 0.3 s, cannot hold a
/// delivery past its timeout.
#[test]
fn a_trickling_server_cannot_pass_the_deadline() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = l.accept() {
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\n");
            for _ in 0..30 {
                std::thread::sleep(Duration::from_millis(300));
                if s.write_all(b"X").is_err() {
                    break;
                }
            }
        }
    });
    let cfg =
        json!({"service": "ntfy", "url": format!("http://127.0.0.1:{port}"), "topic": "mm-alerts"});
    let msg = mm_notify::Msg {
        title: "t".into(),
        level: "normal".into(),
        sender: "mm".into(),
        ..Default::default()
    };
    let t = Instant::now();
    let r = mm_notify::deliver(cfg.as_object().unwrap(), None, &msg, 1.0).unwrap();
    let took = t.elapsed().as_secs_f64();
    assert!(took < 1.8, "{took}");
    assert_eq!(
        (r.ok, r.error.as_deref(), r.detail.as_str()),
        (false, Some("E_NOTIFY_NET"), "timed out")
    );
}
