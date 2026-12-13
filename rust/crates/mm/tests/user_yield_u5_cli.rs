// SPDX-License-Identifier: Apache-2.0
//! U5 / U5b CLI tests (contract 6.1 and 7.1, tests 6.4.1, 6.4.5 and 7.5.1): `mm settings show user_yield` prints
//! main d586153's lines plus only the two new lines `user_yield.count_own_user` and `user_yield.headless_remote_only`,
//! in that order after `ignore_users` (and the same in `--json`); `true` is in force with `differs=yes`; a non-bool
//! value is refused naming the key; and the keys set (true or false, feature off) change no byte of `mm resources` /
//! `mm resources --json`.
//!
//! Black-box through the `mm` binary, a temp data folder and a hand-written status.json: no new API, so this file
//! compiles on main (where its U5 assertions fail: the keys are unknown there).
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::arithmetic_side_effects
)]

use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};

const KEY: &str = "user_yield.count_own_user";
const HKEY: &str = "user_yield.headless_remote_only";
/// The new keys in shipped order.
const NEW: [&str; 2] = [KEY, HKEY];

/// `mm settings show user_yield` with default settings on main d586153 (before U5), in file order.
const MAIN_PLAIN: [&str; 12] = [
    "user_yield.enabled=false default=false differs=no",
    "user_yield.active_slots=0 default=0 differs=no",
    "user_yield.mac_yield_slots=2 default=2 differs=no",
    "user_yield.mac_idle_s=300 default=300 differs=no",
    "user_yield.drain_pairs=2 default=2 differs=no",
    "user_yield.drain_eta_default_s=180 default=180 differs=no",
    "user_yield.ramp_up_step_s=60 default=60 differs=no",
    "user_yield.ignore_users=\"greeter,gdm,sddm,lightdm,root\" default=\"greeter,gdm,sddm,lightdm,root\" differs=no",
    "user_yield.probe_timeout_s=5 default=5 differs=no",
    "user_yield.banner_file=\"\" default=\"\" differs=no",
    "user_yield.yield_procs=\"\" default=\"\" differs=no",
    "user_yield.manual_flags=\"\" default=\"\" differs=no",
];

/// `mm --json settings show user_yield` with default settings on main d586153.
fn main_json() -> Value {
    let e = |v: Value| json!({"default": v, "differs": false, "value": v});
    json!({
        "in_force": "current",
        "problem": null,
        "settings": {
            "user_yield.active_slots": e(json!(0)),
            "user_yield.banner_file": e(json!("")),
            "user_yield.drain_eta_default_s": e(json!(180)),
            "user_yield.drain_pairs": e(json!(2)),
            "user_yield.enabled": e(json!(false)),
            "user_yield.ignore_users": e(json!("greeter,gdm,sddm,lightdm,root")),
            "user_yield.mac_idle_s": e(json!(300)),
            "user_yield.mac_yield_slots": e(json!(2)),
            "user_yield.manual_flags": e(json!("")),
            "user_yield.probe_timeout_s": e(json!(5)),
            "user_yield.ramp_up_step_s": e(json!(60)),
            "user_yield.yield_procs": e(json!(""))
        }
    })
}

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
            std::env::temp_dir().join(format!("mm-uy5-cli-{tag}-{}-{n}", std::process::id()));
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

    fn settings(&self, text: &str) {
        std::fs::write(self.data().join("settings.toml"), text).unwrap();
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

/// The plain lines without the U5 lines, and the U5 lines (in output order).
fn split_u5(out: &str) -> (Vec<String>, Vec<String>) {
    let (u5, rest): (Vec<String>, Vec<String>) = out
        .lines()
        .map(str::to_string)
        .partition(|l| NEW.iter().any(|k| l.starts_with(&format!("{k}="))));
    (rest, u5)
}

#[test]
fn u5_cli1_settings_show_is_main_plus_only_the_two_new_lines() {
    let t = Tmp::new("show");

    // plain: main's twelve lines in order, plus two lines right after ignore_users, count_own_user first
    let (rc, out) = t.mm(&["settings", "show", "user_yield"]);
    assert_eq!(rc, 0, "{out}");
    let (rest, u5) = split_u5(&out);
    assert_eq!(
        rest, MAIN_PLAIN,
        "every main line unchanged and in order: {out}"
    );
    assert_eq!(
        u5,
        [
            format!("{KEY}=false default=false differs=no"),
            format!("{HKEY}=false default=false differs=no")
        ],
        "two new lines, default false, in this order: {out}"
    );
    let lines: Vec<&str> = out.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.starts_with(&format!("{KEY}=")))
        .unwrap();
    assert!(
        lines[at - 1].starts_with("user_yield.ignore_users=")
            && lines[at + 1].starts_with(&format!("{HKEY}=")),
        "file order: ignore_users, count_own_user, headless_remote_only: {out}"
    );

    // each key alone
    for key in NEW {
        let (rc, out) = t.mm(&["settings", "show", key]);
        assert_eq!(
            (rc, out.as_str()),
            (
                0,
                format!("{key}=false default=false differs=no\n").as_str()
            )
        );
    }

    // --json: main's object plus only the two new entries
    let (rc, out) = t.mm(&["--json", "settings", "show", "user_yield"]);
    assert_eq!(rc, 0, "{out}");
    let mut got: Value = serde_json::from_str(&out).unwrap();
    for key in NEW {
        let entry = got["settings"].as_object_mut().unwrap().remove(key);
        assert_eq!(
            entry,
            Some(json!({"default": false, "differs": false, "value": false})),
            "{key}: {out}"
        );
    }
    assert_eq!(got, main_json(), "every other part as on main: {out}");
}

#[test]
fn u5_cli2_true_is_in_force_and_a_non_bool_value_is_refused_naming_the_key() {
    for key in NEW {
        let name = key.strip_prefix("user_yield.").unwrap();
        let t = Tmp::new("values");

        t.settings(&format!("[user_yield]\n{name} = true\n"));
        let (rc, out) = t.mm(&["settings", "show", key]);
        assert_eq!(
            (rc, out.as_str()),
            (
                0,
                format!("{key}=true default=false differs=yes\n").as_str()
            ),
            "true is a known, valid value in force"
        );
        let (rc, out) = t.mm(&["--json", "settings", "show", key]);
        assert_eq!(rc, 0, "{out}");
        let got: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            got,
            json!({"in_force": "current", "problem": null,
                   "settings": {key: {"default": false, "differs": true, "value": true}}})
        );

        t.settings(&format!("[user_yield]\n{name} = false\n"));
        let (rc, out) = t.mm(&["settings", "show", key]);
        assert_eq!(
            (rc, out.as_str()),
            (
                0,
                format!("{key}=false default=false differs=no\n").as_str()
            )
        );

        for bad in ["\"yes\"", "1", "\"true\""] {
            let t = Tmp::new("bad");
            t.settings(&format!("[user_yield]\n{name} = {bad}\n"));
            let (rc, out) = t.mm(&["--json", "settings", "show", key]);
            assert_eq!(rc, 1, "{name} = {bad} is refused: {out}");
            let got: Value = serde_json::from_str(&out).unwrap();
            assert_ne!(got["in_force"], json!("current"), "{bad}: {out}");
            assert!(
                got["problem"]
                    .as_str()
                    .is_some_and(|p| p.contains(key) && !p.contains("unknown setting")),
                "{name} = {bad}: the problem names the key as a bad value, not an unknown key: {out}"
            );
            // the master switch is refused the same way (the contract's model)
            let c = Tmp::new("bad-enabled");
            c.settings(&format!("[user_yield]\nenabled = {bad}\n"));
            let (rc, out) = c.mm(&["--json", "settings", "show", "user_yield.enabled"]);
            assert_eq!(rc, 1, "control: enabled = {bad}: {out}");
        }
    }
}

/// `mm resources` rows carry `age_s` (wall-clock seconds since the status time), which can tick during the test on a
/// loaded host. Remove every `age_s` key so the comparison checks everything else byte for byte (review U5 S2).
fn strip_age(v: &mut Value) {
    match v {
        Value::Object(m) => {
            m.remove("age_s");
            m.values_mut().for_each(strip_age);
        }
        Value::Array(a) => a.iter_mut().for_each(strip_age),
        _ => {}
    }
}

fn json_without_age(out: &str) -> Value {
    let mut v: Value = serde_json::from_str(out).unwrap();
    strip_age(&mut v);
    v
}

/// The plain output prints `age_s=<n>` tokens; mask the number only.
fn plain_without_age(out: &str) -> String {
    out.split('\n')
        .map(|l| {
            l.split(' ')
                .map(|t| {
                    if t.starts_with("age_s=") {
                        "age_s=*"
                    } else {
                        t
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn u5_cli3_safe_off_the_keys_set_change_no_byte_of_resources() {
    let t = Tmp::new("safe-off");
    let now = now_epoch();
    // main d586153's OFF object (contract 1.5 + 5.3)
    let off = json!({"state": "OFF", "cap": null, "reasons": [], "drain_eta_s": null, "since": null,
                     "last_active_epoch": null});
    t.status(&off, now);

    let (rc, json_a) = t.mm(&["--json", "resources"]);
    assert_eq!(rc, 0, "{json_a}");
    let doc: Value = serde_json::from_str(&json_a).unwrap();
    let machine = doc["resources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["resource"] == json!("machine"))
        .unwrap_or_else(|| panic!("no machine row: {json_a}"));
    assert_eq!(machine["user_yield"], off, "the main OFF object: {json_a}");
    assert!(
        machine["age_s"]
            .as_i64()
            .is_some_and(|a| (0..=60).contains(&a)),
        "age_s is a small whole number: {json_a}"
    );
    assert!(
        json_a.contains("\"age_s\""),
        "the row has age_s (so stripping it is needed): {json_a}"
    );
    let want_json = json_without_age(&json_a);
    let (_, plain_a) = t.mm(&["resources"]);
    assert!(
        plain_a.contains("age_s="),
        "plain row prints age_s: {plain_a}"
    );
    let want_plain = plain_without_age(&plain_a);

    for text in [
        "[user_yield]\ncount_own_user = true\n",
        "[user_yield]\ncount_own_user = false\n",
        "[user_yield]\nenabled = false\ncount_own_user = true\n",
        "[user_yield]\nheadless_remote_only = false\n",
        "[user_yield]\nheadless_remote_only = true\n",
        "[user_yield]\ncount_own_user = false\nheadless_remote_only = false\n",
        "[user_yield]\nenabled = false\ncount_own_user = true\nheadless_remote_only = true\n",
    ] {
        t.settings(text);
        // the file is valid and in force (not an invalid file that the tool ignores)
        for key in NEW {
            let (rc, shown) = t.mm(&["--json", "settings", "show", key]);
            assert_eq!(rc, 0, "{text:?}: {shown}");
            let shown: Value = serde_json::from_str(&shown).unwrap();
            assert_eq!(shown["in_force"], json!("current"), "{text:?}: {shown}");
        }
        let (rc, json_b) = t.mm(&["--json", "resources"]);
        assert_eq!(rc, 0, "{text:?}: {json_b}");
        assert_eq!(
            json_without_age(&json_b),
            want_json,
            "{text:?}: mm resources --json must be identical (age_s aside): {json_b}"
        );
        let (_, plain_b) = t.mm(&["resources"]);
        assert_eq!(
            plain_without_age(&plain_b),
            want_plain,
            "{text:?}: mm resources must be byte-identical (age_s aside): {plain_b}"
        );
    }
}
