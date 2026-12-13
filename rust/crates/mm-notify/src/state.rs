// SPDX-License-Identifier: Apache-2.0
//! The notify folder: `state.json` (every decision input; strict validation on load and before each write), the
//! locks (`notify.lock` for state changes, `run.lock` for one run at a time; O_NOFOLLOW, a regular file of this
//! user, mode 0600) and the audit log `sent.jsonl`.

use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use mm_base::{MmError, pyjson, text};
use regex::Regex;
use rustix::fd::OwnedFd;
use rustix::fs::{FileType, FlockOperation, Mode, OFlags};
use serde_json::{Map, Value};

use crate::config::py_int;
use crate::secret::{full, re};
use crate::{
    DIR, DUPLICATE_S, HOUR_MAX, HOUR_S, INT_MAX, MSG_LEVELS, OUTBOX_MAX, RECENT_MAX, RUN_DELIVERIES,
};
use crate::{SENT_MAX_BYTES, STATE_MAX_BYTES, TAGS_MAX, TEXT_MAX, TIME_MAX, TITLE_MAX};

pub const STATE: &str = "state.json";
static ID: LazyLock<Option<Regex>> = LazyLock::new(|| re(r"[0-9a-f]{12}"));
static SENDER: LazyLock<Option<Regex>> = LazyLock::new(|| re(r"mm|[a-z0-9][a-z0-9-]{0,39}"));
static DIGEST: LazyLock<Option<Regex>> = LazyLock::new(|| re(r"(?:[0-9a-f]{64})?"));

/// A valid message id: 12 lower-case hex digits.
pub fn id_ok(s: &str) -> bool {
    full(&ID, s)
}

/// A number of the state as JSON holds it: an int stays an int, a float a float (Python keeps them apart).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Num {
    Int(i64),
    Float(f64),
}

impl Num {
    pub fn f(self) -> f64 {
        match self {
            #[allow(clippy::cast_precision_loss)] // abs below TIME_MAX: exact
            Num::Int(i) => i as f64,
            Num::Float(x) => x,
        }
    }

    pub fn to_value(self) -> Value {
        match self {
            Num::Int(i) => Value::from(i),
            Num::Float(x) => serde_json::Number::from_f64(x).map_or(Value::Null, Value::Number),
        }
    }

    /// `_num(v)`: a finite time with abs below TIME_MAX (an int compares exactly); None otherwise.
    pub fn time(v: &Value) -> Option<Num> {
        if let Some(i) = py_int(v) {
            const LIM: i128 = 1_000_000_000_000;
            return if -LIM < i && i < LIM {
                i64::try_from(i).ok().map(Num::Int)
            } else {
                None
            };
        }
        crate::config::py_float(v)
            .filter(|x| x.is_finite() && x.abs() < TIME_MAX)
            .map(Num::Float)
    }

    /// `round(now, 3)`: a float.
    pub fn round3(now: f64) -> Num {
        Num::Float(mm_base::py::round(now, 3))
    }

    /// Python `max(self, other)`: self unless other is larger.
    pub fn max(self, other: Num) -> Num {
        if other.f() > self.f() { other } else { self }
    }
}

/// `_int(v)`: an int 0 <= n <= INT_MAX.
fn int_ok(v: &Value) -> Option<i64> {
    py_int(v)
        .filter(|i| *i >= 0 && *i <= i128::from(INT_MAX))
        .and_then(|i| i64::try_from(i).ok())
}

/// One queue (outbox) entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub id: String,
    /// "mm" or "agent".
    pub source: String,
    pub sender: String,
    pub level: String,
    pub title: String,
    pub text: String,
    pub tags: Vec<String>,
    pub first: Num,
    pub next: Num,
    pub tries: i64,
    /// None, "E_NOTIFY_HTTP" or "E_NOTIFY_NET".
    pub error: Option<String>,
}

/// One counted message of the last hour.
#[derive(Debug, Clone, PartialEq)]
pub struct HourEvent {
    pub id: String,
    pub source: String,
    pub sender: String,
    pub time: Num,
}

/// One entry of the duplicate memory.
#[derive(Debug, Clone, PartialEq)]
pub struct Recent {
    pub id: String,
    pub sender: String,
    pub digest: String,
    pub time: Num,
}

/// state.json (schema_version 1).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct State {
    pub cursor: Option<i64>,
    pub suppressed: i64,
    pub last_delivery: Option<Num>,
    pub queue: Vec<Item>,
    pub hour: Vec<HourEvent>,
    pub recent: Vec<Recent>,
    pub delivering: Vec<String>,
}

/// One sent.jsonl record before its time: no text, no secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Audit {
    pub id: String,
    pub source: String,
    pub sender: String,
    pub level: String,
    pub title: String,
    pub status: String,
    pub error: Option<String>,
}

impl Item {
    /// `dict(item, status=..., error=...)` as an audit record.
    pub fn audit(&self, status: &str, error: Option<&str>) -> Audit {
        Audit {
            id: self.id.clone(),
            source: self.source.clone(),
            sender: self.sender.clone(),
            level: self.level.clone(),
            title: self.title.clone(),
            status: status.to_string(),
            error: error.map(str::to_string),
        }
    }
}

fn keys_are(m: &Map<String, Value>, want: &[&str]) -> bool {
    m.len() == want.len() && want.iter().all(|k| m.contains_key(*k))
}

fn s(m: &Map<String, Value>, k: &str) -> Option<String> {
    m.get(k).and_then(Value::as_str).map(str::to_string)
}

fn len_in(v: &str, lo: usize, hi: usize) -> bool {
    let n = v.chars().count();
    lo <= n && n <= hi
}

const ITEM_KEYS: [&str; 11] = [
    "id", "source", "sender", "level", "title", "text", "tags", "first", "next", "tries", "error",
];
const HOUR_KEYS: [&str; 4] = ["id", "source", "sender", "time"];
const RECENT_KEYS: [&str; 4] = ["id", "sender", "digest", "time"];
const STATE_KEYS: [&str; 8] = [
    "schema_version",
    "cursor",
    "suppressed",
    "last_delivery",
    "queue",
    "hour",
    "recent",
    "delivering",
];

fn parse_item(v: &Value) -> Option<Item> {
    let m = v.as_object().filter(|m| keys_are(m, &ITEM_KEYS))?;
    let tags = m
        .get("tags")?
        .as_array()?
        .iter()
        .map(|t| t.as_str().map(str::to_string))
        .collect::<Option<Vec<_>>>()?;
    let error = match m.get("error")? {
        Value::Null => None,
        Value::String(e) => Some(e.clone()),
        _ => return None,
    };
    Some(Item {
        id: s(m, "id")?,
        source: s(m, "source")?,
        sender: s(m, "sender")?,
        level: s(m, "level")?,
        title: s(m, "title")?,
        text: s(m, "text")?,
        tags,
        first: Num::time(m.get("first")?)?,
        next: Num::time(m.get("next")?)?,
        tries: int_ok(m.get("tries")?)?,
        error,
    })
}

fn parse_hour(v: &Value) -> Option<HourEvent> {
    let m = v.as_object().filter(|m| keys_are(m, &HOUR_KEYS))?;
    Some(HourEvent {
        id: s(m, "id")?,
        source: s(m, "source")?,
        sender: s(m, "sender")?,
        time: Num::time(m.get("time")?)?,
    })
}

fn parse_recent(v: &Value) -> Option<Recent> {
    let m = v.as_object().filter(|m| keys_are(m, &RECENT_KEYS))?;
    Some(Recent {
        id: s(m, "id")?,
        sender: s(m, "sender")?,
        digest: s(m, "digest")?,
        time: Num::time(m.get("time")?)?,
    })
}

fn item_ok(i: &Item) -> bool {
    id_ok(&i.id)
        && (i.source == "mm" || i.source == "agent")
        && full(&SENDER, &i.sender)
        && (i.source == "mm") == (i.sender == "mm")
        && MSG_LEVELS.contains(&i.level.as_str())
        && len_in(&i.title, 1, TITLE_MAX)
        && len_in(&i.text, 0, TEXT_MAX)
        && i.tags.len() <= TAGS_MAX
        && i.tags.iter().all(|t| crate::render::tag_ok(t))
        && Num::time(&i.first.to_value()).is_some()
        && Num::time(&i.next.to_value()).is_some()
        && (0..=INT_MAX).contains(&i.tries)
        && matches!(
            i.error.as_deref(),
            None | Some("E_NOTIFY_HTTP") | Some("E_NOTIFY_NET")
        )
}

fn unique<'a>(ids: impl Iterator<Item = &'a String>) -> bool {
    let mut v: Vec<&String> = ids.collect();
    let n = v.len();
    v.sort();
    v.dedup();
    v.len() == n
}

/// `valid_state` on the typed document: every bound, pattern and uniqueness rule of NOTIFY.md, Files.
pub fn valid(st: &State) -> bool {
    st.delivering.len() <= RUN_DELIVERIES
        && unique(st.delivering.iter())
        && st.delivering.iter().all(|x| id_ok(x))
        && st.cursor.is_none_or(|c| (0..=INT_MAX).contains(&c))
        && (0..=INT_MAX).contains(&st.suppressed)
        && st
            .last_delivery
            .is_none_or(|t| Num::time(&t.to_value()).is_some())
        && st.queue.len() <= OUTBOX_MAX
        && st.queue.iter().all(item_ok)
        && unique(st.queue.iter().map(|i| &i.id))
        && st.hour.len() <= HOUR_MAX
        && st.hour.iter().all(|e| {
            id_ok(&e.id)
                && (e.source == "mm" || e.source == "agent")
                && full(&SENDER, &e.sender)
                && Num::time(&e.time.to_value()).is_some()
        })
        && unique(st.hour.iter().map(|e| &e.id))
        && st.recent.len() <= RECENT_MAX
        && st.recent.iter().all(|e| {
            id_ok(&e.id)
                && full(&SENDER, &e.sender)
                && full(&DIGEST, &e.digest)
                && Num::time(&e.time.to_value()).is_some()
        })
}

/// `valid_state(d)` and the typed document: exact keys (`delivering` may be absent), types and bounds; None when
/// it is not a valid notify state.
pub fn parse_state(d: &Value) -> Option<State> {
    let m = d.as_object()?;
    let with = keys_are(m, &STATE_KEYS);
    let without = keys_are(m, STATE_KEYS.get(..7)?);
    if !(with || without) || py_int(m.get("schema_version")?) != Some(1) {
        return None;
    }
    let delivering = match m.get("delivering") {
        None => Vec::new(),
        Some(v) => v
            .as_array()?
            .iter()
            .map(|x| x.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()?,
    };
    let cursor = match m.get("cursor")? {
        Value::Null => None,
        v => Some(int_ok(v)?),
    };
    let last_delivery = match m.get("last_delivery")? {
        Value::Null => None,
        v => Some(Num::time(v)?),
    };
    let st = State {
        cursor,
        suppressed: int_ok(m.get("suppressed")?)?,
        last_delivery,
        queue: m
            .get("queue")?
            .as_array()?
            .iter()
            .map(parse_item)
            .collect::<Option<Vec<_>>>()?,
        hour: m
            .get("hour")?
            .as_array()?
            .iter()
            .map(parse_hour)
            .collect::<Option<Vec<_>>>()?,
        recent: m
            .get("recent")?
            .as_array()?
            .iter()
            .map(parse_recent)
            .collect::<Option<Vec<_>>>()?,
        delivering,
    };
    valid(&st).then_some(st)
}

/// `valid_state(d)`.
pub fn valid_state(d: &Value) -> bool {
    parse_state(d).is_some()
}

fn strs(v: &[String]) -> Value {
    Value::Array(v.iter().cloned().map(Value::String).collect())
}

impl State {
    /// The JSON document (always with `delivering`).
    pub fn to_value(&self) -> Value {
        let opt = |n: Option<Num>| n.map_or(Value::Null, Num::to_value);
        let queue: Vec<Value> = self
            .queue
            .iter()
            .map(|i| {
                serde_json::json!({
                    "id": i.id, "source": i.source, "sender": i.sender, "level": i.level, "title": i.title,
                    "text": i.text, "tags": strs(&i.tags), "first": i.first.to_value(), "next": i.next.to_value(),
                    "tries": i.tries, "error": i.error,
                })
            })
            .collect();
        let hour: Vec<Value> = self
            .hour
            .iter()
            .map(|e| serde_json::json!({"id": e.id, "source": e.source, "sender": e.sender, "time": e.time.to_value()}))
            .collect();
        let recent: Vec<Value> = self
            .recent
            .iter()
            .map(|e| serde_json::json!({"id": e.id, "sender": e.sender, "digest": e.digest, "time": e.time.to_value()}))
            .collect();
        serde_json::json!({
            "schema_version": 1, "cursor": self.cursor, "suppressed": self.suppressed,
            "last_delivery": opt(self.last_delivery), "queue": queue, "hour": hour, "recent": recent,
            "delivering": strs(&self.delivering),
        })
    }

    /// `_prune`: hour events of the last hour only; duplicate memory of the last DUPLICATE_S only.
    pub fn prune(&mut self, now: f64) {
        self.hour.retain(|e| e.time.f() > now - HOUR_S);
        self.recent.retain(|e| e.time.f() > now - DUPLICATE_S);
    }

    /// `_full`: as many hour events or duplicate entries as the state may hold.
    pub fn full(&self) -> bool {
        self.hour.len() >= HOUR_MAX || self.recent.len() >= RECENT_MAX
    }

    /// `_hour_count`.
    pub fn hour_count(&self, source: &str, sender: &str) -> usize {
        self.hour
            .iter()
            .filter(|e| e.source == source && e.sender == sender)
            .count()
    }

    /// `_count`: count the message at now, its latest counted outcome (one event per id; the time moves forward).
    pub fn count(&mut self, id: &str, source: &str, sender: &str, now: f64) {
        let t = Num::round3(now);
        if let Some(e) = self.hour.iter_mut().find(|e| e.id == id) {
            e.time = e.time.max(t);
            return;
        }
        if self.hour.len() >= HOUR_MAX {
            return;
        }
        self.hour.push(HourEvent {
            id: id.into(),
            source: source.into(),
            sender: sender.into(),
            time: t,
        });
    }
}

/// A new state (the first run).
pub fn new_state() -> State {
    State::default()
}

// ------------------------------------------------------------------------------------------------ files

/// `folder(*parts)`: `<data>/notify/<parts>`.
pub fn folder(parts: &[&str]) -> Result<PathBuf, MmError> {
    let mut all = vec![DIR];
    all.extend_from_slice(parts);
    mm_base::paths::path(&all)
}

fn shown(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// `_state_error(name)`.
pub fn state_error(name: &str) -> MmError {
    MmError::new(
        "E_NOTIFY_STATE",
        format!("cannot write notify/{name}"),
        "check free disk and that the data folder belongs to this user; then run again",
    )
}

fn uid() -> u32 {
    rustix::process::getuid().as_raw()
}

/// `_own_dir`: make d (mode 0700) and check that it is a real folder of this user, never a link. Ok(Err) is an
/// OSError of the making.
fn own_dir(d: &Path) -> Result<std::io::Result<()>, MmError> {
    match std::fs::DirBuilder::new().mode(0o700).create(d) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && d.is_dir() => {}
        Err(e) => return Ok(Err(e)),
    }
    let st = match std::fs::symlink_metadata(d) {
        Ok(m) => m,
        Err(e) => return Ok(Err(e)),
    };
    if !st.file_type().is_dir() || st.uid() != uid() {
        return Err(MmError::new(
            "E_NOTIFY_STATE",
            "the notify folder is not a folder of this user",
            format!(
                "move {} away; mm notify makes it again",
                mm_base::fs::log_path(&shown(d))
            ),
        ));
    }
    if st.mode() & 0o7777 != 0o700 {
        return Ok(std::fs::set_permissions(
            d,
            std::fs::Permissions::from_mode(0o700),
        ));
    }
    Ok(Ok(()))
}

/// `ensure()` as the locks call it: the data folder, notify/ and notify/keys/. An OSError is E_NOTIFY_STATE
/// "cannot make the notify folder".
pub fn ensure() -> Result<(), MmError> {
    let cannot = || {
        MmError::new(
            "E_NOTIFY_STATE",
            "cannot make the notify folder",
            "check free disk and that the data folder belongs to this user",
        )
    };
    std::fs::create_dir_all(mm_base::paths::data_dir()?).map_err(|_| cannot())?;
    own_dir(&folder(&[])?)?.map_err(|_| cannot())?;
    own_dir(&folder(&["keys"])?)?.map_err(|_| cannot())?;
    Ok(())
}

/// `_loads(raw)`: `json.loads(raw.decode("utf-8"))` with duplicate keys and NaN/Infinity refused
/// (`mm_base::pyjson::loads_strict`). None for every failure: each caller turns it into its own notify error
/// (E_NOTIFY_STATE, E_NOTIFY_SECRET) or, for grants.json, an empty document, as the Python callers do.
pub(crate) fn strict_doc(raw: &[u8]) -> Option<Value> {
    let text = std::str::from_utf8(raw).ok()?;
    pyjson::loads_strict(text).ok()
}

/// `_read_bytes`: at most limit bytes of a regular file, never through a link or from a FIFO; None when missing,
/// not one, or larger.
pub fn read_bytes(p: &Path, limit: usize) -> Option<Vec<u8>> {
    let fd = rustix::fs::open(
        p,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    let st = rustix::fs::fstat(&fd).ok()?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return None;
    }
    let mut raw = Vec::new();
    std::fs::File::from(fd)
        .take(u64::try_from(limit).ok()?.saturating_add(1))
        .read_to_end(&mut raw)
        .ok()?;
    (raw.len() <= limit).then_some(raw)
}

/// `read_state(name, default)`: one JSON object file of the notify folder (strict and bounded); None when missing
/// or invalid.
pub fn read_doc(name: &str) -> Result<Option<Map<String, Value>>, MmError> {
    let Some(raw) = read_bytes(&folder(&[name])?, STATE_MAX_BYTES) else {
        return Ok(None);
    };
    Ok(match strict_doc(&raw) {
        Some(Value::Object(m)) => Some(m),
        _ => None,
    })
}

/// `write_state(name, doc)`: atomically, mode 0600, `json.dumps(doc, sort_keys=True) + "\n"`.
pub fn write_doc(name: &str, doc: &Value) -> Result<(), MmError> {
    let body = format!("{}\n", pyjson::dumps(doc, &pyjson::DumpOpts::sorted()));
    mm_base::fs::write_atomic_mode(&folder(&[name])?, &body, 0o600).map_err(|_| state_error(name))
}

/// `load_state()`: state.json, checked. Missing: a new state. Anything else that is not a valid document:
/// E_NOTIFY_STATE, before any write.
pub fn load_state() -> Result<State, MmError> {
    let p = folder(&[STATE])?;
    if std::fs::symlink_metadata(&p).is_err() {
        return Ok(new_state());
    }
    read_bytes(&p, STATE_MAX_BYTES)
        .and_then(|raw| strict_doc(&raw))
        .and_then(|d| parse_state(&d))
        .ok_or_else(|| {
            MmError::new(
                "E_NOTIFY_STATE",
                "notify/state.json is not a valid notify state",
                "move it away (the next run starts at the newest alert, with an empty queue)",
            )
        })
}

/// `save_state(st)`: checked first with the load's check (an invalid document is never written), then one atomic
/// write.
pub fn save_state(st: &State) -> Result<(), MmError> {
    if !valid(st) {
        return Err(MmError::new(
            "E_NOTIFY_STATE",
            "refused to write an invalid notify/state.json",
            "report this; the file was not changed",
        ));
    }
    write_doc(STATE, &st.to_value())
}

/// `log_sent(rec, now)`: one record appended to sent.jsonl (mode 0600; over 1 MiB it first moves to sent.jsonl.1).
pub fn log_sent(rec: &Audit, now: f64) -> Result<(), MmError> {
    let p = folder(&["sent.jsonl"])?;
    let line = serde_json::json!({
        "time": mm_base::py::round(now, 3), "id": rec.id, "source": rec.source, "sender": rec.sender,
        "level": rec.level, "title": rec.title, "status": rec.status, "error": rec.error,
    });
    let line = text::clean_obj(&text::mask_obj(&line));
    if std::fs::symlink_metadata(&p).is_ok_and(|m| m.len() > SENT_MAX_BYTES) {
        let mut old = p.clone().into_os_string();
        old.push(".1");
        let _ = std::fs::rename(&p, PathBuf::from(old));
    }
    let r = (|| -> std::io::Result<()> {
        let fd = rustix::fs::open(
            &p,
            OFlags::WRONLY | OFlags::APPEND | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )?;
        rustix::fs::fchmod(&fd, Mode::from_raw_mode(0o600))?;
        let mut f = std::fs::File::from(fd);
        f.write_all(format!("{}\n", pyjson::dumps(&line, &pyjson::DumpOpts::sorted())).as_bytes())
    })();
    r.map_err(|_| state_error("sent.jsonl"))
}

/// `_audit`: append the records; the first E_NOTIFY_STATE error, if any (the state is already right).
pub fn audit(records: &[Audit], now: f64) -> Option<MmError> {
    for r in records {
        if let Err(e) = log_sent(r, now) {
            return Some(e);
        }
    }
    None
}

// ------------------------------------------------------------------------------------------------ locks

/// `_open_lock(name)`: O_NOFOLLOW and O_CLOEXEC, a regular file owned by the effective user, mode 0600 set
/// through the descriptor.
fn open_lock(name: &str) -> Result<OwnedFd, MmError> {
    let fd = rustix::fs::open(
        &folder(&[name])?,
        OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )
    .map_err(|_| {
        MmError::new(
            "E_NOTIFY_STATE",
            format!("notify/{name} cannot be opened (a link, or not a file)"),
            "move it away; mm notify makes it again",
        )
    })?;
    let st = rustix::fs::fstat(&fd).map_err(|_| state_error(name))?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile
        || st.st_uid != rustix::process::geteuid().as_raw()
    {
        return Err(MmError::new(
            "E_NOTIFY_STATE",
            format!("notify/{name} is not a regular file of this user"),
            "move it away; mm notify makes it again",
        ));
    }
    // st_mode is u16 on macOS and u32 on Linux: the conversion is needed on one and a no-op on the other.
    #[allow(clippy::useless_conversion)]
    let mode = u32::from(st.st_mode);
    if mode & 0o7777 != 0o600 {
        rustix::fs::fchmod(&fd, Mode::from_raw_mode(0o600)).map_err(|_| state_error(name))?;
    }
    Ok(fd)
}

/// notify/notify.lock (state changes; never held during a delivery), released on drop. Busy for 5 s is
/// E_NOTIFY_BUSY.
#[derive(Debug)]
pub struct Lock {
    _fd: OwnedFd,
}

impl Lock {
    pub const TIMEOUT_S: f64 = 5.0;

    pub fn acquire() -> Result<Lock, MmError> {
        ensure()?;
        let fd = open_lock("notify.lock")?;
        let deadline = Instant::now().checked_add(Duration::from_secs_f64(Self::TIMEOUT_S));
        loop {
            match rustix::fs::flock(&fd, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => return Ok(Lock { _fd: fd }),
                Err(rustix::io::Errno::WOULDBLOCK) => {
                    if deadline.is_none_or(|d| Instant::now() > d) {
                        return Err(MmError::new(
                            "E_NOTIFY_BUSY",
                            "the notify state is locked by another mm notify",
                            "try again",
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(_) => return Err(state_error("notify.lock")),
            }
        }
    }
}

/// notify/run.lock, held by `mm notify run` for its whole run (non-blocking): None = another run holds it.
#[derive(Debug)]
pub struct RunLock {
    _fd: OwnedFd,
}

impl RunLock {
    pub fn try_acquire() -> Result<Option<RunLock>, MmError> {
        ensure()?;
        let fd = open_lock("run.lock")?;
        match rustix::fs::flock(&fd, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => Ok(Some(RunLock { _fd: fd })),
            Err(rustix::io::Errno::WOULDBLOCK) => Ok(None),
            Err(_) => Err(state_error("run.lock")),
        }
    }
}
