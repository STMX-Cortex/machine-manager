// SPDX-License-Identifier: Apache-2.0
//! U3 transport block through the supervisor with a fake probe (contract 3.2-3.4, tests 3.6.3, 3.6.4, 3.6.7):
//! the status `transport` block over ticks (UNKNOWN, UP, a failure flips `bulk` to the fallback and `tb_connected`
//! to false at once, back after `up_after`), `probe_s` limits rounds, a round runs in every mode, a changed address
//! or port restarts that peer, removed peers drop, a restart forgets the state; disabled = status.json
//! byte-identical and no probe call; enabled only reports.
//!
//! The fake probe replaces the real one through the supervisor seam (guessed name in `mod api`). Peer addresses
//! are loopback only, so even a real probe would be refused at once; nothing leaves the machine.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::float_cmp
)]

mod common;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use mm_base::MmError;
use mm_super::{Options, Supervisor};
use serde_json::{Value, json};

const NOW: f64 = 1_800_000_000.0;

/// Single-site adapter for the open U3 supervisor seam.
mod api {
    use std::net::SocketAddr;
    use std::time::Duration;

    use mm_super::Supervisor;

    /// Installs `f` as `Supervisor::seams.transport_probe` (type `TransportProbeFn` =
    /// `Box<dyn FnMut(&[SocketAddr], Duration) -> Vec<(bool, u64)> + Send>`); None = the real probe.
    pub fn set_probe(
        sup: &mut Supervisor,
        f: impl FnMut(&[SocketAddr], Duration) -> Vec<(bool, u64)> + Send + 'static,
    ) {
        sup.seams.transport_probe = Some(Box::new(f));
    }
}

const OK_MS: u64 = 2;
const FAIL_MS: u64 = 120;

/// The rounds a fake probe saw: the addresses and the timeout of each.
type Rounds = Vec<(Vec<SocketAddr>, Duration)>;

/// A probe that records each round and answers from a set of "unplugged" addresses.
#[derive(Clone, Default)]
struct Fake {
    rounds: Arc<Mutex<Rounds>>,
    down: Arc<Mutex<Vec<SocketAddr>>>,
}

impl Fake {
    fn install(&self, s: &mut Supervisor) {
        let rounds = Arc::clone(&self.rounds);
        let down = Arc::clone(&self.down);
        api::set_probe(s, move |addrs, timeout| {
            rounds.lock().unwrap().push((addrs.to_vec(), timeout));
            let down = down.lock().unwrap();
            addrs
                .iter()
                .map(|a| {
                    if down.contains(a) {
                        (false, FAIL_MS)
                    } else {
                        (true, OK_MS)
                    }
                })
                .collect()
        });
    }

    /// Unplug (`true`) or plug in (`false`) the link to `addr`.
    fn unplug(&self, addr: &str, unplugged: bool) {
        let a: SocketAddr = addr.parse().unwrap();
        let mut d = self.down.lock().unwrap();
        d.retain(|x| *x != a);
        if unplugged {
            d.push(a);
        }
    }

    fn calls(&self) -> usize {
        self.rounds.lock().unwrap().len()
    }

    fn last(&self) -> (Vec<SocketAddr>, Duration) {
        self.rounds
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or_else(|| panic!("no probe round yet"))
    }
}

fn addr(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

/// A data folder, a fake clock and a fake probe; supervisors are built on demand (a second one = a restart).
struct Rig {
    d: TempData,
    t: Arc<Mutex<f64>>,
    fake: Fake,
}

impl Rig {
    fn new(settings: &[(&str, String)]) -> Rig {
        let d = TempData::new();
        let rig = Rig {
            d,
            t: Arc::new(Mutex::new(NOW)),
            fake: Fake::default(),
        };
        rig.settings(settings);
        rig
    }

    fn settings(&self, settings: &[(&str, String)]) {
        let refs: Vec<(&str, &str)> = settings.iter().map(|(k, v)| (*k, v.as_str())).collect();
        self.d.settings(&refs);
    }

    fn sup(&self, dry_run: bool) -> Supervisor {
        let q = FakeQueue::new(&self.d.file(&["queue"]), 8);
        let f = Fakes::new(Some(q));
        let tc = Arc::clone(&self.t);
        let o = Options {
            dry_run,
            kernel: false,
            sizes: false,
            slow_jobs: false,
            check_readings: false,
            sampler: Some(Box::new(move |now, ticks| {
                let mut d = calm_sample(now);
                d.insert("free_pct".into(), json!(80.0));
                d.insert("load1".into(), json!(2));
                d.insert("load5".into(), json!(2));
                Ok::<_, MmError>((d, ticks))
            })),
            clock: Some(Arc::new(move || *tc.lock().unwrap())),
            ..Options::default()
        };
        let mut s = Supervisor::new(profile(json!({})), o, f.deps()).unwrap();
        self.fake.install(&mut s);
        s
    }

    fn now(&self) -> f64 {
        *self.t.lock().unwrap()
    }

    fn advance(&self, s: f64) {
        *self.t.lock().unwrap() += s;
    }

    fn status_text(&self) -> String {
        self.d.read(&["status.json"])
    }

    fn status(&self) -> Value {
        let text = self.status_text();
        mm_base::pyjson::loads(&text)
            .unwrap_or_else(|e| panic!("status.json not JSON ({e:?}): {text}"))
    }
}

/// The base settings of the capacity and user_yield supervisor tests.
fn base() -> Vec<(&'static str, String)> {
    vec![
        ("slots.cores", "10".into()),
        ("slots.floor", "2".into()),
        ("slots.ceiling", "8".into()),
        ("schedule.ps_s", "10".into()),
    ]
}

fn with(extra: &[(&'static str, &str)]) -> Vec<(&'static str, String)> {
    let mut v = base();
    v.extend(extra.iter().map(|(k, x)| (*k, (*x).to_string())));
    v
}

/// One inline peer table (TOML text).
fn peer_toml(name: &str, address: &str, port: u16, fast: Option<&str>) -> String {
    match fast {
        Some(f) => format!(
            "{{ name = \"{name}\", address = \"{address}\", port = {port}, fast = \"{f}\" }}"
        ),
        None => format!("{{ name = \"{name}\", address = \"{address}\", port = {port} }}"),
    }
}

fn peers_toml(peers: &[String]) -> String {
    format!("[{}]", peers.join(", "))
}

/// Transport on: control "tailscale", fallback "lan_1g", timeout 120 ms, up_after 2, down_after 1, `peers`.
fn transport_on(peers: &[String], extra: &[(&'static str, &str)]) -> Vec<(&'static str, String)> {
    let mut v = with(&[
        ("transport.enabled", "true"),
        ("transport.probe_s", "10"),
        ("transport.timeout_ms", "120"),
        ("transport.up_after", "2"),
        ("transport.down_after", "1"),
        ("transport.control", "\"tailscale\""),
        ("transport.fallback", "\"lan_1g\""),
    ]);
    v.push(("transport.peers", peers_toml(peers)));
    for (k, x) in extra {
        v.retain(|(key, _)| key != k);
        v.push((*k, (*x).to_string()));
    }
    v
}

fn one_peer() -> Vec<String> {
    vec![peer_toml(
        "build-host-1",
        "127.0.0.1",
        2201,
        Some("thunderbolt_40g"),
    )]
}

fn schema(name: &str) -> Value {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../schemas");
    mm_alerts::schema::load_from(&dir, name).unwrap()
}

/// status.json against the status schema, and its `transport` block against the strict transport schema.
fn status_problems(st: &Value) -> Vec<String> {
    let mut p = mm_alerts::schema::validate(st, &schema("status")).unwrap();
    p.extend(mm_alerts::schema::validate_strict(&st["transport"], &schema("transport")).unwrap());
    p
}

fn sorted_keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v
        .as_object()
        .unwrap_or_else(|| panic!("not an object: {v}"))
        .keys()
        .cloned()
        .collect();
    k.sort();
    k
}

const PEER_KEYS: [&str; 9] = [
    "bulk",
    "changes",
    "control",
    "last_probe",
    "peer",
    "probe_ms",
    "since",
    "state",
    "tb_connected",
];

/// The `transport` block after checking its own keys, its time, the schemas and that no address leaks.
fn block(st: &Value) -> Value {
    let tr = st
        .get("transport")
        .unwrap_or_else(|| panic!("status.json has no transport key: {st}"))
        .clone();
    assert_eq!(
        sorted_keys(&tr),
        ["peers", "schema_version", "time"],
        "{tr}"
    );
    assert_eq!(tr["schema_version"], json!(1));
    assert_eq!(
        tr["time"].as_f64(),
        st["time"].as_f64(),
        "transport.time = the status time"
    );
    assert_eq!(status_problems(st), Vec::<String>::new(), "schemas: {st}");
    let text = tr.to_string();
    assert!(
        !text.contains("127.0.0."),
        "no address in the output: {text}"
    );
    assert!(
        !text.contains("address") && !text.contains("\"port\""),
        "{text}"
    );
    tr
}

/// The output for one peer, with its key set checked.
fn peer_out(st: &Value, name: &str) -> Value {
    let tr = block(st);
    let p = tr["peers"]
        .get(name)
        .unwrap_or_else(|| panic!("no peer {name}: {tr}"))
        .clone();
    assert_eq!(sorted_keys(&p), PEER_KEYS, "{p}");
    assert_eq!(p["peer"], json!(name));
    p
}

/// What one peer's output must say.
#[derive(Debug)]
struct Want<'a> {
    state: &'a str,
    bulk: &'a str,
    control: &'a str,
    probe_ms: Option<u64>,
    last_probe: Option<f64>,
    since: Option<f64>,
    changes: u64,
}

fn opt_f64(v: &Value) -> Option<f64> {
    if v.is_null() {
        None
    } else {
        Some(v.as_f64().unwrap_or_else(|| panic!("not a number: {v}")))
    }
}

fn check(st: &Value, name: &str, w: &Want) {
    let p = peer_out(st, name);
    let at = format!("peer {name} at {}: {p}", st["time"]);
    assert_eq!(p["state"], json!(w.state), "state, {at}");
    assert_eq!(p["bulk"], json!(w.bulk), "bulk, {at}");
    assert_eq!(p["control"], json!(w.control), "control, {at}");
    assert_eq!(
        p["tb_connected"],
        json!(w.state == "UP"),
        "tb_connected is true only when UP, {at}"
    );
    assert_eq!(p["probe_ms"].as_u64(), w.probe_ms, "probe_ms, {at}");
    if w.probe_ms.is_none() {
        assert!(p["probe_ms"].is_null(), "probe_ms null, {at}");
    }
    assert_eq!(opt_f64(&p["last_probe"]), w.last_probe, "last_probe, {at}");
    assert_eq!(opt_f64(&p["since"]), w.since, "since, {at}");
    assert_eq!(p["changes"].as_u64(), Some(w.changes), "changes, {at}");
}

// ------------------------------------------------------------------------------------------------ 3.6.3 over ticks

/// What a peer with control "tailscale" and a probe result must say.
fn w(
    state: &'static str,
    bulk: &'static str,
    probe_ms: u64,
    last_probe: f64,
    since: Option<f64>,
    changes: u64,
) -> Want<'static> {
    Want {
        state,
        bulk,
        control: "tailscale",
        probe_ms: Some(probe_ms),
        last_probe: Some(last_probe),
        since,
        changes,
    }
}

#[test]
fn t3_block_over_ticks_unknown_up_unplug_replug() {
    let rig = Rig::new(&transport_on(&one_peer(), &[]));
    let mut s = rig.sup(false);
    let a = "127.0.0.1:2201";

    // tick 0: one good probe (up_after 2) -> UNKNOWN, the fallback, since null
    s.tick().unwrap();
    assert_eq!(rig.fake.calls(), 1, "the first tick runs one round");
    let (addrs, timeout) = rig.fake.last();
    assert_eq!(
        addrs,
        [addr(a)],
        "the probe gets the peer's address and port"
    );
    assert_eq!(timeout, Duration::from_millis(120), "transport.timeout_ms");
    check(
        &rig.status(),
        "build-host-1",
        &w("UNKNOWN", "lan_1g", OK_MS, NOW, None, 0),
    );

    // tick 1: the second good probe -> UP, bulk = the peer's fast label; UNKNOWN -> UP does not count
    rig.advance(30.0);
    s.tick().unwrap();
    let t1 = NOW + 30.0;
    check(
        &rig.status(),
        "build-host-1",
        &w("UP", "thunderbolt_40g", OK_MS, t1, Some(t1), 0),
    );

    // tick 2: unplugged -> DOWN at once (down_after 1), bulk back to the fallback, tb_connected false
    rig.fake.unplug(a, true);
    rig.advance(30.0);
    s.tick().unwrap();
    let t2 = NOW + 60.0;
    check(
        &rig.status(),
        "build-host-1",
        &w("DOWN", "lan_1g", FAIL_MS, t2, Some(t2), 1),
    );

    // tick 3: plugged in again, one good probe: still DOWN (up_after 2), since unchanged
    rig.fake.unplug(a, false);
    rig.advance(30.0);
    s.tick().unwrap();
    let t3 = NOW + 90.0;
    check(
        &rig.status(),
        "build-host-1",
        &w("DOWN", "lan_1g", OK_MS, t3, Some(t2), 1),
    );

    // tick 4: the second good probe -> UP again, the fast label, 2 changes
    rig.advance(30.0);
    s.tick().unwrap();
    let t4 = NOW + 120.0;
    check(
        &rig.status(),
        "build-host-1",
        &w("UP", "thunderbolt_40g", OK_MS, t4, Some(t4), 2),
    );
    assert_eq!(
        rig.fake.calls(),
        5,
        "probe_s 10, ticks 30 s apart: one round per tick"
    );
    assert_eq!(rig.now(), t4);
}

#[test]
fn t3_default_words_and_two_peers_in_settings_order() {
    // control and fallback at their defaults ("tailscale"), no fast key ("fast"), up_after 2 and down_after 1
    let peers = [
        peer_toml("build-host-1", "127.0.0.1", 2201, None),
        peer_toml("build-host-2", "127.0.0.1", 2202, None),
    ];
    let mut settings = with(&[("transport.enabled", "true")]);
    settings.push(("transport.peers", peers_toml(&peers)));
    let rig = Rig::new(&settings);
    rig.fake.unplug("127.0.0.1:2202", true);
    let mut s = rig.sup(false);
    s.tick().unwrap();
    let (addrs, timeout) = rig.fake.last();
    assert_eq!(addrs, [addr("127.0.0.1:2201"), addr("127.0.0.1:2202")]);
    assert_eq!(
        timeout,
        Duration::from_millis(400),
        "the default timeout_ms"
    );
    let st = rig.status();
    assert_eq!(
        sorted_keys(&block(&st)["peers"]),
        ["build-host-1", "build-host-2"]
    );
    let unknown = Want {
        state: "UNKNOWN",
        bulk: "tailscale",
        control: "tailscale",
        probe_ms: Some(OK_MS),
        last_probe: Some(NOW),
        since: None,
        changes: 0,
    };
    check(&st, "build-host-1", &unknown);
    check(
        &st,
        "build-host-2",
        &Want {
            state: "DOWN",
            probe_ms: Some(FAIL_MS),
            since: Some(NOW),
            ..unknown
        },
    );
    rig.advance(30.0);
    s.tick().unwrap();
    let st = rig.status();
    check(
        &st,
        "build-host-1",
        &Want {
            state: "UP",
            bulk: "fast",
            control: "tailscale",
            probe_ms: Some(OK_MS),
            last_probe: Some(NOW + 30.0),
            since: Some(NOW + 30.0),
            changes: 0,
        },
    );
    assert_eq!(peer_out(&st, "build-host-2")["state"], json!("DOWN"));
}

#[test]
fn t3_enabled_with_no_peers_writes_an_empty_peers_object() {
    let rig = Rig::new(&transport_on(&[], &[]));
    let mut s = rig.sup(false);
    s.tick().unwrap();
    let st = rig.status();
    assert_eq!(block(&st)["peers"], json!({}), "{st}");
}

// ------------------------------------------------------------------------------------------------ probe_s

#[test]
fn t3_probe_s_limits_rounds() {
    // probe_s 50, ticks 20 s apart: rounds at +0, +60, +120 (no boundary case)
    let rig = Rig::new(&transport_on(&one_peer(), &[("transport.probe_s", "50")]));
    let mut s = rig.sup(false);
    let mut calls = Vec::new();
    let mut last = Vec::new();
    for i in 0..7 {
        if i > 0 {
            rig.advance(20.0);
        }
        s.tick().unwrap();
        calls.push(rig.fake.calls());
        last.push(opt_f64(
            &peer_out(&rig.status(), "build-host-1")["last_probe"],
        ));
    }
    assert_eq!(calls, [1, 1, 1, 2, 2, 2, 3], "one round per probe_s");
    let r0 = Some(NOW);
    let r1 = Some(NOW + 60.0);
    let r2 = Some(NOW + 120.0);
    assert_eq!(
        last,
        [r0, r0, r0, r1, r1, r1, r2],
        "last_probe is the time of the last round, not of the tick"
    );
}

// ------------------------------------------------------------------------------------------------ every mode

#[test]
fn t3_a_round_runs_in_every_mode() {
    for mode in ["observe", "act", "safe", "off", "dry"] {
        let mut extra: Vec<(&'static str, &str)> = Vec::new();
        if mode != "observe" {
            extra.push(("mode.observe", "false"));
        }
        let rig_settings = transport_on(&one_peer(), &extra);
        let rig = Rig::new(&rig_settings);
        if mode == "act" || mode == "safe" || mode == "off" {
            let slots_file = rig.d.root.join("test-slots");
            std::fs::write(&slots_file, "8\n").unwrap();
            let sf = format!("{:?}", slots_file.to_str().unwrap());
            let mut v = rig_settings.clone();
            v.push(("mode.slot_writes", "\"test\"".into()));
            v.push(("mode.slots_file", sf));
            rig.settings(&v);
        }
        if mode == "safe" {
            std::fs::write(
                rig.d.file(&["safe.json"]),
                r#"{"safe": true, "since": "x", "reason": "test"}"#,
            )
            .unwrap();
        }
        if mode == "off" {
            std::fs::write(
                rig.d.file(&["off.json"]),
                r#"{"off": true, "since": "x", "reason": "test"}"#,
            )
            .unwrap();
        }
        let mut s = rig.sup(mode == "dry");
        s.tick().unwrap();
        let st = rig.status();
        assert_eq!(
            st["mode"],
            json!(mode),
            "fixture: the supervisor runs in {mode} mode"
        );
        assert_eq!(
            rig.fake.calls(),
            1,
            "{mode}: the probe is a reading and runs"
        );
        check(
            &st,
            "build-host-1",
            &Want {
                state: "UNKNOWN",
                bulk: "lan_1g",
                control: "tailscale",
                probe_ms: Some(OK_MS),
                last_probe: Some(NOW),
                since: None,
                changes: 0,
            },
        );
    }
}

// ------------------------------------------------------------------------------------------------ settings change

/// Two ticks with both links up: both peers UP since NOW + 30.
fn both_up(rig: &Rig, s: &mut Supervisor) {
    s.tick().unwrap();
    rig.advance(30.0);
    s.tick().unwrap();
    let st = rig.status();
    for name in ["build-host-1", "build-host-2"] {
        assert_eq!(peer_out(&st, name)["state"], json!("UP"), "fixture: {st}");
    }
}

fn two_peers(second_address: &str, second_port: u16) -> Vec<String> {
    vec![
        peer_toml("build-host-1", "127.0.0.1", 2201, Some("thunderbolt_40g")),
        peer_toml(
            "build-host-2",
            second_address,
            second_port,
            Some("thunderbolt_40g"),
        ),
    ]
}

#[test]
fn t3_a_changed_port_restarts_that_peer_at_unknown() {
    let rig = Rig::new(&transport_on(&two_peers("127.0.0.1", 2202), &[]));
    let mut s = rig.sup(false);
    both_up(&rig, &mut s);
    rig.settings(&transport_on(&two_peers("127.0.0.1", 2299), &[]));
    rig.advance(30.0);
    s.tick().unwrap();
    let (addrs, _) = rig.fake.last();
    assert_eq!(
        addrs,
        [addr("127.0.0.1:2201"), addr("127.0.0.1:2299")],
        "the new port is probed"
    );
    let st = rig.status();
    // one good probe on the new port: UNKNOWN again (up_after 2), since null, changes 0
    check(
        &st,
        "build-host-2",
        &Want {
            state: "UNKNOWN",
            bulk: "lan_1g",
            control: "tailscale",
            probe_ms: Some(OK_MS),
            last_probe: Some(NOW + 60.0),
            since: None,
            changes: 0,
        },
    );
    // the unchanged peer keeps its state
    check(
        &st,
        "build-host-1",
        &Want {
            state: "UP",
            bulk: "thunderbolt_40g",
            control: "tailscale",
            probe_ms: Some(OK_MS),
            last_probe: Some(NOW + 60.0),
            since: Some(NOW + 30.0),
            changes: 0,
        },
    );
    rig.advance(30.0);
    s.tick().unwrap();
    assert_eq!(
        peer_out(&rig.status(), "build-host-2")["state"],
        json!("UP")
    );
}

#[test]
fn t3_a_changed_address_restarts_that_peer_at_unknown() {
    let rig = Rig::new(&transport_on(&two_peers("127.0.0.1", 2202), &[]));
    let mut s = rig.sup(false);
    both_up(&rig, &mut s);
    // a DOWN peer whose address changes also restarts (no carried DOWN, no carried changes)
    rig.fake.unplug("127.0.0.1:2202", true);
    rig.advance(30.0);
    s.tick().unwrap();
    let st = rig.status();
    assert_eq!(
        peer_out(&st, "build-host-2")["state"],
        json!("DOWN"),
        "fixture: {st}"
    );
    assert_eq!(peer_out(&st, "build-host-2")["changes"], json!(1));
    rig.settings(&transport_on(&two_peers("127.0.0.2", 2202), &[]));
    rig.advance(30.0);
    s.tick().unwrap();
    let (addrs, _) = rig.fake.last();
    assert_eq!(addrs, [addr("127.0.0.1:2201"), addr("127.0.0.2:2202")]);
    let p = peer_out(&rig.status(), "build-host-2");
    assert_eq!(p["state"], json!("UNKNOWN"), "{p}");
    assert_eq!(p["since"], Value::Null, "{p}");
    assert_eq!(p["changes"], json!(0), "{p}");
    assert_eq!(p["bulk"], json!("lan_1g"), "{p}");
}

#[test]
fn t3_removed_peers_drop_and_new_peers_start_unknown() {
    let rig = Rig::new(&transport_on(&two_peers("127.0.0.1", 2202), &[]));
    let mut s = rig.sup(false);
    both_up(&rig, &mut s);
    let next = vec![
        peer_toml("build-host-1", "127.0.0.1", 2201, Some("thunderbolt_40g")),
        peer_toml("build-host-3", "127.0.0.1", 2203, None),
    ];
    rig.settings(&transport_on(&next, &[]));
    rig.advance(30.0);
    s.tick().unwrap();
    let st = rig.status();
    assert_eq!(
        sorted_keys(&block(&st)["peers"]),
        ["build-host-1", "build-host-3"]
    );
    assert_eq!(peer_out(&st, "build-host-1")["state"], json!("UP"));
    assert_eq!(
        peer_out(&st, "build-host-1")["since"].as_f64(),
        Some(NOW + 30.0)
    );
    let p = peer_out(&st, "build-host-3");
    assert_eq!(p["state"], json!("UNKNOWN"), "{p}");
    assert_eq!(p["since"], Value::Null);
    assert_eq!(p["bulk"], json!("lan_1g"));
}

// ------------------------------------------------------------------------------------------------ restart

#[test]
fn t3_a_restart_starts_unknown_with_zero_changes_and_keeps_no_state_file() {
    let rig = Rig::new(&transport_on(&one_peer(), &[]));
    {
        let mut s = rig.sup(false);
        s.tick().unwrap();
        rig.advance(30.0);
        s.tick().unwrap();
        rig.fake.unplug("127.0.0.1:2201", true);
        rig.advance(30.0);
        s.tick().unwrap();
        rig.fake.unplug("127.0.0.1:2201", false);
        rig.advance(30.0);
        s.tick().unwrap();
        rig.advance(30.0);
        s.tick().unwrap();
        let p = peer_out(&rig.status(), "build-host-1");
        assert_eq!(
            (p["state"].clone(), p["changes"].clone()),
            (json!("UP"), json!(2)),
            "fixture: {p}"
        );
    }
    let mut s = rig.sup(false);
    rig.advance(30.0);
    s.tick().unwrap();
    check(
        &rig.status(),
        "build-host-1",
        &Want {
            state: "UNKNOWN",
            bulk: "lan_1g",
            control: "tailscale",
            probe_ms: Some(OK_MS),
            last_probe: Some(rig.now()),
            since: None,
            changes: 0,
        },
    );
    let mut stack = vec![rig.d.data.clone()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_lowercase();
            assert!(
                !name.contains("transport"),
                "no transport state file: {}",
                p.display()
            );
            if p.is_dir() {
                stack.push(p);
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------ 3.6.4, 3.6.7

/// status.json, the decisions log and the probe calls after `ticks` ticks 30 s apart, in a fresh data folder.
fn run(settings: &[(&str, String)], ticks: usize) -> (String, String, usize) {
    let rig = Rig::new(settings);
    let mut s = rig.sup(false);
    for i in 0..ticks {
        if i > 0 {
            rig.advance(30.0);
        }
        s.tick().unwrap();
    }
    (rig.status_text(), rig.d.decisions(), rig.fake.calls())
}

#[test]
fn t4_disabled_status_json_byte_identical_and_no_probe() {
    // A: no [transport] section at all (the base). B: the section present but disabled, every key set.
    let (a, a_log, a_calls) = run(&base(), 4);
    let mut b_settings = with(&[
        ("transport.enabled", "false"),
        ("transport.probe_s", "5"),
        ("transport.timeout_ms", "50"),
        ("transport.up_after", "1"),
        ("transport.down_after", "1"),
        ("transport.control", "\"tailscale\""),
        ("transport.fallback", "\"lan_1g\""),
    ]);
    b_settings.push(("transport.peers", peers_toml(&two_peers("127.0.0.1", 2202))));
    let (b, b_log, b_calls) = run(&b_settings, 4);
    assert!(!a.is_empty(), "status.json written");
    assert_eq!(
        a, b,
        "transport disabled: status.json must be byte-identical"
    );
    assert_eq!(
        a_log, b_log,
        "transport disabled: the decisions log must be identical"
    );
    assert_eq!(a_calls, 0, "no transport settings: no probe");
    assert_eq!(b_calls, 0, "enabled = false with peers set: no probe");
    assert!(
        !a.contains("transport"),
        "the word transport appears nowhere: {a}"
    );
}

#[test]
fn t4_enabled_only_adds_the_transport_key_and_changes_no_decision() {
    let (a, a_log, _) = run(&base(), 6);
    let (b, b_log, calls) = run(&transport_on(&one_peer(), &[]), 6);
    assert_eq!(calls, 6, "one round per tick");
    let sa: Value = mm_base::pyjson::loads(&a).unwrap();
    let mut sb: Value = mm_base::pyjson::loads(&b).unwrap();
    assert!(
        sb.get("transport").is_some(),
        "enabled: transport present: {b}"
    );
    let _ = sb.as_object_mut().unwrap().shift_remove("transport");
    assert_eq!(
        sa, sb,
        "U3 only reports: status.json without the block is unchanged"
    );
    assert_eq!(a_log, b_log, "U3 only reports: no slot decision changes");
}

#[test]
fn t4_the_transport_key_sits_in_key_order_in_status_json() {
    // status.json is written key-sorted (contract 2.11 N1), the transport block with it
    let rig = Rig::new(&transport_on(&one_peer(), &[]));
    let mut s = rig.sup(false);
    s.tick().unwrap();
    let st = rig.status();
    let keys: Vec<String> = st.as_object().unwrap().keys().cloned().collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted, "status.json keys are sorted");
    let peer_keys: Vec<String> = st["transport"]["peers"]["build-host-1"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(
        peer_keys, PEER_KEYS,
        "the peer entry is written key-sorted too"
    );
}
