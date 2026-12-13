// SPDX-License-Identifier: Apache-2.0
//! Queue adapter "fifo-gates" (adapters/ad_queue_fifo.py): a slot queue kept as flock'ed files in one folder.
//! It reads only: it never writes, unlinks or takes a lock that blocks the queue (a shared flock test, released at
//! once). A busy entry's pid and label are text a call writes: they never choose a process to signal.

use crate::pytime;
use mm_base::MmError;
use mm_base::paths;
use mm_base::py;
use mm_base::text;
use mm_read::{self as files, NOT_A_FILE, UNREADABLE};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// Python's one-letter flags that take no value; a flag outside this set ends the launcher check.
const NO_VALUE_FLAGS: &str = "bBdEhiIOPqRsSuvVx";

static LOAD_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    let d = format!("[{}]", py::decimal_class());
    let n = format!("[{}.]+", py::decimal_class());
    let s = format!("[{}]", py::space_class());
    Regex::new(&format!(
        "^({d}{d})-({d}{d}) ({d}{d}):({d}{d}) load ({n}) ({n}) ({n}) free ({d}+)% swap ({n})([KMG]) \
         comp ({n})([KMG]) sys ({n})% fsev ({n})([KMG]) slots ({d}+)/({d}+) waiting ({d}+){s}*$"
    ))
    .ok()
});

static LABEL_PID_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(&format!("^(?:[SWX] )?([{}]+) ", py::decimal_class())).ok());

/// One sampler line as a sample (`parse_load_line`).
#[derive(Debug, Clone, PartialEq)]
pub struct LoadSample {
    /// Local epoch of the line's minute.
    pub t: f64,
    pub load1: f64,
    pub load5: f64,
    pub load15: f64,
    pub free_pct: f64,
    pub swap_used_mb: f64,
    pub comp_mb: f64,
    pub sys_pct: f64,
    pub fsev_mb: f64,
    pub busy: i64,
    pub slots: i64,
    pub waiting: i64,
}

impl LoadSample {
    /// The Python dict, keys in its order (swap_total_mb, pressure and seg_pct are None).
    pub fn to_value(&self) -> Value {
        json!({"t": self.t, "load1": self.load1, "load5": self.load5, "load15": self.load15,
               "free_pct": self.free_pct, "swap_used_mb": self.swap_used_mb, "swap_total_mb": null,
               "comp_mb": self.comp_mb, "sys_pct": self.sys_pct, "fsev_mb": self.fsev_mb, "busy": self.busy,
               "slots": self.slots, "waiting": self.waiting, "pressure": null, "seg_pct": null})
    }
}

/// Python `float(v)` for a field of a queue line, finite only (R4 B5): `nan`, `inf` or a decimal beyond the float
/// range makes the field unparsable, so the row or sample is invalid like any other bad value; json! would turn it
/// into null. Python keeps the float and writes NaN (a Python bug; PORT.md, Explicit exceptions 6).
fn finite_float(v: &str) -> Option<f64> {
    py::parse_float(v).filter(|x| x.is_finite())
}

/// `mmread._mb(v, unit)`, finite only (see [`finite_float`]).
fn mb(v: &str, unit: &str) -> Option<f64> {
    let x = finite_float(v)?;
    Some(match unit {
        "K" => x * (1.0 / 1024.0),
        "G" => x * 1024.0,
        _ => x,
    })
    .filter(|x| x.is_finite())
}

/// `parse_load_line(line, year)`: one sampler line (gates/load.log) -> sample, or None for a broken line.
pub fn parse_load_line(line: Option<&str>, year: i64) -> Option<LoadSample> {
    let cut = text::cut(py::strip(line.unwrap_or(""), None));
    let re = LOAD_RE.as_ref()?;
    let c = re.captures(&cut)?;
    let g = |i: usize| c.get(i).map_or("", |m| m.as_str());
    let int = |i: usize| py::parse_int(g(i));
    let t = pytime::mktime(year, int(1)?, int(2)?, int(3)?, int(4)?, 0)?;
    Some(LoadSample {
        t,
        load1: finite_float(g(5))?,
        load5: finite_float(g(6))?,
        load15: finite_float(g(7))?,
        free_pct: finite_float(g(8))?,
        swap_used_mb: mb(g(9), g(10))?,
        comp_mb: mb(g(11), g(12))?,
        sys_pct: finite_float(g(13))?,
        fsev_mb: mb(g(14), g(15))?,
        busy: int(16)?,
        slots: int(17)?,
        waiting: int(18)?,
    })
}

/// One history row (`parse_history_line`).
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryRow {
    pub end: f64,
    pub pid: i64,
    pub mode: String,
    pub wait: f64,
    pub run: f64,
    pub rc: String,
    pub mem: String,
    pub cwd: String,
    pub words: String,
    pub cmd: String,
}

impl HistoryRow {
    pub fn to_value(&self) -> Value {
        json!({"end": self.end, "pid": self.pid, "mode": self.mode, "wait": self.wait, "run": self.run,
               "rc": self.rc, "mem": self.mem, "cwd": self.cwd, "words": self.words, "cmd": self.cmd})
    }
}

/// `parse_history_line(line)`: tab-separated end, pid, mode, wait=, run=, rc=, mem=, cwd=, words, command.
pub fn parse_history_line(line: &str) -> Option<HistoryRow> {
    let body = line.trim_end_matches('\n');
    let parts: Vec<&str> = body.split('\t').collect();
    if parts.len() < 10 {
        return None;
    }
    let (y, mo, d, h, mi, s) = pytime::strptime_iso(parts.first()?)?;
    let end = pytime::mktime(y, mo, d, h, mi, s)?;
    let mut kv: Map<String, Value> = Map::new();
    for p in parts.get(3..8)? {
        let (k, v) = p.split_once('=').unwrap_or((p, ""));
        kv.insert(k.to_string(), Value::String(v.to_string()));
    }
    let get = |k: &str| kv.get(k).and_then(Value::as_str);
    let pid = py::parse_int(parts.get(1)?)?;
    let wait = finite_float(get("wait")?)?;
    let run = finite_float(get("run")?)?;
    let rc = get("rc")?.to_string();
    let mem = get("mem")?.to_string();
    let cwd = get("cwd")?
        .replace("\\t", "\t")
        .replace("\\n", "\n")
        .replace("\\\\", "\\");
    Some(HistoryRow {
        end,
        pid,
        mode: parts.get(2)?.to_string(),
        wait,
        run,
        rc,
        mem,
        cwd,
        words: parts.get(8)?.to_string(),
        cmd: parts.get(9..)?.join("\t"),
    })
}

/// A held slot (`busy` entry of `read_queue`).
#[derive(Debug, Clone, PartialEq)]
pub struct Busy {
    pub slot: String,
    pub mode: String,
    pub pid: Option<i64>,
    pub label: Option<String>,
    pub since: Option<f64>,
    pub kind: Option<String>,
}

/// A live ticket.
#[derive(Debug, Clone, PartialEq)]
pub struct Ticket {
    pub name: String,
    pub mode: String,
    pub age_s: Option<f64>,
    pub label: Option<String>,
    pub kind: Option<String>,
}

/// `read_queue`'s result.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct QueueRead {
    pub slots: Option<i64>,
    pub busy: Vec<Busy>,
    pub tickets: Vec<Ticket>,
    pub not_files: Vec<String>,
    pub unreadable: Vec<String>,
}

fn opt_f(v: Option<f64>) -> Value {
    v.map_or(Value::Null, |x| json!(x))
}

impl QueueRead {
    pub fn to_value(&self) -> Value {
        let busy: Vec<Value> = self
            .busy
            .iter()
            .map(|b| {
                json!({"slot": b.slot, "mode": b.mode, "pid": b.pid, "label": b.label, "since": opt_f(b.since),
                       "kind": b.kind})
            })
            .collect();
        let tickets: Vec<Value> = self
            .tickets
            .iter()
            .map(|t| json!({"name": t.name, "mode": t.mode, "age_s": opt_f(t.age_s), "label": t.label, "kind": t.kind}))
            .collect();
        json!({"slots": self.slots, "busy": busy, "tickets": tickets, "not_files": self.not_files,
               "unreadable": self.unreadable})
    }
}

/// The kind of a label or command: (text, mode) -> kind.
pub type KindOf<'a> = &'a dyn Fn(&str, Option<&str>) -> String;

fn mode_of(line: Option<&str>, default: &str) -> String {
    match line {
        Some(l) if matches!(l.get(..2), Some("S " | "W " | "X ")) => {
            l.get(..1).unwrap_or(default).to_string()
        }
        _ => default.to_string(),
    }
}

fn mtime(p: &Path) -> Option<f64> {
    let m = std::fs::metadata(p).ok()?.modified().ok()?;
    let d = m.duration_since(std::time::UNIX_EPOCH);
    Some(match d {
        Ok(d) => d.as_secs_f64(),
        Err(e) => -e.duration().as_secs_f64(),
    })
}

/// `read_queue(d, now, kind_of, slots_path)`: slots, busy holders and live tickets of a queue folder. Never writes
/// or unlinks anything. Err: the folder cannot be listed (Python's OSError).
pub fn read_queue(
    d: &Path,
    now: f64,
    kind_of: Option<KindOf<'_>>,
    slots_path: Option<&Path>,
) -> std::io::Result<QueueRead> {
    let sp = slots_path.map_or_else(|| d.join("slots"), Path::to_path_buf);
    let slots = std::fs::read(&sp)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|t| py::split_ws(&t).first().and_then(|w| py::parse_int(w)))
        .map(|n| n.clamp(1, 16));
    let mut out = QueueRead {
        slots,
        ..QueueRead::default()
    };
    let mut slot_names: Vec<(i64, String)> = Vec::new();
    for e in std::fs::read_dir(d)? {
        let name = e?.file_name().to_string_lossy().into_owned();
        if let Some(n) = name.strip_prefix(".slot.")
            && !n.is_empty()
            && n.bytes().all(|b| b.is_ascii_digit())
        {
            slot_names.push((n.parse::<i64>().unwrap_or(i64::MAX), name));
        }
    }
    slot_names.sort_by_key(|a| a.0);
    let names =
        std::iter::once(".gate.lock".to_string()).chain(slot_names.into_iter().map(|x| x.1));
    for name in names {
        let p = d.join(&name);
        let ps = p.to_string_lossy().into_owned();
        let (held, line, problem) = files::flock_held(&p);
        match problem {
            Some(NOT_A_FILE) => out.not_files.push(ps.clone()),
            Some(UNREADABLE) => out.unreadable.push(ps.clone()),
            _ => {}
        }
        if held {
            let mode = mode_of(line.as_deref(), "S");
            let pid = LABEL_PID_RE
                .as_ref()
                .and_then(|re| re.captures(line.as_deref().unwrap_or("")))
                .and_then(|c| c.get(1))
                .and_then(|m| py::parse_int(m.as_str()));
            let kind = kind_of.map(|k| k(line.as_deref().unwrap_or(""), Some(&mode)));
            out.busy.push(Busy {
                slot: name,
                mode,
                pid,
                label: line,
                since: mtime(&p),
                kind,
            });
        }
    }
    let qdir = d.join("queue");
    let mut entries: Vec<String> = match std::fs::read_dir(&qdir) {
        Ok(rd) => rd
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    };
    entries.sort();
    for name in entries {
        if name.starts_with('.') {
            continue;
        }
        let p = qdir.join(&name);
        let (held, line, problem) = files::flock_held(&p);
        match problem {
            Some(NOT_A_FILE) => out.not_files.push(p.to_string_lossy().into_owned()),
            Some(UNREADABLE) => out.unreadable.push(p.to_string_lossy().into_owned()),
            _ => {}
        }
        if !held {
            continue; // a dead ticket: the queue removes it; we only skip it
        }
        let born = name
            .split('-')
            .next()
            .and_then(py::parse_int)
            .map(born_seconds);
        let mode = mode_of(line.as_deref(), "O");
        let kind = kind_of.map(|k| k(line.as_deref().unwrap_or(""), Some(&mode)));
        out.tickets.push(Ticket {
            name,
            mode,
            age_s: born.map(|b| now - b),
            label: line,
            kind,
        });
    }
    Ok(out)
}

/// `int(name) / 1e9` (true division of an int by a float).
fn born_seconds(n: i64) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let x = n as f64;
    x / 1e9
}

/// One `kind_patterns` entry, compiled.
#[derive(Debug, Clone)]
pub struct KindPattern {
    pub re: Regex,
    pub kind: String,
}

/// The queue adapter object (`Queue(cfg)`).
#[derive(Debug, Clone)]
pub struct Queue {
    pub cfg: Map<String, Value>,
    pub dir: String,
    pub patterns: Vec<KindPattern>,
    /// The program that runs the launcher script, before the script's path (Python: `[sys.executable, "-I"]`).
    /// The launcher is the queue's own program (profile `queue.launcher`, in the queue folder), not mm code, so it
    /// cannot become a hidden `mm __verb`; the default is MM_PYTHON, else `python3`, with `-I`. Injectable
    /// ([`Queue::with_interpreter`]) for tests and for the binary's choice.
    pub interpreter: Vec<String>,
}

/// The default launcher interpreter: MM_PYTHON, else `python3` resolved on PATH (an absolute path, as Python's
/// `sys.executable` is, so the supervisor's process checks can compare it), else the bare name; and `-I`.
pub fn default_interpreter() -> Vec<String> {
    let exe = paths::env_var("MM_PYTHON")
        .or_else(|| which("python3", paths::env_var("PATH").as_deref()))
        .unwrap_or_else(|| "python3".to_string());
    vec![exe, "-I".to_string()]
}

/// `shutil.which(name, path=path)` for a bare name: the first PATH entry holding an executable regular file of
/// that name (an empty entry is the current folder).
pub fn which(name: &str, path: Option<&str>) -> Option<String> {
    path?.split(':').find_map(|dir| {
        let dir = if dir.is_empty() { "." } else { dir };
        let cand = paths::join(dir, name);
        let regular = std::fs::metadata(&cand).is_ok_and(|m| m.is_file());
        (regular && rustix::fs::access(cand.as_str(), rustix::fs::Access::EXEC_OK).is_ok())
            .then_some(cand)
    })
}

fn cfg_str<'a>(cfg: &'a Map<String, Value>, key: &str, default: &'a str) -> &'a str {
    cfg.get(key).and_then(Value::as_str).unwrap_or(default)
}

/// A Python pattern from the profile as a Rust regex. Err: E_PROFILE (Python raises re.error).
pub fn compile_pattern(p: &str, what: &str) -> Result<Regex, MmError> {
    Regex::new(p).map_err(|_| {
        MmError::new(
            "E_PROFILE",
            format!("{what} is not a usable pattern: {}", py::repr_str(p)),
            "use a regular expression without look-around or back-references",
        )
    })
}

impl Queue {
    pub fn new(cfg: &Map<String, Value>) -> Result<Queue, MmError> {
        let dir = match cfg.get("dir") {
            Some(Value::String(d)) => paths::expand(d, &[]),
            _ => {
                return Err(MmError::new(
                    "E_PROFILE",
                    "queue dir is missing",
                    "set [queue] dir in the profile",
                ));
            }
        };
        let mut patterns = Vec::new();
        if let Some(Value::Array(list)) = cfg.get("kind_patterns") {
            for item in list {
                let (Some(p), Some(k)) = (
                    item.get(0).and_then(Value::as_str),
                    item.get(1).and_then(Value::as_str),
                ) else {
                    return Err(MmError::new(
                        "E_PROFILE",
                        "a queue kind_patterns entry is not [pattern, kind]",
                        "correct [queue] kind_patterns",
                    ));
                };
                patterns.push(KindPattern {
                    re: compile_pattern(p, "a queue kind pattern")?,
                    kind: k.to_string(),
                });
            }
        }
        Ok(Queue {
            cfg: cfg.clone(),
            dir,
            patterns,
            interpreter: default_interpreter(),
        })
    }

    /// The same queue with another launcher interpreter (its argv before the script's path).
    #[must_use]
    pub fn with_interpreter(mut self, argv: Vec<String>) -> Self {
        self.interpreter = argv;
        self
    }

    pub fn slots_path(&self) -> PathBuf {
        PathBuf::from(paths::join(
            &self.dir,
            cfg_str(&self.cfg, "slots_file", "slots"),
        ))
    }

    pub fn sample_log(&self) -> PathBuf {
        PathBuf::from(paths::join(
            &self.dir,
            cfg_str(&self.cfg, "sample_log", "load.log"),
        ))
    }

    pub fn history_log(&self) -> PathBuf {
        PathBuf::from(paths::join(
            &self.dir,
            cfg_str(&self.cfg, "history_log", "history.log"),
        ))
    }

    /// `kind_of(text, mode)`.
    pub fn kind_of(&self, text_: &str, mode: Option<&str>) -> String {
        match mode {
            Some("W") => return cfg_str(&self.cfg, "wide_mode_kind", "wide").to_string(),
            Some("X") => return cfg_str(&self.cfg, "exclusive_mode_kind", "exclusive").to_string(),
            _ => {}
        }
        for p in &self.patterns {
            if text::search(&p.re, text_).is_some() {
                return p.kind.clone();
            }
        }
        "other".to_string()
    }

    /// `read(now)`.
    pub fn read(&self, now: f64) -> std::io::Result<QueueRead> {
        let kind = |t: &str, m: Option<&str>| self.kind_of(t, m);
        read_queue(
            Path::new(&self.dir),
            now,
            Some(&kind),
            Some(&self.slots_path()),
        )
    }

    /// `last_sample(now)`: the sampler's newest line as a sample, with its age in seconds.
    pub fn last_sample(&self, now: f64) -> (Option<LoadSample>, Option<f64>) {
        let log = self.sample_log();
        let ll = files::last_line(&log, 4096);
        let year = local_year(now);
        let lp = match (ll.as_deref(), year) {
            (Some(l), Some(y)) if !l.is_empty() => parse_load_line(Some(l), y),
            _ => None,
        };
        (lp, mtime(&log).map(|m| now - m))
    }

    /// `medians(max_bytes)`: median run minutes per kind from the newest history rows (rc 0 only).
    pub fn medians(&self, max_bytes: u64) -> Map<String, Value> {
        use std::io::{Read, Seek, SeekFrom};
        let f = self.history_log();
        let Ok(mut fh) = std::fs::File::open(&f) else {
            return Map::new();
        };
        let size = fh.metadata().map(|m| m.len()).unwrap_or(0);
        let mut buf = Vec::new();
        if fh
            .seek(SeekFrom::Start(size.saturating_sub(max_bytes)))
            .is_err()
            || fh.read_to_end(&mut buf).is_err()
        {
            return Map::new();
        }
        let data = String::from_utf8_lossy(&buf).into_owned();
        let mut runs: Vec<(String, Vec<f64>)> = Vec::new();
        for line in text::split_lines(&data).into_iter().skip(1) {
            let Some(c) = parse_history_line(line) else {
                continue;
            };
            if c.rc != "0" {
                continue;
            }
            let k = self.kind_of(&c.cmd, Some(&c.mode));
            match runs.iter_mut().find(|(n, _)| *n == k) {
                Some((_, v)) => v.push(c.run / 60.0),
                None => runs.push((k, vec![c.run / 60.0])),
            }
        }
        runs.into_iter()
            .filter_map(|(k, v)| median(v).map(|m| (k, json!(m))))
            .collect()
    }

    /// `slot_file(name)`: the file of a busy entry's slot.
    pub fn slot_file(&self, name: &str) -> PathBuf {
        let base = name.rsplit('/').next().unwrap_or(name);
        PathBuf::from(paths::join(&self.dir, base))
    }

    /// The launcher's path, when the profile names one.
    pub fn launcher_path(&self) -> Option<String> {
        match self.cfg.get("launcher") {
            Some(Value::String(l)) => Some(paths::join(&self.dir, l)),
            _ => None,
        }
    }

    /// `launcher()`: the interpreter argv ([`Queue::interpreter`]) and the launcher script.
    pub fn launcher(&self) -> Vec<String> {
        let mut v = self.interpreter.clone();
        v.push(self.launcher_path().unwrap_or_else(|| self.dir.clone()));
        v
    }

    /// `runs_launcher(argv, cwd)`: a process's argument list runs this queue's launcher (real paths compared).
    pub fn runs_launcher(&self, argv: &[String], cwd: Option<&dyn Fn() -> Option<String>>) -> bool {
        let Some(launcher) = self.launcher_path() else {
            return false;
        };
        if argv.len() < 2 || !py::truthy(self.cfg.get("launcher").unwrap_or(&Value::Null)) {
            return false;
        }
        for w in argv.iter().skip(1) {
            if w.starts_with('-') {
                if w.chars().count() > 1 && w.chars().skip(1).all(|c| NO_VALUE_FLAGS.contains(c)) {
                    continue;
                }
                return false;
            }
            let mut w = w.clone();
            if !w.starts_with('/') {
                let base = cwd.and_then(|f| f());
                match base {
                    Some(b) if b.starts_with('/') => w = paths::join(&b, &w),
                    _ => return false,
                }
            }
            return paths::realpath(&w) == paths::realpath(&launcher);
        }
        false
    }

    pub fn exclusive_argv(&self, cmd: &[String]) -> Vec<String> {
        let mut v = self.launcher();
        v.extend(["--exclusive".to_string(), "--".to_string()]);
        v.extend(cmd.iter().cloned());
        v
    }

    pub fn exclusive_env(&self) -> Map<String, Value> {
        match self.cfg.get("exclusive_env") {
            Some(Value::Object(m)) => m.clone(),
            _ => Map::new(),
        }
    }

    pub fn shared_argv(&self, cmd: &[String]) -> Vec<String> {
        let mut v = self.launcher();
        v.push("--".to_string());
        v.extend(cmd.iter().cloned());
        v
    }
}

/// `time.localtime(now).tm_year`.
pub fn local_year(now: f64) -> Option<i64> {
    if !now.is_finite() {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    let ts = jiff::Timestamp::from_second(now.floor() as i64).ok()?;
    Some(i64::from(ts.to_zoned(jiff::tz::TimeZone::system()).year()))
}

/// `statistics.median`.
fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n % 2 == 1 {
        v.get(n / 2).copied()
    } else {
        Some((v.get((n / 2).saturating_sub(1))? + v.get(n / 2)?) / 2.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python3_is_found_on_path() {
        let d = std::env::temp_dir().join(format!("mm-c9-which-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("a")).unwrap();
        std::fs::create_dir_all(d.join("b")).unwrap();
        // a non-executable file is skipped; the first executable one wins
        std::fs::write(d.join("a/python3"), "").unwrap();
        std::fs::write(d.join("b/python3"), "#!/bin/sh\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(d.join("b/python3"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let path = format!("{}:{}", d.join("a").display(), d.join("b").display());
        assert_eq!(
            which("python3", Some(&path)),
            Some(d.join("b/python3").display().to_string())
        );
        assert_eq!(
            which("python3", Some(&d.join("a").display().to_string())),
            None
        );
        assert_eq!(which("python3", None), None);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn launcher_interpreter_is_injectable() {
        let cfg = serde_json::json!({"dir": "/q", "launcher": "run.py"});
        let q = Queue::new(cfg.as_object().unwrap())
            .unwrap()
            .with_interpreter(vec!["/bin/mm".into(), "__x".into()]);
        assert_eq!(
            q.shared_argv(&["make".into()]),
            vec!["/bin/mm", "__x", "/q/run.py", "--", "make"]
        );
        assert_eq!(
            q.exclusive_argv(&["make".into()]),
            vec!["/bin/mm", "__x", "/q/run.py", "--exclusive", "--", "make"]
        );
    }

    #[test]
    fn load_and_history_lines() {
        let l = "10-05 14:03 load 1.50 2.00 2.50 free 40% swap 512M comp 1.5G sys 12.5% fsev 100K slots 2/4 waiting 1";
        let s = parse_load_line(Some(l), 2026).unwrap();
        assert_eq!(
            (
                s.load1,
                s.swap_used_mb,
                s.comp_mb,
                s.fsev_mb,
                s.busy,
                s.slots,
                s.waiting
            ),
            (1.5, 512.0, 1536.0, 100.0 / 1024.0, 2, 4, 1)
        );
        assert!(parse_load_line(Some("junk"), 2026).is_none());
        assert!(parse_load_line(None, 2026).is_none());
        let h = "2026-10-05T14:03:00\t123\tS\twait=1.5\trun=60\trc=0\tmem=1G\tcwd=/a\\tb\twords\tgo\ttest";
        let r = parse_history_line(h).unwrap();
        assert_eq!(
            (r.pid, r.wait, r.run, r.cwd.as_str(), r.cmd.as_str()),
            (123, 1.5, 60.0, "/a\tb", "go\ttest")
        );
        assert!(parse_history_line("a\tb").is_none());
    }

    #[test]
    fn a_non_finite_number_makes_the_row_invalid() {
        // R4 B5: never "run": null; the row (or sample) is dropped as for any unparsable value
        let h = "2026-10-05T14:03:00\t123\tS\twait=1.5\trun=RUN\trc=0\tmem=1G\tcwd=/a\twords\tgo";
        for bad in ["nan", "inf", "-Infinity", "1e400"] {
            assert!(
                parse_history_line(&h.replace("RUN", bad)).is_none(),
                "{bad}"
            );
        }
        assert!(parse_history_line(&h.replace("RUN", "60")).is_some());
        let big = "9".repeat(400);
        let l = "10-05 14:03 load L 2.00 2.50 free 40% swap 512M comp 1.5G sys 12.5% fsev 100K slots 2/4 waiting 1";
        assert!(parse_load_line(Some(&l.replace(" L ", &format!(" {big} "))), 2026).is_none());
        let swap = l
            .replace(" L ", " 1.0 ")
            .replace("512M", &format!("{big}G"));
        assert!(parse_load_line(Some(&swap), 2026).is_none());
        assert!(parse_load_line(Some(&l.replace(" L ", " 1.0 ")), 2026).is_some());
    }

    #[test]
    fn medians_as_python() {
        assert_eq!(median(vec![3.0, 1.0, 2.0, 10.0]), Some(2.5));
        assert_eq!(median(vec![3.0]), Some(3.0));
        assert_eq!(median(vec![]), None);
    }
}
