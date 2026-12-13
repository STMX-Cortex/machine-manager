// SPDX-License-Identifier: Apache-2.0
//! U3 `mm resources` and `mm resources --json` with the transport block (contract 3.4, tests 3.6.4 and 3.6.6):
//! disabled = no key, no line and the base output byte for byte; enabled = a fresh valid block copied exactly, a
//! stale or invalid one left out with one `transport unknown: <why>` line, and one plain line per peer.
//!
//! Black-box through the `mm` binary (settings.toml and status.json in a temp data folder). The one guessed text
//! (the line for an invalid block) is in `mod api`. Nothing here opens a socket.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::float_cmp
)]

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Map, Value, json};

/// Single-site place for the texts the contract does not give word for word.
mod api {
    /// The plain line when status.json holds a transport block that fails the strict schema (worded as the
    /// capacity line: "capacity unknown: the capacity in status.json does not pass the schema").
    pub const INVALID_LINE: &str =
        "transport unknown: the transport in status.json does not pass the schema";
}

/// Given by contract 3.6.6 word for word.
const STALE_LINE: &str = "transport unknown: status.json is not fresh";

struct Tmp {
    root: PathBuf,
}

impl Tmp {
    fn new(tag: &str) -> Tmp {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!("mm-tr-cli-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(root.join("data").join("state")).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::write(
            root.join("profile.toml"),
            "name = \"t\"\nmachine_id = \"test-machine\"\n",
        )
        .unwrap();
        Tmp { root }
    }

    fn data(&self) -> PathBuf {
        self.root.join("data")
    }

    fn settings(&self, text: &str) {
        std::fs::write(self.data().join("settings.toml"), text).unwrap();
    }

    fn status(&self, st: &Value) {
        std::fs::write(
            self.data().join("status.json"),
            serde_json::to_string(st).unwrap(),
        )
        .unwrap();
    }

    fn mm(&self, args: &[&str]) -> (i32, String) {
        // MM_CODE: the checkout, so the schema check finds schemas/transport.schema.json
        let code = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .canonicalize()
            .unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_mm"))
            .args(args)
            .env_remove("MM_TEST_TIME_OFFSET_S")
            .env("MM_DATA", self.data())
            .env("MM_BASE", self.root.join("base"))
            .env("MM_PROFILE", self.root.join("profile.toml"))
            .env("MM_CODE", code)
            .env("HOME", self.root.join("home"))
            .env_remove("MM_PLATFORM")
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{args:?}");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    }

    fn json(&self) -> (i32, Value, String) {
        let (rc, out) = self.mm(&["--json", "resources"]);
        let doc: Value = serde_json::from_str(&out)
            .unwrap_or_else(|e| panic!("mm --json resources is not JSON ({e}): {out}"));
        (rc, doc, out)
    }

    /// The plain lines that start with "transport".
    fn transport_lines(&self) -> Vec<String> {
        let (_, plain) = self.mm(&["resources"]);
        plain
            .lines()
            .filter(|l| l.starts_with("transport"))
            .map(str::to_string)
            .collect()
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn now_epoch() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

fn up(name: &str, t: f64) -> Value {
    json!({"peer": name, "state": "UP", "bulk": "thunderbolt_40g", "control": "tailscale",
           "tb_connected": true, "probe_ms": 2, "last_probe": t, "since": t - 600.0, "changes": 3})
}

fn down(name: &str, t: f64) -> Value {
    json!({"peer": name, "state": "DOWN", "bulk": "tailscale", "control": "tailscale",
           "tb_connected": false, "probe_ms": 400, "last_probe": t, "since": t - 30.0, "changes": 4})
}

fn unknown(name: &str) -> Value {
    json!({"peer": name, "state": "UNKNOWN", "bulk": "tailscale", "control": "tailscale",
           "tb_connected": false, "probe_ms": null, "last_probe": null, "since": null, "changes": 0})
}

fn transport(t: f64, peers: Vec<(String, Value)>) -> Value {
    let mut m = Map::new();
    for (k, v) in peers {
        m.insert(k, v);
    }
    json!({"schema_version": 1, "time": t, "peers": Value::Object(m)})
}

/// One UP, one DOWN and one UNKNOWN peer.
fn three(t: f64) -> Value {
    transport(
        t,
        vec![
            ("build-host-1".into(), up("build-host-1", t)),
            ("build-host-2".into(), down("build-host-2", t)),
            ("build-host-3".into(), unknown("build-host-3")),
        ],
    )
}

/// A status record that passes schemas/status.schema.json, with or without a transport block.
fn status(t: f64, tr: Option<Value>) -> Value {
    let mut st = json!({
        "kind": "machine",
        "time": t,
        "state": "GREEN",
        "reasons": [],
        "mode": "act",
        "slots": 10,
        "slots_would": 10,
        "busy": 3,
        "waiting": 0,
        "calls": 3,
        "disk_gb": 200.0,
        "machine_id": "test-machine",
        "schema_version": 1,
        "readings": {"free_pct": 62.5, "cpu_pct": 10.0},
        "facts": {"cores": 12, "ram_mb": 65536},
        "user_yield": {"state": "OFF", "cap": null, "reasons": [], "drain_eta_s": null, "since": null, "last_active_epoch": null}
    });
    if let Some(x) = tr {
        st["transport"] = x;
    }
    st
}

/// A U2 capacity block that passes schemas/capacity.schema.json (as in capacity_cli.rs).
fn capacity(t: f64) -> Value {
    json!({"schema_version": 1, "time": t, "hosts": {"test-machine": {
        "host": "test-machine",
        "user_yield": "OFF",
        "user_session_active": false,
        "drain_eta_s": null,
        "paused": false,
        "available": 7,
        "free_p_pairs": [],
        "free_e_pairs": [],
        "max_fsync_slots": 0,
        "capabilities": {"tags": ["linux-x86_64"]},
        "slots": {"configured_ceiling": 10, "effective_ceiling": 10, "busy": 3, "available": 7},
        "ram": {"available_gb": 40.0, "per_slot_gb": 0, "ram_ceiling": null},
        "mem_avail_mb": 40960,
        "reasons": []
    }}})
}

/// Deep equality with numbers compared by value, objects compared without key order (mm writes keys sorted).
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, va)| y.get(k).is_some_and(|vb| same(va, vb)))
        }
        _ => a == b,
    }
}

const ENABLED: &str = "[transport]\nenabled = true\n";

fn top_keys(doc: &Value) -> Vec<String> {
    doc.as_object().unwrap().keys().cloned().collect()
}

// ------------------------------------------------------------------------------------------------ 3.6.4 disabled

#[test]
fn t4_disabled_resources_outputs_are_byte_identical() {
    let t = Tmp::new("t4");
    let now = now_epoch();

    // the base: no settings.toml, no transport in status.json
    t.status(&status(now, None));
    let (rc_a, doc_a, out_a) = t.json();
    assert_eq!(rc_a, 0, "{out_a}");
    assert_eq!(top_keys(&doc_a), ["resources"], "{out_a}");
    let (_, plain_a) = t.mm(&["resources"]);

    // the section present but disabled, every key set: the same bytes
    t.settings(
        "[transport]\nenabled = false\nprobe_s = 30\ntimeout_ms = 200\nup_after = 3\ndown_after = 2\n\
         control = \"tailscale\"\nfallback = \"lan_1g\"\n\n\
         [[transport.peers]]\nname = \"build-host-1\"\naddress = \"127.0.0.1\"\nport = 2201\n\
         fast = \"thunderbolt_40g\"\n",
    );
    let (_, doc_b, out_b) = t.json();
    assert_eq!(
        out_b, out_a,
        "disabled: mm resources --json must be byte-identical"
    );
    assert_eq!(top_keys(&doc_b), ["resources"]);
    let (_, plain_b) = t.mm(&["resources"]);
    assert_eq!(
        plain_b, plain_a,
        "disabled: mm resources must be byte-identical"
    );

    // disabled but status.json carries a valid fresh block (a leftover): still left out, same bytes
    t.status(&status(now, Some(three(now))));
    let (_, doc_c, out_c) = t.json();
    assert!(
        doc_c.get("transport").is_none(),
        "disabled: no transport key: {out_c}"
    );
    assert_eq!(
        out_c, out_a,
        "disabled: the block in status.json changes nothing"
    );
    let (_, plain_c) = t.mm(&["resources"]);
    assert_eq!(plain_c, plain_a);
    assert_eq!(
        t.transport_lines(),
        Vec::<String>::new(),
        "disabled: no transport line"
    );

    // disabled and a stale or broken status: still no transport line (no "transport unknown")
    t.status(&status(now - 86_400.0, Some(json!({"broken": true}))));
    assert_eq!(t.transport_lines(), Vec::<String>::new());
    let (_, doc_d, _) = t.json();
    assert!(doc_d.get("transport").is_none());
}

// ------------------------------------------------------------------------------------------------ 3.6.6 copy

#[test]
fn t6_enabled_copies_a_fresh_valid_block_exactly() {
    let t = Tmp::new("t6-copy");
    let now = now_epoch();
    let tr = three(now);
    t.settings(ENABLED);
    t.status(&status(now, Some(tr.clone())));
    let (rc, doc, out) = t.json();
    assert_eq!(rc, 0, "{out}");
    // mm writes JSON keys sorted: resources before transport
    assert_eq!(
        top_keys(&doc),
        ["resources", "transport"],
        "transport beside resources: {out}"
    );
    assert!(
        same(&doc["transport"], &tr),
        "copied exactly from status.json: got {}, want {tr}",
        doc["transport"]
    );
    // the rows are the same as without the block
    let t2 = Tmp::new("t6-copy-base");
    t2.status(&status(now, None));
    let (_, base, _) = t2.json();
    assert_eq!(
        doc["resources"], base["resources"],
        "the block changes no row"
    );
}

#[test]
fn t6_capacity_and_transport_side_by_side_in_key_order() {
    let t = Tmp::new("t6-both");
    let now = now_epoch();
    let mut st = status(now, Some(three(now)));
    st["capacity"] = capacity(now);
    t.settings("[capacity]\nenabled = true\n\n[transport]\nenabled = true\n");
    t.status(&st);
    let (rc, doc, out) = t.json();
    assert_eq!(rc, 0, "{out}");
    assert_eq!(
        top_keys(&doc),
        ["capacity", "resources", "transport"],
        "{out}"
    );
    assert!(same(&doc["transport"], &three(now)));
}

#[test]
fn t6_enabled_with_no_peers_copies_an_empty_block_and_prints_no_peer_line() {
    let t = Tmp::new("t6-empty");
    let now = now_epoch();
    let tr = transport(now, Vec::new());
    t.settings(ENABLED);
    t.status(&status(now, Some(tr.clone())));
    let (_, doc, out) = t.json();
    assert!(same(&doc["transport"], &tr), "{out}");
    assert_eq!(
        t.transport_lines(),
        Vec::<String>::new(),
        "no peer, no line"
    );
}

#[test]
fn t6_enabled_omits_a_stale_block() {
    let t = Tmp::new("t6-stale");
    let old = now_epoch() - 86_400.0;
    t.settings(ENABLED);
    t.status(&status(old, Some(three(old))));
    let (_, doc, out) = t.json();
    assert!(
        doc.get("transport").is_none(),
        "stale status: no transport key: {out}"
    );
    assert_eq!(top_keys(&doc), ["resources"]);
    assert_eq!(
        t.transport_lines(),
        [STALE_LINE],
        "stale status: one plain line says why, no peer lines"
    );
}

#[test]
fn t6_enabled_omits_an_invalid_block() {
    let now = now_epoch();
    let mut extra_key = three(now);
    extra_key["peers"]["build-host-1"]["extra"] = json!(1);
    let mut with_address = three(now);
    with_address["peers"]["build-host-1"]["address"] = json!("127.0.0.1");
    let mut bad_label = three(now);
    bad_label["peers"]["build-host-1"]["bulk"] = json!("Fast-Link");
    let mut bad_state = three(now);
    bad_state["peers"]["build-host-2"]["state"] = json!("LINKED");
    let mut missing = three(now);
    let _ = missing["peers"]["build-host-1"]
        .as_object_mut()
        .unwrap()
        .shift_remove("tb_connected");
    let nine = transport(
        now,
        (1..=9)
            .map(|i| {
                let name = format!("build-host-{i}");
                (name.clone(), up(&name, now))
            })
            .collect(),
    );
    let cases: [(&str, Value); 8] = [
        ("extra key", extra_key),
        ("an address", with_address),
        ("bad label", bad_label),
        ("unknown state word", bad_state),
        ("missing key", missing),
        ("nine peers", nine),
        (
            "schema_version 2",
            json!({"schema_version": 2, "time": now, "peers": {}}),
        ),
        ("not an object", json!(["build-host-1"])),
    ];
    for (what, tr) in cases {
        let t = Tmp::new("t6-invalid");
        t.settings(ENABLED);
        t.status(&status(now, Some(tr)));
        let (_, doc, out) = t.json();
        assert!(
            doc.get("transport").is_none(),
            "{what}: an invalid block must be left out: {out}"
        );
        assert_eq!(
            t.transport_lines(),
            [api::INVALID_LINE],
            "{what}: one plain line says why, no peer lines"
        );
    }
}

// ------------------------------------------------------------------------------------------------ plain lines

#[test]
fn t6_plain_output_has_one_line_per_peer() {
    let t = Tmp::new("t6-plain");
    let now = now_epoch();
    t.settings(ENABLED);
    t.status(&status(now, Some(three(now))));
    let (rc, plain) = t.mm(&["resources"]);
    assert_eq!(rc, 0, "{plain}");
    let lines = t.transport_lines();
    assert_eq!(lines.len(), 3, "one line per peer: {lines:?}");
    let find = |name: &str| -> String {
        let prefix = format!("transport {name}: ");
        let hits: Vec<&String> = lines.iter().filter(|l| l.starts_with(&prefix)).collect();
        assert_eq!(hits.len(), 1, "one line for {name}: {lines:?}");
        hits[0].clone()
    };
    // contract 3.4 example: transport <peer>: bulk <fast>, UP since <time>, 3 changes, probe 2 ms
    let l1 = find("build-host-1");
    assert!(
        l1.starts_with("transport build-host-1: bulk thunderbolt_40g, UP since "),
        "{l1}"
    );
    assert!(l1.ends_with(", 3 changes, probe 2 ms"), "{l1}");
    let l2 = find("build-host-2");
    assert!(
        l2.starts_with("transport build-host-2: bulk tailscale, DOWN"),
        "{l2}"
    );
    assert!(l2.contains("4 changes"), "{l2}");
    assert!(l2.contains("probe 400 ms"), "{l2}");
    let l3 = find("build-host-3");
    assert!(
        l3.starts_with("transport build-host-3: bulk tailscale, UNKNOWN"),
        "{l3}"
    );
    for l in &lines {
        assert!(!l.contains("127.0.0."), "no address in a line: {l}");
    }
}
