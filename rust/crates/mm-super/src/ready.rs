// SPDX-License-Identifier: Apache-2.0
//! `core/mmready.py`: ready work. The profile's `ready_work_dir` holds one JSON file per owner of work that waits for
//! this machine, `{"owner": str, "updated": ISO-8601 time, "ready_units": int >= 0, "next": str}`. The supervisor
//! reads it each tick; mm-alerts turns the result into IDLE_WITH_WORK (free slots while ready work waits) and
//! READY_WORK_STALE (a file that is old or bad). Readings only: nothing here acts.
//!
//! The idle timer's start survives a restart in state/ready-work.json (`{"since": number|null}`). Its reader is a
//! control reader: a missing file is "no record"; a file that exists but does not read is an error, never "no
//! record". Read only from a local disk: a read on a stalled network file system blocks.

use std::io::{self, Read};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};

use mm_base::{MmError, pyjson};
use rustix::fs::{FileType, Mode, OFlags};
use rustix::io::Errno;
use serde_json::{Map, Value};

use crate::files::dpath;

/// Bytes of one owner file; a larger file is bad.
pub const FILE_MAX: usize = 64 << 10;
/// Owner files read per scan (by sorted name), besides the listed owners; more is one alert.
pub const FILES_MAX: usize = 64;
/// Directory entries of any kind looked at per scan; more is one alert (the listing stopped).
pub const LIST_MAX: usize = 4096;
/// An `updated` time further ahead than this (s) is bad.
pub const FUTURE_S: f64 = 300.0;
pub const UNITS_MAX: i64 = 1_000_000_000;
pub const OWNER_MAX: i64 = 40;
pub const NEXT_MAX: i64 = 120;
pub const WHY_MAX: i64 = 120;
/// The timer record in the data folder's state/.
pub const STATE_NAME: &str = "ready-work.json";
pub const STATE_MAX: usize = 4096;
/// The JSON nesting limit of the strict reader (mmfleet.MAX_DEPTH).
pub const MAX_DEPTH: usize = 32;
pub const LINK_WHY: &str = "is a link (links are not followed)";
pub const MISSING_WHY: &str = "is missing";

/// `mmready.NAME.fullmatch(name)`: `[A-Za-z0-9][A-Za-z0-9._-]{0,63}\.json`.
pub fn name_ok(name: &str) -> bool {
    name.strip_suffix(".json")
        .is_some_and(mm_base::profile::ready_owner_name_ok)
}

/// One owner record: `{file, stem, owner, units, age_min, state (ok|stale|bad|missing), why, next}`.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnerRec {
    pub file: String,
    pub stem: String,
    pub owner: String,
    pub units: i64,
    pub age_min: Option<f64>,
    pub state: String,
    pub why: Option<String>,
    pub next: String,
}

impl OwnerRec {
    fn bad(file: &str, stem: &str, owner: &str) -> OwnerRec {
        OwnerRec {
            file: file.into(),
            stem: stem.into(),
            owner: owner.into(),
            units: 0,
            age_min: None,
            state: "bad".into(),
            why: None,
            next: String::new(),
        }
    }

    /// The record as the snapshot holds it (Python's key order).
    pub fn to_value(&self) -> Result<Value, MmError> {
        let mut m = Map::new();
        m.insert("file".into(), Value::from(self.file.clone()));
        m.insert("stem".into(), Value::from(self.stem.clone()));
        m.insert("owner".into(), Value::from(self.owner.clone()));
        m.insert("units".into(), Value::from(self.units));
        m.insert("age_min".into(), opt_float(self.age_min)?);
        m.insert("state".into(), Value::from(self.state.clone()));
        m.insert(
            "why".into(),
            self.why.clone().map_or(Value::Null, Value::from),
        );
        m.insert("next".into(), Value::from(self.next.clone()));
        Ok(Value::Object(m))
    }
}

fn opt_float(v: Option<f64>) -> Result<Value, MmError> {
    v.map_or(Ok(Value::Null), pyjson::float_value)
}

/// `_bad_folder(why)`: the folder cannot be opened or listed.
fn bad_folder(why: String) -> OwnerRec {
    let mut r = OwnerRec::bad(".", "_list", "the folder");
    r.why = Some(why);
    r
}

/// `_missing(name)`: a listed owner without its file.
fn missing(name: &str) -> OwnerRec {
    let mut r = OwnerRec::bad(&format!("{name}.json"), name, name);
    r.state = "missing".into();
    r.why = Some(MISSING_WHY.into());
    r
}

/// One scan of the folder (`mmready.scan`'s dict).
#[derive(Debug, Clone, PartialEq)]
pub struct ReadyScan {
    /// The path as the profile gives it (expanded, not normalized).
    pub folder: String,
    pub not_folder: bool,
    pub folder_why: Option<String>,
    /// Sorted by file name (a `_list` record first).
    pub owners: Vec<OwnerRec>,
    /// Matching names seen but not read.
    pub more: i64,
    /// The listing stopped after LIST_MAX entries.
    pub truncated: bool,
}

impl ReadyScan {
    /// The scan as a JSON object (Python's key order).
    pub fn to_map(&self) -> Result<Map<String, Value>, MmError> {
        let mut m = Map::new();
        m.insert("folder".into(), Value::from(self.folder.clone()));
        m.insert("not_folder".into(), Value::Bool(self.not_folder));
        m.insert(
            "folder_why".into(),
            self.folder_why.clone().map_or(Value::Null, Value::from),
        );
        m.insert(
            "owners".into(),
            Value::Array(
                self.owners
                    .iter()
                    .map(OwnerRec::to_value)
                    .collect::<Result<_, _>>()?,
            ),
        );
        m.insert("more".into(), Value::from(self.more));
        m.insert("truncated".into(), Value::Bool(self.truncated));
        Ok(m)
    }

    /// The units of the ok and stale owners.
    pub fn ready(&self) -> i64 {
        self.owners
            .iter()
            .filter(|o| o.state == "ok" || o.state == "stale")
            .map(|o| o.units)
            .fold(0i64, i64::saturating_add)
    }
}

/// `e.strerror`: the C library's text of an errno (`Permission denied`).
fn strerror(e: &io::Error) -> String {
    let full = e.to_string();
    match e.raw_os_error() {
        Some(code) => full
            .strip_suffix(&format!(" (os error {code})"))
            .unwrap_or(&full)
            .to_string(),
        None => full,
    }
}

fn errno_text(e: Errno) -> String {
    strerror(&io::Error::from(e))
}

/// `mmready.folder(profile)`: the expanded ready_work_dir, or None when the profile has none (absent or "").
pub fn folder(profile: &Map<String, Value>) -> Option<String> {
    match profile.get("ready_work_dir") {
        Some(Value::String(p)) if !p.is_empty() => Some(mm_base::paths::expand(p, &[])),
        _ => None,
    }
}

/// `_read_bytes(p, limit, dir_fd)`: `(raw, why)`: at most limit bytes of a regular file, opened without blocking
/// on a FIFO and never through a link (dir_fd: p is a name in that open folder).
fn read_bytes(
    p: &Path,
    limit: usize,
    dir_fd: Option<&OwnedFd>,
) -> (Option<Vec<u8>>, Option<String>) {
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let got = match dir_fd {
        Some(d) => rustix::fs::openat(d.as_fd(), p, flags, Mode::empty()),
        None => rustix::fs::open(p, flags, Mode::empty()),
    };
    let fd = match got {
        Ok(fd) => fd,
        Err(Errno::LOOP) => return (None, Some(LINK_WHY.into())),
        Err(Errno::NOENT) => return (None, Some(MISSING_WHY.into())),
        Err(e) => return (None, Some(format!("cannot be opened ({})", errno_text(e)))),
    };
    match rustix::fs::fstat(&fd) {
        Ok(st) if FileType::from_raw_mode(st.st_mode) == FileType::RegularFile => {}
        Ok(_) => return (None, Some("is not a regular file".into())),
        Err(e) => return (None, Some(format!("cannot be opened ({})", errno_text(e)))),
    }
    let f = std::fs::File::from(fd);
    let mut raw = Vec::new();
    let cap = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
    if let Err(e) = f.take(cap).read_to_end(&mut raw) {
        return (None, Some(format!("cannot be read ({})", strerror(&e))));
    }
    if raw.len() > limit {
        return (None, Some(format!("is over {limit} bytes")));
    }
    (Some(raw), None)
}

/// Every container at most MAX_DEPTH deep, every number finite as a float (mmfleet._structure).
fn structure_ok(value: &Value) -> bool {
    let mut stack = vec![(value, 0usize)];
    while let Some((node, depth)) = stack.pop() {
        match node {
            Value::Array(a) => {
                if depth >= MAX_DEPTH {
                    return false;
                }
                stack.extend(a.iter().map(|x| (x, depth.saturating_add(1))));
            }
            Value::Object(m) => {
                if depth >= MAX_DEPTH {
                    return false;
                }
                stack.extend(m.values().map(|x| (x, depth.saturating_add(1))));
            }
            Value::Number(n) if !pyjson::number_to_f64(n).is_ok_and(f64::is_finite) => {
                return false;
            }
            _ => {}
        }
    }
    true
}

/// `_strict(raw, limit)`: `(doc, why)` through the strict JSON reader (mmfleet._strict_json: at most limit bytes,
/// UTF-8, no duplicate keys, no NaN or Infinity, depth < 32, every number finite).
fn strict(raw: &[u8], limit: usize) -> (Option<Value>, Option<String>) {
    let bad = || (None, Some("is not strict JSON".to_string()));
    if raw.len() > limit {
        return bad();
    }
    let Ok(text) = std::str::from_utf8(raw) else {
        return bad();
    };
    match pyjson::loads_strict(text) {
        Ok(v) if structure_ok(&v) => (Some(v), None),
        _ => bad(),
    }
}

/// `_time(text)`: the epoch time of an ISO-8601 text (naive = local time), or None.
fn iso_time(text: &str) -> Option<f64> {
    mm_adapters::pytime::fromisoformat(text).ok()
}

/// `ready_units` as `type(units) is int` reads it: Some(the value) for an int; an int beyond i64 saturates (its
/// sign is all the checks need: below 0, or over UNITS_MAX).
fn units_of(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) if pyjson::is_int(n) => Some(pyjson::number_to_i64(n).unwrap_or(
            if n.as_str().starts_with('-') {
                i64::MIN
            } else {
                i64::MAX
            },
        )),
        _ => None,
    }
}

/// `mmready.read_file(path, name, now, stale_minutes, dir_fd)`: one owner record. path: the file, or (with dir_fd)
/// its name in that open folder. Only a regular file reads; a link is never followed. Never fails.
pub fn read_file(
    path: &Path,
    name: &str,
    now: f64,
    stale_minutes: f64,
    dir_fd: Option<&OwnedFd>,
) -> OwnerRec {
    let stem = name.strip_suffix(".json").unwrap_or(name);
    let mut rec = OwnerRec::bad(name, stem, stem);
    let (raw, mut why) = read_bytes(path, FILE_MAX, dir_fd);
    let mut doc = None;
    if why.is_none() {
        (doc, why) = strict(raw.as_deref().unwrap_or(&[]), FILE_MAX);
    }
    let d = match doc {
        Some(Value::Object(m)) if why.is_none() => m,
        _ => {
            rec.why = Some(why.unwrap_or_else(|| "is not a JSON object".into()));
            return rec;
        }
    };
    if let Some(Value::String(o)) = d.get("owner")
        && !o.is_empty()
    {
        rec.owner = mm_base::py::slice(o, None, Some(OWNER_MAX)).to_string();
    }
    let units = units_of(d.get("ready_units"));
    let updated = d.get("updated");
    let nxt = d.get("next");
    let t = match updated {
        Some(Value::String(u)) => iso_time(u),
        _ => None,
    };
    if let Some(t) = t {
        rec.age_min = Some(mm_base::py::round((now - t).max(0.0) / 60.0, 1));
    }
    let why = match (units, t) {
        (None, _) => Some("ready_units is missing or not a whole number".to_string()),
        (Some(u), _) if u < 0 => Some("ready_units is negative".into()),
        (Some(u), _) if u > UNITS_MAX => Some(format!("ready_units is over {UNITS_MAX}")),
        _ if !matches!(updated, Some(Value::String(_))) => {
            Some("updated is missing or not a text".into())
        }
        (_, None) => Some("updated is not an ISO-8601 time".into()),
        (_, Some(t)) if t - now > FUTURE_S => Some(format!(
            "updated is {} min in the future",
            mm_base::py::fmt_f((t - now) / 60.0, 0)
        )),
        _ if nxt.is_some_and(|n| !n.is_string()) => Some("next is not a text".into()),
        _ => None,
    };
    if why.is_some() {
        rec.why = why;
        return rec;
    }
    let (Some(units), Some(t)) = (units, t) else {
        return rec;
    };
    rec.units = units;
    rec.next = match nxt {
        Some(Value::String(n)) => mm_base::py::slice(n, None, Some(NEXT_MAX)).to_string(),
        _ => String::new(),
    };
    rec.state = if now - t > stale_minutes * 60.0 {
        "stale"
    } else {
        "ok"
    }
    .into();
    rec
}

/// `_open_folder(path)`: the folder's descriptor, or `(not_folder, why)`. The path is lstat-ed and refused when it
/// is a link (O_NOFOLLOW alone misses a trailing "/" or "/."); the opened descriptor must be the same file
/// (st_dev, st_ino) as the lstat, so a swap between the two is refused too. `on_open` (a test seam) runs right
/// after the open, before that check.
fn open_folder(
    path: &Path,
    on_open: Option<&mut dyn FnMut(&Path)>,
) -> Result<OwnedFd, (bool, String)> {
    let st = rustix::fs::lstat(path).map_err(|e| {
        (
            false,
            format!("the folder cannot be opened ({})", errno_text(e)),
        )
    })?;
    match FileType::from_raw_mode(st.st_mode) {
        FileType::Symlink => return Err((true, LINK_WHY.into())),
        FileType::Directory => {}
        _ => return Err((true, "is not a folder".into())),
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = match rustix::fs::open(path, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::LOOP) => return Err((true, LINK_WHY.into())),
        Err(Errno::NOTDIR) => return Err((true, "is not a folder".into())),
        Err(e) => {
            return Err((
                false,
                format!("the folder cannot be opened ({})", errno_text(e)),
            ));
        }
    };
    if let Some(f) = on_open {
        f(path);
    }
    let same =
        rustix::fs::fstat(&fd).is_ok_and(|got| got.st_dev == st.st_dev && got.st_ino == st.st_ino);
    if !same {
        return Err((true, "changed while it was opened".into()));
    }
    Ok(fd)
}

/// `mmready.scan(path, now, stale_minutes, expected)`. None when the feature is off: no path, or a missing absolute
/// folder while no owner is listed. A relative path is always `not_folder` ("is not an absolute path"); with listed
/// owners so is a missing folder ("does not exist"); in both, every listed owner is "missing". Else the folder is
/// opened once and never through a link; every `expected` owner is opened by name through its descriptor; the
/// listing stops after LIST_MAX entries; of the other matching names the FILES_MAX smallest are read. Never fails.
pub fn scan(
    path: Option<&str>,
    now: f64,
    stale_minutes: f64,
    expected: &[String],
) -> Option<ReadyScan> {
    scan_with(path, now, stale_minutes, expected, None)
}

/// [`scan`] with a test seam that runs right after the folder is opened (the Python test patches `os.open`).
pub fn scan_with(
    path: Option<&str>,
    now: f64,
    stale_minutes: f64,
    expected: &[String],
    on_open: Option<&mut dyn FnMut(&Path)>,
) -> Option<ReadyScan> {
    let path = path.filter(|p| !p.is_empty())?;
    let norm = mm_base::paths::normpath(path);
    let mut out = ReadyScan {
        folder: path.to_string(),
        not_folder: false,
        folder_why: None,
        owners: Vec::new(),
        more: 0,
        truncated: false,
    };
    let mut names: Vec<&String> = expected.iter().collect();
    names.sort();
    names.dedup();
    let missing_all = || names.iter().map(|n| missing(n)).collect::<Vec<_>>();
    if !norm.starts_with('/') {
        out.not_folder = true;
        out.folder_why = Some("is not an absolute path".into());
        out.owners = missing_all();
        return Some(out);
    }
    let normp = PathBuf::from(&norm);
    if std::fs::symlink_metadata(&normp).is_err() {
        if expected.is_empty() {
            return None;
        }
        out.not_folder = true;
        out.folder_why = Some("does not exist".into());
        out.owners = missing_all();
        return Some(out);
    }
    let dfd = match open_folder(&normp, on_open) {
        Ok(fd) => fd,
        Err((true, why)) => {
            out.not_folder = true;
            out.folder_why = Some(why);
            return Some(out);
        }
        Err((false, why)) => {
            out.owners.push(bad_folder(why));
            return Some(out);
        }
    };
    let want: Vec<String> = names.iter().map(|n| format!("{n}.json")).collect();
    let (mut seen, mut count) = (0usize, 0i64);
    let mut picked: Vec<String> = Vec::new();
    let listed = (|| -> Result<(), Errno> {
        let dir = rustix::fs::Dir::read_from(&dfd)?;
        for entry in dir {
            let entry = entry?;
            let raw = entry.file_name().to_bytes();
            if raw == b"." || raw == b".." {
                continue;
            }
            seen = seen.saturating_add(1);
            if seen > LIST_MAX {
                out.truncated = true;
                return Ok(());
            }
            if let Ok(n) = std::str::from_utf8(raw)
                && !want.iter().any(|w| w == n)
                && name_ok(n)
            {
                count = count.saturating_add(1);
                picked.push(n.to_string());
            }
        }
        Ok(())
    })();
    match listed {
        Ok(()) => {
            picked.sort();
            picked.truncate(FILES_MAX);
        }
        Err(e) => {
            out.owners.push(bad_folder(format!(
                "the folder cannot be listed ({})",
                errno_text(e)
            )));
            picked.clear();
        }
    }
    out.more = count
        .saturating_sub(i64::try_from(picked.len()).unwrap_or(i64::MAX))
        .max(0);
    let mut recs = Vec::new();
    for n in &picked {
        let rec = read_file(Path::new(n), n, now, stale_minutes, Some(&dfd));
        // gone since the listing: not a file any more
        if rec.why.as_deref() != Some(MISSING_WHY) {
            recs.push(rec);
        }
    }
    for n in &want {
        let rec = read_file(Path::new(n), n, now, stale_minutes, Some(&dfd));
        if rec.why.as_deref() == Some(MISSING_WHY) {
            recs.push(missing(n.strip_suffix(".json").unwrap_or(n)));
        } else {
            recs.push(rec);
        }
    }
    recs.sort_by(|a, b| a.file.cmp(&b.file));
    out.owners.extend(recs);
    Some(out)
}

/// `mmready.state_file()`: state/ready-work.json in the data folder.
pub fn state_file() -> Result<PathBuf, MmError> {
    dpath(&["state", STATE_NAME])
}

/// `mmready.load_since()`: `(since, error)` from state/ready-work.json. Missing: (None, None). Anything that is not
/// `{"since": number|null}` (unreadable, a link, not a regular file, bad JSON, a wrong type): (None, why). Never
/// fails (a data folder that cannot be named is a why too).
pub fn load_since() -> (Option<f64>, Option<String>) {
    let p = match state_file() {
        Ok(p) => p,
        Err(e) => {
            return (
                None,
                Some(mm_base::py::slice(&e.to_string(), None, Some(WHY_MAX)).to_string()),
            );
        }
    };
    if std::fs::symlink_metadata(&p).is_err() {
        return (None, None);
    }
    let (raw, mut why) = read_bytes(&p, STATE_MAX, None);
    if why.as_deref() == Some(MISSING_WHY) {
        return (None, None);
    }
    let mut doc = None;
    if why.is_none() {
        (doc, why) = strict(raw.as_deref().unwrap_or(&[]), STATE_MAX);
    }
    if why.is_none() {
        match doc
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|d| d.get("since"))
        {
            Some(Value::Null) => return (None, None),
            Some(Value::Number(n)) => {
                if let Ok(f) = pyjson::number_to_f64(n) {
                    return (Some(f), None);
                }
                why = Some("is not {\"since\": number or null}".into());
            }
            _ => why = Some("is not {\"since\": number or null}".into()),
        }
    }
    let text = format!("state/{STATE_NAME} {}", why.unwrap_or_default());
    (
        None,
        Some(mm_base::py::slice(&text, None, Some(WHY_MAX)).to_string()),
    )
}

/// `mmready.save_since(since)`: the timer record, written atomically.
pub fn save_since(since: Option<f64>) -> Result<(), MmError> {
    let mut m = Map::new();
    m.insert("since".into(), opt_float(since)?);
    crate::files::write(&state_file()?, &pyjson::dumps_sorted(&Value::Object(m)))
}

/// `mmready.status_part(rw)`: status.json's `ready_work` from the snapshot part.
pub fn status_part(rw: &Map<String, Value>) -> Value {
    let clean = |v: Option<&Value>| {
        Value::from(mm_base::text::clean(
            &v.map_or_else(String::new, mm_base::py::str_of),
            "",
        ))
    };
    let owners: Vec<Value> = match rw.get("owners") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|o| {
                let mut m = Map::new();
                m.insert("owner".into(), clean(o.get("owner")));
                m.insert("file".into(), clean(o.get("file")));
                m.insert(
                    "units".into(),
                    o.get("units").cloned().unwrap_or(Value::Null),
                );
                m.insert(
                    "age_min".into(),
                    o.get("age_min").cloned().unwrap_or(Value::Null),
                );
                m.insert(
                    "state".into(),
                    o.get("state").cloned().unwrap_or(Value::Null),
                );
                Value::Object(m)
            })
            .collect(),
        _ => Vec::new(),
    };
    let idle = match rw.get("idle_minutes") {
        Some(Value::Number(n)) => pyjson::number_to_f64(n)
            .ok()
            .and_then(|f| pyjson::float_value(mm_base::py::round(f, 1)).ok())
            .unwrap_or(Value::Null),
        _ => Value::Null,
    };
    let mut m = Map::new();
    m.insert(
        "free".into(),
        rw.get("free").cloned().unwrap_or(Value::Null),
    );
    m.insert(
        "ready".into(),
        rw.get("ready").cloned().unwrap_or(Value::Null),
    );
    m.insert("idle_minutes".into(), idle);
    m.insert("owners".into(), Value::Array(owners));
    Value::Object(m)
}
