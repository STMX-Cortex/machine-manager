// SPDX-License-Identifier: Apache-2.0
//! Shared fixtures of the T6 ports (tests/test_slot_hysteresis.py and tests/test_idle_work.py).
//!
//! The data folder, the settings file and the profile come from mm-tests-jobs (`TempData`, the Rust form of
//! `tests/mmtest.py`). The code under test is named ONLY in [`api`] (the adapter). The `mm` command runs as the test
//! bin `mm-t6-mm` (the port's own entry point) with the data folder's overrides as its environment; launchctl is a
//! fake that records each call (MM_LAUNCHCTL). Nothing here touches the real machine, a real install or the network.
#![forbid(unsafe_code)]
// A test-support crate: a failed step is a failed test.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

pub mod api;

pub use mm_tests_jobs::{
    Kids, Settings, TempData, TempDir, base_settings, data_lock, jsonl, lexists, mkfifo, obj,
    profile_file, read, read_json, real, s, sample_of, script, write, write_json,
};

/// `MIN = 60.0`.
pub const MIN: f64 = 60.0;

/// `mmtest.at("YYYY-MM-DD HH:MM")`: the local epoch of that wall time (`time.mktime`).
pub fn at(text: &str) -> f64 {
    let dt: jiff::civil::DateTime = format!("{text}:00").parse().unwrap();
    let zoned = dt.to_zoned(jiff::tz::TimeZone::system()).unwrap();
    zoned.timestamp().as_millisecond() as f64 / 1000.0
}

fn timestamp(t: f64) -> jiff::Timestamp {
    let micros = (t * 1e6).round() as i64;
    jiff::Timestamp::from_microsecond(micros).unwrap()
}

/// Python's `isoformat()` of a time: `YYYY-MM-DDTHH:MM:SS[.ffffff]` (microseconds only when not 0).
fn iso_civil(dt: jiff::civil::DateTime) -> String {
    let base = dt.strftime("%Y-%m-%dT%H:%M:%S").to_string();
    let us = dt.subsec_nanosecond() / 1000;
    if us == 0 {
        base
    } else {
        format!("{base}.{us:06}")
    }
}

/// The offset as Python prints it: `+HH:MM` (with `:SS` only when the seconds are not 0).
fn iso_offset(secs: i32) -> String {
    let sign = if secs < 0 { '-' } else { '+' };
    let a = secs.unsigned_abs();
    let (h, m, sec) = (a / 3600, (a % 3600) / 60, a % 60);
    if sec == 0 {
        format!("{sign}{h:02}:{m:02}")
    } else {
        format!("{sign}{h:02}:{m:02}:{sec:02}")
    }
}

/// `iso(t, kind)` of test_idle_work.py: `t` (epoch) as ISO-8601: "aware" local time with its offset, "naive" local
/// time, or "utc" (`+00:00`).
pub fn iso(t: f64, kind: &str) -> String {
    let ts = timestamp(t);
    match kind {
        "naive" => iso_civil(ts.to_zoned(jiff::tz::TimeZone::system()).datetime()),
        "utc" => format!(
            "{}+00:00",
            iso_civil(ts.to_zoned(jiff::tz::TimeZone::UTC).datetime())
        ),
        _ => {
            let z = ts.to_zoned(jiff::tz::TimeZone::system());
            format!(
                "{}{}",
                iso_civil(z.datetime()),
                iso_offset(z.offset().seconds())
            )
        }
    }
}

/// `TempData()` for these ports: mm-tests-jobs' data folder, plus MM_CODE = this checkout (Python's `CODE`: the
/// schemas, settings.default.toml and vectors are read from it, never from beside the test binary) and a fake
/// launchctl that exits 0 (no test here may reach the real service; test_recovery's Base sets its own recorder).
pub fn temp_data(name: &str) -> TempData {
    let td = TempData::new(name);
    mm_base::paths::set_env("MM_CODE", &s(&mm_tests_jobs::code_dir()));
    let fake = script(&td.root.join("launchctl-none.sh"), "#!/bin/sh\nexit 0\n");
    mm_base::paths::set_env("MM_LAUNCHCTL", &s(&fake));
    td
}

/// A JSON value from its text (a big integer such as `10 ** 400` keeps its digits: arbitrary_precision).
pub fn jv(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("bad JSON in the test {text:?}: {e}"))
}

/// `json.dumps(v)` the way Python writes it (", " and ": " separators).
pub fn dumps(v: &Value) -> String {
    mm_base::pyjson::dumps(v, &Default::default())
}

/// The test bin `mm-t6-mm` (Cargo puts the package's bins one folder above the test binary's `deps/`).
pub fn mm_exe() -> PathBuf {
    let me = std::env::current_exe().unwrap();
    let dir = me.parent().and_then(Path::parent).unwrap();
    dir.join("mm-t6-mm")
}

/// The result of one `mm` run.
#[derive(Debug)]
pub struct MmRun {
    pub rc: i32,
    pub stdout: String,
    pub stderr: String,
}

impl MmRun {
    /// `r.stdout.strip().splitlines()` (the `run_mm` form of test_recovery.Base).
    pub fn lines(&self) -> Vec<String> {
        mm_base::py::splitlines(self.stdout.trim(), false)
            .into_iter()
            .map(String::from)
            .collect()
    }
}

/// `TempData.mm(*args, env=env)`: the `mm` command with the test's data-folder overrides (MM_DATA, MM_PROFILE, HOME,
/// MM_LAUNCHCTL, ...) as its environment, plus `env`. Refuses to run unless MM_DATA is the test's own folder and
/// MM_LAUNCHCTL names a fake (never the real service).
pub fn mm(td: &TempData, args: &[&str], env: &[(&str, &str)]) -> MmRun {
    let over = mm_base::paths::env_overrides();
    let get = |k: &str| over.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    assert_eq!(
        get("MM_DATA").as_deref(),
        Some(s(&td.data).as_str()),
        "mm runs only on the test's data folder"
    );
    if cfg!(target_os = "macos") {
        let l = get("MM_LAUNCHCTL").unwrap_or_default();
        assert!(
            l.starts_with(&s(&td.root)),
            "mm runs only with a fake launchctl in the test folder: {l:?}"
        );
    }
    let mut c = Command::new(mm_exe());
    c.args(args);
    for (k, v) in &over {
        c.env(k, v);
    }
    for (k, v) in env {
        c.env(k, v);
    }
    let out = c.output().unwrap_or_else(|e| panic!("mm {args:?}: {e}"));
    MmRun {
        rc: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// Python's `random.Random(seed)` for a small non-negative int seed (MT19937, `init_by_array([seed])`), with the
/// methods test_slot_hysteresis.py's `jitter` uses: `randint`, `uniform`, `random`, `getrandbits`. The same seed
/// gives the same numbers as CPython, so the random border readings are the Python test's own.
#[derive(Debug, Clone)]
pub struct PyRandom {
    mt: [u32; 624],
    i: usize,
}

impl PyRandom {
    pub fn new(seed: u32) -> PyRandom {
        let mut r = PyRandom {
            mt: [0; 624],
            i: 624,
        };
        r.init_genrand(19_650_218);
        let key = [seed];
        let n = 624usize;
        let (mut i, mut j) = (1usize, 0usize);
        for _ in 0..n.max(key.len()) {
            let prev = r.mt[i - 1] ^ (r.mt[i - 1] >> 30);
            r.mt[i] = (r.mt[i] ^ prev.wrapping_mul(1_664_525))
                .wrapping_add(key[j])
                .wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i >= n {
                r.mt[0] = r.mt[n - 1];
                i = 1;
            }
            if j >= key.len() {
                j = 0;
            }
        }
        for _ in 0..n - 1 {
            let prev = r.mt[i - 1] ^ (r.mt[i - 1] >> 30);
            r.mt[i] = (r.mt[i] ^ prev.wrapping_mul(1_566_083_941)).wrapping_sub(i as u32);
            i += 1;
            if i >= n {
                r.mt[0] = r.mt[n - 1];
                i = 1;
            }
        }
        r.mt[0] = 0x8000_0000;
        r
    }

    fn init_genrand(&mut self, s: u32) {
        self.mt[0] = s;
        for i in 1..624 {
            let prev = self.mt[i - 1] ^ (self.mt[i - 1] >> 30);
            self.mt[i] = 1_812_433_253u32.wrapping_mul(prev).wrapping_add(i as u32);
        }
        self.i = 624;
    }

    fn genrand(&mut self) -> u32 {
        const UPPER: u32 = 0x8000_0000;
        const LOWER: u32 = 0x7fff_ffff;
        const MATRIX: u32 = 0x9908_b0df;
        if self.i >= 624 {
            for k in 0..624 {
                let y = (self.mt[k] & UPPER) | (self.mt[(k + 1) % 624] & LOWER);
                let mag = if y & 1 == 1 { MATRIX } else { 0 };
                self.mt[k] = self.mt[(k + 397) % 624] ^ (y >> 1) ^ mag;
            }
            self.i = 0;
        }
        let mut y = self.mt[self.i];
        self.i += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^ (y >> 18)
    }

    /// `getrandbits(k)` for 1 <= k <= 32.
    pub fn getrandbits(&mut self, k: u32) -> u32 {
        self.genrand() >> (32 - k)
    }

    /// `random()`: 53 random bits in [0, 1).
    pub fn random(&mut self) -> f64 {
        let a = f64::from(self.genrand() >> 5);
        let b = f64::from(self.genrand() >> 6);
        (a * 67_108_864.0 + b) / 9_007_199_254_740_992.0
    }

    /// `randint(a, b)` (through `_randbelow` with `getrandbits`, as CPython 3).
    pub fn randint(&mut self, a: i64, b: i64) -> i64 {
        let n = (b - a + 1) as u32;
        let k = 32 - n.leading_zeros();
        loop {
            let r = self.getrandbits(k);
            if r < n {
                return a + i64::from(r);
            }
        }
    }

    /// `uniform(lo, hi)`.
    pub fn uniform(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.random()
    }
}
