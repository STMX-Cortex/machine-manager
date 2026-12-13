// SPDX-License-Identifier: Apache-2.0
//! Paused record, supervisor, watchdog and owner command cases from test_live_risks{,_review}.py.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

#[path = "support/r6_cli.rs"]
mod cli;
use mm_jobs::recover;
use mm_tests_jobs::{
    api::{
        jobs,
        supervisor::{Opts, Supervisor},
    },
    *,
};
use serde_json::{Map, Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

const NOW: u64 = 1_800_000_000;
const PROBLEM: &str = "state/paused.json: not a JSON object";
const ENTRY: &str = "state/paused.json: an entry is not pid -> start time";
const GUIDE: &str = "; no new pause, and no pid is continued from it: processes it listed may still be stopped; inspect the file, continue them by hand (kill -CONT PID), then remove it";

fn fixture() -> TempData {
    let td = TempData::new("r6-paused");
    let fake = script(&td.root.join("launchctl"), "#!/bin/sh\nexit 0\n");
    mm_base::paths::set_env("MM_LAUNCHCTL", &s(&fake));
    mm_base::paths::set_env("MM_CODE", &s(&code_dir()));
    td.queue_dir(5);
    td
}
fn mm(td: &TempData, args: &[&str]) -> (i32, String) {
    cli::run(env!("CARGO_BIN_EXE_mm-r6-jobs-fixture"), &td.data, args)
}
fn active(td: &TempData, key: &str) -> Value {
    read_json(&td.data.join("alerts-state.json"))["active"][key].clone()
}

#[test]
fn good_records_include_the_largest_pid_and_missing_means_empty() {
    let td = fixture();
    assert!(recover::read_paused().unwrap().is_empty());
    for record in [
        json!({}),
        json!({"123":"birth"}),
        json!({"2147483647":"boot:1"}),
    ] {
        write_json(&td.data.join("state/paused.json"), &record);
        assert_eq!(json!(recover::read_paused().unwrap()), record);
    }
}

#[test]
fn add_and_drop_refuse_each_broken_file_without_rewriting_a_byte() {
    let td = fixture();
    let path = td.data.join("state/paused.json");
    let mut cases = vec![
        "".into(),
        "{".into(),
        " [] \n".into(),
        "null".into(),
        "5".into(),
        r#""x""#.into(),
    ];
    for key in [
        "0",
        "-1",
        "001",
        " 12",
        "abc",
        "2147483648",
        "9999999999",
        "12345678901",
    ] {
        cases.push(json!({(key):"identity"}).to_string());
    }
    for val in [json!(5), json!(""), json!(null), json!(["birth"])] {
        cases.push(json!({"123":val}).to_string());
    }
    for doc in cases {
        write(&path, &doc);
        let _ = recover::add_paused(json!({"123":"fixture"}).as_object().unwrap());
        assert_eq!(fs::read(&path).unwrap(), doc.as_bytes(), "add on {doc:?}");
        let _ = recover::drop_paused(&["123".to_string()]);
        assert_eq!(fs::read(&path).unwrap(), doc.as_bytes(), "drop on {doc:?}");
    }
}

#[test]
fn dangling_link_and_unreadable_record_remain_intact() {
    let td = fixture();
    let path = td.data.join("state/paused.json");
    let missing = td.root.join("missing");
    symlink(&missing, &path).unwrap();
    let _ = recover::add_paused(&Map::new());
    assert!(path.is_symlink());
    assert!(!missing.exists());
    assert_eq!(
        serde_json::from_str::<Value>(&mm(&td, &["status", "--json"]).1).unwrap()["broken"],
        json!(["state/paused.json: a dangling link"])
    );
    fs::remove_file(&path).unwrap();
    write(&path, " [ ] ");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&path).is_err() {
        let _ = recover::add_paused(&Map::new());
        let (_, out) = mm(&td, &["status", "--json"]);
        assert_eq!(
            serde_json::from_str::<Value>(&out).unwrap()["broken"],
            json!(["state/paused.json: cannot be read (PermissionError)"])
        );
    }
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(read(&path), " [ ] ");
}

#[test]
fn resume_never_continues_a_child_named_in_a_partly_invalid_record() {
    let td = fixture();
    let mut kids = Kids::default();
    let good = kids.sleeper();
    let bad = kids.sleeper();
    let identity = jobs::start_time(good).unwrap();
    stop(good);
    let doc = json!({(good.to_string()):identity,(bad.to_string()):[]}).to_string();
    let path = td.data.join("state/paused.json");
    write(&path, &doc);
    let (rc, out) = mm(&td, &["recover-paused"]);
    assert_eq!(
        (rc, out.trim()),
        (1, format!(r#"resumed="" broken="{ENTRY}""#).as_str())
    );
    assert!(stopped(good));
    assert_eq!(read(&path), doc);
}

#[test]
fn legacy_record_can_resume_only_its_own_child() {
    let td = fixture();
    let mut kids = Kids::default();
    let pid = kids.sleeper();
    let birth = jobs::start_time(pid).unwrap();
    stop(pid);
    let path = td.data.join("state/paused.json");
    write(&path, "[ ]");
    let legacy = json!({(pid.to_string()):birth});
    let resumed = recover::resume_paused(
        &mm_jobs::SYSTEM,
        "fixture",
        Some(NOW as f64),
        legacy.as_object(),
    )
    .unwrap();
    assert_eq!(resumed, [i64::from(pid)]);
    assert_eq!(read(&path), "[ ]");
}

#[test]
fn recover_paused_explains_what_was_preserved() {
    let td = fixture();
    let path = td.data.join("state/paused.json");
    write(&path, "[]");
    let (rc, out) = mm(&td, &["recover-paused"]);
    assert_eq!(rc, 1, "{out}");
    assert_eq!(out.trim(), format!(r#"resumed="" broken="{PROBLEM}""#));
    assert_eq!(read(&path), "[]");
}

#[test]
fn rollback_names_the_broken_record_and_preserves_it() {
    let td = fixture();
    let path = td.data.join("state/paused.json");
    write(&path, "[]");
    let (rc, out) = mm(&td, &["rollback"]);
    assert_eq!(rc, 0, "{out}");
    assert!(out.lines().any(|l|l==format!(r#"paused_broken="{PROBLEM}" nothing continued from it; inspect it, kill -CONT the pids, remove it"#)),"{out}");
    assert_eq!(read(&path), "[]");
}

#[test]
fn supervisor_refuses_pauses_logs_each_problem_once_and_clears_its_alert() {
    let td = fixture();
    let slot = td.root.join("fixture-slots");
    write(&slot, "5\n");
    td.write_settings(&[
        ("mode.observe", json!(false)),
        ("mode.slot_writes", json!("test")),
        ("mode.slots_file", json!(s(&slot))),
        ("pause_newest_call.enabled", json!(true)),
    ]);
    let path = td.data.join("state/paused.json");
    write(&path, "[]");
    let time = Arc::new(AtomicU64::new(NOW));
    let clock = time.clone();
    let mut sup = Supervisor::new(
        &td.profile(),
        Opts {
            clock: Some(Box::new(move || clock.load(Ordering::Relaxed) as f64)),
            sampler: Some(Box::new(|t| sample_of(&[("pressure", json!(4))], t))),
            boot: Some(Box::new(
                || json!({"boot_time":1000,"panics":[],"missing_jobs":[]}),
            )),
            disk_free_gb: Some(200.0),
            ..Opts::default()
        },
    );
    for _ in 0..3 {
        sup.tick();
        time.fetch_add(1, Ordering::Relaxed);
    }
    let a = active(&td, "PAUSED_FILE_BROKEN");
    assert_eq!(a["name"], "PAUSED_FILE_BROKEN");
    assert_eq!(a["level"], "ACTION");
    assert_eq!(a["command"], "mm explain PAUSED_FILE_BROKEN");
    assert_eq!(a["text"], format!("{PROBLEM}{GUIDE}"));
    assert_eq!(mm(&td, &["explain", "PAUSED_FILE_BROKEN"]).0, 0);
    let log = || read(&td.data.join("state/decisions.log"));
    assert_eq!(
        log().matches(&format!("PAUSE-REFUSED {PROBLEM}")).count(),
        1
    );
    assert_eq!(read(&path), "[]");
    write(&path, "{");
    for _ in 0..2 {
        sup.tick();
        time.fetch_add(1, Ordering::Relaxed);
    }
    assert_eq!(
        log()
            .matches("PAUSE-REFUSED state/paused.json: cannot be read (JSONDecodeError)")
            .count(),
        1
    );
    assert_eq!(read(&path), "{");
    assert!(sup.signals_sent().is_empty());
    write(&path, "{}");
    sup.tick();
    time.fetch_add(3600, Ordering::Relaxed);
    sup.tick();
    assert!(active(&td, "PAUSED_FILE_BROKEN").is_null());
}

#[test]
fn watchdog_raises_only_on_resume_and_clears_on_repair_removal_or_health() {
    for end in ["repair", "remove", "healthy"] {
        let td = fixture();
        let path = td.data.join("state/paused.json");
        let st = td.data.join("status.json");
        let stopped_file = td.data.join("state/stopped.json");
        let check = |time: u64| {
            mm_super::watch::check(
                time as f64,
                &td.s(),
                &td.profile(),
                false,
                &mm_super::Deps::real(),
            )
            .unwrap()
        };
        write(&path, "[]");
        write_json(&st, &json!({"time":NOW,"state":"GREEN"}));
        assert!(!check(NOW).iter().any(|p| p.contains("paused.json")));
        assert!(active(&td, "WD:paused-file").is_null());
        if end == "repair" {
            write_json(&st, &json!({"time":NOW-3600,"state":"GREEN"}));
        } else {
            write(&stopped_file, "{}");
        }
        assert!(check(NOW).iter().any(|p| p == PROBLEM));
        let a = active(&td, "WD:paused-file");
        assert_eq!(a["name"], "PAUSED_FILE_BROKEN");
        assert_eq!(a["level"], "ACTION");
        assert_eq!(a["command"], "mm explain PAUSED_FILE_BROKEN");
        assert_eq!(a["text"], format!("{PROBLEM}{GUIDE}"));
        assert_eq!(read(&path), "[]");
        match end {
            "repair" => write(&path, "{}"),
            "remove" => fs::remove_file(&path).unwrap(),
            _ => fs::remove_file(&stopped_file).unwrap(),
        }
        for t in [NOW + 1, NOW + 3600] {
            if end == "healthy" {
                write_json(&st, &json!({"time":t,"state":"GREEN"}));
            }
            assert!(!check(t).iter().any(|p| p.contains("paused.json")));
        }
        assert!(active(&td, "WD:paused-file").is_null());
    }
}

#[test]
fn a_pause_eligible_fixture_call_stays_running_when_its_record_is_broken() {
    for broken in [false, true] {
        let mut case = holds::R1Pause::new("r6-eligible");
        let td = &case.p.b.td;
        let fake = script(&td.root.join("launchctl"), "#!/bin/sh\nexit 0\n");
        mm_base::paths::set_env("MM_LAUNCHCTL", &s(&fake));
        let pid = case.call();
        let tree = case.tree_of(pid);
        let path = case.p.b.td.data.join("state/paused.json");
        if broken {
            write(&path, "[]");
        }
        let mut sup = Supervisor::new(
            &case.p.b.td.profile(),
            Opts {
                sampler: Some(holds::critical()),
                boot: Some(Box::new(
                    || json!({"boot_time":1000,"panics":[],"missing_jobs":[]}),
                )),
                disk_free_gb: Some(200.0),
                ..Opts::default()
            },
        );
        sup.tick();
        sup.tick();
        if broken {
            assert!(sup.signals_sent().is_empty());
            case.assert_not_paused(&tree);
            assert_eq!(read(&path), "[]");
        } else {
            case.assert_paused_exactly(pid);
        }
    }
}

#[test]
fn valid_record_resumes_only_the_child_with_a_matching_start_time() {
    let td = fixture();
    let mut kids = Kids::default();
    let matching = kids.sleeper();
    let stale = kids.sleeper();
    stop(matching);
    stop(stale);
    let recorded = json!({
        (matching.to_string()): jobs::start_time(matching).unwrap(),
        (stale.to_string()): format!("stale {}", jobs::start_time(stale).unwrap()),
    });
    let path = td.data.join("state/paused.json");
    write_json(&path, &recorded);

    let resumed =
        recover::resume_paused(&mm_jobs::SYSTEM, "fixture", Some(NOW as f64), None).unwrap();
    assert_eq!(resumed, [i64::from(matching)]);
    assert!(!stopped(matching));
    assert!(stopped(stale));
    assert_eq!(read_json(&path), json!({}));
}
