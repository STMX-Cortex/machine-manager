// SPDX-License-Identifier: Apache-2.0
//! `[transport]` probe (capacity contract U3, 3.2): one TCP connect per peer, all peers at once, each with a time
//! limit. Platform-neutral `std::net` and `std::thread::scope` only; the addresses are IP literals, so no name
//! lookup runs. The stream is closed at once and no byte is sent. A connect error is only "not ok": its text never
//! leaves this module (it can hold an address).

use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

/// One probe: (ok, elapsed ms rounded down). Any connect error, a timeout and a zero `timeout` are not ok.
pub fn transport_probe_one(addr: SocketAddr, timeout: Duration) -> (bool, u64) {
    let start = Instant::now();
    // the stream (if any) is dropped here: the connection closes at once, no byte is sent
    let ok = TcpStream::connect_timeout(&addr, timeout).is_ok();
    let ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    (ok, ms)
}

/// One probe round: one connect per address, all in parallel (one scoped thread each), so a round takes about
/// `timeout` at most. The results are in the order of `addrs`. A thread that cannot start, or a probe thread that
/// panics, counts as not ok (`(false, 0)`); no probe ever runs inline. No address: no thread, an empty list.
pub fn transport_probe(addrs: &[SocketAddr], timeout: Duration) -> Vec<(bool, u64)> {
    transport_probe_with(addrs, timeout, transport_probe_one)
}

/// [`transport_probe`] with the single probe `one` given by the caller (tests pass a slow or a panicking one to
/// check that the round runs in parallel and survives a panic).
pub fn transport_probe_with<F>(addrs: &[SocketAddr], timeout: Duration, one: F) -> Vec<(bool, u64)>
where
    F: Fn(SocketAddr, Duration) -> (bool, u64) + Sync,
{
    if addrs.is_empty() {
        return Vec::new();
    }
    std::thread::scope(|sc| {
        let handles: Vec<_> = addrs
            .iter()
            .map(|a| {
                let a = *a;
                let one = &one;
                std::thread::Builder::new()
                    .name("mm-transport-probe".to_string())
                    .spawn_scoped(sc, move || one(a, timeout))
                    .ok()
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.and_then(|h| h.join().ok()).unwrap_or((false, 0)))
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn loopback_listener_is_ok_and_a_closed_port_is_not() {
        let open = TcpListener::bind("127.0.0.1:0").unwrap();
        let open_addr = open.local_addr().unwrap();
        let closed_addr = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap()
        };
        let r = transport_probe(&[open_addr, closed_addr], Duration::from_millis(400));
        assert_eq!(r.len(), 2);
        assert!(r[0].0);
        assert!(!r[1].0);
        assert!(r.iter().all(|(_, ms)| *ms < 2000));
        assert!(transport_probe(&[], Duration::from_millis(400)).is_empty());
    }
}
