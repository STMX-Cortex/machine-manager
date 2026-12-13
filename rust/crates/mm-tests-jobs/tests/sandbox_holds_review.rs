// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_sandbox_holds_review.py (rule 47, the pause): a queue call started by a launcher path
//! relative to its working folder is paused (C-5); the same relative text from another folder names another file and
//! is never paused. Code: the supervisor (mm-super, C7) and mm-jobs (C8). Python's guard around os.kill has no Rust
//! form: NOT-PORTED.md.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::api::jobs;
use mm_tests_jobs::holds::{HOLDER, PYTHON, Pause, flock_held};
use mm_tests_jobs::*;
use serde_json::json;
use std::fs;
use std::path::Path;
use std::time::Duration;

/// `RelativeLauncherPause.setUp`: the fixture queue with 5 slots, act mode, the pause on.
fn fixture(name: &str) -> Pause {
    let p = Pause::new(name);
    p.b.td.write_settings(&[
        ("slots.cores", json!(10)),
        ("slots.floor", json!(3)),
        ("slots.ceiling", json!(10)),
        ("mode.observe", json!(false)),
        ("pause_newest_call.enabled", json!(true)),
    ]);
    p
}

fn label_of(slot: &Path) -> String {
    read(slot).lines().next().unwrap_or("").trim().to_string()
}

/// `held_by(slot, pid)`: the slot is locked and its label names the pid as one word.
fn held_by(slot: &Path, pid: u32) -> bool {
    flock_held(slot) && format!(" {} ", label_of(slot)).contains(&format!(" {pid} "))
}

/// `relative_call(cwd, rel, extra, env, slot)`: the fixture launcher started as `python -I <rel> [extra] -- sleep 300`
/// from `cwd`; waits until it holds `slot` and runs its sleep.
fn relative_call(
    p: &mut Pause,
    cwd: &Path,
    rel: &str,
    extra: &[&str],
    env: &[(&str, &str)],
    slot: &str,
) -> u32 {
    assert_eq!(
        fs::canonicalize(cwd.join(rel)).unwrap(),
        fs::canonicalize(p.q.join("launcher.py")).unwrap(),
        "the relative path names the configured launcher from that folder"
    );
    let mut argv = vec![PYTHON, "-I", rel];
    argv.extend_from_slice(extra);
    argv.extend_from_slice(&["--", "/bin/sleep", "300"]);
    let pid = p.b.kids.spawn_env(&argv, Some(cwd), env);
    let s = p.q.join(slot);
    wait_until(
        || held_by(&s, pid),
        Duration::from_secs(10),
        &format!("the launcher to hold {slot}"),
    );
    wait_until(
        || p.mine().len() >= 2,
        Duration::from_secs(10),
        "the launcher's child",
    );
    pid
}

fn refusals(p: &Pause) -> Vec<serde_json::Value> {
    p.b.td
        .alert_records()
        .into_iter()
        .filter(|a| a["name"] == "PAUSE_REFUSED")
        .collect()
}

fn assert_call_paused(p: &Pause, call: u32) {
    let kids: Vec<u32> = p.mine().into_iter().filter(|x| *x != call).collect();
    assert!(
        stopped(call),
        "the queue launcher that holds the slot is paused"
    );
    assert!(
        !kids.is_empty() && kids.iter().all(|k| stopped(*k)),
        "its command is paused"
    );
    let mut got: Vec<u32> = jobs::read_paused()
        .keys()
        .map(|k| k.parse().unwrap())
        .collect();
    got.sort_unstable();
    let mut want = kids.clone();
    want.push(call);
    want.sort_unstable();
    assert_eq!(got, want);
    assert_eq!(
        refusals(p),
        Vec::<serde_json::Value>::new(),
        "no PAUSE_REFUSED: the opener runs the configured launcher"
    );
}

fn parent_and_base(q: &Path) -> (std::path::PathBuf, String) {
    (
        q.parent().unwrap().to_path_buf(),
        q.file_name().unwrap().to_string_lossy().into_owned(),
    )
}

// from tests/test_sandbox_holds_review.py: RelativeLauncherPause.test_a_call_started_by_a_path_relative_to_the_parent_folder_is_paused
#[test]
fn a_call_started_by_a_path_relative_to_the_parent_folder_is_paused() {
    let mut p = fixture("relative_parent");
    let (parent, base) = parent_and_base(&p.q);
    let call = relative_call(
        &mut p,
        &parent,
        &format!("{base}/launcher.py"),
        &[],
        &[],
        ".slot.1",
    );
    p.tick_red(3);
    assert_call_paused(&p, call);
}

// from tests/test_sandbox_holds_review.py: RelativeLauncherPause.test_a_call_started_inside_the_queue_folder_is_paused
#[test]
fn a_call_started_inside_the_queue_folder_is_paused() {
    let mut p = fixture("relative_inside");
    let q = p.q.clone();
    let call = relative_call(&mut p, &q, "launcher.py", &[], &[], ".slot.1");
    p.tick_red(3);
    assert_call_paused(&p, call);
}

// from tests/test_sandbox_holds_review.py: RelativeLauncherPause.test_an_exclusive_call_by_a_relative_path_with_an_extra_environment_is_paused
#[test]
fn an_exclusive_call_by_a_relative_path_with_an_extra_environment_is_paused() {
    let mut p = fixture("relative_exclusive");
    let (parent, base) = parent_and_base(&p.q);
    let call = relative_call(
        &mut p,
        &parent,
        &format!("{base}/launcher.py"),
        &["--exclusive"],
        &[("QUEUE_EXCLUSIVE_OK", "1"), ("QUEUE_CALLER_TAG", "1")],
        ".slot.3",
    );
    p.tick_red(3);
    assert_call_paused(&p, call);
}

// from tests/test_sandbox_holds_review.py: RelativeLauncherPause.test_the_same_relative_text_from_another_folder_is_never_paused
#[test]
fn the_same_relative_text_from_another_folder_is_never_paused() {
    let mut p = fixture("relative_other_folder");
    let (parent, base) = parent_and_base(&p.q);
    let other = p.b.t.join(parent.file_name().unwrap());
    let fake_q = other.join(&base);
    fs::create_dir_all(&fake_q).unwrap();
    write(&fake_q.join("launcher.py"), HOLDER);
    let rel = format!("{base}/launcher.py");
    let slot = p.q.join(".slot.1");
    let h = p.b.kids.spawn_in(
        &[PYTHON, "-I", &rel, &s(&slot), "S SELF go test ./x"],
        Some(&other),
    );
    wait_until(
        || held_by(&slot, h),
        Duration::from_secs(10),
        "the holder to hold the slot",
    );
    p.tick_red(3);
    assert!(
        !stopped(h),
        "a relative path that names another file is not the launcher"
    );
    assert!(
        jobs::read_paused().is_empty(),
        "nothing is recorded as paused"
    );
    let got = refusals(&p);
    let text: Vec<&str> = got
        .iter()
        .map(|a| a["text"].as_str().unwrap_or(""))
        .collect();
    assert!(
        !got.is_empty() && text.join("\n").contains(&h.to_string()),
        "{got:?}"
    );
}
