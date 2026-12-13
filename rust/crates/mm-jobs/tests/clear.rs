// SPDX-License-Identifier: Apache-2.0
//! The self-check clear record (tests/test_slot_hysteresis.py, a part): clear_safe writes it first, E_CLEAR when
//! it cannot, and read_clear's answers.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use std::path::Path;
use std::sync::Mutex;

use common::Tmp;
use mm_jobs::JobError;
use mm_jobs::recover::{self, ClearIo, RealClearIo};
use serde_json::{Value, json};

static DATA: Mutex<()> = Mutex::new(());

const NOW: f64 = 1_800_000_000.0;
const CLEAR_WRITE_ERROR: &str = "E_CLEAR the clear record state/self-check-clear.json was not written \
    (PermissionError); safe mode and the unclean starts are kept; fix: make the data folder's state/ writable, then \
    run it again";

fn data(tag: &str) -> Tmp {
    let t = Tmp::new(tag);
    std::fs::create_dir_all(t.path.join("data/state")).unwrap();
    mm_base::paths::set_env("MM_DATA", &t.join("data"));
    t
}

/// `mmcore.write_atomic` refusing the clear record (and `mmrecover.log` failing when `log_fails`).
struct Refuse {
    log_fails: bool,
}

impl ClearIo for Refuse {
    fn write(&self, path: &Path, text: &str) -> Result<(), JobError> {
        if path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("self-check-clear"))
        {
            let e = std::io::Error::from_raw_os_error(13);
            return Err(JobError::os(&e, Some(&path.to_string_lossy())));
        }
        RealClearIo.write(path, text)
    }
    fn log(&self, line: &str, now: Option<f64>) -> Result<(), JobError> {
        if self.log_fails {
            return Err(JobError::os(&std::io::Error::from_raw_os_error(28), None));
        }
        RealClearIo.log(line, now)
    }
}

#[test]
fn clear_safe_writes_the_record_first() {
    let _g = DATA.lock().unwrap();
    let t = data("clear");
    recover::enter_safe("test", NOW, Some("m1")).unwrap();
    let was = recover::clear_safe_at("unit test", NOW + 5.0).unwrap();
    assert!(was.is_some());
    let rec: Value = mm_base::pyjson::loads(
        &std::fs::read_to_string(t.path.join("data/state/self-check-clear.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(rec["cleared_at"].as_f64(), Some(NOW + 5.0));
    assert_eq!(
        (rec["why"].clone(), rec["was_safe"].clone()),
        (json!("unit test"), json!(true))
    );
    assert_eq!(recover::read_clear().unwrap(), (Some(NOW + 5.0), None));
    // also when safe mode was not on
    recover::clear_safe_at("mm on", NOW + 9.0).unwrap();
    assert_eq!(recover::read_clear().unwrap(), (Some(NOW + 9.0), None));
}

#[test]
fn a_failed_record_write_keeps_safe_mode_and_the_starts() {
    let _g = DATA.lock().unwrap();
    let t = data("refuse");
    recover::enter_safe("test", NOW, Some("m1")).unwrap();
    let starts = t.path.join("data/state/starts.json");
    std::fs::write(&starts, "[1799999940.0]").unwrap();
    for log_fails in [false, true] {
        let e = recover::clear_safe_with("unit test", Some(NOW + 5.0), &Refuse { log_fails })
            .unwrap_err();
        assert_eq!(e.class, "MMError");
        assert_eq!(e.msg, CLEAR_WRITE_ERROR);
        assert!(
            mm_base::settings::safe_state().unwrap().is_some(),
            "safe mode stays"
        );
        assert_eq!(std::fs::read_to_string(&starts).unwrap(), "[1799999940.0]");
    }
    let log = std::fs::read_to_string(t.path.join("data/state/recovery.log")).unwrap();
    assert_eq!(
        log.matches("SELF-CHECK clear record not written (PermissionError); safe mode and the unclean starts are kept")
            .count(),
        1,
        "{log}"
    );
}

#[test]
fn read_clear_answers() {
    let _g = DATA.lock().unwrap();
    let t = data("read");
    let f = t.path.join("data/state/self-check-clear.json");
    assert_eq!(recover::read_clear().unwrap(), (None, None));
    let bad = |text: &[u8], why: &str| {
        std::fs::write(&f, text).unwrap();
        assert_eq!(
            recover::read_clear().unwrap(),
            (None, Some(format!("self-check-clear.json: {why}"))),
            "{}",
            String::from_utf8_lossy(text)
        );
    };
    bad(b"{broken", "JSONDecodeError");
    bad(b"\xff", "UnicodeDecodeError");
    bad(b"[]", "no valid cleared_at");
    bad(br#"{"cleared_at": true}"#, "no valid cleared_at");
    bad(br#"{"cleared_at": "1"}"#, "no valid cleared_at");
    bad(
        format!(r#"{{"cleared_at": 1{}}}"#, "0".repeat(400)).as_bytes(),
        "no valid cleared_at",
    );
    bad(
        format!("{}{}", "[".repeat(2000), "]".repeat(2000)).as_bytes(),
        "RecursionError",
    );
    std::fs::write(&f, r#"{"cleared_at": 1800000000}"#).unwrap();
    assert_eq!(recover::read_clear().unwrap(), (Some(NOW), None));
}
