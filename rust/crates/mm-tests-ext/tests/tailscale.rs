// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_tailscale.py (the SSH tunnel plan: core/mmtailscale.py; crate mm-export, C12).
//!
//! Plans only: no test starts SSH or touches a tailnet. NOT-PORTED.md lists the CLI cases and the `os.execv` mock.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

#[path = "common/export_api.rs"]
mod api;

use mm_tests_ext::{code_dir, plist_dict};
use serde_json::{Value, json};

fn plan(peer: &str, user: &str) -> Value {
    api::tailscale_tunnel(&json!(peer), &json!(user), None).unwrap()
}

fn argv(plan: &Value) -> Vec<String> {
    plan["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_string())
        .collect()
}

/// test_tailscale.py Tunnel.test_default_is_local_read_only_forward_without_shell_or_remote_command
#[test]
fn default_is_local_read_only_forward_without_shell_or_remote_command() {
    let p = plan("worker.example.ts.net", "worker");
    let argv = argv(&p);
    assert_eq!(argv[0], "/usr/bin/ssh");
    assert_eq!(
        argv[argv.len() - 6..],
        [
            "-L",
            "127.0.0.1:19877:127.0.0.1:9877",
            "-l",
            "worker",
            "--",
            "worker.example.ts.net"
        ]
    );
    for word in [
        "-N",
        "-T",
        "BatchMode=yes",
        "StrictHostKeyChecking=yes",
        "ExitOnForwardFailure=yes",
        "ForwardAgent=no",
        "PermitLocalCommand=no",
        "ProxyCommand=none",
        "ProxyJump=none",
        "ControlPath=none",
        "GatewayPorts=no",
    ] {
        assert!(argv.iter().any(|a| a == word), "{word}");
    }
    assert_eq!(argv[1..3], ["-F", "/dev/null"]);
    assert_eq!(p["status_url"], "http://127.0.0.1:19877/status.json");
}

/// test_tailscale.py Tunnel.test_tailnet_addresses_and_distinct_peer_port
#[test]
fn tailnet_addresses_and_distinct_peer_port() {
    for peer in [
        "100.64.0.1",
        "100.127.255.254",
        "fd7a:115c:a1e0::1",
        "WORKER.Example.ts.net",
    ] {
        let p =
            api::tailscale_tunnel(&json!(peer), &json!("_worker-2"), Some(&json!(19878))).unwrap();
        let argv = argv(&p);
        assert!(
            argv.iter().any(|a| a == "127.0.0.1:19878:127.0.0.1:9877"),
            "{peer}"
        );
        assert_eq!(argv.last().unwrap(), peer);
    }
}

/// test_tailscale.py Tunnel.test_peer_must_be_explicit_tailnet_destination_and_not_an_option
#[test]
fn peer_must_be_explicit_tailnet_destination_and_not_an_option() {
    let long = format!("a.{}.ts.net", "b".repeat(64));
    let at = format!("user@{}", "worker.example.ts.net");
    let peers = [
        Value::Null,
        json!(""),
        json!("worker"),
        json!("example.com"),
        json!("worker.ts.net"),
        json!("127.0.0.1"),
        json!("100.128.0.1"),
        json!("100.63.255.255"),
        json!("::1"),
        json!("fd7a:115c:a1e1::1"),
        json!("fd7a:115c:a1e0::1%eth0"),
        json!("-oProxyCommand=evil"),
        json!("a\n.b.ts.net"),
        json!("$(id).example.ts.net"),
        json!(at),
        json!("a..example.ts.net"),
        json!("-a.example.ts.net"),
        json!("a_.example.ts.net"),
        json!(long),
    ];
    for peer in peers {
        assert!(
            api::tailscale_tunnel(&peer, &json!("worker"), None).is_err(),
            "{peer}"
        );
    }
}

/// test_tailscale.py Tunnel.test_user_and_port_injection_and_privileged_ports_rejected
#[test]
fn user_and_port_injection_and_privileged_ports_rejected() {
    let peer = json!("worker.example.ts.net");
    for user in [
        Value::Null,
        json!(""),
        json!("-root"),
        json!("a b"),
        json!("a;id"),
        json!("a\n"),
        json!("a".repeat(65)),
    ] {
        assert!(api::tailscale_tunnel(&peer, &user, None).is_err(), "{user}");
    }
    for port in [
        json!(0),
        json!(22),
        json!(1023),
        json!(65536),
        json!(true),
        json!(19877.0),
        json!("19877"),
    ] {
        assert!(
            api::tailscale_tunnel(&peer, &json!("worker"), Some(&port)).is_err(),
            "{port}"
        );
    }
}

/// test_tailscale.py Tunnel.test_launchd_template_uses_same_safe_cli_and_independent_label
#[test]
fn launchd_template_uses_same_safe_cli_and_independent_label() {
    let path = code_dir().join("monitoring/tailscale/org.machine-manager.tailscale.PEER.plist");
    let doc = plist_dict(&std::fs::read_to_string(path).unwrap());
    assert_eq!(doc["Label"], "org.machine-manager.tailscale.PEER");
    assert_eq!(
        doc["ProgramArguments"].as_array().unwrap()[1..],
        json!([
            "tailscale",
            "--peer",
            "PEER.TAILNET.ts.net",
            "--user",
            "SSH_USER",
            "--port",
            "19877"
        ])
        .as_array()
        .unwrap()[..]
    );
    assert_eq!(doc["KeepAlive"], json!(true));
    assert_eq!(doc["ThrottleInterval"], json!(15));
}

/// test_tailscale.py Tunnel.test_real_openssh_parses_options_without_connecting (`ssh -G` prints the parsed options
/// and never connects; still ignored by default because the T5 rules run no real ssh)
#[test]
#[ignore = "runs /usr/bin/ssh -G (no connection); the T5 rules run no real ssh: run it by name with --ignored"]
fn real_openssh_parses_options_without_connecting() {
    if !std::path::Path::new(&api::tailscale_ssh()).is_file() {
        println!("skipped: /usr/bin/ssh unavailable");
        return;
    }
    let argv = argv(&plan("worker.example.ts.net", "worker"));
    let out = std::process::Command::new(&argv[0])
        .arg("-G")
        .args(&argv[1..])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    for want in [
        "hostname worker.example.ts.net",
        "user worker",
        "stricthostkeychecking true",
        "batchmode yes",
    ] {
        assert!(lines.contains(&want), "{want}");
    }
    let forwards: Vec<&&str> = lines
        .iter()
        .filter(|l| l.starts_with("localforward "))
        .collect();
    assert_eq!(forwards.len(), 1);
    for part in ["127.0.0.1", "19877", "9877"] {
        assert!(forwards[0].contains(part), "{part}");
    }
}
