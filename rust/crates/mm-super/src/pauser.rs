// SPDX-License-Identifier: Apache-2.0
//! `mmsuper.Pauser`: at a critical RED, SIGSTOP the newest queue call's process tree; SIGCONT it after a long calm
//! (GREEN or STEADY), or at once when pausing is turned off.
//!
//! The pids come from the processes that have the newest call's slot file open (lsof), never from its label text,
//! which agents can write (rule 47): each opener whose argument list runs the queue's launcher is paused with its
//! descendants; any other opener is never paused, and the result names it (the PAUSE_REFUSED alert). Only pids it
//! stopped itself: each pid and its start time go into state/paused.json BEFORE its SIGSTOP (mmrecover).

use std::collections::{HashMap, HashSet};
use std::os::fd::AsRawFd;
use std::sync::Arc;

use mm_base::{MmError, py};
use serde_json::Value;

use crate::deps::{Host, Obj, Proc, QueueAdapter, Recovery};
use crate::files::exc_name;
use crate::pure::{f_of, int_of};

/// What one pause attempt did (Python's `out` dict).
#[derive(Debug, Clone, PartialEq)]
pub struct PauseResult {
    /// The newest busy entry.
    pub busy: Obj,
    /// Its slot file.
    pub slot: String,
    pub paused: Vec<i64>,
    /// Write-access opener pids not paused.
    pub refused: Vec<i64>,
    /// Why the pause was refused without such a pid, or None.
    pub failed: Option<String>,
    /// The slot path when it is not a regular file (then lsof never runs on it).
    pub not_a_file: Option<String>,
}

/// The pause.
#[derive(Clone)]
pub struct Pauser {
    host: Arc<dyn Host>,
    rec: Arc<dyn Recovery>,
}

impl std::fmt::Debug for Pauser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pauser")
    }
}

/// The pinned slot's identity (st_dev, st_ino).
type Pinned = (u64, u64);

fn ident(m: &std::fs::Metadata) -> Pinned {
    use std::os::unix::fs::MetadataExt;
    (m.dev(), m.ino())
}

fn opt_text(v: Option<String>) -> Value {
    v.map_or(Value::Null, Value::String)
}

impl Pauser {
    pub fn new(host: Arc<dyn Host>, rec: Arc<dyn Recovery>) -> Self {
        Self { host, rec }
    }

    /// The pause record (`mmrecover.read_paused()`); empty: nothing paused. Err: the record cannot be read (the
    /// Python raises in the tick: no new pause).
    pub fn st(&self) -> Result<Obj, MmError> {
        self.rec.read_paused()
    }

    fn start_time(&self, pid: i64) -> Value {
        opt_text(self.rec.start_time(pid))
    }

    fn systemd(&self) -> bool {
        self.host.service().as_deref() == Some("systemd")
    }

    /// None when there is nothing to pause; else what the attempt did (see [`PauseResult`]). Candidates are the
    /// processes that have the slot file open with write access; a read-only opener is never paused and never named.
    pub fn pause(
        &self,
        busy: &[Value],
        queue: &dyn QueueAdapter,
        lsof_timeout: f64,
    ) -> Result<Option<PauseResult>, MmError> {
        let Some(newest) = newest_busy(busy) else {
            return Ok(None);
        };
        if !self.st()?.is_empty() {
            return Ok(None);
        }
        let slot_name = newest.get("slot").map_or_else(String::new, py::str_of);
        let slot = queue.slot_file(&slot_name).to_string_lossy().into_owned();
        let mut out = PauseResult {
            busy: newest.clone(),
            slot: slot.clone(),
            paused: Vec::new(),
            refused: Vec::new(),
            failed: None,
            not_a_file: None,
        };
        let slot_stat = match std::fs::symlink_metadata(&slot) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Some(out)),
            Err(e) => {
                out.failed = Some(format!("lstat failed ({})", exc_name(&e)));
                return Ok(Some(out));
            }
        };
        if !slot_stat.file_type().is_file() {
            out.not_a_file = Some(slot);
            return Ok(Some(out));
        }
        if !self.systemd() {
            return self
                .pause_slot(queue, lsof_timeout, out, &slot, None)
                .map(Some);
        }
        use rustix::fs::{Mode, OFlags};
        let fd = match rustix::fs::open(
            slot.as_str(),
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(e) => {
                out.failed = Some(format!(
                    "slot open failed ({})",
                    exc_name(&std::io::Error::from(e))
                ));
                return Ok(Some(out));
            }
        };
        let pinned = match rustix::fs::fstat(&fd) {
            Ok(st) => st,
            Err(e) => {
                out.failed = Some(format!(
                    "slot open failed ({})",
                    exc_name(&std::io::Error::from(e))
                ));
                return Ok(Some(out));
            }
        };
        #[allow(clippy::useless_conversion, clippy::unnecessary_cast)]
        let pin: Pinned = (pinned.st_dev as u64, pinned.st_ino as u64);
        if !rustix::fs::FileType::from_raw_mode(pinned.st_mode).is_file()
            || pin != ident(&slot_stat)
        {
            out.failed = Some("slot changed before opener verification".into());
            return Ok(Some(out));
        }
        // lsof resolves this descriptor in our process, not a mutable queue pathname (kept open until the end)
        let query = format!("/proc/{}/fd/{}", std::process::id(), fd.as_raw_fd());
        let r = self.pause_slot(queue, lsof_timeout, out, &query, Some(pin));
        drop(fd);
        r.map(Some)
    }

    fn pause_slot(
        &self,
        queue: &dyn QueueAdapter,
        lsof_timeout: f64,
        mut out: PauseResult,
        query: &str,
        pinned: Option<Pinned>,
    ) -> Result<PauseResult, MmError> {
        let slot = out.slot.clone();
        let Some(openers) = self.host.file_writers(query, lsof_timeout) else {
            out.failed = Some("lsof failed".into());
            return Ok(out);
        };
        if openers.is_empty() {
            if self.host.flock_held(std::path::Path::new(&slot)) {
                out.failed = Some(
                    "it is locked but no process has it open for writing (a read-only lock; lsof cannot show its \
                     holder)"
                        .into(),
                );
            }
            return Ok(out);
        }
        let systemd = self.systemd();
        let births: HashMap<i64, Value> =
            openers.iter().map(|&p| (p, self.start_time(p))).collect();
        let birth = |pid: i64| births.get(&pid).cloned().unwrap_or(Value::Null);
        let launcher0 = queue.launcher().first().cloned().unwrap_or_default();
        let mut launchers: Vec<i64> = Vec::new();
        for &pid in &openers {
            if !py::truthy(&birth(pid)) {
                continue;
            }
            if systemd && !self.host.proc_interpreter(pid, &launcher0) {
                continue;
            }
            let argv = self.host.proc_argv(pid);
            let host = Arc::clone(&self.host);
            let cwd = move || host.proc_cwd(pid, lsof_timeout);
            if !queue.runs_launcher(argv.as_deref(), &cwd) {
                continue;
            }
            if self.start_time(pid) == birth(pid) {
                launchers.push(pid);
            }
        }
        if let Some(pin) = pinned
            && !launchers.is_empty()
        {
            let Some(current) = self.host.file_writers(query, lsof_timeout) else {
                out.failed = Some("lsof recheck failed".into());
                return Ok(out);
            };
            // a replacement launcher must prove it holds this pinned file while its captured birth is current
            launchers.retain(|&pid| current.contains(&pid) && self.start_time(pid) == birth(pid));
            match std::fs::symlink_metadata(&slot) {
                Err(_) => {
                    out.failed = Some("slot disappeared during opener verification".into());
                    return Ok(out);
                }
                Ok(m) if ident(&m) != pin => {
                    out.failed = Some("slot changed during opener verification".into());
                    return Ok(out);
                }
                Ok(_) => {}
            }
        }
        // this moment's process tree, never an older reading
        let procs: Option<Vec<Proc>> = if launchers.is_empty() {
            Some(Vec::new())
        } else {
            self.host.read_ps()
        };
        let Some(procs) = procs else {
            out.failed = Some("ps failed".into());
            let l: HashSet<i64> = launchers.iter().copied().collect();
            let mut r: Vec<i64> = openers.iter().copied().filter(|p| !l.contains(p)).collect();
            r.sort_unstable();
            r.dedup();
            out.refused = r;
            return Ok(out);
        };
        let mut tree: Vec<i64> = Vec::new();
        let mut seen: HashSet<i64> = HashSet::new();
        let snapshot: HashMap<i64, &Proc> = procs
            .iter()
            .filter_map(|p| int_of(p.get("pid")).map(|pid| (pid, p)))
            .collect();
        for &pid in &launchers {
            if self.start_time(pid) != birth(pid) {
                continue;
            }
            for d in self.host.descendants(&procs, pid) {
                if seen.insert(d) {
                    tree.push(d);
                }
            }
        }
        out.refused = openers
            .iter()
            .copied()
            .filter(|p| !seen.contains(p))
            .collect();
        let mut plan = Obj::new();
        for &pid in &tree {
            let st = if systemd {
                snapshot
                    .get(&pid)
                    .and_then(|p| p.get("start_time"))
                    .cloned()
                    .unwrap_or(Value::Null)
            } else {
                self.start_time(pid)
            };
            if births.contains_key(&pid) && st != birth(pid) {
                continue;
            }
            if py::truthy(&st) {
                plan.insert(pid.to_string(), st);
            }
        }
        if plan.is_empty() {
            return Ok(out);
        }
        let added = self.rec.add_paused(&plan);
        if let Some(problem) = crate::deps::paused_problem(&added.map(|()| Obj::new()))? {
            // state/paused.json cannot be used: no record, so no pid is stopped
            out.failed = Some(format!("{problem}; no pause while it cannot be used"));
            return Ok(out);
        }
        let mut failed: Vec<String> = Vec::new();
        for (pid, expected) in &plan {
            let n: i64 = pid.parse().unwrap_or(0);
            if self.rec.stop_process(n, expected).is_err() {
                failed.push(pid.clone());
            }
        }
        if !failed.is_empty() {
            self.rec.drop_paused(&failed)?;
        }
        let mut paused: Vec<i64> = plan
            .keys()
            .filter(|p| !failed.contains(p))
            .filter_map(|p| p.parse().ok())
            .collect();
        paused.sort_unstable();
        out.paused = paused;
        Ok(out)
    }

    /// Continue every recorded pid (`mmrecover.resume_paused(why)`); the pids continued.
    pub fn resume(&self, why: &str) -> Result<Vec<i64>, MmError> {
        self.rec.resume_paused(why, None, None)
    }
}

/// `max(busy, key=lambda b: b["since"])` over entries with a truthy since (the first of the largest).
pub fn newest_busy(busy: &[Value]) -> Option<&Obj> {
    let mut best: Option<(&Obj, f64)> = None;
    for b in busy.iter().filter_map(Value::as_object) {
        let Some(s) = f_of(b.get("since")).filter(|_| b.get("since").is_some_and(py::truthy))
        else {
            continue;
        };
        if best.is_none_or(|(_, x)| s > x) {
            best = Some((b, s));
        }
    }
    best.map(|(b, _)| b)
}
