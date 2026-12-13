// SPDX-License-Identifier: Apache-2.0
//! U1 CLI tests for `mm resources` / `mm resources --json` and `mm explain USER_YIELD`.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

use std::path::PathBuf;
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
        let root = std::env::temp_dir().join(format!("mm-uy-cli-{tag}-{}-{n}", std::process::id()));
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

    fn mm(&self, args: &[&str]) -> (i32, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_mm"))
            .args(args)
            .env_remove("MM_TEST_TIME_OFFSET_S")
            .env("MM_DATA", self.data())
            .env("MM_BASE", self.root.join("base"))
            .env("MM_PROFILE", self.root.join("profile.toml"))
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

#[test]
fn resources_json_and_plain_show_user_yield_object() {
    let t = Tmp::new("resources");
    let now = now_epoch();
    let uy = json!({
        "state": "USER_ACTIVE",
        "cap": 4,
        "reasons": ["alice (wayland)"],
        "drain_eta_s": null,
        "since": now - 30.0,
        // U4 5.3: the object gains last_active_epoch (integer Unix seconds)
        "last_active_epoch": 1_800_000_000
    });
    let status = json!({
        "kind": "machine",
        "time": now,
        "state": "GREEN",
        "reasons": [],
        "mode": "act",
        "slots": 4,
        "slots_would": 4,
        "busy": 2,
        "waiting": 0,
        "calls": 2,
        "disk_gb": 200.0,
        "machine_id": "test-machine",
        "readings": {"free_pct": 80.0, "cpu_pct": 10.0},
        "facts": {"cores": 8, "ram_mb": 32768},
        "user_yield": uy
    });
    std::fs::write(
        t.data().join("status.json"),
        serde_json::to_string(&status).unwrap(),
    )
    .unwrap();

    let (rc, out) = t.mm(&["--json", "resources"]);
    assert_eq!(rc, 0, "{out}");
    let doc: Value = serde_json::from_str(&out).unwrap();
    let machine = doc["resources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["resource"] == json!("machine"))
        .unwrap();
    assert_eq!(
        machine["user_yield"], uy,
        "mm resources --json machine row must include user_yield: {machine}"
    );

    let (rc, plain) = t.mm(&["resources"]);
    assert_eq!(rc, 0, "{plain}");
    assert!(
        plain.contains("user_yield"),
        "mm resources plain row must show user_yield: {plain:?}"
    );
}

#[test]
fn explain_user_yield_active_alert() {
    let t = Tmp::new("explain");
    let now = now_epoch();
    let alerts_state = json!({
        "active": {
            "USER_YIELD": {
                "key": "USER_YIELD",
                "name": "USER_YIELD",
                "level": "ATTENTION",
                "text": "user_yield probe failed: loginctl exit 1",
                "command": "mm explain USER_YIELD",
                "first": now - 90.0,
                "last": now,
                "count": 3
            }
        },
        "acks": {}
    });
    std::fs::write(
        // the alert store keeps alerts-state.json in the data folder itself (mm-alerts store.rs), not in state/
        t.data().join("alerts-state.json"),
        serde_json::to_string(&alerts_state).unwrap(),
    )
    .unwrap();

    let (rc, out) = t.mm(&["--json", "explain", "USER_YIELD"]);
    assert_eq!(rc, 0, "{out}");
    let doc: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(doc["id"], json!("USER_YIELD"));
    assert_eq!(doc["level"], json!("ATTENTION"));
    assert!(
        doc["text"].as_str().unwrap_or("").contains("loginctl"),
        "{doc}"
    );
}

/// All string values inside a JSON value, joined (for a word search that does not depend on key names).
fn all_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(all_text).collect::<Vec<_>>().join(" "),
        Value::Object(m) => m.values().map(all_text).collect::<Vec<_>>().join(" "),
        _ => String::new(),
    }
}

#[test]
fn n12_explain_user_yield_static_entry_without_an_active_alert() {
    // contract 2.6 N12: a short static `mm explain USER_YIELD` entry (what it means, what to check), exit 0
    let t = Tmp::new("explain-static");

    let (rc, plain) = t.mm(&["explain", "USER_YIELD"]);
    assert_eq!(
        rc, 0,
        "N12: mm explain USER_YIELD exits 0 with no active alert: {plain:?}"
    );
    assert!(
        !plain.contains("alert=none"),
        "N12: the static entry, not the no-alert line: {plain:?}"
    );
    assert!(plain.contains("USER_YIELD"), "{plain:?}");
    assert!(
        plain.to_lowercase().contains("probe"),
        "N12: the entry says what failed (a probe): {plain:?}"
    );

    let (rc, out) = t.mm(&["--json", "explain", "USER_YIELD"]);
    assert_eq!(rc, 0, "{out}");
    let doc: Value = serde_json::from_str(&out).unwrap();
    let text = all_text(&doc);
    assert!(text.contains("USER_YIELD"), "{doc}");
    assert!(text.to_lowercase().contains("probe"), "{doc}");

    // other ids keep the old answer: no static entry, exit 1
    let (rc, other) = t.mm(&["explain", "NO_SUCH_ALERT_ID"]);
    assert_eq!(
        rc, 1,
        "an unknown id without an active alert still exits 1: {other:?}"
    );
}
