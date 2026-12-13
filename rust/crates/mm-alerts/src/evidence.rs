// SPDX-License-Identifier: Apache-2.0
//! Evidence bundles for a read-only investigator agent (core/mmevidence.py).
//!
//! A bundle is a folder evidence/<NN>/ in the data folder (a ring of evidence.slots folders, the oldest reused)
//! with the facts of one alert: alert.json (the question, the hypotheses, the time window), metrics.csv rows of
//! the window, the queue's sampler and history tails, the queue, ps top lists with the slot trees marked, kernel
//! memorystatus lines of the window, the platform readings (or a note that they are skipped), the usage state, the
//! pool summary and sizes. state/evidence-index.json maps alert seq and key to the folder. Every text is masked
//! before it is written and cleaned line by line (C-22, C-23); each JSON file holds masked and cleaned strings.
//!
//! The process list, the reading commands and the queue come from the caller (`EvidenceHost`, `EvidenceQueue`),
//! so this crate runs no command itself.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::base::{self, MmError, Settings};
use crate::display::{Record, shown_command};
use crate::pyfmt::{self, f};

/// One row of the process list (mmread.read_ps).
#[derive(Debug, Clone, PartialEq)]
pub struct Proc {
    pub pid: i64,
    pub ppid: i64,
    pub rss_mb: f64,
    pub cpu: f64,
    pub comm: String,
}

/// The machine side of a bundle (mmread and mmplat in Python).
pub trait EvidenceHost {
    /// mmread.read_ps(): None when ps is missing or fails.
    fn read_ps(&self) -> Option<Vec<Proc>>;
    /// mmplat EVIDENCE_ARGVS (vm_stat, sysctl, memory_pressure on macOS; none on Linux).
    fn evidence_argvs(&self) -> Vec<Vec<String>>;
    /// mmread.run(argv, timeout): (returncode, stdout); (None, "") when it cannot run or times out.
    fn run(&self, argv: &[String], timeout_s: f64) -> (Option<i64>, String);
    /// mmplat.PLATFORM
    fn platform(&self) -> String;
}

/// The queue adapter's side of a bundle.
pub trait EvidenceQueue {
    fn sample_log(&self) -> PathBuf;
    fn history_log(&self) -> PathBuf;
    /// queue.read(now); Err(text) is Python's OSError (its `str(e)`).
    fn read(&self, now: f64) -> Result<Value, String>;
}

/// What one bundle is made from (mmevidence.bundle's arguments).
pub struct Bundle<'a> {
    /// The alert record (from AlertStore.pushed or alerts-state).
    pub rec: &'a Record,
    pub now: f64,
    /// The data folder (mmcore.path).
    pub data_dir: &'a Path,
    /// mmcore.machine_id(extra.profile)
    pub machine_id: &'a str,
    pub queue: Option<&'a dyn EvidenceQueue>,
    pub host: &'a dyn EvidenceHost,
    /// The ring folder to use ("00".."NN"); None: an empty one, else the oldest.
    pub slot: Option<&'a str>,
    /// extra["sizes"]
    pub sizes: Option<&'a Value>,
    pub usage_file: Option<&'a Path>,
}

impl std::fmt::Debug for Bundle<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bundle")
            .field("rec", &self.rec)
            .field("now", &self.now)
            .finish_non_exhaustive()
    }
}

/// The ring slot to use: an empty one, else the one written longest ago (None when n is 0).
fn pick_slot(ev: &Path, n: i64) -> Result<Option<String>, MmError> {
    std::fs::create_dir_all(ev).map_err(|e| base::io_err(ev, &e))?;
    let mut best: Option<(String, std::time::SystemTime)> = None;
    for i in 0..n.max(0) {
        let name = format!("{i:02}");
        let t = std::fs::metadata(ev.join(&name).join("alert.json")).and_then(|m| m.modified());
        let Ok(t) = t else { return Ok(Some(name)) };
        if best.as_ref().is_none_or(|(_, bt)| t < *bt) {
            best = Some((name, t));
        }
    }
    Ok(best.map(|(n, _)| n))
}

/// The last n lines of a file (its last max_bytes), split at "\n" only.
fn tail_lines(file: &Path, n: usize, max_bytes: u64) -> Vec<String> {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut fh = std::fs::File::open(file)?;
        let size = fh.metadata()?.len();
        fh.seek(SeekFrom::Start(size.saturating_sub(max_bytes)))?;
        let mut raw = Vec::new();
        fh.read_to_end(&mut raw)?;
        Ok(raw)
    };
    let Ok(raw) = read() else { return Vec::new() };
    let lines = base::split_lines(&String::from_utf8_lossy(&raw));
    let skip = lines.len().saturating_sub(n);
    lines.into_iter().skip(skip).collect()
}

const TAIL_MAX: u64 = 1 << 20;

/// shutil.rmtree(p, ignore_errors=True): a real folder goes; a link or a file stays (rmtree refuses them).
fn rmtree_quiet(p: &Path) {
    if std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()) {
        let _ = std::fs::remove_dir_all(p);
    }
}

/// `float(json.loads(line).get("seen"))`, None where Python's `_seen` catches the error; Err where Python reads
/// a value that the port cannot hold (PORT.md, JSON numbers).
fn seen(line: &str) -> Result<Option<f64>, MmError> {
    let v = match mm_base::pyjson::loads(line) {
        Ok(v) => v,
        Err(e) if mm_base::fs::is_port_restriction(&e) => return Err(e),
        Err(_) => return Ok(None),
    };
    let Some(m) = v.as_object() else {
        return Ok(None);
    };
    Ok(match m.get("seen") {
        Some(Value::Number(n)) => Some(mm_base::pyjson::number_to_f64(n)?), // Python: OverflowError
        Some(Value::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
        Some(Value::String(s)) => mm_base::py::parse_float(s),
        _ => None,
    })
}

/// mmread.descendants(procs, root_pid). A ps snapshot with a loop under the root (a pid that is its own
/// ancestor) is an error: the Python walk never ends there (an exception in PORT.md).
fn descendants(procs: &[Proc], root: i64) -> Result<Vec<i64>, MmError> {
    let mut kids: HashMap<i64, Vec<i64>> = HashMap::new();
    for p in procs {
        kids.entry(p.ppid).or_default().push(p.pid);
    }
    // find a loop first: a depth-first walk over distinct parent -> child links
    let mut done: HashSet<i64> = HashSet::new();
    let mut path: HashSet<i64> = HashSet::new();
    let mut stack: Vec<(i64, usize)> = vec![(root, 0)];
    path.insert(root);
    while let Some(top) = stack.last_mut() {
        let (pid, i) = *top;
        let child = kids.get(&pid).and_then(|k| k.get(i)).copied();
        top.1 = i.saturating_add(1);
        match child {
            Some(c) if path.contains(&c) => {
                return Err(MmError::new(
                    "E_EVIDENCE",
                    format!("the process list has a loop at pid {c}"),
                    "read the process list again",
                ));
            }
            Some(c) if done.contains(&c) => {}
            Some(c) => {
                path.insert(c);
                stack.push((c, 0));
            }
            None => {
                path.remove(&pid);
                done.insert(pid);
                stack.pop();
            }
        }
    }
    let mut out = Vec::new();
    let mut todo = vec![root];
    while let Some(pid) = todo.pop() {
        out.push(pid);
        if let Some(k) = kids.get(&pid) {
            todo.extend(k);
        }
    }
    Ok(out)
}

/// The most characters bundle reads from the usage file (Python `f.read(200000)`).
const USAGE_CHARS: usize = 200_000;

/// `json.loads(open(usage_file).read(200000))`, `{}` where Python catches the error (OSError, TypeError,
/// ValueError: no file, text that is not UTF-8 or not JSON). The read is bounded: at most 4 bytes a character.
fn read_usage(p: Option<&Path>) -> Result<Value, MmError> {
    let Some(p) = p else {
        return Ok(json!({}));
    };
    let Ok(f) = std::fs::File::open(p) else {
        return Ok(json!({}));
    };
    let mut raw = Vec::new();
    #[allow(clippy::cast_possible_truncation)]
    let max = (USAGE_CHARS as u64).saturating_mul(4);
    if f.take(max).read_to_end(&mut raw).is_err() {
        return Ok(json!({}));
    }
    let text = match std::str::from_utf8(&raw) {
        Ok(t) => t,
        Err(e) => {
            // the valid prefix serves when it already holds the characters Python reads
            let ok = raw
                .get(..e.valid_up_to())
                .and_then(|b| std::str::from_utf8(b).ok())
                .unwrap_or("");
            if ok.chars().count() < USAGE_CHARS {
                return Ok(json!({}));
            }
            ok
        }
    };
    let cut = text
        .char_indices()
        .nth(USAGE_CHARS)
        .map_or(text, |(i, _)| text.get(..i).unwrap_or(text));
    match mm_base::pyjson::loads(cut) {
        Ok(v) => Ok(v),
        Err(e) if mm_base::fs::is_port_restriction(&e) => Err(e),
        Err(_) => Ok(json!({})),
    }
}

/// `mmcore.read_json(target, {}) or {}`; Err for the port's JSON restrictions.
fn read_json_or_empty(target: &Path) -> Result<Value, MmError> {
    Ok(mm_base::fs::read_json_checked(target)?
        .filter(pyfmt::truthy)
        .unwrap_or_else(|| json!({})))
}

struct Writer {
    tmp: PathBuf,
}

impl Writer {
    fn write(&self, name: &str, text: &str) -> Result<(), MmError> {
        let p = self.tmp.join(name);
        std::fs::write(&p, text).map_err(|e| base::io_err(&p, &e))
    }

    /// A text file: masked (its quotes kept), then cut and cleaned line by line; tabs=true keeps the tabs.
    fn put(&self, name: &str, text: &str, tabs: bool) -> Result<(), MmError> {
        let t = base::log_text(&base::mask_keep_quotes(text), if tabs { "\t" } else { "" });
        let t = if t.ends_with('\n') || t.is_empty() {
            t
        } else {
            format!("{t}\n")
        };
        self.write(name, &t)
    }

    fn put_lines(&self, name: &str, lines: &[String]) -> Result<(), MmError> {
        self.write(
            name,
            &lines.iter().map(|l| format!("{l}\n")).collect::<String>(),
        )
    }

    /// A JSON file: every string masked and cleaned (unless the caller did it).
    fn put_json(&self, name: &str, obj: &Value, cleaned: bool) -> Result<(), MmError> {
        let o = if cleaned {
            obj.clone()
        } else {
            base::clean_obj(&base::mask_obj(obj))
        };
        self.write(name, &format!("{}\n", base::dumps_indent1(&o)))
    }
}

const FILES: [&str; 12] = [
    "metrics.csv",
    "load.log",
    "history.log",
    "queue.json",
    "ps.txt",
    "kernel.jsonl",
    "readings.txt",
    "usage.json",
    "github.json",
    "sizes.json",
    "status.json",
    "decisions.log",
];

/// mmevidence.bundle: write one bundle for an alert record. Returns its folder.
pub fn bundle(b: &Bundle<'_>, s: &Settings) -> Result<PathBuf, MmError> {
    let win = s.num("evidence.window_minutes")? * 60.0;
    // the times first: a time the port cannot write fails the bundle before any folder is made
    let now = b.now;
    let t_from = base::now_local(now - win)?;
    let t_now = base::now_local(now)?;
    let idx_time = mm_base::pyjson::float_value(now)?;
    let ev = b.data_dir.join("evidence");
    let slot = match b.slot.filter(|x| !x.is_empty()) {
        Some(x) => x.to_string(),
        None => pick_slot(&ev, s.int("evidence.slots")?)?.ok_or_else(|| {
            MmError::new("E_EVIDENCE", "evidence.slots is 0", "set evidence.slots")
        })?,
    };
    let d = ev.join(&slot);
    let mut tmp_name = d.as_os_str().to_owned();
    tmp_name.push(".new");
    let tmp = PathBuf::from(tmp_name);
    rmtree_quiet(&tmp);
    if let Some(parent) = tmp.parent() {
        std::fs::create_dir_all(parent).map_err(|e| base::io_err(parent, &e))?;
    }
    std::fs::create_dir(&tmp).map_err(|e| base::io_err(&tmp, &e))?;
    let w = Writer { tmp: tmp.clone() };
    let rec = b.rec;
    let path = |parts: &[&str]| {
        parts
            .iter()
            .fold(b.data_dir.to_path_buf(), |p, x| p.join(x))
    };

    let empty = Map::new();
    let inv = match pyfmt::or(rec.get("investigate")) {
        Some(Value::Object(m)) => m,
        Some(other) => {
            return Err(pyfmt::input_err(format!(
                "investigate is a {}",
                pyfmt::type_name(other)
            )));
        }
        None => &empty,
    };
    let mut alert = Map::new();
    for k in ["seq", "key", "name", "level", "text", "time"] {
        alert.insert(k.into(), rec.get(k).cloned().unwrap_or(Value::Null));
    }
    let doc = json!({
        "alert": alert,
        "question": inv.get("question").cloned().unwrap_or(Value::Null),
        "hypotheses": inv.get("hypotheses").cloned().unwrap_or_else(|| json!([])),
        "window": [t_from, t_now],
        "made": t_now,
        "machine_id": b.machine_id,
        "schema_version": base::SCHEMA_VERSION,
        "files": FILES,
    });
    let mut doc = base::clean_obj(&base::mask_obj(&doc));
    // the command as every output shows it (shown_command: none when withheld or controlled); its own `|` kept
    if let Some(Value::Object(a)) = doc.get_mut("alert") {
        a.insert(
            "command".into(),
            shown_command(rec.get("command")).map_or(Value::Null, Value::String),
        );
    }
    w.put_json("alert.json", &doc, true)?;

    // metrics of the window: a row every schedule.metrics_s, so as many lines as its shortest setting writes
    let want = (win / base::metrics_s_min()?).ceil() + 5.0;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let want = if want.is_finite() && want > 400.0 {
        want as usize
    } else {
        400
    };
    let rows = tail_lines(&path(&["metrics.csv"]), want, TAIL_MAX);
    let mut out: Vec<String> = match rows.first() {
        Some(r) if r.starts_with("time,") => vec![r.clone()],
        _ => vec!["time,...".into()],
    };
    let since = pyfmt::head(&t_from, 19);
    out.extend(rows.iter().filter(|r| pyfmt::head(r, 19) >= since).cloned());
    w.put("metrics.csv", &out.join("\n"), false)?;

    let mut q: Value = Value::Null;
    if let Some(queue) = b.queue {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let n = (win / 60.0).trunc().max(0.0) as usize;
        w.put(
            "load.log",
            &tail_lines(&queue.sample_log(), n.saturating_add(5), TAIL_MAX).join("\n"),
            true,
        )?;
        w.put(
            "history.log",
            &tail_lines(&queue.history_log(), 60, TAIL_MAX).join("\n"),
            true,
        )?;
        q = match queue.read(now) {
            Ok(v) => v,
            Err(e) => json!({"error": e}),
        };
    }
    w.put_json("queue.json", &q, false)?;

    let procs = b.host.read_ps().unwrap_or_default();
    let mut marks: HashMap<i64, String> = HashMap::new();
    if let Value::Object(qm) = &q {
        for e in pyfmt::items(qm.get("busy"))? {
            let e = pyfmt::dict(e)?;
            let Some(pid) = pyfmt::or(e.get("pid")) else {
                continue;
            };
            let Some(pid) = pid.as_i64() else { continue };
            for p in descendants(&procs, pid)? {
                marks.insert(p, pyfmt::s_opt(pyfmt::get(e, "slot")));
            }
        }
    }
    let mut lines = vec![
        "# top 25 by memory (MB), then top 25 by CPU (%); slot= marks a queue call's process tree"
            .to_string(),
    ];
    for (title, by_mem) in [("memory", true), ("cpu", false)] {
        lines.push(format!("## by {title}"));
        let mut sorted: Vec<&Proc> = procs.iter().collect();
        let key = |p: &Proc| if by_mem { p.rss_mb } else { p.cpu };
        sorted.sort_by(|a, b| {
            key(b)
                .partial_cmp(&key(a))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for p in sorted.into_iter().take(25) {
            let mark = marks
                .get(&p.pid)
                .map(|m| format!("  slot={m}"))
                .unwrap_or_default();
            lines.push(format!(
                "{:>7} {:>7} {:>9} MB {:>6}% {}{mark}",
                p.pid,
                p.ppid,
                f(p.rss_mb, 0),
                f(p.cpu, 1),
                base::quoted(&p.comm)
            ));
        }
    }
    w.put("ps.txt", &lines.join("\n"), false)?;

    // each record decoded, its strings cleaned, encoded again: a JSON line is never cut or masked as text
    let mut kl = Vec::new();
    for l in tail_lines(&path(&["state", "kernel.jsonl"]), 200, TAIL_MAX) {
        if seen(&l)?.is_some_and(|t| now - t <= win)
            && let Some(v) = base::loads(&l)
        {
            kl.push(base::dumps(&base::clean_obj(&base::mask_obj(&v)), false));
        }
    }
    w.put_lines("kernel.jsonl", &kl)?;

    let mut rd = Vec::new();
    for argv in b.host.evidence_argvs() {
        let (rc, outp) = b.host.run(&argv, 20.0);
        let rc = rc.map_or_else(|| "None".to_string(), |r| r.to_string());
        rd.push(format!(
            "$ {}  (rc={rc})\n{}",
            argv.join(" "),
            outp.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
        ));
    }
    let readings = if rd.is_empty() {
        format!(
            "# skipped: no reading commands on {} yet",
            b.host.platform()
        )
    } else {
        rd.join("\n\n")
    };
    w.put("readings.txt", &readings, false)?;

    let usage = read_usage(b.usage_file)?;
    w.put_json("usage.json", &usage, false)?;
    let gh = read_json_or_empty(&path(&["state", "github.json"]))?;
    let gh = pyfmt::dict(&gh)?;
    let mut ghs = Map::new();
    for k in ["time", "runs", "billing", "errors", "watched"] {
        ghs.insert(k.into(), gh.get(k).cloned().unwrap_or(Value::Null));
    }
    w.put_json("github.json", &Value::Object(ghs), false)?;
    let sizes = b
        .sizes
        .filter(|v| pyfmt::truthy(v))
        .cloned()
        .unwrap_or_else(|| json!({}));
    w.put_json("sizes.json", &sizes, false)?;
    let status = read_json_or_empty(&path(&["status.json"]))?;
    w.put_json("status.json", &status, false)?;
    w.put(
        "decisions.log",
        &tail_lines(&path(&["state", "decisions.log"]), 40, TAIL_MAX).join("\n"),
        false,
    )?;
    rmtree_quiet(&d);
    std::fs::rename(&tmp, &d).map_err(|e| base::io_err(&d, &e))?;

    let _lock = base::lock(&path(&["state", "evidence.lock"]))?;
    let idx_file = path(&["state", "evidence-index.json"]);
    let idx = read_json_or_empty(&idx_file)?;
    let idx = pyfmt::dict(&idx)?;
    let mut kept = Map::new();
    for (k, v) in idx {
        let vs = pyfmt::dict(v)?.get("slot");
        if vs.and_then(Value::as_str) != Some(slot.as_str()) {
            kept.insert(k.clone(), v.clone());
        }
    }
    let id = pyfmt::or(rec.get("seq"))
        .or_else(|| rec.get("key"))
        .map_or_else(|| "None".to_string(), pyfmt::s);
    kept.insert(
        id,
        json!({"slot": slot, "key": rec.get("key").cloned().unwrap_or(Value::Null), "time": idx_time}),
    );
    base::write_atomic(&idx_file, &base::dumps(&Value::Object(kept), true))?;
    Ok(d)
}

/// mmevidence.folder_for: the bundle folder of an alert seq (compared as text) or key.
/// Err for the port's JSON restrictions on the index, and where Python raises (an index that is not a dict of
/// dicts, a hit without a slot).
pub fn folder_for(
    data_dir: &Path,
    seq: Option<&Value>,
    key: Option<&str>,
) -> Result<Option<PathBuf>, MmError> {
    let idx = read_json_or_empty(&data_dir.join("state").join("evidence-index.json"))?;
    let seq_text = seq.map(pyfmt::s);
    for (k, v) in pyfmt::dict(&idx)? {
        let hit = seq_text.as_deref() == Some(k.as_str())
            || (key.is_some() && pyfmt::dict(v)?.get("key").and_then(Value::as_str) == key);
        if hit {
            let slot = pyfmt::dict(v)?
                .get("slot")
                .ok_or_else(|| pyfmt::input_err("an evidence index entry has no slot"))?;
            return Ok(Some(data_dir.join("evidence").join(pyfmt::s(slot))));
        }
    }
    Ok(None)
}
