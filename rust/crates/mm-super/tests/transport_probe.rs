// SPDX-License-Identifier: Apache-2.0
//! U3 real transport probe on loopback only (contract 3.2, tests 3.6.2): a listening port is ok, a port whose
//! listener was dropped is not ok and is refused fast, the elapsed `ms` stays below `timeout_ms` + a slack, results
//! keep the order of the addresses, and the probe sends no bytes and closes the stream at once.
//!
//! Real sockets on 127.0.0.1 (and ::1 when it can bind; that case skips cleanly otherwise). No other address, no
//! network, no wait for a real connect timeout. The probe lives in mm-read or mm-plat; this file sits in mm-super,
//! which depends on both. Every program name the tests call is in `mod api` below, in one block.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::io::Read;
use std::net::{SocketAddr, TcpListener};
use std::time::{Duration, Instant};

/// Single-site adapter for the open U3 probe signature.
mod api {
    use std::net::SocketAddr;
    use std::time::Duration;

    /// One probe round: one TCP connect per address, in parallel, each with `timeout`; per address in order
    /// `(ok, elapsed ms rounded down)`.
    pub fn probe(addrs: &[SocketAddr], timeout: Duration) -> Vec<(bool, u64)> {
        mm_read::transport_probe(addrs, timeout)
    }
}

const TIMEOUT_MS: u64 = 400;
/// Room for a loaded build host; a refused or accepted loopback connect takes well under a millisecond.
const SLACK_MS: u64 = 1500;

fn timeout() -> Duration {
    Duration::from_millis(TIMEOUT_MS)
}

fn listener_v4() -> (TcpListener, SocketAddr) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let a = l.local_addr().unwrap();
    (l, a)
}

/// A loopback port that had a listener a moment ago and has none now (connects are refused).
fn closed_port_v4() -> SocketAddr {
    let (l, a) = listener_v4();
    drop(l);
    a
}

/// `api::probe` and the wall time it took.
fn timed_probe(addrs: &[SocketAddr]) -> (Vec<(bool, u64)>, Duration) {
    let t0 = Instant::now();
    let r = api::probe(addrs, timeout());
    (r, t0.elapsed())
}

fn assert_quick(what: &str, r: &[(bool, u64)], wall: Duration) {
    for (ok, ms) in r {
        assert!(
            *ms < TIMEOUT_MS + SLACK_MS,
            "{what}: ms {ms} (ok {ok}) must stay below timeout_ms + slack"
        );
    }
    assert!(
        wall < Duration::from_millis(TIMEOUT_MS + SLACK_MS),
        "{what}: the round took {wall:?}"
    );
}

/// Accepts the one pending connection on `l` (waits at most 5 s; the probe has already returned).
fn accept_pending(l: &TcpListener) -> std::net::TcpStream {
    l.set_nonblocking(true).unwrap();
    let t0 = Instant::now();
    loop {
        match l.accept() {
            Ok((s, _)) => {
                s.set_nonblocking(false).unwrap();
                return s;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    t0.elapsed() < Duration::from_secs(5),
                    "the probe made no connection to the listener"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => panic!("accept failed: {e}"),
        }
    }
}

// ------------------------------------------------------------------------------------------------ ok / not ok

#[test]
fn p2_a_listening_loopback_port_is_ok() {
    let (_l, a) = listener_v4();
    let (r, wall) = timed_probe(&[a]);
    assert_eq!(r.len(), 1, "one result per address: {r:?}");
    assert!(r[0].0, "a listening port must be ok: {r:?}");
    assert_quick("listening", &r, wall);
}

#[test]
fn p2_a_dropped_listener_port_is_not_ok_and_refused_fast() {
    let a = closed_port_v4();
    let (r, wall) = timed_probe(&[a]);
    assert_eq!(r.len(), 1, "{r:?}");
    assert!(!r[0].0, "a port with no listener must not be ok: {r:?}");
    assert_quick("refused", &r, wall);
}

#[test]
fn p2_results_keep_the_order_of_the_addresses() {
    // listeners first, so a freed port is not handed to a later listener of this test
    let (_l1, a1) = listener_v4();
    let (_l2, a2) = listener_v4();
    let c1 = closed_port_v4();
    let c2 = closed_port_v4();
    let addrs = [c1, a1, c2, a2, a1];
    let (r, wall) = timed_probe(&addrs);
    let oks: Vec<bool> = r.iter().map(|x| x.0).collect();
    assert_eq!(oks, [false, true, false, true, true], "{r:?}");
    assert_quick("mixed round", &r, wall);
}

#[test]
fn p2_an_empty_list_gives_no_results() {
    let (r, wall) = timed_probe(&[]);
    assert_eq!(r, Vec::<(bool, u64)>::new());
    assert!(wall < Duration::from_millis(TIMEOUT_MS + SLACK_MS));
}

#[test]
fn p2_eight_peers_in_one_round_stay_quick() {
    // the most peers the settings allow: half listening, half closed
    let want = [true, false, true, false, true, false, true, false];
    let keep: Vec<(TcpListener, SocketAddr)> = (0..4).map(|_| listener_v4()).collect();
    let closed: Vec<SocketAddr> = (0..4).map(|_| closed_port_v4()).collect();
    let addrs: Vec<SocketAddr> = (0..4).flat_map(|i| [keep[i].1, closed[i]]).collect();
    let (r, wall) = timed_probe(&addrs);
    let oks: Vec<bool> = r.iter().map(|x| x.0).collect();
    assert_eq!(oks, want, "{r:?}");
    assert_quick("eight peers", &r, wall);
}

// ------------------------------------------------------------------------------------------------ no bytes, closed

#[test]
fn p2_the_probe_sends_no_bytes_and_closes_the_stream() {
    let (l, a) = listener_v4();
    let r = api::probe(&[a], timeout());
    assert!(r[0].0, "{r:?}");
    // the probe has returned: its stream must already be closed, with nothing written
    let mut s = accept_pending(&l);
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut buf = [0u8; 64];
    match s.read(&mut buf) {
        Ok(0) => {}
        Ok(n) => panic!("the probe sent {n} bytes: {:?}", &buf[..n]),
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
        Err(e) => panic!("the probe left the stream open (read: {e})"),
    }
}

// ------------------------------------------------------------------------------------------------ IPv6

#[test]
fn p2_ipv6_loopback_when_it_can_bind() {
    let l = match TcpListener::bind("[::1]:0") {
        Ok(l) => l,
        Err(e) => {
            eprintln!("skip: ::1 cannot bind here ({e})");
            return;
        }
    };
    let a = l.local_addr().unwrap();
    assert!(a.is_ipv6());
    let (r, wall) = timed_probe(&[a]);
    assert!(r[0].0, "a listening ::1 port must be ok: {r:?}");
    assert_quick("ipv6 listening", &r, wall);
    drop(l);
    let (r, wall) = timed_probe(&[a]);
    assert!(!r[0].0, "a dropped ::1 listener must not be ok: {r:?}");
    assert_quick("ipv6 refused", &r, wall);
}

// ------------------------------------------------------------------------------------------------ review S2

/// Eight loopback addresses (ports 1-8); the injected single probe never connects.
fn eight_addrs() -> Vec<SocketAddr> {
    (1..=8u16)
        .map(|p| SocketAddr::from(([127, 0, 0, 1], p)))
        .collect()
}

#[test]
fn s2_a_round_runs_its_probes_in_parallel() {
    // each probe takes 300 ms: in parallel the round takes about 300 ms, one after another it would take 2.4 s
    let addrs = eight_addrs();
    let start = Instant::now();
    let r = mm_read::transport_probe_with(&addrs, timeout(), |_a, _t| {
        std::thread::sleep(Duration::from_millis(300));
        (true, 300)
    });
    let wall = start.elapsed();
    assert_eq!(r, vec![(true, 300); 8]);
    assert!(
        wall < Duration::from_millis(1500),
        "the probes ran one after another: {wall:?}"
    );
}

#[test]
fn s2_a_panicking_probe_counts_as_failed_and_the_others_keep_their_results() {
    let addrs = eight_addrs();
    let r = mm_read::transport_probe_with(&addrs, timeout(), |a, _t| {
        if a.port() == 3 {
            panic!("probe thread panics on purpose");
        }
        (true, u64::from(a.port()))
    });
    let want: Vec<(bool, u64)> = (1..=8u64)
        .map(|p| if p == 3 { (false, 0) } else { (true, p) })
        .collect();
    assert_eq!(r, want);
}

#[test]
fn s2_the_injected_probe_gets_each_address_and_the_timeout() {
    let addrs = eight_addrs();
    let seen = std::sync::Mutex::new(Vec::new());
    let r = mm_read::transport_probe_with(&addrs, timeout(), |a, t| {
        seen.lock().unwrap().push((a, t));
        (false, 1)
    });
    assert_eq!(r, vec![(false, 1); 8]);
    let mut seen = seen.into_inner().unwrap();
    seen.sort_by_key(|(a, _)| a.port());
    assert_eq!(
        seen,
        addrs.iter().map(|a| (*a, timeout())).collect::<Vec<_>>()
    );
}
