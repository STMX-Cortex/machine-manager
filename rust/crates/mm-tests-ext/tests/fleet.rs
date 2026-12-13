// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_fleet.py (fleet collection: core/mmfleet.py, crate mm-export, C12; fleet placement:
//! core/mmdecide.py, crate mm-decide, C1).
//!
//! Collection uses a fetcher replacement or a loopback server only; nothing leaves the machine. NOT-PORTED.md lists
//! the CLI cases, the NaN profile value and the dropped mocks.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

#[path = "common/export_api.rs"]
mod api;

use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mm_base::Settings;
use mm_tests_ext::{FakeHttp, TempData, base_settings, data_test, shlex_split};
use serde_json::{Map, Value, json};

/// The adapter for mm-decide (C1): the only place in this file that names its API.
mod decide {
    use mm_base::Settings;
    use serde_json::Value;

    /// `mmdecide.place_fleet(req, ctx, s)`.
    pub fn place_fleet(req: &Value, ctx: &Value, s: &Settings) -> Value {
        let r = mm_decide::PlaceRequest::from_value(req).unwrap();
        let c = mm_decide::PlaceContext::from_value(ctx).unwrap();
        mm_decide::place_fleet(&r, &c, s).unwrap().to_value()
    }

    /// `mmdecide.place(req, ctx, s)`.
    pub fn place(req: &Value, ctx: &Value, s: &Settings) -> Value {
        let r = mm_decide::PlaceRequest::from_value(req).unwrap();
        let c = mm_decide::PlaceContext::from_value(ctx).unwrap();
        mm_decide::place(&r, &c, s).unwrap().to_value()
    }

    /// `mmdecide.resource_row(rec, now, s)`.
    pub fn resource_row(rec: &Value, now: f64, s: &Settings) -> Value {
        Value::Object(mm_decide::resource_row(rec, now, s).unwrap())
    }
}

const NOW: f64 = 1_800_000_000.0;

/// `machine_config(ident, **over)`.
fn machine_config(ident: &str, over: &[(&str, Value)]) -> Value {
    mm_tests_ext::machine_config(ident, over)
}

fn cfg(over: &[(&str, Value)]) -> Value {
    machine_config("remote-a", over)
}

/// `status(ident, **over)`.
fn status(ident: &str, over: &[(&str, Value)]) -> Value {
    mm_tests_ext::with(
        json!({"kind": "machine", "schema_version": 1, "machine_id": ident, "time": NOW, "state": "GREEN",
               "mode": "act", "reasons": ["all readings in the green band"], "slots": 4, "busy": 0, "waiting": 0,
               "readings": {"free_pct": 80}}),
        over,
    )
}

fn st(over: &[(&str, Value)]) -> Value {
    status("remote-a", over)
}

/// `blob(doc)`: `json.dumps(doc, allow_nan=True)`. The string "__NAN__" / "__INF__" stands for the float NaN /
/// Infinity a JSON value cannot hold; it becomes the bare token Python writes.
fn blob(doc: &Value) -> Vec<u8> {
    mm_base::pyjson::dumps_default(doc)
        .replace("\"__NAN__\"", "NaN")
        .replace("\"__INF__\"", "Infinity")
        .into_bytes()
}

/// `Collection.fleet_profile(*configs)`.
fn fleet_profile(t: &TempData, configs: &[Value]) -> Map<String, Value> {
    let mut p = t.profile();
    let configs = if configs.is_empty() {
        vec![cfg(&[])]
    } else {
        configs.to_vec()
    };
    p.insert("machines".into(), json!(configs));
    p
}

/// `Collection.collect(profile, response, now)`.
fn collect(
    t: &TempData,
    profile: Option<Map<String, Value>>,
    response: Option<Vec<u8>>,
    now: f64,
) -> Value {
    let profile = profile.unwrap_or_else(|| fleet_profile(t, &[]));
    let response = response.unwrap_or_else(|| blob(&st(&[])));
    let fetcher = move |_cfg: &Value| Ok(response.clone());
    api::fleet_collect(&profile, &t.s(), Some(now), Some(&fetcher))
}

fn collect_raw(t: &TempData, response: Vec<u8>) -> Value {
    collect(t, None, Some(response), NOW)
}

/// `Collection.view(profile, now)`.
fn view(t: &TempData, profile: Option<Map<String, Value>>, now: f64) -> Value {
    let profile = profile.unwrap_or_else(|| fleet_profile(t, &[]));
    api::fleet_views(&profile, now, &t.s()).remove(0)
}

fn view0(t: &TempData) -> Value {
    view(t, None, NOW)
}

fn err0(result: &Value) -> &Value {
    &result["machines"][0]["error"]
}

/// Python truthiness of an error field.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.0),
    }
}

fn fleet_json(t: &TempData) -> Value {
    t.read_json(&t.path(&["fleet.json"])).unwrap()
}

// ------------------------------------------------------------------------------------------------ Collection

data_test!(
    /// test_fleet.py Collection.test_configuration_rejects_ambiguous_ids_and_unsafe_urls (without the
    /// `timeout_s=nan` config: NOT-PORTED.md)
    configuration_rejects_ambiguous_ids_and_unsafe_urls,
    |t| {
        let own = t.profile()["machine_id"].as_str().unwrap().to_string();
        let bad_lists = vec![
            vec![machine_config("same", &[]), machine_config("same", &[])],
            vec![machine_config("Build", &[]), machine_config("build", &[])],
            vec![machine_config("../escape", &[])],
            vec![machine_config(&own, &[])],
            vec![cfg(&[("status_url", json!("file:///tmp/status.json"))])],
            vec![cfg(&[("status_url", json!("https://user:password@example.com/status.json"))])],
            vec![cfg(&[("status_url", json!("https://example.invalid/status.json#fragment"))])],
            vec![cfg(&[("stale_after_s", json!(-1))])],
            vec![cfg(&[("kinds", json!({"go-test": 0}))])],
            vec![cfg(&[("start_argv", json!(["{branch}", "--kind", "{kind}"]))])],
            vec![cfg(&[("start_argv", json!(["ssh", "remote-a", "run-job", "{branch}"]))])],
            vec![cfg(&[("start_argv", json!(["sh", "-c", "run-job {branch}"]))])],
        ];
        for configs in bad_lists {
            assert!(api::fleet_configs(&fleet_profile(&t, &configs)).is_err(), "{configs:?}");
        }
        let mut p = fleet_profile(&t, &[machine_config("build-pool", &[])]);
        p.insert("ci".into(), json!({}));
        p.insert("pools".into(), json!([{"id": "build-pool", "adapter": "static"}]));
        assert!(api::fleet_configs(&p).is_err());
    }
);

data_test!(
    /// test_fleet.py Collection.test_success_is_cached_with_source_time_and_schema_stamp
    success_is_cached_with_source_time_and_schema_stamp,
    |t| {
        let result = collect(&t, None, None, NOW);
        assert_eq!(result["schema_version"], 1);
        assert_eq!(result["kind"], "fleet");
        let schema = mm_alerts::schema::load_from(&mm_tests_ext::code_dir().join("schemas"), "fleet").unwrap();
        assert_eq!(mm_alerts::schema::validate(&result, &schema).unwrap(), Vec::<String>::new());
        let row = &result["machines"][0];
        assert_eq!(row["id"], "remote-a");
        assert_eq!(row["status"]["time"], json!(NOW));
        assert_eq!(row["collected_at"], json!(NOW));
        assert!(row["error"].is_null());
        assert_eq!(fleet_json(&t), result);
        assert_eq!(view0(&t)["eligible"], true);
    }
);

data_test!(
    /// test_fleet.py Collection.test_one_failed_machine_does_not_hide_another
    one_failed_machine_does_not_hide_another,
    |t| {
        let p = fleet_profile(&t, &[machine_config("remote-a", &[]), machine_config("remote-b", &[])]);
        let fetch = |c: &Value| {
            Ok(if c["id"] == "remote-a" { b"not json".to_vec() } else { blob(&status("remote-b", &[])) })
        };
        let result = api::fleet_collect(&p, &t.s(), Some(NOW), Some(&fetch));
        let row = |id: &str| result["machines"].as_array().unwrap().iter().find(|r| r["id"] == id).unwrap().clone();
        assert!(truthy(&row("remote-a")["error"]));
        assert!(row("remote-b")["error"].is_null());
        let views = api::fleet_views(&p, NOW, &t.s());
        let v = |id: &str| views.iter().find(|r| r["id"] == id).unwrap().clone();
        assert_eq!(v("remote-a")["eligible"], false);
        assert_eq!(v("remote-b")["eligible"], true);
    }
);

data_test!(
    /// test_fleet.py Collection.test_wrong_machine_version_or_invalid_counts_never_becomes_eligible
    wrong_machine_version_or_invalid_counts_never_becomes_eligible,
    |t| {
        let invalid = [
            status("other-host", &[]),
            st(&[("schema_version", json!(2))]),
            st(&[("schema_version", json!(true))]),
            st(&[("kind", json!("pool"))]),
            st(&[("slots", json!(true))]),
            st(&[("busy", json!(-1))]),
            st(&[("waiting", json!(-1))]),
            st(&[("waiting", json!("__INF__"))]),
            st(&[("readings", json!({"free_pct": "__NAN__"}))]),
            st(&[("readings", json!({"free_pct": 101}))]),
            st(&[("time", json!(NOW + 3600.0))]),
        ];
        for doc in invalid {
            let result = collect_raw(&t, blob(&doc));
            assert!(truthy(err0(&result)), "{doc}");
            assert_eq!(view0(&t)["eligible"], false, "{doc}");
        }
    }
);

data_test!(
    /// test_fleet.py Collection.test_malformed_deep_oversized_or_duplicate_json_fails_closed
    malformed_deep_oversized_or_duplicate_json_fails_closed,
    |t| {
        let duplicate = String::from_utf8(blob(&st(&[])))
            .unwrap()
            .replace("\"state\": \"GREEN\"", "\"state\": \"RED\", \"state\": \"GREEN\"");
        assert!(duplicate.contains("\"state\": \"RED\", \"state\": \"GREEN\""));
        let deep = [b"[".repeat(200), b"0".to_vec(), b"]".repeat(200)].concat();
        for raw in [b"{".to_vec(), b"\xff".to_vec(), deep, b" ".repeat((1 << 20) + 1), duplicate.into_bytes()] {
            let prefix = String::from_utf8_lossy(&raw[..raw.len().min(40)]).to_string();
            let result = collect_raw(&t, raw);
            assert!(truthy(err0(&result)), "{prefix}");
            assert_eq!(view0(&t)["eligible"], false, "{prefix}");
        }
    }
);

data_test!(
    /// test_fleet.py Collection.test_old_source_does_not_become_fresh_when_collected_now
    old_source_does_not_become_fresh_when_collected_now,
    |t| {
        let result = collect_raw(&t, blob(&st(&[("time", json!(NOW - 600.0))])));
        assert!(truthy(err0(&result)));
        assert_eq!(view0(&t)["eligible"], false);
        let s = t.s();
        let records = api::fleet_resources(&fleet_profile(&t, &[]), NOW, &s);
        let rows: Vec<Value> = records.iter().map(|r| decide::resource_row(r, NOW, &s)).collect();
        assert_eq!(rows[0]["fresh"], false);
        assert_eq!(rows[0]["state"], "UNKNOWN");
    }
);

data_test!(
    /// test_fleet.py Collection.test_old_collection_does_not_trust_a_previously_healthy_peer
    old_collection_does_not_trust_a_previously_healthy_peer,
    |t| {
        collect(&t, None, None, NOW);
        let mut cached = fleet_json(&t);
        cached["machines"][0]["status"]["time"] = json!(NOW + 600.0);
        t.write(&t.path(&["fleet.json"]), &cached.to_string());
        assert_eq!(view(&t, None, NOW + 600.0)["eligible"], false);
    }
);

data_test!(
    /// test_fleet.py Collection.test_source_modes_and_states_gate_remote_launches
    source_modes_and_states_gate_remote_launches,
    |t| {
        for (state, mode, expected) in [
            ("GREEN", "act", true),
            ("STEADY", "act", true),
            ("AMBER", "act", false),
            ("RED", "act", false),
            ("UNKNOWN", "act", false),
            ("GREEN", "safe", false),
            ("GREEN", "off", false),
            ("GREEN", "observe", false),
            ("GREEN", "dry", false),
        ] {
            collect_raw(&t, blob(&st(&[("state", json!(state)), ("mode", json!(mode))])));
            assert_eq!(view0(&t)["eligible"], expected, "{state} {mode}");
        }
    }
);

data_test!(
    /// test_fleet.py Collection.test_cached_views_and_resources_do_not_perform_network_reads (the results; the
    /// mocks of collect/build_opener/Popen are NOT-PORTED: the status_url is example.invalid and is never fetched)
    cached_views_and_resources_do_not_perform_network_reads,
    |t| {
        collect(&t, None, None, NOW);
        let v = view0(&t);
        let records = api::fleet_resources(&fleet_profile(&t, &[]), NOW, &t.s());
        assert_eq!(v["eligible"], true);
        assert_eq!(records[0]["resource"], "machine");
        assert_eq!(records[0]["id"], "remote-a");
        assert_eq!(records[0]["location"], "remote");
    }
);

data_test!(
    /// test_fleet.py Collection.test_fifo_or_symlink_cache_never_blocks_or_supplies_a_candidate
    fifo_or_symlink_cache_never_blocks_or_supplies_a_candidate,
    |t| {
        let cache = t.path(&["fleet.json"]);
        let made = std::process::Command::new("mkfifo").arg(&cache).status().unwrap();
        assert!(made.success());
        let started = Instant::now();
        assert_eq!(view0(&t)["eligible"], false);
        assert!(started.elapsed() < Duration::from_secs(1));
        std::fs::remove_file(&cache).unwrap();
        let target = t.root.join("untrusted-cache.json");
        std::fs::write(&target, "{}").unwrap();
        std::os::unix::fs::symlink(&target, &cache).unwrap();
        assert_eq!(view0(&t)["eligible"], false);
    }
);

data_test!(
    /// test_fleet.py Collection.test_url_or_query_secrets_are_not_written_to_cache
    url_or_query_secrets_are_not_written_to_cache,
    |t| {
        let secret = "query-secret-never-store";
        let url = format!("https://example.invalid/status.json?token={secret}");
        let p = fleet_profile(&t, &[cfg(&[("status_url", json!(url))])]);
        let fail = |c: &Value| Err(format!("request failed for {}", c["status_url"].as_str().unwrap()));
        let result = api::fleet_collect(&p, &t.s(), Some(NOW), Some(&fail));
        assert!(truthy(err0(&result)));
        assert!(!result.to_string().contains(secret));
        assert!(!std::fs::read_to_string(t.path(&["fleet.json"])).unwrap().contains(secret));
        assert!(!json!(api::fleet_resources(&p, NOW, &t.s())).to_string().contains(secret));
    }
);

data_test!(
    /// test_fleet.py Collection.test_endpoint_echoed_by_remote_status_is_scrubbed
    endpoint_echoed_by_remote_status_is_scrubbed,
    |t| {
        let secret = "endpoint-secret-never-store";
        let url = format!("https://example.invalid/status.json?token={secret}");
        let p = fleet_profile(&t, &[cfg(&[("status_url", json!(url))])]);
        let echo = st(&[("reasons", json!([format!("requested {url}")]))]);
        let result = collect(&t, Some(p), Some(blob(&echo)), NOW);
        assert!(err0(&result).is_null());
        assert!(!result.to_string().contains(secret));
        assert!(!std::fs::read_to_string(t.path(&["fleet.json"])).unwrap().contains(secret));
    }
);

data_test!(
    /// test_fleet.py Collection.test_cache_is_revalidated_and_a_forged_eligible_flag_does_not_revive_it
    cache_is_revalidated_and_a_forged_eligible_flag_does_not_revive_it,
    |t| {
        collect(&t, None, None, NOW);
        let mut cached = fleet_json(&t);
        cached["machines"][0]["eligible"] = json!(true);
        cached["machines"][0]["status"]["machine_id"] = json!("wrong-host");
        t.write(&t.path(&["fleet.json"]), &cached.to_string());
        assert_eq!(view0(&t)["eligible"], false);
    }
);

data_test!(
    /// test_fleet.py Collection.test_success_payload_cannot_store_query_tokens_in_arbitrary_keys
    success_payload_cannot_store_query_tokens_in_arbitrary_keys,
    |t| {
        let secret = "query-secret-never-store";
        let c = cfg(&[("status_url", json!(format!("https://example.invalid/status.json?token={secret}")))]);
        let mut cap = Map::new();
        cap.insert(secret.into(), json!(1));
        let mut load = Map::new();
        load.insert(secret.into(), json!(2));
        let mut readings = Map::new();
        readings.insert("free_pct".into(), json!(80));
        readings.insert(secret.into(), json!(3));
        let response = st(&[("capacity", json!(cap)), ("load", json!(load)), ("readings", json!(readings))]);
        let result = collect(&t, Some(fleet_profile(&t, &[c])), Some(blob(&response)), NOW);
        assert!(err0(&result).is_null());
        assert!(!result.to_string().contains(secret));
    }
);

data_test!(
    /// test_fleet.py Collection.test_remote_command_comes_from_profile_and_keeps_each_argument_one_word
    remote_command_comes_from_profile_and_keeps_each_argument_one_word,
    |t| {
    let c = cfg(&[(
        "start_argv",
        json!(["run-job", "--branch", "{branch}", "--kind", "{kind}"]),
    )]);
    let branch = "b;touch nope $(false)";
    let commands = api::fleet_commands(
        &c,
        &json!({"kind": "go-test", "branch": branch, "shards": 1}),
    );
    assert_eq!(commands.len(), 1);
    let local = shlex_split(&commands[0]);
    assert_eq!(local[..2], ["ssh", "remote-a"]);
    assert_eq!(
        shlex_split(&local[2]),
        ["run-job", "--branch", branch, "--kind", "go-test"]
    );
    }
);

data_test!(
    /// test_fleet.py Collection.test_source_does_not_choose_executable_or_change_local_runtime_files
    source_does_not_choose_executable_or_change_local_runtime_files,
    |t| {
        let protected = ["settings.toml", "safe.json", "off.json", "state/paused.json"];
        let mut before = Vec::new();
        for name in protected {
            let path = t.data.join(name);
            if !path.exists() {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, format!("fixture {name}")).unwrap();
            }
            before.push(std::fs::read(&path).unwrap());
        }
        let malicious = st(&[("start_argv", json!(["touch", "/tmp/should-not-exist"]))]);
        let result = collect_raw(&t, blob(&malicious));
        assert!(truthy(err0(&result)));
        let after: Vec<Vec<u8>> = protected.iter().map(|n| std::fs::read(t.data.join(n)).unwrap()).collect();
        assert_eq!(after, before);
    }
);

data_test!(
    /// test_fleet.py Collection.test_status_with_no_available_slots_is_not_scheduled
    status_with_no_available_slots_is_not_scheduled,
    |t| {
        collect_raw(&t, blob(&st(&[("slots", json!(0))])));
        assert_eq!(view0(&t)["eligible"], false);
    }
);

data_test!(
    /// test_fleet.py Collection.test_unknown_queue_slots_are_collected_but_never_scheduled
    unknown_queue_slots_are_collected_but_never_scheduled,
    |t| {
        for over in [vec![("slots", Value::Null)], vec![("slots", Value::Null), ("mode", json!("observe"))]] {
            let what = format!("{over:?}");
            let result = collect_raw(&t, blob(&st(&over)));
            assert!(err0(&result).is_null(), "{what}");
            assert!(result["machines"][0]["status"]["slots"].is_null(), "{what}");
            let v = view0(&t);
            assert_eq!(v["state"], "GREEN", "{what}");
            assert_eq!(v["eligible"], false, "{what}");
            assert!(v["wait_minutes"].is_null(), "{what}");
            let s = t.s();
            let resource = api::fleet_resources(&fleet_profile(&t, &[]), NOW, &s).remove(0);
            assert!(resource["capacity"]["total"].is_null(), "{what}");
            assert!(resource["capacity"]["left"].is_null(), "{what}");
            // a busy RED local machine and no pools: only the peer could take work
            let mut ctx = context("RED", 60);
            ctx["machines"] = json!(api::fleet_views(&fleet_profile(&t, &[]), NOW, &s));
            let placed = decide::place_fleet(&json!({"kind": "go-test", "shards": 1}), &ctx, &s);
            assert_eq!(placed["place"], "WAIT", "{what}");
            assert_ne!(placed.get("candidate"), Some(&json!("remote-a")), "{what}");
        }
    }
);

data_test!(
    /// test_fleet.py Collection.test_missing_queue_slots_still_fail_closed
    missing_queue_slots_still_fail_closed,
    |t| {
        let mut doc = st(&[]);
        doc.as_object_mut().unwrap().remove("slots");
        let result = collect_raw(&t, blob(&doc));
        assert!(result["machines"][0]["status"].is_null());
        assert_eq!(view0(&t)["state"], "UNKNOWN");
    }
);

data_test!(
    /// test_fleet.py Collection.test_malformed_queue_counts_still_fail_closed
    malformed_queue_counts_still_fail_closed,
    |t| {
        for (k, v) in [
            ("slots", json!(-1)),
            ("slots", json!(true)),
            ("slots", json!(1.0)),
            ("slots", json!(1025)),
            ("busy", Value::Null),
            ("waiting", Value::Null),
            ("busy", json!(-1)),
            ("waiting", json!(false)),
        ] {
            let result = collect_raw(&t, blob(&st(&[(k, v.clone())])));
            assert!(result["machines"][0]["status"].is_null(), "{k}={v}");
            assert_eq!(view0(&t)["eligible"], false, "{k}={v}");
        }
    }
);

data_test!(
    /// test_fleet.py Collection.test_fetch_worker_deadline_kills_and_reaps_without_putting_url_in_argv (black box: a
    /// loopback server that never answers; the fetch fails within its deadline and no process argv shows the URL token.
    /// The Popen mock's kill/communicate counts are NOT-PORTED)
    fetch_worker_deadline_kills_and_reaps_without_putting_url_in_argv,
    |t| {
    let stall: mm_tests_ext::Respond = Arc::new(|_w, _req, release| {
        release.wait(Duration::from_secs(20));
    });
    let server = FakeHttp::start(stall);
    let token = "secret-do-not-log";
    let c = cfg(&[
        (
            "status_url",
            json!(format!("{}/status.json?token={token}", server.url)),
        ),
        ("timeout_s", json!(1)),
    ]);
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watcher = {
        let done = Arc::clone(&done);
        std::thread::spawn(move || {
            let mut seen = false;
            while !done.load(std::sync::atomic::Ordering::SeqCst) {
                let out = std::process::Command::new("ps")
                    .args(["-axww", "-o", "command="])
                    .output()
                    .unwrap();
                seen |= String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .any(|l| l.contains(token) && !l.contains("ps "));
                std::thread::sleep(Duration::from_millis(50));
            }
            seen
        })
    };
    let started = Instant::now();
    let result = api::fleet_fetch(&c);
    let elapsed = started.elapsed();
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(
        !watcher.join().unwrap(),
        "the URL token showed in a process argv"
    );
    assert!(result.is_err());
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    drop(server);
    }
);

data_test!(
    /// test_fleet.py Collection.test_loopback_transport_reads_status_but_never_follows_redirects_or_large_bodies
    loopback_transport_reads_status_but_never_follows_redirects_or_large_bodies,
    |t| {
        let body = blob(&st(&[]));
        let respond: mm_tests_ext::Respond = Arc::new(move |w, req, _release| {
            let head = match req.path.as_str() {
                "/redirect" => "HTTP/1.0 302 Found\r\nLocation: /redirect-target\r\n\r\n".to_string(),
                "/large" => format!("HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n", (1 << 20) + 1),
                _ => format!(
                    "HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                ),
            };
            let _ = w.write_all(head.as_bytes());
            if !matches!(req.path.as_str(), "/redirect" | "/large") {
                let _ = w.write_all(&body);
            }
        });
        let server = FakeHttp::start(respond);
        for (path, expected) in [("/ok", true), ("/redirect", false), ("/large", false)] {
            let p = fleet_profile(&t, &[cfg(&[("status_url", json!(format!("{}{path}", server.url)))])]);
            let result = api::fleet_collect(&p, &t.s(), Some(NOW), None);
            assert_eq!(err0(&result).is_null(), expected, "{path} {result}");
        }
        assert!(!server.requests().iter().any(|r| r.path == "/redirect-target"));
    }
);

// ------------------------------------------------------------------------------------------------ FleetPlacement

/// `context(local_state, local_wait)`.
fn context(local_state: &str, local_wait: u32) -> Value {
    let slots = 2;
    let mut q = json!({"slots": slots, "busy": [], "tickets": []});
    if local_wait > 0 {
        q["busy"] = json!(
            (0..slots)
                .map(|_| json!({"kind": "go-test", "since": NOW}))
                .collect::<Vec<_>>()
        );
        q["tickets"] = json!(
            (0..2)
                .map(|_| json!({"kind": "go-test"}))
                .collect::<Vec<_>>()
        );
    }
    let median = if local_wait > 0 {
        json!(f64::from(local_wait) / 2.0)
    } else {
        json!(10)
    };
    json!({"now": NOW, "wide_kind": "wide", "kinds": {"machine_only": {"other": "machine only"}, "pool": {"go-test": 8}},
           "machine": {"id": "local", "state": local_state, "reasons": ["fixture"], "free_pct": 80, "queue": q,
                       "medians": {"go-test": median}},
           "pools": [], "machines": []})
}

/// `remote(ident, wait, **over)`.
fn remote(ident: &str, wait: u32, over: &[(&str, Value)]) -> Value {
    mm_tests_ext::with(
        json!({"id": ident, "state": "GREEN", "reasons": ["fixture"], "eligible": true,
               "kinds": {"go-test": 8, "other": 1}, "wait_minutes": wait}),
        over,
    )
}

fn settings() -> Settings {
    base_settings(&[])
}

/// `FleetPlacement.place(ctx, **req)`.
fn place(ctx: &Value, over: &[(&str, Value)]) -> Value {
    let req = mm_tests_ext::with(json!({"kind": "go-test", "shards": 1}), over);
    decide::place_fleet(&req, ctx, &settings())
}

fn pc(result: &Value) -> (String, String) {
    (
        result["place"].as_str().unwrap().to_string(),
        result["candidate"].as_str().unwrap_or("").to_string(),
    )
}

/// test_fleet.py FleetPlacement.test_no_remote_candidates_exactly_preserves_local_contract
#[test]
fn no_remote_candidates_exactly_preserves_local_contract() {
    for state in ["GREEN", "AMBER", "RED"] {
        let ctx = context(state, 30);
        let req = json!({"kind": "go-test", "shards": 1});
        assert_eq!(
            place(&ctx, &[]),
            decide::place(&req, &ctx, &settings()),
            "{state}"
        );
    }
}

/// test_fleet.py FleetPlacement.test_fleet_and_native_unit_pools_share_placement_and_fail_over
#[test]
fn fleet_and_native_unit_pools_share_placement_and_fail_over() {
    let mut ctx = context("RED", 0);
    ctx["machines"] = json!([remote("remote-a", 0, &[])]);
    ctx["pools"] = json!([{"id": "credits", "generic": true, "unit": "credits", "capacity_left": 80, "reserve": 10,
                           "plan_cost": 1, "job_cost": 2, "source": "fixture", "stop_active": false,
                           "guard_why": null}]);
    assert_eq!(pc(&place(&ctx, &[])), ("MACHINE".into(), "remote-a".into()));
    ctx["machines"][0]["eligible"] = json!(false);
    assert_eq!(pc(&place(&ctx, &[])), ("POOL".into(), "credits".into()));
    ctx["pools"][0]["capacity_left"] = json!(12);
    assert_eq!(place(&ctx, &[])["place"], "WAIT");
}

/// test_fleet.py FleetPlacement.test_idle_local_machine_wins_tie
#[test]
fn idle_local_machine_wins_tie() {
    let mut ctx = context("GREEN", 0);
    ctx["machines"] = json!([remote("remote-a", 0, &[])]);
    assert_eq!(pc(&place(&ctx, &[])), ("MACHINE".into(), "local".into()));
}

/// test_fleet.py FleetPlacement.test_fast_remote_relieves_busy_local_machine
#[test]
fn fast_remote_relieves_busy_local_machine() {
    let mut ctx = context("GREEN", 60);
    ctx["machines"] = json!([remote("slow", 5, &[]), remote("fast", 0, &[])]);
    assert_eq!(pc(&place(&ctx, &[])), ("MACHINE".into(), "fast".into()));
}

/// test_fleet.py FleetPlacement.test_pool_is_preferred_to_a_long_remote_queue
#[test]
fn pool_is_preferred_to_a_long_remote_queue() {
    let mut ctx = context("RED", 60);
    ctx["machines"] = json!([remote("remote-a", 60, &[])]);
    ctx["pools"] = json!([{"id": "ci", "minutes_left": 5000, "minutes_source": "fixture", "plan_minutes": 1,
                           "job_minutes": 10, "reserve_minutes": 1, "guard": "skip", "guard_why": null,
                           "stop_active": false}]);
    assert_eq!(pc(&place(&ctx, &[])), ("POOL".into(), "ci".into()));
}

/// test_fleet.py FleetPlacement.test_stale_wrong_kind_or_excess_shards_never_selects_remote
#[test]
fn stale_wrong_kind_or_excess_shards_never_selects_remote() {
    for (candidate, req) in [
        (remote("remote-a", 0, &[("eligible", json!(false))]), vec![]),
        (
            remote("remote-a", 0, &[("kinds", json!({"py-suite": 1}))]),
            vec![],
        ),
        (remote("remote-a", 0, &[]), vec![("shards", json!(9))]),
        (remote("remote-a", 0, &[("state", json!("RED"))]), vec![]),
    ] {
        let mut ctx = context("RED", 60);
        ctx["machines"] = json!([candidate.clone()]);
        assert_eq!(place(&ctx, &req)["place"], "WAIT", "{candidate} {req:?}");
    }
}

/// test_fleet.py FleetPlacement.test_agent_and_wide_checks_stay_local
#[test]
fn agent_and_wide_checks_stay_local() {
    let mut ctx = context("RED", 60);
    ctx["machines"] = json!([remote("remote-a", 0, &[])]);
    for req in [
        vec![("agents", json!(2))],
        vec![("wide", json!(true))],
        vec![("kind", json!("wide"))],
    ] {
        assert_eq!(place(&ctx, &req)["place"], "WAIT", "{req:?}");
    }
}

/// test_fleet.py FleetPlacement.test_machine_only_kind_can_use_an_explicitly_supported_machine
#[test]
fn machine_only_kind_can_use_an_explicitly_supported_machine() {
    let mut ctx = context("RED", 60);
    ctx["machines"] = json!([remote("remote-a", 0, &[])]);
    assert_eq!(
        pc(&place(&ctx, &[("kind", json!("other"))])),
        ("MACHINE".into(), "remote-a".into())
    );
}
