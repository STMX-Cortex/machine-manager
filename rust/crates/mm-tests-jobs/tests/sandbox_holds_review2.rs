// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_sandbox_holds_review2.py: review round 2 of the fix of C-10, C-11, C-12 and R10C-1.
//! R2C-1: an agent-made slot or ticket file the tool cannot open (mode 000, a Unix socket) costs neither the queue
//! reading nor the pause; a socket raises SLOT_NOT_A_FILE. R2C-2: a cleanup-list failure stays raised while the list
//! has not run again. R2C-3: a whole-job failure never says the rules and the list still ran.
//! Code: the supervisor (C7) and mm-jobs (C8).
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::api::supervisor;
use mm_tests_jobs::holds::*;
use mm_tests_jobs::*;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// `make_unreadable(path)`: a regular file created with mode 000, as an agent's create call may make it.
fn make_unreadable(path: &Path) -> PathBuf {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o000)
        .open(path)
        .unwrap();
    path.to_path_buf()
}

/// `os.geteuid() == 0`: root reads a mode 000 file (the Python skips).
fn is_root() -> bool {
    rustix::process::geteuid().is_root()
}

fn assert_unreadable(path: &Path) {
    let e = fs::File::open(path).unwrap_err();
    assert_eq!(
        e.kind(),
        std::io::ErrorKind::PermissionDenied,
        "the fixture is unreadable for this user"
    );
}

// from tests/test_sandbox_holds_review2.py: UnreadableQueueFile.test_an_unreadable_ticket_does_not_stop_the_pause
#[test]
fn an_unreadable_ticket_does_not_stop_the_pause() {
    if is_root() {
        return; // skipTest: root reads a mode 000 file
    }
    let mut r = R1Pause::new("r2_unreadable_ticket");
    let call = r.call();
    let ticket = make_unreadable(&r.p.q.join("queue").join(format!(
        "{}-{}",
        time_ns(),
        std::process::id()
    )));
    assert_unreadable(&ticket);
    r.tick_red(None);
    r.assert_paused_exactly(call);
}

// from tests/test_sandbox_holds_review2.py: UnreadableQueueFile.test_an_unreadable_slot_file_does_not_stop_the_pause
#[test]
fn an_unreadable_slot_file_does_not_stop_the_pause() {
    if is_root() {
        return; // skipTest: root reads a mode 000 file
    }
    let mut r = R1Pause::new("r2_unreadable_slot");
    let call = r.call();
    let slot = make_unreadable(&r.p.q.join(".slot.9"));
    assert_unreadable(&slot);
    r.tick_red(None);
    r.assert_paused_exactly(call);
}

/// `bind(folder, name)`: a Unix socket bound at folder/name. The Python binds by a relative name (chdir) because the
/// full path may pass the 104-byte limit; a process-wide chdir is not safe in a threaded test, so this binds a short
/// name in a short temporary folder and renames the socket into place (a rename keeps a bound socket).
fn bind(folder: &Path, name: &str, socks: &mut Vec<UnixListener>) -> PathBuf {
    let dir = TempDir::short();
    let short = dir.path.join("s");
    let l = UnixListener::bind(&short).unwrap();
    let path = folder.join(name);
    fs::rename(&short, &path).unwrap();
    socks.push(l);
    path
}

// from tests/test_sandbox_holds_review2.py: SocketAtAQueuePath.test_a_socket_at_an_idle_slot_path_counts_as_not_held_and_alerts
#[test]
fn a_socket_at_an_idle_slot_path_counts_as_not_held_and_alerts() {
    let mut r = R1Pause::new("r2_socket_slot");
    let mut socks = Vec::new();
    let call = r.call();
    let path = bind(&r.p.q.clone(), ".slot.7", &mut socks);
    r.tick_red(None);
    r.assert_paused_exactly(call);
    r.assert_slot_not_a_file(&path);
}

// from tests/test_sandbox_holds_review2.py: SocketAtAQueuePath.test_a_socket_ticket_counts_as_not_held_and_alerts
#[test]
fn a_socket_ticket_counts_as_not_held_and_alerts() {
    let mut r = R1Pause::new("r2_socket_ticket");
    let mut socks = Vec::new();
    let call = r.call();
    let name = format!("{}-{}", time_ns(), std::process::id());
    let path = bind(&r.p.q.join("queue"), &name, &mut socks);
    r.tick_red(None);
    r.assert_paused_exactly(call);
    r.assert_slot_not_a_file(&path);
}

// ------------------------------------------------------------------------------------------------ R2C-2, R2C-3

/// `DeletesFailedLifetime.supervisor(rules, clock)`: the profile with these rules, act mode, deletes on,
/// disk.cache_action_disk_gb at its lowest (the list keeps its own interval); a calm sampler on the test's clock.
fn lifetime_supervisor(
    td: &TempData,
    rules: &[Value],
    clock: Arc<Mutex<f64>>,
) -> supervisor::Supervisor {
    td.profile_with(&rules_toml(rules));
    td.write_settings(&[
        ("slots.cores", json!(10)),
        ("slots.floor", json!(3)),
        ("slots.ceiling", json!(10)),
        ("mode.observe", json!(false)),
        ("deletes.enabled", json!(true)),
        ("disk.cache_action_disk_gb", json!(1)),
    ]);
    supervisor::Supervisor::new(
        &td.profile(),
        supervisor::Opts {
            clock: Some(Box::new(move || *clock.lock().unwrap())),
            sampler: Some(calm()),
            slow_jobs: true,
            ..Default::default()
        },
    )
}

fn tick(sup: &mut supervisor::Supervisor) {
    sup.tick();
    sup.join_deletes(STEP_LIMIT_S as f64);
}

/// `active(name)`: the active alerts of that name (alerts-state.json); none when the file is missing or no JSON.
fn active(data: &Path, name: &str) -> Vec<Value> {
    let Ok(text) = fs::read_to_string(data.join("alerts-state.json")) else {
        return vec![];
    };
    let Ok(st) = serde_json::from_str::<Value>(&text) else {
        return vec![];
    };
    st["active"]
        .as_object()
        .map(|m| {
            m.values()
                .filter(|a| a.is_object() && a["name"] == name)
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

fn naming_cleanup_list(v: Vec<Value>) -> Vec<Value> {
    v.into_iter()
        .filter(|a| a["text"].as_str().unwrap_or("").contains("cleanup_list"))
        .collect()
}

// from tests/test_sandbox_holds_review2.py: DeletesFailedLifetime.test_a_cleanup_list_failure_stays_raised_while_the_list_has_not_run_again
#[test]
fn a_cleanup_list_failure_stays_raised_while_the_list_has_not_run_again() {
    let b = Base::new("r2_cleanup_failure_lifetime");
    let (good, _) = marker_cache(&b.t, "good", None);
    let clock = Arc::new(Mutex::new(now()));
    let mut sup = lifetime_supervisor(&b.td, &[cache_rule("S5b", &good)], clock.clone());
    let data = b.td.data.clone();
    let (raised, later) = run_within(
        move || {
            sup.fault_in_cleanup_list("planted cleanup fault 9c1e");
            for _ in 0..2 {
                // the first run (rules and list) and the tick that takes its result
                tick(&mut sup);
                *clock.lock().unwrap() += 10.0;
            }
            let raised = naming_cleanup_list(active(&data, "DELETES_FAILED"));
            // the next rules-only run (the list waits its hours), then past repeat.clear_after_minutes
            let every = sup.setting("deletes.interval_minutes").as_f64().unwrap();
            *clock.lock().unwrap() += every * 60.0 + 60.0;
            for _ in 0..3 {
                tick(&mut sup);
                *clock.lock().unwrap() += 6.0 * 60.0;
            }
            (raised, naming_cleanup_list(active(&data, "DELETES_FAILED")))
        },
        Duration::from_secs(STEP_LIMIT_S * 4),
        None,
    );
    assert!(
        !raised.is_empty(),
        "the cleanup-list failure raises DELETES_FAILED"
    );
    assert!(
        !later.is_empty(),
        "DELETES_FAILED for cleanup_list stays while the list still fails and has not run again (a rules-only run \
         cleared it)"
    );
}

// from tests/test_sandbox_holds_review2.py: DeletesFailedLifetime.test_a_whole_job_failure_does_not_say_the_rules_and_the_list_still_ran
#[test]
fn a_whole_job_failure_does_not_say_the_rules_and_the_list_still_ran() {
    let b = Base::new("r2_whole_job_failure");
    let (good, files) = marker_cache(&b.t, "good", None);
    let clock = Arc::new(Mutex::new(now()));
    let mut sup = lifetime_supervisor(&b.td, &[cache_rule("S5b", &good)], clock.clone());
    run_within(
        move || {
            sup.fault_in_deletes_job("planted job fault 4b2d");
            for _ in 0..3 {
                tick(&mut sup);
                *clock.lock().unwrap() += 10.0;
            }
        },
        Duration::from_secs(STEP_LIMIT_S * 4),
        None,
    );
    assert_kept(&files); // no rule ran
    let got = active(&b.td.data, "DELETES_FAILED");
    assert!(!got.is_empty(), "the job's failure raises DELETES_FAILED");
    let text = texts(&got);
    assert!(
        text.contains("planted job fault 4b2d"),
        "the alert names the error"
    );
    assert!(
        !text.contains("still run"),
        "no rule and no cleanup list ran: the alert must not say they still run"
    );
}
