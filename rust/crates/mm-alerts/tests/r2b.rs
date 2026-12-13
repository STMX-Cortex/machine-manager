// SPDX-License-Identifier: Apache-2.0
//! One test for each R2b finding in mm-alerts, with the review's concrete input (expected texts from Python).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use mm_alerts::{AlertStore, Condition, Settings, schema};
use serde_json::{Map, Value, json};

fn settings() -> Settings {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/cases.json");
    let c: Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
    Settings::from_flat(c["settings"].as_object().unwrap().clone()).unwrap()
}

/// A fresh folder of this test's own under the system temporary folder.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let base = std::env::temp_dir();
        for i in 0..1000 {
            let p = base.join(format!("mm-c2-r2b-{tag}-{}-{i}", std::process::id()));
            if std::fs::create_dir(&p).is_ok() {
                return TempDir(p);
            }
        }
        panic!("no temporary folder");
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn store(dir: &Path, t: f64) -> AlertStore {
    AlertStore::new(settings(), dir, "test-mac").with_clock(Box::new(move || t))
}

fn off() -> Condition {
    Condition::new("OFF", "OFF", "ACTION", "the supervisor is off")
}

fn code(e: &mm_alerts::MmError) -> String {
    e.to_string()
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string()
}

const OFF_STATE: &str = r#"{"seq": 12, "active": {"OFF": {"seq": 12, "key": "OFF", "name": "OFF", "level": "ACTION", "text": "the supervisor is off", "time": "2026-11-06T10:00:00+0000", "first": 1700000000.0, "value": null, "band": null}}, "acks": {"OFF": "ACTION"}, "#;

// B3: a state file the port cannot hold is an error, never a fresh store; the file stays as it is.
#[test]
fn b3_invalid_state_is_an_error_not_a_reset() {
    for (tail, want) in [
        (r#""extra": 1e999}"#, "E_JSON_NUMBER"),
        (r#""extra": "\ud800"}"#, "E_JSON_UNICODE"),
    ] {
        let tmp = TempDir::new("b3");
        let mut st = store(&tmp.0, 1_800_000_000.0);
        std::fs::create_dir_all(st.state_file.parent().unwrap()).unwrap();
        let text = format!("{OFF_STATE}{tail}");
        std::fs::write(&st.state_file, &text).unwrap();
        st.begin();
        let e = st.finish(None, &[]).unwrap_err();
        assert!(code(&e).starts_with(want), "{e}");
        st.begin();
        assert!(st.raise_(&off()).is_err());
        assert!(st.ack("OFF").is_err());
        assert!(st.clear("OFF").is_err());
        assert_eq!(std::fs::read_to_string(&st.state_file).unwrap(), text);
        assert!(!st.log_file.exists());
    }
}

/// A host with one process list and no reading commands.
struct Host(Vec<mm_alerts::Proc>);

impl mm_alerts::EvidenceHost for Host {
    fn read_ps(&self) -> Option<Vec<mm_alerts::Proc>> {
        Some(self.0.clone())
    }
    fn evidence_argvs(&self) -> Vec<Vec<String>> {
        Vec::new()
    }
    fn run(&self, _argv: &[String], _timeout_s: f64) -> (Option<i64>, String) {
        (None, String::new())
    }
    fn platform(&self) -> String {
        "darwin".into()
    }
}

/// A queue with one busy call (pid 1) and empty logs.
struct Queue(PathBuf);

impl mm_alerts::EvidenceQueue for Queue {
    fn sample_log(&self) -> PathBuf {
        self.0.join("queue/load.log")
    }
    fn history_log(&self) -> PathBuf {
        self.0.join("queue/history.log")
    }
    fn read(&self, _now: f64) -> Result<Value, String> {
        Ok(json!({"slots": 2, "busy": [{"slot": "1", "pid": 1}]}))
    }
}

fn rec() -> Map<String, Value> {
    json!({"seq": 3, "key": "OFF", "name": "OFF", "level": "ACTION", "text": "t"})
        .as_object()
        .unwrap()
        .clone()
}

fn make(
    data: &Path,
    now: f64,
    host: &Host,
    queue: Option<&Queue>,
    usage: Option<&Path>,
) -> Result<PathBuf, mm_alerts::MmError> {
    let r = rec();
    let b = mm_alerts::Bundle {
        rec: &r,
        now,
        data_dir: data,
        machine_id: "test-mac",
        queue: queue.map(|q| q as &dyn mm_alerts::EvidenceQueue),
        host,
        slot: None,
        sizes: None,
        usage_file: usage,
    };
    mm_alerts::bundle(&b, &settings())
}

// B4: the usage read is bounded: /dev/zero gives usage.json `{}` (Python: 200000 NUL characters, not JSON).
#[test]
fn b4_usage_read_is_bounded() {
    let tmp = TempDir::new("b4");
    let host = Host(Vec::new());
    let d = make(
        &tmp.0,
        1_800_000_000.0,
        &host,
        None,
        Some(Path::new("/dev/zero")),
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(d.join("usage.json")).unwrap(),
        "{}\n"
    );
}

// B5: a sequence beyond i64 goes on exactly (Python int), and read_pushed_after finds the record.
#[test]
fn b5_sequence_increments_exactly() {
    let tmp = TempDir::new("b5");
    let mut st = store(&tmp.0, 1_800_000_000.0);
    std::fs::create_dir_all(st.state_file.parent().unwrap()).unwrap();
    std::fs::write(
        &st.state_file,
        r#"{"seq": 9223372036854775807, "active": {}, "acks": {}}"#,
    )
    .unwrap();
    st.begin();
    st.raise_(&off()).unwrap();
    st.finish(None, &[]).unwrap();
    let seqs = |v: &[mm_alerts::Record]| {
        v.iter()
            .map(|r| r.get("seq").unwrap().to_string())
            .collect::<Vec<_>>()
    };
    let cursor: Value = serde_json::from_str("9223372036854775807").unwrap();
    let got = mm_alerts::read_pushed_after(&cursor, &st.log_file, 1 << 20);
    assert_eq!(seqs(&got), ["9223372036854775808"]);
    st.begin();
    st.raise_(&Condition::new("HOT", "HOT", "ATTENTION", "hot"))
        .unwrap();
    st.finish(None, &[]).unwrap();
    let got = mm_alerts::read_pushed_after(&cursor, &st.log_file, 1 << 20);
    assert_eq!(seqs(&got), ["9223372036854775808", "9223372036854775809"]);
}

fn validate(v: &str, s: &str) -> Vec<String> {
    let v: Value = serde_json::from_str(v).unwrap();
    let s: Value = serde_json::from_str(s).unwrap();
    schema::validate(&v, &s).unwrap()
}

// B7: bounds and const compare numbers exactly, by kind (Python int vs float).
#[test]
fn b7_schema_numbers_are_exact() {
    assert_eq!(
        validate(
            "9223372036854775808",
            r#"{"type": "integer", "maximum": 9223372036854775807}"#
        ),
        ["$: 9223372036854775808 > 9223372036854775807"]
    );
    assert_eq!(
        validate("9007199254740993", r#"{"const": 9007199254740992.0}"#),
        ["$: 9007199254740993 is not 9007199254740992.0"]
    );
    assert!(validate("9007199254740992", r#"{"const": 9007199254740992.0}"#).is_empty());
}

// B11: Python's \s, \S, \d, \w inside and outside a class (U+001C is white space in Python).
#[test]
fn b11_schema_regex_classes_are_pythons() {
    assert_eq!(
        validate(
            r#""a\u001c/b""#,
            r#"{"type": "string", "pattern": "^[^/\\s]+/[^/\\s]+$"}"#
        ),
        [r"$: 'a\x1c/b' does not match ^[^/\s]+/[^/\s]+$"]
    );
    assert_eq!(
        validate(r#""a\u001c""#, r#"{"type": "string", "pattern": "^\\S+$"}"#),
        [r"$: 'a\x1c' does not match ^\S+$"]
    );
    assert!(validate(r#""x\u0663""#, r#"{"type": "string", "pattern": "^x\\d$"}"#).is_empty());
    assert!(
        validate(
            r#""\u00e9_1""#,
            r#"{"type": "string", "pattern": "^[\\w]+$"}"#
        )
        .is_empty()
    );
}

// B10: a time the port cannot write is an error: no bundle folder, no alert record.
#[test]
fn b10_unwritable_times_are_errors() {
    let tmp = TempDir::new("b10");
    let host = Host(Vec::new());
    let e = make(&tmp.0, 1e12, &host, None, None).unwrap_err();
    assert_eq!(code(&e), "E_TIME", "{e}");
    assert!(!tmp.0.join("evidence").exists());

    let mut st = store(&tmp.0, 1e12);
    st.begin();
    let e = st.raise_(&off()).unwrap_err();
    assert_eq!(code(&e), "E_TIME", "{e}");
    assert!(!st.log_file.exists());
}

// B12: Python's repr, int() and float() of text (mm_base::py).
#[test]
fn b12_python_text_conversions() {
    assert_eq!(
        validate(r#""\u0378""#, r#"{"enum": ["x"]}"#),
        [r"$: '\u0378' not in ['x']"]
    );

    let snap = json!({"refused_recent": [{"mode": "P", "pid": 42, "end": "1_700", "cmd": "x"}]});
    let conds = mm_alerts::evaluate_default(
        snap.as_object().unwrap(),
        &settings(),
        1_800_000_000.0,
        &BTreeSet::new(),
    )
    .unwrap();
    assert!(
        conds.iter().any(|c| c.key == "REFUSED:42:1700"),
        "{:?}",
        conds.iter().map(|c| &c.key).collect::<Vec<_>>()
    );

    let tmp = TempDir::new("b12");
    std::fs::create_dir_all(tmp.0.join("state")).unwrap();
    std::fs::write(
        tmp.0.join("state/kernel.jsonl"),
        "{\"seen\": \"1_700_000_000\", \"what\": \"jetsam\"}\n",
    )
    .unwrap();
    let host = Host(Vec::new());
    let d = make(&tmp.0, 1_700_000_001.0, &host, None, None).unwrap();
    assert_eq!(
        std::fs::read_to_string(d.join("kernel.jsonl")).unwrap(),
        "{\"seen\": \"1_700_000_000\", \"what\": \"jetsam\"}\n"
    );
}

// S1 (an accepted exception): a ps loop under a busy call's pid fails the bundle; Python never ends there.
#[test]
fn s1_process_loop_is_refused() {
    let tmp = TempDir::new("s1");
    let host = Host(vec![mm_alerts::Proc {
        pid: 1,
        ppid: 1,
        rss_mb: 1.0,
        cpu: 0.0,
        comm: "init".into(),
    }]);
    let queue = Queue(tmp.0.clone());
    let e = make(&tmp.0, 1_800_000_000.0, &host, Some(&queue), None).unwrap_err();
    assert_eq!(code(&e), "E_EVIDENCE", "{e}");
    assert!(e.to_string().contains("loop at pid 1"), "{e}");
}
