// SPDX-License-Identifier: Apache-2.0
//! U5 `count_own_user` probe API (contract 6.2, test 6.4.2): `probe_self_user(true)` is `None` (no own-user filter,
//! no username lookup), `probe_self_user(false)` is `mm_sys::current_username_bytes()`; `run_real_probe` takes the
//! new `count_own_user` argument; and the two together drive the mm-read person rule for a session of the user this
//! test runs as.
//!
//! Uses the exact U5 names of contract 6.2 (they do not exist on main, so this file compiles only with the U5 code).
//! Hermetic: `run_real_probe` is never called (it would spawn loginctl/ioreg); the session text is fixed and the
//! runner never spawns. No user name is written here: the name comes from `mm_sys::current_username_bytes()`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::sync::Mutex;

use mm_read::Runner;
use mm_super::user_yield::{ProbeFacts, probe_self_user, run_real_probe};

#[test]
fn u5_p1_probe_self_user_true_is_none_false_is_the_current_username() {
    assert_eq!(
        probe_self_user(true),
        None,
        "count_own_user = true: no own-user filter"
    );
    let want = mm_sys::current_username_bytes();
    assert_eq!(
        probe_self_user(false),
        want,
        "count_own_user = false: mm's own username bytes, as before U5"
    );
    // stable across calls
    assert_eq!(probe_self_user(true), None);
    assert_eq!(probe_self_user(false), mm_sys::current_username_bytes());
}

#[test]
fn u5_p2_run_real_probe_takes_count_own_user() {
    // a signature pin only: calling it would run real probes
    let f: fn(&str, f64, &str, bool) -> ProbeFacts = run_real_probe;
    let _ = f;
}

/// Fixed loginctl text: one active wayland session of `name`.
struct OneSession {
    show: String,
    calls: Mutex<usize>,
}

impl Runner for OneSession {
    fn run(&self, argv: &[String], _timeout: f64) -> (Option<i32>, String) {
        *self.calls.lock().unwrap() += 1;
        if argv.iter().any(|a| a == "list-sessions") {
            (Some(0), "1 1000 x seat0 tty1\n".to_string())
        } else if argv.iter().any(|a| a == "show-session") {
            (Some(0), self.show.clone())
        } else {
            (Some(1), String::new())
        }
    }
}

#[test]
fn u5_p3_own_user_session_is_skipped_without_the_key_and_counted_with_it() {
    let Some(me) = mm_sys::current_username_bytes() else {
        eprintln!("no current username on this host: the end-to-end case has nothing to compare");
        return;
    };
    let Ok(me) = String::from_utf8(me) else {
        eprintln!("the current username is not UTF-8: a loginctl Name can never match it");
        return;
    };
    let exe = std::env::current_exe().unwrap();
    let exe = exe.to_str().unwrap();
    let persons = |count_own_user: bool| {
        let r = OneSession {
            show: format!("Type=wayland\nState=active\nClass=user\nName={me}\n"),
            calls: Mutex::new(0),
        };
        let self_user = probe_self_user(count_own_user);
        let got = mm_read::probe_linux_sessions_bytes_with_paths(
            &r,
            "greeter,gdm,sddm,lightdm",
            self_user.as_deref(),
            5.0,
            &[exe],
        )
        .unwrap();
        assert!(
            *r.calls.lock().unwrap() >= 2,
            "list-sessions and show-session ran"
        );
        got
    };
    assert_eq!(
        persons(false),
        Vec::<String>::new(),
        "count_own_user = false: the session of the user mm runs as is not a person"
    );
    assert_eq!(
        persons(true),
        vec![me.clone()],
        "count_own_user = true: the same session is a person"
    );
}
