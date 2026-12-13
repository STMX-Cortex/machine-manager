// SPDX-License-Identifier: Apache-2.0
//! run_loop: tick errors raise SUPERVISOR_ERROR and never end the loop; a stop flag ends it clean; a tick that
//! does not end within self.stop_deadline_s is cut (a fake exit; no real signal is sent).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
#![allow(clippy::arithmetic_side_effects)]

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use mm_base::MmError;
use mm_super::{Options, RunOptions, run_loop_with};
use serde_json::json;

fn opts(sampler: mm_super::Sampler, ticks: u64) -> RunOptions {
    RunOptions {
        ticks,
        duration: 0.0,
        tick_seconds: Some(0.0),
        sup: Options {
            kernel: false,
            sizes: false,
            slow_jobs: false,
            check_readings: false,
            sampler: Some(sampler),
            ..Options::default()
        },
    }
}

fn no_exit() -> mm_super::ExitFn {
    Arc::new(|_| {})
}

#[test]
fn failing_ticks_raise_supervisor_error() {
    let d = TempData::new();
    let f = Fakes::new(Some(FakeQueue::new(&d.file(&["queue"]), 5)));
    let boom: mm_super::Sampler =
        Box::new(|_, _| Err(MmError::new("E_TEST", "planted sampler fault", "none")));
    let code = run_loop_with(
        profile(json!({})),
        opts(boom, 4),
        f.deps(),
        Arc::new(AtomicBool::new(false)),
        no_exit(),
    )
    .unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        d.read(&["state", "errors.log"]).lines().count(),
        4,
        "{}",
        d.read(&["state", "errors.log"])
    );
    let note = d.json(&["status.json"])["heartbeat"]["note"].clone();
    assert!(
        note.as_str().unwrap().contains("planted sampler fault"),
        "{note}"
    );
    let got: Vec<(serde_json::Value, serde_json::Value)> = d
        .pushed()
        .iter()
        .map(|r| (r["name"].clone(), r["level"].clone()))
        .collect();
    assert_eq!(got, vec![(json!("SUPERVISOR_ERROR"), json!("ACTION"))]);
    assert_eq!(
        f.rec.st().clean_exits,
        1,
        "a loop that ran to its end is clean"
    );
}

#[test]
fn a_panicking_tick_is_caught_like_an_error() {
    let d = TempData::new();
    let f = Fakes::new(None);
    #[allow(clippy::panic)]
    let boom: mm_super::Sampler = Box::new(|_, _| panic!("planted panic"));
    let code = run_loop_with(
        profile(json!({})),
        opts(boom, 2),
        f.deps(),
        Arc::new(AtomicBool::new(false)),
        no_exit(),
    )
    .unwrap();
    assert_eq!(code, 0);
    assert!(d.read(&["state", "errors.log"]).contains("planted panic"));
}

#[test]
fn a_stop_before_the_first_tick_ends_clean() {
    let d = TempData::new();
    let f = Fakes::new(None);
    let calm: mm_super::Sampler = Box::new(|now, t| Ok((calm_sample(now), t)));
    let term = Arc::new(AtomicBool::new(true));
    let code = run_loop_with(profile(json!({})), opts(calm, 0), f.deps(), term, no_exit()).unwrap();
    assert_eq!(code, 0);
    let r = f.rec.st();
    assert!(r.clean_exits >= 1);
    assert!(r.resumed.iter().any(|(why, _)| why == "exit"));
    assert!(f.host.st().killed >= 1, "the commands are ended");
    assert_eq!(
        d.json(&["status.json"]),
        serde_json::Value::Null,
        "no tick ran"
    );
}

#[test]
fn a_stop_ends_the_wait_at_once() {
    let _d = TempData::new();
    let f = Fakes::new(None);
    let calm: mm_super::Sampler = Box::new(|now, t| Ok((calm_sample(now), t)));
    let term = Arc::new(AtomicBool::new(false));
    let mut o = opts(calm, 0);
    o.tick_seconds = Some(3600.0);
    let t2 = Arc::clone(&term);
    let h = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        t2.store(true, Ordering::SeqCst);
    });
    let t0 = std::time::Instant::now();
    let code = run_loop_with(profile(json!({})), o, f.deps(), term, no_exit()).unwrap();
    h.join().unwrap();
    assert_eq!(code, 0);
    assert!(t0.elapsed() < Duration::from_secs(5));
    assert!(f.rec.st().clean_exits >= 1);
}

#[test]
fn a_hung_tick_is_cut_at_the_stop_deadline() {
    let d = TempData::new();
    d.settings(&[("self.stop_deadline_s", "1")]);
    let f = Fakes::new(None);
    let slow: mm_super::Sampler = Box::new(|now, t| {
        std::thread::sleep(Duration::from_millis(2500));
        Ok((calm_sample(now), t))
    });
    let term = Arc::new(AtomicBool::new(false));
    let t2 = Arc::clone(&term);
    let h = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        t2.store(true, Ordering::SeqCst);
    });
    let exits = Arc::new(Mutex::new(Vec::new()));
    let e2 = Arc::clone(&exits);
    let exit: mm_super::ExitFn = Arc::new(move |c| e2.lock().unwrap().push(c));
    let code = run_loop_with(profile(json!({})), opts(slow, 0), f.deps(), term, exit).unwrap();
    h.join().unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        *exits.lock().unwrap(),
        vec![0],
        "the deadline ended the process"
    );
    let r = f.rec.st();
    assert!(
        r.logs
            .iter()
            .any(|l| l.starts_with("STOP deadline: the tick did not end in 1 s after SIGTERM")),
        "{:?}",
        r.logs
    );
    assert!(r.resumed.iter().any(|(why, _)| why == "exit"));
}

#[test]
fn a_crash_loop_enters_safe_mode() {
    let _d = TempData::new();
    let f = Fakes::new(None);
    f.rec.st().note = Some(mm_super::StartNote {
        starts: vec![json!(1), json!(2), json!(3)],
        safe: true,
        unclean: true,
    });
    let calm: mm_super::Sampler = Box::new(|now, t| Ok((calm_sample(now), t)));
    run_loop_with(
        profile(json!({})),
        opts(calm, 1),
        f.deps(),
        Arc::new(AtomicBool::new(false)),
        no_exit(),
    )
    .unwrap();
    let r = f.rec.st();
    assert_eq!(
        r.safe,
        vec!["3 unclean starts in 15 min (crash loop)".to_string()]
    );
    assert!(
        r.logs
            .iter()
            .any(|l| l == "START after an unclean end (3 unclean starts inside 15 min)"),
        "{:?}",
        r.logs
    );
}

/// R3a B2 / R5 B8: a huge finite --tick-seconds waits (in pieces of at most 0.2 s), a SIGTERM ends the wait at
/// once, and the end runs its cleanup (a clean exit, paused processes continued).
#[test]
fn a_huge_tick_interval_waits_and_stops_clean() {
    for secs in [1e300, 1e100] {
        let _d = TempData::new();
        let f = Fakes::new(None);
        let calm: mm_super::Sampler = Box::new(|now, t| Ok((calm_sample(now), t)));
        let term = Arc::new(AtomicBool::new(false));
        let mut o = opts(calm, 0);
        o.tick_seconds = Some(secs);
        let t2 = Arc::clone(&term);
        let h = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            t2.store(true, Ordering::SeqCst);
        });
        let t0 = std::time::Instant::now();
        let code = run_loop_with(profile(json!({})), o, f.deps(), term, no_exit()).unwrap();
        h.join().unwrap();
        let took = t0.elapsed();
        assert_eq!(code, 0, "{secs}");
        assert!(
            took >= Duration::from_millis(350),
            "{secs}: it waited ({took:?})"
        );
        assert!(
            took < Duration::from_secs(3),
            "{secs}: the stop ended the wait ({took:?})"
        );
        let r = f.rec.st();
        assert!(r.clean_exits >= 1, "{secs}: the cleanup ran");
        assert!(r.resumed.iter().any(|(why, _)| why == "exit"), "{secs}");
    }
}

#[test]
fn a_wait_piece_is_at_most_0_2_s() {
    use mm_super::run::wait_piece;
    assert_eq!(wait_piece(1e300), Duration::from_millis(200));
    assert_eq!(wait_piece(0.05), Duration::from_secs_f64(0.05));
    assert_eq!(wait_piece(-3.0), Duration::ZERO);
    assert_eq!(wait_piece(f64::NAN), Duration::ZERO);
    assert_eq!(wait_piece(f64::INFINITY), Duration::from_millis(200));
}
