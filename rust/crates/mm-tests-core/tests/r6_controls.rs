// SPDX-License-Identifier: Apache-2.0
//! Live-risk control files, CLI validation, and OFF text from test_live_risks{,_review}.py.
#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::arithmetic_side_effects
)]

#[path = "../../mm-tests-jobs/tests/support/r6_cli.rs"]
mod cli;
use mm_tests_parity::{
    api::{
        alerts,
        sup::{Opts, Supervisor, TestClock},
    },
    *,
};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

fn mm(td: &TempData, args: &[&str]) -> (i32, String) {
    cli::run(env!("CARGO_BIN_EXE_mm-r6-core-fixture"), &td.data, args)
}

fn status(td: &TempData) -> Value {
    let (_, out) = mm(td, &["status", "--json"]);
    serde_json::from_str(&out).unwrap()
}

#[test]
fn status_missing_and_good_guards_keep_the_original_no_status_result() {
    let td = temp_data("r6-status");
    for flag in ["off", "safe"] {
        let path = td.data.join(format!("{flag}.json"));
        for value in [true, false] {
            write_json(
                &path,
                &json!({(flag):value, "broken":"untrusted", "reason":"fixture"}),
            );
            assert_eq!(
                status(&td),
                json!({"error":"E_NO_STATUS","state":"UNKNOWN"})
            );
        }
        fs::remove_file(path).unwrap();
    }
    assert_eq!(
        mm(&td, &["status"]),
        (
            3,
            format!(
                "E_NO_STATUS no status.json in {}; fix: mm start (or mm install)\n",
                td.data.display()
            )
        )
    );
}

#[test]
fn status_without_a_snapshot_reads_each_control_and_preserves_its_bytes() {
    let td = temp_data("r6-shapes");
    for flag in ["off", "safe"] {
        let name = format!("{flag}.json");
        let p = td.data.join(&name);
        let mut cases = vec![(String::from("{}"), format!("no {flag} flag"))];
        for doc in ["[]", "null", "1", "true", r#""text""#] {
            cases.push((doc.to_owned(), "not a JSON object".into()));
        }
        for v in [
            json!(0),
            json!(1),
            json!("false"),
            json!("yes"),
            json!(null),
            json!([]),
            json!({}),
        ] {
            cases.push((
                json!({(flag):v,"broken":"untrusted"}).to_string(),
                format!("{flag} is not true or false"),
            ));
        }
        for doc in ["{", ""] {
            cases.push((doc.into(), "cannot be read (JSONDecodeError)".into()));
        }
        for (doc, why) in cases {
            write(&p, &doc);
            let problem = format!("{name}: {why}");
            assert_eq!(status(&td)["broken"], json!([problem]), "{doc}");
            let (rc, out) = mm(&td, &["status"]);
            assert_eq!(rc, 3);
            assert!(
                out.starts_with("E_NO_STATUS ")
                    && out.contains(&problem)
                    && out.lines().count() <= 5,
                "{out}"
            );
            assert_eq!(fs::read(&p).unwrap(), doc.as_bytes());
        }
        fs::remove_file(&p).unwrap();
    }
}

#[test]
fn dangling_and_unreadable_controls_are_distinguished_from_absence() {
    let td = temp_data("r6-unreadable");
    for flag in ["off", "safe"] {
        let name = format!("{flag}.json");
        let path = td.data.join(&name);
        symlink(td.root.join("absent"), &path).unwrap();
        assert_eq!(
            status(&td)["broken"],
            json!([format!("{name}: a dangling link")])
        );
        fs::remove_file(&path).unwrap();
        write(&path, "{}");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&path).is_err() {
            assert_eq!(
                status(&td)["broken"],
                json!([format!("{name}: cannot be read (PermissionError)")])
            );
        }
        fs::remove_file(&path).unwrap();
    }
}

fn supervisor(td: &TempData, clock: &TestClock) -> Supervisor {
    td.queue_dir(13);
    Supervisor::new(
        &td.profile(),
        Opts {
            clock: Some(clock.clone()),
            boot: Some(json!({"boot_time":1000,"panics":[],"missing_jobs":[]})),
            disk_free_gb: Some(200.0),
            sampler: Some(Box::new(|now| sample_of(&[], now))),
            ..Opts::default()
        },
    )
}

#[test]
fn broken_alert_raises_once_explains_and_clears_after_repair_or_removal() {
    for (name, flag) in [("off.json", "off"), ("safe.json", "safe")] {
        for repair in [true, false] {
            let td = temp_data("r6-alert");
            let clock = TestClock::new(1_800_000_000.0);
            let path = td.data.join(name);
            write(&path, "[]");
            let mut sup = supervisor(&td, &clock);
            let key = format!("CONTROL_FILE_BROKEN:{name}");
            for _ in 0..2 {
                sup.tick();
                clock.add(1.0);
            }
            let state = || read_json(&td.data.join("alerts-state.json"));
            let a = state()["active"][&key].clone();
            let text = format!(
                "{name}: not a JSON object; automatic actions stay off until the file is good again or removed (mm on removes it)"
            );
            assert_eq!(a["text"], text);
            assert_eq!(a["name"], "CONTROL_FILE_BROKEN");
            assert_eq!(a["level"], "ACTION");
            assert_eq!(a["command"], "mm on");
            assert_eq!(
                td.pushed()
                    .iter()
                    .filter(|p| p["key"] == key && p["level"] == "ACTION")
                    .count(),
                1
            );
            let (rc, explain) = mm(&td, &["explain", &key]);
            assert_eq!(rc, 0, "{explain}");
            assert!(explain.contains(&text), "{explain}");
            if repair {
                write_json(&path, &json!({(flag):false}));
            } else {
                fs::remove_file(&path).unwrap();
            }
            sup.tick();
            clock.add(td.s().num("repeat.clear_after_minutes").unwrap() * 60.0 + 5.0);
            sup.tick();
            assert!(state()["active"][key].is_null());
        }
    }
}

#[test]
fn status_lists_all_problems_in_order_with_or_without_a_snapshot() {
    let td = temp_data("r6-all");
    let clock = TestClock::new(1_800_000_000.0);
    for (name, body) in [
        ("off.json", "[]"),
        ("safe.json", "{}"),
        ("state/paused.json", "[]"),
    ] {
        write(&td.data.join(name), body);
    }
    let problems = json!([
        "off.json: not a JSON object",
        "safe.json: no safe flag",
        "state/paused.json: not a JSON object"
    ]);
    assert_eq!(status(&td)["broken"], problems);
    supervisor(&td, &clock).tick();
    assert_eq!(status(&td)["broken"], problems);
    let (_, out) = mm(&td, &["status"]);
    assert!(out.lines().any(|l| l==r#"broken="off.json: not a JSON object; safe.json: no safe flag; state/paused.json: not a JSON object""#),"{out}");
    assert!(out.lines().count() <= 5);
}

#[test]
fn on_clears_malformed_guards_and_refuses_directories() {
    for name in ["off.json", "safe.json"] {
        let td = temp_data("r6-on");
        let path = td.data.join(name);
        for body in ["[1]", "{"] {
            write(&path, body);
            let (rc, out) = mm(&td, &["on"]);
            assert_eq!(rc, 0, "{out}");
            assert!(!path.exists());
        }
        fs::create_dir(&path).unwrap();
        write(&path.join("keep"), "private fixture");
        let starts = td.data.join("state/starts.json");
        write(&starts, "[1, 2, 3]");
        for args in [&["on"][..], &["restart", "--clear-safe"][..]] {
            if args[0] == "restart" && name == "off.json" {
                continue;
            }
            let (rc, out) = mm(&td, args);
            assert_eq!(rc, 2, "{out}");
            assert!(
                out.starts_with(&format!("E_CLEAR {name} was not removed")),
                "{out}"
            );
            assert_eq!(read(&path.join("keep")), "private fixture");
            if name == "safe.json" {
                assert_eq!(read(&starts), "[1, 2, 3]");
            }
        }
    }
}

#[test]
fn off_alert_formats_non_string_reasons_then_truncates_to_sixty_characters() {
    for (v, text) in [
        (json!(5), "5".into()),
        (json!(true), "True".into()),
        (json!(["x"]), "['x']".into()),
        (json!({"a":1}), "{'a': 1}".into()),
        (Value::Null, String::new()),
        (json!(["é".repeat(100)]), format!("['{}", "é".repeat(58))),
    ] {
        let td = temp_data("r6-off-text");
        let conds = alerts::evaluate(
            &json!({"off":{"off":true,"since":"x","reason":v}}),
            &td.s(),
            1_800_000_000.0,
        );
        let a = conds.iter().find(|a| a["name"] == "OFF").unwrap();
        assert_eq!(
            a["text"],
            format!("automatic actions are off since x ({text}); readings and alerts go on")
        );
    }
}

#[test]
fn a_valid_guard_with_a_user_broken_field_does_not_raise_a_broken_file_alert() {
    for flag in ["safe", "off"] {
        let td = temp_data("r6-user-fields");
        td.write_settings(&[
            ("mode.observe", json!(false)),
            ("mode.slot_writes", json!("test")),
            ("mode.slots_file", json!(s(&td.root.join("slots")))),
        ]);
        write(&td.root.join("slots"), "13\n");
        write_json(
            &td.data.join(format!("{flag}.json")),
            &json!({(flag):true,"broken":"user text","reason":"fixture","since":1,"slot_write":null}),
        );
        let clock = TestClock::new(1_800_000_000.0);
        supervisor(&td, &clock).tick();
        assert_eq!(status(&td)["mode"], flag);
        assert!(status(&td).get("broken").is_none());
        let active = read_json(&td.data.join("alerts-state.json"))["active"].clone();
        assert!(active[format!("CONTROL_FILE_BROKEN:{flag}.json")].is_null());
        assert!(active[if flag == "safe" { "SAFE_MODE" } else { "OFF" }].is_object());
        if flag == "safe" {
            assert_eq!(read(&td.root.join("slots")).trim(), "5");
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn restart_clear_safe_recovers_with_a_fake_service_and_heartbeat() {
    for doc in ["[]", "{"] {
        let td = temp_data("r6-restart");
        let fake = script(
            &td.root.join("launchctl"),
            r#"#!/bin/sh
if [ "$1" = bootstrap ]; then
  echo '{"time":4102444800,"state":"GREEN","heartbeat":{"pid":4343,"tick":1}}' > "$MM_DATA/status.json"
fi
exit 0
"#,
        );
        mm_base::paths::set_env("MM_LAUNCHCTL", &s(&fake));
        write(&td.data.join("safe.json"), doc);
        let (rc, out) = mm(&td, &["restart", "--clear-safe"]);
        assert_eq!((rc, out.trim()), (0, "restart=ok pid=4343 safe=cleared"));
        assert!(!td.data.join("safe.json").exists());
    }
}

#[test]
fn broken_guards_leave_the_launch_gate_open() {
    let td = temp_data("r6-gate");
    let now = 1_800_000_000.0;
    let s = base_settings(&[("launch_gate.enabled", json!(true))]);
    write_json(
        &td.data.join("status.json"),
        &json!({"time":now,"state":"RED","red_since":now-10.0,"reasons":["free 30%"]}),
    );
    let gate = || {
        mm_tests_jobs::api::adapters::gate_decision(
            &json!({"tool_name":"Agent"}),
            &s,
            now,
            &json!({"launch_tools":["Agent"]}),
        )
    };
    assert!(gate().is_some_and(|reason| reason.starts_with("E_GATE_RED")));
    for name in ["off.json", "safe.json"] {
        for shape in ["[]", "{}", "{"] {
            write(&td.data.join(name), shape);
            assert_eq!(gate(), None, "{name} {shape}");
            fs::remove_file(td.data.join(name)).unwrap();
        }
    }
}

#[test]
fn safe_trip_and_slot_annotation_preserve_a_broken_safe_record() {
    let td = temp_data("r6-safe-trip");
    let p = td.data.join("safe.json");
    let body = r#"{"safe": "yes"}"#;
    write(&p, body);
    api::recover::enter_safe("fixture", 1_800_000_000.0);
    assert_eq!(read(&p), body);
    mm_tests_jobs::api::jobs::mark_safe_slot_write("SET 8 -> 5");
    assert_eq!(read(&p), body);
    assert!(
        read(&td.data.join("state/recovery.log"))
            .contains("safe.json: safe is not true or false is kept as it is")
    );
}

#[test]
fn failed_guard_removal_preserves_an_empty_directory_and_reports_a_partial_clear() {
    let td = temp_data("r6-removal");
    let off = td.data.join("off.json");
    fs::create_dir(&off).unwrap();
    write(
        &td.data.join("safe.json"),
        r#"{"safe":true,"reason":"fixture"}"#,
    );
    let (rc, out) = mm(&td, &["on"]);
    assert_eq!(rc, 2, "{out}");
    assert!(
        out.contains("actions stay off; safe mode was cleared;"),
        "{out}"
    );
    assert!(off.is_dir());
    assert!(!td.data.join("safe.json").exists());
}

fn review_dangling_status_and_alert(flag: &str) {
    let td = temp_data("r6-dangling");
    let name = format!("{flag}.json");
    let problem = format!("{name}: a dangling link");
    let missing = td.root.join("missing");
    let path = td.data.join(&name);
    symlink(&missing, &path).unwrap();
    let clock = TestClock::new(1_800_000_000.0);
    supervisor(&td, &clock).tick();
    let record = status(&td);
    assert_eq!(record["broken"], json!([problem]));
    assert_eq!(record["mode"], flag);
    let a = &read_json(&td.data.join("alerts-state.json"))["active"]
        [format!("CONTROL_FILE_BROKEN:{name}")];
    assert_eq!(a["name"], "CONTROL_FILE_BROKEN");
    assert_eq!(a["level"], "ACTION");
    assert!(a["text"].as_str().unwrap().starts_with(&problem));
    assert!(path.is_symlink() && !missing.exists());
}

#[test]
fn review_dangling_off_is_broken_in_status_and_alerts() {
    review_dangling_status_and_alert("off");
}

#[test]
fn review_dangling_safe_is_broken_in_status_and_alerts() {
    review_dangling_status_and_alert("safe");
}

fn review_hook(name: &str) {
    let td = temp_data("r6-hook");
    let now = 1_800_000_000;
    td.write_settings(&[
        ("launch_gate.enabled", json!(true)),
        ("mode.observe", json!(false)),
    ]);
    write_json(
        &td.data.join("status.json"),
        &json!({"time":now,"state":"RED","red_since":now-10,"reasons":["fixture"]}),
    );
    let input = td.root.join("event.json");
    write_json(
        &input,
        &json!({"hook_event_name":"PreToolUse","tool_name":"Agent"}),
    );
    let hook = || {
        let output = cli::command(env!("CARGO_BIN_EXE_mm-r6-core-fixture"), &td.data)
            .args(["hook", "--event", "PreToolUse"])
            .env("MM_NOW", now.to_string())
            .stdin(fs::File::open(&input).unwrap())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stderr.is_empty(), "{:?}", output.stderr);
        output.stdout
    };
    let baseline: Value = serde_json::from_slice(&hook()).unwrap();
    assert_eq!(baseline["hookSpecificOutput"]["permissionDecision"], "deny");
    symlink(td.root.join("missing"), td.data.join(name)).unwrap();
    assert!(
        hook().is_empty(),
        "Python emits no decision when {name} is a dangling link"
    );
}

#[test]
fn review_hook_opens_for_a_dangling_off_guard() {
    review_hook("off.json");
}

#[test]
fn review_hook_opens_for_a_dangling_safe_guard() {
    review_hook("safe.json");
}
