// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_monitoring.py (the read-only monitoring HTTP server: core/mmserve.py; crate mm-export, C12).
//!
//! Every request goes to a server on loopback in this process; nothing leaves the machine. The Python tests patch the
//! server clock, `CONNECTION_WALL_S` and `mmprometheus.export`; the Rust tests use `api::Serve::set_now` and
//! `api::ServeHooks` (C12 test hooks). NOT-PORTED.md lists the CLI cases and the dropped mocks.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

#[path = "common/export_api.rs"]
mod api;

use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use api::{Serve, ServeHooks};
use mm_tests_ext::{
    HttpReply, TempData, base_settings, code_dir, data_test, file_tree, http_request, http_send,
    machine_config, now, plist_dict, status_rec,
};
use serde_json::{Map, Value, json};

const UNAVAILABLE: &[u8] = b"monitoring data unavailable\n";

/// `Hosting.write_status(**over)`: a fresh status record of this machine in status.json.
fn write_status(t: &TempData, over: &[(&str, Value)]) -> Value {
    let mut all: Vec<(&str, Value)> = vec![("machine_id", t.profile()["machine_id"].clone())];
    all.extend(over.iter().cloned());
    let doc = status_rec(now(), &all);
    std::fs::write(t.path(&["status.json"]), doc.to_string()).unwrap();
    doc
}

/// `Hosting.host(bind)`: None (the test prints "skipped:") when loopback sockets are not allowed.
fn host(t: &TempData, bind: &str, hooks: ServeHooks) -> Option<Serve> {
    match Serve::start(&t.profile(), bind, hooks) {
        Ok(s) => Some(s),
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            println!("skipped: loopback sockets unavailable in command sandbox");
            None
        }
        Err(e) => panic!("server start: {e}"),
    }
}

/// `with self.host() as server` end: the serving thread must stop.
fn stop(server: Serve) {
    assert!(server.stop(), "the serving thread is still alive");
}

/// `Hosting.request(server, path, method, headers)`.
fn request(server: &Serve, path: &str, method: &str, headers: &[(&str, &str)]) -> HttpReply {
    http_request("127.0.0.1", server.port(), method, path, headers)
}

fn get(server: &Serve, path: &str) -> HttpReply {
    request(server, path, "GET", &[])
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn local_cfg(t: &TempData, url: &str) -> Value {
    machine_config(
        t.profile()["machine_id"].as_str().unwrap(),
        &[("status_url", json!(url)), ("stale_after_s", json!(60))],
    )
}

data_test!(
    /// test_monitoring.py Hosting.test_metrics_content_type_headers_and_head
    metrics_content_type_headers_and_head,
    |t| {
        write_status(&t, &[]);
        let Some(server) = host(&t, "127.0.0.1", ServeHooks::default()) else { return };
        let r = get(&server, "/metrics");
        assert_eq!(r.status, 200);
        assert_eq!(r.header("Content-Type"), Some(api::serve_content_type().as_str()));
        assert_eq!(r.header("Cache-Control"), Some("no-store"));
        assert_eq!(r.header("X-Content-Type-Options"), Some("nosniff"));
        assert_eq!(r.header("Connection"), Some("close"));
        assert_eq!(r.header("Content-Length").unwrap().parse::<usize>().unwrap(), r.body.len());
        assert!(contains(&r.body, b"machine_manager_memory_available_ratio"));
        let h = request(&server, "/metrics", "HEAD", &[]);
        assert_eq!(h.status, 200);
        assert!(h.header("Content-Length").unwrap().parse::<usize>().unwrap() > 0);
        assert_eq!(h.body, b"");
        stop(server);
    }
);

data_test!(
    /// test_monitoring.py Hosting.test_staleness_is_recomputed_without_refreshing_source
    staleness_is_recomputed_without_refreshing_source,
    |t| {
        let original = write_status(&t, &[("time", json!(1_800_000_000))]);
        let Some(server) = host(&t, "127.0.0.1", ServeHooks::default()) else { return };
        let when = original["time"].as_f64().unwrap();
        server.set_now(Some(when));
        assert!(contains(&get(&server, "/metrics").body, b"machine_manager_memory_available_ratio"));
        assert_eq!(get(&server, "/status.json").status, 200);
        server.set_now(Some(when + 10000.0));
        let r = get(&server, "/metrics");
        assert_eq!(r.status, 200); // Prometheus must retain the health/freshness series
        assert!(contains(&r.body, b"machine_manager_machine_status_fresh{machine_id=\"test-machine\"} 0"));
        assert!(!contains(&r.body, b"machine_manager_memory_available_ratio"));
        assert_eq!(get(&server, "/status.json").status, 503);
        server.set_now(None);
        stop(server);
        let disk: Value = serde_json::from_str(&std::fs::read_to_string(t.path(&["status.json"])).unwrap()).unwrap();
        assert_eq!(disk, original);
    }
);

data_test!(
    /// test_monitoring.py Hosting.test_status_exposes_only_selected_fields_and_keeps_source_time
    status_exposes_only_selected_fields_and_keeps_source_time,
    |t| {
        let doc = write_status(
            &t,
            &[
                ("reasons", json!(["private reason"])),
                ("heartbeat", json!({"pid": 22, "tick": 1, "note": "private note"})),
                ("capacity", json!({"private": "secret"})),
                ("load", json!({"private": "secret"})),
                ("mode", json!("act")),
            ],
        );
        let Some(server) = host(&t, "127.0.0.1", ServeHooks::default()) else { return };
        let r = get(&server, "/status.json");
        assert_eq!((r.status, r.header("Content-Type")), (200, Some("application/json")));
        let public: Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(public["time"], doc["time"]);
        assert_eq!(public["facts"]["ram_mb"], doc["facts"]["ram_mb"]);
        for key in ["heartbeat", "capacity", "load", "cpu_model"] {
            assert!(!contains(&r.body, format!("\"{key}\":").as_bytes()), "{key}");
        }
        assert!(!contains(&r.body, b"private"));
        assert_eq!(public.get("reasons"), Some(&json!([])));
        let cfg = local_cfg(&t, "http://localhost/status.json");
        assert_eq!(api::fleet_validate_status(&public, &cfg, now()).unwrap()["slots"], doc["slots"]);
        stop(server);
    }
);

data_test!(
    /// test_monitoring.py Hosting.test_invalid_identity_queue_counts_and_files_fail_closed
    invalid_identity_queue_counts_and_files_fail_closed,
    |t| {
        let Some(server) = host(&t, "127.0.0.1", ServeHooks::default()) else { return };
        for (k, v) in [
            ("machine_id", json!("other")),
            ("schema_version", json!(2)),
            ("slots", json!(-1)),
            ("slots", json!(true)),
            ("slots", json!(1.5)),
            ("busy", Value::Null),
            ("waiting", json!(-1)),
            ("slots", json!("missing")),
            ("time", json!(now() + 1000.0)),
            ("readings", json!({"free_pct": "bad"})),
        ] {
            let mut doc = write_status(&t, &[(k, v.clone())]);
            if k == "slots" && v == "missing" {
                // an absent field is not an explicit unknown
                doc.as_object_mut().unwrap().remove("slots");
                std::fs::write(t.path(&["status.json"]), doc.to_string()).unwrap();
            }
            assert_eq!(get(&server, "/status.json").status, 503, "{k}={v}");
        }
        let path = t.path(&["status.json"]);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(get(&server, "/status.json").status, 503);
        std::os::unix::fs::symlink(t.path(&["settings.toml"]), &path).unwrap();
        assert_eq!(get(&server, "/status.json").status, 503);
        stop(server);
    }
);

data_test!(
    /// test_monitoring.py Hosting.test_unknown_queue_slots_are_published_as_unknown
    unknown_queue_slots_are_published_as_unknown,
    |t| {
        // An observe-only machine has no readable queue: slots is null, busy/waiting are 0 (status.schema.json).
        write_status(
            &t,
            &[("slots", Value::Null), ("busy", json!(0)), ("waiting", json!(0)), ("mode", json!("observe"))],
        );
        let Some(server) = host(&t, "127.0.0.1", ServeHooks::default()) else { return };
        let r = get(&server, "/status.json");
        assert_eq!(r.status, 200);
        let public: Value = serde_json::from_slice(&r.body).unwrap();
        assert!(public["slots"].is_null()); // never replaced by an invented count
        assert!(public.as_object().unwrap().contains_key("slots"));
        let cfg = local_cfg(&t, "http://localhost/status.json");
        assert!(api::fleet_validate_status(&public, &cfg, now()).unwrap()["slots"].is_null());
        assert!(!contains(&get(&server, "/metrics").body, b"machine_manager_queue_slots{"));
        stop(server);
    }
);

data_test!(
    /// test_monitoring.py Hosting.test_health_is_independent_of_status_or_settings
    health_is_independent_of_status_or_settings,
    |t| {
        std::fs::write(t.path(&["settings.toml"]), "[broken").unwrap();
        let Some(server) = host(&t, "127.0.0.1", ServeHooks::default()) else { return };
        let h = get(&server, "/-/healthy");
        assert_eq!((h.status, h.body.as_slice()), (200, b"ok\n".as_slice()));
        assert_eq!(get(&server, "/metrics").status, 200);
        assert_eq!(get(&server, "/status.json").status, 503);
        stop(server);
    }
);

data_test!(
    /// test_monitoring.py Hosting.test_only_exact_paths_are_served
    only_exact_paths_are_served,
    |t| {
        write_status(&t, &[]);
        let Some(server) = host(&t, "127.0.0.1", ServeHooks::default()) else { return };
        for path in [
            "/",
            "/settings.toml",
            "/resources.json",
            "/fleet.json",
            "/../status.json",
            "/%73tatus.json",
            "//metrics",
            "//status.json",
            "/metrics?file=settings.toml",
            "/status.json?token=secret",
        ] {
            assert_eq!(get(&server, path).status, 404, "{path}");
        }
        stop(server);
    }
);

data_test!(
    /// test_monitoring.py Hosting.test_methods_cannot_write_or_control
    methods_cannot_write_or_control,
    |t| {
        write_status(&t, &[]);
        let Some(server) = host(&t, "127.0.0.1", ServeHooks::default()) else { return };
        for method in ["POST", "PUT", "PATCH", "DELETE", "OPTIONS"] {
            let r = request(&server, "/metrics", method, &[]);
            assert_eq!(r.status, 405, "{method}");
            assert_eq!(r.header("Allow"), Some("GET, HEAD"), "{method}");
            assert!(!contains(&r.body, b"Traceback"), "{method}");
        }
        stop(server);
    }
);

data_test!(
    /// test_monitoring.py Hosting.test_host_header_rejects_dns_rebinding_and_duplicates
    host_header_rejects_dns_rebinding_and_duplicates,
    |t| {
        let Some(server) = host(&t, "127.0.0.1", ServeHooks::default()) else { return };
        for h in ["public.example", "localhost.evil", "127.0.0.1.evil", "user@localhost", "0.0.0.0"] {
            assert_eq!(request(&server, "/-/healthy", "GET", &[("Host", h)]).status, 403, "{h}");
        }
        for hosts in [&[][..], &["localhost", "localhost"][..]] {
            let mut raw = String::from("GET /-/healthy HTTP/1.1\r\nAccept-Encoding: identity\r\n");
            for h in hosts {
                raw.push_str(&format!("Host: {h}\r\n"));
            }
            raw.push_str("\r\n");
            assert_eq!(http_send("127.0.0.1", server.port(), raw.as_bytes()).status, 403, "{hosts:?}");
        }
        stop(server);
    }
);

data_test!(
    /// test_monitoring.py Hosting.test_requests_do_not_collect_sample_spawn_or_write (the black-box part: every file
    /// under the data folder is unchanged; the Python mocks of collect/Popen/getfqdn/write_atomic are NOT-PORTED)
    requests_do_not_collect_sample_spawn_or_write,
    |t| {
        write_status(&t, &[]);
        let before = file_tree(&t.data);
        let Some(server) = host(&t, "127.0.0.1", ServeHooks::default()) else { return };
        for path in ["/metrics", "/status.json", "/-/healthy"] {
            assert_eq!(get(&server, path).status, 200, "{path}");
        }
        stop(server);
        assert_eq!(file_tree(&t.data), before);
    }
);

data_test!(
    /// test_monitoring.py Hosting.test_actual_http_status_is_accepted_by_fleet_transport (loopback only)
    actual_http_status_is_accepted_by_fleet_transport,
    |t| {
        write_status(&t, &[("mode", json!("act"))]);
        let Some(server) = host(&t, "127.0.0.1", ServeHooks::default()) else { return };
        let ident = t.profile()["machine_id"].as_str().unwrap().to_string();
        let mut profile: Map<String, Value> = t.profile();
        profile.insert("machine_id".into(), json!("central"));
        let url = format!("http://127.0.0.1:{}/status.json", server.port());
        profile.insert("machines".into(), json!([machine_config(&ident, &[("status_url", json!(url))])]));
        let rec = api::fleet_collect(&profile, &base_settings(&[]), None, None);
        assert!(rec["machines"][0]["error"].is_null());
        assert_eq!(api::fleet_cached_statuses(&profile, now())[0].1["machine_id"], json!(ident));
        // A later failed endpoint replaces the good cached status, never renews it.
        std::fs::remove_file(t.path(&["status.json"])).unwrap();
        let rec = api::fleet_collect(&profile, &base_settings(&[]), None, None);
        assert!(rec["machines"][0]["status"].is_null());
        stop(server);
    }
);

data_test!(
    /// test_monitoring.py Hosting.test_response_limit_and_errors_do_not_disclose_internal_details
    response_limit_and_errors_do_not_disclose_internal_details,
    |t| {
        let big = "x".repeat(api::serve_response_bytes() + 1);
        let hooks: [api::ExportHook; 3] = [
            Arc::new(move || Ok((big.clone(), true))),
            Arc::new(|| Err("OSError: private/path and token".into())),
            Arc::new(|| Err("E_PROFILE private; fix: fix".into())),
        ];
        for hook in hooks {
            let Some(server) = host(&t, "127.0.0.1", ServeHooks { export: Some(hook), ..ServeHooks::default() })
            else {
                return;
            };
            let r = get(&server, "/metrics");
            assert_eq!((r.status, r.body.as_slice()), (503, UNAVAILABLE));
            stop(server);
        }
    }
);

data_test!(
    /// test_monitoring.py Hosting.test_slow_dripping_connections_have_a_wall_deadline
    slow_dripping_connections_have_a_wall_deadline,
    |t| {
        let hooks = ServeHooks { connection_wall_s: Some(0.3), ..ServeHooks::default() };
        let Some(server) = host(&t, "127.0.0.1", hooks) else { return };
        let mut conn = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        conn.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
        let stop_drip = Arc::new(AtomicBool::new(false));
        let start = Instant::now();
        conn.write_all(b"GET /metrics HTTP/1.1\r\n").unwrap();
        let sender = {
            let mut c = conn.try_clone().unwrap();
            let stop_drip = Arc::clone(&stop_drip);
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_millis(50));
                    if stop_drip.load(Ordering::SeqCst) || c.write_all(b"x").is_err() {
                        break;
                    }
                }
            })
        };
        let mut one = [0u8; 1];
        match conn.read(&mut one) {
            Ok(n) => assert_eq!(n, 0, "the server must close, not answer"),
            // Closing a socket while its peer is still writing may produce RST instead of FIN. Both mean the wall
            // deadline ended the connection; a timeout must still fail.
            Err(e) if e.kind() == ErrorKind::ConnectionReset => {}
            Err(e) => panic!("no close within the wall deadline: {e}"),
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        // Keep the client open: releasing the worker must not depend on the client closing its read half.
        let until = Instant::now() + Duration::from_secs(1);
        while server.free_workers() < api::serve_connections() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(server.free_workers(), api::serve_connections());
        let h = get(&server, "/-/healthy");
        assert_eq!((h.status, h.body.as_slice()), (200, b"ok\n".as_slice()));
        stop_drip.store(true, Ordering::SeqCst);
        sender.join().unwrap();
        drop(conn);
        stop(server);
    }
);

data_test!(
    /// test_monitoring.py Hosting.test_connection_cap_drops_excess_without_starting_more_workers
    connection_cap_drops_excess_without_starting_more_workers,
    |t| {
        let Some(server) = host(&t, "127.0.0.1", ServeHooks::default()) else { return };
        let mut conns = Vec::new();
        for _ in 0..api::serve_connections() {
            let mut c = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
            c.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            c.write_all(b"GET /metrics HTTP/1.1\r\n").unwrap();
            conns.push(c);
        }
        let until = Instant::now() + Duration::from_secs(2);
        while server.free_workers() > 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(server.free_workers(), 0);
        let mut excess = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        excess.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut one = [0u8; 1];
        assert_eq!(excess.read(&mut one).unwrap(), 0);
        drop(excess);
        drop(conns);
        stop(server);
    }
);

data_test!(
    /// test_monitoring.py Hosting.test_ipv6_loopback_when_available
    ipv6_loopback_when_available,
    |t| {
        match Serve::start(&t.profile(), "::1", ServeHooks::default()) {
            Ok(server) => {
                let r = http_request("::1", server.port(), "GET", "/-/healthy", &[]);
                assert_eq!(r.status, 200);
                stop(server);
            }
            Err(e) if matches!(e.raw_os_error(), Some(49 | 97 | 99)) => println!("skipped: IPv6 loopback unavailable"),
            Err(e) if e.kind() == ErrorKind::PermissionDenied => println!("skipped: loopback sockets unavailable"),
            Err(e) => panic!("{e}"),
        }
    }
);

/// test_monitoring.py Examples.test_launchd_examples_parse_with_absolute_argv_and_separate_labels
#[test]
fn launchd_examples_parse_with_absolute_argv_and_separate_labels() {
    let mut labels = std::collections::BTreeSet::new();
    let dir = code_dir().join("monitoring").join("launchd");
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("plist") {
            continue;
        }
        let what = path.file_name().unwrap().to_string_lossy().to_string();
        let doc = plist_dict(&std::fs::read_to_string(&path).unwrap());
        let label = doc["Label"].as_str().unwrap().to_string();
        assert!(labels.insert(label), "{what}: duplicate label");
        assert!(
            doc["ProgramArguments"][0]
                .as_str()
                .unwrap()
                .starts_with("/ABS/"),
            "{what}"
        );
        assert_eq!(doc["Umask"], json!(0o077), "{what}");
    }
    assert_eq!(labels.len(), 5); // monitoring, prometheus, collect, storage, notify
}
