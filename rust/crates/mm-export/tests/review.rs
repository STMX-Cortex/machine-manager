// SPDX-License-Identifier: Apache-2.0
//! Review findings R3a B6 (IPv6 zone), R3a S1 (one worker deadline) and R5 B5 (child environment overrides), each
//! with the review's concrete input. Listeners are on loopback only; no network.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)] // test code (PORT.md)

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv6Addr, SocketAddr, SocketAddrV6, TcpListener};
use std::time::{Duration, Instant};

use mm_export::fleet::{self, FleetError};
use mm_export::{http, tailscale};
use serde_json::json;

fn sv(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_string()).collect()
}

/// The loopback interface name.
fn lo() -> &'static str {
    if cfg!(target_os = "macos") {
        "lo0"
    } else {
        "lo"
    }
}

// ------------------------------------------------------------------------------------------- B6: IPv6 zone

#[test]
fn scoped_ipv6_hosts_keep_their_zone() {
    let ll: Ipv6Addr = "fe80::1".parse().unwrap();
    // the review's URL: accepted, and the numeric zone is the scope id
    assert!(fleet::check_url("http://[fe80::1%3]:9877/status.json").is_ok());
    assert_eq!(
        http::addresses("fe80::1%3", 9877).unwrap(),
        [SocketAddr::V6(SocketAddrV6::new(ll, 9877, 0, 3))]
    );
    assert_eq!(
        http::addresses("fe80::1", 80).unwrap(),
        [SocketAddr::V6(SocketAddrV6::new(ll, 80, 0, 0))]
    );
    // an interface name is that interface's index
    let named = http::addresses(&format!("fe80::1%{}", lo()), 1).unwrap();
    let [SocketAddr::V6(v)] = named.as_slice() else {
        panic!("{named:?}")
    };
    assert_eq!(*v.ip(), ll);
    assert_ne!(v.scope_id(), 0);
    // an unknown interface, a zone on a name, and a zone too large fail
    for host in [
        "fe80::1%nosuchif9",
        "example.invalid%3",
        "fe80::1%4294967296",
    ] {
        assert_eq!(
            http::addresses(host, 1),
            Err(FleetError::new("status request failed")),
            "{host}"
        );
    }
}

/// One HTTP reply on `listener`; the request line it got.
fn one_shot(listener: TcpListener, body: &'static [u8]) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let (sock, _) = listener.accept().unwrap();
        let mut r = BufReader::new(sock.try_clone().unwrap());
        let mut first = String::new();
        r.read_line(&mut first).unwrap();
        loop {
            let mut line = String::new();
            if r.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                break;
            }
        }
        let mut w = sock;
        write!(
            w,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .unwrap();
        w.write_all(body).unwrap();
        first.trim_end().to_string()
    })
}

/// Whether a connection to `listener` really arrives (a content filter can complete the connect but hold the
/// traffic of link-local addresses).
fn accepts(listener: &TcpListener) -> bool {
    let addr = listener.local_addr().unwrap();
    let Ok(_client) = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(1)) else {
        return false;
    };
    listener.set_nonblocking(true).unwrap();
    let until = Instant::now() + Duration::from_secs(1);
    let got = loop {
        match listener.accept() {
            Ok(_) => break true,
            Err(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => break false,
        }
    };
    listener.set_nonblocking(false).unwrap();
    got
}

#[test]
fn a_scoped_link_local_peer_is_reached() {
    // macOS gives lo0 the link-local fe80::1; elsewhere there is no scoped loopback address to test with.
    let named = http::addresses(&format!("fe80::1%{}", lo()), 0).unwrap();
    let Ok(listener) = TcpListener::bind(named[0]) else {
        eprintln!("skipped: no link-local loopback address");
        return;
    };
    if !accepts(&listener) {
        eprintln!("skipped: link-local traffic is blocked here (macOS Local Network privacy)");
        return;
    }
    let port = listener.local_addr().unwrap().port();
    let SocketAddr::V6(v) = named[0] else {
        panic!()
    };
    let server = one_shot(listener, b"{}");
    let url = format!("http://[fe80::1%{}]:{port}/status.json", lo());
    assert_eq!(fleet::http_get(&url, 5.0, 100), Ok(b"{}".to_vec()));
    assert_eq!(server.join().unwrap(), "GET /status.json HTTP/1.1");
    // the numeric zone of the same interface
    let listener = TcpListener::bind(SocketAddr::V6(SocketAddrV6::new(
        *v.ip(),
        0,
        0,
        v.scope_id(),
    )))
    .unwrap();
    assert!(accepts(&listener));
    let port = listener.local_addr().unwrap().port();
    let server = one_shot(listener, b"[]");
    let url = format!("http://[fe80::1%{}]:{port}/x", v.scope_id());
    assert_eq!(fleet::http_get(&url, 5.0, 100), Ok(b"[]".to_vec()));
    assert_eq!(server.join().unwrap(), "GET /x HTTP/1.1");
}

// ------------------------------------------------------------------------------------------- S1: one deadline

fn alive(pid: &str) -> bool {
    std::process::Command::new("/bin/kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn a_descendant_holding_stdout_cannot_outlive_the_wall_timeout() {
    // mm_read::run_capture (rule R8): one deadline over the request, the exit and both pipes; on the deadline only
    // the worker is killed, then its pipes drain for at most 5 s. The descendants are not ours to kill (only
    // mmread.run kills a group): the test ends them itself.
    let dir = std::env::temp_dir().join(format!("mm-c12-s1-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pids = dir.join("pids");
    // the review's input: the shell exits at once, its background child keeps stdout open for 60 s
    let exits = format!("sleep 60 & echo $! >> '{}'; exit 0", pids.display());
    // a shell that stays alive until killed: the same, on the kill path
    let waits = format!("sleep 60 & echo $! >> '{}'; wait", pids.display());
    for script in [exits, waits] {
        let t = Instant::now();
        let got = fleet::worker(
            &sv(&["/bin/sh", "-c", &script]),
            &json!({"url": "x"}),
            0.1,
            100,
        );
        assert_eq!(
            got,
            Err(FleetError::new("status request timed out")),
            "{script}"
        );
        assert!(t.elapsed() < Duration::from_secs(8), "{:?}", t.elapsed()); // never the descendant's 60 s
    }
    let started = std::fs::read_to_string(&pids).unwrap();
    assert_eq!(started.split_whitespace().count(), 2, "{started}");
    for pid in started.split_whitespace() {
        let _ = std::process::Command::new("/bin/kill")
            .args(["-9", pid])
            .status();
        let until = Instant::now() + Duration::from_secs(3);
        while alive(pid) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(pid), "{pid}");
    }
    std::fs::remove_file(&pids).unwrap();
    std::fs::remove_dir(&dir).unwrap();
}

#[test]
fn the_worker_exchange_still_works() {
    // the request on stdin, the answer on stdout; both larger than a pipe buffer, moved at the same time
    let big = "y".repeat(300_000);
    let got = fleet::worker(&sv(&["/bin/cat"]), &json!({"pad": big}), 10.0, 400_000).unwrap();
    assert_eq!(got.len(), 300_000 + r#"{"pad": ""}"#.len());
    assert_eq!(
        fleet::worker(
            &sv(&["/bin/sh", "-c", "cat >/dev/null; printf ok"]),
            &json!({}),
            10.0,
            2
        ),
        Ok(b"ok".to_vec())
    );
    // over the limit, a nonzero exit, a worker that cannot start
    for argv in [
        sv(&["/bin/sh", "-c", "printf abc"]),
        sv(&["/bin/sh", "-c", "printf ok; exit 1"]),
        sv(&["/nonexistent/worker"]),
    ] {
        assert_eq!(
            fleet::worker(&argv, &json!({}), 10.0, 2),
            Err(FleetError::new("status request failed")),
            "{argv:?}"
        );
    }
    // a worker that never reads its stdin still answers
    assert_eq!(
        fleet::worker(
            &sv(&["/bin/sh", "-c", "printf ok"]),
            &json!({"pad": "z".repeat(200_000)}),
            10.0,
            2
        ),
        Ok(b"ok".to_vec())
    );
}

// ------------------------------------------------------------------------------------------- R5 B5: child env

#[test]
fn children_get_the_data_and_profile_overrides() {
    mm_base::paths::set_env("MM_DATA", "/srv/mm-c12-data-override");
    mm_base::paths::set_env("MM_PROFILE", "/srv/mm-c12-profile-override.toml");
    let got = fleet::worker(
        &sv(&[
            "/bin/sh",
            "-c",
            "cat >/dev/null; printf '%s|%s' \"$MM_DATA\" \"$MM_PROFILE\"",
        ]),
        &json!({}),
        10.0,
        200,
    );
    assert_eq!(
        got,
        Ok(b"/srv/mm-c12-data-override|/srv/mm-c12-profile-override.toml".to_vec())
    );
    let plan = tailscale::tunnel("peer.example.ts.net", "someone", 19877).unwrap();
    let cmd = tailscale::command(&plan);
    let envs: Vec<(String, String)> = cmd
        .get_envs()
        .filter_map(|(k, v)| Some((k.to_str()?.to_string(), v?.to_str()?.to_string())))
        .collect();
    assert!(
        envs.contains(&("MM_DATA".into(), "/srv/mm-c12-data-override".into())),
        "{envs:?}"
    );
    assert!(
        envs.contains(&(
            "MM_PROFILE".into(),
            "/srv/mm-c12-profile-override.toml".into()
        )),
        "{envs:?}"
    );
    assert_eq!(cmd.get_program(), tailscale::SSH);
}
