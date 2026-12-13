// SPDX-License-Identifier: Apache-2.0
#![allow(clippy::unwrap_used)]

use mm_alerts::{AlertStore, Condition};
use mm_base::MmError;
use mm_base::fs::{LogOpenFlags, append_line, with_log_open_boundary};
use mm_tests_jobs::{TempData, base_settings, run_within};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

#[derive(Debug)]
struct ProbeRefusal;

impl fmt::Display for ProbeRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("R7 log-open probe refused")
    }
}

impl std::error::Error for ProbeRefusal {}

fn record_open<T: Send + 'static>(
    body: impl FnOnce() -> T + Send + 'static,
) -> (T, Vec<(PathBuf, LogOpenFlags)>) {
    run_within(
        move || {
            let (tx, rx) = mpsc::channel();
            let result = with_log_open_boundary(
                move |path, flags| {
                    tx.send((path.to_owned(), flags)).unwrap();
                    io::Error::new(io::ErrorKind::Interrupted, ProbeRefusal)
                },
                body,
            );
            (result, rx.try_iter().collect())
        },
        Duration::from_secs(5),
        None,
    )
}

fn flags_match(flags: LogOpenFlags) -> bool {
    flags.write_only
        && flags.append
        && flags.create
        && flags.no_follow
        && flags.non_block
        && flags.close_on_exec
        && flags.mode == 0o666
}

fn assert_open_record(log: &Path, records: Vec<(PathBuf, LogOpenFlags)>) {
    let [(path, flags)]: [_; 1] = records.try_into().unwrap();
    assert_eq!(path, log);
    assert_eq!(
        std::fs::symlink_metadata(log).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert!(flags_match(flags), "recorded {flags:?}");
    assert!(!flags_match(LogOpenFlags {
        no_follow: false,
        ..flags
    }));
}

#[test]
fn b3_r2b_append_records_flags_and_preserves_refusal() {
    let td = TempData::new("r7-b3-r2b-open");
    let log = td.data.join("fixture.log");
    let target = log.clone();
    let (result, records) = record_open(move || append_line(&target, "fixture", u64::MAX));
    let err = result.unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    assert!(
        err.get_ref()
            .is_some_and(|cause| cause.is::<ProbeRefusal>())
    );
    assert_open_record(&log, records);
}

#[test]
fn b9_r2b_alert_push_records_flags_and_wraps_refusal() {
    let td = TempData::new("r7-b9-r2b-open");
    let log = td.data.join("alerts.jsonl");
    let data = td.data.clone();
    let ((result, pushed), records) = record_open(move || {
        let mut store = AlertStore::new(base_settings(&[]), &data, "m1");
        let result = store.raise_(&Condition::new("example", "EXAMPLE", "ACTION", "fixture"));
        (result, store.pushed)
    });
    assert_eq!(
        result,
        Err(MmError::new(
            "E_IO",
            format!("{}: {ProbeRefusal}", log.display()),
            "check the data folder",
        ))
    );
    assert!(pushed.is_empty());
    assert_open_record(&log, records);
}
