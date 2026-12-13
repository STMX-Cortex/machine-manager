// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_schedule.py: Table (the [schedule] settings: defaults, ranges, last good values, timing
//! warnings) and Evidence (the evidence bundle's metrics rows). Not ported here: Jobs and Loop (the supervisor, T4),
//! Watchdog (mminstall), Drill (mmdrill), Check and Show (CLI tests through MM_BIN, T1). See NOT-PORTED.md.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::float_cmp
)]
#![allow(clippy::arithmetic_side_effects)]

mod common;

use common::{
    Flat, Loader, base_settings, default_settings_text, defaults, evidence_bundle,
    github_stale_minutes_max, load_profile, now_local, restored_without, schema_entry,
    timing_warnings, validate, vectors_of, write_settings,
};
use serde_json::{Value, json};

const KEYS: [&str; 7] = [
    "schedule.tick_s",
    "schedule.disk_s",
    "schedule.ps_s",
    "schedule.minute_s",
    "schedule.metrics_s",
    "schedule.readings_check_hours",
    "schedule.watchdog_s",
];

fn today() -> Flat {
    common::obj(
        json!({"schedule.tick_s": 10, "schedule.disk_s": 300, "schedule.ps_s": 30, "schedule.minute_s": 60,
                       "schedule.metrics_s": 60, "schedule.readings_check_hours": 24, "schedule.watchdog_s": 60}),
    )
}

fn pick(d: &Flat, keys: &[&str]) -> Flat {
    keys.iter()
        .map(|k| (k.to_string(), d[*k].clone()))
        .collect()
}

/// Python `"%g" % x` (mm-base).
fn g(x: f64) -> String {
    mm_base::py::fmt_g(x)
}

// from tests/test_schedule.py: Table.test_defaults_are_the_old_intervals_and_the_file_says_so
#[test]
fn defaults_are_the_old_intervals_and_the_file_says_so() {
    let d = defaults();
    assert_eq!(pick(&d, &KEYS), today());
    let order: Vec<&str> = d
        .keys()
        .map(String::as_str)
        .filter(|k| k.starts_with("schedule."))
        .collect();
    assert_eq!(order, KEYS.to_vec(), "settings.default.toml's order");
    let all: Vec<&str> = d.keys().map(String::as_str).collect();
    assert_eq!(&all[3..10], &KEYS[..], "[schedule] right after [mode]");
    assert!(d["schedule.watchdog_s"].is_i64() || d["schedule.watchdog_s"].is_u64());
    // each line names its default and its range, and they match the code's table
    let text = default_settings_text();
    for k in KEYS {
        let (_kind, lo, hi) = schema_entry(k).unwrap();
        let (lo, hi) = (lo.unwrap(), hi.unwrap());
        let prefix = format!("{} = ", k.split_once('.').unwrap().1);
        let line = text.lines().find(|l| l.starts_with(&prefix)).unwrap();
        let v = common::num(&d[k]);
        let want = format!(
            "default {}; range {}-{}; authority: the owner",
            g(v),
            g(lo),
            g(hi)
        );
        assert!(line.contains(&want), "{k}: {line}");
        assert!(lo <= v && v <= hi, "{k}");
    }
}

// from tests/test_schedule.py: Table.test_ranges
#[test]
fn ranges() {
    let good = base_settings(json!({}));
    assert_eq!(validate(&good), Vec::<String>::new());
    for (k, bad) in [
        ("schedule.tick_s", json!(4.9)),
        ("schedule.tick_s", json!(31)),
        ("schedule.tick_s", json!(0)),
        ("schedule.disk_s", json!(59)),
        ("schedule.disk_s", json!(601)),
        ("schedule.ps_s", json!(9)),
        ("schedule.ps_s", json!(61)),
        ("schedule.minute_s", json!(301)),
        ("schedule.metrics_s", json!(601)),
        ("schedule.readings_check_hours", json!(0.5)),
        ("schedule.watchdog_s", json!(60.5)),
        ("schedule.watchdog_s", json!(9)),
        ("schedule.watchdog_s", json!(601)),
        ("schedule.tick_s", json!(true)),
        ("schedule.tick_s", json!("10")),
    ] {
        let mut f = good.clone();
        f.insert(k.into(), bad.clone());
        assert!(!validate(&f).is_empty(), "{k}={bad}");
    }
    for (k, ok) in [
        ("schedule.tick_s", json!(5)),
        ("schedule.tick_s", json!(30)),
        ("schedule.tick_s", json!(12.5)),
        ("schedule.watchdog_s", json!(10)),
        ("schedule.watchdog_s", json!(600)),
        ("schedule.metrics_s", json!(10)),
    ] {
        let mut f = good.clone();
        f.insert(k.into(), ok.clone());
        assert_eq!(validate(&f), Vec::<String>::new(), "{k}={ok}");
    }
}

// from tests/test_schedule.py: Table.test_an_older_last_good_file_restores_the_schedule_defaults
data_test! {
    fn an_older_last_good_file_restores_the_schedule_defaults(data) {
        let got = restored_without(data, &KEYS);
        assert_eq!(pick(&got, &KEYS), today());
    }
}

// from tests/test_schedule.py: Table.test_a_bad_file_keeps_the_last_good_schedule
data_test! {
    fn a_bad_file_keeps_the_last_good_schedule(data) {
        write_settings(data, &[("schedule.tick_s", json!(15))]);
        let mut st = Loader::new();
        assert_eq!(st.load().unwrap()["schedule.tick_s"], 15);
        write_settings(data, &[("schedule.tick_s", json!(0))]);
        assert_eq!(st.load().unwrap()["schedule.tick_s"], 15);
        assert!(st.problem().unwrap().contains("schedule.tick_s: 0 is not num in 5..30"));
        assert_eq!(Loader::new().load().unwrap()["schedule.tick_s"], 15, "a new reader: the last good values");
    }
}

// from tests/test_schedule.py: Table.test_no_timing_check_makes_settings_bad
data_test! {
    fn no_timing_check_makes_settings_bad(data) {
        let over = [("other.heartbeat_max_age_s", json!(20)), ("other.status_fresh_s", json!(15)),
                    ("self.max_tick_s", json!(3600)), ("schedule.ps_s", json!(10)), ("schedule.tick_s", json!(30)),
                    ("schedule.watchdog_s", json!(600))];
        let mut s = base_settings(json!({}));
        for (k, v) in &over {
            s.insert((*k).to_string(), v.clone());
        }
        assert_eq!(validate(&s), Vec::<String>::new());
        assert!(timing_warnings(&json!({"service": true, "pool": true}), &s).len() >= 5);
        write_settings(data, &over);
        let mut st = Loader::new();
        assert!(st.load().is_some());
        assert_eq!(st.problem(), None);
    }
}

/// Python `re.search(r"; fix: set (\S+) to ([0-9.]+) or (?:more|less)", line)`: (key, value text).
fn fix_of(line: &str) -> Option<(String, String)> {
    let mut rest = line;
    while let Some(at) = rest.find("; fix: set ") {
        let after = &rest[at + "; fix: set ".len()..];
        let key: String = after.chars().take_while(|c| !c.is_whitespace()).collect();
        if !key.is_empty()
            && let Some(tail) = after[key.len()..].strip_prefix(" to ")
        {
            let value: String = tail
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            let end = &tail[value.len()..];
            if !value.is_empty() && (end.starts_with(" or more") || end.starts_with(" or less")) {
                return Some((key, value));
            }
        }
        rest = &rest[at + 1..];
    }
    None
}

// from tests/test_schedule.py: Table.test_each_fix_names_a_value_the_settings_take
#[test]
fn each_fix_names_a_value_the_settings_take() {
    // Every W_SCHEDULE line of the vectors: its fix value passes validate and ends that line.
    assert_eq!(
        github_stale_minutes_max(),
        schema_entry("github.stale_minutes").unwrap().2.unwrap()
    );
    let mut n = 0;
    for (case, v, s) in vectors_of("timing_warnings") {
        for line in v["expected"].as_array().unwrap() {
            let line = line.as_str().unwrap();
            let Some((key, text)) = fix_of(line) else {
                continue;
            };
            n += 1;
            let value: Value = if text.contains('.') {
                json!(text.parse::<f64>().unwrap())
            } else {
                json!(text.parse::<i64>().unwrap())
            };
            let mut fixed = s.clone();
            fixed.insert(key, value);
            // the vectors' settings predate the Rust-only [user_yield], [capacity] and [transport] keys: their "missing" lines do not count
            let bad: Vec<String> = validate(&fixed)
                .into_iter()
                .filter(|m| {
                    !((m.starts_with("user_yield.")
                        || m.starts_with("capacity.")
                        || m.starts_with("transport."))
                        && m.ends_with(": missing"))
                })
                .collect();
            assert_eq!(bad, Vec::<String>::new(), "{case}: {line}");
            let subject = format!("W_SCHEDULE {} ", line.split(' ').nth(1).unwrap());
            let left: Vec<String> = timing_warnings(&v["input"], &fixed)
                .into_iter()
                .filter(|x| x.starts_with(&subject))
                .collect();
            assert!(left.is_empty(), "{case}: {line}: {left:?}");
        }
    }
    assert!(n >= 20, "{n}");
}

// ------------------------------------------------------------------------------------------------ Evidence

fn time_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

/// Python `Evidence.bundle_rows`: a bundle's metrics.csv rows: n rows written every metrics_s, the bundle made at
/// schedule.metrics_s `setting` (default: metrics_s).
fn bundle_rows(
    data: &std::path::Path,
    metrics_s: i64,
    window: i64,
    n: i64,
    setting: Option<i64>,
) -> Vec<String> {
    let now = time_now();
    let mut text = String::from("time,machine_id,state\n");
    for k in (0..n).rev() {
        text.push_str(&format!(
            "{},lab1,GREEN\n",
            now_local(now - (k * metrics_s) as f64)
        ));
    }
    std::fs::write(data.join("metrics.csv"), text).unwrap();
    let s = base_settings(
        json!({"schedule.metrics_s": setting.unwrap_or(metrics_s), "evidence.window_minutes": window}),
    );
    let d = evidence_bundle(
        &json!({"seq": 1, "key": "X", "name": "X", "level": "ATTENTION", "text": "x"}),
        &s,
        now,
        &load_profile(None),
    );
    std::fs::read_to_string(d.join("metrics.csv"))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

// from tests/test_schedule.py: Evidence.test_a_bundle_holds_every_metrics_row_of_its_window
data_test! {
    fn a_bundle_holds_every_metrics_row_of_its_window(data) {
        let rows = bundle_rows(data, 10, 240, 1600, None);
        assert_eq!(rows[0], "time,...", "the header is past the tail");
        assert!(rows.len() > 1440, "a row every 10 s for 240 min");
        let rows = bundle_rows(data, 10, 240, 1600, Some(60));
        assert!(rows.len() > 1440, "rows of 10 s still fill the window after metrics_s went to 60");
        let rows = bundle_rows(data, 60, 30, 600, None);
        assert_eq!(rows.len() - 1, 31, "the default: the last 400 lines are read, 31 in the window");
    }
}
