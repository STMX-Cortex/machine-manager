// SPDX-License-Identifier: Apache-2.0
//! U3 `[transport]` settings (contract 3.1, tests 3.6.7): defaults, each key's range, labels, the peer tables (a DNS
//! name, a bad port, 9 peers, duplicate names, missing keys), and `enabled = false` with peers set.
//!
//! Every check goes through the existing entry points (`settings::defaults`, `settings::merge`, `settings::flatten`,
//! `settings::parse_toml`, `settings::validate`, `settings::settings_json_schema`), so this file needs no guessed
//! program names and no `mod api`. Addresses: documentation ranges and loopback only; nothing here connects.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_base::settings;
use serde_json::{Map, Value, json};

/// The defaults with keys over them (as a settings.toml would set them).
fn flat_with(over: &[(&str, Value)]) -> Map<String, Value> {
    let mut flat = settings::defaults();
    for (k, v) in over {
        flat.insert((*k).to_string(), v.clone());
    }
    flat
}

/// The problems for `over`; at least one must name `key` (and `value_text`, when given).
fn assert_refused(over: &[(&str, Value)], key: &str, value_text: Option<&str>) {
    let bad = settings::validate(&flat_with(over), None);
    assert!(
        bad.iter()
            .any(|m| m.contains(key) && value_text.is_none_or(|t| m.contains(t))),
        "{over:?} must be refused naming {key} (value {value_text:?}); got {bad:?}"
    );
}

fn assert_accepted(over: &[(&str, Value)]) {
    assert_eq!(
        settings::validate(&flat_with(over), None),
        Vec::<String>::new(),
        "{over:?} must be accepted"
    );
}

/// One peer table.
fn peer(name: &str, address: &str) -> Value {
    json!({"name": name, "address": address})
}

/// `transport.peers` = `peers`, with the section enabled.
fn peers_over(peers: Value) -> Vec<(&'static str, Value)> {
    vec![
        ("transport.enabled", json!(true)),
        ("transport.peers", peers),
    ]
}

fn assert_peers_refused(peers: Value) {
    assert_refused(&peers_over(peers), "transport.peers", None);
}

fn assert_peers_accepted(peers: Value) {
    assert_accepted(&peers_over(peers));
}

/// `n` peers with different names and documentation-range addresses.
fn n_peers(n: usize) -> Value {
    Value::Array(
        (0..n)
            .map(|i| {
                peer(
                    &format!("build-host-{}", i + 1),
                    &format!("192.0.2.{}", i + 10),
                )
            })
            .collect(),
    )
}

const KEYS: [&str; 8] = [
    "transport.enabled",
    "transport.probe_s",
    "transport.timeout_ms",
    "transport.up_after",
    "transport.down_after",
    "transport.control",
    "transport.fallback",
    "transport.peers",
];

// ------------------------------------------------------------------------------------------------ defaults

#[test]
fn s1_defaults_have_every_transport_key_and_validate_clean() {
    let flat = settings::defaults();
    let expected: [(&str, Value); 8] = [
        ("transport.enabled", json!(false)),
        ("transport.probe_s", json!(10)),
        ("transport.timeout_ms", json!(400)),
        ("transport.up_after", json!(2)),
        ("transport.down_after", json!(1)),
        ("transport.control", json!("tailscale")),
        ("transport.fallback", json!("tailscale")),
        ("transport.peers", json!([])),
    ];
    for (key, want) in &expected {
        let got = flat
            .get(*key)
            .unwrap_or_else(|| panic!("settings.default.toml has no {key}"));
        match (got, want) {
            (Value::Number(g), Value::Number(w)) => assert_eq!(
                g.as_f64(),
                w.as_f64(),
                "default for {key}: got {got}, want {want}"
            ),
            _ => assert_eq!(got, want, "default for {key}"),
        }
    }
    assert_eq!(
        settings::validate(&flat, None),
        Vec::<String>::new(),
        "default settings must validate cleanly"
    );
}

#[test]
fn s1_transport_keys_are_known_to_merge_and_in_the_settings_schema() {
    let mut over = Map::new();
    over.insert("transport.enabled".into(), json!(true));
    over.insert("transport.probe_s".into(), json!(30));
    over.insert("transport.timeout_ms".into(), json!(250));
    over.insert("transport.up_after".into(), json!(3));
    over.insert("transport.down_after".into(), json!(2));
    over.insert("transport.control".into(), json!("tailscale"));
    over.insert("transport.fallback".into(), json!("lan_1g"));
    over.insert(
        "transport.peers".into(),
        json!([{"name": "build-host-1", "address": "192.0.2.10", "port": 2222,
                "fast": "thunderbolt_40g"}]),
    );
    let (flat, unknown) = settings::merge(&over);
    assert_eq!(
        unknown,
        Vec::<String>::new(),
        "transport keys must be known"
    );
    assert_eq!(settings::validate(&flat, None), Vec::<String>::new());

    // schemas/settings.schema.json is generated from this: every key is a required property
    let schema = settings::settings_json_schema();
    let props = schema["properties"]
        .as_object()
        .unwrap_or_else(|| panic!("settings schema has no properties: {schema}"));
    let required: Vec<&str> = schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for key in KEYS {
        assert!(props.contains_key(key), "settings schema lacks {key}");
        assert!(
            required.contains(&key),
            "settings schema does not require {key}"
        );
    }
}

#[test]
fn s1_toml_peer_tables_parse_and_validate() {
    // [[transport.peers]] tables and inline tables are both valid TOML for the same list
    let tables = "[transport]\nenabled = true\nfallback = \"lan_1g\"\n\n\
                  [[transport.peers]]\nname = \"build-host-1\"\naddress = \"192.0.2.10\"\nport = 2222\n\
                  fast = \"thunderbolt_40g\"\n\n\
                  [[transport.peers]]\nname = \"build-host-2\"\naddress = \"2001:db8::20\"\n";
    let inline = "[transport]\nenabled = true\nfallback = \"lan_1g\"\npeers = [\
                  { name = \"build-host-1\", address = \"192.0.2.10\", port = 2222, fast = \"thunderbolt_40g\" }, \
                  { name = \"build-host-2\", address = \"2001:db8::20\" }]\n";
    for text in [tables, inline] {
        let doc = settings::parse_toml(text).unwrap();
        let (flat, unknown) = settings::merge(&settings::flatten(&doc));
        assert_eq!(unknown, Vec::<String>::new(), "{text}");
        let peers = flat["transport.peers"].as_array().unwrap();
        assert_eq!(peers.len(), 2, "{text}");
        assert_eq!(peers[0]["name"], json!("build-host-1"));
        assert_eq!(peers[1]["address"], json!("2001:db8::20"));
        assert_eq!(
            settings::validate(&flat, None),
            Vec::<String>::new(),
            "{text}"
        );
    }
}

// ------------------------------------------------------------------------------------------------ scalar ranges

#[test]
fn s2_scalar_ranges_and_types() {
    let refused: [(&str, Value); 22] = [
        ("transport.enabled", json!("yes")),
        ("transport.enabled", json!(1)),
        ("transport.probe_s", json!(4)),
        ("transport.probe_s", json!(301)),
        ("transport.probe_s", json!("10")),
        ("transport.probe_s", json!(null)),
        ("transport.timeout_ms", json!(49)),
        ("transport.timeout_ms", json!(501)),
        ("transport.timeout_ms", json!(0)),
        ("transport.timeout_ms", json!(true)),
        ("transport.up_after", json!(0)),
        ("transport.up_after", json!(11)),
        ("transport.up_after", json!(1.5)),
        ("transport.down_after", json!(0)),
        ("transport.down_after", json!(11)),
        ("transport.down_after", json!("1")),
        ("transport.control", json!(5)),
        ("transport.fallback", json!(null)),
        ("transport.peers", json!("build-host-1")),
        ("transport.peers", json!({"name": "build-host-1"})),
        ("transport.peers", json!(null)),
        ("transport.peers", json!(1)),
    ];
    for (key, val) in refused {
        assert_refused(&[(key, val)], key, None);
    }
    let accepted: [(&str, Value); 10] = [
        ("transport.probe_s", json!(5)),
        ("transport.probe_s", json!(300)),
        ("transport.timeout_ms", json!(50)),
        ("transport.timeout_ms", json!(500)),
        ("transport.up_after", json!(1)),
        ("transport.up_after", json!(10)),
        ("transport.down_after", json!(1)),
        ("transport.down_after", json!(10)),
        ("transport.enabled", json!(true)),
        ("transport.peers", json!([])),
    ];
    for (key, val) in accepted {
        assert_accepted(&[(key, val)]);
    }
}

#[test]
fn s2_timeout_501_is_refused_naming_the_value() {
    assert_refused(
        &[("transport.timeout_ms", json!(501))],
        "transport.timeout_ms",
        Some("501"),
    );
}

// ------------------------------------------------------------------------------------------------ labels

#[test]
fn s3_bad_labels_refused_naming_key_and_value() {
    let too_long = "a".repeat(33);
    let bad_labels = [
        "Tailscale",
        "fast-link",
        "fast link",
        "fast.link",
        "",
        "a/b",
        "40G!",
        too_long.as_str(),
    ];
    for key in ["transport.control", "transport.fallback"] {
        for bad in bad_labels {
            let shown = format!("'{bad}'");
            assert_refused(&[(key, json!(bad))], key, Some(shown.as_str()));
        }
    }
    let longest = "a".repeat(32);
    for ok in [
        "tailscale",
        "lan_1g",
        "thunderbolt_40g",
        "0",
        "_",
        longest.as_str(),
    ] {
        assert_accepted(&[("transport.control", json!(ok))]);
        assert_accepted(&[("transport.fallback", json!(ok))]);
        assert_peers_accepted(
            json!([{"name": "build-host-1", "address": "192.0.2.10", "fast": ok}]),
        );
    }
    // the peer's fast label follows the same rule
    for bad in bad_labels {
        assert_peers_refused(
            json!([{"name": "build-host-1", "address": "192.0.2.10", "fast": bad}]),
        );
    }
    assert_peers_refused(json!([{"name": "build-host-1", "address": "192.0.2.10", "fast": 40}]));
}

// ------------------------------------------------------------------------------------------------ peer tables

#[test]
fn s4_a_dns_name_or_a_non_literal_address_is_refused() {
    for bad in [
        "build-host-1",
        "build-host-1.example",
        "localhost",
        "192.0.2.10:22",
        "[2001:db8::10]",
        "[2001:db8::10]:22",
        "192.0.2",
        "192.0.2.256",
        "2001:db8::zz",
        " 192.0.2.10",
        "192.0.2.10 ",
        "",
    ] {
        assert_peers_refused(json!([peer("build-host-1", bad)]));
    }
    // not a string
    assert_peers_refused(json!([{"name": "build-host-1", "address": 3221225994_u64}]));
    assert_peers_refused(json!([{"name": "build-host-1", "address": ["192.0.2.10"]}]));
    // IP literals of both families are accepted
    for ok in [
        "192.0.2.10",
        "127.0.0.1",
        "2001:db8::10",
        "::1",
        "2001:db8:0:0:0:0:0:1",
    ] {
        assert_peers_accepted(json!([peer("build-host-1", ok)]));
    }
}

#[test]
fn s4_a_bad_port_is_refused_and_the_default_port_is_valid() {
    for bad in [
        json!(0),
        json!(65536),
        json!(-1),
        json!(22.5),
        json!("22"),
        json!(true),
        json!(null),
    ] {
        assert_peers_refused(
            json!([{"name": "build-host-1", "address": "192.0.2.10", "port": bad}]),
        );
    }
    for ok in [1, 22, 2222, 65535] {
        assert_peers_accepted(
            json!([{"name": "build-host-1", "address": "192.0.2.10", "port": ok}]),
        );
    }
    // no port key: the default 22 applies
    assert_peers_accepted(json!([peer("build-host-1", "192.0.2.10")]));
}

#[test]
fn s4_nine_peers_are_refused_eight_accepted() {
    assert_peers_refused(n_peers(9));
    assert_peers_accepted(n_peers(8));
}

#[test]
fn s4_duplicate_names_are_refused() {
    assert_peers_refused(json!([
        peer("build-host-1", "192.0.2.10"),
        peer("build-host-1", "192.0.2.11"),
    ]));
    // different names on one address are two peers (not refused by the name rule)
    assert_peers_accepted(json!([
        peer("build-host-1", "192.0.2.10"),
        peer("build-host-2", "192.0.2.11"),
    ]));
}

#[test]
fn s4_name_and_address_are_required_and_the_name_follows_the_host_pattern() {
    assert_peers_refused(json!([{"address": "192.0.2.10"}]));
    assert_peers_refused(json!([{"name": "build-host-1"}]));
    assert_peers_refused(json!([{}]));
    assert_peers_refused(json!(["build-host-1"]));
    assert_peers_refused(json!([["build-host-1", "192.0.2.10"]]));
    let too_long = "a".repeat(64);
    for bad in [
        "",
        "-host",
        ".host",
        "_host",
        "a b",
        "a/b",
        "host!",
        "h:st",
        too_long.as_str(),
    ] {
        assert_peers_refused(json!([peer(bad, "192.0.2.10")]));
    }
    assert_peers_refused(json!([{"name": 7, "address": "192.0.2.10"}]));
    let longest = "a".repeat(63);
    for ok in ["build-host-1", "h.ex_1", "0", longest.as_str()] {
        assert_peers_accepted(json!([peer(ok, "192.0.2.10")]));
    }
}

#[test]
fn s4_one_bad_peer_among_good_ones_fails_the_check() {
    assert_peers_refused(json!([
        peer("build-host-1", "192.0.2.10"),
        peer("build-host-2", "build-host-2"),
        peer("build-host-3", "192.0.2.12"),
    ]));
}

// ------------------------------------------------------------------------------------------------ enabled = false

#[test]
fn s5_disabled_with_peers_set_is_valid() {
    assert_accepted(&[
        ("transport.enabled", json!(false)),
        (
            "transport.peers",
            json!([
                {"name": "build-host-1", "address": "192.0.2.10", "port": 2222, "fast": "thunderbolt_40g"},
                {"name": "build-host-2", "address": "2001:db8::20"},
            ]),
        ),
    ]);
}

#[test]
fn s5_enabled_with_no_peers_is_valid() {
    assert_accepted(&[
        ("transport.enabled", json!(true)),
        ("transport.peers", json!([])),
    ]);
}
