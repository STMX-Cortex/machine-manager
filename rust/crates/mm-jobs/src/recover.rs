// SPDX-License-Identifier: Apache-2.0
//! `core/mmrecover.py`: the paused-process record, unclean starts and the crash-loop guard, safe mode, the machine
//! reboot facts, the watchdog's stamp and the outside dead-man ping.
//!
//! Files in the data folder:
//!   state/paused.json    {pid: start time} of every process the pause stopped; written BEFORE the SIGSTOP
//!   state/run.json       {pid, started, clean}: clean is set only when a run ends by itself
//!   state/starts.json    the times of unclean starts (for the crash-loop guard)
//!   safe.json            safe mode: {safe, since, reason, slot_write}
//!   state/boot.json      the boot time, the last tick, state and slots, the panic report names
//!   state/watchdog.stamp the watchdog's last run (its time as text)
//!   state/recovery.log   one line per recovery step
//! The tool never reboots the machine and never signals a process it did not pause itself: only SIGSTOP and
//! SIGCONT exist here ([`Sig`]), and each signal follows a check of the process's birth identity.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mm_base::fs::{self, LOG_MAX_BYTES, Locked};
use mm_base::pyjson;
use mm_base::{Settings, paths, profile, py, settings, text, time};
use mm_decide::CrashLoop;
use regex::Regex;
use serde_json::{Map, Number, Value};

use crate::error::JobError;
use crate::outside::{Outside, Sig};

fn state(name: &str) -> Result<PathBuf, JobError> {
    Ok(paths::path(&["state", name])?)
}

fn write(p: &Path, text: &str) -> Result<(), JobError> {
    fs::write_atomic(p, text).map_err(|e| JobError::os(&e, Some(&p.to_string_lossy())))
}

/// `mmrecover.log(line, now)`: one masked line in state/recovery.log.
pub fn log(line: &str, now: Option<f64>) -> Result<(), JobError> {
    let p = state("recovery.log")?;
    let body = text::mask(&format!("{} {line}", time::now_local(now)));
    fs::append_line(&p, &body, LOG_MAX_BYTES)
        .map_err(|e| JobError::os(&e, Some(&p.to_string_lossy())))
}

// ------------------------------------------------------------------------------------------- paused processes

/// `mmrecover.paused_file()`.
pub fn paused_file() -> Result<PathBuf, JobError> {
    state("paused.json")
}

fn lock() -> Result<Locked, JobError> {
    let p = state("paused.lock")?;
    Locked::new(&p).map_err(|e| JobError::os(&e, None))
}

/// `mmrecover.start_time(pid)`: the birth identity (Linux boot id plus start ticks, macOS `ps -o lstart=`), or
/// None when unreadable or gone.
pub fn start_time(out: &dyn Outside, pid: i64) -> Option<String> {
    if out.service() == "systemd" {
        return out.proc_start(pid);
    }
    let argv = out.ps_lstart_argv(pid)?;
    let (rc, o) = out.run(&argv, 5.0, &[]);
    if rc != Some(0) {
        return None;
    }
    let t = py::strip(&o, None);
    (!t.is_empty()).then(|| t.to_string())
}

/// A control file's JSON (JSON RULE, COMMON.md): None when the file is missing; an error when it exists but cannot
/// be read or is not JSON, so that no automatic action runs on a record it cannot see whole.
pub fn read_control(p: &Path) -> Result<Option<Value>, JobError> {
    let bytes = match std::fs::read(p) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(JobError::os(&e, Some(&p.to_string_lossy()))),
    };
    let text = String::from_utf8(bytes).map_err(|_| {
        JobError::from(mm_base::MmError::new(
            "E_JSON",
            format!("{} is not UTF-8", p.to_string_lossy()),
            "look at the file; the tool does not act on it",
        ))
    })?;
    Ok(Some(pyjson::loads(&text)?))
}

/// The JobError class of [`read_paused`]'s error state (Python's `PausedBroken`): state/paused.json exists but
/// cannot be used. Its `msg` is the problem text. It names no pid, yet it is "maybe paused": no new pause starts,
/// nothing is signalled from it, and the file is never written over.
pub const PAUSED_BROKEN: &str = "PausedBroken";

/// `mmrecover.PID_MAX`: a larger pid cannot exist; a record with one is broken.
pub const PID_MAX: i64 = 2_147_483_647;

/// `mmrecover.PID_KEY`: `[1-9][0-9]{0,9}` and nothing else (ASCII digits only).
fn pid_key_ok(k: &str) -> bool {
    let b = k.as_bytes();
    (1..=10).contains(&b.len())
        && b.first().is_some_and(|c| (b'1'..=b'9').contains(c))
        && b.iter().all(u8::is_ascii_digit)
        && k.parse::<i64>().is_ok_and(|n| n <= PID_MAX)
}

/// `mmrecover.paused_problem(d)` for a [`read_paused`] result: the problem text of the error state, or None.
pub fn paused_problem(r: &Result<Map<String, Value>, JobError>) -> Option<&str> {
    match r {
        Err(e) if e.class == PAUSED_BROKEN => Some(&e.msg),
        _ => None,
    }
}

/// `mmrecover.paused_broken_alert(problem)`: (text, command) of the PAUSED_FILE_BROKEN alert (the supervisor's key
/// and the watchdog's WD:paused-file).
pub fn paused_broken_alert(problem: &str) -> (String, String) {
    (
        format!(
            "{problem}; no new pause, and no pid is continued from it: processes it listed may still be stopped; \
             inspect the file, continue them by hand (kill -CONT PID), then remove it"
        ),
        "mm explain PAUSED_FILE_BROKEN".to_string(),
    )
}

/// `mmrecover.read_paused()`: {pid text: start time} of every process the pause stopped; {} when the file is
/// missing. Anything else that is not an object of pid -> start-time text (a read error, a dangling link, invalid
/// JSON, not an object, a key that is not a pid in 1..2**31-1, a value that is not a non-empty text) is the error
/// state [`PAUSED_BROKEN`] with its problem (fail closed: "maybe paused", never "nothing paused"). Other errors (no
/// data folder) are what the Python lets go up.
pub fn read_paused() -> Result<Map<String, Value>, JobError> {
    let f = paused_file()?;
    let broken = |p: &str| -> Result<Map<String, Value>, JobError> {
        Err(JobError::new(
            PAUSED_BROKEN,
            format!("state/paused.json: {p}"),
        ))
    };
    let bytes = match std::fs::read(&f) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return if std::fs::symlink_metadata(&f).is_ok() {
                broken("a dangling link")
            } else {
                Ok(Map::new())
            };
        }
        Err(e) => return broken(&format!("cannot be read ({})", crate::error::os_class(&e))),
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return broken("cannot be read (UnicodeDecodeError)");
    };
    let d = match pyjson::loads(&text) {
        Ok(Value::Object(d)) => d,
        Ok(_) => return broken("not a JSON object"),
        Err(e) => {
            return broken(&format!(
                "cannot be read ({})",
                settings::json_error_class(&e)
            ));
        }
    };
    for (k, v) in &d {
        if !pid_key_ok(k) || !matches!(v, Value::String(t) if !t.is_empty()) {
            return broken("an entry is not pid -> start time");
        }
    }
    Ok(d)
}

/// `mmrecover.signal_process(pid, expected, sig)`: the signal only when the process's birth identity still is
/// `expected` (ProcessLookupError "process identity changed" otherwise). Linux pins the process with a pidfd first.
/// macOS has no such pin (R3b S4, an exception inherited from the Python): the birth check (`ps -o lstart=`) is
/// the last step before the signal, with nothing between them, so the window for a pid reused in between is the
/// smallest this platform allows; the birth check and the signal are not atomic.
pub fn signal_process(
    out: &dyn Outside,
    pid: i64,
    expected: &Value,
    sig: Sig,
) -> Result<(), JobError> {
    if out.service() == "systemd" {
        return out.pidfd_signal(pid, expected.as_str(), sig);
    }
    // the re-check right before the signal: nothing may run between it and `kill`
    let same = matches!((start_time(out, pid), expected), (Some(c), Value::String(e)) if &c == e);
    if !same {
        return Err(JobError::new(
            "ProcessLookupError",
            "process identity changed",
        ));
    }
    out.kill(pid, Some(sig))
}

/// `mmrecover.add_paused(entries)`: record {pid: start time} BEFORE the pids are stopped, so a crash after the
/// SIGSTOP never loses them. When state/paused.json cannot be used, nothing is written (the broken file is kept as
/// it is), the refusal is logged, and the error is [`PAUSED_BROKEN`] with the problem (Python returns the problem):
/// the caller must not stop any pid.
pub fn add_paused(entries: &Map<String, Value>) -> Result<(), JobError> {
    let _l = lock()?;
    let r = read_paused();
    if let Some(problem) = paused_problem(&r) {
        log(
            &format!("PAUSE refused: {problem}; the file is kept, no pid stopped"),
            None,
        )?;
        return Err(JobError::new(PAUSED_BROKEN, problem));
    }
    let mut d = r?;
    for (k, v) in entries {
        d.insert(k.clone(), v.clone());
    }
    write(&paused_file()?, &pyjson::dumps_sorted(&Value::Object(d)))
}

/// `mmrecover.drop_paused(pids)`.
pub fn drop_paused(pids: &[String]) -> Result<(), JobError> {
    let _l = lock()?;
    let r = read_paused();
    if let Some(problem) = paused_problem(&r) {
        // never write over a broken record
        log(
            &format!("PAUSE record not updated: {problem}; the file is kept"),
            None,
        )?;
        return Ok(());
    }
    let mut d = r?;
    for p in pids {
        d.shift_remove(p);
    }
    write(&paused_file()?, &pyjson::dumps_sorted(&Value::Object(d)))
}

fn int_key(p: &str) -> Result<i64, JobError> {
    py::parse_int(p).ok_or_else(|| {
        JobError::value_error(format!(
            "invalid literal for int() with base 10: {}",
            py::repr_str(p)
        ))
    })
}

fn pid_list(v: &[i64]) -> String {
    format!(
        "[{}]",
        v.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")
    )
}

/// `mmrecover.resume_paused(why, now, legacy)`: SIGCONT each recorded pid whose start time still matches; keep the
/// uncertain or failed entries for a retry. `legacy`: an older record kept in controller.json ({pid: start}).
/// Returns the pids continued, even when writing the record fails after a signal. A state/paused.json that cannot
/// be used ([`PAUSED_BROKEN`]) names no pid: nothing is signalled from it and it is never written over (only
/// `legacy` pids are continued). An Err is what the Python lets go up (a pid key that is no integer, no data folder,
/// a log that cannot be written).
pub fn resume_paused(
    out: &dyn Outside,
    why: &str,
    now: Option<f64>,
    legacy: Option<&Map<String, Value>>,
) -> Result<Vec<i64>, JobError> {
    let mut done: Vec<i64> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut problem: Option<String> = None;
    let inner = (|| -> Result<bool, JobError> {
        let _l = lock()?;
        let r = read_paused();
        problem = paused_problem(&r).map(str::to_string);
        let mut d = match &problem {
            Some(pb) => {
                log(
                    &format!(
                        "RESUME from state/paused.json refused: {pb}; no pid signalled from it, the file is kept \
                         ({why})"
                    ),
                    now,
                )?;
                Map::new()
            }
            None => r?,
        };
        for (k, v) in legacy.into_iter().flatten() {
            d.insert(k.clone(), v.clone());
        }
        if d.is_empty() {
            return Ok(false);
        }
        let mut keys: Vec<(i64, String)> = Vec::new();
        for k in d.keys() {
            keys.push((int_key(k)?, k.clone()));
        }
        keys.sort_by_key(|(i, _)| *i); // sorted(d, key=int): stable for equal ints
        seen = d.keys().cloned().collect();
        let mut keep = Map::new();
        for (pid, p) in keys {
            let expected = d.get(&p).cloned().unwrap_or(Value::Null);
            let step = (|| -> Result<(), JobError> {
                match start_time(out, pid) {
                    None => {
                        // ps cannot tell a vanished pid from a timeout or a failed fork. Only ESRCH proves it is
                        // gone; signal 0 checks existence without continuing an unverified process.
                        out.kill(pid, None)?;
                        keep.insert(p.clone(), expected.clone());
                        log(
                            &format!(
                                "RESUME start time unreadable for pid {pid}; record kept ({why})"
                            ),
                            now,
                        )?;
                        Ok(())
                    }
                    Some(cur) if expected.as_str() != Some(cur.as_str()) => Ok(()),
                    Some(_) => {
                        signal_process(out, pid, &expected, Sig::Cont)?;
                        done.push(pid);
                        Ok(())
                    }
                }
            })();
            match step {
                Ok(()) => {}
                Err(e) if e.class == "ProcessLookupError" => {}
                Err(e) if e.is_os() => {
                    keep.insert(p.clone(), expected.clone());
                    log(
                        &format!("RESUME pid {pid} failed; record kept ({why}): {}", e.repr),
                        now,
                    )?;
                }
                Err(e) => return Err(e),
            }
        }
        match &problem {
            Some(pb) => {
                if !keep.is_empty() {
                    let mut ks: Vec<&String> = keep.keys().collect();
                    ks.sort();
                    let shown: Vec<String> = ks.iter().map(|k| py::repr_str(k)).collect();
                    log(
                        &format!(
                            "RESUME legacy pids [{}] not continued and not recorded: {pb} ({why})",
                            shown.join(", ")
                        ),
                        now,
                    )?;
                }
            }
            None => write(&paused_file()?, &pyjson::dumps_sorted(&Value::Object(keep)))?,
        }
        Ok(true)
    })();
    match inner {
        Ok(false) => return Ok(Vec::new()),
        Ok(true) => {}
        Err(e) if e.is_os() => {
            log(&format!("RESUME failed ({why}): {}", e.repr), now)?;
            return Ok(done);
        }
        Err(e) => return Err(e),
    }
    let mut skipped: Vec<i64> = Vec::new();
    for p in &seen {
        let i = int_key(p)?;
        if !done.contains(&i) {
            skipped.push(i);
        }
    }
    skipped.sort_unstable();
    log(
        &format!(
            "RESUME pids {} skipped {} ({why})",
            pid_list(&done),
            pid_list(&skipped)
        ),
        now,
    )?;
    Ok(done)
}

// ------------------------------------------------------------------------------------------- starts and safe mode

/// The answer of [`note_start`]: the crash-loop result, whether the run before ended uncleanly, its record.
#[derive(Debug, Clone, PartialEq)]
pub struct StartNote {
    pub crash_loop: CrashLoop,
    pub unclean: bool,
    pub prev: Option<Value>,
}

/// `mmrecover.note_start(now, s)`: record this start; an unclean start (the run before did not end by itself)
/// counts for the crash-loop guard.
pub fn note_start(out: &dyn Outside, now: f64, s: &Settings) -> Result<StartNote, JobError> {
    let prev = fs::read_json_checked(&state("run.json")?)?;
    let unclean = match &prev {
        Some(Value::Object(m)) => !m.get("clean").is_some_and(py::truthy),
        _ => false,
    };
    let mut starts: Vec<Number> = match fs::read_json_checked(&state("starts.json")?)? {
        // isinstance(t, (int, float)); a JSON true/false (a Python bool) is dropped here (see the report)
        Some(Value::Array(a)) => a
            .into_iter()
            .filter_map(|t| match t {
                Value::Number(n) => Some(n),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    if unclean {
        starts.push(float_number(now));
    }
    let r = mm_decide::crash_loop(&starts, now, s)?;
    let list = Value::Array(r.starts.iter().cloned().map(Value::Number).collect());
    write(&state("starts.json")?, &pyjson::dumps_default(&list))?;
    let mut run = Map::new();
    run.insert("pid".into(), Value::from(out.getpid()));
    run.insert("started".into(), Value::Number(float_number(now)));
    run.insert("clean".into(), Value::Bool(false));
    write(
        &state("run.json")?,
        &pyjson::dumps_default(&Value::Object(run)),
    )?;
    Ok(StartNote {
        crash_loop: r,
        unclean,
        prev,
    })
}

/// A Python float as a JSON number (NaN and the infinities as Python writes them are not expected for a time).
fn float_number(x: f64) -> Number {
    Number::from_f64(x).unwrap_or_else(|| Number::from(0))
}

/// `mmrecover.starting_status(now, mid)`: status.json at the very start (heartbeat tick 0, note "starting").
pub fn starting_status(out: &dyn Outside, now: f64, mid: Option<&str>) -> Result<(), JobError> {
    let mut hb = Map::new();
    hb.insert("pid".into(), Value::from(out.getpid()));
    hb.insert("tick".into(), Value::from(0));
    hb.insert("note".into(), Value::from("starting"));
    let mut rec = Map::new();
    rec.insert("kind".into(), Value::from("machine"));
    rec.insert("time".into(), Value::Number(float_number(now)));
    rec.insert("state".into(), Value::from("UNKNOWN"));
    rec.insert(
        "reasons".into(),
        Value::Array(vec![Value::from("starting")]),
    );
    rec.insert("heartbeat".into(), Value::Object(hb));
    let rec = profile::stamp(&rec, None, mid);
    write(
        &paths::path(&["status.json"])?,
        &pyjson::dumps_sorted(&Value::Object(rec)),
    )
}

/// `mmrecover.note_loaded(now)`: the service was loaded by install/start (the watchdog's start grace counts from
/// this time).
pub fn note_loaded(now: f64) -> Result<(), JobError> {
    let mut m = Map::new();
    m.insert("time".into(), Value::Number(float_number(now)));
    write(
        &state("loaded.json")?,
        &pyjson::dumps_default(&Value::Object(m)),
    )
}

/// `mmrecover.start_ref(now)`: the latest of the supervisor's start and the agents' load, or None.
pub fn start_ref(now: f64) -> Result<Option<f64>, JobError> {
    let mut best: Option<f64> = None;
    for (f, k) in [("run.json", "started"), ("loaded.json", "time")] {
        if let Some(Value::Object(rec)) = fs::read_json_checked(&state(f)?)?
            && let Some(t) = rec.get(k).and_then(Value::as_f64)
            && t <= now + 5.0
        {
            best = Some(best.map_or(t, |b| b.max(t)));
        }
    }
    Ok(best)
}

/// `mmrecover.note_clean_exit()`: mark this run clean (only the record of this pid).
pub fn note_clean_exit(out: &dyn Outside) -> Result<(), JobError> {
    let f = state("run.json")?;
    if let Some(Value::Object(mut rec)) = fs::read_json_checked(&f)?
        && rec.get("pid").and_then(Value::as_i64) == Some(out.getpid())
        && rec.get("pid").is_some_and(Value::is_number)
    {
        rec.insert("clean".into(), Value::Bool(true));
        write(&f, &pyjson::dumps_default(&Value::Object(rec)))?;
    }
    Ok(())
}

/// `mmrecover.enter_safe(reason, now, mid)`: safe mode on (once; a second reason does not replace the first). A
/// safe.json that cannot be used already counts as safe mode on: it is kept as it is (never written over), and the
/// trip is logged; its record is `settings::control_broken_record`.
pub fn enter_safe(
    reason: &str,
    now: f64,
    mid: Option<&str>,
) -> Result<Map<String, Value>, JobError> {
    let cur = settings::control_state("safe.json", "safe")?;
    if let Some(rec) = cur.record {
        if let Some(problem) = &cur.problem {
            log(
                &format!(
                    "SAFE MODE trip ({reason}): {problem} is kept as it is; safe mode stays on"
                ),
                Some(now),
            )?;
        }
        return Ok(rec);
    }
    let mut rec = Map::new();
    rec.insert("safe".into(), Value::Bool(true));
    rec.insert("since".into(), Value::Number(float_number(now)));
    rec.insert(
        "reason".into(),
        Value::from(py::slice(reason, None, Some(300))),
    );
    rec.insert("slot_write".into(), Value::Null);
    let rec = profile::stamp(&rec, None, mid);
    write(
        &paths::path(&["safe.json"])?,
        &pyjson::dumps_sorted(&Value::Object(rec.clone())),
    )?;
    log(&format!("SAFE MODE on: {reason}"), Some(now))?;
    Ok(rec)
}

/// `mmrecover.mark_safe_slot_write(text)`.
/// A safe.json that cannot be read, or whose `safe` is not `true`, is never written over.
pub fn mark_safe_slot_write(t: &str) -> Result<(), JobError> {
    let f = paths::path(&["safe.json"])?;
    if let Ok(Some(Value::Object(mut rec))) = fs::read_json_checked(&f)
        && rec.get("safe") == Some(&Value::Bool(true))
    {
        rec.insert("slot_write".into(), Value::from(t));
        write(&f, &pyjson::dumps_sorted(&Value::Object(rec)))?;
    }
    Ok(())
}

/// `mmrecover.CLEAR_FILE`: the clear record in the data folder: `{cleared_at, why, was_safe}` (stamped).
pub const CLEAR_FILE: [&str; 2] = ["state", "self-check-clear.json"];

/// The writes of [`clear_safe_with`] (a test seam: the Python tests patch `mmcore.write_atomic` and
/// `mmrecover.log`). [`RealClearIo`] is the real one.
pub trait ClearIo {
    /// `mmcore.write_atomic(path, text)`; an OS error comes back as `JobError::os`.
    fn write(&self, path: &Path, text: &str) -> Result<(), JobError>;
    /// `mmrecover.log(line, now)`.
    fn log(&self, line: &str, now: Option<f64>) -> Result<(), JobError>;
}

/// The real [`ClearIo`]: the atomic writer and recovery.log.
#[derive(Debug, Clone, Copy, Default)]
pub struct RealClearIo;

impl ClearIo for RealClearIo {
    fn write(&self, path: &Path, text: &str) -> Result<(), JobError> {
        write(path, text)
    }
    fn log(&self, line: &str, now: Option<f64>) -> Result<(), JobError> {
        log(line, now)
    }
}

/// `mmrecover.clear_safe(why)`: end safe mode and forget the unclean starts. It also writes the clear record
/// (CLEAR_FILE), also when safe mode was not on, FIRST: when that write fails, nothing is cleared and the error is
/// MMError E_CLEAR. safe.json is removed without reading it (never recursively); when the guard is still set after
/// that (a folder there, a new file), E_CLEAR too, and the unclean starts stay. A safe.json that cannot be used is
/// safe mode on (its record is `settings::control_broken_record`). Returns the record that was on.
pub fn clear_safe(why: &str) -> Result<Option<Map<String, Value>>, JobError> {
    clear_safe_with(why, None, &RealClearIo)
}

/// `mmrecover.clear_safe(why, now=now)`.
pub fn clear_safe_at(why: &str, now: f64) -> Result<Option<Map<String, Value>>, JobError> {
    clear_safe_with(why, Some(now), &RealClearIo)
}

/// [`clear_safe`] with its writes through `io`.
pub fn clear_safe_with(
    why: &str,
    now: Option<f64>,
    io: &dyn ClearIo,
) -> Result<Option<Map<String, Value>>, JobError> {
    let cur = settings::control_state("safe.json", "safe")?.record;
    let now = now.unwrap_or_else(time::now);
    let mut rec = Map::new();
    rec.insert("cleared_at".into(), pyjson::float_value(now)?);
    rec.insert("why".into(), Value::from(py::slice(why, None, Some(200))));
    rec.insert("was_safe".into(), Value::Bool(cur.is_some()));
    let rec = profile::stamp(&rec, None, None);
    let f = paths::path(&CLEAR_FILE)?;
    if let Err(e) = io.write(&f, &pyjson::dumps_sorted(&Value::Object(rec))) {
        if !e.is_os() {
            return Err(e);
        }
        // best effort: the log may fail for the same reason; E_CLEAR is raised either way
        let line = format!(
            "SELF-CHECK clear record not written ({}); safe mode and the unclean starts are kept",
            e.class
        );
        if let Err(le) = io.log(&line, Some(now))
            && !le.is_os()
        {
            return Err(le);
        }
        return Err(JobError::from(mm_base::MmError::new(
            "E_CLEAR",
            format!(
                "the clear record state/self-check-clear.json was not written ({}); safe mode and the unclean \
                 starts are kept",
                e.class
            ),
            "make the data folder's state/ writable, then run it again",
        )));
    }
    // never a recursive delete: a folder there stays, and the check below says so
    let failed = match std::fs::remove_file(paths::path(&["safe.json"])?) {
        Ok(()) => None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(crate::error::os_class(&e)),
    };
    // the guard is checked again: E_CLEAR while it is still set
    if settings::control_state("safe.json", "safe")?
        .record
        .is_some()
    {
        let why_not = failed.unwrap_or("it is back");
        io.log(
            &format!(
                "SAFE MODE not cleared: safe.json was not removed ({why_not}); the unclean starts are kept"
            ),
            Some(now),
        )?;
        return Err(JobError::from(mm_base::MmError::new(
            "E_CLEAR",
            format!("safe.json was not removed ({why_not}); safe mode and the unclean starts stay"),
            "remove it by hand (mm on never deletes a folder), then run it again",
        )));
    }
    let _ = std::fs::remove_file(state("starts.json")?);
    if cur.is_some() {
        io.log(&format!("SAFE MODE off: {why}"), None)?;
    }
    Ok(cur)
}

/// `mmrecover.read_clear()`: `(cleared_at, problem)`. No file: `(None, None)`. A record that cannot be read or is
/// not valid is not "no record" (the control-reader rule): `(None, the problem's text)`, for example
/// `self-check-clear.json: JSONDecodeError` or `self-check-clear.json: no valid cleared_at`. A NaN, an infinity, a
/// float beyond the float range or a lone surrogate anywhere in the file is `ValueError` (PORT.md exception 1; Python
/// reads the file and judges only cleared_at).
pub fn read_clear() -> Result<(Option<f64>, Option<String>), JobError> {
    let f = paths::path(&CLEAR_FILE)?;
    let base = "self-check-clear.json";
    let bytes = match std::fs::read(&f) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((None, None)),
        Err(e) => {
            return Ok((
                None,
                Some(format!("{base}: {}", crate::error::os_class(&e))),
            ));
        }
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok((None, Some(format!("{base}: UnicodeDecodeError"))));
    };
    let rec = match pyjson::loads(&text) {
        Ok(v) => v,
        Err(e) => {
            let class = match e.code.as_str() {
                "E_JSON" if e.what.starts_with("maximum recursion depth exceeded") => {
                    "RecursionError"
                }
                "E_JSON" => "JSONDecodeError",
                _ => "ValueError",
            };
            return Ok((None, Some(format!("{base}: {class}"))));
        }
    };
    let t = match rec.get("cleared_at") {
        Some(Value::Number(n)) if rec.is_object() => {
            pyjson::number_to_f64(n).ok().filter(|x| x.is_finite())
        }
        _ => None,
    };
    match t {
        Some(t) => Ok((Some(t), None)),
        None => Ok((None, Some(format!("{base}: no valid cleared_at")))),
    }
}

// ------------------------------------------------------------------------------------------- the machine reboot

/// `mmrecover.boot_time()`.
pub fn boot_time(out: &dyn Outside) -> Option<f64> {
    out.boot_time()
}

/// `mmrecover.panic_names(folder)`: names of the kernel panic reports (names only, never the content), or None
/// when the folder is unreadable or the platform has none.
pub fn panic_names(out: &dyn Outside, folder: Option<&Path>) -> Option<Vec<String>> {
    let folder: PathBuf = match folder {
        Some(f) if !f.as_os_str().is_empty() => f.to_path_buf(),
        _ => PathBuf::from(out.panic_dir()?),
    };
    let rd = std::fs::read_dir(&folder).ok()?;
    let mut names = Vec::new();
    for e in rd {
        let e = e.ok()?;
        let n = e.file_name().to_string_lossy().into_owned();
        if !n.starts_with('.') && n.to_lowercase().contains("panic") {
            names.push(n);
        }
    }
    names.sort();
    Some(names)
}

/// `mmrecover.missing_jobs(expected)`: the expected detached jobs ([{name, match}]) whose regex matches no
/// process's command line. One ps call. A match the Rust regex syntax refuses (a look-around) is a bad match.
pub fn missing_jobs(out: &dyn Outside, expected: &[Value]) -> Vec<String> {
    if expected.is_empty() {
        return Vec::new();
    }
    let (rc, o) = match out.ps_args_argv() {
        Some(argv) => out.run(&argv, 10.0, &[]),
        None => (None, String::new()),
    };
    if rc != Some(0) {
        return vec!["(ps failed)".into()];
    }
    let lines: Vec<String> = text::split_lines(&o).into_iter().map(text::cut).collect();
    let mut miss = Vec::new();
    for job in expected {
        let name = job.get("name");
        let rx = match job.get("match") {
            Some(Value::String(m)) => Regex::new(m).ok(),
            _ => None,
        };
        let Some(rx) = rx else {
            miss.push(format!(
                "{} (bad match)",
                name.map_or_else(|| "?".into(), py::str_of)
            ));
            continue;
        };
        if !lines.iter().any(|l| rx.is_match(l)) {
            miss.push(match name {
                Some(n) if py::truthy(n) => py::str_of(n),
                _ => job.get("match").map(py::str_of).unwrap_or_default(),
            });
        }
    }
    miss
}

/// `mmrecover.boot_record()`.
pub fn boot_record() -> Result<Option<Value>, JobError> {
    Ok(fs::read_json_checked(&state("boot.json")?)?)
}

/// `mmrecover.save_boot(rec)`.
pub fn save_boot(rec: &Map<String, Value>) -> Result<(), JobError> {
    write(
        &state("boot.json")?,
        &pyjson::dumps_sorted(&Value::Object(rec.clone())),
    )
}

// ------------------------------------------------------------------------------------------- the watchdog stamp

/// `mmrecover.stamp_watchdog(now)`: `"%.3f\n"`.
pub fn stamp_watchdog(now: f64) -> Result<(), JobError> {
    write(
        &state("watchdog.stamp")?,
        &format!("{}\n", py::fmt_f(now, 3)),
    )
}

/// `mmrecover.watchdog_age(now)`, or None when the stamp is missing or unreadable.
pub fn watchdog_age(now: f64) -> Result<Option<f64>, JobError> {
    let p = state("watchdog.stamp")?;
    let Ok(bytes) = std::fs::read(&p) else {
        return Ok(None);
    };
    let Ok(t) = String::from_utf8(bytes) else {
        return Ok(None);
    };
    Ok(py::split_ws(&t)
        .first()
        .and_then(|w| py_float(w))
        .map(|v| now - v))
}

/// Python `float(text)` for a word (no white space inside): decimal and exponent forms, inf, nan.
pub fn py_float(w: &str) -> Option<f64> {
    let w = py::strip(w, None);
    let ok = !w.is_empty()
        && w.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-' | '_'));
    if !ok {
        return None;
    }
    let low = w.to_ascii_lowercase();
    let body = low.trim_start_matches(['+', '-']);
    if matches!(body, "inf" | "infinity" | "nan") {
        return low.parse::<f64>().ok();
    }
    // Python allows single underscores between digits
    if w.contains('_') {
        let bytes: Vec<char> = w.chars().collect();
        for (i, c) in bytes.iter().enumerate() {
            if *c == '_' {
                let before = i.checked_sub(1).and_then(|j| bytes.get(j));
                let after = bytes.get(i.saturating_add(1));
                if !before.is_some_and(char::is_ascii_digit)
                    || !after.is_some_and(char::is_ascii_digit)
                {
                    return None;
                }
            }
        }
    }
    let clean: String = w.chars().filter(|c| *c != '_').collect();
    if clean
        .chars()
        .any(|c| c.is_ascii_alphabetic() && c != 'e' && c != 'E')
    {
        return None;
    }
    clean.parse::<f64>().ok()
}

// ------------------------------------------------------------------------------------------- the dead-man ping

/// `urllib.parse.urlsplit(url).hostname`: the host, lower case, without user, port or IPv6 brackets.
pub fn url_host(url: &str) -> Option<String> {
    let mut rest = url;
    if let Some(i) = url.find(':') {
        let scheme = url.get(..i).unwrap_or("");
        let valid = scheme
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
        if valid {
            rest = url.get(i.saturating_add(1)..).unwrap_or("");
        }
    }
    let after = rest.strip_prefix("//")?;
    let end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let netloc = after.get(..end).unwrap_or("");
    let hostport = netloc.rsplit('@').next().unwrap_or("");
    let host = if let Some(b) = hostport.strip_prefix('[') {
        b.split(']').next().unwrap_or("")
    } else {
        hostport.split(':').next().unwrap_or("")
    };
    (!host.is_empty()).then(|| host.to_lowercase())
}

/// One HTTP GET: Ok(status) or Err(the Python exception class name of the failure).
pub type HttpGet<'a> = dyn Fn(&str, f64) -> Result<u16, String> + 'a;

/// `mmrecover.ping(url, timeout)` with the given GET: a short result for the log; it names only the host.
pub fn ping_with(url: &str, timeout: f64, get: &HttpGet<'_>) -> String {
    let host = url_host(url).unwrap_or_else(|| "?".into());
    match get(url, timeout) {
        Ok(status) => format!("host={host} status={status}"),
        Err(class) => format!("host={host} failed={class}"),
    }
}

/// `mmrecover.ping(url, timeout)`: one GET over the network, http or https (crate::ping, review R3b B7).
pub fn ping(url: &str, timeout: f64) -> String {
    ping_with(url, timeout, &|u, t| {
        crate::ping::get(u, t, &crate::ping::Net)
    })
}

/// `mmrecover.log_ping(result, now)`: one line in state/heartbeat.log.
pub fn log_ping(result: &str, now: f64) -> Result<(), JobError> {
    let p = state("heartbeat.log")?;
    fs::append_line(
        &p,
        &format!("{} ping {result}", time::now_local(Some(now))),
        LOG_MAX_BYTES,
    )
    .map_err(|e| JobError::os(&e, Some(&p.to_string_lossy())))
}

/// `mmrecover.data_facts()`: (writable, free MB) of the data folder.
pub fn data_facts() -> Result<(bool, Option<f64>), JobError> {
    let d = paths::data_dir()?;
    let free = rustix::fs::statvfs(&d)
        .ok()
        .map(|st| st.f_bavail as f64 * st.f_frsize as f64 / 1_048_576.0);
    let probe = d.join("state").join(".write-probe");
    let ok = std::fs::File::create(&probe)
        .and_then(|mut f| f.write_all(b"x"))
        .and_then(|()| std::fs::remove_file(&probe))
        .is_ok();
    Ok((ok, free))
}

/// `mmrecover.sleep_until(cond, limit_s, step)`: the first true value of cond within limit_s, else its last value.
pub fn sleep_until<T>(mut cond: impl FnMut() -> Option<T>, limit_s: f64, step: f64) -> Option<T> {
    let limit = Duration::try_from_secs_f64(limit_s.max(0.0)).unwrap_or(Duration::MAX);
    let step = Duration::try_from_secs_f64(step.max(0.0)).unwrap_or(Duration::from_millis(250));
    let end = Instant::now().checked_add(limit);
    while end.is_none_or(|e| Instant::now() < e) {
        if let Some(v) = cond() {
            return Some(v);
        }
        std::thread::sleep(step);
    }
    cond()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        assert_eq!(
            url_host("https://HC-Ping.io/abc").as_deref(),
            Some("hc-ping.io")
        );
        assert_eq!(
            url_host("http://u:p@h.example:8080/x").as_deref(),
            Some("h.example")
        );
        assert_eq!(url_host("http://[::1]:80/").as_deref(), Some("::1"));
        assert_eq!(url_host("nourl"), None);
        assert_eq!(
            ping_with("https://x.example/a?k=secret", 1.0, &|_, _| Ok(200)),
            "host=x.example status=200"
        );
        assert_eq!(
            ping_with("bad", 1.0, &|_, _| Err("ValueError".into())),
            "host=? failed=ValueError"
        );
    }

    #[test]
    fn floats() {
        assert_eq!(py_float("1730000000.125"), Some(1_730_000_000.125));
        assert_eq!(py_float("1_0.5"), Some(10.5));
        assert_eq!(py_float("1__0"), None);
        assert_eq!(py_float("0x10"), None);
        assert!(py_float("nan").is_some_and(f64::is_nan));
        assert_eq!(py_float("-inf"), Some(f64::NEG_INFINITY));
        assert_eq!(py_float("abc"), None);
    }
}
