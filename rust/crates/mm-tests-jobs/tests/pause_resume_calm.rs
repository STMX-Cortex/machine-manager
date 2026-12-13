// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_pause_resume_calm.py: a paused queue call resumes on a calm machine, GREEN or STEADY
//! (pause-steady design note, PR-1, PR-2, PR-3).
//!
//! Each test runs a real call of the fixture queue launcher, pauses it with a scripted RED reading in act mode, then
//! drives the supervisor tick by tick with a scripted clock and scripted readings. It asserts only what an owner
//! sees: the process state of the call's tree, the machine state in status.json and the RESUME lines of the decision
//! log. Span rule (PR-1): calm means GREEN or STEADY on every tick; the call continues once the span has lasted at
//! least `pause_newest_call.resume_after_green_s`; an AMBER or RED tick ends the span. The tests never pin the exact
//! boundary tick. Code: mm-super (C7).
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::api::{read, supervisor};
use mm_tests_jobs::holds::{PYTHON, descendants, flock_held};
use mm_tests_jobs::*;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SPAN_S: f64 = 60.0; // pause_newest_call.resume_after_green_s in these tests (range 10 to 3600)
const TICK_S: f64 = 10.0; // scripted clock step per tick
const DISK_GB: f64 = 200.0; // scripted free disk, well above the disk lines (low_gb 40, recover_gb 45)

/// `READINGS[label]` and `STATE_OF[label]`: the scripted reading and the machine state it must reach (cores 10).
fn reading(label: &str) -> (Vec<(&'static str, Value)>, &'static str) {
    match label {
        "GREEN" => (vec![], "GREEN"),
        "STEADY" => (vec![("free_pct", json!(52))], "STEADY"), // free memory under the GREEN line, above AMBER
        "STEADY_LOAD" => (vec![("load1", json!(9))], "STEADY"), // load1 over the GREEN band, nothing else
        "AMBER" => (vec![("free_pct", json!(45))], "AMBER"),
        "RED" => (vec![("free_pct", json!(70)), ("pressure", json!(4))], "RED"),
        _ => panic!("no reading {label}"),
    }
}

/// `RESUME_LINE` / `DISABLED_RESUME_LINE`: `<time> RESUME pids [a, b]` (+ ` (pausing disabled)`); the pids sorted.
fn resume_pids(line: &str, disabled: bool) -> Option<Vec<u32>> {
    let (head, rest) = line.split_once(" RESUME pids [")?;
    if head.is_empty() || head.starts_with(char::is_whitespace) {
        return None;
    }
    let tail = if disabled {
        "] (pausing disabled)"
    } else {
        "]"
    };
    let inner = rest.strip_suffix(tail)?;
    if !inner
        .chars()
        .all(|c| c.is_ascii_digit() || c == ',' || c == ' ')
    {
        return None;
    }
    let mut v: Vec<u32> = inner
        .replace(',', " ")
        .split_whitespace()
        .map(|x| x.parse().unwrap())
        .collect();
    v.sort_unstable();
    Some(v)
}

/// `PauseResumeCalm`: the fixture queue (5 slots), a fake gh, one real call paused at RED.
struct Calm {
    td: TempData,
    kids: Kids,
    clock: Arc<Mutex<f64>>,
    reading: Arc<Mutex<Vec<(&'static str, Value)>>>,
    sup: Option<supervisor::Supervisor>,
    call_pids: Vec<u32>,
}

impl Calm {
    fn new(name: &str) -> Calm {
        let td = TempData::new(name);
        let q = td.queue_dir(5);
        let fake = script(&td.root.join("fake-gh.sh"), "#!/bin/sh\nexit 1\n");
        mm_base::paths::set_env("MM_GH", &s(&fake));
        let mut c = Calm {
            td,
            kids: Kids::default(),
            clock: Arc::new(Mutex::new(now())),
            reading: Arc::new(Mutex::new(vec![])),
            sup: None,
            call_pids: vec![],
        };
        c.call_pids = c.start_call(&q);
        c.set_pausing(true);
        let (clock, r) = (c.clock.clone(), c.reading.clone());
        let o = supervisor::Opts {
            clock: Some(Box::new(move || *clock.lock().unwrap())),
            sampler: Some(Box::new(move |t| {
                let mut d = base_reading(t);
                for (k, v) in r.lock().unwrap().iter() {
                    d.insert((*k).to_string(), v.clone());
                }
                d
            })),
            disk_free_gb: Some(DISK_GB),
            ..Default::default()
        };
        c.sup = Some(supervisor::Supervisor::new(&c.td.profile(), o));
        c.pause_at_red();
        c
    }

    /// settings.toml with act mode and the pause switch as given (the other values stay the same).
    fn set_pausing(&self, enabled: bool) {
        self.td.write_settings(&[
            ("slots.cores", json!(10)),
            ("slots.floor", json!(3)),
            ("slots.ceiling", json!(10)),
            ("mode.observe", json!(false)),
            ("pause_newest_call.enabled", json!(enabled)),
            ("pause_newest_call.resume_after_green_s", json!(60)),
        ]);
    }

    /// A real call of the fixture launcher that holds slot 1 and runs a child; the tree's pids, sorted.
    fn start_call(&mut self, q: &std::path::Path) -> Vec<u32> {
        let l = s(&q.join("launcher.py"));
        let p = self
            .kids
            .spawn(&[PYTHON, "-I", &l, "--", "/bin/sleep", "300"]);
        let slot = q.join(".slot.1");
        let mut kids: Vec<u32> = vec![];
        for _ in 0..100 {
            kids = read::read_ps()
                .unwrap_or_default()
                .iter()
                .filter(|x| x["ppid"] == json!(p))
                .map(|x| u32::try_from(x["pid"].as_u64().unwrap()).unwrap())
                .collect();
            if !kids.is_empty() && flock_held(&slot) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(!kids.is_empty(), "fixture: the launcher runs its command");
        assert!(flock_held(&slot), "fixture: the call holds slot 1");
        kids.push(p);
        kids.sort_unstable();
        kids
    }

    /// One tick with this scripted reading; asserts the machine state it reaches; returns the tick time.
    fn tick_as(&mut self, label: &str) -> f64 {
        let (r, state) = reading(label);
        *self.reading.lock().unwrap() = r;
        let t = *self.clock.lock().unwrap();
        self.sup.as_mut().unwrap().tick();
        let got = read_json(&self.td.data.join("status.json"))["state"].clone();
        assert_eq!(
            got,
            json!(state),
            "fixture: reading {label} gives state {state}"
        );
        *self.clock.lock().unwrap() += TICK_S;
        t
    }

    fn now(&self) -> f64 {
        *self.clock.lock().unwrap()
    }

    /// All of the call's tree stopped (true) or all running (false); a part-stopped tree fails.
    fn stopped(&self) -> bool {
        let stats: Vec<String> = self.call_pids.iter().map(|p| proc_stat(*p)).collect();
        if stats.iter().all(|s| s.starts_with('T')) {
            return true;
        }
        if !stats.iter().any(|s| s.starts_with('T')) {
            return false;
        }
        panic!(
            "the call's tree is partly stopped: {:?}",
            self.call_pids.iter().zip(&stats).collect::<Vec<_>>()
        );
    }

    fn resume_lines(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.td.data.join("state").join("decisions.log"))
            .unwrap_or_default();
        mm_base::py::splitlines(&log, false)
            .into_iter()
            .filter(|l| l.contains(" RESUME"))
            .map(str::to_string)
            .collect()
    }

    fn pause_at_red(&mut self) {
        for _ in 0..3 {
            self.tick_as("RED");
            if self.stopped() {
                break;
            }
        }
        assert!(
            self.stopped(),
            "fixture: the call is paused at a critical RED"
        );
        assert_eq!(
            self.resume_lines(),
            Vec::<String>::new(),
            "fixture: nothing resumed yet"
        );
    }

    /// The calm labels in turn (cycled) as one span: stopped while shorter than SPAN_S - TICK_S, running by
    /// SPAN_S + TICK_S, with exactly one RESUME line naming the call's pids.
    fn calm_span_resumes(&mut self, labels: &[&str]) {
        let mut start: Option<f64> = None;
        let mut k = 0;
        loop {
            let t = self.tick_as(labels[k % labels.len()]);
            k += 1;
            let st = *start.get_or_insert(t);
            let elapsed = t - st;
            if elapsed <= SPAN_S - TICK_S {
                assert!(
                    self.stopped(),
                    "still stopped {elapsed} s into a {SPAN_S} s calm span"
                );
                assert_eq!(self.resume_lines(), Vec::<String>::new());
            }
            if elapsed >= SPAN_S + TICK_S {
                break;
            }
        }
        assert!(
            !self.stopped(),
            "the call runs again after a calm span of {SPAN_S} s ({labels:?})"
        );
        for _ in 0..3 {
            self.tick_as(labels[0]); // more calm ticks: no second resume
        }
        let lines = self.resume_lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        let pids = resume_pids(&lines[0], false);
        assert!(
            pids.is_some(),
            "the RESUME line keeps its format: {:?}",
            lines[0]
        );
        assert_eq!(pids.unwrap(), self.call_pids);
        assert!(!self.stopped());
    }

    /// Calm ticks whose span stays under SPAN_S - TICK_S: the call stays stopped.
    fn calm_for_less_than_span(&mut self, label: &str) {
        let start = self.tick_as(label);
        while self.now() - start <= SPAN_S - TICK_S {
            self.tick_as(label);
            assert!(self.stopped());
        }
        assert_eq!(self.resume_lines(), Vec::<String>::new());
    }

    fn assert_never_resumes(&mut self, labels: &[&str], seconds: f64) {
        for k in 0..(seconds / TICK_S) as usize {
            self.tick_as(labels[k % labels.len()]);
            assert!(
                self.stopped(),
                "a {} machine never continues a paused call",
                labels.join("/")
            );
        }
        assert_eq!(self.resume_lines(), Vec::<String>::new());
    }

    /// Calm for SPAN_S - TICK_S, one breaking tick, then calm again: the wait counts from the next calm tick.
    fn span_broken_by(&mut self, breaker: &str) {
        self.calm_for_less_than_span("STEADY");
        self.tick_as(breaker);
        assert!(self.stopped(), "a {breaker} tick never continues the call");
        self.calm_span_resumes(&["STEADY"]);
    }

    /// Pausing turned off while paused: the call runs on the next tick, whatever the state, with exactly one
    /// `RESUME pids [...] (pausing disabled)` line; further ticks while off pause nothing.
    fn disabled_release(&mut self, state: &str) {
        self.set_pausing(false);
        self.tick_as(state);
        assert!(
            !self.stopped(),
            "pausing turned off continues the paused call on the next tick ({state})"
        );
        for _ in 0..3 {
            self.tick_as("RED");
            assert!(!self.stopped(), "pausing is off: a RED tick pauses nothing");
        }
        let lines = self.resume_lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        let pids = resume_pids(&lines[0], true);
        assert!(
            pids.is_some(),
            "the release line reads `<time> RESUME pids [...] (pausing disabled)`: {:?}",
            lines[0]
        );
        assert_eq!(pids.unwrap(), self.call_pids);
    }

    fn pause_at_red_again(&mut self) {
        for _ in 0..3 {
            self.tick_as("RED");
            if self.stopped() {
                break;
            }
        }
        assert!(
            self.stopped(),
            "fixture: pausing on again, the call is paused at a critical RED"
        );
    }

    /// A calm span begun, then pausing off across `breaker` ticks (released), then on again and a new pause at RED:
    /// not continued before a new full calm span, then continued once.
    fn no_span_across_a_disabled_period(&mut self, breaker: &str) {
        let calm = ["GREEN", "STEADY"];
        for k in 0..3 {
            self.tick_as(calm[k % 2]); // a calm span begun: 20 s, under SPAN_S - TICK_S
        }
        assert!(self.stopped());
        self.set_pausing(false);
        for _ in 0..3 {
            self.tick_as(breaker);
        }
        assert!(!self.stopped(), "pausing off released the call");
        self.set_pausing(true);
        self.pause_at_red_again();
        let mut start: Option<f64> = None;
        loop {
            let t = self.tick_as(calm[if start.is_none() { 0 } else { 1 }]);
            let st = *start.get_or_insert(t);
            if t - st <= SPAN_S - TICK_S {
                assert!(
                    self.stopped(),
                    "no calm span carries across a disabled period ({breaker})"
                );
            }
            if t - st >= SPAN_S + TICK_S {
                break;
            }
        }
        assert!(
            !self.stopped(),
            "a new full calm span after the new pause continues the call"
        );
        let lines = self.resume_lines();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(resume_pids(&lines[0], true).is_some(), "{}", lines[0]);
        let pids = resume_pids(&lines[1], false);
        assert!(pids.is_some(), "{}", lines[1]);
        assert_eq!(pids.unwrap(), self.call_pids);
    }
}

impl Drop for Calm {
    /// `kill_tree`: the call and its children (a stopped child gets SIGCONT first, then SIGKILL).
    fn drop(&mut self) {
        for c in &self.kids.kids {
            for pid in descendants(c.id()) {
                for sig in ["-CONT", "-KILL"] {
                    let _ = std::process::Command::new("/bin/kill")
                        .args([sig, &pid.to_string()])
                        .status();
                }
            }
        }
    }
}

/// `sampler_of()` from tests/test_supervisor.py: a calm machine.
fn base_reading(t: f64) -> Map<String, Value> {
    obj(&[
        ("t", json!(t)),
        ("free_pct", json!(80)),
        ("swap_used_mb", json!(100)),
        ("swap_total_mb", json!(2048)),
        ("comp_mb", json!(300)),
        ("pressure", json!(1)),
        ("seg_pct", json!(1)),
        ("load1", json!(1)),
        ("load5", json!(1)),
        ("sys_pct", Value::Null),
        ("sys_pct_fixture", json!(10)),
    ])
}

macro_rules! case {
    ($name:ident, $py:literal, $name_str:literal, |$c:ident| $body:expr) => {
        #[doc = $py]
        #[test]
        fn $name() {
            let mut $c = Calm::new($name_str);
            $body;
        }
    };
}

// from tests/test_pause_resume_calm.py: PauseResumeCalm.test_pr1_steady_for_the_full_span_resumes_once
case!(
    pr1_steady_for_the_full_span_resumes_once,
    "PR-1",
    "prc_steady_span",
    |c| c.calm_span_resumes(&["STEADY"])
);
// from tests/test_pause_resume_calm.py: PauseResumeCalm.test_pr1_steady_by_load_for_the_full_span_resumes_once
case!(
    pr1_steady_by_load_for_the_full_span_resumes_once,
    "PR-1",
    "prc_steady_load",
    |c| c.calm_span_resumes(&["STEADY_LOAD"])
);
// from tests/test_pause_resume_calm.py: PauseResumeCalm.test_pr1_green_and_steady_mixed_form_one_span
case!(
    pr1_green_and_steady_mixed_form_one_span,
    "PR-1",
    "prc_mixed_span",
    |c| c.calm_span_resumes(&["STEADY", "GREEN", "GREEN", "STEADY_LOAD"])
);
// from tests/test_pause_resume_calm.py: PauseResumeCalm.test_pr1_green_then_steady_form_one_span
case!(
    pr1_green_then_steady_form_one_span,
    "PR-1",
    "prc_green_then_steady",
    |c| {
        let mut labels = vec!["GREEN"; 3];
        labels.extend(vec!["STEADY"; 20]);
        c.calm_span_resumes(&labels)
    }
);
// from tests/test_pause_resume_calm.py: PauseResumeCalm.test_pr1_span_broken_by_one_amber_tick_starts_again
case!(
    pr1_span_broken_by_one_amber_tick_starts_again,
    "PR-1",
    "prc_broken_amber",
    |c| c.span_broken_by("AMBER")
);
// from tests/test_pause_resume_calm.py: PauseResumeCalm.test_pr1_span_broken_by_one_red_tick_starts_again
case!(
    pr1_span_broken_by_one_red_tick_starts_again,
    "PR-1",
    "prc_broken_red",
    |c| c.span_broken_by("RED")
);
// from tests/test_pause_resume_calm.py: PauseResumeCalm.test_pr1_steady_for_less_than_the_span_stays_paused
case!(
    pr1_steady_for_less_than_the_span_stays_paused,
    "PR-1 guard",
    "prc_short_span",
    |c| {
        c.calm_for_less_than_span("STEADY");
        assert!(c.stopped())
    }
);
// from tests/test_pause_resume_calm.py: PauseResumeCalm.test_pr2_red_and_amber_for_a_long_time_never_resume
case!(
    pr2_red_and_amber_for_a_long_time_never_resume,
    "PR-2",
    "prc_red_amber_long",
    |c| c.assert_never_resumes(&["AMBER", "RED"], 20.0 * SPAN_S)
);
// from tests/test_pause_resume_calm.py: PauseResumeCalm.test_pr2_amber_for_a_long_time_never_resumes
case!(
    pr2_amber_for_a_long_time_never_resumes,
    "PR-2",
    "prc_amber_long",
    |c| c.assert_never_resumes(&["AMBER"], 20.0 * SPAN_S)
);
// from tests/test_pause_resume_calm.py: PauseResumeCalm.test_pr2_red_for_a_long_time_never_resumes
case!(
    pr2_red_for_a_long_time_never_resumes,
    "PR-2",
    "prc_red_long",
    |c| c.assert_never_resumes(&["RED"], 20.0 * SPAN_S)
);
// from tests/test_pause_resume_calm.py: PauseResumeCalm.test_pr2_green_only_span_resumes_once
case!(
    pr2_green_only_span_resumes_once,
    "PR-2",
    "prc_green_span",
    |c| c.calm_span_resumes(&["GREEN"])
);
// from tests/test_pause_resume_calm.py: PauseResumeCalm.test_pr2_green_span_broken_by_amber_starts_again
case!(
    pr2_green_span_broken_by_amber_starts_again,
    "PR-2",
    "prc_green_broken_amber",
    |c| {
        c.calm_for_less_than_span("GREEN");
        c.tick_as("AMBER");
        assert!(c.stopped());
        c.calm_span_resumes(&["GREEN"])
    }
);
// from tests/test_pause_resume_calm.py: PauseResumeCalm.test_pr3_pausing_turned_off_at_red_releases_on_the_next_tick
case!(
    pr3_pausing_turned_off_at_red_releases_on_the_next_tick,
    "PR-3",
    "prc_off_red",
    |c| c.disabled_release("RED")
);
// from tests/test_pause_resume_calm.py: PauseResumeCalm.test_pr3_pausing_turned_off_at_amber_releases_on_the_next_tick
case!(
    pr3_pausing_turned_off_at_amber_releases_on_the_next_tick,
    "PR-3",
    "prc_off_amber",
    |c| c.disabled_release("AMBER")
);
// from tests/test_pause_resume_calm.py: PauseResumeCalm.test_pr3_pausing_turned_off_on_a_calm_tick_releases_at_once
case!(
    pr3_pausing_turned_off_on_a_calm_tick_releases_at_once,
    "PR-3",
    "prc_off_calm",
    |c| c.disabled_release("STEADY")
);
// from tests/test_pause_resume_calm.py: PauseResumeCalm.test_pr3_no_calm_span_across_a_disabled_amber_period
case!(
    pr3_no_calm_span_across_a_disabled_amber_period,
    "PR-3",
    "prc_no_span_amber",
    |c| c.no_span_across_a_disabled_period("AMBER")
);
// from tests/test_pause_resume_calm.py: PauseResumeCalm.test_pr3_no_calm_span_across_a_disabled_red_period
case!(
    pr3_no_calm_span_across_a_disabled_red_period,
    "PR-3",
    "prc_no_span_red",
    |c| c.no_span_across_a_disabled_period("RED")
);

// The RESUME line parser itself (no Python source: the fixture's two regular expressions).
#[test]
fn resume_line_parser_matches_the_python_patterns() {
    assert_eq!(
        resume_pids("2026-11-06 13:00:00 RESUME pids [12, 3]", false),
        Some(vec![3, 12])
    );
    assert_eq!(resume_pids("t RESUME pids []", false), Some(vec![]));
    assert_eq!(
        resume_pids("t RESUME pids [1] (pausing disabled)", false),
        None
    );
    assert_eq!(
        resume_pids("t RESUME pids [1] (pausing disabled)", true),
        Some(vec![1])
    );
    assert_eq!(resume_pids("t RESUME pids [1]", true), None);
    assert_eq!(resume_pids(" t RESUME pids [1]", false), None);
    assert_eq!(resume_pids("t RESUME pids [1x]", false), None);
}
