// SPDX-License-Identifier: Apache-2.0
//! U4 CLI tests (contract 5.3, tests 5.5.5 and 5.5.6): `mm resources --json` shows the status.json `user_yield`
//! object with `last_active_epoch` (an int is copied, a bad value becomes null), and the new settings keys, set but
//! disabled, change no byte of `mm resources` / `mm resources --json`.
//!
//! Black-box through the `mm` binary, a temp data folder and a hand-written status.json: no guessed names, so it
//! needs no `mod api`.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::arithmetic_side_effects
)]

use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};

const KEY: &str = "last_active_epoch";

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
            std::env::temp_dir().join(format!("mm-uy4-cli-{tag}-{}-{n}", std::process::id()));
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

    fn status(&self, uy: &Value, now: f64) {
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
            self.data().join("status.json"),
            serde_json::to_string(&status).unwrap(),
        )
        .unwrap();
    }

    fn settings(&self, text: &str) {
        std::fs::write(self.data().join("settings.toml"), text).unwrap();
    }

    fn machine_uy(&self) -> (Value, String) {
        let (rc, out) = self.mm(&["--json", "resources"]);
        assert_eq!(rc, 0, "{out}");
        let doc: Value = serde_json::from_str(&out).unwrap();
        let machine = doc["resources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["resource"] == json!("machine"))
            .unwrap_or_else(|| panic!("no machine row: {out}"))
            .clone();
        (machine["user_yield"].clone(), out)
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
fn u4_cli1_resources_json_copies_last_active_epoch_and_nulls_a_bad_value() {
    let t = Tmp::new("epoch");
    let now = now_epoch();
    #[allow(clippy::cast_possible_truncation)]
    let then = now as i64 - 300;

    let uy = json!({"state": "IDLE_FULL", "cap": null, "reasons": [], "drain_eta_s": null,
                    "since": now - 30.0, KEY: then});
    t.status(&uy, now);
    let (got, out) = t.machine_uy();
    assert_eq!(
        got, uy,
        "the machine row shows the same user_yield object, {KEY} included: {out}"
    );

    let active = json!({"state": "USER_ACTIVE", "cap": 3, "reasons": ["process steam"], "drain_eta_s": null,
                        "since": now - 30.0, KEY: then + 290});
    t.status(&active, now);
    assert_eq!(t.machine_uy().0, active);

    for bad in [json!("x"), json!(-5), json!(1.5), json!(true), json!({})] {
        let mut v = uy.clone();
        v[KEY] = bad.clone();
        t.status(&v, now);
        let (got, out) = t.machine_uy();
        assert_eq!(
            got[KEY],
            Value::Null,
            "a bad {KEY} {bad} becomes null: {out}"
        );
        assert_eq!(got["state"], json!("IDLE_FULL"), "{out}");
    }
}

#[test]
fn u4_cli2_safe_off_off_object_and_new_keys_disabled_are_byte_identical() {
    let t = Tmp::new("safe-off");
    let now = now_epoch();
    let off = json!({"state": "OFF", "cap": null, "reasons": [], "drain_eta_s": null, "since": null, KEY: null});
    t.status(&off, now);

    // the base: no settings.toml
    let (got, out_a) = t.machine_uy();
    assert_eq!(got, off, "the OFF object plus only the null {KEY}: {out_a}");
    let (_, plain_a) = t.mm(&["resources"]);

    // the U4 keys set, the feature off: the same bytes
    let flag = t.root.join("present-flag");
    std::fs::write(&flag, "").unwrap();
    t.settings(&format!(
        "[user_yield]\nenabled = false\nyield_procs = \"steam,gamescope\"\nmanual_flags = {:?}\n",
        flag.to_str().unwrap()
    ));
    let (_, out_b) = t.machine_uy();
    assert_eq!(
        out_b, out_a,
        "disabled: mm resources --json must be byte-identical"
    );
    let (_, plain_b) = t.mm(&["resources"]);
    assert_eq!(
        plain_b, plain_a,
        "disabled: mm resources must be byte-identical"
    );
}
