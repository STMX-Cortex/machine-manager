// SPDX-License-Identifier: Apache-2.0
//! `core/mmtailscale.py`: the explicit foreground OpenSSH transport over an owner-managed tailnet (TAILSCALE.md).
//!
//! [`tunnel`] builds a fixed argv and the local URL: no shell, network, credentials or file writes. [`run`] replaces
//! this process with ssh. Tests use [`tunnel`] (the `--dry-run` plan) only; they never start ssh.

use std::fmt;
use std::net::IpAddr;

use serde_json::{Value, json};

/// The default local forward port.
pub const PORT: i64 = 19877;
/// The one ssh program.
pub const SSH: &str = "/usr/bin/ssh";

const OPTIONS: [&str; 14] = [
    "BatchMode=yes",
    "StrictHostKeyChecking=yes",
    "ExitOnForwardFailure=yes",
    "ConnectTimeout=10",
    "ServerAliveInterval=15",
    "ServerAliveCountMax=3",
    "ForwardAgent=no",
    "ForwardX11=no",
    "PermitLocalCommand=no",
    "ProxyCommand=none",
    "ProxyJump=none",
    "ControlMaster=no",
    "ControlPath=none",
    "GatewayPorts=no",
];

/// A refused peer, user or port: the Python `ValueError` text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelError(pub &'static str);

impl fmt::Display for TunnelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for TunnelError {}

/// The tunnel plan: the ssh argv and the forwarded status URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub argv: Vec<String>,
    pub status_url: String,
}

impl Plan {
    /// `{"argv": [...], "status_url": "..."}` (the Python dict, in its key order).
    pub fn to_value(&self) -> Value {
        json!({"argv": self.argv, "status_url": self.status_url})
    }
}

/// `[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?` (re.fullmatch).
fn dns_label(label: &str) -> bool {
    let b = label.as_bytes();
    let alnum = |c: &u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    match b {
        [] => false,
        [one] => alnum(one),
        [first, middle @ .., last] => {
            b.len() <= 63
                && alnum(first)
                && alnum(last)
                && middle.iter().all(|c| alnum(c) || *c == b'-')
        }
    }
}

/// `[a-zA-Z_][a-zA-Z0-9_.-]{0,63}` (re.fullmatch).
fn ssh_user(user: &str) -> bool {
    let b = user.as_bytes();
    match b.split_first() {
        Some((first, rest)) => {
            (first.is_ascii_alphabetic() || *first == b'_')
                && rest.len() <= 63
                && rest
                    .iter()
                    .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(c))
        }
        None => false,
    }
}

/// Python `ipaddress.ip_address(peer)`: a dotted IPv4 (no leading zeros) or an IPv6 address (no zone).
fn ip_address(peer: &str) -> Option<IpAddr> {
    peer.parse::<IpAddr>().ok()
}

fn tailscale_ip(address: IpAddr) -> bool {
    match address {
        // 100.64.0.0/10
        IpAddr::V4(a) => {
            let o = a.octets();
            o[0] == 100 && (o[1] & 0xc0) == 64
        }
        // fd7a:115c:a1e0::/48
        IpAddr::V6(a) => {
            let s = a.segments();
            s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
        }
    }
}

/// `tunnel(peer, user, port)`: the fixed argv and the local URL, or the reason the input is refused.
pub fn tunnel(peer: &str, user: &str, port: i64) -> Result<Plan, TunnelError> {
    if peer.chars().count() > 253 || peer.contains('%') {
        return Err(TunnelError("invalid peer"));
    }
    match ip_address(peer) {
        Some(address) => {
            if !tailscale_ip(address) {
                return Err(TunnelError("use a Tailscale address"));
            }
        }
        None => {
            let lower = peer.to_lowercase();
            let labels: Vec<&str> = lower.split('.').collect();
            let n = labels.len();
            let suffix = n >= 2 && labels.get(n.saturating_sub(2)..) == Some(&["ts", "net"][..]);
            if n < 4 || !suffix || !labels.iter().all(|l| dns_label(l)) {
                return Err(TunnelError("use a full MagicDNS name or Tailscale IP"));
            }
        }
    }
    if !ssh_user(user) {
        return Err(TunnelError("invalid SSH user"));
    }
    if !(1024..=65535).contains(&port) {
        return Err(TunnelError("local port must be 1024..65535"));
    }
    let mut argv: Vec<String> = [SSH, "-F", "/dev/null", "-N", "-T"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    for option in OPTIONS {
        argv.push("-o".into());
        argv.push(option.into());
    }
    argv.extend([
        "-L".to_string(),
        format!("127.0.0.1:{port}:127.0.0.1:9877"),
        "-l".to_string(),
        user.to_string(),
        "--".to_string(),
        peer.to_string(),
    ]);
    Ok(Plan {
        argv,
        status_url: format!("http://127.0.0.1:{port}/status.json"),
    })
}

/// `run(plan)`: replace this process with ssh (signals and exit status belong to ssh; no orphan tunnel wrapper).
/// ssh gets the `--data`/`--profile` overrides (`paths::env_overrides`), as Python's changed `os.environ`.
/// Returns only when the exec fails.
pub fn run(plan: &Plan) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    command(plan).exec()
}

/// The ssh command of `run(plan)`, not started: argv[0] and arguments from the plan, the environment overrides.
pub fn command(plan: &Plan) -> std::process::Command {
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new(SSH);
    if let Some((arg0, rest)) = plan.argv.split_first() {
        cmd.arg0(arg0).args(rest);
    }
    cmd.envs(mm_base::paths::env_overrides());
    cmd
}
