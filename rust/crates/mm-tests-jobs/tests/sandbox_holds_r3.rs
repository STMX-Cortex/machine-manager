// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_sandbox_holds_r3.py (C-17, C-19 (2)): the direct-call half only. The alerts come from the
//! real code paths: a queue folder that read_queue reads (a held wide ticket whose file name holds every odd
//! character, and an unreadable ticket named the same way) and the rules. What `mm explain` then prints is a CLI test
//! (the `mm` binary): NOT-PORTED.md. Code: mm-adapters (queue), mm-alerts (rules).
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::api::{adapters, alerts};
use mm_tests_jobs::*;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;

/// C0 (LF, CR, ESC, BEL), DEL, C1 (NEL, CSI), LINE SEPARATOR and PARAGRAPH SEPARATOR.
const ODD: [&str; 9] = [
    "\n", "\r", "\u{1b}", "\u{7}", "\u{7f}", "\u{85}", "\u{9b}", "\u{2028}", "\u{2029}",
];
/// Short enough that a file name holds one after each ODD character.
const FORGED_NAME_LINE: &str = "ACTION MEM_RED | sh";

// from tests/test_sandbox_holds_r3.py: ExplainShowsNoControls.test_head_block_and_unreadable_file_alerts_from_a_real_queue_read
// (the queue read and the rules; the `mm explain` checks are a CLI test)
#[test]
fn head_block_and_unreadable_file_alerts_from_a_real_queue_read() {
    if rustix::process::geteuid().is_root() {
        return; // skipTest: root reads a file of mode 000
    }
    let td = TempData::new("r3_odd_queue_names");
    let q = td.root.join("q");
    fs::create_dir_all(q.join("queue")).unwrap();
    fs::write(q.join("slots"), "4\n").unwrap();
    let born = ((now() - 7200.0) * 1e9) as i64;
    let forged: String = ODD
        .iter()
        .map(|o| format!("{o}{FORGED_NAME_LINE}"))
        .collect();
    let name = format!("{born}-1{forged}");
    let name_max = rustix::fs::statvfs(q.join("queue")).unwrap().f_namemax;
    assert!(
        name.len() as u64 <= name_max,
        "the fixture's ticket name fits the file system"
    );
    let p = q.join("queue").join(&name);
    let f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .read(true)
        .open(&p)
        .unwrap();
    use std::io::Write;
    (&f).write_all(b"W 4242 wide call\n").unwrap();
    rustix::fs::flock(&f, rustix::fs::FlockOperation::LockExclusive).unwrap(); // another open file description
    let bad = q.join("queue").join(format!("{}-2{forged}", born + 1));
    fs::write(&bad, "").unwrap();
    fs::set_permissions(&bad, fs::Permissions::from_mode(0o000)).unwrap();

    let read = adapters::read_queue(&q);
    let names: Vec<&Value> = read["tickets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["name"])
        .collect();
    assert_eq!(
        names,
        [&json!(name)],
        "the held ticket reads as the head: {read}"
    );
    assert_eq!(
        read["unreadable"],
        json!([s(&bad)]),
        "the mode-000 ticket reads as unreadable: {read}"
    );
    let conds = alerts::evaluate(
        &json!({"queue": read, "queue_unreadable": read["unreadable"]}),
        &td.s(),
        now(),
    );
    let by = |n: &str| {
        conds
            .iter()
            .find(|c| c["name"] == n)
            .cloned()
            .unwrap_or_else(|| panic!("{n} in {conds:?}"))
    };
    let (head, _unreadable) = (by("HEAD_BLOCK"), by("QUEUE_FILE_UNREADABLE"));
    // the fixtures carry what the test is about: the ticket's name (HEAD_BLOCK's key, C-16) and the unreadable file's
    // path hold every ODD character; the rule may clean its text and command at once (C-20)
    for odd in ODD {
        assert!(
            head["key"].as_str().unwrap().contains(odd),
            "HEAD_BLOCK's key holds {odd:?}"
        );
        assert!(
            read["unreadable"][0].as_str().unwrap().contains(odd),
            "the unreadable path holds {odd:?}"
        );
    }
    fs::set_permissions(&bad, fs::Permissions::from_mode(0o600)).unwrap();
    drop(f);
}
