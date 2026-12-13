// SPDX-License-Identifier: Apache-2.0
//! The no-follow file helpers of `core/mmsuper.py`: `read_nofollow` (a regular file read without following a link
//! and without blocking on a FIFO) and `keep_copy` (a NEW copy file beside it, never replacing or following one).

use std::io::{self, Read, Write};
use std::path::Path;

use rustix::fs::{FileType, Mode, OFlags};
use rustix::io::Errno;

use crate::files::exc_name;

/// `mmsuper.KEEP_COPIES`: NAME, NAME.2 .. NAME.9.
pub const KEEP_COPIES: usize = 9;

/// A replacement of [`keep_copy`] (the Python tests patch `mmsuper.keep_copy`).
pub type KeepCopyFn = Box<dyn FnMut(&Path, &str, &[u8]) -> (Option<String>, Option<String>)>;

thread_local! {
    static KEEP_COPY_HOOK: std::cell::RefCell<Option<KeepCopyFn>> = const { std::cell::RefCell::new(None) };
}

/// A test seam: while the guard lives, the supervisor's copies on THIS thread (at `Supervisor::new` and in each
/// tick's `save_state`) go through `f` in place of [`keep_copy`] (`mock.patch.object(mmsuper, "keep_copy", f)`).
#[doc(hidden)]
#[must_use = "the hook ends when the guard is dropped"]
pub fn patch_keep_copy(f: KeepCopyFn) -> KeepCopyGuard {
    let old = KEEP_COPY_HOOK.with(|h| h.borrow_mut().replace(f));
    KeepCopyGuard { old: Some(old) }
}

/// Ends a [`patch_keep_copy`] when dropped (the earlier hook, if any, comes back).
#[doc(hidden)]
pub struct KeepCopyGuard {
    old: Option<Option<KeepCopyFn>>,
}

impl std::fmt::Debug for KeepCopyGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeepCopyGuard")
    }
}

impl Drop for KeepCopyGuard {
    fn drop(&mut self) {
        let old = self.old.take().flatten();
        KEEP_COPY_HOOK.with(|h| *h.borrow_mut() = old);
    }
}

/// [`keep_copy`], or the patched one on this thread.
pub fn keep_copy_seam(folder: &Path, name: &str, data: &[u8]) -> (Option<String>, Option<String>) {
    let hooked = KEEP_COPY_HOOK.with(|h| h.borrow_mut().as_mut().map(|f| f(folder, name, data)));
    hooked.unwrap_or_else(|| keep_copy(folder, name, data))
}

/// The Python exception class of a rustix error.
fn class(e: Errno) -> &'static str {
    exc_name(&io::Error::from(e))
}

/// `mmsuper.read_nofollow(p)`: `(bytes, why)` of a regular file, opened without following a link and without
/// blocking (a FIFO). why: None, `missing` (ENOENT), `a link` (also a dangling one), `not a regular file`, or the
/// error's class name.
pub fn read_nofollow(p: &Path) -> (Option<Vec<u8>>, Option<String>) {
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = match rustix::fs::open(p, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return (None, Some("missing".into())),
        Err(Errno::LOOP) => return (None, Some("a link".into())),
        Err(e) => return (None, Some(class(e).into())),
    };
    match rustix::fs::fstat(&fd) {
        Ok(st) if FileType::from_raw_mode(st.st_mode) == FileType::RegularFile => {}
        Ok(_) => return (None, Some("not a regular file".into())),
        Err(e) => return (None, Some(class(e).into())),
    }
    let mut f = std::fs::File::from(fd);
    let mut out = Vec::new();
    match f.read_to_end(&mut out) {
        Ok(_) => (Some(out), None),
        Err(e) => (None, Some(exc_name(&e).into())),
    }
}

/// `mmsuper.keep_copy(folder, name, data)`: write data to a NEW file in folder (opened without following a link):
/// name, else name.2 .. name.9, each with O_CREAT|O_EXCL|O_NOFOLLOW and mode 0600, so an existing copy (or a link
/// in its place) is never replaced or followed. Returns `(the name written, None)` or `(None, why)`.
pub fn keep_copy(folder: &Path, name: &str, data: &[u8]) -> (Option<String>, Option<String>) {
    let dflags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let dfd = match rustix::fs::open(folder, dflags, Mode::empty()) {
        Ok(fd) => fd,
        Err(e) => return (None, Some(format!("state folder: {}", class(e)))),
    };
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    for i in 1..=KEEP_COPIES {
        let n = if i == 1 {
            name.to_string()
        } else {
            format!("{name}.{i}")
        };
        let fd = match rustix::fs::openat(&dfd, n.as_str(), flags, Mode::from_raw_mode(0o600)) {
            Ok(fd) => fd,
            Err(Errno::EXIST) => continue,
            Err(e) => return (None, Some(class(e).into())),
        };
        let mut f = std::fs::File::from(fd);
        if let Err(e) = f.write_all(data).and_then(|()| f.sync_all()) {
            return (
                None,
                Some(format!("{} while writing {n} (kept)", exc_name(&e))),
            );
        }
        return (Some(n), None);
    }
    (
        None,
        Some(format!(
            "{name} to {name}.{KEEP_COPIES} exist already (all kept)"
        )),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    /// A folder of its own for each test: the tests run in parallel threads, so the name holds a process-wide
    /// counter, and `create_dir` (not `_all`) refuses a folder that exists already.
    fn tmp() -> std::path::PathBuf {
        loop {
            let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let d = std::env::temp_dir().join(format!(
                "mm-ctlfile-{}-{}-{n}",
                std::process::id(),
                mm_base::time::now().to_bits()
            ));
            if std::fs::create_dir(&d).is_ok() {
                return d;
            }
        }
    }

    #[test]
    fn reads_a_regular_file_and_refuses_the_rest() {
        let d = tmp();
        let f = d.join("controller.json");
        assert_eq!(read_nofollow(&f), (None, Some("missing".into())));
        std::fs::write(&f, b"{}").unwrap();
        assert_eq!(read_nofollow(&f), (Some(b"{}".to_vec()), None));
        let l = d.join("link");
        std::os::unix::fs::symlink("nowhere", &l).unwrap();
        assert_eq!(read_nofollow(&l), (None, Some("a link".into())));
        assert_eq!(read_nofollow(&d), (None, Some("not a regular file".into())));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn keeps_new_copies_only() {
        let d = tmp();
        assert_eq!(
            keep_copy(&d, "c.unreadable", b"a"),
            (Some("c.unreadable".into()), None)
        );
        assert_eq!(
            keep_copy(&d, "c.unreadable", b"b"),
            (Some("c.unreadable.2".into()), None)
        );
        assert_eq!(std::fs::read(d.join("c.unreadable")).unwrap(), b"a");
        for _ in 3..=KEEP_COPIES {
            assert!(keep_copy(&d, "c.unreadable", b"x").0.is_some());
        }
        assert_eq!(
            keep_copy(&d, "c.unreadable", b"y"),
            (
                None,
                Some("c.unreadable to c.unreadable.9 exist already (all kept)".into())
            )
        );
        assert_eq!(
            keep_copy(&d.join("none"), "c", b"y"),
            (None, Some("state folder: FileNotFoundError".into()))
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_patch_lasts_while_its_guard_lives() {
        let d = tmp();
        {
            let _g = patch_keep_copy(Box::new(|_, _, _| (None, Some("PermissionError".into()))));
            assert_eq!(
                keep_copy_seam(&d, "c", b"x"),
                (None, Some("PermissionError".into()))
            );
        }
        assert_eq!(keep_copy_seam(&d, "c", b"x"), (Some("c".into()), None));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
