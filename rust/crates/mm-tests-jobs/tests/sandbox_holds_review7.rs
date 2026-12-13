// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_sandbox_holds_review7.py: URL passwords with no user name (R7C-1), a raw `@` in the user info
//! (R7C-2, accepted limit AL-10), a URL with a port and a later `@` (R7C-3, accepted limit AL-11), and the URL rule
//! staying linear on cut lines (R7C-4). mask: mm-base; the bundle: mm-alerts with the mm-adapters queue (C9).
//! The Python expected failures (accepted limits) are `should_panic(expected = "LEAK")` / `"CHANGED"` here.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::holds::{bundle_history, leaked};
use mm_tests_jobs::*;
use std::time::Instant;

/// `assert_hidden(commands, password)`: neither mask() nor the bundle's history.log shows an 8-character piece.
fn assert_hidden(td: &TempData, commands: &[String], password: &str) {
    for c in commands {
        let out = mm_base::text::mask(c);
        let l = leaked(password, &out);
        assert!(l.is_empty(), "LEAK: mask shows {l:?}: {out}");
    }
    let shown = bundle_history(td, commands);
    assert!(
        shown.contains("words"),
        "the bundle copies the agent's rows (the fixture reaches mask())"
    );
    let l = leaked(password, &shown);
    assert!(
        l.is_empty(),
        "LEAK: the bundle's history.log shows a URL password: {l:?}"
    );
}

/// `assert_hidden` without the bundle: the mask half alone (it runs now; mm-base).
fn assert_mask_hidden(commands: &[String], password: &str) {
    for c in commands {
        let out = mm_base::text::mask(c);
        let l = leaked(password, &out);
        assert!(l.is_empty(), "LEAK: mask shows {l:?}: {out}");
    }
}

fn no_user_commands(pw: &str) -> Vec<String> {
    [
        "redis-cli -u redis://:{}@example.com:6379/0 ping",
        "celery -A app worker --broker=redis://:{}@example.com:6379/0",
        "export REDIS_URL=rediss://:{}@example.com:6380",
    ]
    .iter()
    .map(|c| c.replace("{}", pw))
    .collect()
}

// from tests/test_sandbox_holds_review7.py: UrlPasswordWithNoUserIsMasked.test_no_user_name
#[test]
fn no_user_name() {
    let td = TempData::new("no_user_name");
    let pw = "hunter2Qx7LmP4zR9kT";
    assert_hidden(&td, &no_user_commands(pw), pw);
}

// from tests/test_sandbox_holds_review7.py: UrlPasswordWithNoUserIsMasked.test_no_user_name (its mask half)
#[test]
fn no_user_name_mask() {
    let pw = "hunter2Qx7LmP4zR9kT";
    assert_mask_hidden(&no_user_commands(pw), pw);
}

// from tests/test_sandbox_holds_review7.py: UrlUserinfoWithRawAtIsMasked.test_raw_at_in_the_password (AL-10)
#[test]
#[should_panic(expected = "LEAK")]
fn raw_at_in_the_password() {
    let pw = "Qx7@LmP4zR9kTw2Bn";
    let cmds = vec![
        format!("redis-cli -u redis://default:{pw}@example.com:6379/0 ping"),
        format!("python3 -m worker --broker amqp://app:{pw}@example.com:5672/vh"),
    ];
    // the mask half fails first in the Python as well (assert_hidden checks mask() before the bundle)
    assert_mask_hidden(&cmds, pw);
}

// from tests/test_sandbox_holds_review7.py: UrlUserinfoWithRawAtIsMasked.test_email_as_the_user_name (AL-10)
#[test]
#[should_panic(expected = "LEAK")]
fn email_as_the_user_name() {
    let pw = "hunter2Qx7LmP4zR9kT";
    let cmds = vec![
        format!("git clone https://bob@example.com:{pw}@example.com/team/repo.git"),
        format!("curl ftp://bob@example.com:{pw}@example.com/pub/"),
    ];
    assert_mask_hidden(&cmds, pw);
}

/// `seconds(unit)`: mask() of 128 lines of `unit` repeated, each cut to 4096 characters.
fn seconds(unit: &str) -> (f64, String) {
    let line: String = unit.repeat(1000).chars().take(4096).collect();
    let text = vec![line; 128].join("\n");
    let t0 = Instant::now();
    let out = mm_base::text::mask(&text);
    (t0.elapsed().as_secs_f64(), out)
}

fn check_linear(unit: &str, plain: &str) {
    let (base, _) = seconds(plain);
    let (took, out) = seconds(unit);
    assert!(
        out.contains(&unit.repeat(10)),
        "mask() keeps the words (no password: no `@`)"
    );
    assert!(
        took < 5.0 * base + 0.5,
        "128 cut lines of {unit:?} took {took:.2} s; the same lines of {plain:?} took {base:.2} s"
    );
}

// from tests/test_sandbox_holds_review7.py: UrlRuleStaysLinearOnCutLines.test_url_words
#[test]
fn url_words() {
    check_linear("://a:", "//a:-");
}

// from tests/test_sandbox_holds_review7.py: UrlRuleStaysLinearOnCutLines.test_url_words_with_a_slash
#[test]
fn url_words_with_a_slash() {
    check_linear("://a:/", "//a:-/");
}

const PORT_COMMANDS: [&str; 4] = [
    "curl http://localhost:5173/@vite/client",
    "curl https://registry.example.com:443/@types%2fnode",
    "pip install git+https://git.example.com:8443/group/repo.git@v1.2.3",
    "curl http://localhost:8080/api/users?email=bob@example.com",
];

// from tests/test_sandbox_holds_review7.py: UrlWithPortAndLaterAtStays.test_mask_keeps_them (AL-11)
#[test]
#[should_panic(expected = "CHANGED")]
fn mask_keeps_them() {
    for c in PORT_COMMANDS {
        assert!(mm_base::text::mask(c) == c, "CHANGED: {c}");
    }
}

// from tests/test_sandbox_holds_review7.py: UrlWithPortAndLaterAtStays.test_bundle_keeps_them (AL-11)
#[test]
#[should_panic(expected = "CHANGED")]
fn bundle_keeps_them() {
    let td = TempData::new("bundle_keeps_them");
    let cmds: Vec<String> = PORT_COMMANDS.iter().map(|c| c.to_string()).collect();
    let shown = bundle_history(&td, &cmds);
    for c in PORT_COMMANDS {
        assert!(shown.contains(c), "CHANGED: {c}");
    }
}
