// SPDX-License-Identifier: Apache-2.0
//! `core/mmdrill.py`: `mm drill memory`, a controlled memory load that tests the AMBER response and the alert path.
//! It never aims at RED.
//!
//! Preconditions (else one refusal line): schedule.tick_s at most 20 s; the queue has 0 busy and 0 waiting; the
//! memory guard is alive; the supervisor's status is fresh; no other drill runs (a lock). It fills memory in steps
//! inside ONE child process (random bytes in every page), reads after each step, and stops at the first stop of
//! `mm_decide::drill_stop`. Any stop or error kills the child at once, so all its memory goes back. One result file
//! records each step and the outcome. Pass: the supervisor reached AMBER, a slot decision line followed, and the
//! alert reached the hook path.
//!
//! The Rust binary runs the child as itself: the CLI gives [`Child::spawn`] its own argv for [`child_main`]. The
//! CLI also owns the signal handlers: SIGTERM and SIGINT set the `interrupted` flag that the drill reads.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use mm_base::fs::{self as bfs};
use mm_base::pyjson::{self, DumpOpts};
use mm_base::{Settings, paths, profile, py, text, time};
use mm_decide::{DrillInput, drill_stop};
use rustix::fs::FlockOperation;
use serde_json::{Map, Number, Value};

use crate::error::JobError;
use crate::outside::Outside;
use crate::recover::py_float;

/// One MB.
pub const MB: usize = 1 << 20;

/// A drill safety limit, stricter than other.status_fresh_s: the drill starts, and trusts the supervisor's state,
/// only while status.json is at most 30 s old.
pub const STATUS_FRESH_S: f64 = 30.0;

/// `mmdrill.fill(mb)`: mb MB that no compressor can shrink: fresh random bytes in every page.
/// A size that does not fit is Python's OverflowError, an allocation the system refuses its MemoryError (R4 B6:
/// `9223372036854775807` on the child's stdin was a capacity-overflow panic).
pub fn fill(mb: usize) -> Result<Vec<u8>, JobError> {
    let n = mb.checked_mul(MB).ok_or_else(|| {
        JobError::new(
            "OverflowError",
            "cannot fit 'int' into an index-sized integer",
        )
    })?;
    let mut b: Vec<u8> = Vec::new();
    b.try_reserve_exact(n)
        .map_err(|_| JobError::new("MemoryError", format!("cannot hold {mb} MB")))?;
    b.resize(n, 0);
    for chunk in b.chunks_mut(MB) {
        getrandom::fill(chunk).map_err(|e| JobError::new("OSError", e.to_string()))?;
    }
    Ok(b)
}

/// The hidden verb that runs the drill child (COMMON.md DECISIONS 1); C11 routes `mm __drill-child` to
/// [`drill_child_main`].
pub const CHILD_VERB: &str = "__drill-child";

/// The drill child's argv: this binary (`std::env::current_exe()`) and [`CHILD_VERB`], in place of the Python's
/// `sys.executable -I -c CHILD`.
pub fn child_argv() -> Result<Vec<String>, JobError> {
    let exe = std::env::current_exe()?;
    Ok(vec![exe.to_string_lossy().into_owned(), CHILD_VERB.into()])
}

/// `mm __drill-child`: [`child_main`] on stdin/stdout; 0 at the end of the input, 1 on an error (the Python child
/// ends with a traceback, rc 1). `args` is unused (the Python child takes none).
pub fn drill_child_main(_args: &[String]) -> i32 {
    match child_main(std::io::stdin().lock(), std::io::stdout().lock()) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

/// `mmdrill.child_main()`: the child's loop: one line in (MB to add), one line out (MB held). It ends at the end of
/// its input (the drill ended or died) or at a line that is no integer.
pub fn child_main(input: impl BufRead, mut output: impl Write) -> Result<(), JobError> {
    let mut blocks: Vec<Vec<u8>> = Vec::new();
    for line in input.lines() {
        let line = line?;
        let mb = py::parse_int(&line).ok_or_else(|| {
            JobError::value_error(format!(
                "invalid literal for int() with base 10: {}",
                py::repr_str(&line)
            ))
        })?;
        // Python's bytearray(mb * MB) raises for a negative count; never a silent 0
        let mb = usize::try_from(mb).map_err(|_| JobError::value_error("negative count"))?;
        blocks.push(fill(mb)?);
        let held: usize = blocks.iter().map(Vec::len).sum::<usize>() / MB;
        writeln!(output, "{held}")?;
        output.flush()?;
    }
    Ok(())
}

/// The memory holder of a drill.
pub trait Holder {
    /// Add `mb` MB; blocks until the pages are written. Returns the MB held.
    fn grow(&mut self, mb: i64) -> Result<i64, JobError>;
    /// Give all of it back at once (kill the holder).
    fn release(&mut self);
}

/// `mmdrill.Child`: the memory holder in one child process (its own session, so a Ctrl-C reaches only the drill).
#[derive(Debug)]
pub struct Child {
    p: std::process::Child,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<ChildStdout>>,
}

impl Child {
    /// Start the child: `argv` runs [`child_main`] (for the mm binary, its own path and the child verb).
    pub fn spawn(argv: &[String]) -> Result<Child, JobError> {
        let (exe, args) = argv
            .split_first()
            .ok_or_else(|| JobError::value_error("no drill child command"))?;
        let mut cmd = Command::new(exe);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .envs(paths::env_overrides());
        mm_sys::set_new_session(&mut cmd);
        let mut p = cmd.spawn().map_err(|e| JobError::os(&e, Some(exe)))?;
        let stdin = p.stdin.take();
        let stdout = p.stdout.take().map(BufReader::new);
        Ok(Child { p, stdin, stdout })
    }
}

impl Holder for Child {
    fn grow(&mut self, mb: i64) -> Result<i64, JobError> {
        let w = self
            .stdin
            .as_mut()
            .ok_or_else(|| JobError::new("RuntimeError", "the drill child ended"))?;
        w.write_all(format!("{mb}\n").as_bytes())?;
        w.flush()?;
        let r = self
            .stdout
            .as_mut()
            .ok_or_else(|| JobError::new("RuntimeError", "the drill child ended"))?;
        let mut line = String::new();
        r.read_line(&mut line)?;
        if line.is_empty() {
            return Err(JobError::new("RuntimeError", "the drill child ended"));
        }
        py::parse_int(&line).ok_or_else(|| {
            JobError::value_error(format!(
                "invalid literal for int() with base 10: {}",
                py::repr_str(&line)
            ))
        })
    }

    fn release(&mut self) {
        if matches!(self.p.try_wait(), Ok(None)) {
            let _ = self.p.kill();
        }
        self.stdin = None;
        let _ = self.p.wait();
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.release();
    }
}

/// `mmdrill.total_mb()`.
pub fn total_mb(out: &dyn Outside) -> f64 {
    out.total_mb()
}

/// Python `float(v)` of a JSON value (a number, a bool, or a numeric text); TypeError / ValueError otherwise.
pub fn float_of(v: &Value) -> Result<f64, JobError> {
    match v {
        Value::Number(n) => n
            .as_f64()
            .ok_or_else(|| JobError::new("OverflowError", "int too large to convert to float")),
        Value::Bool(b) => Ok(f64::from(u8::from(*b))),
        Value::String(s) => py_float(s).ok_or_else(|| {
            JobError::value_error(format!(
                "could not convert string to float: {}",
                py::repr_str(s)
            ))
        }),
        Value::Null => Err(JobError::type_error(
            "float() argument must be a string or a real number, not 'NoneType'",
        )),
        _ => Err(JobError::type_error(
            "float() argument must be a string or a real number",
        )),
    }
}

fn get_or<'a>(m: &'a Map<String, Value>, k: &str, zero: &'a Value) -> &'a Value {
    m.get(k).unwrap_or(zero)
}

fn status() -> Result<Option<Value>, JobError> {
    Ok(bfs::read_json_checked(&paths::path(&["status.json"])?)?)
}

/// `mmdrill.live_reader(now)`: the readings and the supervisor's state, as the drill sees them.
pub fn live_reader(out: &dyn Outside, now: f64) -> Result<Map<String, Value>, JobError> {
    let sample = out.memory_sample(now);
    let st = match status()? {
        Some(Value::Object(m)) => m,
        Some(v) if py::truthy(&v) => {
            return Err(JobError::new(
                "AttributeError",
                "status.json is not a JSON object",
            ));
        }
        _ => Map::new(),
    };
    let zero = Value::from(0);
    let fresh = now - float_of(get_or(&st, "time", &zero))? < STATUS_FRESH_S;
    let mut r = Map::new();
    for k in ["free_pct", "swap_used_mb", "comp_mb"] {
        r.insert(k.into(), sample.get(k).cloned().unwrap_or(Value::Null));
    }
    let state = if fresh {
        st.get("state").cloned().unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    r.insert("state".into(), state);
    r.insert("status_fresh".into(), Value::Bool(fresh));
    Ok(r)
}

/// The queue's read for the preconditions (`queue.read(now)`): its record, or the OSError.
pub type QueueRead<'a> = dyn Fn(f64) -> Result<Map<String, Value>, JobError> + 'a;

fn list_len(q: &Map<String, Value>, k: &str) -> usize {
    match q.get(k) {
        Some(Value::Array(a)) => a.len(),
        Some(Value::Object(m)) => m.len(),
        Some(Value::String(s)) => py::str_len(s),
        _ => 0,
    }
}

/// `mmdrill.preconditions(profile, queue, now, s)`: None when the drill may start; else the refusal line.
pub fn preconditions(
    profile_map: &Map<String, Value>,
    queue: Option<&QueueRead<'_>>,
    now: f64,
    s: Option<&Settings>,
) -> Result<Option<String>, JobError> {
    let most = STATUS_FRESH_S / 1.5;
    if let Some(s) = s {
        let tick = s.num("schedule.tick_s")?;
        if tick > most {
            return Ok(Some(format!(
                "E_DRILL schedule.tick_s {} is over {} s: the drill trusts status.json only up to {} s old; fix: set \
                 schedule.tick_s to {} or less for the drill",
                py::fmt_g(tick),
                py::fmt_g(most),
                py::fmt_g(STATUS_FRESH_S),
                py::fmt_g(most)
            )));
        }
    }
    if let Some(q) = queue {
        let q = match q(now) {
            Ok(q) => q,
            Err(e) if e.is_os() => {
                return Ok(Some(format!(
                    "E_DRILL queue unreadable: {}; fix: check profile queue.dir",
                    e.msg
                )));
            }
            Err(e) => return Err(e),
        };
        if q.get("busy").is_some_and(py::truthy) || q.get("tickets").is_some_and(py::truthy) {
            return Ok(Some(format!(
                "E_DRILL queue busy={} waiting={}; fix: run the drill when the queue is empty",
                list_len(&q, "busy"),
                list_len(&q, "tickets")
            )));
        }
    }
    let empty = Map::new();
    let mg = match profile_map.get("memory_guard") {
        Some(Value::Object(m)) => m,
        _ => &empty,
    };
    if let Some(sf) = mg.get("state_file").filter(|v| py::truthy(v)) {
        let sf = sf
            .as_str()
            .ok_or_else(|| JobError::type_error("memory_guard.state_file is not a text"))?;
        let sw = bfs::read_json_checked(&PathBuf::from(paths::expand(sf, &[])))?;
        let key = mg
            .get("heartbeat_key")
            .map_or_else(|| "heartbeat_epoch".to_string(), py::str_of);
        let age = match &sw {
            Some(Value::Object(m)) => Some(now - float_of(get_or(m, &key, &Value::from(0)))?),
            _ => None,
        };
        let max_age = match mg.get("max_age_s") {
            Some(v) => float_of(v)?,
            None => 60.0,
        };
        if age.is_none_or(|a| a > max_age) {
            return Ok(Some(
                "E_DRILL memory guard not alive; fix: start the memory guard first".into(),
            ));
        }
    }
    let fresh = match status()? {
        Some(Value::Object(st)) => {
            now - float_of(get_or(&st, "time", &Value::from(0)))? <= STATUS_FRESH_S
        }
        _ => false,
    };
    if !fresh {
        return Ok(Some(
            "E_DRILL supervisor status not fresh; fix: mm start, then retry".into(),
        ));
    }
    Ok(None)
}

/// The drill's knobs (`mmdrill.run` keyword arguments); `Default` is the Python's.
#[derive(Debug, Clone, PartialEq)]
pub struct DrillOpts {
    pub step_mb: i64,
    pub settle_s: f64,
    /// As the CLI gives it: the default is the int 900, `--limit-s` a float (the record writes it as given).
    pub time_limit_s: Number,
    pub after_s: f64,
    /// None: the machine's memory.
    pub total: Option<f64>,
}

impl Default for DrillOpts {
    fn default() -> DrillOpts {
        DrillOpts {
            step_mb: 512,
            settle_s: 25.0,
            time_limit_s: Number::from(900),
            after_s: 60.0,
            total: None,
        }
    }
}

/// The drill's seams: the readings, the memory holder, the clock and sleep, the alert checks, the stop flag.
/// A reader of the drill's readings at a time.
pub type Reader<'a> = Box<dyn FnMut(f64) -> Result<Map<String, Value>, JobError> + 'a>;

/// The drill's seams.
pub struct DrillHooks<'a> {
    /// `reader(now)`: the readings and the supervisor's state (default [`live_reader`]).
    pub reader: Reader<'a>,
    /// The memory holder (the CLI: [`Child::spawn`] with its own argv).
    pub child_factory: Box<dyn FnMut() -> Result<Box<dyn Holder>, JobError> + 'a>,
    pub clock: Box<dyn FnMut() -> f64 + 'a>,
    pub sleep: Box<dyn FnMut(f64) + 'a>,
    /// The pushed alert records (`mmcore.read_pushed(0)`).
    pub pushed: Box<dyn FnMut() -> Result<Vec<Value>, JobError> + 'a>,
    /// The hook path's first read of the active alerts for a probe session (`ad_deliver_claude.take_unseen`).
    pub probe: Box<dyn FnMut(f64) -> Result<Vec<Value>, JobError> + 'a>,
    /// Set by SIGTERM and Ctrl-C (the CLI's handlers).
    pub interrupted: &'a AtomicBool,
}

impl std::fmt::Debug for DrillHooks<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DrillHooks")
            .field("interrupted", &self.interrupted)
            .finish_non_exhaustive()
    }
}

/// A sleep that ends early when the flag is set (Python's KeyboardInterrupt ends a sleep at once).
pub fn interruptible_sleep(flag: &AtomicBool, seconds: f64) {
    let mut left = seconds.max(0.0);
    while left > 0.0 && !flag.load(Ordering::SeqCst) {
        let step = left.min(0.1);
        std::thread::sleep(Duration::from_secs_f64(step));
        left -= step;
    }
}

fn refused(line: &str) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("refused".into(), Value::from(line));
    m
}

fn fnum(x: f64) -> Value {
    Number::from_f64(x).map_or(Value::Null, Value::Number)
}

fn opt_f(r: &Map<String, Value>, k: &str) -> Result<Option<f64>, JobError> {
    match r.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => float_of(v).map(Some),
    }
}

/// `setting + 10` as Python adds: an int stays an int.
fn plus_ten(v: &Value) -> Result<Value, JobError> {
    if let Value::Number(n) = v
        && !n.is_f64()
        && let Some(i) = n.as_i64()
    {
        return Ok(Value::from(i.saturating_add(10)));
    }
    Ok(fnum(float_of(v)? + 10.0))
}

/// `mmdrill.run(profile, s, queue, ...)`: the result record (also written to drills/drill-<time>.json, its path in
/// `file`). A refusal is `{"refused": line}`.
pub fn run(
    profile_map: &Map<String, Value>,
    s: &Settings,
    queue: Option<&QueueRead<'_>>,
    opts: &DrillOpts,
    out: &dyn Outside,
    mut hooks: DrillHooks<'_>,
) -> Result<Map<String, Value>, JobError> {
    let now = (hooks.clock)();
    let drills = paths::path(&["drills"])?;
    std::fs::create_dir_all(&drills)
        .map_err(|e| JobError::os(&e, Some(&drills.to_string_lossy())))?;
    let lock_path = drills.join(".lock");
    let lockf = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&lock_path)
        .map_err(|e| JobError::os(&e, Some(&lock_path.to_string_lossy())))?;
    match rustix::fs::flock(&lockf, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {}
        Err(rustix::io::Errno::WOULDBLOCK) => {
            return Ok(refused("E_DRILL another drill runs; fix: wait for it"));
        }
        Err(e) => return Err(JobError::os(&std::io::Error::from(e), None)),
    }
    let r = run_locked(profile_map, s, queue, opts, out, &mut hooks, now);
    let _ = rustix::fs::flock(&lockf, FlockOperation::Unlock);
    r
}

fn run_locked(
    profile_map: &Map<String, Value>,
    s: &Settings,
    queue: Option<&QueueRead<'_>>,
    o: &DrillOpts,
    out: &dyn Outside,
    h: &mut DrillHooks<'_>,
    now: f64,
) -> Result<Map<String, Value>, JobError> {
    if let Some(why) = preconditions(profile_map, queue, now, Some(s))? {
        return Ok(refused(&why));
    }
    let total = match o.total {
        Some(t) if t != 0.0 => t,
        _ => total_mb(out),
    };
    let start = (h.clock)();
    let r0 = (h.reader)(start)?;
    let mut rec = Map::new();
    rec.insert("kind".into(), Value::from("drill"));
    rec.insert("drill".into(), Value::from("memory"));
    rec.insert("start".into(), Value::from(time::now_local(Some(start))));
    rec.insert("step_mb".into(), Value::from(o.step_mb));
    rec.insert("time_limit_s".into(), Value::Number(o.time_limit_s.clone()));
    let time_limit = o.time_limit_s.as_f64().unwrap_or(f64::INFINITY);
    let red = s
        .get("slots.red_free_pct")
        .ok_or_else(|| JobError::key("slots.red_free_pct"))?;
    rec.insert("floor_free_pct".into(), plus_ten(red)?);
    rec.insert("steps".into(), Value::Array(Vec::new()));
    rec.insert("before".into(), Value::Object(r0.clone()));
    let mut rec = profile::stamp(&rec, Some(profile_map), None);
    let mut steps: Vec<Value> = Vec::new();
    let mut child: Option<Box<dyn Holder>> = None;
    let free0 = opt_f(&r0, "free_pct")?;
    let swap0 = opt_f(&r0, "swap_used_mb")?;
    let reason: String = {
        let mut body = || -> Result<String, JobError> {
            child = Some((h.child_factory)()?);
            let mut held: i64 = 0;
            let mut recent: Vec<(f64, Option<f64>)> = vec![(0.0, free0)];
            loop {
                let t = (h.clock)();
                let r = (h.reader)(t)?;
                let elapsed = (h.clock)() - start;
                let inp = DrillInput {
                    interrupted: h.interrupted.load(Ordering::SeqCst),
                    state: r.get("state").and_then(Value::as_str).map(str::to_string),
                    elapsed_s: elapsed,
                    time_limit_s: time_limit,
                    free_pct: opt_f(&r, "free_pct")?,
                    swap_used_mb: opt_f(&r, "swap_used_mb")?,
                    swap_start_mb: swap0,
                    step_mb: Some(o.step_mb as f64),
                    total_mb: Some(total),
                    held_mb: held as f64,
                    free_start_pct: free0,
                    recent: recent.iter().rev().take(4).rev().copied().collect(),
                };
                if let Some(why) = drill_stop(&inp, s)? {
                    return Ok(why);
                }
                let c = child
                    .as_mut()
                    .ok_or_else(|| JobError::new("RuntimeError", "the drill child ended"))?;
                held = c.grow(o.step_mb)?;
                (h.sleep)(o.settle_s);
                let t = (h.clock)();
                let r = (h.reader)(t)?;
                recent.push((held as f64, opt_f(&r, "free_pct")?));
                let mut st = Map::new();
                st.insert("t".into(), fnum(py::round((h.clock)() - start, 1)));
                st.insert("held_mb".into(), Value::from(held));
                for k in ["free_pct", "swap_used_mb", "comp_mb", "state"] {
                    st.insert(k.into(), r.get(k).cloned().unwrap_or(Value::Null));
                }
                steps.push(Value::Object(st));
            }
        };
        match body() {
            Ok(why) => why,
            Err(e) => format!("error: {}", e.repr),
        }
    };
    if let Some(c) = child.as_mut() {
        c.release();
    }
    rec.insert("steps".into(), Value::Array(steps));
    let stop_t = (h.clock)();
    rec.insert("stop_reason".into(), Value::from(reason.clone()));
    rec.insert("stop_s".into(), fnum(py::round(stop_t - start, 1)));
    (h.sleep)(o.after_s); // the supervisor writes its decision and alert lines; then the checks read them
    let checks = evaluate(start, stop_t, Some(&reason), &mut h.pushed, &mut h.probe)?;
    let passed = checks.values().all(py::truthy);
    rec.insert("checks".into(), Value::Object(checks));
    rec.insert("passed".into(), Value::Bool(passed));
    let stamp_name = time::now_local(Some(start))
        .replace(['-', ':'], "")
        .replace(' ', "-");
    let f = paths::path(&["drills", &format!("drill-{stamp_name}.json")])?;
    bfs::write_atomic(
        &f,
        &pyjson::dumps(&Value::Object(rec.clone()), &DumpOpts::indented(1)),
    )
    .map_err(|e| JobError::os(&e, Some(&f.to_string_lossy())))?;
    rec.insert("file".into(), Value::from(f.to_string_lossy().into_owned()));
    Ok(rec)
}

/// `mmdrill.evaluate(start, stop_t, reason, probe)`: the pass checks: AMBER reached (the stop reason), a slot
/// decision line after the start, the MEM alert pushed, and visible through the hook path.
pub fn evaluate(
    start: f64,
    _stop_t: f64,
    reason: Option<&str>,
    pushed: &mut dyn FnMut() -> Result<Vec<Value>, JobError>,
    probe: &mut dyn FnMut(f64) -> Result<Vec<Value>, JobError>,
) -> Result<Map<String, Value>, JobError> {
    let amber = reason.is_some_and(|r| r.starts_with("supervisor "));
    let mut lines: Vec<String> = Vec::new();
    if let Ok(bytes) = std::fs::read(paths::path(&["state", "decisions.log"])?) {
        let t = String::from_utf8(bytes).map_err(|_| {
            JobError::new(
                "UnicodeDecodeError",
                "'utf-8' codec can't decode decisions.log",
            )
        })?;
        let all = text::split_lines(&t);
        let from = all.len().saturating_sub(200);
        lines = all
            .iter()
            .skip(from)
            .filter(|l| l.contains(" slots ") && (l.contains("WOULD") || l.contains("SET")))
            .map(|l| (*l).to_string())
            .collect();
    }
    let t0 = time::now_local(Some(start));
    let decision = lines.iter().any(|l| {
        let head = py::slice(l, None, Some(19));
        head >= t0.as_str() && (l.contains("AMBER") || l.contains("RED"))
    });
    let mem = |r: &Value| {
        matches!(
            r.get("name").and_then(Value::as_str),
            Some("MEM_AMBER" | "MEM_RED")
        )
    };
    let mut alert_pushed = false;
    for r in pushed()? {
        if !mem(&r) {
            continue;
        }
        match r.get("time") {
            None => {} // "" >= t0 is false
            Some(Value::String(t)) if t.as_str() >= t0.as_str() => alert_pushed = true,
            Some(Value::String(_)) => {}
            Some(_) => {
                return Err(JobError::type_error(
                    "'>=' not supported between a record time and str",
                ));
            }
        }
    }
    let seen = probe(start).is_ok_and(|rs| rs.iter().any(mem));
    let mut m = Map::new();
    m.insert("amber_reached".into(), Value::Bool(amber));
    m.insert("slot_decision".into(), Value::Bool(decision));
    m.insert("alert_pushed".into(), Value::Bool(alert_pushed));
    m.insert("alert_in_hook".into(), Value::Bool(seen));
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_loop() {
        let mut out = Vec::new();
        child_main("1\n2\n".as_bytes(), &mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "1\n3\n");
        let mut out = Vec::new();
        assert!(child_main("x\n".as_bytes(), &mut out).is_err());
        // R4 B6: a size that cannot fit is an error, never a capacity-overflow panic or a silent 0
        let e = child_main("9223372036854775807\n".as_bytes(), &mut Vec::new()).unwrap_err();
        assert_eq!(e.class, "OverflowError");
        let e = child_main("-1\n".as_bytes(), &mut Vec::new()).unwrap_err();
        assert_eq!(e.class, "ValueError");
        let b = fill(1).unwrap();
        assert_eq!(b.len(), MB);
        assert!(b.iter().filter(|x| **x == 0).count() < MB / 64);
    }

    #[test]
    fn floats_and_plus() {
        assert_eq!(float_of(&Value::from("12.5")).unwrap(), 12.5);
        assert_eq!(float_of(&Value::from(true)).unwrap(), 1.0);
        assert!(float_of(&Value::Null).is_err());
        assert_eq!(plus_ten(&Value::from(5)).unwrap(), Value::from(15));
        assert_eq!(plus_ten(&Value::from(5.5)).unwrap(), fnum(15.5));
    }
}
