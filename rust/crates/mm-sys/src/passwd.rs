// SPDX-License-Identifier: Apache-2.0
//! The password database's home folder (Python `pwd.getpwnam(name).pw_dir` and `pwd.getpwuid(uid).pw_dir`), for
//! `os.path.expanduser`. The same reentrant calls on macOS and Linux.

use std::ffi::{CStr, CString};

/// The largest buffer tried for one entry (the size doubles on ERANGE from 1024 bytes).
const MAX_BUFFER: usize = 1 << 20;

pub(crate) fn home(name: Option<&str>) -> Option<String> {
    let cname = match name {
        Some(n) => Some(CString::new(n).ok()?), // a name with a NUL: Python raises; no account
        None => None,
    };
    let uid = rustix::process::getuid().as_raw();
    let mut size: usize = 1024;
    loop {
        let mut buf: Vec<libc::c_char> = vec![0; size];
        // SAFETY: `libc::passwd` is a plain C struct of integers and pointers; all-zero is a valid value for the
        // out parameter that getpw*_r fills.
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let rc = match &cname {
            // SAFETY: `c` is a NUL-terminated string that outlives the call; `pwd`, `result` and `buf` (valid for
            // `buf.len()` bytes) are live, exclusive and writable for the whole call.
            Some(c) => unsafe {
                libc::getpwnam_r(
                    c.as_ptr(),
                    &mut pwd,
                    buf.as_mut_ptr(),
                    buf.len(),
                    &mut result,
                )
            },
            // SAFETY: as above; the uid is a plain integer.
            None => unsafe {
                libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut result)
            },
        };
        if rc == libc::ERANGE && size < MAX_BUFFER {
            size = size.saturating_mul(2);
            continue;
        }
        if rc == libc::EINTR {
            continue;
        }
        if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
            return None; // no such account (Python's KeyError), or the lookup failed
        }
        // SAFETY: on success `pw_dir` points to a NUL-terminated string inside `buf`, which is still alive and
        // not written to while the string is copied out.
        let dir = unsafe { CStr::from_ptr(pwd.pw_dir) };
        return Some(dir.to_string_lossy().into_owned());
    }
}

pub(crate) fn current_username_bytes() -> Option<Vec<u8>> {
    let uid = rustix::process::getuid().as_raw();
    let mut size: usize = 1024;
    loop {
        let mut buf: Vec<libc::c_char> = vec![0; size];
        // SAFETY: `libc::passwd` is a plain C struct of integers and pointers; all-zero is a valid value for the
        // out parameter that getpwuid_r fills.
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: `pwd`, `result` and `buf` (valid for `buf.len()` bytes) are live, exclusive and writable for
        // the whole call; `uid` is a plain integer.
        let rc =
            unsafe { libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut result) };
        if rc == libc::ERANGE && size < MAX_BUFFER {
            size = size.saturating_mul(2);
            continue;
        }
        if rc == libc::EINTR {
            continue;
        }
        if rc != 0 || result.is_null() || pwd.pw_name.is_null() {
            return None;
        }
        // SAFETY: on success `pw_name` points to a NUL-terminated string inside `buf`, which is still alive and
        // not written to while the bytes are copied out.
        let name = unsafe { CStr::from_ptr(pwd.pw_name) };
        return Some(name.to_bytes().to_vec());
    }
}

pub(crate) fn current_username() -> Option<String> {
    String::from_utf8(current_username_bytes()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn homes() {
        let root = home(Some("root")).unwrap();
        assert!(root == "/var/root" || root == "/root", "{root}");
        assert_eq!(home(Some("no-such-account-mm-test")), None);
        assert_eq!(home(Some("a\0b")), None);
        assert!(home(None).is_some_and(|h| h.starts_with('/')));
    }
}
