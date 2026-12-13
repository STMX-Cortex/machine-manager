// SPDX-License-Identifier: Apache-2.0
//! Adapter behaviour with fakes only (tests/test_generic_pools.py, test_pools.py, test_queue*): a fake gh runner, a
//! temporary data folder (MM_DATA), small read scripts in that folder. No network, no real gh, no live mm.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use mm_adapters::ci_github::{self, GithubPool};
use mm_adapters::exec::Runner;
use mm_adapters::pool_generic::{GenericKind, GenericPool};
use mm_adapters::{queue_fifo, registry};
use mm_base::{MmError, Settings, paths};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The settings and MM_DATA are process-wide: one test at a time.
static ENV: Mutex<()> = Mutex::new(());

fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("mm-c9-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("state")).unwrap();
    d
}

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

fn base_settings() -> Settings {
    let dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../vectors/_settings/base.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(dir).unwrap()).unwrap();
    Settings::from_flat(obj(v)).unwrap()
}

/// gh answers by the words after the program: (prefix of argv[1..], rc, stdout).
#[derive(Debug)]
struct FakeGh(
    Vec<(Vec<&'static str>, Option<i32>, String)>,
    Mutex<Vec<Vec<String>>>,
);

impl Runner for FakeGh {
    fn run(&self, argv: &[String], _timeout: f64) -> (Option<i32>, String) {
        self.1.lock().unwrap().push(argv.to_vec());
        for (prefix, rc, out) in &self.0 {
            if argv.len() > prefix.len()
                && prefix.iter().zip(&argv[1..]).all(|(p, a)| a.starts_with(p))
            {
                return (*rc, out.clone());
            }
        }
        (Some(1), String::new())
    }
}

fn month_now() -> (f64, String) {
    let now = mm_base::time::now();
    (now, mm_adapters::pytime::gm_year_month(now).unwrap())
}

#[test]
fn github_pool_job_reads_parts_and_keeps_failures_apart() {
    let _g = ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let d = temp("gh");
    paths::set_env("MM_DATA", d.to_str().unwrap());
    let (now, month) = month_now();
    let started = jiff::Timestamp::from_second(now as i64 - 600)
        .unwrap()
        .to_string();
    let runs = json!([
        {"databaseId": 7, "status": "in_progress", "startedAt": started, "workflowName": "ci"},
        {"databaseId": 8, "status": "completed", "conclusion": "failure", "updatedAt": started,
         "workflowName": "ci", "headBranch": "main", "url": "u", "displayTitle": "t"},
        {"databaseId": 9, "status": "completed", "conclusion": "failure", "updatedAt": started,
         "workflowName": "probe-x", "headBranch": "main", "url": "u", "displayTitle": "t"}
    ]);
    let billing = format!(
        r#"{{"usageItems": [{{"date": "{month}-02T00:00:00Z", "product": "Actions", "sku": "Actions Linux", "quantity": 120, "grossAmount": 0, "netAmount": 0}}]}}"#
    );
    let gh = FakeGh(
        vec![
            (vec!["run", "list"], Some(0), runs.to_string()),
            (
                vec!["api", "repos/o/r/actions/runs/7/jobs"],
                Some(0),
                r#"{"jobs": []}"#.to_string(),
            ),
            (vec!["api", "/billing"], Some(0), billing),
        ],
        Mutex::new(Vec::new()),
    );
    let cfg = obj(
        json!({"adapter": "github-gh", "id": "gh1", "pool_id": "gh1", "_multi_pool": true, "repo": "o/r",
                         "billing_path": "/billing", "guard_argv": ["true"], "noise": [{"workflow_regex": "^probe"}]}),
    );
    let pool = GithubPool::new(&cfg).unwrap();
    let res = pool.job(&gh, now).unwrap();
    assert_eq!(res["errors"], json!({}));
    assert_eq!(res["runs"]["in_progress"], json!(1));
    assert_eq!(res["runs"]["longest_running_min"], json!(10));
    assert_eq!(
        res["runs"]["failed_1h"].as_array().unwrap().len(),
        1,
        "the noise run is left out"
    );
    assert_eq!(res["billing"]["minutes"], json!(120.0));
    // the cache round trip and the snapshot rules
    let cached = Value::Object(pool.load_cache().unwrap());
    assert!(ci_github::usable_snapshot(Some(&cached), Some(now)).is_some());
    let s = base_settings();
    let conds = pool
        .conditions(Some(&cached), &s, now, "the owner")
        .unwrap();
    assert!(conds.iter().any(
        |c| c.key == "POOL:gh1:GH_FAIL:8" && c.text.starts_with("pool gh1: GitHub run failed")
    ));
    assert!(conds.iter().all(|c| pool.owns(&c.key)));
    assert_eq!(pool.good_keys(Some(&cached)).len(), 3);
    let res_rec = pool.resources(Some(&cached), &s, now).unwrap();
    assert_eq!(res_rec[0]["id"], json!("gh1"));
    // a future snapshot is unusable; a failed billing read is that part's error only
    let mut future = cached.clone();
    future["time"] = json!(now + 60.0);
    assert!(ci_github::usable_snapshot(Some(&future), Some(now)).is_none());
    let gh2 = FakeGh(
        vec![(vec!["run", "list"], Some(0), "[]".into())],
        Mutex::new(Vec::new()),
    );
    let res2 = pool.job(&gh2, now).unwrap();
    assert_eq!(res2["errors"], json!({"billing": "gh api billing rc=1"}));
    assert_eq!(res2["runs"]["queued"], json!(0));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn watch_add_and_save_keep_new_notes() {
    let _g = ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let d = temp("watch");
    paths::set_env("MM_DATA", d.to_str().unwrap());
    let now = mm_base::time::now();
    assert!(ci_github::watch_add("12a", "x", now, None).is_err());
    ci_github::watch_add("12", "first", now, Some("p1")).unwrap();
    let mut snapshot = ci_github::watch_records(
        ci_github::cache_object(&ci_github::watch_file(Some("p1")).unwrap()).as_ref(),
    );
    ci_github::watch_add("12", "second", now, Some("p1")).unwrap();
    snapshot["12"]["status"] = json!("completed");
    snapshot["12"]["note"] = json!("stale note");
    ci_github::save_watch(&snapshot, Some("p1")).unwrap();
    let back = ci_github::cache_object(&ci_github::watch_file(Some("p1")).unwrap()).unwrap();
    assert_eq!(back["12"]["note"], json!("second"));
    assert_eq!(back["12"]["status"], json!("completed"));
    std::fs::remove_dir_all(&d).unwrap();
}

fn script(dir: &Path, name: &str, body: &str) -> String {
    let p = dir.join(name);
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p.to_string_lossy().into_owned()
}

#[test]
fn command_pool_caches_valid_state_and_fails_closed() {
    let _g = ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let d = temp("cmd");
    paths::set_env("MM_DATA", d.to_str().unwrap());
    let now = mm_base::time::now();
    let good = format!(
        r#"{{"schema_version": 1, "read_time": {now}, "state": "GREEN", "capacity": {{"unit": "credits", "total": 100, "left": 40}}, "load": {{"running": 1, "queued": 0}}}}"#
    );
    let cfg = |argv: Vec<String>| {
        obj(
            json!({"adapter": "command", "id": "w", "pool_id": "w", "unit": "credits", "reserve": 10, "job_cost": 2,
                   "job_costs": {"big": 30}, "start_argv": ["launch-worker", "--kind", "{kind}"],
                   "read_argv": argv, "timeout_s": 2, "max_bytes": 4096}),
        )
    };
    let ok = script(&d, "ok.sh", &format!("printf '%s' '{good}'"));
    let pool = GenericPool::new(&cfg(vec![ok]), GenericKind::Command).unwrap();
    let res = pool.job(now).unwrap();
    assert_eq!(res["error"], Value::Null);
    let req = obj(json!({"kind": "small", "shards": 1}));
    let c = pool.candidate(&req, now);
    assert_eq!(
        (c["capacity_left"].clone(), c["job_cost"].clone()),
        (json!(40), json!(2))
    );
    assert_eq!(
        pool.candidate(&obj(json!({"kind": "big"})), now)["job_cost"],
        json!(30)
    );
    assert_eq!(pool.commands(&req), vec!["launch-worker --kind small"]);
    // bad outputs: each one is an isolated failure, never a candidate
    for (name, body) in [
        (
            "dup.sh",
            r#"printf '{"schema_version": 1, "schema_version": 1}'"#.to_string(),
        ),
        ("nan.sh", "printf '[NaN]'".to_string()),
        // R3b B5: a lone surrogate is refused by the shared reader, never repaired into usable GREEN capacity
        (
            "lone.sh",
            format!(
                "printf '%s' '{}'",
                good.replacen('{', r#"{"why": "\ud800", "#, 1)
            ),
        ),
        ("rc.sh", format!("printf '%s' '{good}'; exit 3")),
        (
            "big.sh",
            "head -c 5000 /dev/zero | tr '\\0' ' '".to_string(),
        ),
        ("slow.sh", "sleep 5".to_string()),
        (
            "unit.sh",
            format!("printf '%s' '{}'", good.replace("credits", "hours")),
        ),
    ] {
        let p =
            GenericPool::new(&cfg(vec![script(&d, name, &body)]), GenericKind::Command).unwrap();
        let r = p.job(now).unwrap();
        assert_eq!(
            r["error"],
            json!("pool read failed or returned invalid state"),
            "{name}"
        );
        let c = p.candidate(&req, now);
        assert_eq!(c["capacity_left"], Value::Null, "{name}");
        assert_eq!(
            p.resource(p.load_cache().as_ref(), now)["state"],
            json!("UNKNOWN"),
            "{name}"
        );
    }
    // a stale read is UNKNOWN and raises SOURCE_STALE (the bad pools above share the id: read again)
    pool.job(now).unwrap();
    let cached = pool.load_cache();
    let later = now + 400.0;
    assert_eq!(
        pool.snapshot(cached.as_ref(), later).1.as_deref(),
        Some("pool read is stale")
    );
    assert_eq!(
        pool.conditions(cached.as_ref(), later)[0].key,
        "POOL:w:SOURCE_STALE"
    );
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn queue_folder_read_counts_holders_and_problems() {
    let d = temp("queue");
    std::fs::write(d.join("slots"), "3\n").unwrap();
    let held = std::fs::File::create(d.join(".slot.1")).unwrap();
    std::fs::write(d.join(".slot.1"), "W 4242 go test ./...\n").unwrap();
    rustix::fs::flock(&held, rustix::fs::FlockOperation::LockExclusive).unwrap();
    std::fs::write(d.join(".slot.2"), "S 1 idle\n").unwrap();
    std::os::unix::fs::symlink("/dev/null", d.join(".slot.3")).unwrap();
    std::fs::create_dir_all(d.join("queue")).unwrap();
    let t = std::fs::File::create(d.join("queue/2000000000000000000-77")).unwrap();
    std::fs::write(d.join("queue/2000000000000000000-77"), "X 77 cargo build\n").unwrap();
    rustix::fs::flock(&t, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let cfg = obj(
        json!({"adapter": "fifo-gates", "dir": d.to_str().unwrap(), "kind_patterns": [["cargo", "rust"]]}),
    );
    let q = queue_fifo::Queue::new(&cfg).unwrap();
    let r = q.read(2_000_000_010.0).unwrap();
    assert_eq!(r.slots, Some(3));
    assert_eq!(r.busy.len(), 1);
    assert_eq!(
        (
            r.busy[0].mode.as_str(),
            r.busy[0].pid,
            r.busy[0].kind.as_deref()
        ),
        ("W", Some(4242), Some("wide"))
    );
    assert_eq!(r.tickets.len(), 1);
    assert_eq!(r.tickets[0].kind.as_deref(), Some("exclusive"));
    assert!((r.tickets[0].age_s.unwrap() - 10.0).abs() < 1e-6);
    assert_eq!(r.not_files.len(), 1);
    assert_eq!(q.kind_of("cargo test", None), "rust");
    assert_eq!(q.kind_of("ls", Some("S")), "other");
    drop((held, t));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn pool_configs_follow_the_profile_rules() {
    let _g = ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    paths::set_env(
        "MM_CODE",
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .to_str()
            .unwrap(),
    );
    let st = json!({"adapter": "static", "id": "a", "unit": "credits", "reserve": 1, "job_cost": 1,
                    "start_argv": ["run"], "total": 5});
    let p = obj(json!({"pools": [st.clone()]}));
    let got = registry::pool_configs(&p).unwrap();
    assert_eq!(
        (got[0]["pool_id"].clone(), got[0]["_multi_pool"].clone()),
        (json!("a"), json!(true))
    );
    let mut st2 = st.clone();
    st2["id"] = json!("A");
    let e = registry::pool_configs(&obj(json!({"pools": [st, st2]}))).unwrap_err();
    assert_eq!(e.what, "pool id is invalid or repeated: 'A'");
    let e = registry::pool_configs(&obj(json!({"pools": [{"adapter": "static", "id": "b"}]})))
        .unwrap_err();
    assert!(e.what.starts_with("pool: "), "{}", e.what);
    let pools = registry::pools(&obj(
        json!({"pools": [{"adapter": "static", "id": "c", "unit": "credits",
        "reserve": 1, "job_cost": 1, "start_argv": ["run"], "total": 5}]}),
    ))
    .unwrap();
    assert_eq!(pools[0].id(), "c");
}

#[test]
fn records_turn_a_panic_into_one_unknown_record() {
    let _g = ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let d = temp("rec");
    paths::set_env("MM_DATA", d.to_str().unwrap());
    let boom = || -> Result<Vec<Value>, MmError> { panic!("adapter bug") };
    let got = registry::records("delivery", 0.0, Some(&boom));
    assert_eq!(got.len(), 1);
    assert_eq!(
        (got[0]["resource"].clone(), got[0]["state"].clone()),
        (json!("adapter"), json!("UNKNOWN"))
    );
    let err = || -> Result<Vec<Value>, MmError> { Err(MmError::new("E_X", "bad", "fix")) };
    let got = registry::records("ci", 0.0, Some(&err));
    assert!(
        got[0]["why"]
            .as_str()
            .unwrap()
            .starts_with("ci.resources failed:")
    );
    assert!(
        std::fs::read_to_string(d.join("state/errors.log"))
            .unwrap()
            .contains("resources ci")
    );
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn github_condition_texts_match_python() {
    // expected: python3 ad_ci_github.conditions(gh, base settings, 1790812830.0, mmalerts._c, "the owner")
    let gh = obj(
        json!({"time": 1790812800.0, "errors": {"runs": "gh run list rc=1"},
        "runs": {"in_progress": 1, "queued": 2, "oldest_queued_min": 45.7, "oldest_queued_job_min": 0,
                 "longest_running_min": 400,
                 "failed_1h": [{"id": 8, "workflow": "ci", "branch": null, "url": "u", "title": "x".repeat(60)}]},
        "billing": {"minutes": 2500.25, "gross": 3.456, "net": 0.0},
        "watched": {"12": {"done_at": 1790812700.0, "conclusion": "success", "note": "n", "title": null, "url": "u2"}}}),
    );
    let s = base_settings();
    let got: Vec<Value> = ci_github::conditions(Some(&gh), &s, 1_790_812_830.0, "the owner")
        .unwrap()
        .into_iter()
        .map(|c| json!([c.key, c.name, c.level, c.text, c.value, c.band]))
        .collect();
    let want = json!([
        [
            "SOURCE_STALE:gh-runs",
            "SOURCE_STALE",
            "ATTENTION",
            "GitHub runs read failed: gh run list rc=1",
            null,
            null
        ],
        [
            "GH_FAIL:8",
            "GH_FAIL",
            "ATTENTION",
            format!("GitHub run failed: ci on None ({}) u", "x".repeat(50)),
            null,
            null
        ],
        [
            "GH_STUCK",
            "GH_STUCK",
            "ATTENTION",
            "GitHub: a run queued 45 min; a run running 400 min.",
            null,
            null
        ],
        [
            "GUARD",
            "GUARD_STOP",
            "ACTION",
            "GitHub: gross $3.46 of $0, 2500 of 3000 minutes this month: no dispatch; tell the owner.",
            2500.25,
            5000
        ],
        [
            "GH_PACE",
            "GH_PACE",
            "ATTENTION",
            "GitHub month pace 155016 minutes (2500 used); limit 2700.",
            155015.5,
            5000
        ],
        [
            "GH_DONE:12",
            "GH_DONE",
            "ATTENTION",
            "Watched GitHub run 12 ended: success (n).  u2",
            null,
            null
        ]
    ]);
    assert_eq!(Value::Array(got), want);
    assert_eq!(
        ci_github::pool_state(Some(&gh), &s, 1_790_812_830.0).unwrap(),
        (
            "RED".to_string(),
            vec!["budget stop: gross $3.46, 2500 minutes".to_string()]
        )
    );
}

#[test]
fn generic_records_match_python_byte_for_byte() {
    // expected: python3 json.dumps of ad_pool_static / ad_pool_command results for the same config and read
    let dumps = |v: &Value| mm_base::pyjson::dumps_default(v);
    let cfg = obj(
        json!({"adapter": "static", "id": "w", "pool_id": "w", "unit": "credits", "reserve": 10,
                         "job_cost": 2, "start_argv": ["launch", "--k", "{kind}", "--race={race}"], "total": 100,
                         "left": 10, "location": "lab"}),
    );
    let p = GenericPool::new(&cfg, GenericKind::Static).unwrap();
    assert_eq!(
        dumps(&p.resource(None, 1000.0)),
        r#"{"resource": "pool", "id": "w", "location": "lab", "read_time": 1000.0, "stale_after_s": 300, "state": "RED", "why": "capacity reserve reached", "capacity": {"unit": "credits", "total": 100, "left": 10, "reserve": 10}, "load": {"running": 0, "queued": 0}, "values": [{"key": "job_cost", "value": 2}, {"key": "plan_cost", "value": 0}]}"#
    );
    let req = obj(json!({"kind": "k k", "race": true, "shards": 2, "sha": null}));
    assert_eq!(
        dumps(&p.candidate(&req, 1000.0)),
        r#"{"id": "w", "generic": true, "unit": "credits", "capacity_left": 10, "source": "the pool's read", "reserve": 10, "job_cost": 2, "plan_cost": 0, "guard": "skip", "guard_why": null, "stop_active": false}"#
    );
    assert_eq!(
        p.commands(&obj(json!({"kind": "k", "race": false}))),
        vec!["launch --k k --race=false"]
    );
    let mut c = cfg.clone();
    c.insert("adapter".into(), json!("command"));
    c.insert("read_argv".into(), json!(["x"]));
    c.remove("total");
    c.remove("left");
    let q = GenericPool::new(&c, GenericKind::Command).unwrap();
    let read = json!({"time": 990.0, "data": {"schema_version": 1, "read_time": 980, "state": "AMBER",
        "capacity": {"unit": "credits", "total": 50, "left": 30}, "load": {"running": 2, "queued": 1}, "why": "busy"},
        "error": null});
    assert_eq!(
        dumps(&q.resource(Some(&read), 1000.0)),
        r#"{"resource": "pool", "id": "w", "location": "lab", "read_time": 980, "stale_after_s": 300, "state": "AMBER", "why": "busy", "capacity": {"unit": "credits", "total": 50, "left": 30, "reserve": 10}, "load": {"running": 2, "queued": 1}, "values": [{"key": "job_cost", "value": 2}, {"key": "plan_cost", "value": 0}]}"#
    );
    let conds = q.conditions(Some(&read), 1000.0);
    assert_eq!(
        (
            conds[0].key.as_str(),
            conds[0].name.as_str(),
            conds[0].text.as_str()
        ),
        ("POOL:w:GUARD", "GUARD_NEAR", "pool w: state AMBER")
    );
    let why = |r: Value, now: f64| q.snapshot(Some(&r), now).1;
    assert_eq!(
        why(read.clone(), 1400.0).as_deref(),
        Some("pool read is stale")
    );
    let mut r2 = read.clone();
    r2["time"] = json!(1006.0);
    assert_eq!(
        why(r2, 1000.0).as_deref(),
        Some("pool snapshot time is in the future")
    );
    let mut r3 = read.clone();
    r3["error"] = json!("x");
    assert_eq!(why(r3, 1000.0).as_deref(), Some("pool read failed"));
    let mut r4 = read;
    r4["time"] = json!(true);
    assert_eq!(
        why(r4, 1000.0).as_deref(),
        Some("pool snapshot time invalid")
    );
}

#[test]
fn guard_deadline_covers_pipes_held_by_a_descendant() {
    // R3b B6: the guard exits at once, but a descendant keeps stdout open; mm-read's runner holds one deadline over
    // exit and pipes (then at most 5 s of drain), so it is a timeout, never an unbounded wait. As in Python, the
    // descendant is not killed by the runner (R8: no group kill outside mm-read's run helper): the test ends it.
    let _g = ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let d = temp("guard");
    let pidf = d.join("child.pid");
    let g = script(
        &d,
        "guard.sh",
        &format!(
            "sleep 300 &\necho $! > '{}'\necho started\nexit 0",
            pidf.display()
        ),
    );
    let t = std::time::Instant::now();
    let (rc, text) = ci_github::run_capture(std::slice::from_ref(&g), 1.0, None);
    let took = t.elapsed();
    assert_eq!(rc, 2);
    assert_eq!(text, format!("Command '['{g}']' timed out after 1 seconds"));
    assert!(took < std::time::Duration::from_secs(9), "{took:?}");
    let pid: i32 = std::fs::read_to_string(&pidf)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let pid = rustix::process::Pid::from_raw(pid).unwrap();
    assert!(
        rustix::process::test_kill_process(pid).is_ok(),
        "the runner killed the descendant"
    );
    let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
    // a guard whose pipes close normally: its last line and code, well within the deadline
    let ok = script(&d, "ok.sh", "echo one; echo two >&2; exit 3");
    assert_eq!(
        ci_github::run_capture(&[ok], 10.0, None),
        (3, "two".to_string())
    );
    // Popen's OSError texts: a missing program, a missing working folder
    let missing = d.join("no-such-guard").display().to_string();
    assert_eq!(
        ci_github::run_capture(std::slice::from_ref(&missing), 10.0, None),
        (
            2,
            format!("[Errno 2] No such file or directory: '{missing}'")
        )
    );
    let nodir = d.join("no-such-dir").display().to_string();
    assert_eq!(
        ci_github::run_capture(std::slice::from_ref(&g), 10.0, Some(&nodir)),
        (2, format!("[Errno 2] No such file or directory: '{nodir}'"))
    );
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn guard_gets_the_environment_overrides() {
    // R3b S5: mm-base's overrides reach the guard, for a variable absent from the parent and for one present
    let _g = ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let d = temp("guardenv");
    let g = script(&d, "env.sh", r#"printf '%s|%s' "$MM_C9_PROBE" "$HOME""#);
    assert!(std::env::var_os("MM_C9_PROBE").is_none());
    let home = std::env::var("HOME").expect("HOME is set in the parent");
    // no override: the child inherits the parent's HOME and has no probe
    assert_eq!(
        ci_github::run_capture(std::slice::from_ref(&g), 10.0, None).1,
        format!("|{home}")
    );
    paths::set_env("MM_C9_PROBE", "absent-in-parent");
    paths::set_env("HOME", "/override/home");
    let got = ci_github::run_capture(std::slice::from_ref(&g), 10.0, None).1;
    paths::set_env("HOME", &home);
    assert_eq!(got, "absent-in-parent|/override/home");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn usage_numbers_python_makes_nan_stay_local_to_their_row() {
    // _usage_json through pyjson::loads_local_numbers: a listed number is NaN (status nan, reset_at invalid),
    // never missing; the other rows stay. Expected text from Python 3.14's read_usage and usage_resets.
    use mm_adapters::deliver_claude;
    let text = r#"{"checked_at": 1000, "max_age_seconds": 600, "levels": {"claude_5h": {"status": "ok", "used_percent": 10, "read_at": 1000, "reset_at": NaN}, "claude_weekly": {"status": NaN}, "codex_weekly": {"status": "ok", "used_percent": 20, "read_at": 1000, "reset_at": null}, "codex_5h": {"status": "ok", "used_percent": 1e400, "read_at": 1000}}}"#;
    let u = deliver_claude::read_usage_text(text, 1000.0, &base_settings()).unwrap();
    assert_eq!(
        mm_base::pyjson::dumps_default(&u.to_value()),
        r#"{"age_s": 0.0, "max_age_s": 600, "stale_levels": {"claude_5h": "reset_at invalid", "claude_weekly": "status nan", "codex_5h": "used_percent missing or invalid"}, "claude_5h": null, "claude_week": null, "codex_week": 20, "codex_5h": null, "proj": null}"#
    );
    assert_eq!(
        mm_base::pyjson::dumps_default(&deliver_claude::resets_value(
            &deliver_claude::usage_resets_text(text)
        )),
        r#"{"claude_5h": {"reset_at": null, "not_offered": false}, "claude_weekly": {"reset_at": null, "not_offered": false}, "codex_weekly": {"reset_at": null, "not_offered": false}, "codex_5h": {"reset_at": null, "not_offered": false}}"#
    );
}

/// R6 review S1: the launch hook reads off.json and safe.json with the supervisor's reader
/// (`settings::control_state`). A dangling link or invalid JSON is a set guard: no denial, as Python d0fe3fe's
/// `gate_decision` (probed: fresh RED status, no guard -> E_GATE_RED; a dangling off.json or safe.json, or an
/// off.json of `{` -> None).
#[test]
fn r6_the_launch_gate_reads_a_broken_guard_as_set() {
    let _g = ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let d = temp("r6gate");
    paths::set_env("MM_DATA", &d.to_string_lossy());
    let mut s = base_settings();
    s.set("launch_gate.enabled", json!(true));
    let now = mm_base::time::now();
    std::fs::write(
        d.join("status.json"),
        json!({"time": now, "state": "RED", "red_since": now - 10.0}).to_string(),
    )
    .unwrap();
    let cfg = obj(json!({"launch_bash_regex": "claude"}));
    let data = obj(json!({"tool_name": "Bash", "tool_input": {"command": "claude -p x"}}));
    let gate = || mm_adapters::deliver_claude::gate_decision(&data, Some(&s), now, &cfg);
    assert!(
        gate().is_some_and(|r| r.starts_with("E_GATE_RED")),
        "no guard: denied"
    );
    for name in ["off.json", "safe.json"] {
        std::os::unix::fs::symlink(d.join("nowhere"), d.join(name)).unwrap();
        assert_eq!(
            gate(),
            None,
            "a dangling {name}: the guard is set, no denial"
        );
        std::fs::remove_file(d.join(name)).unwrap();
        std::fs::write(d.join(name), "{").unwrap();
        assert_eq!(gate(), None, "an invalid {name}: no denial");
        std::fs::remove_file(d.join(name)).unwrap();
    }
    assert!(gate().is_some(), "guards gone: denied again");
    let _ = std::fs::remove_dir_all(&d);
}
