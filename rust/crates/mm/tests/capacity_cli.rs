// SPDX-License-Identifier: Apache-2.0
//! U2 `mm resources` and `mm resources --json` with the capacity block: disabled = no key and the base output (C2);
//! enabled = a fresh valid block copied exactly, a stale or invalid one left out, and the plain line (C5).
//!
//! Black-box through the `mm` binary (settings.toml and status.json in a temp data folder): no guessed program
//! names, so it needs no `mod api`.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::float_cmp
)]

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

struct Tmp {
    root: PathBuf,
}

impl Tmp {
    fn new(tag: &str) -> Tmp {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root =
            std::env::temp_dir().join(format!("mm-cap-cli-{tag}-{}-{n}", std::process::id()));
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
        // MM_CODE: the checkout, so the schema check finds schemas/status.schema.json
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

/// A host entry like the 2.5 example line: available 3 of 10, p 0, e 3, USER_ACTIVE, ram ceiling 6.
fn entry() -> Value {
    json!({
        "host": "test-machine",
        "user_yield": "USER_ACTIVE",
        "user_session_active": true,
        "drain_eta_s": null,
        "paused": false,
        "available": 3,
        "free_p_pairs": [],
        "free_e_pairs": ["8,9", "10,11", "12,13"],
        "max_fsync_slots": 1,
        "capabilities": {"tags": ["ext4", "linux-x86_64"]},
        "slots": {"configured_ceiling": 10, "effective_ceiling": 6, "busy": 3, "available": 3},
        "ram": {"available_gb": 40.0, "per_slot_gb": 4, "ram_ceiling": 6},
        "mem_avail_mb": 40960,
        "reasons": ["user_yield USER_ACTIVE cap 8", "ram ceiling 6 (available 40.0 GB)"]
    })
}

fn capacity(t: f64, e: &Value) -> Value {
    json!({"schema_version": 1, "time": t, "hosts": {"test-machine": e}})
}

/// A status record that passes schemas/status.schema.json, with or without a capacity block.
fn status(t: f64, cap: Option<Value>) -> Value {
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
        "user_yield": {"state": "USER_ACTIVE", "cap": 8, "reasons": ["a person (wayland)"],
                       "drain_eta_s": null, "since": t - 30.0}
    });
    if let Some(c) = cap {
        st["capacity"] = c;
    }
    st
}

/// Deep equality with numbers compared by value (the binary writes floats in its own format), keys in order.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q))
        }
        // mm writes JSON keys sorted: the copy keeps every key and value, not the key order of status.json
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, va)| y.get(k).is_some_and(|vb| same(va, vb)))
        }
        _ => a == b,
    }
}

const ENABLED: &str = "[capacity]\nenabled = true\n";

fn top_keys(doc: &Value) -> Vec<String> {
    doc.as_object().unwrap().keys().cloned().collect()
}

// ------------------------------------------------------------------------------------------------ C2

#[test]
fn c2_disabled_resources_json_has_no_capacity_and_equals_the_base() {
    let t = Tmp::new("c2");
    let now = now_epoch();

    // the base: no settings.toml, no capacity in status.json
    t.status(&status(now, None));
    let (rc_a, doc_a, out_a) = t.json();
    assert_eq!(rc_a, 0, "{out_a}");
    assert_eq!(top_keys(&doc_a), ["resources"], "{out_a}");
    let (_, plain_a) = t.mm(&["resources"]);

    // the section present but disabled, other keys set: the same bytes
    t.settings(
        "[capacity]\nenabled = false\nhost_name = \"build-host-1\"\np_pairs = [\"0,1\"]\ntags = [\"ext4\"]\n",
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

    // disabled but status.json carries a valid fresh block (a peer's leftover): still left out, same bytes
    t.status(&status(now, Some(capacity(now, &entry()))));
    let (_, doc_c, out_c) = t.json();
    assert!(
        doc_c.get("capacity").is_none(),
        "disabled: no capacity key: {out_c}"
    );
    assert_eq!(
        out_c, out_a,
        "disabled: the block in status.json changes nothing"
    );
    let (_, plain_c) = t.mm(&["resources"]);
    assert_eq!(plain_c, plain_a);
    assert!(
        !plain_c.lines().any(|l| l.starts_with("capacity")),
        "disabled: no capacity line: {plain_c}"
    );
}

// ------------------------------------------------------------------------------------------------ C5

#[test]
fn c5_enabled_copies_a_fresh_valid_block_exactly() {
    let t = Tmp::new("c5-copy");
    let now = now_epoch();
    let cap = capacity(now, &entry());
    t.settings(ENABLED);
    t.status(&status(now, Some(cap.clone())));
    let (rc, doc, out) = t.json();
    assert_eq!(rc, 0, "{out}");
    // mm writes JSON keys sorted
    assert_eq!(
        top_keys(&doc),
        ["capacity", "resources"],
        "capacity beside resources: {out}"
    );
    assert!(
        same(&doc["capacity"], &cap),
        "copied exactly from status.json: got {}, want {cap}",
        doc["capacity"]
    );
    // the rows are the same as without the block
    let t2 = Tmp::new("c5-copy-base");
    t2.status(&status(now, None));
    let (_, base, _) = t2.json();
    assert_eq!(
        doc["resources"], base["resources"],
        "the block changes no row"
    );
}

#[test]
fn c5_enabled_omits_a_stale_block() {
    let t = Tmp::new("c5-stale");
    let old = now_epoch() - 86_400.0;
    t.settings(ENABLED);
    t.status(&status(old, Some(capacity(old, &entry()))));
    let (_, doc, out) = t.json();
    assert!(
        doc.get("capacity").is_none(),
        "stale status: no capacity key: {out}"
    );
    assert_eq!(top_keys(&doc), ["resources"]);
    let (_, plain) = t.mm(&["resources"]);
    let lines: Vec<&str> = plain
        .lines()
        .filter(|l| l.starts_with("capacity"))
        .collect();
    assert_eq!(
        lines,
        ["capacity unknown: status.json is not fresh"],
        "stale status: the plain line says why: {plain}"
    );
}

#[test]
fn c5_enabled_omits_an_invalid_block() {
    let now = now_epoch();
    let mut extra_key = entry();
    extra_key["extra"] = json!(1);
    let mut negative = entry();
    negative["available"] = json!(-1);
    let mut bad_word = entry();
    bad_word["user_yield"] = json!("BUSY");
    let two_hosts = json!({"schema_version": 1, "time": now,
        "hosts": {"test-machine": entry(), "build-host-2": entry()}});
    let bad_version = json!({"schema_version": 2, "time": now, "hosts": {"test-machine": entry()}});
    let not_object = json!(["test-machine"]);
    let cases: [(&str, Value); 6] = [
        ("extra key", capacity(now, &extra_key)),
        ("negative available", capacity(now, &negative)),
        ("unknown user_yield word", capacity(now, &bad_word)),
        ("two hosts", two_hosts),
        ("schema_version 2", bad_version),
        ("not an object", not_object),
    ];
    for (what, cap) in cases {
        let t = Tmp::new("c5-invalid");
        t.settings(ENABLED);
        t.status(&status(now, Some(cap)));
        let (_, doc, out) = t.json();
        assert!(
            doc.get("capacity").is_none(),
            "{what}: an invalid block must be left out: {out}"
        );
        let (_, plain) = t.mm(&["resources"]);
        let lines: Vec<&str> = plain
            .lines()
            .filter(|l| l.starts_with("capacity"))
            .collect();
        assert_eq!(
            lines,
            ["capacity unknown: the capacity in status.json does not pass the schema"],
            "{what}: the plain line says why: {plain}"
        );
    }
}

#[test]
fn c5_plain_line_names_host_available_pairs_yield_and_ram() {
    let t = Tmp::new("c5-plain");
    let now = now_epoch();
    t.settings(ENABLED);
    t.status(&status(now, Some(capacity(now, &entry()))));
    let (rc, plain) = t.mm(&["resources"]);
    assert_eq!(rc, 0, "{plain}");
    let lines: Vec<&str> = plain
        .lines()
        .filter(|l| l.starts_with("capacity"))
        .collect();
    assert_eq!(lines.len(), 1, "one capacity line: {plain}");
    let line = lines[0];
    // contract 2.5 example: capacity <host>: available 3 of 10 (p 0, e 3), user_yield USER_ACTIVE, ram ceiling 6
    for part in [
        "capacity test-machine:",
        "available 3 of 10",
        "(p 0, e 3)",
        "user_yield USER_ACTIVE",
        "ram ceiling 6",
    ] {
        assert!(line.contains(part), "{part:?} missing in {line:?}");
    }
}

#[test]
fn c5_plain_line_without_ram_ceiling_does_not_invent_one() {
    let t = Tmp::new("c5-plain-noram");
    let now = now_epoch();
    let mut e = entry();
    e["ram"]["ram_ceiling"] = Value::Null;
    e["user_yield"] = json!("IDLE_FULL");
    e["user_session_active"] = json!(false);
    e["available"] = json!(5);
    e["slots"]["available"] = json!(5);
    e["free_p_pairs"] = json!(["0,1", "2,3"]);
    t.settings(ENABLED);
    t.status(&status(now, Some(capacity(now, &e))));
    let (_, plain) = t.mm(&["resources"]);
    let line = plain
        .lines()
        .find(|l| l.starts_with("capacity"))
        .unwrap_or_else(|| panic!("no capacity line: {plain}"));
    assert!(line.contains("available 5 of 10"), "{line}");
    assert!(line.contains("(p 2, e 3)"), "{line}");
    assert!(line.contains("user_yield IDLE_FULL"), "{line}");
    assert!(
        !line.contains("ram ceiling 6"),
        "a null ram_ceiling shows no number: {line}"
    );
}
