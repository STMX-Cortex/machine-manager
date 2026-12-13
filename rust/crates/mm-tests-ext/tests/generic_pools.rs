// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_generic_pools.py (generic pools: adapters/ad_pool_generic.py, ad_pool_static.py,
//! ad_pool_command.py, core/mmadapters.py; crate mm-adapters, C9; the bounded reader mmread.run_bounded; placement
//! mmplace; mmschema).
//!
//! Python's read commands are `python -c` snippets; here they are `/bin/sh -c` lines with the same output, exit
//! code and timing. Values JSON cannot hold in a serde value (`10**400`, `NaN`) are written as raw JSON text, as
//! Python's json.dumps writes them. NOT-PORTED.md lists the Supervisor and mock-based cases.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::time::{Duration, Instant};

use mm_tests_ext::{TempData, data_test, now, shlex_quote, shlex_split};
use serde_json::{Map, Value, json};

/// The adapter: the only place that names the mm-adapters (and mm-read, placement, schema) API.
mod api {
    use mm_adapters::{GenericPool, PoolAdapter};
    use mm_base::{MmError, Settings};
    use serde_json::{Map, Value};
    use std::path::PathBuf;
    use std::time::Duration;

    fn opt(read: &Value) -> Option<&Value> {
        (!read.is_null()).then_some(read)
    }

    /// One generic pool adapter (`ad_pool_generic.Pool`: static or command).
    #[derive(Debug)]
    pub struct Pool(PoolAdapter);

    impl Pool {
        fn generic(&self) -> &GenericPool {
            match &self.0 {
                PoolAdapter::Generic(p) => p,
                PoolAdapter::Github(_) => panic!("not a generic pool"),
            }
        }
        pub fn id(&self) -> String {
            self.0.id().to_string()
        }
        pub fn cache_file(&self) -> PathBuf {
            self.0.cache_file().unwrap()
        }
        /// `load_cache()`: Null when missing or unusable.
        pub fn load_cache(&self) -> Value {
            self.0.load_cache().unwrap_or(Value::Null)
        }
        /// `job(s, now)`: {"time", "data", "error"} (also written to the cache). The Rust job takes no settings.
        pub fn job(&self, s: &Settings, now: f64) -> Value {
            let _ = s;
            self.generic().job(now).unwrap()
        }
        /// `latest(now)`: (data or None, why or None).
        pub fn latest(&self, now: f64) -> (Value, Value) {
            let (data, why) = self.generic().latest(now);
            (
                data.unwrap_or(Value::Null),
                why.map(Value::from).unwrap_or(Value::Null),
            )
        }
        pub fn candidate(&self, req: &Value, s: &Settings, now: f64) -> Value {
            let _ = s;
            self.generic().candidate(req.as_object().unwrap(), now)
        }
        pub fn status(&self, read: &Value, s: &Settings, now: f64) -> Value {
            self.0.status(opt(read), s, now, &[]).unwrap()
        }
        pub fn resources(&self, read: &Value, s: &Settings, now: f64) -> Vec<Value> {
            self.0.resources(opt(read), s, now).unwrap()
        }
    }

    /// `mmadapters.pools(profile)`.
    pub fn pools(profile: &Map<String, Value>) -> Result<Vec<Pool>, MmError> {
        mm_adapters::pools(profile).map(|v| v.into_iter().map(Pool).collect())
    }

    /// `ad_pool_generic.parse_state(raw)`: Err for every ValueError.
    pub fn parse_state(raw: &[u8]) -> Result<Value, String> {
        mm_adapters::pool_generic::parse_state(raw)
    }

    /// `mmplace.place(req, s, profile, pool=pools, now=now)`: the placement record.
    pub fn place(
        req: &Value,
        s: &Settings,
        profile: &Map<String, Value>,
        pools: &[Pool],
        now: f64,
    ) -> Value {
        // mm::place reads the clock itself; the tests pass time.time(), so `now` is the same moment.
        let _ = now;
        let req = req.as_object().expect("a request dict");
        let adapters: Vec<PoolAdapter> = pools.iter().map(|p| p.0.clone()).collect();
        match mm::place::place(req, s, profile, None, &adapters) {
            Ok(rec) => Value::Object(rec),
            Err(e) => panic!("mmplace.place raised {}: {}", e.code, e.what),
        }
    }

    /// `mmschema.validate(doc, mmschema.load(name))`.
    pub fn schema_validate(doc: &Value, name: &str) -> Vec<String> {
        let schema =
            mm_alerts::schema::load_from(&mm_tests_ext::code_dir().join("schemas"), name).unwrap();
        mm_alerts::schema::validate(doc, &schema).unwrap()
    }

    /// `mmread.run_bounded(argv, timeout, max_bytes)`: (rc or None, stdout bytes, error or None).
    pub fn run_bounded(
        argv: &[&str],
        timeout: Duration,
        max_bytes: usize,
    ) -> (Option<i32>, Vec<u8>, Option<String>) {
        let argv: Vec<String> = argv.iter().map(|a| a.to_string()).collect();
        mm_read::run_bounded(&argv, timeout.as_secs_f64(), max_bytes, None)
    }

    /// `mmread.kill_children()`: how many live readers it ended.
    pub fn kill_children() -> usize {
        mm_read::kill_children()
    }
}

/// `config(adapter, ident, **over)`. The command reader default prints `{}`.
fn config(adapter: &str, ident: &str, over: &[(&str, Value)]) -> Value {
    let mut cfg = json!({"adapter": adapter, "id": ident, "unit": "credits", "reserve": 10, "job_cost": 2,
        "start_argv": ["launch-worker", "--kind", "{kind}", "--shards", "{shards}"]});
    if adapter == "static" {
        cfg["total"] = json!(100);
    } else {
        cfg["read_argv"] = json!(["/bin/sh", "-c", "echo '{}'"]);
    }
    for (k, v) in over {
        cfg[*k] = v.clone();
    }
    cfg
}

fn static_cfg(ident: &str, over: &[(&str, Value)]) -> Value {
    config("static", ident, over)
}

/// `state(**over)`: a valid command reader state.
fn state(now: f64, over: &[(&str, Value)]) -> Value {
    let mut data = json!({"schema_version": 1, "read_time": now, "state": "GREEN",
        "capacity": {"unit": "credits", "total": 100, "left": 80}, "load": {"running": 1, "queued": 2}});
    for (k, v) in over {
        data[*k] = v.clone();
    }
    data
}

/// A command pool whose reader prints `text` (one line) (Python `command(data)`).
fn command_text(ident: &str, text: &str, over: &[(&str, Value)]) -> Value {
    let line = format!("printf '%s\\n' {}", shlex_quote(text));
    command_code(ident, &line, over)
}

/// A command pool whose reader is the shell line `code` (Python `command(code=...)`).
fn command_code(ident: &str, code: &str, over: &[(&str, Value)]) -> Value {
    let mut all = vec![("read_argv", json!(["/bin/sh", "-c", code]))];
    all.extend(over.iter().cloned());
    config("command", ident, &all)
}

fn command(ident: &str, data: &Value, over: &[(&str, Value)]) -> Value {
    command_text(ident, &data.to_string(), over)
}

fn profile_for(t: &TempData, configs: &[Value]) -> Map<String, Value> {
    let mut p = t.profile();
    p.insert("ci".into(), json!({}));
    p.insert("pools".into(), Value::Array(configs.to_vec()));
    p
}

fn pools(t: &TempData, configs: &[Value]) -> Vec<api::Pool> {
    api::pools(&profile_for(t, configs)).unwrap()
}

fn pools_err(t: &TempData, configs: &[Value]) -> mm_base::MmError {
    api::pools(&profile_for(t, configs))
        .err()
        .unwrap_or_else(|| panic!("accepted: {configs:?}"))
}

/// `place(*configs, **request)`: the machine RED, then mmplace.place.
fn place(t: &TempData, now: f64, configs: &[Value], request: &[(&str, Value)]) -> Value {
    let red = json!({"time": now, "state": "RED", "reasons": ["fixture busy"], "readings": {"free_pct": 10}});
    t.write(&t.path(&["status.json"]), &red.to_string());
    let profile = profile_for(t, configs);
    let mut req = json!({"kind": "go-test", "shards": 1});
    for (k, v) in request {
        req[*k] = v.clone();
    }
    let ps = api::pools(&profile).unwrap();
    api::place(&req, &t.s(), &profile, &ps, now)
}

fn pc(r: &Value) -> (Value, Value) {
    (r["place"].clone(), r["candidate"].clone())
}

fn setup(t: &TempData) -> f64 {
    t.queue_dir(3);
    now()
}

data_test!(
    /// test_generic_pools.py GenericPools.test_oversized_cache_timestamp_does_not_block_other_pools_or_tick: the
    /// placement half (the Supervisor tick: NOT-PORTED.md).
    oversized_cache_timestamp_does_not_block_other_pools,
    |t| {
        let now = setup(&t);
        let cfg = command("broken", &state(now, &[]), &[]);
        let pool = &pools(&t, std::slice::from_ref(&cfg))[0];
        let text = format!("{{\"time\": 1{}, \"data\": {}, \"error\": null}}", "0".repeat(400), state(now, &[]));
        t.write(&pool.cache_file(), &text);
        let result = place(&t, now, &[cfg, static_cfg("healthy", &[])], &[]);
        assert_eq!(pc(&result), (json!("POOL"), json!("healthy")));
    }
);

data_test!(
    /// test_generic_pools.py GenericPools.test_command_rejects_integers_too_large_for_numeric_consumers
    command_rejects_integers_too_large_for_numeric_consumers,
    |t| {
        let now = setup(&t);
        for field in ["running", "queued"] {
            let mut data = state(now, &[]);
            data["load"][field] = json!("HUGE");
            let text = data.to_string().replace("\"HUGE\"", &format!("1{}", "0".repeat(400)));
            let pool = &pools(&t, &[command_text("workers", &text, &[])])[0];
            let result = pool.job(&t.s(), now);
            assert!(result["data"].is_null(), "{field}");
            assert!(!result["error"].is_null(), "{field}");
            assert!(pool.latest(now).0.is_null(), "{field}");
        }
    }
);

data_test!(
    /// test_generic_pools.py GenericPools.test_mixed_static_command_and_github_preserve_schema
    mixed_static_command_and_github_preserve_schema,
    |t| {
        let now = setup(&t);
        let mut github = t.profile()["ci"].as_object().unwrap().clone();
        github.insert("id".into(), json!("github"));
        github.remove("pool_id");
        let configs = vec![static_cfg("workers", &[]), command("cloud", &state(now, &[]), &[]), Value::Object(github)];
        let p = profile_for(&t, &configs);
        let raw: Map<String, Value> =
            p.iter().filter(|(k, _)| !k.starts_with('_') && *k != "ci").map(|(k, v)| (k.clone(), v.clone())).collect();
        assert_eq!(api::schema_validate(&Value::Object(raw), "profile"), Vec::<String>::new());
        let ids: Vec<String> = pools(&t, &configs).iter().map(api::Pool::id).collect();
        assert_eq!(ids, vec!["workers", "cloud", "github"]);
    }
);

data_test!(
    /// test_generic_pools.py GenericPools.test_invalid_config_fails_before_reader_runs (the inf and NaN cases are
    /// not JSON: NOT-PORTED.md)
    invalid_config_fails_before_reader_runs,
    |t| {
        let now = setup(&t);
        let overs: Vec<(&str, Value)> = vec![
            ("job_cost", json!(-1)),
            ("reserve", json!(true)),
            ("unit", json!("credits\n")),
            ("start_argv", json!([])),
            ("start_argv", json!(["{branch}"])),
            ("start_argv", json!(["{sha.__class__}"])),
            ("start_argv", json!(["ssh", "host", "{branch}"])),
            ("start_argv", json!(["sh", "-c", "echo {branch}"])),
            ("start_argv", json!(["{sha!r}"])),
            ("left", json!(101)),
            ("job_costs", json!({"go-test": -1})),
        ];
        for (k, v) in overs {
            pools_err(&t, &[static_cfg("workers", &[(k, v)])]);
        }
        pools_err(&t, &[command("workers", &state(now, &[]), &[("timeout_s", json!(60))])]);
    }
);

data_test!(
    /// test_generic_pools.py GenericPools.test_static_places_in_own_units_and_does_not_run_start_command. Python's
    /// start command is `sys.executable -c "open(marker, 'w')..."`; here it is a script that writes the marker (a
    /// `sh -c` command is refused by the profile rule, in Python too).
    static_places_in_own_units_and_does_not_run_start_command,
    |t| {
        let now = setup(&t);
        let marker = t.root.join("should-not-exist");
        let touch = format!("#!/bin/sh\necho bad > {}\n", shlex_quote(&marker.display().to_string()));
        let start = t.script("start-writes-marker", &touch);
        let cfg = static_cfg("workers", &[("start_argv", json!([start.display().to_string()]))]);
        let result = place(&t, now, &[cfg], &[("shards", json!(3))]);
        assert_eq!(pc(&result), (json!("POOL"), json!("workers")));
        let reasons = result["reasons"].as_array().unwrap();
        assert!(reasons.last().unwrap().as_str().unwrap().contains("worst case 6"), "{reasons:?}");
        assert_eq!(result["commands"].as_array().unwrap().len(), 1);
        assert!(!marker.exists());
    }
);

data_test!(
    /// test_generic_pools.py GenericPools.test_each_pool_uses_its_own_unit_reserve_and_per_kind_cost
    each_pool_uses_its_own_unit_reserve_and_per_kind_cost,
    |t| {
        let now = setup(&t);
        let first = static_cfg(
            "credits",
            &[("total", json!(15)), ("job_costs", json!({"go-test": 3})), ("plan_cost", json!(1))],
        );
        let second = static_cfg(
            "slots",
            &[("unit", json!("slots")), ("total", json!(8)), ("reserve", json!(1)), ("job_cost", json!(1))],
        );
        let result = place(&t, now, &[first, second], &[("shards", json!(2))]);
        assert_eq!(result["candidate"], "slots");
        let last = result["reasons"].as_array().unwrap().last().unwrap().as_str().unwrap().to_string();
        assert!(last.contains("8 slots left"), "{last}");
    }
);

data_test!(
    /// test_generic_pools.py GenericPools.test_reserve_boundary_refuses
    reserve_boundary_refuses,
    |t| {
        let now = setup(&t);
        let result = place(&t, now, &[static_cfg("workers", &[("total", json!(12))])], &[("shards", json!(1))]);
        assert_eq!(result["place"], "WAIT");
        assert_eq!(result["commands"], json!([]));
    }
);

data_test!(
    /// test_generic_pools.py GenericPools.test_printed_arguments_are_shell_quoted_and_required_values_are_checked
    printed_arguments_are_shell_quoted_and_required_values_are_checked,
    |t| {
        let now = setup(&t);
        let cfg = static_cfg("workers", &[("start_argv", json!(["deploy", "--branch", "{branch}"]))]);
        let result = place(&t, now, std::slice::from_ref(&cfg), &[("branch", json!("feature; echo hidden"))]);
        assert_eq!(
            shlex_split(result["commands"][0].as_str().unwrap()),
            vec!["deploy", "--branch", "feature; echo hidden"]
        );
        let missing = place(&t, now, &[cfg], &[]);
        assert_eq!(missing["place"], "WAIT");
        let reasons: Vec<&str> = missing["reasons"].as_array().unwrap().iter().map(|r| r.as_str().unwrap()).collect();
        assert!(reasons.join(" ").contains("start command needs --branch"), "{reasons:?}");
    }
);

data_test!(
    /// test_generic_pools.py GenericPools.test_ssh_transport_preserves_arguments_through_both_shells
    ssh_transport_preserves_arguments_through_both_shells,
    |t| {
        let now = setup(&t);
        let branch = "topic; printf hidden > /tmp/should-never-run";
        let cfg = static_cfg(
            "workers",
            &[("ssh_argv", json!(["ssh", "build-host"])), ("start_argv", json!(["/opt/run-job", "--branch", "{branch}"]))],
        );
        let result = place(&t, now, &[cfg], &[("branch", json!(branch))]);
        let outer = shlex_split(result["commands"][0].as_str().unwrap());
        assert_eq!(outer[..2], ["ssh", "build-host"]);
        assert_eq!(outer.len(), 3);
        assert_eq!(shlex_split(&outer[2]), vec!["/opt/run-job", "--branch", branch]);
        for ssh in [json!(["ssh"]), json!(["ssh", "{branch}"]), json!(["ssh", "host\n"])] {
            pools_err(&t, &[static_cfg("workers", &[("ssh_argv", ssh)])]);
        }
    }
);

data_test!(
    /// test_generic_pools.py GenericPools.test_command_caches_valid_state_and_placement_only_reads_cache. Python
    /// counts mmread.run_bounded calls with a mock; here the reader appends one line to a log per run.
    command_caches_valid_state_and_placement_only_reads_cache,
    |t| {
        let now = setup(&t);
        let log = t.root.join("reader-runs.log");
        let code = format!(
            "echo run >> {}; printf '%s\\n' {}",
            shlex_quote(&log.display().to_string()),
            shlex_quote(&state(now, &[]).to_string())
        );
        let cfg = command_code("workers", &code, &[]);
        let pool = &pools(&t, std::slice::from_ref(&cfg))[0];
        let runs = || std::fs::read_to_string(&log).map(|s| s.lines().count()).unwrap_or(0);
        assert_eq!(place(&t, now, std::slice::from_ref(&cfg), &[])["place"], "WAIT");
        assert_eq!(runs(), 0);
        let read = pool.job(&t.s(), now);
        assert!(read["error"].is_null(), "{read}");
        assert_eq!(read["data"]["read_time"].as_f64(), Some(now));
        assert_eq!(place(&t, now, &[cfg], &[])["place"], "POOL");
        assert_eq!(runs(), 1);
    }
);

data_test!(
    /// test_generic_pools.py GenericPools.test_error_unknown_and_stopped_state_are_not_candidates
    error_unknown_and_stopped_state_are_not_candidates,
    |t| {
        let now = setup(&t);
        for st in ["RED", "UNKNOWN"] {
            let cfg = command("workers", &state(now, &[("state", json!(st))]), &[]);
            pools(&t, std::slice::from_ref(&cfg))[0].job(&t.s(), now);
            assert_eq!(place(&t, now, &[cfg], &[])["place"], "WAIT", "{st}");
        }
    }
);

data_test!(
    /// test_generic_pools.py GenericPools.test_stale_and_future_source_times_are_not_refreshed_by_command
    stale_and_future_source_times_are_not_refreshed_by_command,
    |t| {
        let now = setup(&t);
        for when in [now - 301.0, now + 100.0] {
            let cfg = command("workers", &state(now, &[("read_time", json!(when))]), &[]);
            let pool = &pools(&t, std::slice::from_ref(&cfg))[0];
            pool.job(&t.s(), now);
            let result = pool.candidate(&json!({"kind": "go-test"}), &t.s(), now);
            assert!(result["capacity_left"].is_null(), "{when}: {result}");
            assert_eq!(place(&t, now, &[cfg], &[])["place"], "WAIT", "{when}");
        }
    }
);

data_test!(
    /// test_generic_pools.py GenericPools.test_invalid_script_state_cannot_choose_commands_or_override_reserve
    invalid_script_state_cannot_choose_commands_or_override_reserve,
    |t| {
        let now = setup(&t);
        let nan = state(now, &[("read_time", json!("NAN"))]).to_string().replace("\"NAN\"", "NaN");
        let texts = [
            state(now, &[("commands", json!(["touch /tmp/never"]))]).to_string(),
            state(now, &[("capacity", json!({"unit": "credits", "total": 10, "left": 11}))]).to_string(),
            state(now, &[("capacity", json!({"unit": "minutes", "total": 100, "left": 80}))]).to_string(),
            state(now, &[("capacity", json!({"unit": "credits", "total": 100, "left": 80, "reserve": 0}))]).to_string(),
            nan,
        ];
        for text in texts {
            let cfg = command_text("workers", &text, &[]);
            let read = pools(&t, std::slice::from_ref(&cfg))[0].job(&t.s(), now);
            assert!(!read["error"].is_null(), "{text}");
            assert_eq!(place(&t, now, &[cfg], &[])["place"], "WAIT", "{text}");
        }
    }
);

/// test_generic_pools.py GenericPools.test_nonfinite_duplicate_and_deep_json_fail_closed
#[test]
fn nonfinite_duplicate_and_deep_json_fail_closed() {
    let deep = format!("{}0{}", "[".repeat(40), "]".repeat(40));
    for raw in [
        &br#"{"x":1,"x":2}"#[..],
        br#"{"x":NaN}"#,
        br#"{"x":1e999}"#,
        deep.as_bytes(),
    ] {
        assert!(
            api::parse_state(raw).is_err(),
            "{}",
            String::from_utf8_lossy(raw)
        );
    }
}

data_test!(
    /// test_generic_pools.py GenericPools.test_command_output_and_time_are_bounded
    command_output_and_time_are_bounded,
    |t| {
        let now = setup(&t);
        let cases: [(&str, Vec<(&str, Value)>); 4] = [
            ("head -c 10000 /dev/zero | tr '\\0' x; echo", vec![("max_bytes", json!(1024))]),
            ("sleep 1", vec![("timeout_s", json!(0.1))]),
            ("exit 7", vec![]),
            ("echo 'broken json'", vec![]),
        ];
        for (code, limits) in cases {
            let pool = &pools(&t, &[command_code("workers", code, &limits)])[0];
            let started = Instant::now();
            let result = pool.job(&t.s(), now);
            assert!(!result["error"].is_null(), "{code}");
            assert!(started.elapsed() < Duration::from_secs(2), "{code}");
        }
    }
);

/// test_generic_pools.py GenericPools.test_inherited_stdout_does_not_defeat_deadline
#[test]
fn inherited_stdout_does_not_defeat_deadline() {
    let started = Instant::now();
    let (rc, _, why) = api::run_bounded(
        &["/bin/sh", "-c", "sleep 0.3 &"],
        Duration::from_millis(100),
        65536,
    );
    assert_eq!(rc, None);
    assert!(why.unwrap_or_default().contains("timed out"));
    assert!(started.elapsed() < Duration::from_millis(500));
}

/// test_generic_pools.py GenericPools.test_command_status_survives_group_cleanup_and_early_stdout_close: the result
/// half. The count of group cleanups needs a mock of mmread._kill_owned_group (NOT-PORTED.md).
#[test]
fn command_status_survives_early_stdout_close() {
    for rc in [0, 7] {
        let code = format!("echo done; exec 1>&-; sleep 0.05; exit {rc}");
        let result = api::run_bounded(&["/bin/sh", "-c", &code], Duration::from_secs(10), 65536);
        assert_eq!(result, (Some(rc), b"done\n".to_vec(), None), "rc {rc}");
    }
}

data_test!(
    /// test_generic_pools.py GenericPools.test_bounded_reader_is_registered_for_supervisor_stop (a child run, so
    /// kill_children sees only this test's readers)
        bounded_reader_is_registered_for_supervisor_stop,
    |t| {
        let marker = t.root.join("reader-started");
        let code = format!("echo ready > {}; sleep 10", shlex_quote(&marker.display().to_string()));
        let thread = std::thread::spawn(move || api::run_bounded(&["/bin/sh", "-c", &code], Duration::from_secs(5), 65536));
        let end = Instant::now() + Duration::from_secs(2);
        while !marker.exists() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(marker.exists());
        assert!(api::kill_children() >= 1);
        let end = Instant::now() + Duration::from_secs(2);
        while !thread.is_finished() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(thread.is_finished(), "the reader ended");
        assert_ne!(thread.join().unwrap().0, Some(0));
    }
);

fn ps_state(pid: &str) -> String {
    let out = std::process::Command::new("/bin/ps")
        .args(["-o", "stat=", "-p", pid])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

data_test!(
    /// test_generic_pools.py GenericPools.test_owned_reader_group_is_cleaned_on_success_timeout_and_overflow
        owned_reader_group_is_cleaned_on_success_timeout_and_overflow,
    |t| {
        let mut unrelated = std::process::Command::new("/bin/sleep").arg("10").spawn().unwrap();
        for mode in ["success", "timeout", "overflow"] {
            let marker = t.root.join(format!("{mode}-child"));
            let mut code = format!("sleep 10 >/dev/null & echo $! > {}; ", shlex_quote(&marker.display().to_string()));
            code.push_str(match mode {
                "timeout" => "sleep 10",
                "overflow" => "head -c 10000 /dev/zero | tr '\\0' x; echo; sleep 10",
                _ => "echo '{}'",
            });
            let result = api::run_bounded(&["/bin/sh", "-c", &code], Duration::from_millis(200), 1024);
            assert!(marker.exists(), "{mode}: {result:?}");
            let pid = std::fs::read_to_string(&marker).unwrap().trim().to_string();
            let end = Instant::now() + Duration::from_secs(1);
            let mut st = ps_state(&pid);
            while Instant::now() < end && !(st.is_empty() || st.starts_with('Z')) {
                std::thread::sleep(Duration::from_millis(10));
                st = ps_state(&pid);
            }
            assert!(st.is_empty() || st.starts_with('Z'), "{mode}: {st}");
            assert!(unrelated.try_wait().unwrap().is_none(), "cleanup must not signal an unrelated process");
        }
        let _ = unrelated.kill();
        let _ = unrelated.wait();
    }
);

data_test!(
    /// test_generic_pools.py GenericPools.test_malformed_cached_data_does_not_poison_healthy_static_pool
    malformed_cached_data_does_not_poison_healthy_static_pool,
    |t| {
        let now = setup(&t);
        let bad = command("bad", &state(now, &[]), &[]);
        let good = static_cfg("good", &[]);
        let ps = pools(&t, &[bad.clone(), good.clone()]);
        let (first, second) = (&ps[0], &ps[1]);
        let reads = [
            json!({"time": "broken"}),
            json!({"time": now, "data": []}),
            json!({"time": now, "data": state(now, &[("capacity", json!({}))])}),
        ];
        for read in reads {
            t.write(&first.cache_file(), &read.to_string());
            assert_eq!(place(&t, now, &[bad.clone(), good.clone()], &[])["candidate"], "good", "{read}");
            assert_eq!(first.status(&read, &t.s(), now)["state"], "UNKNOWN", "{read}");
            assert_eq!(second.resources(&Value::Null, &t.s(), now)[0]["state"], "GREEN", "{read}");
        }
    }
);

data_test!(
    /// test_generic_pools.py GenericPools.test_deep_and_oversized_on_disk_cache_cannot_poison_supervisor_or_placement:
    /// the load_cache and placement half (the Supervisor tick: NOT-PORTED.md).
    deep_and_oversized_on_disk_cache_cannot_poison_placement,
    |t| {
        let now = setup(&t);
        let bad = command("bad", &state(now, &[]), &[("max_bytes", json!(1024))]);
        let good = static_cfg("good", &[]);
        let pool = &pools(&t, std::slice::from_ref(&bad))[0];
        let f = pool.cache_file();
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        for raw in [
            format!("{}0{}", "[".repeat(2000), "]".repeat(2000)),
            "x".repeat(10000),
        ] {
            std::fs::write(&f, &raw).unwrap();
            assert!(pool.load_cache().is_null());
            assert_eq!(
                place(&t, now, &[bad.clone(), good.clone()], &[])["candidate"],
                "good"
            );
        }
    }
);

data_test!(
    /// test_generic_pools.py GenericPools.test_worker_result_and_status_mask_external_text_before_first_tick
    worker_result_and_status_mask_external_text_before_first_tick,
    |t| {
        let now = setup(&t);
        let secret = "token=abcdef1234567890abcdef1234567890";
        let cfg = command("workers", &state(now, &[("why", json!(format!("{secret}\nraw\\value")))]), &[]);
        let pool = &pools(&t, &[cfg])[0];
        let read = pool.job(&t.s(), now);
        let status = pool.status(&read, &t.s(), now).to_string();
        assert!(!status.contains("abcdef1234567890"), "{status}");
        assert!(!read.to_string().contains("abcdef1234567890"), "{read}");
    }
);
