// SPDX-License-Identifier: Apache-2.0
//! The failures of the collectors and their storage reason (`mmstorage_linux._error`).
//!
//! Python raises `Cut` (a `ValueError` subclass) for a bound, `ValueError`/`TypeError`/`KeyError`/
//! `AttributeError` for bad data, and `OSError` for a system call. Rust keeps the same three classes.

use std::fmt;
use std::io;

/// One collector failure.
#[derive(Debug)]
pub enum Fail {
    /// A size, count or depth bound (Python `Cut`): reason `truncated`.
    Cut(&'static str),
    /// Bad data (Python `ValueError`, `TypeError`, `KeyError`, `AttributeError`): reason `invalid_data`.
    Invalid(&'static str),
    /// A failed system call (Python `OSError`).
    Os(io::Error),
}

impl Fail {
    /// `mmstorage_linux._error`: the storage reason for this failure.
    pub fn reason(&self) -> &'static str {
        match self {
            Fail::Cut(_) => "truncated",
            Fail::Invalid(_) => "invalid_data",
            Fail::Os(e) => os_reason(e),
        }
    }

    /// True for a Python `FileNotFoundError` (ENOENT).
    pub fn not_found(&self) -> bool {
        matches!(self, Fail::Os(e) if e.kind() == io::ErrorKind::NotFound)
    }

    /// The `E_STORAGE` error of this failure (the vector form): the Python class and message.
    pub fn to_mm_error(&self) -> mm_base::MmError {
        let class = match self {
            Fail::Cut(_) => "Cut",
            Fail::Invalid(_) => "ValueError",
            Fail::Os(_) => "OSError",
        };
        mm_base::MmError::new(
            "E_STORAGE",
            format!("{class}: {self}"),
            "check the storage metadata",
        )
    }

    /// True for a `Cut`.
    pub fn is_cut(&self) -> bool {
        matches!(self, Fail::Cut(_))
    }
}

/// The reason of an `OSError`: `PermissionError` (EACCES, EPERM) is `permission_denied`; ENOSYS and ENOTSUP are
/// `unsupported`; any other error is `read_failed`.
pub fn os_reason(e: &io::Error) -> &'static str {
    let errno = rustix::io::Errno::from_io_error(e);
    match errno {
        Some(rustix::io::Errno::ACCESS) | Some(rustix::io::Errno::PERM) => "permission_denied",
        Some(rustix::io::Errno::NOSYS) | Some(rustix::io::Errno::NOTSUP) => "unsupported",
        _ if e.kind() == io::ErrorKind::PermissionDenied => "permission_denied",
        _ => "read_failed",
    }
}

impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fail::Cut(what) | Fail::Invalid(what) => f.write_str(what),
            Fail::Os(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Fail {}

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Self {
        Fail::Os(e)
    }
}

impl From<rustix::io::Errno> for Fail {
    fn from(e: rustix::io::Errno) -> Self {
        Fail::Os(io::Error::from(e))
    }
}

/// A short result alias.
pub type Res<T> = Result<T, Fail>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons_match_python_error_classes() {
        assert_eq!(Fail::Cut("x").reason(), "truncated");
        assert_eq!(Fail::Invalid("x").reason(), "invalid_data");
        let e = |n| Fail::Os(io::Error::from(n));
        assert_eq!(e(rustix::io::Errno::ACCESS).reason(), "permission_denied");
        assert_eq!(e(rustix::io::Errno::PERM).reason(), "permission_denied");
        assert_eq!(e(rustix::io::Errno::NOSYS).reason(), "unsupported");
        assert_eq!(e(rustix::io::Errno::NOTSUP).reason(), "unsupported");
        assert_eq!(e(rustix::io::Errno::NOENT).reason(), "read_failed");
        assert!(e(rustix::io::Errno::NOENT).not_found());
        assert_eq!(Fail::Os(io::Error::other("x")).reason(), "read_failed");
    }
}
