// SPDX-License-Identifier: Apache-2.0
//! The facts and commands the jobs take from outside: the process list, commands with a time limit, process
//! identities and signals, and the platform's command paths. In the Python these are `mmread` and `mmread.plat`.
//!
//! Every job takes an `&dyn Outside`, so a test gives a fake. [`System`] is the real one: it calls mm-read and the
//! mm-plat backend of this system (or of MM_PLATFORM).

use mm_plat::{Plat, SignalError};
use mm_read::{LiveSpec, SystemRunner};
use regex::Regex;
use serde_json::{Map, Value};
use std::path::Path;

pub use mm_read::{FILE_READ_MAX, Proc};

use crate::error::JobError;

/// A process row with a pid and a name only (tests, fakes).
pub fn proc_named(pid: i64, comm: &str) -> Proc {
    Proc {
        pid,
        ppid: 0,
        rss_mb: 0.0,
        cpu: 0.0,
        comm: comm.to_string(),
        start_time: None,
        name_alias: None,
        alias_truncated: None,
        name_truncated: None,
    }
}

/// The only two signals the tool sends to a process it paused (`signal.SIGSTOP`, `signal.SIGCONT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sig {
    Stop,
    Cont,
}

impl Sig {
    fn rustix(self) -> rustix::process::Signal {
        match self {
            Sig::Stop => rustix::process::Signal::STOP,
            Sig::Cont => rustix::process::Signal::CONT,
        }
    }

    /// The signal number (`signal.SIGSTOP`, `signal.SIGCONT`).
    pub fn raw(self) -> i32 {
        self.rustix().as_raw()
    }
}

/// The outside world of the jobs. Each method is one `mmread` / `mmread.plat` function of the Python.
pub trait Outside: Send + Sync + std::fmt::Debug {
    /// `mmread.run(argv, timeout, env)`: (returncode, stdout); (None, "") when it cannot run or times out.
    /// `env`: variables set on top of this process's environment (`dict(os.environ, **env)`).
    fn run(&self, argv: &[String], timeout: f64, env: &[(String, String)])
    -> (Option<i32>, String);
    /// `mmread.read_ps()`: the process list, or None when ps is missing or fails (callers fail closed).
    fn read_ps(&self) -> Option<Vec<Proc>>;
    /// `mmread.live_named(procs, spec)`: the live tool runs by NAME (spec: names, suffixes, path_regexes).
    fn live_named(&self, procs: &[Proc], spec: &Map<String, Value>) -> Result<Vec<Proc>, JobError>;
    /// `mmread.read_regular(path, limit)`: at most `limit` bytes of a regular file (no link, no wait), or None.
    fn read_regular(&self, path: &Path, limit: usize) -> Option<Vec<u8>>;
    /// `plat.LSOF`.
    fn lsof(&self) -> Option<String>;
    /// `plat.USER_TEMP_ARGV`.
    fn user_temp_argv(&self) -> Option<Vec<String>>;
    /// `plat.SERVICE`: "launchd" or "systemd".
    fn service(&self) -> &'static str;
    /// `plat.PANIC_DIR`.
    fn panic_dir(&self) -> Option<String>;
    /// `plat.PS_ARGS_ARGV`.
    fn ps_args_argv(&self) -> Option<Vec<String>>;
    /// `plat.ps_lstart_argv(pid)`.
    fn ps_lstart_argv(&self, pid: i64) -> Option<Vec<String>>;
    /// Linux `plat.proc_start(pid)`: `linux:<boot id>:<start ticks>`, or None.
    fn proc_start(&self, pid: i64) -> Option<String>;
    /// Linux `plat.signal_process(pid, expected, sig)`: pin the process with a pidfd, check its birth identity,
    /// then signal it. Errors as the Python raises them (ProcessLookupError, OSError). `expected` None: the record
    /// holds no text, so no identity can match it.
    fn pidfd_signal(&self, pid: i64, expected: Option<&str>, sig: Sig) -> Result<(), JobError>;
    /// `os.kill(pid, sig)`; `None` is signal 0 (an existence check).
    fn kill(&self, pid: i64, sig: Option<Sig>) -> Result<(), JobError>;
    /// `mmread.boot_time()`.
    fn boot_time(&self) -> Option<f64>;
    /// `mmdrill.total_mb()`: the machine's memory in MB (0 when unknown).
    fn total_mb(&self) -> f64;
    /// `mmread.memory_sample(now)[0]`: the fast sample (free_pct, swap_used_mb, comp_mb, ...).
    fn memory_sample(&self, now: f64) -> Map<String, Value>;
    /// `os.getpid()`.
    fn getpid(&self) -> i64 {
        i64::from(std::process::id())
    }
    /// `subprocess.run(argv, capture_output=True, text=True, errors="surrogateescape", timeout=timeout,
    /// stdin=DEVNULL)` (the hygiene in-use check: lsof). Every implementation must capture both stdout and stderr.
    fn run_full(&self, argv: &[String], timeout: f64) -> Ran;
}

/// The outcome of [`Outside::run_full`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ran {
    /// The command ended: its exit code (minus the signal that ended it), stdout and stderr (bytes that are not
    /// UTF-8 replaced).
    Done {
        rc: i32,
        stdout: String,
        stderr: String,
    },
    /// The time limit came first (Python's TimeoutExpired).
    Timeout,
    /// It could not start: the Python OSError class name.
    Spawn(String),
}

/// The real outside world: mm-read and the mm-plat backend.
#[derive(Debug, Clone, Copy, Default)]
pub struct System;

/// The shared real outside world.
pub static SYSTEM: System = System;

fn plat() -> &'static dyn Plat {
    mm_read::plat()
}

/// A JobError from mm-plat's OSError value.
pub fn from_os(e: &mm_plat::OsError) -> JobError {
    JobError {
        class: e.class.to_string(),
        msg: e.to_string(),
        repr: e.py_repr(),
    }
}

/// The key of a live-tool spec that stands for a profile `live_tools` of the wrong shape (R4 B7: a truthy value
/// that is not a table, where Python's `spec.get` raises): its value is the reason. [`live_texts`] (so every
/// live-tool check) refuses such a spec, so it is never an empty guard; the cache trim's `--live` carries it too.
pub const LIVE_INVALID: &str = "__invalid__";

/// One list of a live-tool spec (`names`, `suffixes`, `path_regexes`): a missing key is an empty list; a value
/// that is not a JSON array, or a member that is not a string, is an error (R4 B1). Python's `set(7)` raises too;
/// the port also refuses `"abc"` and `[7]`, so a malformed guard never turns into an empty one that lets a delete
/// or a trim pass.
pub fn live_texts(spec: &Map<String, Value>, key: &str) -> Result<Vec<String>, String> {
    if let Some(why) = spec.get(LIVE_INVALID) {
        return Err(format!("live_tools: {}", mm_base::py::str_of(why)));
    }
    match spec.get(key) {
        None => Ok(Vec::new()),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("live_tools.{key}: a member is not a string"))
            })
            .collect(),
        Some(_) => Err(format!("live_tools.{key}: not a list of strings")),
    }
}

/// `mmread.LiveSpec` from the profile's dict (names, suffixes, path_regexes); a malformed list (see
/// [`live_texts`]) is a TypeError and a pattern the regex syntax refuses is an error (Python's re.error).
pub fn live_spec(spec: &Map<String, Value>) -> Result<LiveSpec, JobError> {
    let strs = |key: &str| live_texts(spec, key).map_err(|e| JobError::new("TypeError", e));
    let mut path_regexes = Vec::new();
    for r in strs("path_regexes")? {
        path_regexes
            .push(Regex::new(&r).map_err(|e| JobError::new("PatternError", e.to_string()))?);
    }
    Ok(LiveSpec {
        names: strs("names")?,
        suffixes: strs("suffixes")?,
        path_regexes,
    })
}

/// Python `text=True` decoding: universal newlines (`\r\n` and `\r` become `\n`).
pub fn universal_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

impl Outside for System {
    fn run(
        &self,
        argv: &[String],
        timeout: f64,
        env: &[(String, String)],
    ) -> (Option<i32>, String) {
        // the child's environment: this process's as it is (no std::env::vars, which panics on a name or value
        // that is not UTF-8; R4 B6), mm-base's overrides (PORT.md, Environment), then `env` (dict(os.environ,
        // **env))
        mm_read::run_overlay(argv, timeout, env)
    }

    fn read_ps(&self) -> Option<Vec<Proc>> {
        mm_read::read_ps(plat(), &SystemRunner)
    }

    fn live_named(&self, procs: &[Proc], spec: &Map<String, Value>) -> Result<Vec<Proc>, JobError> {
        Ok(mm_read::live_named(procs, &live_spec(spec)?))
    }

    fn read_regular(&self, path: &Path, limit: usize) -> Option<Vec<u8>> {
        mm_read::read_regular(path, limit)
    }

    fn lsof(&self) -> Option<String> {
        plat().lsof()
    }

    fn user_temp_argv(&self) -> Option<Vec<String>> {
        plat().user_temp_argv()
    }

    fn service(&self) -> &'static str {
        plat().service()
    }

    fn panic_dir(&self) -> Option<String> {
        plat().panic_dir().map(str::to_string)
    }

    fn ps_args_argv(&self) -> Option<Vec<String>> {
        plat().ps_args_argv()
    }

    fn ps_lstart_argv(&self, pid: i64) -> Option<Vec<String>> {
        plat().ps_lstart_argv(pid)
    }

    fn proc_start(&self, pid: i64) -> Option<String> {
        plat().proc_start(pid)
    }

    fn pidfd_signal(&self, pid: i64, expected: Option<&str>, sig: Sig) -> Result<(), JobError> {
        // a record that holds no text matches no identity ("" is never a birth identity)
        match plat().signal_process(pid, expected.unwrap_or(""), sig.raw()) {
            Ok(()) => Ok(()),
            Err(SignalError::NotPermitted) => Err(JobError::value_error(
                "only pause and resume signals are permitted",
            )),
            Err(SignalError::Os(e)) => Err(from_os(&e)),
        }
    }

    fn kill(&self, pid: i64, sig: Option<Sig>) -> Result<(), JobError> {
        let raw = i32::try_from(pid).map_err(|_| {
            JobError::new("OverflowError", "signed integer is greater than maximum")
        })?;
        let Some(p) = rustix::process::Pid::from_raw(raw).filter(|_| raw > 0) else {
            // pid 0 or below names a process group: no signal is ever sent to one. Signal 0 (the existence check
            // that keeps a record) succeeds there in the Python too.
            return match sig {
                None => Ok(()),
                Some(_) => Err(JobError::new(
                    "ProcessLookupError",
                    "[Errno 3] No such process",
                )),
            };
        };
        let r = match sig {
            Some(sg) => rustix::process::kill_process(p, sg.rustix()),
            None => rustix::process::test_kill_process(p),
        };
        r.map_err(|e| JobError::os(&std::io::Error::from(e), None))
    }

    fn boot_time(&self) -> Option<f64> {
        plat().boot_time()
    }

    fn total_mb(&self) -> f64 {
        let p = plat();
        if p.service() == "systemd" {
            return p.machine_facts().ram_mb.map_or(0.0, |m| m as f64);
        }
        p.sysctl_int("hw.memsize").map_or(0.0, |m| m as f64) / 1_048_576.0
    }

    fn memory_sample(&self, now: f64) -> Map<String, Value> {
        let t = serde_json::Number::from_f64(now).map_or(Value::Null, Value::Number);
        mm_read::memory_sample(plat(), t, None).0
    }

    fn run_full(&self, argv: &[String], timeout: f64) -> Ran {
        // stdin: an empty input, closed at once (Python's DEVNULL: the command reads end of file)
        match mm_read::run_capture(argv, timeout, None, Some(&[])) {
            mm_read::Captured::Done { rc, stdout, stderr } => Ran::Done {
                rc,
                stdout: String::from_utf8_lossy(&stdout).into_owned(),
                stderr: String::from_utf8_lossy(&stderr).into_owned(),
            },
            mm_read::Captured::Timeout => Ran::Timeout,
            mm_read::Captured::Spawn(e) => Ran::Spawn(crate::error::os_class(&e).to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn s(x: &str) -> String {
        x.to_string()
    }
    use serde_json::json;

    #[test]
    fn live_spec_refuses_a_malformed_list() {
        for bad in [
            json!({"names": 7}),
            json!({"suffixes": "abc"}),
            json!({"path_regexes": null}),
            json!({"names": ["go", 7]}),
        ] {
            let Value::Object(spec) = bad else { panic!() };
            let e = live_spec(&spec).unwrap_err();
            assert_eq!(e.class, "TypeError", "{spec:?}");
        }
        let Value::Object(marked) = json!({LIVE_INVALID: "not a table", "names": ["go"]}) else {
            panic!()
        };
        let e = live_spec(&marked).unwrap_err();
        assert_eq!(
            (e.class.as_str(), e.msg.as_str()),
            ("TypeError", "live_tools: not a table")
        );
        let Value::Object(empty) = json!({}) else {
            panic!()
        };
        assert!(live_spec(&empty).unwrap().names.is_empty());
    }

    #[test]
    fn live() {
        let spec = json!({"names": ["go"], "suffixes": [".test"], "path_regexes": []});
        let Value::Object(spec) = spec else { panic!() };
        let procs = vec![
            proc_named(1, "/usr/local/go/bin/go"),
            proc_named(2, "/tmp/x.test"),
            proc_named(3, "/bin/gopher"),
        ];
        let got: Vec<i64> = SYSTEM
            .live_named(&procs, &spec)
            .unwrap()
            .iter()
            .map(|p| p.pid)
            .collect();
        assert_eq!(got, vec![1, 2]);
    }

    #[test]
    fn run_timeout_and_rc() {
        let (rc, out) = SYSTEM.run(
            &[s("/bin/sh"), s("-c"), s("printf 'a\\r\\nb'; exit 3")],
            10.0,
            &[],
        );
        assert_eq!((rc, out.as_str()), (Some(3), "a\nb"));
        let t = Instant::now();
        let (rc, out) = SYSTEM.run(&[s("/bin/sleep"), s("5")], 0.2, &[]);
        assert_eq!((rc, out.as_str()), (None, ""));
        assert!(t.elapsed() < Duration::from_secs(3));
        assert_eq!(
            SYSTEM.run(&[s("/nonexistent/x")], 1.0, &[]),
            (None, String::new())
        );
    }
}
