// SPDX-License-Identifier: Apache-2.0
//! U1 `[user_yield]` settings defaults, schema bounds, and cross-key validation (T1, T5).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use mm_base::settings::{self, Lim};
use serde_json::{Value, json};

#[test]
fn defaults_include_all_user_yield_keys_and_validate_clean() {
    let flat = settings::defaults();
    let expected: [(&str, Value); 10] = [
        ("user_yield.enabled", json!(false)),
        ("user_yield.active_slots", json!(0)),
        ("user_yield.mac_yield_slots", json!(2)),
        ("user_yield.mac_idle_s", json!(300)),
        ("user_yield.drain_pairs", json!(2)),
        ("user_yield.drain_eta_default_s", json!(180)),
        ("user_yield.ramp_up_step_s", json!(60)),
        (
            "user_yield.ignore_users",
            json!("greeter,gdm,sddm,lightdm,root"),
        ),
        ("user_yield.probe_timeout_s", json!(5)),
        ("user_yield.banner_file", json!("")),
    ];
    for (key, want) in expected {
        assert_eq!(
            flat.get(key),
            Some(&want),
            "default for {key} does not match [user_yield] specification"
        );
    }
    assert_eq!(
        settings::validate(&flat, None),
        Vec::<String>::new(),
        "default settings must validate cleanly"
    );
}

#[test]
fn schema_entries_and_ranges_match_contract() {
    let cases: [(&str, &str, Option<Lim>, Option<Lim>); 10] = [
        ("user_yield.enabled", "bool", None, None),
        (
            "user_yield.active_slots",
            "int",
            Some(Lim::I(0)),
            Some(Lim::I(16)),
        ),
        (
            "user_yield.mac_yield_slots",
            "int",
            Some(Lim::I(0)),
            Some(Lim::I(8)),
        ),
        (
            "user_yield.mac_idle_s",
            "int",
            Some(Lim::I(30)),
            Some(Lim::I(3600)),
        ),
        (
            "user_yield.drain_pairs",
            "int",
            Some(Lim::I(0)),
            Some(Lim::I(8)),
        ),
        (
            "user_yield.drain_eta_default_s",
            "int",
            Some(Lim::I(0)),
            Some(Lim::I(3600)),
        ),
        (
            "user_yield.ramp_up_step_s",
            "int",
            Some(Lim::I(10)),
            Some(Lim::I(3600)),
        ),
        ("user_yield.ignore_users", "str", None, None),
        (
            "user_yield.probe_timeout_s",
            "num",
            Some(Lim::F(0.5)),
            Some(Lim::I(30)),
        ),
        ("user_yield.banner_file", "str", None, None),
    ];
    for (key, kind, lo, hi) in cases {
        let entry =
            settings::schema_entry(key).unwrap_or_else(|| panic!("missing schema entry for {key}"));
        assert_eq!(entry.kind, kind, "{key} kind");
        assert_eq!(entry.lo, lo, "{key} lo");
        assert_eq!(entry.hi, hi, "{key} hi");
    }

    // Out-of-range and wrong-type values must be rejected.
    let bad_values: [(&str, Value); 14] = [
        ("user_yield.enabled", json!("yes")),
        ("user_yield.active_slots", json!(-1)),
        ("user_yield.active_slots", json!(17)),
        ("user_yield.active_slots", json!(1.5)),
        ("user_yield.mac_yield_slots", json!(-1)),
        ("user_yield.mac_yield_slots", json!(9)),
        ("user_yield.mac_idle_s", json!(29)),
        ("user_yield.mac_idle_s", json!(3601)),
        ("user_yield.drain_pairs", json!(-1)),
        ("user_yield.drain_pairs", json!(9)),
        ("user_yield.drain_eta_default_s", json!(-1)),
        ("user_yield.ramp_up_step_s", json!(9)),
        ("user_yield.probe_timeout_s", json!(0.4)),
        ("user_yield.probe_timeout_s", json!(30.1)),
    ];
    for (key, val) in bad_values {
        let mut flat = settings::defaults();
        flat.insert(key.to_string(), val.clone());
        let bad = settings::validate(&flat, None);
        assert!(
            bad.iter().any(|m| m.contains(key)),
            "{key}={val} should be rejected, got {bad:?}"
        );
    }

    // Boundary values (including fractional probe_timeout_s = 0.5) must be accepted.
    let mut flat = settings::defaults();
    flat.insert("user_yield.enabled".into(), json!(true));
    flat.insert("slots.ceiling".into(), json!(16));
    flat.insert("user_yield.active_slots".into(), json!(16));
    flat.insert("user_yield.mac_yield_slots".into(), json!(8));
    flat.insert("user_yield.mac_idle_s".into(), json!(30));
    flat.insert("user_yield.drain_pairs".into(), json!(8));
    flat.insert("user_yield.drain_eta_default_s".into(), json!(0));
    flat.insert("user_yield.ramp_up_step_s".into(), json!(10));
    flat.insert("user_yield.probe_timeout_s".into(), json!(0.5));
    flat.insert("user_yield.banner_file".into(), json!("yield-banner.txt"));
    assert_eq!(settings::validate(&flat, None), Vec::<String>::new());
}

#[test]
fn t5_drain_pairs_ge_ceiling_rejected_when_enabled() {
    // Rejected when enabled = true and drain_pairs > 0 and drain_pairs >= slots.ceiling.
    for (drain_pairs, ceiling) in [(4, 4), (6, 4), (2, 2), (8, 8)] {
        let mut flat = settings::defaults();
        flat.insert("user_yield.enabled".into(), json!(true));
        flat.insert("user_yield.drain_pairs".into(), json!(drain_pairs));
        flat.insert("slots.ceiling".into(), json!(ceiling));
        flat.insert("slots.floor".into(), json!(1));
        let bad = settings::validate(&flat, None);
        assert!(
            bad.iter()
                .any(|m| m.contains("user_yield.drain_pairs") && m.contains("slots.ceiling")),
            "drain_pairs={drain_pairs}, ceiling={ceiling} must fail naming both keys; got {bad:?}"
        );
    }

    // Accepted when drain_pairs < slots.ceiling.
    {
        let mut flat = settings::defaults();
        flat.insert("user_yield.enabled".into(), json!(true));
        flat.insert("user_yield.drain_pairs".into(), json!(3));
        flat.insert("slots.ceiling".into(), json!(4));
        flat.insert("slots.floor".into(), json!(1));
        assert_eq!(settings::validate(&flat, None), Vec::<String>::new());
    }

    // Accepted when drain_pairs == 0 (monitor drain off), even if ceiling == 1.
    {
        let mut flat = settings::defaults();
        flat.insert("user_yield.enabled".into(), json!(true));
        flat.insert("user_yield.drain_pairs".into(), json!(0));
        flat.insert("slots.ceiling".into(), json!(1));
        flat.insert("slots.floor".into(), json!(1));
        assert_eq!(settings::validate(&flat, None), Vec::<String>::new());
    }

    // Accepted when enabled == false, even if drain_pairs >= slots.ceiling.
    {
        let mut flat = settings::defaults();
        flat.insert("user_yield.enabled".into(), json!(false));
        flat.insert("user_yield.drain_pairs".into(), json!(4));
        flat.insert("slots.ceiling".into(), json!(4));
        flat.insert("slots.floor".into(), json!(1));
        assert_eq!(settings::validate(&flat, None), Vec::<String>::new());
    }
}

#[test]
fn t16_banner_file_validation_refuses_unsafe_and_non_txt_names() {
    let refused = [
        "../x",
        "a/b",
        ".x.txt",
        "x.json",
        "off.json",
        "../banner.txt",
        "sub/banner.txt",
        "-bad.txt",
        "status.json",
        "banner.log",
        ".hidden",
    ];
    for name in refused {
        let mut flat = settings::defaults();
        flat.insert("user_yield.banner_file".into(), json!(name));
        let bad = settings::validate(&flat, None);
        assert!(
            bad.iter()
                .any(|m| m.contains("user_yield.banner_file") && m.contains(name)),
            "banner_file={name:?} must be refused naming key and value; got {bad:?}"
        );
    }

    // Overlong name (> 63 chars total: 60 prefix chars + ".txt" = 64) must also be refused.
    let too_long = format!("{}.txt", "a".repeat(60));
    {
        let mut flat = settings::defaults();
        flat.insert("user_yield.banner_file".into(), json!(too_long));
        let bad = settings::validate(&flat, None);
        assert!(
            bad.iter().any(|m| m.contains("user_yield.banner_file")),
            "overlong banner_file must be refused; got {bad:?}"
        );
    }

    // Accepted names: empty (off) and valid plain .txt filenames.
    for ok in ["", "login-banner.txt", "yield_banner_01.txt", "a.txt"] {
        let mut flat = settings::defaults();
        flat.insert("user_yield.banner_file".into(), json!(ok));
        assert_eq!(
            settings::validate(&flat, None),
            Vec::<String>::new(),
            "banner_file={ok:?} should be accepted"
        );
    }
}
