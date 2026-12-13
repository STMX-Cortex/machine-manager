// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_sandbox_holds_review6.py: a URL password with a raw `/` (R6C-1) and a secret split by a long
//! line's cut (R6C-2, accepted limit AL-9) never show in the evidence bundle. mask: mm-base; the bundle: mm-alerts with
//! the mm-adapters queue (C9).
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::holds::{bundle_history, leaked};
use mm_tests_jobs::*;

const TEXT_LINE_MAX: usize = 4096; // C-22's default; the test profile keeps it
const MARK_ROOM: usize = 200; // room for the cut's mark (its text is the coder's choice)
const PASSWORD: &str = "Zx9/kQ7mWp+Lr3/Tn8vB="; // base64: holds `/`, `+` and `=`
const COMMANDS: [&str; 3] = [
    "psql postgresql://app:{}@example.com/prod -c 'select 1'",
    "alembic -x url=mysql://root:{}@example.com/app upgrade head",
    "python3 -m worker --broker redis://default:{}@example.com:6379/0",
];

fn commands(pw: &str) -> Vec<String> {
    COMMANDS.iter().map(|c| c.replace("{}", pw)).collect()
}

// from tests/test_sandbox_holds_review6.py: UrlPasswordWithSlashIsMasked.test_slash_in_the_password
#[test]
fn slash_in_the_password() {
    let td = TempData::new("slash_in_the_password");
    let mut cmds = commands(PASSWORD);
    cmds.push("curl https://example.com/a/b:c".into());
    let shown = bundle_history(&td, &cmds);
    assert!(
        shown.contains("upgrade head"),
        "the bundle copies the agent's rows (the fixture reaches mask())"
    );
    assert!(
        shown.contains("curl https://example.com/a/b:c"),
        "a URL with no password stays as it is"
    );
    assert_eq!(
        leaked(PASSWORD, &shown),
        Vec::<String>::new(),
        "the bundle's history.log shows a URL password"
    );
}

// from tests/test_sandbox_holds_review6.py: UrlPasswordWithSlashIsMasked.test_mask_itself
#[test]
fn mask_itself() {
    for c in commands(PASSWORD) {
        let out = mm_base::text::mask(&c);
        assert!(!out.contains(PASSWORD), "{out}");
        assert_eq!(leaked(PASSWORD, &out), Vec::<String>::new(), "{out}");
    }
}

/// `check(secret_text, secret)`: one row per position around the cut, in steps of 5; panics "LEAK" on a leak.
fn check(td: &TempData, secret_text: &str, secret: &str) {
    let first = TEXT_LINE_MAX - MARK_ROOM - secret_text.chars().count();
    let mut cmds = Vec::new();
    for start in (first..TEXT_LINE_MAX).step_by(5) {
        let pad = "w ".repeat(start / 2) + &"w".repeat(start % 2); // plain words, no secret
        cmds.push(pad + secret_text);
    }
    assert!(
        cmds.len() <= 60,
        "the bundle copies the last 60 rows; all must be there"
    );
    let shown = bundle_history(td, &cmds);
    assert_eq!(
        shown.lines().count(),
        cmds.len(),
        "the bundle copies every row"
    );
    let l = leaked(secret, &shown);
    assert!(
        l.is_empty(),
        "LEAK: a cut row shows a piece of the secret: {l:?}"
    );
}

// from tests/test_sandbox_holds_review6.py: SecretSplitByTheCutIsMasked.test_url_password_across_the_cut
// (accepted limit AL-9, the owner 2026-10-16: an expected failure in the Python, so `should_panic` here)
#[test]
#[should_panic(expected = "LEAK")]
fn url_password_across_the_cut() {
    let td = TempData::new("url_password_across_the_cut");
    let password = "hunter2Qx7LmP4zR9kT";
    check(
        &td,
        &format!("psql postgresql://app:{password}@example.com/prod"),
        password,
    );
}

// from tests/test_sandbox_holds_review6.py: SecretSplitByTheCutIsMasked.test_token_across_the_cut
// (accepted limit AL-9: an expected failure)
#[test]
#[should_panic(expected = "LEAK")]
fn token_across_the_cut() {
    let td = TempData::new("token_across_the_cut");
    let body = "Ab3dEf6hIj9lMn2pQr5tUv8xYz1bCd4fGh7jKl0n"; // 40 characters
    check(
        &td,
        &format!("printf %s gh{}p_{body} | gh auth login --with-token", ""),
        body,
    );
}
