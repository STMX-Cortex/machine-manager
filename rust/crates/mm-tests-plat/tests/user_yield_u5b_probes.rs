// SPDX-License-Identifier: Apache-2.0
//! U5b probe tests (contract 7.2, tests 7.5.2 and 7.5.3): the loginctl `Remote` key (`SessionInfo.remote`), the
//! `-p Remote` argument after `-p LockedHint`, and `probe_linux_persons[_with_paths]` returning `LinuxPersons`
//! (`persons` as today, `remote_persons` the sorted, deduped subset whose session is remote). The existing
//! `probe_linux_sessions_bytes_with_paths` still returns the same persons.
//!
//! Hermetic: fixed loginctl text through a scripted `Runner` (answers per session id), this test binary as the fixed
//! loginctl candidate. Uses the exact U5b names of contract 7.2 (they do not exist on main, so this file compiles
//! only with the U5b code).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use mm_read::Runner;
use mm_read::{
    LinuxPersons, parse_loginctl_show_checked, probe_linux_persons, probe_linux_persons_with_paths,
    probe_linux_sessions_bytes_with_paths,
};

const DATA_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/user_yield");
const DEFAULT_IGNORE: &str = "greeter,gdm,sddm,lightdm,root";

fn fixture_str(name: &str) -> String {
    std::fs::read_to_string(Path::new(DATA_DIR).join(name))
        .unwrap_or_else(|e| panic!("missing fixture {name}: {e}"))
}

/// A show-session text with the four required keys plus `extra` lines.
fn show(session_type: &str, state: &str, name: &str, extra: &[&str]) -> String {
    let mut t = format!("Type={session_type}\nState={state}\nClass=user\nName={name}\n");
    for l in extra {
        t.push_str(l);
        t.push('\n');
    }
    t
}

/// Scripted `mm_read::Runner`: list-sessions gives the ids of `shows` (in order), show-session `<id>` gives that
/// session's text. It never spawns a command and keeps every argv.
struct IdRunner {
    ids: Vec<String>,
    shows: HashMap<String, String>,
    list_rc: i32,
    calls: Mutex<Vec<Vec<String>>>,
}

impl IdRunner {
    fn new(sessions: &[(&str, String)]) -> Self {
        Self {
            ids: sessions.iter().map(|(id, _)| (*id).to_string()).collect(),
            shows: sessions
                .iter()
                .map(|(id, t)| ((*id).to_string(), t.clone()))
                .collect(),
            list_rc: 0,
            calls: Mutex::new(Vec::new()),
        }
    }

    fn show_argvs(&self) -> Vec<Vec<String>> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.iter().any(|a| a == "show-session"))
            .cloned()
            .collect()
    }
}

impl Runner for IdRunner {
    fn run(&self, argv: &[String], _timeout: f64) -> (Option<i32>, String) {
        self.calls.lock().unwrap().push(argv.to_vec());
        if argv.iter().any(|a| a == "list-sessions") {
            let text: String = self
                .ids
                .iter()
                .map(|id| format!("{id} 1000 someone seat0 tty{id}\n"))
                .collect();
            return (Some(self.list_rc), text);
        }
        if let Some(i) = argv.iter().position(|a| a == "show-session") {
            let id = argv.get(i + 1).cloned().unwrap_or_default();
            return match self.shows.get(&id) {
                Some(t) => (Some(0), t.clone()),
                None => (Some(1), String::new()),
            };
        }
        (Some(1), String::new())
    }
}

fn exe() -> String {
    std::env::current_exe()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string()
}

fn persons_of(r: &IdRunner, ignore: &str, self_user: Option<&[u8]>) -> LinuxPersons {
    let exe = exe();
    probe_linux_persons_with_paths(r, ignore, self_user, 5.0, &[exe.as_str()]).unwrap()
}

fn lp(persons: &[&str], remote: &[&str]) -> LinuxPersons {
    LinuxPersons {
        persons: persons.iter().map(|s| (*s).to_string()).collect(),
        remote_persons: remote.iter().map(|s| (*s).to_string()).collect(),
    }
}

// ------------------------------------------------------------------------------------------------ 7.5.2 parser

#[test]
fn u5b_probe1_parser_remote_yes_any_case_is_remote_everything_else_is_local_and_never_an_error() {
    for (line, want) in [
        (Some("Remote=yes"), true),
        (Some("Remote=YES"), true),
        (Some("Remote=Yes"), true),
        (Some("Remote=yes\r"), true),
        (Some("Remote=no"), false),
        (Some("Remote=NO"), false),
        (Some("Remote="), false),
        (Some("Remote=1"), false),
        (Some("Remote=true"), false),
        (None, false),
    ] {
        let extra: Vec<&str> = line.into_iter().collect();
        let text = show("wayland", "active", "person1", &extra);
        let info = parse_loginctl_show_checked(&text)
            .unwrap_or_else(|e| panic!("{line:?}: Remote is optional and never an error: {e}"));
        assert_eq!(info.remote, want, "{line:?}");
        assert_eq!(info.name, "person1", "{line:?}: the other keys still parse");
    }

    // LockedHint and Remote together: each read on its own
    let info = parse_loginctl_show_checked(&show(
        "x11",
        "active",
        "person1",
        &["LockedHint=yes", "Remote=yes"],
    ))
    .unwrap();
    assert!(info.locked && info.remote, "{info:?}");
    let info =
        parse_loginctl_show_checked(&fixture_str("loginctl_show_person2_remote_no.txt")).unwrap();
    assert!(!info.locked && !info.remote, "{info:?}");
    let info =
        parse_loginctl_show_checked(&fixture_str("loginctl_show_person1_remote_yes.txt")).unwrap();
    assert!(!info.locked && info.remote, "{info:?}");

    // the four required keys stay required (Remote does not replace any of them)
    let err = parse_loginctl_show_checked("Type=wayland\nState=active\nClass=user\nRemote=yes\n");
    assert!(err.is_err(), "Name is still required: {err:?}");
}

// ------------------------------------------------------------------------------------------------ 7.5.3 probe

#[test]
fn u5b_probe2_argv_has_remote_after_lockedhint_and_persons_split_remote() {
    let r = IdRunner::new(&[
        ("1", fixture_str("loginctl_show_person1_remote_yes.txt")),
        ("2", fixture_str("loginctl_show_person2_remote_no.txt")),
    ]);
    assert_eq!(
        persons_of(&r, DEFAULT_IGNORE, Some(b"person9")),
        lp(&["person1", "person2"], &["person1"]),
        "persons = every person, remote_persons = the Remote=yes subset"
    );
    let argvs = r.show_argvs();
    assert_eq!(argvs.len(), 2, "one show-session per id: {argvs:?}");
    for argv in &argvs {
        let at = argv
            .windows(2)
            .position(|w| w[0] == "-p" && w[1] == "LockedHint")
            .unwrap_or_else(|| panic!("-p LockedHint kept: {argv:?}"));
        assert_eq!(
            argv.get(at + 2..at + 4),
            Some(&["-p".to_string(), "Remote".to_string()][..]),
            "`-p Remote` right after `-p LockedHint`: {argv:?}"
        );
        for key in ["Type", "State", "Class", "Name"] {
            assert!(
                argv.windows(2).any(|w| w[0] == "-p" && w[1] == key),
                "-p {key} kept: {argv:?}"
            );
        }
    }

    // the existing entry point: the same persons, and the same argv (Remote asked for always)
    let r2 = IdRunner::new(&[
        ("1", fixture_str("loginctl_show_person1_remote_yes.txt")),
        ("2", fixture_str("loginctl_show_person2_remote_no.txt")),
    ]);
    let exe = exe();
    let old = probe_linux_sessions_bytes_with_paths(
        &r2,
        DEFAULT_IGNORE,
        Some(b"person9"),
        5.0,
        &[exe.as_str()],
    )
    .unwrap();
    assert_eq!(old, vec!["person1".to_string(), "person2".to_string()]);
    assert_eq!(
        r2.show_argvs(),
        argvs,
        "both entry points send the same show-session argv"
    );
}

#[test]
fn u5b_probe3_remote_persons_follow_the_person_rules_sorted_and_deduped() {
    let remote = |name: &str| show("wayland", "active", name, &["Remote=yes"]);

    // own user (self_user) and ignore_users: a remote session of that name is neither a person nor remote
    let sessions = [
        ("1", remote("person1")),
        ("2", fixture_str("loginctl_show_person2_remote_no.txt")),
    ];
    assert_eq!(
        persons_of(&IdRunner::new(&sessions), DEFAULT_IGNORE, Some(b"person1")),
        lp(&["person2"], &[]),
        "own user's remote session is skipped"
    );
    assert_eq!(
        persons_of(&IdRunner::new(&sessions), "person1,greeter", None),
        lp(&["person2"], &[]),
        "an ignored user's remote session is skipped"
    );
    assert_eq!(
        persons_of(&IdRunner::new(&sessions), DEFAULT_IGNORE, None),
        lp(&["person1", "person2"], &["person1"]),
        "self_user None (count_own_user) counts it, remote too"
    );

    // locked, not active, or a greeter class: a remote session that is not a person is not remote either
    let sessions = [
        (
            "1",
            show(
                "wayland",
                "active",
                "person1",
                &["LockedHint=yes", "Remote=yes"],
            ),
        ),
        ("2", show("x11", "online", "person2", &["Remote=yes"])),
        ("3", show("tty", "active", "person3", &["Remote=yes"])),
    ];
    assert_eq!(
        persons_of(&IdRunner::new(&sessions), DEFAULT_IGNORE, None),
        lp(&[], &[]),
        "remote_persons is a subset of persons"
    );

    // sorted and deduped, like persons; a local and a remote session of one user: a person, and remote
    let sessions = [
        ("1", remote("person3")),
        ("2", remote("person1")),
        ("3", remote("person1")),
        ("4", show("x11", "active", "person2", &[])),
        ("5", show("x11", "active", "person3", &["Remote=no"])),
    ];
    assert_eq!(
        persons_of(&IdRunner::new(&sessions), DEFAULT_IGNORE, None),
        lp(&["person1", "person2", "person3"], &["person1", "person3"])
    );
}

#[test]
fn u5b_probe4_failures_stay_errors_and_the_default_entry_point_exists() {
    let exe = exe();
    let mut r = IdRunner::new(&[("1", fixture_str("loginctl_show_person1_remote_yes.txt"))]);
    r.list_rc = 1;
    assert!(
        probe_linux_persons_with_paths(&r, DEFAULT_IGNORE, None, 5.0, &[exe.as_str()]).is_err(),
        "list-sessions exit 1 = probe failure (UNKNOWN)"
    );
    // show-session failure
    let r = IdRunner::new(&[("1", fixture_str("loginctl_show_person1_remote_yes.txt"))]);
    let bad = IdRunner {
        shows: HashMap::new(),
        ..r
    };
    assert!(
        probe_linux_persons_with_paths(&bad, DEFAULT_IGNORE, None, 5.0, &[exe.as_str()]).is_err(),
        "show-session exit 1 = probe failure"
    );
    // no fixed loginctl candidate
    let r = IdRunner::new(&[("1", fixture_str("loginctl_show_person1_remote_yes.txt"))]);
    assert!(
        probe_linux_persons_with_paths(&r, DEFAULT_IGNORE, None, 5.0, &["/nonexistent/loginctl"])
            .is_err()
    );
    assert!(
        r.calls.lock().unwrap().is_empty(),
        "nothing runs without a candidate"
    );

    // the default-path entry point with the contract signature (a pin only: its result depends on the host)
    type ProbeLinuxPersonsFn =
        fn(&dyn Runner, &str, Option<&[u8]>, f64) -> Result<LinuxPersons, String>;
    let f: ProbeLinuxPersonsFn = probe_linux_persons;
    let _ = f;
    // LinuxPersons derives Default, Clone, PartialEq, Eq, Debug
    fn needs_eq<T: Eq + std::fmt::Debug>(_: &T) {}
    let d = LinuxPersons::default();
    needs_eq(&d);
    assert_eq!(d.clone(), lp(&[], &[]));
}
