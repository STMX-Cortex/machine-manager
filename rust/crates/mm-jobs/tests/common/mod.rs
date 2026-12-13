// SPDX-License-Identifier: Apache-2.0
//! Shared test helpers: a temporary folder, fixture trees with ages, and a fake outside world.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use mm_jobs::JobError;
use mm_jobs::outside::{Outside, Proc, SYSTEM, Sig};
use serde_json::{Map, Value};

/// A temporary folder removed on drop (only what the test made).
#[derive(Debug)]
pub struct Tmp {
    pub path: PathBuf,
}

impl Tmp {
    pub fn new(tag: &str) -> Tmp {
        let base = std::env::temp_dir();
        for i in 0..1000u32 {
            let p = base.join(format!("mm-c8-{tag}-{}-{i}", std::process::id()));
            if std::fs::create_dir(&p).is_ok() {
                return Tmp { path: p };
            }
        }
        panic!("no temporary folder");
    }

    pub fn s(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }

    pub fn join(&self, rel: &str) -> String {
        self.path.join(rel).to_string_lossy().into_owned()
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Set the times of a path without following a link.
pub fn set_mtime(p: &Path, when: f64) {
    let sec = when.floor();
    let ts = rustix::fs::Timespec {
        tv_sec: sec as i64,
        tv_nsec: ((when - sec) * 1e9) as _,
    };
    let times = rustix::fs::Timestamps {
        last_access: ts,
        last_modification: ts,
    };
    rustix::fs::utimensat(
        rustix::fs::CWD,
        p,
        &times,
        rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
    )
    .unwrap();
}

/// Build a fixture tree: `["d", rel, age_days]`, `["f", rel, age_days, size, text?]`, `["l", rel, target]`.
/// Links are made after the files; times last, deepest first.
pub fn build(t: &Path, tree: &[Value], now: f64) {
    let mut links = Vec::new();
    for e in tree {
        let a = e.as_array().unwrap();
        let kind = a[0].as_str().unwrap();
        let p = t.join(a[1].as_str().unwrap());
        match kind {
            "d" => std::fs::create_dir_all(&p).unwrap(),
            "f" => {
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                let body = match a.get(4) {
                    Some(Value::String(s)) => s.clone(),
                    _ => "x".repeat(a[3].as_u64().unwrap() as usize),
                };
                std::fs::write(&p, body).unwrap();
            }
            "l" => links.push((p, a[2].as_str().unwrap().to_string())),
            _ => panic!("kind {kind}"),
        }
    }
    for (p, target) in links {
        std::os::unix::fs::symlink(target, p).unwrap();
    }
    let mut timed: Vec<&Vec<Value>> = tree
        .iter()
        .map(|e| e.as_array().unwrap())
        .filter(|a| matches!(a[0].as_str(), Some("d" | "f")))
        .collect();
    timed.sort_by_key(|a| std::cmp::Reverse(a[1].as_str().unwrap().matches('/').count()));
    for a in timed {
        let when = now - a[2].as_f64().unwrap() * 86400.0;
        set_mtime(&t.join(a[1].as_str().unwrap()), when);
    }
}

/// Every path under t (relative, sorted), links listed but not entered (Python `os.walk`).
pub fn left(t: &Path) -> Vec<String> {
    fn walk(root: &Path, d: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(d).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            out.push(p.strip_prefix(root).unwrap().to_string_lossy().into_owned());
            if std::fs::symlink_metadata(&p).unwrap().is_dir() {
                walk(root, &p, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(t, t, &mut out);
    out.sort();
    out
}

/// Text with the temporary folder (and its real path) as `{T}`.
pub fn norm(text: &str, t: &Path) -> String {
    let real = std::fs::canonicalize(t)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    text.replace(&real, "{T}")
        .replace(&*t.to_string_lossy(), "{T}")
}

/// The real outside world with a fake lsof, fake process identities and recorded signals.
#[derive(Debug, Default)]
pub struct Fake {
    pub lsof: Option<String>,
    /// (pid, start time) of the processes this fake knows; None for the others (they are "gone").
    pub starts: Mutex<Vec<(i64, String)>>,
    /// Every signal asked for: (pid, Some(sig) or None for signal 0).
    pub signals: Mutex<Vec<(i64, Option<Sig>)>>,
    /// kill(pid, ...) fails for these pids with this errno (as the Python test's fake os.kill).
    pub kill_errors: Mutex<Vec<(i64, i32)>>,
    pub service: Option<&'static str>,
    pub pid: Option<i64>,
    /// Variables added to every command this fake runs.
    pub env: Vec<(String, String)>,
}

impl Outside for Fake {
    fn run(
        &self,
        argv: &[String],
        timeout: f64,
        env: &[(String, String)],
    ) -> (Option<i32>, String) {
        let mut all = self.env.clone();
        all.extend(env.iter().cloned());
        SYSTEM.run(argv, timeout, &all)
    }
    fn run_full(&self, argv: &[String], timeout: f64) -> mm_jobs::outside::Ran {
        SYSTEM.run_full(argv, timeout)
    }
    fn read_ps(&self) -> Option<Vec<Proc>> {
        Some(Vec::new())
    }
    fn live_named(&self, procs: &[Proc], spec: &Map<String, Value>) -> Result<Vec<Proc>, JobError> {
        SYSTEM.live_named(procs, spec)
    }
    fn read_regular(&self, path: &Path, limit: usize) -> Option<Vec<u8>> {
        SYSTEM.read_regular(path, limit)
    }
    fn lsof(&self) -> Option<String> {
        self.lsof.clone()
    }
    fn user_temp_argv(&self) -> Option<Vec<String>> {
        None
    }
    fn service(&self) -> &'static str {
        self.service.unwrap_or("launchd")
    }
    fn panic_dir(&self) -> Option<String> {
        None
    }
    fn ps_args_argv(&self) -> Option<Vec<String>> {
        SYSTEM.ps_args_argv()
    }
    fn ps_lstart_argv(&self, pid: i64) -> Option<Vec<String>> {
        // a known pid: `echo <start>` (ps prints its start time); else a command that fails (ps finds no pid)
        Some(match self.proc_start(pid) {
            Some(s) => vec!["/bin/echo".into(), s],
            None => vec!["/usr/bin/false".into()],
        })
    }
    fn proc_start(&self, pid: i64) -> Option<String> {
        self.starts
            .lock()
            .unwrap()
            .iter()
            .find(|(p, _)| *p == pid)
            .map(|(_, s)| s.clone())
    }
    fn pidfd_signal(&self, pid: i64, expected: Option<&str>, sig: Sig) -> Result<(), JobError> {
        match self.proc_start(pid) {
            None => Err(JobError::new(
                "ProcessLookupError",
                "[Errno 3] No such process",
            )),
            Some(c) if Some(c.as_str()) != expected => Err(JobError::new(
                "ProcessLookupError",
                "process identity changed",
            )),
            Some(_) => self.kill(pid, Some(sig)),
        }
    }
    fn kill(&self, pid: i64, sig: Option<Sig>) -> Result<(), JobError> {
        self.signals.lock().unwrap().push((pid, sig));
        if let Some((_, n)) = self
            .kill_errors
            .lock()
            .unwrap()
            .iter()
            .find(|(p, _)| *p == pid)
        {
            return Err(JobError::os(&std::io::Error::from_raw_os_error(*n), None));
        }
        Ok(())
    }
    fn boot_time(&self) -> Option<f64> {
        Some(1000.0)
    }
    fn total_mb(&self) -> f64 {
        16384.0
    }
    fn memory_sample(&self, now: f64) -> Map<String, Value> {
        SYSTEM.memory_sample(now)
    }
    fn getpid(&self) -> i64 {
        self.pid.unwrap_or_else(|| i64::from(std::process::id()))
    }
}

/// A fake on the systemd path (process identities through proc_start and the pidfd signal).
pub fn fake_systemd() -> Fake {
    Fake {
        service: Some("systemd"),
        ..Fake::default()
    }
}
