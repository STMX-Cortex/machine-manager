// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_sandbox_holds_r2.py: review round 2 (C-14). Mode-000 queue files give one
//! QUEUE_FILE_UNREADABLE key and the reading goes on (R2C-1); a held slot with no write opener refuses the pause
//! (A1); the pause signals the call's tree as it is in that tick (N2); one QWAIT key for many tickets (N3); the
//! cleanup list's alerts keep their state until the list runs again (N4). Code: the supervisor (C7), mm-jobs (C8).
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::api::jobs;
use mm_tests_jobs::holds::*;
use mm_tests_jobs::*;
use serde_json::{Map, Value, json};
use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

/// Not the launcher: the slot file opened read-only and locked exclusively, kept open.
const RO_LOCKER: &str = r#"
import fcntl, sys, time
f = open(sys.argv[1], "r")
fcntl.flock(f, fcntl.LOCK_EX)
open(sys.argv[2], "w").close()
time.sleep(300)
"#;

/// A queue call's command that starts its own child only once the file GO exists.
const CHILD_LATER: &str = r#"
import os, subprocess, sys, time
while not os.path.exists(sys.argv[1]):
    time.sleep(0.05)
subprocess.Popen(["/bin/sleep", "300"]).wait()
"#;

/// A queue call's command with a child that it ends (and reaps) once the file GO exists.
const CHILD_ENDS: &str = r#"
import os, subprocess, sys, time
c = subprocess.Popen(["/bin/sleep", "300"])
while not os.path.exists(sys.argv[1]):
    time.sleep(0.05)
c.kill(); c.wait()
time.sleep(300)
"#;

/// Waiting tickets: argv[1] READY, then pairs PATH LABEL; each path opened a+, locked exclusively, labelled, kept open.
const TICKETS: &str = r#"
import fcntl, os, sys, time
held = []
args = sys.argv[2:]
for i in range(0, len(args), 2):
    f = open(args[i], "a+")
    fcntl.flock(f, fcntl.LOCK_EX)
    f.seek(0); f.truncate(); f.write("S %d %s\n" % (os.getpid(), args[i + 1])); f.flush()
    held.append(f)
open(sys.argv[1], "w").close()
time.sleep(300)
"#;

const TICKET_LABELS: [&str; 6] = ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot"];

/// `active_alerts(data)`: key -> the active entry (alerts-state.json).
fn active_alerts(data: &Path) -> Map<String, Value> {
    let Ok(text) = fs::read_to_string(data.join("alerts-state.json")) else {
        return Map::new();
    };
    let Ok(st) = serde_json::from_str::<Value>(&text) else {
        return Map::new();
    };
    st["active"]
        .as_object()
        .map(|m| {
            m.iter()
                .filter(|(_, v)| v.is_object())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        })
        .unwrap_or_default()
}

fn named(data: &Path, name: &str) -> Map<String, Value> {
    active_alerts(data)
        .into_iter()
        .filter(|(_, v)| v["name"] == name)
        .collect()
}

fn path_forms(path: &Path) -> [String; 2] {
    [
        s(path),
        s(&real(path.parent().unwrap()).join(path.file_name().unwrap())),
    ]
}

/// `names_count(text, n, strip)`: the text names the number n, once the given strings are taken out of it.
fn names_count(text: &str, n: u32, strip: &[String]) -> bool {
    let mut st: Vec<&String> = strip.iter().collect();
    st.sort_by_key(|x| std::cmp::Reverse(x.len()));
    let mut t = text.to_string();
    for x in st {
        t = t.replace(x.as_str(), " ");
    }
    names_pid(&t, n)
}

// ------------------------------------------------------------------------------------------------ R2C-1: the alert

fn make_unreadable(path: &Path) -> PathBuf {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o000)
        .open(path)
        .unwrap();
    path.to_path_buf()
}

/// `QueueFileUnreadable.setUp`; None for root (the Python skips: root reads a mode 000 file).
fn unreadable_fixture(name: &str) -> Option<Stepped> {
    if rustix::process::geteuid().is_root() {
        return None;
    }
    let st = Stepped::new(name);
    st.settings(&[]);
    Some(st)
}

fn unreadable(st: &Stepped, slots: &[u32], tickets: u32) -> Vec<PathBuf> {
    let q = &st.r.p.q;
    let mut out: Vec<PathBuf> = slots
        .iter()
        .map(|k| make_unreadable(&q.join(format!(".slot.{k}"))))
        .collect();
    for i in 0..tickets {
        out.push(make_unreadable(&q.join("queue").join(format!(
            "{}-{}",
            time_ns(),
            70000 + i
        ))));
    }
    out
}

fn the_alert(st: &Stepped) -> String {
    let got = named(&st.data(), "QUEUE_FILE_UNREADABLE");
    assert_eq!(
        got.len(),
        1,
        "exactly one QUEUE_FILE_UNREADABLE key: {:?}",
        got.keys().collect::<Vec<_>>()
    );
    let a = got.values().next().unwrap();
    assert_eq!(a["level"], "ATTENTION", "{a}");
    a["text"].as_str().unwrap_or("").to_string()
}

fn named_paths(text: &str, paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter(|p| path_forms(p).iter().any(|f| text.contains(f.as_str())))
        .cloned()
        .collect()
}

// from tests/test_sandbox_holds_r2.py: QueueFileUnreadable.test_eleven_unreadable_files_give_one_alert_and_the_call_is_still_paused
#[test]
fn eleven_unreadable_files_give_one_alert_and_the_call_is_still_paused() {
    let Some(mut st) = unreadable_fixture("r2_eleven_unreadable") else {
        return;
    };
    let call = st.r.call();
    let files = unreadable(&st, &[5, 6, 8, 9], 7);
    st.red.store(true, Ordering::SeqCst);
    let sup = st.supervisor(false);
    st.step(sup, 3, 10.0, None);
    st.r.assert_paused_exactly(call);
    let text = the_alert(&st);
    assert_eq!(
        named_paths(&text, &files).len(),
        5,
        "the alert names 5 of the 11 paths: {text}"
    );
    let root = st.r.p.b.td.root.clone();
    let mut strip: Vec<String> = files.iter().flat_map(|p| path_forms(p)).collect();
    strip.push(s(&root));
    strip.push(s(&real(&root)));
    assert!(
        names_count(&text, 11, &strip),
        "the alert names the count 11: {text}"
    );
}

// from tests/test_sandbox_holds_r2.py: QueueFileUnreadable.test_one_unreadable_ticket_is_named_with_its_count
#[test]
fn one_unreadable_ticket_is_named_with_its_count() {
    let Some(mut st) = unreadable_fixture("r2_one_unreadable") else {
        return;
    };
    let call = st.r.call();
    let files = unreadable(&st, &[], 1);
    st.red.store(true, Ordering::SeqCst);
    let sup = st.supervisor(false);
    st.step(sup, 3, 10.0, None);
    st.r.assert_paused_exactly(call);
    let text = the_alert(&st);
    assert_eq!(named_paths(&text, &files), files, "{text}");
}

// from tests/test_sandbox_holds_r2.py: QueueFileUnreadable.test_the_alert_clears_when_the_files_go
#[test]
fn the_alert_clears_when_the_files_go() {
    let Some(mut st) = unreadable_fixture("r2_unreadable_clears") else {
        return;
    };
    let files = unreadable(&st, &[5], 2);
    let sup = st.supervisor(false);
    let sup = st.step(sup, 2, 10.0, None);
    the_alert(&st);
    for p in &files {
        fs::remove_file(p).unwrap();
    }
    st.step(sup, 4, 20.0, None); // past the 30 s queue read, then a tick that sees the clean reading
    assert_eq!(
        named(&st.data(), "QUEUE_FILE_UNREADABLE"),
        Map::new(),
        "the alert clears when the files go"
    );
}

// ------------------------------------------------------------------------------------------------ A1: a read-only lock

fn ro_lock_fixture(name: &str) -> Stepped {
    let st = Stepped::new(name);
    st.settings(&[]);
    write(&st.r.slot(), "S 1 go test ./x\n");
    st
}

fn locked_by(st: &mut Stepped, argv: &[&str], name: &str) -> u32 {
    let p = st.r.started_ready(argv, name);
    let slot = st.r.slot();
    wait_until(
        || flock_held(&slot),
        Duration::from_secs(10),
        "the slot to be locked",
    );
    p
}

fn check_refused(st: &mut Stepped, p: u32) {
    st.red.store(true, Ordering::SeqCst);
    let sup = st.supervisor(false);
    st.step(sup, 3, 10.0, None);
    st.r.assert_nothing_paused(&[p]);
    let got = st.r.alerts_named("PAUSE_REFUSED");
    assert!(!got.is_empty(), "a PAUSE_REFUSED alert");
    assert!(got.iter().all(|a| a["level"] == "ATTENTION"), "{got:?}");
    assert!(texts(&got).contains(".slot.1"), "the alert names the slot");
}

// from tests/test_sandbox_holds_r2.py: ReadOnlyLockHolder.test_a_read_only_lock_of_another_program_refuses_the_pause
#[test]
fn a_read_only_lock_of_another_program_refuses_the_pause() {
    let mut st = ro_lock_fixture("r2_ro_lock_other");
    let slot = s(&st.r.slot());
    let p = locked_by(
        &mut st,
        &[PYTHON, "-I", "-c", RO_LOCKER, &slot],
        "ro-locker",
    );
    check_refused(&mut st, p);
}

// from tests/test_sandbox_holds_r2.py: ReadOnlyLockHolder.test_a_read_only_lock_of_the_launcher_itself_refuses_the_pause
#[test]
fn a_read_only_lock_of_the_launcher_itself_refuses_the_pause() {
    let mut st = ro_lock_fixture("r2_ro_lock_launcher");
    let (l, slot) = (s(&st.r.launcher_path), s(&st.r.slot()));
    let p = locked_by(
        &mut st,
        &[PYTHON, "-I", &l, "--lock-ro", &slot],
        "ro-launcher",
    );
    check_refused(&mut st, p);
}

// ------------------------------------------------------------------------------------------------ N2: a fresh snapshot

fn paused_pids() -> Vec<u32> {
    let mut v: Vec<u32> = jobs::read_paused()
        .keys()
        .map(|k| k.parse().unwrap())
        .collect();
    v.sort_unstable();
    v
}

// from tests/test_sandbox_holds_r2.py: FreshSnapshot.test_a_child_started_after_an_older_snapshot_is_still_paused
#[test]
fn a_child_started_after_an_older_snapshot_is_still_paused() {
    let mut st = Stepped::new("r2_fresh_snapshot_child");
    st.settings(&[]);
    let go = st.r.t().join("go");
    let g = s(&go);
    let call = st.call_of(&[PYTHON, "-I", "-c", CHILD_LATER, &g]);
    let sup = st.supervisor(false);
    let sup = st.step(sup, 1, 10.0, None); // GREEN: this tick reads the process list (the next read is 30 s later)
    write(&go, "");
    wait_until(
        || st.r.tree_of(call).len() >= 3,
        Duration::from_secs(10),
        "the command's new child",
    );
    let tree = st.r.tree_of(call);
    st.red.store(true, Ordering::SeqCst);
    st.step(sup, 2, 10.0, None); // within the 30 s: no new process list from the tick's own schedule
    assert!(stopped(call), "the queue call is paused");
    for pid in &tree {
        assert!(
            stopped(*pid),
            "pid {pid} of the call's tree is paused (a child newer than the last process list)"
        );
    }
    assert_eq!(paused_pids(), tree);
}

// from tests/test_sandbox_holds_r2.py: FreshSnapshot.test_a_pid_that_ended_before_the_tick_is_never_signalled
#[test]
fn a_pid_that_ended_before_the_tick_is_never_signalled() {
    let mut st = Stepped::new("r2_fresh_snapshot_ended");
    st.settings(&[]);
    let go = st.r.t().join("go");
    let g = s(&go);
    let call = st.call_of(&[PYTHON, "-I", "-c", CHILD_ENDS, &g]);
    wait_until(
        || st.r.tree_of(call).len() >= 3,
        Duration::from_secs(10),
        "the command's child",
    );
    let before = st.r.tree_of(call);
    let sup = st.supervisor(false);
    let sup = st.step(sup, 1, 10.0, None); // GREEN: the process list holds the child
    write(&go, "");
    wait_until(
        || st.r.tree_of(call).len() == 2,
        Duration::from_secs(10),
        "the child to end",
    );
    let now_tree = st.r.tree_of(call);
    let gone: Vec<u32> = before
        .iter()
        .filter(|p| !now_tree.contains(p))
        .copied()
        .collect();
    assert_eq!(gone.len(), 1, "{before:?} {now_tree:?}");
    st.red.store(true, Ordering::SeqCst);
    st.step(sup, 2, 10.0, None);
    assert!(stopped(call), "the queue call is paused");
    assert!(
        !st.signals.iter().any(|(pid, _)| *pid == gone[0]),
        "a pid that ended before the tick is signalled"
    );
    assert!(
        !jobs::read_paused().contains_key(&gone[0].to_string()),
        "a pid that ended is recorded as paused"
    );
}

// ------------------------------------------------------------------------------------------------ N3: one QWAIT key

fn base_name(p: &Path) -> String {
    p.file_name().unwrap().to_string_lossy().into_owned()
}

// from tests/test_sandbox_holds_r2.py: OneQwaitKey.test_many_waiting_tickets_give_one_qwait_key
#[test]
fn many_waiting_tickets_give_one_qwait_key() {
    let mut st = Stepped::new("r2_one_qwait_key");
    st.settings(&[]);
    let t0 = now();
    let mut paths = Vec::new();
    let mut args: Vec<String> = Vec::new();
    for (i, label) in TICKET_LABELS.iter().enumerate() {
        let born = ((t0 - (120.0 + 10.0 * i as f64) * 60.0) * 1e9) as i64; // the last one is the oldest
        let p = st.r.p.q.join("queue").join(format!("{born}-{}", 71000 + i));
        args.push(s(&p));
        args.push(format!("wait-{label}"));
        paths.push(p);
    }
    let ready = st.r.ready_file("tickets");
    let rd = s(&ready);
    let mut argv = vec![PYTHON, "-I", "-c", TICKETS, rd.as_str()];
    argv.extend(args.iter().map(String::as_str));
    st.r.p.start(&argv);
    wait_until(
        || ready.exists(),
        Duration::from_secs(10),
        "the tickets to be held",
    );
    let sup = st.supervisor(false);
    st.step(sup, 2, 10.0, None);
    let got: Map<String, Value> = named(&st.data(), "QWAIT")
        .into_iter()
        .filter(|(k, _)| k != "QWAIT:hour")
        .collect();
    assert_eq!(
        got.len(),
        1,
        "one QWAIT key for all waiting tickets: {:?}",
        got.keys().collect::<Vec<_>>()
    );
    let (key, a) = got.iter().next().unwrap();
    for p in &paths {
        assert!(
            !key.contains(&base_name(p)),
            "a QWAIT key from a ticket's name"
        );
    }
    let text = a["text"].as_str().unwrap_or("");
    let oldest = paths.last().unwrap();
    assert!(
        text.contains(&base_name(oldest)) || text.contains(&format!("wait-{}", TICKET_LABELS[5])),
        "the alert names the oldest ticket: {text}"
    );
    let mut strip: Vec<String> = paths.iter().map(|p| base_name(p)).collect();
    strip.extend(paths.iter().flat_map(|p| path_forms(p)));
    assert!(
        names_count(text, paths.len() as u32, &strip),
        "the alert names the count {}: {text}",
        paths.len()
    );
}

// ------------------------------------------------------------------------------------------------ N4: list alerts

// from tests/test_sandbox_holds_r2.py: CleanupListAlertsLifetime.test_the_lists_alerts_stay_until_the_list_runs_again
#[test]
fn the_lists_alerts_stay_until_the_list_runs_again() {
    let mut st = Stepped::new("r2_list_alerts_lifetime");
    let t = st.r.t();
    let realp = make(&t.join("old-scratch"));
    let elsewhere = make(&t.join("elsewhere"));
    let linked = st.r.p.b.link(&elsewhere, &t.join("linked-scratch"));
    let paths = mm_base::pyjson::dumps_default(&json!([s(&realp), s(&linked)]));
    st.r.p.b.td.profile_with(&format!(
        "\n[[deletes.cleanup]]\nid = \"P1\"\ntype = \"paths\"\npaths = {paths}\nwhy = \"listed path\"\n"
    ));
    // disk.cache_action_disk_gb at its lowest: the list keeps its own interval (no hourly list on a low disk)
    st.settings(&[
        ("deletes.enabled", json!(true)),
        ("disk.cache_action_disk_gb", json!(1)),
    ]);
    let link_alerts = |data: &Path| -> Vec<Value> {
        named(data, "LINK_SKIPPED")
            .into_values()
            .filter(|a| {
                path_forms(&linked)
                    .iter()
                    .any(|f| a["text"].as_str().unwrap_or("").contains(f.as_str()))
            })
            .collect()
    };
    let data = st.data();
    let mut sup = st.supervisor(true);
    let every_min = sup.setting("deletes.interval_minutes").as_f64().unwrap();
    let list_hours = sup.setting("deletes.cleanup_list_hours").as_f64().unwrap();
    let sup = st.step(sup, 2, 10.0, None); // the first run (rules and list) and the tick that takes its result
    assert!(
        !named(&data, "CLEANUP_LIST").is_empty(),
        "the list raises CLEANUP_LIST"
    );
    assert!(
        !link_alerts(&data).is_empty(),
        "the list raises LINK_SKIPPED for the linked path"
    );
    let start = *st.clock.lock().unwrap();
    *st.clock.lock().unwrap() += every_min * 60.0 + 60.0;
    let sup = st.step(sup, 3, 10.0, None); // a rules-only run (the list waits its hours) and the ticks after it
    assert!(
        !named(&data, "CLEANUP_LIST").is_empty(),
        "CLEANUP_LIST stays until the list runs again"
    );
    assert!(
        !link_alerts(&data).is_empty(),
        "the list's LINK_SKIPPED stays until the list runs again"
    );
    fs::remove_file(&linked).unwrap();
    st.r.p.b.links.retain(|l| l != &linked);
    *st.clock.lock().unwrap() = start + list_hours * 3600.0 + 60.0;
    st.step(sup, 3, 10.0, None); // the list's next run: the link is gone
    assert_eq!(
        link_alerts(&data),
        Vec::<Value>::new(),
        "the list's next run updates its LINK_SKIPPED"
    );
    assert!(
        !named(&data, "CLEANUP_LIST").is_empty(),
        "the real path is still a candidate"
    );
}
