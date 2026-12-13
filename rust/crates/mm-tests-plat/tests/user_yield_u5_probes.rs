// SPDX-License-Identifier: Apache-2.0
//! U5 probe test (contract 6.2 and test 6.4.3): the mm-read loginctl person rule with one active wayland session
//! whose Name is `person1`. `self_user = Some("person1")` (mm runs as that user, `count_own_user = false`) gives no
//! person; `self_user = None` (the U5 path, `count_own_user = true`) gives one person; `ignore_users` still wins
//! when it lists that name.
//!
//! Hermetic: fixed loginctl text through a scripted `Runner`, this test binary as the fixed loginctl candidate (the
//! runner matches on the arguments, so loginctl need not be installed). mm-read is unchanged by U5, so this file uses
//! only the existing API and compiles on main.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::path::Path;
use std::sync::Mutex;

use mm_read::Runner;
use mm_read::user_yield::{
    SessionInfo, is_active_person_bytes, parse_loginctl_show_checked,
    probe_linux_sessions_bytes_with_paths,
};

const DATA_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/user_yield");
const DEFAULT_IGNORE: &str = "greeter,gdm,sddm,lightdm,root";
const NAME: &str = "person1";

fn fixture_str(name: &str) -> String {
    std::fs::read_to_string(Path::new(DATA_DIR).join(name))
        .unwrap_or_else(|e| panic!("missing fixture {name}: {e}"))
}

/// Scripted `mm_read::Runner`: list-sessions and show-session answer fixed text; it never spawns a command.
struct SessionRunner {
    list: String,
    show: String,
    calls: Mutex<Vec<Vec<String>>>,
}

impl SessionRunner {
    fn person1() -> Self {
        Self {
            list: fixture_str("loginctl_list_person1.txt"),
            show: fixture_str("loginctl_show_person1_wayland.txt"),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn show_calls(&self) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.iter().any(|a| a == "show-session"))
            .count()
    }
}

impl Runner for SessionRunner {
    fn run(&self, argv: &[String], _timeout: f64) -> (Option<i32>, String) {
        self.calls.lock().unwrap().push(argv.to_vec());
        if argv.iter().any(|a| a == "list-sessions") {
            (Some(0), self.list.clone())
        } else if argv.iter().any(|a| a == "show-session") {
            (Some(0), self.show.clone())
        } else {
            (Some(1), String::new())
        }
    }
}

fn persons(ignore_users: &str, self_user: Option<&[u8]>) -> Vec<String> {
    let exe = std::env::current_exe().unwrap();
    let exe = exe.to_str().unwrap();
    let r = SessionRunner::person1();
    let got =
        probe_linux_sessions_bytes_with_paths(&r, ignore_users, self_user, 5.0, &[exe]).unwrap();
    assert_eq!(r.show_calls(), 1, "the one session is read");
    got
}

#[test]
fn u5_probe1_own_user_filter_some_skips_none_counts_ignore_users_still_wins() {
    // mm runs as person1 and count_own_user = false: the session is mm's own user, no person
    assert_eq!(
        persons(DEFAULT_IGNORE, Some(NAME.as_bytes())),
        Vec::<String>::new(),
        "self_user = Some(person1) skips person1's session"
    );
    // count_own_user = true: no own-user filter, person1 is a person (the U5 path)
    assert_eq!(
        persons(DEFAULT_IGNORE, None),
        vec![NAME.to_string()],
        "self_user = None counts person1's session"
    );
    // control: mm runs as another user, person1 counts
    assert_eq!(
        persons(DEFAULT_IGNORE, Some(b"person2")),
        vec![NAME.to_string()],
        "self_user = Some(person2) does not skip person1"
    );
    // ignore_users still wins with no own-user filter (listed first, last, alone)
    for ignore in [
        "person1,greeter".to_string(),
        format!("{DEFAULT_IGNORE},person1"),
        "person1".to_string(),
    ] {
        assert_eq!(
            persons(&ignore, None),
            Vec::<String>::new(),
            "ignore_users = {ignore:?} wins over self_user = None"
        );
        assert_eq!(
            persons(&ignore, Some(NAME.as_bytes())),
            Vec::<String>::new(),
            "ignore_users = {ignore:?} and self_user = Some(person1)"
        );
    }
}

#[test]
fn u5_probe2_person_rule_on_the_parsed_session() {
    let info: SessionInfo =
        parse_loginctl_show_checked(&fixture_str("loginctl_show_person1_wayland.txt")).unwrap();
    assert_eq!(info.name, NAME);
    let ignore: Vec<&str> = DEFAULT_IGNORE.split(',').collect();
    assert!(
        !is_active_person_bytes(&info, &ignore, Some(NAME.as_bytes())),
        "own user skipped"
    );
    assert!(
        is_active_person_bytes(&info, &ignore, None),
        "None counts every name"
    );
    assert!(
        !is_active_person_bytes(&info, &["greeter", NAME], None),
        "ignore_users wins over None"
    );
}
