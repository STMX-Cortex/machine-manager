// SPDX-License-Identifier: Apache-2.0
//! The file part of `core/mmcore.py`: atomic writes (with an exact mode), read_json, the tool's own one-line logs,
//! the exclusive lock and the deletes.log line format.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use regex::Regex;
use rustix::fs::{FlockOperation, Mode, OFlags};
use serde_json::{Map, Value};

use crate::{MmError, py, pyjson, text};

/// Over this size a log first moves to `<path>.1` (one old copy).
pub const LOG_MAX_BYTES: u64 = 4 << 20;

fn folder_of(target: &Path) -> PathBuf {
    match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

fn file_name(target: &Path) -> String {
    target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// A new temporary file in `folder` named `<prefix><random>.tmp`, created with O_EXCL and O_NOFOLLOW (never an
/// existing file, link or FIFO) and the given creation mode (the umask applies).
fn create_temp(folder: &Path, prefix: &str, mode: u32) -> io::Result<(PathBuf, File)> {
    let raw = rustix::fs::RawMode::try_from(mode)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "mode out of range"))?;
    for _ in 0..TEMP_NAME_TRIES {
        let tmp = folder.join(format!("{prefix}{}.tmp", random_name()?));
        let flags =
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        match rustix::fs::open(&tmp, flags, Mode::from_raw_mode(raw)) {
            Ok(fd) => return Ok((tmp, File::from(fd))),
            Err(rustix::io::Errno::EXIST) => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no usable temporary file name",
    ))
}

/// Write the text, fsync, rename onto target; the temporary file is removed on any failure.
fn finish_temp(
    tmp: &Path,
    mut f: File,
    target: &Path,
    text: &str,
    mode: Option<u32>,
) -> io::Result<()> {
    let r = (|| {
        if let Some(mode) = mode {
            let raw = rustix::fs::RawMode::try_from(mode)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "mode out of range"))?;
            rustix::fs::fchmod(&f, Mode::from_raw_mode(raw))?;
        }
        f.write_all(text.as_bytes())?;
        f.flush()?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(tmp, target)
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    r
}

/// Write text to target by a temporary file in the same folder, fsync and a rename. The temporary file is new,
/// exclusive and never a followed link (`.<name>.<random>.tmp`); the final file gets the mode Python's `open(..,
/// "w")` gives (0o666 less the umask). A deliberate hardening of the Python writer, which opens a fixed
/// `.<name>.<pid>.tmp` and follows a link there (PORT.md). The parent folder is not fsynced after the rename
/// (neither is it in Python).
pub fn write_atomic(target: &Path, text: &str) -> io::Result<()> {
    let folder = folder_of(target);
    std::fs::create_dir_all(&folder)?;
    let (tmp, f) = create_temp(&folder, &format!(".{}.", file_name(target)), 0o666)?;
    finish_temp(&tmp, f, target, text, None)
}

/// How many random temporary names a writer tries before it gives up (each one that exists is skipped).
pub const TEMP_NAME_TRIES: usize = 100;

const TMP_CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_";

/// Eight random characters of a temporary file name (`a-z`, `0-9`, `_`).
pub fn random_name() -> io::Result<String> {
    let mut buf = [0u8; 8];
    getrandom::fill(&mut buf).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(buf
        .iter()
        .map(|b| {
            char::from(
                *TMP_CHARS
                    .get(usize::from(*b).checked_rem(TMP_CHARS.len()).unwrap_or(0))
                    .unwrap_or(&b'x'),
            )
        })
        .collect())
}

/// Write text to target with exact permission bits: a new random temporary name (O_EXCL and O_NOFOLLOW: never
/// an existing link or FIFO), fchmod, fsync, rename. The temporary file is removed on any failure.
pub fn write_atomic_mode(target: &Path, text: &str, mode: u32) -> io::Result<()> {
    let folder = folder_of(target);
    std::fs::create_dir_all(&folder)?;
    let (tmp, f) = create_temp(&folder, &format!(".{}.", file_name(target)), 0o600)?;
    finish_temp(&tmp, f, target, text, Some(mode))
}

/// `read_json(target)`: the JSON value, or None when the file cannot be read or is not JSON. It also gives None
/// for a file that Python reads but the port rejects (E_JSON_NUMBER, E_JSON_UNICODE): a reader whose guard
/// depends on the file (a control file, a record that stops an action) uses [`read_json_checked`].
pub fn read_json(target: &Path) -> Option<Value> {
    read_json_checked(target).ok().flatten()
}

/// The port's restrictions on JSON input (PORT.md, JSON numbers): Python reads the value, the port cannot.
pub fn is_port_restriction(e: &MmError) -> bool {
    e.code == "E_JSON_NUMBER" || e.code == "E_JSON_UNICODE"
}

/// `read_json(target)` with the port's restrictions surfaced: Ok(None) wherever Python's read_json gives its
/// default (no file, an unreadable file, text that is not UTF-8 or not JSON); Err (E_JSON_NUMBER,
/// E_JSON_UNICODE) where Python would read a value that the port cannot hold. Never treat that error as a
/// missing file.
pub fn read_json_checked(target: &Path) -> Result<Option<Value>, MmError> {
    json_checked(target, std::fs::read(target).ok())
}

/// [`read_json_checked`] of bytes already read (None: the file could not be read); `target` names the file in an
/// error.
pub fn json_checked(target: &Path, bytes: Option<Vec<u8>>) -> Result<Option<Value>, MmError> {
    let Some(bytes) = bytes else {
        return Ok(None);
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(None);
    };
    match pyjson::loads(&text) {
        Ok(v) => Ok(Some(v)),
        Err(e) if is_port_restriction(&e) => Err(MmError::new(
            e.code,
            format!("{}: {}", target.to_string_lossy(), e.what),
            e.fix,
        )),
        Err(_) => Ok(None),
    }
}

/// A guard or control file (off.json, safe.json, a record that stops an action), where "unreadable" must never
/// mean "absent" (PORT.md, JSON rule): Ok(None) ONLY when the file does not exist (NotFound). Every other failure
/// is an error with the path in its text: E_READ for a read error (permission, a folder, I/O; Python's OSError
/// text), E_JSON for text that is not UTF-8 or not JSON (Python's message), E_JSON_NUMBER and E_JSON_UNICODE for
/// the port's restrictions. Python's `read_json` gives its default for all of these (a Python bug for a guard: a
/// damaged off.json turns the actions back on); the caller keeps the actions blocked and shows the error.
pub fn read_json_control(target: &Path) -> Result<Option<Value>, MmError> {
    let shown = target.to_string_lossy();
    let bytes = match std::fs::read(target) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(MmError::new(
                "E_READ",
                py::oserror_text(&e, Some(&shown)),
                "make the control file a readable regular file, or remove it on purpose",
            ));
        }
    };
    let text = String::from_utf8(bytes).map_err(|e| {
        MmError::new(
            "E_JSON",
            format!(
                "{shown}: not UTF-8 text (byte {})",
                e.utf8_error().valid_up_to()
            ),
            "write the control file again (valid JSON), or remove it on purpose",
        )
    })?;
    pyjson::loads(&text)
        .map(Some)
        .map_err(|e| MmError::new(e.code, format!("{shown}: {}", e.what), e.fix))
}

/// Append one line to one of the tool's own logs, cleaned (C-23); over max_bytes the log first moves to
/// `<path>.1` ([`rotate_over`]). R7 item 2: the log is opened by [`open_log`] (never a followed link, never a
/// wait on a FIFO) and written only when it is a regular file with one link; anything else is an error and nothing
/// is written. Only the last path part is checked; the parent folders are taken by path.
pub fn append_line(path: &Path, line: &str, max_bytes: u64) -> io::Result<()> {
    rotate_over(path, max_bytes)?;
    let mut f = open_log(path)?;
    // a name byte that is not UTF-8 is already \udcXX text in the line (log_path_bytes, Python's
    // errors="backslashreplace"); valid Unicode is written as it is
    let body = text::clean(line.trim_end_matches('\n'), "");
    f.write_all(format!("{body}\n").as_bytes())
}

/// Ok for a regular file with exactly one link (a log the tool may write or rotate), else the error
/// `<name> is not a regular file with one link`.
pub fn plain_file(st: &rustix::fs::Stat, name: &str) -> io::Result<()> {
    if rustix::fs::FileType::from_raw_mode(st.st_mode) == rustix::fs::FileType::RegularFile
        && st.st_nlink == 1
    {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{name} is not a regular file with one link"
        )))
    }
}

/// R7 item 2: open one of the tool's own logs for an append: O_WRONLY|O_APPEND|O_CREAT|O_NOFOLLOW|O_NONBLOCK|
/// O_CLOEXEC, mode 0o666 less the umask (a link is an error, never followed; a FIFO without a reader is ENXIO at
/// once), then fstat: only a regular file with one link ([`plain_file`]) is given back. A failed open is
/// classified by [`open_refusal`] (R7 R2-5).
pub fn open_log(path: &Path) -> io::Result<File> {
    let open = LOG_OPEN;
    // R7 R2-12: only in the dedicated test build; the ordinary build has no probe, no branch and no thread-local
    #[cfg(feature = "r7-log-open-probe")]
    {
        if let Some(refusal) = log_open_probe(path, open) {
            return Err(refusal);
        }
    }
    let fd = rustix::fs::open(path, open.flags, open.mode).map_err(|e| open_refusal(path, e))?;
    plain_file(&rustix::fs::fstat(&fd)?, &file_name(path))?;
    Ok(File::from(fd))
}

/// The OS open of a tool log: the flags and the creation mode that [`open_log`] passes for the final path
/// component.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LogOpen {
    flags: OFlags,
    mode: Mode,
}

/// R7 R2-12: the ONE value that encodes the real open of [`open_log`]. The dedicated test build reports the
/// flags that it observes by decoding these same bits ([`LogOpenFlags`]), so no second copy can drift.
const LOG_OPEN: LogOpen = LogOpen {
    flags: OFlags::WRONLY
        .union(OFlags::APPEND)
        .union(OFlags::CREATE)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::NONBLOCK)
        .union(OFlags::CLOEXEC),
    mode: Mode::RUSR
        .union(Mode::WUSR)
        .union(Mode::RGRP)
        .union(Mode::WGRP)
        .union(Mode::ROTH)
        .union(Mode::WOTH),
};

/// R7 R2-12 (dedicated test build only, feature `r7-log-open-probe`): the flags `open_log` passes for the final
/// path component, decoded from the bits of the one value that the real open uses.
#[cfg(feature = "r7-log-open-probe")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogOpenFlags {
    pub write_only: bool,
    pub append: bool,
    pub create: bool,
    pub no_follow: bool,
    pub non_block: bool,
    pub close_on_exec: bool,
    /// the creation mode bits (today 0o666)
    pub mode: u32,
}

#[cfg(feature = "r7-log-open-probe")]
impl LogOpenFlags {
    /// The flags that `open` binds for the OS, read from its bits: the access mode is write-only only when the
    /// read/write bits are exactly O_WRONLY; the mode is the sum of the permission bits that are set.
    fn observed(open: LogOpen) -> Self {
        let f = open.flags;
        let bits: [(Mode, u32); 12] = [
            (Mode::SUID, 0o4000),
            (Mode::SGID, 0o2000),
            (Mode::SVTX, 0o1000),
            (Mode::RUSR, 0o400),
            (Mode::WUSR, 0o200),
            (Mode::XUSR, 0o100),
            (Mode::RGRP, 0o40),
            (Mode::WGRP, 0o20),
            (Mode::XGRP, 0o10),
            (Mode::ROTH, 0o4),
            (Mode::WOTH, 0o2),
            (Mode::XOTH, 0o1),
        ];
        Self {
            write_only: f & OFlags::RWMODE == OFlags::WRONLY,
            append: f.contains(OFlags::APPEND),
            create: f.contains(OFlags::CREATE),
            no_follow: f.contains(OFlags::NOFOLLOW),
            non_block: f.contains(OFlags::NONBLOCK),
            close_on_exec: f.contains(OFlags::CLOEXEC),
            mode: bits
                .iter()
                .filter(|(m, _)| open.mode.contains(*m))
                .fold(0, |sum, (_, v)| sum | v),
        }
    }
}

/// The callback of a scoped log-open probe (dedicated test build only).
#[cfg(feature = "r7-log-open-probe")]
type LogOpenCallback = Box<dyn Fn(&Path, LogOpenFlags) -> io::Error>;

#[cfg(feature = "r7-log-open-probe")]
thread_local! {
    /// The probe of the calling thread, set only inside [`with_log_open_boundary`].
    static LOG_OPEN_PROBE: std::cell::RefCell<Option<LogOpenCallback>> =
        const { std::cell::RefCell::new(None) };
}

/// The probe's refusal for this open, when a probe is set on the calling thread: the callback gets the path and
/// the flags decoded from `open`, before any file system call.
#[cfg(feature = "r7-log-open-probe")]
fn log_open_probe(path: &Path, open: LogOpen) -> Option<io::Error> {
    LOG_OPEN_PROBE.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|callback| callback(path, LogOpenFlags::observed(open)))
    })
}

/// Clears the calling thread's probe when the scope ends (a return or an unwind). R7 R2-16: the callback is taken
/// out of the slot under the borrow, the borrow is released, and only then is the callback dropped, so a destructor
/// of a value it captured that calls [`open_log`] (or sets a new probe) finds the slot free, never a borrow panic.
#[cfg(feature = "r7-log-open-probe")]
#[derive(Debug)]
struct LogOpenProbeScope;

#[cfg(feature = "r7-log-open-probe")]
impl Drop for LogOpenProbeScope {
    fn drop(&mut self) {
        // the borrow ends when the closure returns; the taken callback is dropped after it, outside the borrow
        let callback = LOG_OPEN_PROBE.with(|slot| slot.borrow_mut().take());
        drop(callback);
    }
}

/// R7 R2-12 (dedicated test build only, feature `r7-log-open-probe`; round 2b admission amendment). For the
/// duration of `body`, on the CALLING THREAD only, every `open_log` call (so `append_line` and the AlertStore
/// alerts.jsonl append) gives its path and the flags it would pass to the OS to `callback`, and returns
/// `Err(callback(path, flags))` before any file system call: no lstat, no classification, no fstat, and no way to
/// supply a file or a success. Other threads and every call outside `body` open as the ordinary build does. The
/// probe is removed when `body` returns or panics. A nested call panics and leaves the outer probe in place.
#[cfg(feature = "r7-log-open-probe")]
#[doc(hidden)]
pub fn with_log_open_boundary<R>(
    callback: impl Fn(&Path, LogOpenFlags) -> io::Error + 'static,
    body: impl FnOnce() -> R,
) -> R {
    LOG_OPEN_PROBE.with(|slot| {
        // a shared borrow first: a call from inside a running callback also meets this check
        assert!(
            slot.borrow().is_none(),
            "with_log_open_boundary: nested call (a probe is already set on this thread)"
        );
        *slot.borrow_mut() = Some(Box::new(callback));
    });
    let _scope = LogOpenProbeScope;
    body()
}

/// R7 R2-5: the error of a failed [`open_log`]. The final name is lstat-ed (no follow); an entry there that is not
/// a regular file with one link (a link, a dangling link, a folder, a socket, a device, a hard-linked file) gives
/// [`plain_file`]'s error. ENXIO from a FIFO (no reader) stays the OS error ENXIO, and so does every other open
/// error when lstat fails or shows a regular file with one link. The lstat only names the refusal: it never makes
/// an open succeed.
fn open_refusal(path: &Path, err: rustix::io::Errno) -> io::Error {
    let Ok(st) = rustix::fs::lstat(path) else {
        return err.into();
    };
    if err == rustix::io::Errno::NXIO
        && rustix::fs::FileType::from_raw_mode(st.st_mode) == rustix::fs::FileType::Fifo
    {
        return err.into();
    }
    match plain_file(&st, &file_name(path)) {
        Ok(()) => err.into(),
        Err(refusal) => refusal,
    }
}

/// R7 item 2: when the log at `path` is over `max_bytes` (lstat), move it to `<path>.1`. That happens only when
/// lstat(path) is a regular file with one link and lstat(`<path>.1`) is missing or a regular file with one link;
/// anything else is an error, and nothing is moved. A failed move only means no rotation (Python's os.replace in
/// a try). Not over `max_bytes`, or no file: Ok, nothing moved.
pub fn rotate_over(path: &Path, max_bytes: u64) -> io::Result<()> {
    let Ok(st) = rustix::fs::lstat(path) else {
        return Ok(());
    };
    if u64::try_from(st.st_size).unwrap_or(0) <= max_bytes {
        return Ok(());
    }
    let name = file_name(path);
    plain_file(&st, &name)?;
    let mut old = path.as_os_str().to_owned();
    old.push(".1");
    let old = PathBuf::from(old);
    match rustix::fs::lstat(&old) {
        Ok(o) => plain_file(&o, &format!("{name}.1"))?,
        Err(rustix::io::Errno::NOENT) => {}
        Err(e) => return Err(e.into()),
    }
    let _ = std::fs::rename(path, old);
    Ok(())
}

/// A path for a one-line log record: cleaned, then as is, or JSON-quoted when it holds white space, a quote or a
/// backslash (or is empty).
pub fn log_path(p: &str) -> String {
    let p = text::clean(p, "");
    if p.is_empty() || p.chars().any(|c| py::is_space(c) || c == '"' || c == '\\') {
        pyjson::quote(&p)
    } else {
        p
    }
}

/// [`log_path`] of a path held as bytes (a file name that may not be UTF-8), as Python writes its surrogateescape
/// str: each byte b that is not UTF-8 is the text `\udc<b in hex>`, both bare (the log file's
/// errors="backslashreplace") and inside the JSON quotes (json.dumps). `mmtext.clean` keeps a surrogate (Cs is not a
/// bad category) and works one character at a time, so each valid run is cleaned on its own; the quote rule looks
/// only at the valid text (a surrogate is not white space, a quote or a backslash).
pub fn log_path_bytes(p: &[u8]) -> String {
    let mut runs: Vec<Result<String, u8>> = Vec::new();
    for chunk in p.utf8_chunks() {
        if !chunk.valid().is_empty() {
            runs.push(Ok(text::clean(chunk.valid(), "")));
        }
        runs.extend(chunk.invalid().iter().map(|b| Err(*b)));
    }
    let quote = p.is_empty()
        || runs.iter().any(
            |r| matches!(r, Ok(t) if t.chars().any(|c| py::is_space(c) || c == '"' || c == '\\')),
        );
    let mut out = String::new();
    if quote {
        out.push('"');
    }
    for r in runs {
        match r {
            Ok(t) if quote => {
                let q = pyjson::quote(&t);
                let inner = q.strip_prefix('"').and_then(|x| x.strip_suffix('"'));
                out.push_str(inner.unwrap_or(&q));
            }
            Ok(t) => out.push_str(&t),
            Err(b) => out.push_str(&format!("\\udc{b:02x}")),
        }
    }
    if quote {
        out.push('"');
    }
    out
}

/// An exclusive flock on a lock file (the supervisor, the watchdog and macman share the alert store), released
/// on drop.
#[derive(Debug)]
pub struct Locked {
    file: File,
}

impl Locked {
    /// Take the lock, waiting at most `timeout` seconds (Python's default 5.0). A busy lock past the timeout is an
    /// error of kind TimedOut with the text `lock busy: <path>` (Python's TimeoutError, an OSError).
    pub fn acquire(target: &Path, timeout: f64) -> io::Result<Locked> {
        std::fs::create_dir_all(folder_of(target))?;
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(target)?;
        let wait = Duration::try_from_secs_f64(timeout.max(0.0)).unwrap_or(Duration::MAX);
        let deadline = Instant::now().checked_add(wait);
        loop {
            match rustix::fs::flock(&file, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => return Ok(Locked { file }),
                Err(rustix::io::Errno::WOULDBLOCK) => {
                    if deadline.is_some_and(|d| Instant::now() > d) {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!("lock busy: {}", target.to_string_lossy()),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// `Locked(target)` with the default timeout of 5 seconds.
    pub fn new(target: &Path) -> io::Result<Locked> {
        Locked::acquire(target, 5.0)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        let _ = rustix::fs::flock(&self.file, FlockOperation::Unlock);
    }
}

/// One deletes.log line as the record of schemas/delete-line.schema.json.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteLine {
    pub time: String,
    pub verb: String,
    pub rule: String,
    /// The path as text, for display: a name byte that is not UTF-8 is the visible escape `\udcXX`, the same text
    /// the log writes (R6 fix 6). Never compare names or act on a file with it: use [`DeleteLine::path_bytes`].
    pub path: String,
    /// The path as Python's `path.encode("utf-8", "surrogateescape")`: a `\udcXX` of a quoted path (the record of
    /// a name byte that is not UTF-8, [`log_path_bytes`]) is the byte XX again (R6 fix 5).
    pub path_bytes: Vec<u8>,
    pub bytes: Option<i64>,
    pub guard: String,
    pub machine_id: String,
    pub schema_version: i64,
}

impl DeleteLine {
    /// The record, keys in the Python order.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("time".into(), Value::String(self.time.clone()));
        m.insert("verb".into(), Value::String(self.verb.clone()));
        m.insert("rule".into(), Value::String(self.rule.clone()));
        m.insert("path".into(), Value::String(self.path.clone()));
        m.insert(
            "bytes".into(),
            self.bytes.map_or(Value::Null, |b| Value::Number(b.into())),
        );
        m.insert("guard".into(), Value::String(self.guard.clone()));
        m.insert("machine_id".into(), Value::String(self.machine_id.clone()));
        m.insert(
            "schema_version".into(),
            Value::Number(self.schema_version.into()),
        );
        Value::Object(m)
    }
}

// _DL = ^(\S+ \S+) (\S+) rule=(\S+) path=("(?:[^"\\]|\\.)*"|\S+)(?: bytes=(\d+))? guard=(.*) machine=(\S+) v=(\d+)$
// with Python's \S and \d
static DL: LazyLock<Option<Regex>> = LazyLock::new(|| {
    let ns = format!("[^{}]", py::space_class());
    let d = format!("[{}]", py::decimal_class());
    Regex::new(&format!(
        r#"^({ns}+ {ns}+) ({ns}+) rule=({ns}+) path=("(?:[^"\\]|\\.)*"|{ns}+)(?: bytes=({d}+))? guard=(.*) machine=({ns}+) v=({d}+)$"#
    ))
    .ok()
});

fn range_error(what: &str) -> MmError {
    MmError::new(
        "E_DELETE_LINE",
        format!("{what} is too large"),
        "check deletes.log",
    )
}

/// The bytes of a quoted deletes.log path (`"..."`, the DL pattern's form: every backslash starts an escape) whose
/// JSON holds lone surrogates: each `\udc80`..`\udcff` that is not the low half of a pair is the byte 0x80..0xff
/// (surrogateescape), a pair is its character, the other escapes are JSON's. None for anything else (another lone
/// surrogate, a bad escape, a control character): the caller keeps the JSON error. With the bytes, the display
/// text: each such escape stays the visible `\udcXX` (so `\udcc3\udca9` is never "é" there).
fn quoted_path_bytes(raw: &str) -> Option<(String, Vec<u8>)> {
    let inner: Vec<char> = raw.strip_prefix('"')?.strip_suffix('"')?.chars().collect();
    let hex4 = |k: usize| -> Option<u32> {
        let t: String = inner.get(k..k.checked_add(4)?)?.iter().collect();
        if t.len() != 4 || !t.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(&t, 16).ok()
    };
    let mut out = Vec::new();
    let mut text = String::new();
    let mut i = 0usize;
    fn push(c: char, out: &mut Vec<u8>) {
        let mut b = [0u8; 4];
        out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
    }
    while let Some(&c) = inner.get(i) {
        i = i.saturating_add(1);
        if c != '\\' {
            if u32::from(c) < 0x20 || c == '"' {
                return None;
            }
            push(c, &mut out);
            text.push(c);
            continue;
        }
        let e = *inner.get(i)?;
        i = i.saturating_add(1);
        let simple = match e {
            '"' => Some('"'),
            '\\' => Some('\\'),
            '/' => Some('/'),
            'b' => Some('\u{8}'),
            'f' => Some('\u{c}'),
            'n' => Some('\n'),
            'r' => Some('\r'),
            't' => Some('\t'),
            'u' => None,
            _ => return None,
        };
        if let Some(c) = simple {
            push(c, &mut out);
            text.push(c);
            continue;
        }
        let u = hex4(i)?;
        i = i.saturating_add(4);
        if (0xD800..0xDC00).contains(&u)
            && inner.get(i) == Some(&'\\')
            && inner.get(i.saturating_add(1)) == Some(&'u')
            && let Some(lo) = hex4(i.saturating_add(2))
            && (0xDC00..0xE000).contains(&lo)
        {
            i = i.saturating_add(6);
            // both halves are in range: no overflow
            let cp = 0x10000u32
                .wrapping_add(u.wrapping_sub(0xD800).wrapping_shl(10))
                .wrapping_add(lo.wrapping_sub(0xDC00));
            let c = char::from_u32(cp)?;
            push(c, &mut out);
            text.push(c);
        } else if (0xDC80..=0xDCFF).contains(&u) {
            out.push(u8::try_from(u.wrapping_sub(0xDC00)).ok()?);
            text.push_str(&format!("\\u{u:04x}"));
        } else {
            let c = char::from_u32(u)?;
            push(c, &mut out);
            text.push(c);
        }
    }
    Some((text, out))
}

/// One deletes.log line -> the record, or None when it is no such line. An error where Python raises (a quoted
/// path that is not valid JSON, a number beyond the i64 range).
pub fn parse_delete_line(line: &str) -> Result<Option<DeleteLine>, MmError> {
    let Some(rx) = DL.as_ref() else {
        return Ok(None);
    };
    let Some(c) = rx.captures(line.trim_end_matches('\n')) else {
        return Ok(None);
    };
    let g = |i: usize| c.get(i).map_or("", |m| m.as_str());
    let raw_path = g(4);
    let (path, path_bytes) = if raw_path.starts_with('"') {
        match pyjson::loads(raw_path) {
            Ok(Value::String(s)) => {
                let b = s.clone().into_bytes();
                (s, b)
            }
            Ok(other) => {
                let t = py::str_of(&other);
                let b = t.clone().into_bytes();
                (t, b)
            }
            // Python keeps a lone surrogate; this reader alone turns \udc80..\udcff back into the byte
            Err(e) if e.code == "E_JSON_UNICODE" => quoted_path_bytes(raw_path).ok_or(e)?,
            Err(e) => return Err(e),
        }
    } else {
        (raw_path.to_string(), raw_path.as_bytes().to_vec())
    };
    let bytes = match c.get(5) {
        None => None,
        Some(m) => Some(py::parse_int(m.as_str()).ok_or_else(|| range_error("bytes"))?),
    };
    let v = py::parse_int(g(8)).ok_or_else(|| range_error("v"))?;
    Ok(Some(DeleteLine {
        time: g(1).to_string(),
        verb: g(2).to_string(),
        rule: g(3).to_string(),
        path,
        path_bytes,
        bytes,
        guard: g(6).to_string(),
        machine_id: g(7).to_string(),
        schema_version: v,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R6 fix 5: a record with a raw-byte path, written by this writer, reads back with the exact bytes (Python
    /// 3.14: parse_delete_line keeps the surrogate; `path.encode("utf-8", "surrogateescape")`). Crafted bytes: runs
    /// on every file system.
    #[test]
    fn a_raw_byte_path_reads_back_losslessly() {
        let t = std::env::temp_dir().join(format!("mm-fs-rb-{}", std::process::id()));
        std::fs::create_dir_all(&t).unwrap();
        let f = t.join("deletes.log");
        let raws: [&[u8]; 3] = [
            b"/d/a b\xff\xc3\xa9\xf0\x9f\x98\x80",
            b"/d/0\xff",
            b"/d/\"q\x80\"",
        ];
        for raw in raws {
            let line = format!(
                "2026-01-02 03:04:05 KEEP rule=q path={} guard=refused: slot is a link machine=m1 v=1",
                log_path_bytes(raw)
            );
            append_line(&f, &line, 1 << 20).unwrap();
        }
        let text = std::fs::read_to_string(&f).unwrap();
        let got: Vec<DeleteLine> = text
            .lines()
            .map(|l| parse_delete_line(l).unwrap().unwrap())
            .collect();
        assert_eq!(got[0].path_bytes, raws[0]);
        // R6 fix 6: the display text is the visible escape, one per raw byte
        assert_eq!(got[0].path, "/d/a b\\udcffé😀");
        // a bare path keeps its \udcff as text, as Python reads it (no JSON there)
        assert_eq!(got[1].path, "/d/0\\udcff");
        assert_eq!(got[2].path_bytes, raws[2]);
        // Python's oracle line; other lone surrogates stay the JSON error
        let l = "2026-01-02 03:04:05 KEEP rule=q path=\"/d/a b\\udcff\\u00e9\\ud83d\\ude00\" guard=g machine=m1 v=1";
        assert_eq!(parse_delete_line(l).unwrap().unwrap().path_bytes, raws[0]);
        // two escaped raw bytes that would be "é" as UTF-8 stay two visible escapes in the text
        let l = "2026-01-02 03:04:05 KEEP rule=q path=\"/fixture/slot \\udcc3\\udca9\" guard=g machine=m1 v=1";
        let d = parse_delete_line(l).unwrap().unwrap();
        assert_eq!(d.path, "/fixture/slot \\udcc3\\udca9");
        assert_eq!(d.path_bytes, b"/fixture/slot \xc3\xa9");
        let bad = "2026-01-02 03:04:05 KEEP rule=q path=\"/d/\\ud800\" guard=g machine=m1 v=1";
        assert_eq!(parse_delete_line(bad).unwrap_err().code, "E_JSON_UNICODE");
        let _ = std::fs::remove_dir_all(&t);
    }

    /// Python 3.14 oracle: `mmcore.append_line(f, mmcore.log_path(raw.decode("utf-8", "surrogateescape")))`.
    #[test]
    fn log_path_bytes_writes_python_text() {
        let cases: &[(&[u8], &str)] = &[
            (b"/d/0\xff", "/d/0\\udcff"),
            (b"/d/a b\xff", "\"/d/a b\\udcff\""),
            (b"/d/\xc3\xa9 \xff|", "\"/d/\\u00e9 \\udcff?\""),
            (b"/d/\xf4\x8f\xbe\x80x", "/d/\u{10FF80}x"),
            (b"/d/\xf4\x8f\xbe\x80 x", "\"/d/\\udbff\\udf80 x\""),
            (b"/d/\x07\xff", "/d/?\\udcff"),
            (b"", "\"\""),
        ];
        for (raw, want) in cases {
            assert_eq!(log_path_bytes(raw), *want, "{raw:?}");
        }
        let t = std::env::temp_dir().join(format!("mm-fs-lpb-{}", std::process::id()));
        std::fs::create_dir_all(&t).unwrap();
        let f = t.join("l");
        append_line(&f, &log_path_bytes(b"/d/\xf4\x8f\xbe\x80x"), 1 << 20).unwrap();
        assert_eq!(
            std::fs::read_to_string(&f).unwrap(),
            "/d/\u{10FF80}x\n",
            "valid Unicode stays"
        );
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn delete_lines() {
        let l = "2026-01-02 03:04:05 DELETE rule=S2 path=\"/a b\" bytes=8 guard=pass: x machine=m1 v=1\n";
        let d = parse_delete_line(l).unwrap().unwrap();
        assert_eq!(d.path, "/a b");
        assert_eq!(d.bytes, Some(8));
        assert_eq!(d.guard, "pass: x");
        assert_eq!(parse_delete_line("junk").unwrap(), None);
        assert!(parse_delete_line("a b DELETE rule=S path=\"\\x\" guard=g machine=m v=1").is_err());
    }

    #[test]
    fn log_paths() {
        assert_eq!(log_path("/a/b"), "/a/b");
        assert_eq!(log_path("/a b"), "\"/a b\"");
        assert_eq!(log_path(""), "\"\"");
        assert_eq!(log_path("/a|b"), "/a?b");
    }

    /// R7 R2-12: the one value of the real open holds exactly the bits that `open_log` passed in d5ee149.
    #[test]
    fn log_open_keeps_the_round_two_bits() {
        assert_eq!(
            LOG_OPEN.flags,
            OFlags::WRONLY
                | OFlags::APPEND
                | OFlags::CREATE
                | OFlags::NOFOLLOW
                | OFlags::NONBLOCK
                | OFlags::CLOEXEC
        );
        assert_eq!(
            LOG_OPEN.mode,
            Mode::RUSR | Mode::WUSR | Mode::RGRP | Mode::WGRP | Mode::ROTH | Mode::WOTH
        );
    }
}

/// R7 R2-12: the scoping of the log-open probe (dedicated test build only). Every probe here is inert: it records
/// and returns an error, and every real open outside a probe targets a name whose parent folder does not exist.
#[cfg(test)]
#[cfg(feature = "r7-log-open-probe")]
mod log_open_probe_tests {
    use super::*;
    use std::cell::RefCell;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;

    type Seen = Rc<RefCell<Vec<(PathBuf, LogOpenFlags)>>>;
    type Clear = fn(&mut LogOpenFlags);

    const REFUSAL: &str = "r7 log-open probe refusal";

    /// The intended refusal of a nested registration, written out independently of the code.
    const NESTED: &str =
        "with_log_open_boundary: nested call (a probe is already set on this thread)";

    /// The flags of today's open, written out independently of `LOG_OPEN`.
    const WANT: LogOpenFlags = LogOpenFlags {
        write_only: true,
        append: true,
        create: true,
        no_follow: true,
        non_block: true,
        close_on_exec: true,
        mode: 0o666,
    };

    fn recorder(seen: &Seen) -> impl Fn(&Path, LogOpenFlags) -> io::Error + 'static {
        let seen = Rc::clone(seen);
        move |path, flags| {
            seen.borrow_mut().push((path.to_path_buf(), flags));
            io::Error::other(REFUSAL)
        }
    }

    /// A log name whose parent folder does not exist: a real open of it fails with ENOENT and makes nothing.
    fn absent(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mm-fs-probe-absent-{tag}-{}", std::process::id()));
        assert!(std::fs::symlink_metadata(&dir).is_err(), "{dir:?} exists");
        dir.join("never.log")
    }

    fn assert_absent(path: &Path) {
        let dir = path.parent().unwrap();
        assert!(std::fs::symlink_metadata(dir).is_err(), "{dir:?} was made");
    }

    fn assert_refused(r: io::Result<()>) {
        let e = r.unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Other);
        assert_eq!(e.to_string(), REFUSAL);
    }

    fn assert_real_open(path: &Path) {
        let e = open_log(path).map(drop).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound, "{e}");
        assert_absent(path);
    }

    /// The text of a caught panic (a `&str` or a `String` payload), or None for another payload.
    fn panic_text(payload: &(dyn std::any::Any + Send)) -> Option<String> {
        payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
    }

    /// R7 R2-16: a value whose destructor runs a real `open_log` of `path` and records what it gave.
    #[derive(Debug)]
    struct OpensOnDrop {
        path: PathBuf,
        got: Rc<RefCell<Vec<Result<(), io::ErrorKind>>>>,
    }

    impl Drop for OpensOnDrop {
        fn drop(&mut self) {
            let got = open_log(&self.path).map(drop).map_err(|e| e.kind());
            self.got.borrow_mut().push(got);
        }
    }

    #[test]
    fn both_routes_report_the_bound_flags_and_get_the_refusal() {
        let seen = Seen::default();
        let p = absent("flags");
        let (opened, appended) = with_log_open_boundary(recorder(&seen), || {
            (open_log(&p).map(drop), append_line(&p, "line", u64::MAX))
        });
        assert_refused(opened);
        assert_refused(appended);
        assert_eq!(*seen.borrow(), vec![(p.clone(), WANT), (p.clone(), WANT)]);
        assert_eq!(LogOpenFlags::observed(LOG_OPEN), WANT);
        assert_absent(&p);
    }

    /// The reported flags are read from the bits bound for the OS: dropping one bit clears exactly its field.
    #[test]
    fn observed_flags_follow_each_bound_bit() {
        let fields: [(OFlags, Clear); 5] = [
            (OFlags::APPEND, |f| f.append = false),
            (OFlags::CREATE, |f| f.create = false),
            (OFlags::NOFOLLOW, |f| f.no_follow = false),
            (OFlags::NONBLOCK, |f| f.non_block = false),
            (OFlags::CLOEXEC, |f| f.close_on_exec = false),
        ];
        for (bit, clear) in fields {
            let mut want = WANT;
            clear(&mut want);
            let open = LogOpen {
                flags: LOG_OPEN.flags.difference(bit),
                ..LOG_OPEN
            };
            assert_eq!(LogOpenFlags::observed(open), want, "{bit:?}");
        }
        let rdwr = LogOpen {
            flags: LOG_OPEN
                .flags
                .difference(OFlags::WRONLY)
                .union(OFlags::RDWR),
            ..LOG_OPEN
        };
        assert!(!LogOpenFlags::observed(rdwr).write_only);
        let mode = LogOpen {
            mode: LOG_OPEN.mode.difference(Mode::WOTH).union(Mode::XUSR),
            ..LOG_OPEN
        };
        assert_eq!(LogOpenFlags::observed(mode).mode, 0o764);
    }

    #[test]
    fn outside_the_scope_the_real_open_runs() {
        let seen = Seen::default();
        let p = absent("outside");
        assert_real_open(&p);
        with_log_open_boundary(recorder(&seen), || assert_refused(open_log(&p).map(drop)));
        assert_real_open(&p);
        assert_eq!(seen.borrow().len(), 1);
    }

    #[test]
    fn other_threads_are_not_observed() {
        let seen = Seen::default();
        let p = absent("thread");
        let other = p.clone();
        let kind = with_log_open_boundary(recorder(&seen), move || {
            std::thread::spawn(move || open_log(&other).map(drop).unwrap_err().kind())
                .join()
                .unwrap()
        });
        assert_eq!(kind, io::ErrorKind::NotFound);
        assert!(seen.borrow().is_empty());
        assert_absent(&p);
    }

    #[test]
    fn a_panic_in_the_body_removes_the_probe() {
        let seen = Seen::default();
        let p = absent("panic");
        let r: std::thread::Result<()> = catch_unwind(AssertUnwindSafe(|| {
            with_log_open_boundary(recorder(&seen), || panic!("body panics"))
        }));
        assert!(r.is_err());
        assert_real_open(&p);
        assert!(seen.borrow().is_empty());
        // a new probe can be set again: the old one is gone, not only hidden
        with_log_open_boundary(recorder(&seen), || assert_refused(open_log(&p).map(drop)));
        assert_eq!(seen.borrow().len(), 1);
    }

    #[test]
    fn a_nested_call_panics_and_keeps_the_outer_probe() {
        let outer = Seen::default();
        let inner = Seen::default();
        let p = absent("nested");
        with_log_open_boundary(recorder(&outer), || {
            let nested = catch_unwind(AssertUnwindSafe(|| {
                with_log_open_boundary(recorder(&inner), || ())
            }));
            assert!(nested.is_err());
            assert_refused(open_log(&p).map(drop));
        });
        assert_eq!(outer.borrow().len(), 1);
        assert!(inner.borrow().is_empty());
        assert_real_open(&p);
    }

    /// R7 R2-16 (RV3-4): a nested registration from inside a running callback is caught INSIDE the callback and
    /// must be the intended nested-call refusal (its exact text): any other panic, such as a RefCell borrow panic,
    /// or no panic, fails. The outer probe stays set and receives the next call of the same scope.
    #[test]
    fn a_call_from_inside_the_callback_panics() {
        let seen = Seen::default();
        let inner = Seen::default();
        let nested: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
        let p = absent("callback");
        let q = p.with_file_name("next.log");
        let callback = {
            let seen = Rc::clone(&seen);
            let inner = Rc::clone(&inner);
            let nested = Rc::clone(&nested);
            move |path: &Path, flags: LogOpenFlags| {
                let caught = catch_unwind(AssertUnwindSafe(|| {
                    with_log_open_boundary(recorder(&inner), || ())
                }));
                nested
                    .borrow_mut()
                    .push(caught.err().and_then(|e| panic_text(&*e)));
                seen.borrow_mut().push((path.to_path_buf(), flags));
                io::Error::other(REFUSAL)
            }
        };
        let (first, next) = with_log_open_boundary(callback, || {
            (open_log(&p).map(drop), open_log(&q).map(drop))
        });
        assert_refused(first);
        assert_refused(next);
        assert_eq!(
            *nested.borrow(),
            vec![Some(NESTED.to_owned()), Some(NESTED.to_owned())]
        );
        assert_eq!(*seen.borrow(), vec![(p.clone(), WANT), (q, WANT)]);
        assert!(inner.borrow().is_empty());
        assert_real_open(&p);
        with_log_open_boundary(recorder(&seen), || assert_refused(open_log(&p).map(drop)));
        assert_eq!(seen.borrow().len(), 3);
    }

    /// R7 R2-16 (RV3-4), the teardown control: the scope takes the callback out of the slot and releases the
    /// borrow before it drops the callback, so a captured value whose destructor calls `open_log` gets the ordinary
    /// open (NotFound for a missing parent, nothing made), never a borrow panic; a new probe can be set afterwards.
    #[test]
    fn a_captured_value_dropped_at_teardown_gets_the_real_open() {
        let seen = Seen::default();
        let got: Rc<RefCell<Vec<Result<(), io::ErrorKind>>>> = Rc::default();
        let p = absent("teardown");
        let captured = OpensOnDrop {
            path: p.clone(),
            got: Rc::clone(&got),
        };
        let callback = {
            let seen = Rc::clone(&seen);
            move |path: &Path, flags: LogOpenFlags| {
                let _keep = &captured;
                seen.borrow_mut().push((path.to_path_buf(), flags));
                io::Error::other(REFUSAL)
            }
        };
        let (inside, dropped_inside) =
            with_log_open_boundary(callback, || (open_log(&p).map(drop), got.borrow().len()));
        assert_refused(inside);
        assert_eq!(
            dropped_inside, 0,
            "the captured value is held for the whole scope"
        );
        assert_eq!(*got.borrow(), vec![Err(io::ErrorKind::NotFound)]);
        assert_eq!(*seen.borrow(), vec![(p.clone(), WANT)]);
        assert_absent(&p);
        with_log_open_boundary(recorder(&seen), || assert_refused(open_log(&p).map(drop)));
        assert_eq!(seen.borrow().len(), 2);
        assert_real_open(&p);
    }

    /// R7 R2-16, the normal-return control: the callback is dropped by the time `with_log_open_boundary` returns
    /// (not kept in the slot, not leaked), and outside the scope the real open runs again (NotFound for a missing
    /// parent, nothing made).
    #[test]
    fn a_normal_return_drops_the_callback_and_restores_the_real_open() {
        let seen = Seen::default();
        let alive = Rc::new(());
        let p = absent("return");
        let callback = {
            let seen = Rc::clone(&seen);
            let alive = Rc::clone(&alive);
            move |path: &Path, flags: LogOpenFlags| {
                let _keep = &alive;
                seen.borrow_mut().push((path.to_path_buf(), flags));
                io::Error::other(REFUSAL)
            }
        };
        let (inside, held) = with_log_open_boundary(callback, || {
            (open_log(&p).map(drop), Rc::strong_count(&alive))
        });
        assert_refused(inside);
        assert_eq!(held, 2, "the callback is held inside the scope");
        assert_eq!(
            Rc::strong_count(&alive),
            1,
            "the callback outlived the scope"
        );
        assert_real_open(&p);
        assert_eq!(*seen.borrow(), vec![(p.clone(), WANT)]);
    }
}
