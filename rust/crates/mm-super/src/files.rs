// SPDX-License-Identifier: Apache-2.0
//! The mmcore file and text calls the loop makes, as `Result` values (Python raises OSError where these return Err).

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use mm_base::pyjson::{self, DumpOpts};
use mm_base::{MmError, fs, py};
use serde_json::Value;

/// `mmcore.path(*parts)`.
pub fn dpath(parts: &[&str]) -> Result<PathBuf, MmError> {
    mm_base::paths::path(parts)
}

/// An OSError as an error value (its Python class name and text).
pub fn io_err(path: &Path, e: &io::Error) -> MmError {
    MmError::new(
        "E_IO",
        format!("{}: {}: {e}", exc_name(e), path.display()),
        "check the data folder",
    )
}

/// Python's OSError subclass name for an error (`e.__class__.__name__`).
pub fn exc_name(e: &io::Error) -> &'static str {
    use rustix::io::Errno;
    let Some(n) = e.raw_os_error() else {
        return match e.kind() {
            io::ErrorKind::NotFound => "FileNotFoundError",
            io::ErrorKind::PermissionDenied => "PermissionError",
            io::ErrorKind::TimedOut => "TimeoutError",
            _ => "OSError",
        };
    };
    let errno = Errno::from_raw_os_error(n);
    match errno {
        Errno::NOENT => "FileNotFoundError",
        Errno::ACCESS | Errno::PERM => "PermissionError",
        Errno::NOTDIR => "NotADirectoryError",
        Errno::ISDIR => "IsADirectoryError",
        Errno::EXIST => "FileExistsError",
        Errno::INTR => "InterruptedError",
        Errno::AGAIN | Errno::ALREADY | Errno::INPROGRESS => "BlockingIOError",
        Errno::SRCH => "ProcessLookupError",
        Errno::TIMEDOUT => "TimeoutError",
        Errno::CHILD => "ChildProcessError",
        Errno::PIPE | Errno::SHUTDOWN => "BrokenPipeError",
        Errno::CONNREFUSED => "ConnectionRefusedError",
        Errno::CONNRESET => "ConnectionResetError",
        Errno::CONNABORTED => "ConnectionAbortedError",
        _ => "OSError",
    }
}

/// `mmcore.write_atomic(target, text)`.
pub fn write(target: &Path, text: &str) -> Result<(), MmError> {
    fs::write_atomic(target, text).map_err(|e| io_err(target, &e))
}

/// Write the `[user_yield]` banner line atomically inside `data_dir` with mode 0644 (contract 1.5).
/// Refuses invalid names (empty, `.`, `..`, `/`, `\`, NUL), symlinks (`O_NOFOLLOW`), and non-regular targets.
pub fn write_banner(data_dir: &Path, name: &str, line: &str) -> Result<(), MmError> {
    if !mm_base::settings::is_valid_banner_name(name) {
        return Err(MmError::new(
            "E_BANNER",
            format!("invalid banner_file name: {name}"),
            "set user_yield.banner_file to a plain file name inside the data folder",
        ));
    }
    let target = data_dir.join(name);
    if let Ok(meta) = std::fs::symlink_metadata(&target)
        && meta.file_type().is_symlink()
    {
        return Err(MmError::new(
            "E_BANNER",
            format!("banner_file target is a symlink: {}", target.display()),
            "remove the symlink or choose a regular file inside the data folder",
        ));
    }
    match rustix::fs::open(
        &target,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::NONBLOCK
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    ) {
        Ok(fd) => {
            let st = rustix::fs::fstat(&fd).map_err(|e| io_err(&target, &e.into()))?;
            if rustix::fs::FileType::from_raw_mode(st.st_mode) != rustix::fs::FileType::RegularFile
            {
                return Err(MmError::new(
                    "E_BANNER",
                    format!(
                        "banner_file target is not a regular file: {}",
                        target.display()
                    ),
                    "choose a regular file inside the data folder",
                ));
            }
        }
        Err(rustix::io::Errno::NOENT) => {}
        Err(rustix::io::Errno::LOOP) => {
            return Err(MmError::new(
                "E_BANNER",
                format!("banner_file target is a symlink: {}", target.display()),
                "remove the symlink or choose a regular file inside the data folder",
            ));
        }
        Err(e) => return Err(io_err(&target, &e.into())),
    }
    let body = format!("{}\n", line.trim_end_matches('\n'));
    fs::write_atomic_mode(&target, &body, 0o644).map_err(|e| io_err(&target, &e))
}

/// `mmcore.append_line(path, line)` (cleaned; the log moves to `.1` over LOG_MAX_BYTES).
pub fn append(path: &Path, line: &str) -> Result<(), MmError> {
    fs::append_line(path, line, fs::LOG_MAX_BYTES).map_err(|e| io_err(path, &e))
}

/// `mmcore.read_json(target, None)`.
pub fn read_json(path: &Path) -> Result<Option<Value>, MmError> {
    fs::read_json_checked(path)
}

/// The supervisor's `mmcore.read_json(path("override.json"), None)` for `mmdecide.slot_pin` (R6 review B3, fixes 3
/// and 4): Python's plain `json.loads`. A file that cannot be read, is not UTF-8 or is not JSON is None (no pin), and
/// so is one with an int of more than 4300 digits anywhere, also in an ignored field or a replaced repeated key
/// (Python's ValueError); it never ends the tick. An int of any other size stays exact, so `slots` 10**400 clamps
/// to 16 and -10**400 to 1, as in Python. A non-finite float (NaN, Infinity, 1e999), which the port's JSON rule
/// refuses, gives Python's result through a stand-in:
/// - the whole document: its text (`inf`), not an object ("not an object", as Python's float);
/// - `until`: an int beyond the float range ("until not finite");
/// - `slots`: 0.5 ("slots not an integer");
/// - in `reason`: the reason becomes Python's `str()` of it (`nan`, `-inf`, `[nan]`, `{'a': inf}`), the text that
///   slot_decide shows after `pin: `;
/// - elsewhere: null (no reader looks there).
///
/// The JSON rule holds for every other reader.
pub fn read_override(path: &Path) -> Option<Value> {
    read_override_checked(path).ok().flatten()
}

/// [`read_override`], with one more case (R6 fix 6): a document with more non-finite numbers than this port keeps
/// (`pyjson::LISTED_BYTES_MAX`, `LISTED_COUNT_MAX`) is Err(the reason): an INVALID PIN, so no pin is used, the tick
/// goes on and SLOT_STATE:pin names the reason. (Python reads such a file; its owner writes it.)
pub fn read_override_checked(path: &Path) -> Result<Option<Value>, String> {
    let Some(text) = std::fs::read(path)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
    else {
        return Ok(None);
    };
    let (mut v, bad) = match pyjson::loads_listing_nonfinite(&text) {
        Ok(x) => x,
        Err(e) if e.code == "E_JSON_LIMIT" => return Err(e.what),
        Err(_) => return Ok(None),
    };
    if let Some((_, f)) = bad.iter().find(|(p, _)| p.is_empty()) {
        return Ok(Some(Value::String(py::float_repr(*f))));
    }
    if let Value::Object(m) = &mut v {
        // the listed pointers in the reason, indexed: one lookup per node (R6 fix 5)
        let in_reason: HashMap<&str, f64> = bad
            .iter()
            .filter(|(p, _)| p == "/reason" || p.starts_with("/reason/"))
            .map(|(p, f)| (p.as_str(), *f))
            .collect();
        if !in_reason.is_empty()
            && let Some(r) = m.get("reason")
        {
            let shown = match r {
                Value::String(t) => t.clone(),
                other => repr_listed(other, "/reason", &in_reason),
            };
            m.insert("reason".to_string(), Value::String(shown));
        }
        for (ptr, _) in &bad {
            let stand_in = match ptr.as_str() {
                "/until" => format!("1{}", "0".repeat(400)),
                "/slots" => "0.5".to_string(),
                _ => continue,
            };
            if let Ok(n) = stand_in.parse::<serde_json::Number>() {
                m.insert(ptr.trim_start_matches('/').to_string(), Value::Number(n));
            }
        }
    }
    Ok(Some(v))
}

/// Python `repr()` of a value read by `pyjson::loads_listing_nonfinite`, with each listed pointer below `at` as
/// Python's float there (`nan`, `inf`, `-inf`).
fn repr_listed(v: &Value, at: &str, bad: &HashMap<&str, f64>) -> String {
    if let Some(f) = bad.get(at) {
        return py::float_repr(*f);
    }
    match v {
        Value::Array(a) => format!(
            "[{}]",
            a.iter()
                .enumerate()
                .map(|(i, x)| repr_listed(x, &format!("{at}/{i}"), bad))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, x)| {
                    let seg = k.replace('~', "~0").replace('/', "~1");
                    format!(
                        "{}: {}",
                        py::repr_str(k),
                        repr_listed(x, &format!("{at}/{seg}"), bad)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => py::repr(other),
    }
}

/// `json.dumps(v)`.
pub fn dumps(v: &Value) -> String {
    pyjson::dumps_default(v)
}

/// `json.dumps(v, sort_keys=True)`.
pub fn dumps_sorted(v: &Value) -> String {
    pyjson::dumps_sorted(v)
}

/// `json.dumps(v, indent=1)`.
pub fn dumps_indent1(v: &Value) -> String {
    pyjson::dumps(v, &DumpOpts::indented(1))
}

/// `json.dumps(v, sort_keys=True, indent=1)`.
pub fn dumps_sorted_indent1(v: &Value) -> String {
    let mut o = DumpOpts::indented(1);
    o.sort_keys = true;
    pyjson::dumps(v, &o)
}

/// `mmcore.now_local(t)`.
pub fn now_local(t: f64) -> Result<String, MmError> {
    mm_base::time::now_local_checked(Some(t))
}

/// `mmcore.mask(text)`.
pub fn mask(text: &str) -> String {
    mm_base::text::mask(text)
}

/// `mmcore.quoted(value)`.
pub fn quoted(value: &str) -> String {
    mm_base::text::quoted(value)
}
