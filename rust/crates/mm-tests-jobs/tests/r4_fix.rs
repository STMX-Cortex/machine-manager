// SPDX-License-Identifier: Apache-2.0
//! R4-fix regression tests (T7), one or more per blocker of the whole-port review R4 (contracts/R4-fix.md):
//! 1 a malformed live-tool list refuses before any delete; 3 mm_read::run checks its deadline while data flows;
//! 4 the jobs runner is mm-read's (its deadline covers the pipes, its env overlay reaches the child) and only mm-read
//! and 4 approved places spawn; 6 no panic on outside
//! input (a non-UTF-8 environment entry, a huge drill step, a non-finite or non-positive --poll).
//! No Python test: these are port defects (and coordinator decisions), not ported Python tests.
//! Every fixture lives in the test's own temporary folder; every child the tests start ends with the test.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_jobs::Outside;
use mm_tests_jobs::api::{RunArgs, jobs};
use mm_tests_jobs::*;
use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn v(a: &[&str]) -> Vec<String> {
    a.iter().map(|x| (*x).to_string()).collect()
}

/// A marked Go-build cache with one entry of two old files and one young file.
fn go_cache(tmp: &Path) -> PathBuf {
    let c = tmp.join("cache");
    fs::create_dir_all(&c).unwrap();
    write(
        &c.join("README"),
        "This directory holds cached Go build artifacts.\n",
    );
    make_with(&c.join("0a"), &["old-a", "old-b"], old());
    write(&c.join("0a").join("young"), "y");
    c
}

/// `cachetrim.main(argv)` in this process with the real outside world (a read-only ps) and a recorded sleep:
/// (rc, stdout, stderr, the sleeps asked for).
fn cachetrim(argv: &[String]) -> (i32, String, String, Vec<f64>) {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let mut slept = Vec::new();
    let rc = {
        let mut sleep = |s: f64| slept.push(s);
        let mut now = mm_base::time::now;
        let mut io = mm_jobs::cachetrim::TrimIo {
            stdout: &mut o,
            stderr: &mut e,
            sleep: &mut sleep,
            now: &mut now,
        };
        mm_jobs::cachetrim::main(argv, &mm_jobs::SYSTEM, &mut io)
    };
    (
        rc,
        String::from_utf8_lossy(&o).into_owned(),
        String::from_utf8_lossy(&e).into_owned(),
        slept,
    )
}

fn trim_argv(c: &Path, log: &Path, live: &str, extra: &[&str]) -> Vec<String> {
    let mut a = v(&[
        "--cache",
        &s(c),
        "--age",
        "360",
        "--wait",
        "1",
        "--log",
        &s(log),
        "--live",
        live,
        "--marker-file",
        "README",
        "--marker-text",
        "Go build",
        "--machine",
        "m1",
    ]);
    a.extend(v(extra));
    a
}

/// End the processes whose pids a test script wrote (one per line) into `file`.
fn kill_listed(file: &Path) {
    for line in fs::read_to_string(file).unwrap_or_default().lines() {
        if let Some(pid) = line
            .trim()
            .parse::<i32>()
            .ok()
            .filter(|p| *p > 1)
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
        }
    }
}

/// Kills the listed processes when the test ends, also on a failed assertion.
struct KillListed(PathBuf);

impl Drop for KillListed {
    fn drop(&mut self) {
        kill_listed(&self.0);
    }
}

// ------------------------------------------------------------------------------------------------ 1 live list

const BAD_LIVE: [&str; 6] = [
    r#"{"names": 7}"#,
    r#"{"names": "go"}"#,
    r#"{"names": [7]}"#,
    r#"{"suffixes": {"a": 1}}"#,
    r#"{"path_regexes": 7}"#,
    r#"{"names": ["ok", null]}"#,
];

// R4 1 (outside.rs live_spec): Python's set(7) raises; a malformed list or a non-string member is an error.
#[test]
fn r4_1_jobs_live_spec_refuses_a_malformed_list() {
    for text in BAD_LIVE {
        let spec: Map<String, Value> = serde_json::from_str(text).unwrap();
        assert!(
            mm_jobs::outside::live_spec(&spec).is_err(),
            "{text}: must be refused, not read as an empty list"
        );
    }
    let ok: Map<String, Value> =
        serde_json::from_str(r#"{"names": ["go"], "suffixes": [], "path_regexes": ["^/x"]}"#)
            .unwrap();
    let spec = mm_jobs::outside::live_spec(&ok).unwrap();
    assert_eq!(spec.names, ["go"]);
    assert!(
        mm_jobs::outside::live_spec(&Map::new()).is_ok(),
        "{{}}: the lists are optional"
    );
}

// R4 1 (mm-super deps.rs live_spec): the same rule for the supervisor's live-tool spec.
#[test]
fn r4_1_super_live_spec_refuses_a_malformed_list() {
    for text in BAD_LIVE {
        let spec: Map<String, Value> = serde_json::from_str(text).unwrap();
        assert!(
            mm_super::deps::live_spec(&spec).is_err(),
            "{text}: must be refused, not read as an empty list"
        );
    }
    assert!(mm_super::deps::live_spec(&Map::new()).is_ok());
}

// R4 1: `__cachetrim --live '{"names":7}'` refuses BEFORE any destructive decision and deletes nothing.
#[test]
fn r4_1_cachetrim_with_a_malformed_live_list_deletes_nothing() {
    let td = TempData::new("r4_1_cachetrim_live");
    let c = go_cache(&td.root);
    let log = td.data.join("deletes.log");
    for text in BAD_LIVE {
        let (rc, out, err, _) = cachetrim(&trim_argv(&c, &log, text, &[]));
        assert_ne!(rc, 0, "{text}: out={out} err={err}");
        assert!(!out.contains("trimmed"), "{text}: {out}");
        assert_eq!(
            names(&c.join("0a")),
            ["old-a", "old-b", "young"],
            "{text}: nothing deleted"
        );
        assert!(
            !read_opt(&log).contains("DELETE rule=trim"),
            "{text}: {}",
            read_opt(&log)
        );
    }
    // the control: a well-formed list with no live tool trims the old files
    let (rc, out, err, _) = cachetrim(&trim_argv(
        &c,
        &log,
        r#"{"names": ["mm-r4-no-such-tool"], "suffixes": [], "path_regexes": []}"#,
        &[],
    ));
    assert_eq!(
        (rc, out.trim()),
        (0, "trimmed entries=2 bytes=8192"),
        "{err}"
    );
}

fn read_opt(p: &Path) -> String {
    fs::read_to_string(p).unwrap_or_default()
}

// ------------------------------------------------------------------------------------------------ 3 read loop

// R4 3 (run.rs main loop): four writers keep run's pipe as full as they can. The deadline must still
// end the command: (None, ""). On macOS a pipe holds at most one read (64 KB), so today's code also meets an
// empty read after the deadline; the test guards the fixed loop and cannot show the defect here. Each writer stops
// after 250 MB, so the memory stays bounded even where the deadline is not checked. The stream must outlast every
// deadline: on an idle Linux host 4 x 25 MB went through a pipe in 12-19 ms, inside the deadlines, and the command
// then ended with rc 0 (a correct result, but not the case this test is for). 4 x 250 MB takes far longer than
// the longest deadline. Several short deadlines, so that one of them falls inside the stream of data.
#[test]
fn r4_3_run_times_out_while_data_flows() {
    let script = "for i in 1 2 3 4; do (yes | head -c 250000000) & done; wait";
    for timeout in [0.015, 0.02, 0.025, 0.03, 0.04, 0.05] {
        let t0 = Instant::now();
        let (rc, out) = mm_read::run(&v(&["/bin/sh", "-c", script]), timeout, None);
        let took = t0.elapsed();
        assert_eq!(
            (rc, out.len()),
            (None, 0),
            "timeout {timeout}: a command still writing at its deadline is a time out (took {took:?})"
        );
    }
}

// R4 3 (run.rs drain loop): the command is silent until after the deadline (so the main loop times out), then
// `cat /dev/zero` writers (outside the killed shell) flood the pipe. The drain after the kill must stop at its 5 s
// grace. A watchdog ends the writers after 15 s, so a drain that never checks its clock fails instead of spinning.
// As above, the macOS pipe size makes an empty read likely, so this guards the fixed drain.
#[test]
fn r4_3_run_drain_stops_at_its_grace_while_data_flows() {
    let td = TempDir::new("r4_3_drain");
    let pids = td.path.join("pids");
    let _cleanup = KillListed(pids.clone());
    let one = format!(
        "(sleep 0.3; exec cat /dev/zero) & echo $! >> '{}'; ",
        s(&pids)
    );
    let script = format!("{}wait", one.repeat(2));
    let (tx, rx) = mpsc::channel();
    let argv = v(&["/bin/sh", "-c", &script]);
    let worker = std::thread::spawn(move || {
        let t0 = Instant::now();
        let r = mm_read::run(&argv, 0.1, None);
        let _ = tx.send((r, t0.elapsed()));
    });
    let got = rx.recv_timeout(Duration::from_secs(15));
    kill_listed(&pids);
    let late = got.is_err();
    let ((rc, out), took) = match got {
        Ok(r) => r,
        Err(_) => rx.recv_timeout(Duration::from_secs(10)).unwrap(),
    };
    worker.join().unwrap();
    assert!(!late, "the drain ran past its 5 s grace until the watchdog");
    assert_eq!((rc, out.as_str()), (None, ""));
    assert!(took < Duration::from_secs(10), "{took:?}");
}

// ------------------------------------------------------------------------------------------------ 4 jobs runner

// R4 4 (outside.rs run_capture, its own runner): the direct child exits at once with rc 0, but a background
// `sleep 60` keeps the output pipes open. Python's communicate(timeout=1) times out: KEEP with rc=None, not RAN.
#[test]
fn r4_4_command_per_dir_times_out_on_a_held_pipe() {
    let td = TempData::new("r4_4_command_per_dir");
    let tmp = td.root.join("t");
    let d1 = make(&tmp.join("c1"));
    let pids = td.root.join("pids");
    let _cleanup = KillListed(pids.clone());
    let script = format!("sleep 60 & echo $! >> '{}'; printf done; exit 0", s(&pids));
    let rule = json!({"id": "S7", "type": "command_per_dir", "dirs": [s(&d1)],
                      "argv": ["/bin/sh", "-c", script], "timeout_s": 1});
    let st = base_settings(&[("deletes.lsof_timeout_s", json!(60))]);
    let cfg = json!({"rules": [rule], "cleanup": [], "forbidden_parts": [".records", ".ssh"],
                     "protected_roots": []});
    let t = s(&tmp);
    let lv = json!({"names": [], "suffixes": [], "path_regexes": []});
    let t0 = Instant::now();
    let run = jobs::run_all(RunArgs {
        s: &st,
        cfg: &cfg,
        extra: &[("t", &t), ("user_tmp", &t)],
        data: &td.data,
        enabled: true,
        procs: Box::new(|| Some(vec![])),
        live_spec: &lv,
        mid: "m1",
    });
    let took = t0.elapsed();
    let lines = run.lines;
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("KEEP rule=S7"),
        "a held pipe at the deadline is a time out: {lines:?}"
    );
    assert!(lines[0].contains("rc=None"), "{lines:?}");
    assert!(
        lines[0].contains("timed out after 1 seconds") || lines[0].contains("Command '"),
        "{lines:?}"
    );
    assert!(took < Duration::from_secs(20), "{took:?}");
}

// R4 4: the env overlay of a command_per_dir rule reaches the child through mm-read's runner, on top of the
// inherited environment and mm-base's overrides (MM_DATA here); the rule's value wins over an inherited one.
#[test]
fn r4_4_command_per_dir_env_overlay_reaches_the_child() {
    let td = TempData::new("r4_4_env_overlay");
    let tmp = td.root.join("t");
    let d1 = make(&tmp.join("c1"));
    let script = format!(
        "[ \"$MM_DATA\" = '{}' ] && d=data-ok || d=data-missing; printf '%s %s %s' \"$MM_R4_V\" \"$HOME\" \"$d\"",
        s(&td.data)
    );
    let rule = json!({"id": "S7", "type": "command_per_dir", "dirs": [s(&d1)],
                      "argv": ["/bin/sh", "-c", script], "env": {"MM_R4_V": "v1", "HOME": "/r4-home"},
                      "timeout_s": 30});
    let st = base_settings(&[("deletes.lsof_timeout_s", json!(60))]);
    let cfg = json!({"rules": [rule], "cleanup": [], "forbidden_parts": [".records", ".ssh"],
                     "protected_roots": []});
    let t = s(&tmp);
    let lv = json!({"names": [], "suffixes": [], "path_regexes": []});
    let lines = jobs::run_all(RunArgs {
        s: &st,
        cfg: &cfg,
        extra: &[("t", &t), ("user_tmp", &t)],
        data: &td.data,
        enabled: true,
        procs: Box::new(|| Some(vec![])),
        live_spec: &lv,
        mid: "m1",
    })
    .lines;
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("RAN rule=S7"), "{lines:?}");
    assert!(
        lines[0].contains("/bin/sh: v1 /r4-home data-ok"),
        "the overlay and the overrides reach the child: {lines:?}"
    );
}

/// Program source text of a file: its lines up to an inline `#[cfg(test)]` module, comment lines left out.
fn program_lines(path: &Path) -> Vec<(usize, String)> {
    let text = fs::read_to_string(path).unwrap();
    let mut out = Vec::new();
    let mut lines = text.lines().enumerate().peekable();
    while let Some((i, l)) = lines.next() {
        let tl = l.trim_start();
        if tl.starts_with("#[cfg(test)]")
            && lines
                .peek()
                .is_some_and(|(_, n)| n.trim_start().starts_with("mod "))
        {
            break;
        }
        if tl.starts_with("//") {
            continue;
        }
        out.push((i + 1, l.to_string()));
    }
    out
}

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            rs_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

// R4 4 (amended 20:5x): only mm-read starts child processes (run, run_capture, run_capture_env, run_bounded, with
// mm-sys's spawn primitive below it). The approved exceptions are exactly 4 places, each with one spawn: the trim's
// background job (mm-super trim.rs), the drill's memory holder (mm-jobs drill.rs), ioreg inside the outer bounded
// worker's group (mm-storage-collect io_darwin.rs) and the streaming `log stream` reader (mm-super kernel.rs).
// mm-export tailscale.rs replaces the process with ssh (exec, no child) and is listed apart. mm-jobs outside.rs has
// no runner of its own any more; the jobs runner (delete.rs capture_text) uses mm_read::run_capture_env.
#[test]
fn r4_4_no_program_file_outside_mm_read_spawns() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let allowed = [
        "mm-jobs/src/drill.rs",
        "mm-super/src/kernel.rs",
        "mm-super/src/trim.rs",
        "mm-storage-collect/src/io_darwin.rs",
    ];
    let exec_only = ["mm-export/src/tailscale.rs"];
    let spawn_words = [
        ".spawn()",
        ".output()",
        ".status()",
        "spawn_new_session(",
        "posix_spawn",
        "fork(",
    ];
    let mut names: Vec<String> = fs::read_dir(&crates)
        .unwrap()
        .flatten()
        .filter(|e| e.path().join("src").is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let mut spawns: Vec<(String, usize, String)> = Vec::new();
    let mut execs: Vec<String> = Vec::new();
    for name in &names {
        // mm-read is the runner, mm-sys its spawn primitive; the test crates start fixtures
        if name == "mm-read" || name == "mm-sys" || name.starts_with("mm-tests-") {
            continue;
        }
        let mut files = Vec::new();
        rs_files(&crates.join(name).join("src"), &mut files);
        for f in files {
            let rel = f
                .strip_prefix(&crates)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            for (n, l) in program_lines(&f) {
                if spawn_words.iter().any(|w| l.contains(w)) {
                    spawns.push((rel.clone(), n, l.trim().to_string()));
                }
                if l.contains(".exec()") {
                    execs.push(rel.clone());
                }
            }
        }
    }
    let outside: Vec<_> = spawns
        .iter()
        .filter(|(f, _, _)| !allowed.contains(&f.as_str()))
        .collect();
    assert!(
        outside.is_empty(),
        "spawns outside mm-read and the 4 approved places: {outside:#?}"
    );
    for a in allowed {
        let n = spawns.iter().filter(|(f, _, _)| f == a).count();
        assert_eq!(n, 1, "{a}: exactly one approved spawn: {spawns:#?}");
    }
    execs.dedup();
    assert_eq!(
        execs, exec_only,
        "exec (process replacement) only for the ssh tunnel"
    );
    let src = |f: &str| -> String {
        program_lines(&crates.join(f))
            .into_iter()
            .map(|(_, l)| l + "\n")
            .collect()
    };
    let outside = src("mm-jobs/src/outside.rs");
    assert!(
        !outside.contains("Command::new") && !outside.contains("fn run_capture"),
        "outside.rs has no runner of its own"
    );
    assert!(
        src("mm-jobs/src/delete.rs").contains("mm_read::run_capture_env("),
        "the jobs runner (delete.rs capture_text) uses mm_read::run_capture_env"
    );
}

// ------------------------------------------------------------------------------------------------ 6 panics

const ENV_CHILD: &str = "MM_R4_ENV_CHILD";

// R4 6 (outside.rs System::run): std::env::vars() panics on a non-UTF-8 entry. The test runs itself again with
// such an entry (a value and a name) and asks System::run for a command with an environment overlay. The child
// must get the raw value and the raw name.
#[test]
fn r4_6_system_run_keeps_a_non_utf8_environment() {
    use std::os::unix::ffi::OsStrExt;
    if std::env::var_os(ENV_CHILD).is_some() {
        let cmd = "printf %s \"$MM_R4_RAW\" | od -An -tx1; env | LC_ALL=C grep -c '^MM_R4_K'";
        let (rc, out) = mm_jobs::SYSTEM.run(
            // bash, not sh: dash (Ubuntu /bin/sh) drops an environment name that is not a shell identifier.
            &v(&["/bin/bash", "-c", cmd]),
            10.0,
            &[("MM_R4_OVERLAY".to_string(), "1".to_string())],
        );
        println!(
            "R4-RESULT rc={rc:?} out={}",
            out.split_whitespace().collect::<Vec<_>>().join(" ")
        );
        return;
    }
    let p = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "r4_6_system_run_keeps_a_non_utf8_environment",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(ENV_CHILD, "1")
        .env("MM_R4_RAW", std::ffi::OsStr::from_bytes(b"a\xffb"))
        .env(std::ffi::OsStr::from_bytes(b"MM_R4_K\xfe"), "x")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&p.stdout);
    let err = String::from_utf8_lossy(&p.stderr);
    assert!(p.status.success(), "the child panicked: {out}\n{err}");
    assert!(
        out.contains("R4-RESULT rc=Some(0) out=61 ff 62 1"),
        "{out}\n{err}"
    );
}

// R4 6 (drill.rs fill): a step of 9223372036854775807 MB overflows the capacity. A clear error, no panic.
#[test]
fn r4_6_drill_child_refuses_a_huge_step() {
    for step in ["9223372036854775807", "17592186044416"] {
        let input = std::io::Cursor::new(format!("{step}\n"));
        let mut out = Vec::new();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            mm_jobs::drill::child_main(input, &mut out)
        }));
        match r {
            Ok(res) => assert!(res.is_err(), "{step}: an error, not a fill"),
            Err(_) => panic!("{step}: child_main panicked"),
        }
        assert!(out.is_empty(), "{step}: no MB held line");
    }
    assert!(mm_jobs::drill::fill(usize::MAX).is_err());
    assert!(mm_jobs::drill::fill(usize::MAX / mm_jobs::drill::MB + 1).is_err());
}

// R4 6 (cachetrim.rs): `--poll inf` reached Duration::from_secs_f64 and panicked. A non-finite or non-positive
// interval is a usage error (exit 2, as Python's argument errors) before the wait loop, and nothing is deleted.
#[test]
fn r4_6_cachetrim_refuses_a_bad_poll() {
    let td = TempData::new("r4_6_cachetrim_poll");
    let c = go_cache(&td.root);
    let log = td.data.join("deletes.log");
    let live = r#"{"names": ["mm-r4-no-such-tool"], "suffixes": [], "path_regexes": []}"#;
    for poll in ["inf", "-inf", "nan", "0", "-1", "1e400"] {
        let (rc, out, err, slept) =
            cachetrim(&trim_argv(&c, &log, live, &[&format!("--poll={poll}")]));
        assert_eq!(rc, 2, "--poll {poll}: out={out} err={err}");
        assert!(!err.trim().is_empty(), "--poll {poll}: an error text");
        assert!(slept.is_empty(), "--poll {poll}: {slept:?}");
        assert_eq!(
            names(&c.join("0a")),
            ["old-a", "old-b", "young"],
            "--poll {poll}: nothing deleted"
        );
    }
    let (rc, out, err, _) = cachetrim(&trim_argv(&c, &log, live, &["--poll", "0.2"]));
    assert_eq!(
        (rc, out.trim()),
        (0, "trimmed entries=2 bytes=8192"),
        "{err}"
    );
}
