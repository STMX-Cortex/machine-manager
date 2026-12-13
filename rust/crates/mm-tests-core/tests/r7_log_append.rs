// SPDX-License-Identifier: Apache-2.0
#![allow(clippy::unwrap_used)]
#[path = "../../mm-tests-jobs/tests/support/r7_permissions.rs"]
mod permissions;

use mm_alerts::store::LOG_ROTATE_BYTES;
use mm_alerts::{AlertStore, Condition, Record};
use mm_base::fs::append_line;
use mm_tests_jobs::{TempData, base_settings, fifo_unblocker, mkfifo, run_within};
use permissions::{Link, ReadOnly, probe_create, require_denied};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(5);
// The supported Linux and macOS targets have the same raw errno values.
const ENXIO: i32 = 6;
const ENOENT: i32 = 2;

fn append(path: &Path, max_bytes: u64) -> io::Result<()> {
    let path = path.to_owned();
    run_within(move || append_line(&path, "new\n", max_bytes), LIMIT, None)
}

fn probe_append(test: &str, outside: &Path) {
    let len = fs::metadata(outside).unwrap().len();
    let probe = OpenOptions::new()
        .append(true)
        .open(outside)
        .and_then(|mut f| f.write_all(b"!"));
    require_denied(test, probe, || {
        OpenOptions::new().write(true).open(outside)?.set_len(len)
    });
}

fn probe_rename(test: &str, log: &Path, unused: &Path) {
    require_denied(test, fs::rename(log, unused), || fs::rename(unused, log));
}

fn file_id(path: &Path) -> (u64, u64) {
    let metadata = fs::symlink_metadata(path).unwrap();
    (metadata.dev(), metadata.ino())
}

#[test]
#[ignore = "R7 candidate only"]
fn b1_fifo_without_reader() {
    let td = TempData::new("r7-b1");
    let fifo = td.data.join("tool.log");
    mkfifo(&fifo);
    let release = fifo_unblocker(fifo.clone());
    assert!(
        run_within(
            move || append_line(&fifo, "fixture", u64::MAX),
            LIMIT,
            Some(release)
        )
        .is_err()
    );
}

#[test]
#[ignore = "R7 candidate only"]
fn b1_r2_fifo_without_reader_returns_enxio() {
    let td = TempData::new("r7-b1-enxio");
    let fifo = td.data.join("tool.log");
    mkfifo(&fifo);
    let release = fifo_unblocker(fifo.clone());
    let err = run_within(
        move || append_line(&fifo, "fixture", u64::MAX),
        LIMIT,
        Some(release),
    )
    .unwrap_err();
    assert_eq!(err.raw_os_error(), Some(ENXIO));
}

#[test]
#[ignore = "R7 candidate only"]
fn b2_fifo_with_reader_gets_no_bytes() {
    let td = TempData::new("r7-b2");
    let fifo = td.data.join("tool.log");
    mkfifo(&fifo);
    let release = fifo_unblocker(fifo.clone());
    let (result, bytes) = run_within(
        move || {
            // Bootstrap a read-only handle, then leave exactly one reader and no writer.
            let both = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&fifo)
                .unwrap();
            let mut reader = File::open(&fifo).unwrap();
            drop(both);
            let result = append_line(&fifo, "fixture", u64::MAX);
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).unwrap();
            (result, bytes)
        },
        LIMIT,
        Some(release),
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        "tool.log is not a regular file with one link"
    );
    assert!(bytes.is_empty());
}

#[test]
#[ignore = "R7 candidate only"]
fn b3_symlink_to_existing_log() {
    let td = TempData::new("r7-b3");
    let outside = td.root.join("outside.log");
    fs::write(&outside, b"original").unwrap();
    let _protected = ReadOnly::new(&outside);
    let log = td.data.join("tool.log");
    let _link = Link::new(&outside, &log);
    probe_append("b3_symlink_to_existing_log", &outside);
    let err = append(&log, u64::MAX).unwrap_err();
    assert_eq!(fs::read(&outside).unwrap(), b"original");
    assert_eq!(fs::read_link(log).unwrap(), outside);
    assert_eq!(
        err.to_string(),
        "tool.log is not a regular file with one link"
    );
}

#[test]
fn b3_r2_folder_at_log_name_is_refused() {
    let td = TempData::new("r7-b3-folder");
    let log = td.data.join("tool.log");
    fs::create_dir(&log).unwrap();
    let id = file_id(&log);
    let err = append(&log, u64::MAX).unwrap_err();
    assert_eq!(file_id(&log), id);
    assert_eq!(fs::read_dir(log).unwrap().count(), 0);
    assert_eq!(
        err.to_string(),
        "tool.log is not a regular file with one link"
    );
}

#[test]
#[ignore = "R7 candidate only"]
fn b4_dangling_symlink() {
    let td = TempData::new("r7-b4");
    let outside = td.root.join("empty");
    fs::create_dir(&outside).unwrap();
    let _protected = ReadOnly::new(&outside);
    let target = outside.join("absent.log");
    let log = td.data.join("tool.log");
    let _link = Link::new(&target, &log);
    probe_create("b4_dangling_symlink", &target);
    let err = append(&log, u64::MAX).unwrap_err();
    assert_eq!(
        fs::symlink_metadata(&target).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert_eq!(fs::read_link(log).unwrap(), target);
    assert_eq!(
        err.to_string(),
        "tool.log is not a regular file with one link"
    );
}

#[test]
#[ignore = "R7 candidate only"]
fn b5_hard_link_refused() {
    let td = TempData::new("r7-b5");
    let log = td.data.join("tool.log");
    let alias = td.data.join("other-name");
    fs::write(&log, b"original").unwrap();
    fs::hard_link(&log, &alias).unwrap();
    assert_eq!(
        append(&log, u64::MAX).unwrap_err().to_string(),
        "tool.log is not a regular file with one link"
    );
    assert_eq!(fs::read(log).unwrap(), b"original");
    assert_eq!(fs::read(alias).unwrap(), b"original");
}

#[test]
fn b6_regular_log_appends_cleaned_line() {
    let td = TempData::new("r7-b6");
    let log = td.data.join("tool.log");
    fs::write(&log, "prior\n").unwrap();
    let path = log.clone();
    run_within(
        move || append_line(&path, "a|b\nc\n\n", u64::MAX),
        LIMIT,
        None,
    )
    .unwrap();
    assert_eq!(fs::read(log).unwrap(), b"prior\na?b?c\n");
}

#[test]
fn b6_r2_missing_parent_keeps_enoent() {
    let td = TempData::new("r7-b6-missing");
    let log = td.data.join("missing/tool.log");
    let err = append(&log, u64::MAX).unwrap_err();
    assert_eq!(err.raw_os_error(), Some(ENOENT));
    assert_eq!(
        err.to_string(),
        io::Error::from_raw_os_error(ENOENT).to_string()
    );
}

#[test]
fn b7_regular_log_rotates() {
    let td = TempData::new("r7-b7");
    let log = td.data.join("tool.log");
    fs::write(&log, b"prior\n").unwrap();
    append(&log, 1).unwrap();
    assert_eq!(fs::read(td.data.join("tool.log.1")).unwrap(), b"prior\n");
    assert_eq!(fs::read(log).unwrap(), b"new\n");
}

#[test]
#[ignore = "R7 candidate only"]
fn b7_r2_failed_rename_still_appends() {
    let td = TempData::new("r7-b7-denied");
    let log = td.data.join("tool.log");
    let backup = td.data.join("tool.log.1");
    fs::write(&log, b"prior\n").unwrap();
    let id = file_id(&log);
    let _protected = ReadOnly::new(&td.data);
    probe_rename("b7_r2_failed_rename_still_appends", &log, &backup);
    append(&log, 1).unwrap();
    assert_eq!(file_id(&log), id);
    assert_eq!(fs::read(log).unwrap(), b"prior\nnew\n");
    assert_eq!(
        fs::symlink_metadata(backup).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
}

#[test]
#[ignore = "R7 candidate only"]
fn b8_rotation_refuses_linked_backup() {
    let td = TempData::new("r7-b8");
    let outside = td.root.join("outside.log");
    fs::write(&outside, b"unchanged").unwrap();
    let log = td.data.join("tool.log");
    fs::write(&log, b"prior\n").unwrap();
    let backup = td.data.join("tool.log.1");
    let _link = Link::new(&outside, &backup);
    let _protected = ReadOnly::new(&td.data);
    probe_rename(
        "b8_rotation_refuses_linked_backup",
        &log,
        &td.data.join("rename-probe"),
    );
    let err = append(&log, 1).unwrap_err();
    assert_eq!(fs::read(&log).unwrap(), b"prior\n");
    assert_eq!(fs::read_link(backup).unwrap(), outside);
    assert_eq!(fs::read(outside).unwrap(), b"unchanged");
    assert_eq!(
        err.to_string(),
        "tool.log.1 is not a regular file with one link"
    );
}

fn raise(data: PathBuf, fifo: Option<PathBuf>) -> (Result<(), mm_base::MmError>, Vec<Record>) {
    run_within(
        move || {
            let mut store = AlertStore::new(base_settings(&[]), &data, "m1");
            let result = store.raise_(&Condition::new("example", "EXAMPLE", "ACTION", "fixture"));
            (result, store.pushed)
        },
        LIMIT,
        fifo.map(fifo_unblocker),
    )
}

#[test]
#[ignore = "R7 candidate only"]
fn b9_alert_push_refuses_link_and_fifo() {
    let td = TempData::new("r7-b9");
    let log = td.data.join("alerts.jsonl");
    let outside = td.root.join("outside.log");
    fs::write(&outside, b"unchanged").unwrap();
    let _protected = ReadOnly::new(&outside);
    let link_err = {
        let _link = Link::new(&outside, &log);
        assert!(fs::symlink_metadata(&log).unwrap().len() < LOG_ROTATE_BYTES);
        probe_append("b9_alert_push_refuses_link_and_fifo", &outside);
        let (result, pushed) = raise(td.data.clone(), None);
        let err = result.unwrap_err();
        assert_eq!(err.code, "E_IO");
        assert!(pushed.is_empty());
        assert_eq!(fs::read_link(&log).unwrap(), outside);
        assert_eq!(fs::read(&outside).unwrap(), b"unchanged");
        err
    };
    mkfifo(&log);
    let (result, pushed) = raise(td.data.clone(), Some(log.clone()));
    assert!(result.unwrap_err().what.contains("alerts.jsonl"));
    assert!(pushed.is_empty());
    assert_eq!(
        link_err.what,
        format!(
            "{}: alerts.jsonl is not a regular file with one link",
            log.display()
        )
    );
}

#[test]
#[ignore = "R7 candidate only"]
fn b9_r2_fifo_without_reader_keeps_enxio() {
    let td = TempData::new("r7-b9-enxio");
    let log = td.data.join("alerts.jsonl");
    mkfifo(&log);
    let (result, pushed) = raise(td.data.clone(), Some(log.clone()));
    let err = result.unwrap_err();
    assert!(pushed.is_empty());
    assert_eq!(err.code, "E_IO");
    assert_eq!(
        err.what,
        format!("{}: {}", log.display(), io::Error::from_raw_os_error(ENXIO))
    );
}

#[test]
#[ignore = "R7 candidate only"]
fn b9_r2_linked_backup_keeps_alert_push() {
    let td = TempData::new("r7-b9-rotation");
    let outside = td.root.join("outside");
    fs::create_dir(&outside).unwrap();
    let marker = outside.join("marker");
    fs::write(&marker, b"unchanged").unwrap();
    let backup = td.data.join("alerts.jsonl.1");
    let _link = Link::new(&outside, &backup);
    let log = td.data.join("alerts.jsonl");
    let mut prefix = vec![b' '; usize::try_from(LOG_ROTATE_BYTES).unwrap()];
    prefix.extend_from_slice(b"{}\n");
    fs::write(&log, &prefix).unwrap();
    let id = file_id(&log);
    let (result, pushed) = raise(td.data.clone(), None);
    result.unwrap();
    assert_eq!(file_id(&log), id);
    assert_eq!(fs::read_link(backup).unwrap(), outside);
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    assert_eq!(fs::read(marker).unwrap(), b"unchanged");
    let bytes = fs::read(log).unwrap();
    let line = bytes.strip_prefix(prefix.as_slice()).unwrap();
    let record: Record = serde_json::from_slice(line).unwrap();
    assert_eq!(record.get("key"), Some(&serde_json::json!("example")));
    assert_eq!(pushed, vec![record]);
}
