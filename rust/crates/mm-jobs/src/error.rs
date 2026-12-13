// SPDX-License-Identifier: Apache-2.0
//! A Python exception as a value: its class name and its `str(e)`. The jobs catch it exactly where the Python
//! catches the exception, and return it where the Python lets it go up to the caller.

use std::fmt;
use std::io;

use mm_base::MmError;
use mm_base::py;

/// One Python exception: `class` is its class name (`KeyError`, `OSError`, `MMError`, ...), `msg` is `str(e)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobError {
    pub class: String,
    pub msg: String,
    /// `repr(e)`: `KeyError('k')`, `PermissionError(1, 'Operation not permitted')`.
    pub repr: String,
}

impl JobError {
    /// An exception made with one text argument: `str(e)` is the text, `repr(e)` is `Class('text')`.
    pub fn new(class: impl Into<String>, msg: impl Into<String>) -> JobError {
        let (class, msg) = (class.into(), msg.into());
        let repr = format!("{class}({})", py::repr_str(&msg));
        JobError { class, msg, repr }
    }

    /// `KeyError(key)`: `str(e)` is the key's repr.
    pub fn key(key: &str) -> JobError {
        let msg = py::repr_str(key);
        JobError {
            class: "KeyError".into(),
            repr: format!("KeyError({msg})"),
            msg,
        }
    }

    /// A `TypeError` with its text.
    pub fn type_error(msg: impl Into<String>) -> JobError {
        JobError::new("TypeError", msg)
    }

    /// A `ValueError` with its text.
    pub fn value_error(msg: impl Into<String>) -> JobError {
        JobError::new("ValueError", msg)
    }

    /// The OSError subclass Python raises for this error, with `str(e)` (`[Errno 2] No such file or directory: 'p'`).
    pub fn os(e: &io::Error, path: Option<&str>) -> JobError {
        let class = os_class(e).to_string();
        let msg = py::oserror_text(e, path);
        let repr = match e.raw_os_error() {
            Some(code) => {
                let full = e.to_string();
                let suffix = format!(" (os error {code})");
                let strerror = full.strip_suffix(&suffix).unwrap_or(&full).to_string();
                match path {
                    Some(p) => format!(
                        "{class}({code}, {}, {})",
                        py::repr_str(&strerror),
                        py::repr_str(p)
                    ),
                    None => format!("{class}({code}, {})", py::repr_str(&strerror)),
                }
            }
            None => format!("{class}({})", py::repr_str(&msg)),
        };
        JobError { class, msg, repr }
    }

    /// The error is an OSError (or a subclass: TimeoutError, ProcessLookupError, ...).
    pub fn is_os(&self) -> bool {
        is_os_class(&self.class)
    }
}

impl fmt::Display for JobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.class, self.msg)
    }
}

impl std::error::Error for JobError {}

impl From<MmError> for JobError {
    fn from(e: MmError) -> JobError {
        JobError::new("MMError", e.to_string())
    }
}

impl From<io::Error> for JobError {
    fn from(e: io::Error) -> JobError {
        JobError::os(&e, None)
    }
}

/// The Python OSError subclass for an io error (errno), `TimeoutError` for a busy lock.
pub fn os_class(e: &io::Error) -> &'static str {
    if e.kind() == io::ErrorKind::TimedOut && e.raw_os_error().is_none() {
        return "TimeoutError";
    }
    match e.raw_os_error() {
        Some(c) if c == rustix::io::Errno::NOENT.raw_os_error() => "FileNotFoundError",
        Some(c) if c == rustix::io::Errno::EXIST.raw_os_error() => "FileExistsError",
        Some(c) if c == rustix::io::Errno::NOTDIR.raw_os_error() => "NotADirectoryError",
        Some(c) if c == rustix::io::Errno::ISDIR.raw_os_error() => "IsADirectoryError",
        Some(c)
            if c == rustix::io::Errno::ACCESS.raw_os_error()
                || c == rustix::io::Errno::PERM.raw_os_error() =>
        {
            "PermissionError"
        }
        Some(c) if c == rustix::io::Errno::SRCH.raw_os_error() => "ProcessLookupError",
        Some(c) if c == rustix::io::Errno::TIMEDOUT.raw_os_error() => "TimeoutError",
        Some(c) if c == rustix::io::Errno::INTR.raw_os_error() => "InterruptedError",
        Some(c) if c == rustix::io::Errno::CHILD.raw_os_error() => "ChildProcessError",
        Some(c)
            if c == rustix::io::Errno::AGAIN.raw_os_error()
                || c == rustix::io::Errno::ALREADY.raw_os_error()
                || c == rustix::io::Errno::INPROGRESS.raw_os_error() =>
        {
            "BlockingIOError"
        }
        _ => "OSError",
    }
}

/// The class is OSError or one of its subclasses (TimeoutError included).
pub fn is_os_class(class: &str) -> bool {
    matches!(
        class,
        "OSError"
            | "FileNotFoundError"
            | "FileExistsError"
            | "NotADirectoryError"
            | "IsADirectoryError"
            | "PermissionError"
            | "ProcessLookupError"
            | "TimeoutError"
            | "InterruptedError"
            | "ChildProcessError"
            | "BlockingIOError"
    )
}

/// mmdelete.ERROR_TEXT_MAX: characters of one failed rule's error kept for its log line and DELETES_FAILED.
pub const ERROR_TEXT_MAX: i64 = 200;

/// `mmdelete.error_text(e)`: `"<class>: <message>"` with its white space runs made one space, at most 200 characters.
pub fn error_text(e: &JobError) -> String {
    let t = format!("{}: {}", e.class, e.msg);
    let joined = py::split_ws(&t).join(" ");
    py::slice(&joined, None, Some(ERROR_TEXT_MAX)).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts() {
        assert_eq!(error_text(&JobError::key("roots")), "KeyError: 'roots'");
        let e = JobError::new("ValueError", "a\n  b\tc ");
        assert_eq!(error_text(&e), "ValueError: a b c");
        let long = JobError::new("X", "y".repeat(300));
        assert_eq!(py::str_len(&error_text(&long)), 200);
        assert_eq!(
            JobError::new("ProcessLookupError", "process identity changed").repr,
            "ProcessLookupError('process identity changed')"
        );
        assert_eq!(JobError::key("k").repr, "KeyError('k')");
        let perm = io::Error::from_raw_os_error(1);
        assert_eq!(
            JobError::os(&perm, None).repr,
            "PermissionError(1, 'Operation not permitted')"
        );
        let nf = io::Error::from_raw_os_error(2);
        assert_eq!(os_class(&nf), "FileNotFoundError");
        assert_eq!(
            JobError::os(&nf, Some("/x")).msg,
            "[Errno 2] No such file or directory: '/x'"
        );
    }
}
