// SPDX-License-Identifier: Apache-2.0
//! U3 schemas (contract 3.4, tests 3.6.5): a valid `transport` block passes schemas/transport.schema.json; extra
//! keys, 9 peers, a bad label, a bad name, a bad state word or a missing key fail; the file is formatted as
//! schemas/capacity.schema.json; status.schema.json takes a free `transport` object and still accepts pool and
//! peer records without it.
//!
//! Black-box through the schema files and `mm_alerts::schema` (as the capacity tests do): no guessed program names,
//! so it needs no `mod api`. This file sits in mm-super because it needs mm-alerts.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

const NOW: f64 = 1_800_000_000.0;

fn schema_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../schemas")
}

fn schema(name: &str) -> Value {
    mm_alerts::schema::load_from(&schema_dir(), name).unwrap()
}

/// Problems of a transport block against the strict transport schema.
fn problems(block: &Value) -> Vec<String> {
    mm_alerts::schema::validate_strict(block, &schema("transport")).unwrap()
}

/// Problems of a status record against the status schema.
fn status_problems(rec: &Value) -> Vec<String> {
    mm_alerts::schema::validate(rec, &schema("status")).unwrap()
}

fn up(name: &str) -> Value {
    json!({"peer": name, "state": "UP", "bulk": "thunderbolt_40g", "control": "tailscale",
           "tb_connected": true, "probe_ms": 2, "last_probe": NOW, "since": NOW - 600.0, "changes": 3})
}

fn down(name: &str) -> Value {
    json!({"peer": name, "state": "DOWN", "bulk": "tailscale", "control": "tailscale",
           "tb_connected": false, "probe_ms": 400, "last_probe": NOW, "since": NOW - 30.0, "changes": 4})
}

fn unknown(name: &str) -> Value {
    json!({"peer": name, "state": "UNKNOWN", "bulk": "tailscale", "control": "tailscale",
           "tb_connected": false, "probe_ms": null, "last_probe": null, "since": null, "changes": 0})
}

fn block_of(peers: Vec<(String, Value)>) -> Value {
    let mut m = Map::new();
    for (k, v) in peers {
        m.insert(k, v);
    }
    json!({"schema_version": 1, "time": NOW, "peers": Value::Object(m)})
}

/// A block with one UP, one DOWN and one UNKNOWN peer.
fn good() -> Value {
    block_of(vec![
        ("build-host-1".into(), up("build-host-1")),
        ("build-host-2".into(), down("build-host-2")),
        ("build-host-3".into(), unknown("build-host-3")),
    ])
}

fn n_peers(n: usize) -> Value {
    block_of(
        (1..=n)
            .map(|i| {
                let name = format!("build-host-{i}");
                (name.clone(), up(&name))
            })
            .collect(),
    )
}

const PEER_KEYS: [&str; 9] = [
    "peer",
    "state",
    "bulk",
    "control",
    "tb_connected",
    "probe_ms",
    "last_probe",
    "since",
    "changes",
];

// ------------------------------------------------------------------------------------------------ valid blocks

#[test]
fn t5_valid_blocks_pass_the_transport_schema() {
    assert_eq!(problems(&good()), Vec::<String>::new(), "{}", good());
    assert_eq!(
        problems(&block_of(Vec::new())),
        Vec::<String>::new(),
        "peers {{}} is valid (enabled with no peers)"
    );
    assert_eq!(
        problems(&n_peers(8)),
        Vec::<String>::new(),
        "8 peers is the most"
    );
    // a fallback and a fast word of other valid labels; a probe that took 0 ms
    let mut b = good();
    b["peers"]["build-host-1"]["bulk"] = json!("fast");
    b["peers"]["build-host-2"]["bulk"] = json!("lan_1g");
    b["peers"]["build-host-2"]["control"] = json!("a");
    b["peers"]["build-host-1"]["probe_ms"] = json!(0);
    b["time"] = json!(1_800_000_000);
    assert_eq!(problems(&b), Vec::<String>::new(), "{b}");
}

// ------------------------------------------------------------------------------------------------ refusals

type Mutation = Box<dyn Fn(&mut Value)>;

fn refused_cases() -> Vec<(String, Mutation)> {
    let mut v: Vec<(String, Mutation)> = vec![
        (
            "extra key in the block".into(),
            Box::new(|b: &mut Value| b["extra"] = json!(1)),
        ),
        (
            "extra key in a peer".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"]["extra"] = json!(1)),
        ),
        (
            "an address in a peer".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"]["address"] = json!("192.0.2.10")),
        ),
        (
            "a port in a peer".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"]["port"] = json!(22)),
        ),
        (
            "schema_version 2".into(),
            Box::new(|b: &mut Value| b["schema_version"] = json!(2)),
        ),
        (
            "time not a number".into(),
            Box::new(|b: &mut Value| b["time"] = json!("now")),
        ),
        (
            "peers not an object".into(),
            Box::new(|b: &mut Value| b["peers"] = json!([])),
        ),
        (
            "a peer not an object".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"] = json!("UP")),
        ),
        (
            "a bad peer name (property)".into(),
            // the entry itself is valid: only the property name is wrong
            Box::new(|b: &mut Value| b["peers"]["bad host!"] = up("build-host-9")),
        ),
        (
            "a peer name of 64 characters (property)".into(),
            Box::new(|b: &mut Value| {
                let name = "a".repeat(64);
                b["peers"][name.as_str()] = up("build-host-9");
            }),
        ),
        (
            "a bad peer word".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"]["peer"] = json!("-host")),
        ),
        (
            "an unknown state word".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"]["state"] = json!("LINKED")),
        ),
        (
            "a lower-case state word".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"]["state"] = json!("up")),
        ),
        (
            "a bad bulk label (capital)".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"]["bulk"] = json!("Thunderbolt")),
        ),
        (
            "a bad bulk label (dash)".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"]["bulk"] = json!("fast-link")),
        ),
        (
            "a bulk label of 33 characters".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"]["bulk"] = json!("a".repeat(33))),
        ),
        (
            "an empty bulk label".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"]["bulk"] = json!("")),
        ),
        (
            "a bad control label".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-2"]["control"] = json!("tail scale")),
        ),
        (
            "tb_connected not a bool".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"]["tb_connected"] = json!("true")),
        ),
        (
            "probe_ms negative".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"]["probe_ms"] = json!(-1)),
        ),
        (
            "probe_ms a fraction".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"]["probe_ms"] = json!(2.5)),
        ),
        (
            "probe_ms text".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"]["probe_ms"] = json!("2")),
        ),
        (
            "last_probe text".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"]["last_probe"] = json!("now")),
        ),
        (
            "since text".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"]["since"] = json!("now")),
        ),
        (
            "changes negative".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"]["changes"] = json!(-1)),
        ),
        (
            "changes null".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"]["changes"] = json!(null)),
        ),
        (
            "changes a fraction".into(),
            Box::new(|b: &mut Value| b["peers"]["build-host-1"]["changes"] = json!(1.5)),
        ),
    ];
    for key in ["schema_version", "time", "peers"] {
        v.push((
            format!("the block without {key}"),
            Box::new(move |b: &mut Value| {
                let _ = b.as_object_mut().unwrap().shift_remove(key);
            }),
        ));
    }
    for key in PEER_KEYS {
        v.push((
            format!("a peer without {key}"),
            Box::new(move |b: &mut Value| {
                let _ = b["peers"]["build-host-1"]
                    .as_object_mut()
                    .unwrap()
                    .shift_remove(key);
            }),
        ));
    }
    v
}

#[test]
fn t5_the_transport_schema_refuses_bad_blocks() {
    for (what, f) in refused_cases() {
        let mut b = good();
        f(&mut b);
        assert!(!problems(&b).is_empty(), "{what}: must be refused: {b}");
    }
}

#[test]
fn t5_nine_peers_are_refused() {
    assert!(!problems(&n_peers(9)).is_empty(), "9 peers must be refused");
}

#[test]
fn t5_a_block_that_is_not_an_object_is_refused() {
    for v in [json!([]), json!("transport"), json!(null), json!(1)] {
        assert!(!problems(&v).is_empty(), "{v} must be refused");
    }
}

// ------------------------------------------------------------------------------------------------ the file

#[test]
fn t5_the_transport_schema_file_is_formatted_as_the_capacity_schema() {
    let dir = schema_dir();
    let text = std::fs::read_to_string(dir.join("transport.schema.json")).unwrap();
    let v = mm_base::pyjson::loads(&text).unwrap();
    let again = mm_base::pyjson::dumps(&v, &mm_base::pyjson::DumpOpts::indented(1)) + "\n";
    assert_eq!(
        text, again,
        "1-space indent, ASCII, one final line feed (as the other schema files)"
    );
    let cap = schema("capacity");
    assert_eq!(v["$schema"], cap["$schema"], "the same JSON Schema draft");
    assert_eq!(v["type"], json!("object"));
    assert_eq!(
        v["additionalProperties"],
        json!(false),
        "the top level is strict"
    );
    assert!(
        v["title"].is_string() && v["description"].is_string(),
        "a title and a description"
    );
    // the capacity file itself holds the same rule (so the comparison above is the right one)
    let cap_text = std::fs::read_to_string(dir.join("capacity.schema.json")).unwrap();
    assert_eq!(
        cap_text,
        mm_base::pyjson::dumps(&cap, &mm_base::pyjson::DumpOpts::indented(1)) + "\n"
    );
}

#[test]
fn t5_the_schema_loads_by_name_from_the_checkout() {
    // the route of `mm resources`: mm_alerts::schema::load("transport") from MM_CODE (the checkout)
    let code = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap();
    assert!(code.join("schemas").join("transport.schema.json").is_file());
    assert_eq!(
        schema("transport")["properties"]["schema_version"],
        json!({"const": 1})
    );
}

// ------------------------------------------------------------------------------------------------ status.schema.json

fn machine_record(transport: Option<Value>) -> Value {
    let mut r = json!({
        "kind": "machine",
        "time": NOW,
        "state": "GREEN",
        "reasons": [],
        "mode": "observe",
        "slots": 8,
        "slots_would": 8,
        "busy": 2,
        "waiting": 0,
        "machine_id": "test-machine",
        "schema_version": 1
    });
    if let Some(t) = transport {
        r["transport"] = t;
    }
    r
}

/// A pool record as the GitHub pool adapter writes it (its own free `capacity` object).
fn pool_record() -> Value {
    json!({
        "kind": "pool",
        "time": NOW,
        "state": "GREEN",
        "reasons": [],
        "capacity": {"minutes_left": 1200, "reserve_minutes": 100},
        "load": {"running": 1, "queued": 0},
        "alerts": {},
        "read_time": NOW - 10.0,
        "machine_id": "ci",
        "schema_version": 1
    })
}

/// A peer's machine record from an older mm (no user_yield, no capacity, no transport).
fn older_peer_record() -> Value {
    json!({
        "kind": "machine",
        "time": NOW,
        "state": "STEADY",
        "machine_id": "build-host-2",
        "schema_version": 1
    })
}

#[test]
fn t5_status_schema_takes_a_transport_object() {
    assert_eq!(
        status_problems(&machine_record(Some(good()))),
        Vec::<String>::new(),
        "status.schema.json must allow the transport key"
    );
    assert_eq!(
        status_problems(&machine_record(Some(block_of(Vec::new())))),
        Vec::<String>::new()
    );
    for bad in [json!("UP"), json!([]), json!(1), json!(true)] {
        assert!(
            !status_problems(&machine_record(Some(bad.clone()))).is_empty(),
            "transport = {bad} must be refused (the key is an object)"
        );
    }
}

#[test]
fn t5_status_schema_still_accepts_pool_and_peer_records_without_transport() {
    for (what, rec) in [
        ("machine record without transport", machine_record(None)),
        ("pool record", pool_record()),
        ("older peer record", older_peer_record()),
    ] {
        assert_eq!(status_problems(&rec), Vec::<String>::new(), "{what}: {rec}");
    }
    // transport is not required: the required list did not grow
    let st = schema("status");
    let required: Vec<&str> = st["required"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(!required.contains(&"transport"), "{required:?}");
    assert_eq!(
        st["properties"]["transport"],
        json!({"type": "object"}),
        "a free object only"
    );
}
