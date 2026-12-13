// SPDX-License-Identifier: Apache-2.0
//! `[transport]` (capacity contract U3, 3.3 and 3.4): per peer, whether the fast bulk link is up, for status.json
//! `transport.peers.<name>`.
//!
//! Pure: the supervisor runs the probe rounds (mm-read `transport_probe`, or its test seam) and passes each result
//! in. The state lives in memory only: a restart starts every peer at UNKNOWN with 0 changes. It only reports: mm
//! moves no data and changes no route, slot, alert or notify setting; the consumer chooses the path.

use std::net::{IpAddr, SocketAddr};

use serde_json::{Map, Value};

use crate::{MmError, Settings};

/// `transport.schema_version`.
pub const TRANSPORT_SCHEMA_VERSION: i64 = 1;

/// The link state of one peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LinkState {
    /// No probe decided yet (the start, and after a changed address or port).
    #[default]
    Unknown,
    /// The fast path answers: bulk uses the peer's `fast` label.
    Up,
    /// The fast path does not answer: bulk uses `transport.fallback`.
    Down,
}

impl LinkState {
    /// The output word: `UP`, `DOWN` or `UNKNOWN`.
    pub fn as_str(self) -> &'static str {
        match self {
            LinkState::Unknown => "UNKNOWN",
            LinkState::Up => "UP",
            LinkState::Down => "DOWN",
        }
    }

    /// The state of an output word, or None.
    pub fn parse(word: &str) -> Option<LinkState> {
        match word {
            "UNKNOWN" => Some(LinkState::Unknown),
            "UP" => Some(LinkState::Up),
            "DOWN" => Some(LinkState::Down),
            _ => None,
        }
    }
}

/// One `[[transport.peers]]` table, read and checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportPeer {
    /// `name` (the key in status.json `transport.peers`).
    pub name: String,
    /// `address` (an IP literal) and `port` (default 22). Never written to any output.
    pub addr: SocketAddr,
    /// `fast` (default "fast"): the bulk word while the peer is UP.
    pub fast: String,
}

/// The `[transport]` settings (None from [`TransportConfig::from_settings`] when `transport.enabled` is false).
#[derive(Debug, Clone, PartialEq)]
pub struct TransportConfig {
    /// `transport.probe_s`: at most one probe round per this many seconds.
    pub probe_s: f64,
    /// `transport.timeout_ms`: the connect time limit of one probe.
    pub timeout_ms: u64,
    /// `transport.up_after`: good probes in a row before UNKNOWN or DOWN becomes UP (at least 1).
    pub up_after: u32,
    /// `transport.down_after`: failed probes in a row before UNKNOWN or UP becomes DOWN (at least 1).
    pub down_after: u32,
    /// `transport.control`: the control path word (never probed).
    pub control: String,
    /// `transport.fallback`: the bulk word while the fast path is not UP.
    pub fallback: String,
    /// `transport.peers`, in the settings order.
    pub peers: Vec<TransportPeer>,
}

impl Default for TransportConfig {
    /// The shipped defaults (no peers).
    fn default() -> TransportConfig {
        TransportConfig {
            probe_s: 10.0,
            timeout_ms: 400,
            up_after: 2,
            down_after: 1,
            control: "tailscale".to_string(),
            fallback: "tailscale".to_string(),
            peers: Vec::new(),
        }
    }
}

fn bad_setting(key: &str, what: &str) -> MmError {
    MmError::new(
        "E_SETTING",
        format!("setting {key} {what}"),
        "correct settings.toml; mm check",
    )
}

/// One peer table (the settings check refuses every form this refuses).
fn read_peer(i: usize, v: &Value) -> Result<TransportPeer, MmError> {
    let key = format!("transport.peers[{i}]");
    let m = v
        .as_object()
        .ok_or_else(|| bad_setting(&key, "is not a table"))?;
    let name = m
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| mm_base::settings::is_valid_capacity_host(n))
        .ok_or_else(|| bad_setting(&key, "has no valid name"))?;
    let ip: IpAddr = m
        .get("address")
        .and_then(Value::as_str)
        .and_then(mm_base::settings::transport_address)
        .ok_or_else(|| bad_setting(&key, "has no IP address"))?;
    let port = match m.get("port") {
        None => mm_base::settings::TRANSPORT_DEFAULT_PORT,
        Some(p) => mm_base::settings::transport_port(p)
            .ok_or_else(|| bad_setting(&key, "has a bad port"))?,
    };
    let fast = match m.get("fast") {
        None => mm_base::settings::TRANSPORT_DEFAULT_FAST,
        Some(f) => f
            .as_str()
            .filter(|f| mm_base::settings::is_valid_transport_label(f))
            .ok_or_else(|| bad_setting(&key, "has a bad fast label"))?,
    };
    Ok(TransportPeer {
        name: name.to_string(),
        addr: SocketAddr::new(ip, port),
        fast: fast.to_string(),
    })
}

impl TransportConfig {
    /// The `[transport]` settings, or None when `transport.enabled` is false (then no probe runs and nothing is
    /// written).
    pub fn from_settings(s: &Settings) -> Result<Option<TransportConfig>, MmError> {
        if !s.bool("transport.enabled")? {
            return Ok(None);
        }
        TransportConfig::read(s).map(Some)
    }

    /// The `[transport]` settings, whatever `transport.enabled` says.
    pub fn read(s: &Settings) -> Result<TransportConfig, MmError> {
        let count = |key: &str| -> Result<u32, MmError> {
            u32::try_from(s.int(key)?)
                .map(|n| n.max(1))
                .map_err(|_| bad_setting(key, "is out of range"))
        };
        let timeout_ms = u64::try_from(s.int("transport.timeout_ms")?)
            .map_err(|_| bad_setting("transport.timeout_ms", "is out of range"))?;
        let peers = match s.get("transport.peers") {
            Some(Value::Array(a)) => a
                .iter()
                .enumerate()
                .map(|(i, v)| read_peer(i, v))
                .collect::<Result<Vec<_>, _>>()?,
            _ => return Err(bad_setting("transport.peers", "is not a list")),
        };
        Ok(TransportConfig {
            probe_s: s.num("transport.probe_s")?,
            timeout_ms,
            up_after: count("transport.up_after")?,
            down_after: count("transport.down_after")?,
            control: s.str("transport.control")?.to_string(),
            fallback: s.str("transport.fallback")?.to_string(),
            peers,
        })
    }
}

/// The in-memory state of one peer.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PeerState {
    /// UNKNOWN, UP or DOWN.
    pub state: LinkState,
    /// Good probes in a row (0 after a failed one).
    pub ok_run: u32,
    /// Failed probes in a row (0 after a good one).
    pub fail_run: u32,
    /// The time of the last state change (None while UNKNOWN).
    pub since: Option<f64>,
    /// UP<->DOWN changes since mm started (UNKNOWN -> UP or DOWN does not count); saturates at u32::MAX.
    pub changes: u32,
    /// The elapsed ms of the last probe (None before the first).
    pub probe_ms: Option<u64>,
    /// The time of the last probe (None before the first).
    pub last_probe: Option<f64>,
}

/// One probe result applied to a peer's state (contract 3.3). UNKNOWN or DOWN becomes UP after `up_after` good
/// probes in a row; UNKNOWN or UP becomes DOWN after `down_after` failed probes in a row. A change sets `since` to
/// `now`; only UP<->DOWN counts in `changes`.
pub fn transport_step(
    prev: &PeerState,
    ok: bool,
    ms: u64,
    now: f64,
    cfg: &TransportConfig,
) -> PeerState {
    let mut next = prev.clone();
    next.probe_ms = Some(ms);
    next.last_probe = Some(now);
    let target = if ok {
        next.ok_run = next.ok_run.saturating_add(1);
        next.fail_run = 0;
        (next.ok_run >= cfg.up_after.max(1)).then_some(LinkState::Up)
    } else {
        next.fail_run = next.fail_run.saturating_add(1);
        next.ok_run = 0;
        (next.fail_run >= cfg.down_after.max(1)).then_some(LinkState::Down)
    };
    if let Some(t) = target
        && t != prev.state
    {
        if prev.state != LinkState::Unknown {
            next.changes = next.changes.saturating_add(1);
        }
        next.state = t;
        next.since = Some(now);
    }
    next
}

/// The peers of `cfg` with the state they keep from `prev` (contract 3.3): a peer with the same name and the same
/// address and port keeps its state (a changed `fast` label too); a new peer, or one whose address or port changed,
/// starts at UNKNOWN; a peer no longer in the settings is dropped. In the settings order.
pub fn transport_sync(
    prev: &[(TransportPeer, PeerState)],
    cfg: &TransportConfig,
) -> Vec<(TransportPeer, PeerState)> {
    cfg.peers
        .iter()
        .map(|p| {
            let kept = prev
                .iter()
                .find(|(old, _)| old.name == p.name && old.addr == p.addr)
                .map(|(_, st)| st.clone())
                .unwrap_or_default();
            (p.clone(), kept)
        })
        .collect()
}

/// One probe round applied to every peer, in order: `results[i]` = (ok, elapsed ms) of `peers[i]`. A peer without a
/// result counts as a failed probe.
pub fn transport_apply(
    peers: &mut [(TransportPeer, PeerState)],
    results: &[(bool, u64)],
    now: f64,
    cfg: &TransportConfig,
) {
    let mut results = results.iter();
    for (_, st) in peers.iter_mut() {
        let (ok, ms) = results.next().copied().unwrap_or((false, 0));
        *st = transport_step(st, ok, ms, now, cfg);
    }
}

fn opt_time(t: Option<f64>) -> Result<Value, MmError> {
    t.map_or(Ok(Value::Null), mm_base::pyjson::float_value)
}

/// One peer's entry (contract 3.4), keys in the contract's order. No address and no port.
pub fn transport_peer_entry(
    peer: &TransportPeer,
    st: &PeerState,
    cfg: &TransportConfig,
) -> Result<Map<String, Value>, MmError> {
    let up = st.state == LinkState::Up;
    let bulk = if up { &peer.fast } else { &cfg.fallback };
    let mut e = Map::new();
    e.insert("peer".into(), Value::String(peer.name.clone()));
    e.insert("state".into(), Value::String(st.state.as_str().to_string()));
    e.insert("bulk".into(), Value::String(bulk.clone()));
    e.insert("control".into(), Value::String(cfg.control.clone()));
    e.insert("tb_connected".into(), Value::Bool(up));
    e.insert(
        "probe_ms".into(),
        st.probe_ms.map_or(Value::Null, Value::from),
    );
    e.insert("last_probe".into(), opt_time(st.last_probe)?);
    // since is null while UNKNOWN
    let since = if st.state == LinkState::Unknown {
        None
    } else {
        st.since
    };
    e.insert("since".into(), opt_time(since)?);
    e.insert("changes".into(), Value::from(st.changes));
    Ok(e)
}

/// The whole `transport` object of status.json: `{"schema_version": 1, "time": <status time>, "peers": {<name>:
/// <entry>}}`; `peers` is `{}` when no peer is set.
pub fn transport_block(
    time: f64,
    cfg: &TransportConfig,
    peers: &[(TransportPeer, PeerState)],
) -> Result<Value, MmError> {
    let mut by_name = Map::new();
    for (p, st) in peers {
        by_name.insert(
            p.name.clone(),
            Value::Object(transport_peer_entry(p, st, cfg)?),
        );
    }
    let mut out = Map::new();
    out.insert(
        "schema_version".into(),
        Value::from(TRANSPORT_SCHEMA_VERSION),
    );
    out.insert("time".into(), mm_base::pyjson::float_value(time)?);
    out.insert("peers".into(), Value::Object(by_name));
    Ok(Value::Object(out))
}

/// A text field of an entry, or `-`.
fn word<'a>(e: &'a Value, key: &str) -> &'a str {
    e.get(key).and_then(Value::as_str).unwrap_or("-")
}

/// The plain `mm resources` lines of a transport object, one per peer in the object's order:
/// `transport <peer>: bulk <bulk>, <STATE> since <time>, <n> changes, probe <ms> ms`. While a peer has no `since`
/// (UNKNOWN) the state part is the word alone; before the first probe the probe part is `no probe yet`.
/// `time_text` writes a time (the caller's local time format).
pub fn transport_lines(block: &Value, time_text: &dyn Fn(f64) -> String) -> Vec<String> {
    let Some(peers) = block.get("peers").and_then(Value::as_object) else {
        return Vec::new();
    };
    peers
        .iter()
        .map(|(name, e)| {
            let state = match e.get("since").and_then(Value::as_f64) {
                Some(t) => format!("{} since {}", word(e, "state"), time_text(t)),
                None => word(e, "state").to_string(),
            };
            let changes = e.get("changes").and_then(Value::as_u64).unwrap_or(0);
            let probe = match e.get("probe_ms").and_then(Value::as_u64) {
                Some(ms) => format!("probe {ms} ms"),
                None => "no probe yet".to_string(),
            };
            format!(
                "transport {name}: bulk {}, {state}, {changes} changes, {probe}",
                word(e, "bulk")
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cfg() -> TransportConfig {
        TransportConfig {
            peers: vec![TransportPeer {
                name: "build-host-1".into(),
                addr: SocketAddr::from(([192, 0, 2, 10], 22)),
                fast: "thunderbolt_40g".into(),
            }],
            ..TransportConfig::default()
        }
    }

    #[test]
    fn up_after_two_good_probes_and_down_at_once() {
        let c = cfg();
        let s0 = PeerState::default();
        let s1 = transport_step(&s0, true, 2, 10.0, &c);
        assert_eq!((s1.state, s1.since), (LinkState::Unknown, None));
        let s2 = transport_step(&s1, true, 3, 20.0, &c);
        assert_eq!(
            (s2.state, s2.since, s2.changes),
            (LinkState::Up, Some(20.0), 0)
        );
        let s3 = transport_step(&s2, false, 400, 30.0, &c);
        assert_eq!(
            (s3.state, s3.since, s3.changes),
            (LinkState::Down, Some(30.0), 1)
        );
        let s4 = transport_step(&s3, true, 2, 40.0, &c);
        let s5 = transport_step(&s4, false, 2, 50.0, &c);
        let s6 = transport_step(&s5, true, 2, 60.0, &c);
        assert_eq!((s6.state, s6.since), (LinkState::Down, Some(30.0)));
        let s7 = transport_step(&s6, true, 2, 70.0, &c);
        assert_eq!((s7.state, s7.changes), (LinkState::Up, 2));
    }

    #[test]
    fn sync_restarts_a_moved_peer_and_drops_a_removed_one() {
        let c = cfg();
        let up = PeerState {
            state: LinkState::Up,
            since: Some(1.0),
            ..PeerState::default()
        };
        let kept = transport_sync(&[(c.peers[0].clone(), up.clone())], &c);
        assert_eq!(kept[0].1, up);
        let mut moved = c.clone();
        moved.peers[0].addr = SocketAddr::from(([192, 0, 2, 11], 22));
        let fresh = transport_sync(&[(c.peers[0].clone(), up)], &moved);
        assert_eq!(fresh[0].1, PeerState::default());
        let none = transport_sync(&fresh, &TransportConfig::default());
        assert!(none.is_empty());
    }

    #[test]
    fn block_and_lines() {
        let c = cfg();
        let mut peers = transport_sync(&[], &c);
        let b = transport_block(5.0, &c, &peers).unwrap();
        assert_eq!(
            b["peers"]["build-host-1"],
            json!({"peer": "build-host-1", "state": "UNKNOWN", "bulk": "tailscale", "control": "tailscale",
                   "tb_connected": false, "probe_ms": null, "last_probe": null, "since": null, "changes": 0})
        );
        transport_apply(&mut peers, &[(true, 2)], 10.0, &c);
        transport_apply(&mut peers, &[(true, 2)], 20.0, &c);
        let b = transport_block(20.0, &c, &peers).unwrap();
        assert_eq!(b["peers"]["build-host-1"]["bulk"], json!("thunderbolt_40g"));
        assert_eq!(b["peers"]["build-host-1"]["tb_connected"], json!(true));
        let lines = transport_lines(&b, &|t| format!("t{t}"));
        assert_eq!(
            lines,
            vec![
                "transport build-host-1: bulk thunderbolt_40g, UP since t20, 0 changes, probe 2 ms"
            ]
        );
    }
}
