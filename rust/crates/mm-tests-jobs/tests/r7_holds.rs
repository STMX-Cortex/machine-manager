// SPDX-License-Identifier: Apache-2.0
#[path = "support/r7_raw_line.rs"]
mod raw_line;

use mm_tests_jobs::holds::lines_for;
use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};

#[test]
fn d1_quoted_raw_path_maps_back() {
    let raw = b"fixture/na me\xff";
    let path = Path::new(OsStr::from_bytes(raw));
    let run = raw_line::one_line(path);
    let line = &run.lines[0];
    assert!(line.split_once(" path=").unwrap().1.starts_with('"'));
    let record = mm_base::fs::parse_delete_line(line).unwrap().unwrap();
    assert_eq!(record.path_bytes.as_slice(), raw);
    assert_eq!(lines_for(&run, path), [("KEEP".into(), "fixture".into())]);
}

#[test]
fn d1_bare_control_keeps_escape_text() {
    let path = Path::new(OsStr::from_bytes(b"fixture/name\xff"));
    let run = raw_line::one_line(path);
    let line = &run.lines[0];
    assert!(!line.split_once(" path=").unwrap().1.starts_with('"'));
    let record = mm_base::fs::parse_delete_line(line).unwrap().unwrap();
    assert_eq!(record.path_bytes.as_slice(), b"fixture/name\\udcff");
    assert!(lines_for(&run, path).is_empty());
}
