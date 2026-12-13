// SPDX-License-Identifier: Apache-2.0
//! U3 per-peer state, pure function (contract 3.3, tests 3.6.1): UNKNOWN -> UP after `up_after` good probes in a
//! row, UNKNOWN or UP -> DOWN after `down_after` failed probes in a row, `since` moves only on a change, `changes`
//! counts UP<->DOWN only and saturates.
//!
//! Every program name the tests call is in `mod api` below, in one block (the U3 API is guessed there).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::float_cmp
)]

const NOW: f64 = 1_800_000_000.0;

/// Single-site adapter for the open U3 signatures in `mm-decide`.
mod api {
    use mm_decide::{LinkState as TransportState, PeerState, TransportConfig, transport_step};

    /// The guessed state type, kept opaque for the tests.
    pub type Peer = PeerState;

    /// The fields the tests read, in test words.
    #[derive(Debug, Clone, PartialEq)]
    pub struct View {
        /// "UNKNOWN", "UP" or "DOWN"
        pub state: &'static str,
        pub ok_run: u32,
        pub fail_run: u32,
        /// time of the last state change; None while UNKNOWN
        pub since: Option<f64>,
        /// UP<->DOWN changes
        pub changes: u32,
    }

    /// A peer before any probe (UNKNOWN, counters 0, since None, changes 0).
    pub fn start() -> Peer {
        PeerState::default()
    }

    /// `transport_step(prev, ok, ms, now, cfg) -> PeerState` with `transport.up_after` / `transport.down_after`.
    pub fn step(prev: &Peer, ok: bool, ms: u64, now: f64, up_after: u32, down_after: u32) -> Peer {
        let cfg = TransportConfig {
            up_after,
            down_after,
            ..TransportConfig::default()
        };
        transport_step(prev, ok, ms, now, &cfg)
    }

    pub fn view(p: &Peer) -> View {
        View {
            state: match p.state {
                TransportState::Unknown => "UNKNOWN",
                TransportState::Up => "UP",
                TransportState::Down => "DOWN",
            },
            ok_run: p.ok_run,
            fail_run: p.fail_run,
            since: p.since,
            changes: p.changes,
        }
    }

    /// `p` with its `changes` counter set (for the saturation case).
    pub fn with_changes(p: &Peer, changes: u32) -> Peer {
        let mut out = p.clone();
        out.changes = changes;
        out
    }
}

use api::View;

// ------------------------------------------------------------------------------------------------ helpers

/// Steps 10 s apart from NOW: the peer after each probe of `probes`.
fn run(probes: &[bool], up_after: u32, down_after: u32) -> Vec<View> {
    let mut p = api::start();
    let mut out = Vec::new();
    for (i, ok) in probes.iter().enumerate() {
        p = api::step(
            &p,
            *ok,
            if *ok { 2 } else { 400 },
            at(i),
            up_after,
            down_after,
        );
        out.push(api::view(&p));
    }
    out
}

fn at(i: usize) -> f64 {
    NOW + 10.0 * i as f64
}

fn states(vs: &[View]) -> Vec<&'static str> {
    vs.iter().map(|v| v.state).collect()
}

// ------------------------------------------------------------------------------------------------ start

#[test]
fn t1_start_is_unknown_with_zero_counters() {
    let v = api::view(&api::start());
    assert_eq!(
        v,
        View {
            state: "UNKNOWN",
            ok_run: 0,
            fail_run: 0,
            since: None,
            changes: 0
        }
    );
}

// ------------------------------------------------------------------------------------------------ UNKNOWN -> UP / DOWN

#[test]
fn t1_unknown_to_up_needs_up_after_good_probes() {
    let vs = run(&[true, true, true], 2, 1);
    // one good probe stays UNKNOWN
    assert_eq!(vs[0].state, "UNKNOWN", "{vs:?}");
    assert_eq!(vs[0].ok_run, 1);
    assert_eq!(vs[0].since, None, "since stays null while UNKNOWN");
    assert_eq!(vs[0].changes, 0);
    // the second makes it UP: since = that probe's time; UNKNOWN -> UP does not count
    assert_eq!(vs[1].state, "UP", "{vs:?}");
    assert_eq!(vs[1].since, Some(at(1)));
    assert_eq!(vs[1].changes, 0, "UNKNOWN -> UP is not a change");
    // more good probes: no change, since stays
    assert_eq!(vs[2].state, "UP");
    assert_eq!(vs[2].since, Some(at(1)), "since moves only on a change");
    assert_eq!(vs[2].changes, 0);
    assert_eq!(vs[2].fail_run, 0);
}

#[test]
fn t1_unknown_to_up_with_up_after_3_and_1() {
    assert_eq!(
        states(&run(&[true, true, true], 3, 1)),
        ["UNKNOWN", "UNKNOWN", "UP"]
    );
    assert_eq!(states(&run(&[true], 1, 1)), ["UP"]);
}

#[test]
fn t1_unknown_to_down_with_down_after_1() {
    let vs = run(&[false], 2, 1);
    assert_eq!(vs[0].state, "DOWN", "{vs:?}");
    assert_eq!(vs[0].since, Some(at(0)), "UNKNOWN -> DOWN sets since");
    assert_eq!(vs[0].changes, 0, "UNKNOWN -> DOWN is not a change");
    assert_eq!(vs[0].fail_run, 1);
    assert_eq!(vs[0].ok_run, 0);
}

#[test]
fn t1_unknown_holds_until_down_after_failures_in_a_row() {
    let vs = run(&[false, false, true, false, false, false], 2, 3);
    assert_eq!(
        states(&vs),
        [
            "UNKNOWN", "UNKNOWN", "UNKNOWN", "UNKNOWN", "UNKNOWN", "DOWN"
        ],
        "a good probe resets the failure run: {vs:?}"
    );
    assert_eq!(vs[4].since, None);
    assert_eq!(vs[5].since, Some(at(5)));
}

// ------------------------------------------------------------------------------------------------ UP <-> DOWN

#[test]
fn t1_up_to_down_on_the_first_failure_with_down_after_1() {
    let vs = run(&[true, true, false], 2, 1);
    assert_eq!(states(&vs), ["UNKNOWN", "UP", "DOWN"]);
    assert_eq!(vs[2].since, Some(at(2)), "the change sets since");
    assert_eq!(vs[2].changes, 1, "UP -> DOWN counts");
    assert_eq!(vs[2].ok_run, 0, "a failure resets the good run");
    assert_eq!(vs[2].fail_run, 1);
}

#[test]
fn t1_down_to_up_only_after_two_good_in_a_row() {
    // UP, DOWN, then good, bad, good stays DOWN; the next good makes it UP
    let probes = [true, true, false, true, false, true, true];
    let vs = run(&probes, 2, 1);
    assert_eq!(
        states(&vs),
        ["UNKNOWN", "UP", "DOWN", "DOWN", "DOWN", "DOWN", "UP"],
        "{vs:?}"
    );
    // since stays at the DOWN time while it stays DOWN
    for v in &vs[2..6] {
        assert_eq!(v.since, Some(at(2)), "{vs:?}");
    }
    assert_eq!(vs[3].ok_run, 1);
    assert_eq!(vs[4].ok_run, 0, "a failure resets the good run");
    assert_eq!(vs[5].ok_run, 1);
    assert_eq!(vs[6].since, Some(at(6)));
    assert_eq!(vs[6].changes, 2, "UP -> DOWN -> UP: two changes");
}

#[test]
fn t1_down_after_3_holds_up_through_two_failures() {
    let probes = [true, true, false, false, true, false, false, false];
    let vs = run(&probes, 2, 3);
    assert_eq!(
        states(&vs),
        ["UNKNOWN", "UP", "UP", "UP", "UP", "UP", "UP", "DOWN"],
        "{vs:?}"
    );
    assert_eq!(vs[3].fail_run, 2);
    assert_eq!(vs[4].fail_run, 0, "a good probe resets the failure run");
    for v in &vs[1..7] {
        assert_eq!(v.since, Some(at(1)), "no change, since stays: {vs:?}");
        assert_eq!(v.changes, 0);
    }
    assert_eq!(vs[7].since, Some(at(7)));
    assert_eq!(vs[7].changes, 1);
}

#[test]
fn t1_changes_count_up_down_only() {
    // UNKNOWN -> DOWN (not counted), DOWN -> UP (1), UP -> DOWN (2), DOWN -> UP (3)
    let probes = [false, true, true, false, true, true, true];
    let vs = run(&probes, 2, 1);
    assert_eq!(
        states(&vs),
        ["DOWN", "DOWN", "UP", "DOWN", "DOWN", "UP", "UP"]
    );
    let changes: Vec<u32> = vs.iter().map(|v| v.changes).collect();
    assert_eq!(changes, [0, 0, 1, 2, 2, 3, 3]);
    let since: Vec<Option<f64>> = vs.iter().map(|v| v.since).collect();
    assert_eq!(
        since,
        [
            Some(at(0)),
            Some(at(0)),
            Some(at(2)),
            Some(at(3)),
            Some(at(3)),
            Some(at(5)),
            Some(at(5))
        ]
    );
}

#[test]
fn t1_the_probe_time_is_the_since_value_not_a_clock() {
    // a time far from the wall clock: since must be exactly the `now` passed in
    let p = api::start();
    let t = 1_000.5;
    let p = api::step(&p, false, 7, t, 2, 1);
    assert_eq!(api::view(&p).since, Some(t));
}

#[test]
fn t1_the_elapsed_ms_does_not_change_the_state() {
    // a slow good probe is still good: the timeout is the probe's business, not the step's
    let a = run(&[true, true], 2, 1);
    let mut p = api::start();
    p = api::step(&p, true, 499, at(0), 2, 1);
    p = api::step(&p, true, 0, at(1), 2, 1);
    assert_eq!(api::view(&p), a[1]);
}

#[test]
fn t1_changes_saturate_at_u32_max() {
    let mut p = api::start();
    p = api::step(&p, true, 1, at(0), 1, 1);
    assert_eq!(api::view(&p).state, "UP");
    p = api::with_changes(&p, u32::MAX - 1);
    p = api::step(&p, false, 1, at(1), 1, 1);
    assert_eq!(api::view(&p).changes, u32::MAX);
    assert_eq!(api::view(&p).state, "DOWN");
    // one more change: no overflow, no panic
    p = api::step(&p, true, 1, at(2), 1, 1);
    let v = api::view(&p);
    assert_eq!(v.state, "UP");
    assert_eq!(v.changes, u32::MAX, "changes saturates");
    assert_eq!(v.since, Some(at(2)), "the change still sets since");
}

#[test]
fn t1_long_runs_do_not_overflow_the_counters() {
    let mut p = api::start();
    for i in 0..1000 {
        p = api::step(&p, true, 1, at(i), 2, 1);
    }
    let v = api::view(&p);
    assert_eq!(v.state, "UP");
    assert!(v.ok_run >= 2, "{v:?}");
    assert_eq!(v.changes, 0);
}

// ------------------------------------------------------------------------------------------------ reference model

/// The rule of contract 3.3 written out plainly: (state, since, changes) after each probe.
fn model(probes: &[bool], up_after: u32, down_after: u32) -> Vec<(&'static str, Option<f64>, u32)> {
    let mut state = "UNKNOWN";
    let (mut ok_run, mut fail_run) = (0u32, 0u32);
    let mut since = None;
    let mut changes = 0u32;
    let mut out = Vec::new();
    for (i, ok) in probes.iter().enumerate() {
        if *ok {
            ok_run += 1;
            fail_run = 0;
        } else {
            fail_run += 1;
            ok_run = 0;
        }
        let next = if state != "UP" && ok_run >= up_after {
            "UP"
        } else if state != "DOWN" && fail_run >= down_after {
            "DOWN"
        } else {
            state
        };
        if next != state {
            if state != "UNKNOWN" {
                changes = changes.saturating_add(1);
            }
            since = Some(at(i));
            state = next;
        }
        out.push((state, since, changes));
    }
    out
}

#[test]
fn t1_every_sequence_up_to_8_probes_matches_the_rule() {
    for up_after in 1..=3u32 {
        for down_after in 1..=3u32 {
            for len in 1..=8usize {
                for bits in 0..(1u32 << len) {
                    let probes: Vec<bool> = (0..len).map(|i| bits & (1 << i) != 0).collect();
                    let got: Vec<(&'static str, Option<f64>, u32)> =
                        run(&probes, up_after, down_after)
                            .iter()
                            .map(|v| (v.state, v.since, v.changes))
                            .collect();
                    assert_eq!(
                        got,
                        model(&probes, up_after, down_after),
                        "probes {probes:?}, up_after {up_after}, down_after {down_after}"
                    );
                }
            }
        }
    }
}
