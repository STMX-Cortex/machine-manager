// SPDX-License-Identifier: Apache-2.0
//! Golden cases: the real Python results (tests/gen/gen_cases.py wrote tests/data/cases.json) against mm-export.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation,
    clippy::arithmetic_side_effects
)] // test code (PORT.md)

use mm_base::Settings;
use mm_export::fleet::MachineConfig;
use mm_export::prometheus::{self, Metrics, StorageEntry};
use mm_export::{fleet, prometheus_storage, storage_fleet, tailscale};
use mm_storage::num::Num;
use serde_json::{Value, json};

fn cases() -> Value {
    let text = include_str!("data/cases.json");
    serde_json::from_str(text).expect("cases.json")
}

fn settings(all: &Value) -> Settings {
    let flat = all["settings"].as_object().cloned().expect("settings");
    Settings::from_flat(flat).expect("settings from_flat")
}

fn each(all: &Value, name: &str) -> Vec<(Value, Value)> {
    all[name]
        .as_array()
        .unwrap_or_else(|| panic!("no cases {name}"))
        .iter()
        .map(|c| (c["in"].clone(), c["out"].clone()))
        .collect()
}

fn entries(v: &Value) -> Vec<StorageEntry> {
    v.as_array()
        .expect("storage list")
        .iter()
        .map(|e| StorageEntry {
            machine_id: e[0].as_str().expect("id").to_string(),
            snapshot: if e[1].is_null() {
                None
            } else {
                Some(e[1].clone())
            },
            fresh: e[2].as_bool().expect("fresh"),
        })
        .collect()
}

const NOW: f64 = 1_800_000_000.0;
const MID: &str = "test-machine";

fn first_difference(a: &str, b: &str) -> String {
    for (i, (x, y)) in a.lines().zip(b.lines()).enumerate() {
        if x != y {
            return format!("line {}:\n  rust:   {x}\n  python: {y}", i + 1);
        }
    }
    format!("line counts {} vs {}", a.lines().count(), b.lines().count())
}

#[test]
fn render_matches_python() {
    let all = cases();
    let s = settings(&all);
    for (n, (inp, out)) in each(&all, "render").into_iter().enumerate() {
        let peers: Vec<(String, Option<Value>)> = inp["peers"]
            .as_array()
            .expect("peers")
            .iter()
            .map(|p| {
                (
                    p[0].as_str().expect("peer id").to_string(),
                    if p[1].is_null() {
                        None
                    } else {
                        Some(p[1].clone())
                    },
                )
            })
            .collect();
        let (text, fresh) =
            prometheus::render(MID, &inp["status"], &inp["resources"], &peers, NOW, &s, &[])
                .expect("render");
        let want = out[0].as_str().expect("text");
        assert!(
            text == want,
            "render case {n}: {}",
            first_difference(&text, want)
        );
        assert_eq!(Value::Bool(fresh), out[1], "render case {n} fresh");
    }
}

#[test]
fn render_with_storage_matches_python() {
    let all = cases();
    let s = settings(&all);
    let status = all["render"][1]["in"]["status"].clone();
    for (n, (inp, out)) in each(&all, "render_storage").into_iter().enumerate() {
        // the generator renders machine() (the second render case's status) with no resources
        let (text, fresh) = prometheus::render(
            MID,
            &status,
            &Value::Null,
            &[],
            NOW,
            &s,
            &entries(&inp["storage"]),
        )
        .expect("render");
        let want = out[0].as_str().expect("text");
        assert!(
            text == want,
            "render_storage case {n}: {}",
            first_difference(&text, want)
        );
        assert_eq!(Value::Bool(fresh), out[1]);
    }
}

#[test]
fn storage_budget_matches_python() {
    let all = cases();
    for (n, (inp, out)) in each(&all, "storage_budget").into_iter().enumerate() {
        let mut m = Metrics::new();
        let limit = inp["limit"]
            .as_u64()
            .map(|l| usize::try_from(l).expect("limit"));
        let mut b = prometheus_storage::Budget::new(limit);
        prometheus_storage::add_all(&mut m, &entries(&inp["storage"]), &mut b);
        let text = m.text();
        let want = out[0].as_str().expect("text");
        assert!(
            text == want,
            "storage_budget case {n}: {}",
            first_difference(&text, want)
        );
        assert_eq!(json!(b.used), out[1], "storage_budget case {n} used");
    }
    for (inp, out) in each(&all, "fits") {
        let got = prometheus_storage::fits(
            inp["legacy"].as_u64().expect("l") as usize,
            inp["machines"].as_u64().expect("m") as usize,
        );
        assert_eq!(Value::Bool(got), out, "fits {inp}");
    }
    for (inp, out) in each(&all, "budget_for") {
        let got = prometheus_storage::budget_for(inp["legacy"].as_u64().expect("l") as usize).limit;
        assert_eq!(json!(got), out, "budget_for {inp}");
    }
}

#[test]
fn label_matches_python() {
    for (inp, out) in each(&cases(), "label") {
        assert_eq!(json!(prometheus::label(&inp["value"])), out, "label {inp}");
    }
}

#[test]
fn tunnel_matches_python() {
    for (inp, out) in each(&cases(), "tunnel") {
        let got = tailscale::tunnel(
            inp["peer"].as_str().expect("peer"),
            inp["user"].as_str().expect("user"),
            inp["port"].as_i64().expect("port"),
        );
        let got = got.map(|p| p.to_value()).unwrap_or(Value::Null);
        assert_eq!(got, out, "tunnel {inp}");
    }
}

#[test]
fn check_url_matches_python() {
    for (inp, out) in each(&cases(), "check_url") {
        let got = fleet::check_url(inp["url"].as_str().expect("url")).is_ok();
        assert_eq!(got, out == Value::Bool(true), "check_url {inp}");
    }
}

fn str_list(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|x| x.as_str().expect("word").to_string())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn commands_match_python() {
    for (inp, out) in each(&cases(), "commands") {
        let cfg = &inp["cfg"];
        let mut c = MachineConfig::for_status(
            cfg["id"].as_str().expect("id"),
            "https://example.invalid/",
            Num::Int(60),
        );
        c.start_argv = str_list(&cfg["start_argv"]);
        c.ssh_argv = cfg.get("ssh_argv").map(str_list);
        assert_eq!(
            json!(fleet::commands(&c, &inp["req"])),
            out,
            "commands {inp}"
        );
    }
}

#[test]
fn storage_snapshots_match_python() {
    let all = cases();
    for (inp, out) in each(&all, "build") {
        let got = storage_fleet::build(
            inp["id"].as_str().expect("id"),
            &inp["capacity"],
            &inp["io"],
        )
        .unwrap_or(Value::Null);
        assert_eq!(got, out, "build");
    }
    for (inp, out) in each(&all, "valid") {
        assert_eq!(
            Value::Bool(storage_fleet::valid(&inp["doc"])),
            out,
            "valid {}",
            inp["doc"]
        );
    }
    for (inp, out) in each(&all, "dumps") {
        let got = if storage_fleet::valid(&inp["doc"]) {
            json!(storage_fleet::dumps(&inp["doc"]))
        } else {
            Value::Null
        };
        assert_eq!(got, out, "dumps");
    }
    for (inp, out) in each(&all, "peer_snapshot") {
        let got = storage_fleet::peer_snapshot(
            &inp["doc"],
            inp["id"].as_str().expect("id"),
            inp["stale"].as_f64().expect("stale"),
            inp["now"].as_f64().expect("now"),
        );
        assert_eq!(
            got.unwrap_or(Value::Null),
            out,
            "peer_snapshot now={} id={}",
            inp["now"],
            inp["id"]
        );
    }
    for (inp, out) in each(&all, "clean_text") {
        assert_eq!(
            Value::Bool(storage_fleet::clean_text(&inp["doc"])),
            out,
            "clean_text {}",
            inp["doc"]
        );
    }
    for (inp, out) in each(&all, "complete") {
        assert_eq!(Value::Bool(storage_fleet::complete(&inp["doc"])), out);
    }
}

fn code_env() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let root = std::fs::canonicalize(root).expect("repository root");
    mm_base::paths::set_env("MM_CODE", &root.to_string_lossy());
}

fn cfg_view(c: &MachineConfig) -> Value {
    let n = mm_export::json::number_value;
    json!({"id": c.id, "status_url": c.status_url, "storage_url": c.storage_url, "timeout_s": n(c.timeout_s),
        "stale_after_s": n(c.stale_after_s), "job_minutes": n(c.job_minutes),
        "storage_stale_after_s": n(c.storage_stale_after_s), "kinds": c.kinds, "start_argv": c.start_argv,
        "ssh_argv": c.ssh_argv})
}

#[test]
fn configs_match_python() {
    code_env();
    for (inp, out) in each(&cases(), "configs") {
        let profile = inp["profile"].as_object().expect("profile");
        let got = match fleet::configs(profile) {
            Ok(cfgs) => Value::Array(cfgs.iter().map(cfg_view).collect()),
            Err(e) => json!({"error": e.to_string()}),
        };
        assert_eq!(got, out, "configs {}", inp["profile"]);
    }
}

#[test]
fn validate_status_matches_python() {
    code_env();
    let all = cases();
    let profile = json!({"machine_id": "central", "machines": [all["configs"][1]["in"]["profile"]["machines"][0]]});
    let cfg = fleet::configs(profile.as_object().expect("p"))
        .expect("configs")
        .remove(0);
    for (inp, out) in each(&all, "validate_status") {
        let got = fleet::validate_status(&inp["status"], &cfg, inp["now"].as_f64().expect("now"))
            .unwrap_or(Value::Null);
        assert_eq!(got, out, "validate_status {}", inp["status"]);
    }
}

#[test]
fn fleet_cache_matches_python() {
    code_env();
    let all = cases();
    let s = settings(&all);
    for (n, (inp, out)) in each(&all, "cached").into_iter().enumerate() {
        let dir = std::env::temp_dir().join(format!("mm-c12-cached-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let body = match &inp["fleet"] {
            Value::String(t) => t.clone(),
            doc => mm_base::pyjson::dumps_default(doc),
        };
        std::fs::write(dir.join("fleet.json"), body).expect("fleet.json");
        let profile = inp["profile"].as_object().expect("profile");
        let now = inp["now"].as_f64().expect("now");
        assert_eq!(
            json!(fleet::views(profile, &dir, now, &s).expect("views")),
            out["views"],
            "views {n}"
        );
        assert_eq!(
            json!(fleet::resources(profile, &dir, now, &s).expect("resources")),
            out["resources"],
            "resources {n}"
        );
        let statuses = fleet::cached_statuses(profile, &dir, now).expect("statuses");
        let as_json: Vec<Value> = statuses.iter().map(|(id, st)| json!([id, st])).collect();
        assert_eq!(Value::Array(as_json), out["statuses"], "statuses {n}");
        let (text, fresh) = prometheus::render(
            "central",
            &Value::Null,
            &Value::Null,
            &statuses,
            now,
            &s,
            &[],
        )
        .expect("render");
        assert_eq!(json!([text, fresh]), out["metrics"], "metrics {n}");
        std::fs::remove_file(dir.join("fleet.json")).expect("cleanup");
        std::fs::remove_dir(&dir).expect("cleanup");
    }
}

/// R3a B5: exact ints through metric conversion, multiplication and text (2**127+1, swap 2**120 MiB, products
/// beyond the float range skipped as Python's number() does).
#[test]
fn render_exact_ints_match_python() {
    let all = cases();
    let s = settings(&all);
    let lines = |text: &str, key: &str| -> Vec<String> {
        text.lines()
            .filter(|l| l.contains(key) && !l.starts_with('#'))
            .map(str::to_string)
            .collect()
    };
    for (n, (inp, out)) in each(&all, "render_exact").into_iter().enumerate() {
        let (text, fresh) =
            prometheus::render(MID, &inp["status"], &Value::Null, &[], NOW, &s, &[])
                .expect("render");
        let want = out[0].as_str().expect("text");
        assert!(
            text == want,
            "render_exact case {n}: {}",
            first_difference(&text, want)
        );
        assert_eq!(Value::Bool(fresh), out[1], "render_exact case {n} fresh");
        if n == 0 {
            assert_eq!(
                lines(&text, "memory_pressure_level"),
                [
                    "machine_manager_memory_pressure_level{machine_id=\"test-machine\"} 170141183460469231731687303715884105729"
                ]
            );
        }
        if n == 1 {
            // 2**120 MiB = 2**140 bytes: an int, never a float in exponent form
            assert_eq!(
                lines(&text, "swap_used_bytes"),
                [
                    "machine_manager_swap_used_bytes{machine_id=\"test-machine\"} 1393796574908163946345982392040522594123776"
                ]
            );
        }
    }
}

/// The render test seam: the default limits are `render`; a response target too small for the state lines drops
/// every storage line (the legacy text stays whole).
#[test]
fn render_limited_is_the_patched_render() {
    let all = cases();
    let s = settings(&all);
    let status = all["render"][1]["in"]["status"].clone();
    let storage = entries(&all["render_storage"][0]["in"]["storage"]);
    let render = |storage: &[StorageEntry], limits: prometheus_storage::Limits| {
        prometheus::render_limited(MID, &status, &Value::Null, &[], NOW, &s, storage, &limits)
            .expect("render")
    };
    let full =
        prometheus::render(MID, &status, &Value::Null, &[], NOW, &s, &storage).expect("render");
    assert_eq!(
        render(&storage, prometheus_storage::Limits::default()),
        full
    );
    let small = prometheus_storage::Limits {
        response_text_bytes: 0,
        ..prometheus_storage::Limits::default()
    };
    assert_eq!(
        render(&storage, small),
        render(&[], prometheus_storage::Limits::default())
    );
}
