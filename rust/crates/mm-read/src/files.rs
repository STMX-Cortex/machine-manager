// SPDX-License-Identifier: Apache-2.0
//! `mmread`'s queue-side file reads: regular files only, opened without following a link and without waiting.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use mm_base::text::split_lines;
use rustix::fs::{FileType, FlockOperation, Mode, OFlags};
use rustix::io::Errno;

/// `FILE_READ_MAX`: bytes read from a file that agents may write.
pub const FILE_READ_MAX: usize = 4096;
/// `NOT_A_FILE`: a link, FIFO, socket or other kind that is not a regular file (SLOT_NOT_A_FILE).
pub const NOT_A_FILE: &str = "not_a_file";
/// `UNREADABLE`: a regular file that cannot be opened or read (QUEUE_FILE_UNREADABLE).
pub const UNREADABLE: &str = "unreadable";

/// Why `open_regular` refused.
#[derive(Debug)]
pub enum OpenError {
    /// `NotRegular`: something other than a regular file is at the path.
    NotRegular,
    /// The open's own error (`FileNotFoundError` when nothing is there).
    Os(std::io::Error),
}

/// `open_regular(path)`: a read-only descriptor of the regular file at `path`, opened with `O_NOFOLLOW` and
/// `O_NONBLOCK` (a FIFO opens at once). A link, FIFO, folder or socket is `NotRegular`.
pub fn open_regular(path: &Path) -> Result<OwnedFd, OpenError> {
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = match rustix::fs::open(path, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(e) if e == Errno::LOOP => return Err(OpenError::NotRegular), // O_NOFOLLOW on a link
        Err(e) => {
            if e != Errno::NOENT {
                // e.g. EOPNOTSUPP for a socket, EACCES for a mode-000 file: which kind is there?
                let regular = rustix::fs::lstat(path)
                    .map_or(true, |st| FileType::from_raw_mode(st.st_mode).is_file());
                if !regular {
                    return Err(OpenError::NotRegular);
                }
            }
            return Err(OpenError::Os(e.into()));
        }
    };
    match rustix::fs::fstat(&fd) {
        Ok(st) if FileType::from_raw_mode(st.st_mode).is_file() => Ok(fd),
        Ok(_) => Err(OpenError::NotRegular),
        Err(e) => Err(OpenError::Os(e.into())), // Python's os.fstat error propagates as OSError
    }
}

/// One `os.read(fd, limit)`: a single read call (it may return fewer bytes).
fn read_once(fd: &OwnedFd, limit: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; limit];
    loop {
        match rustix::io::read(fd, &mut buf) {
            Ok(n) => {
                buf.truncate(n);
                return Ok(buf);
            }
            Err(Errno::INTR) => continue, // Python retries EINTR (PEP 475)
            Err(e) => return Err(e.into()),
        }
    }
}

/// `read_regular(path, limit)`: at most `limit` bytes from the start of the regular file, or `None` when it is
/// missing, not a regular file or unreadable.
pub fn read_regular(path: &Path, limit: usize) -> Option<Vec<u8>> {
    let fd = open_regular(path).ok()?;
    read_once(&fd, limit).ok()
}

/// `flock_held(path)`: (held, first line, problem). Another process holds an flock on the regular file; its first
/// line (UTF-8 with replacement, `\r` stripped from the end, at most 240 characters). A missing file is not held,
/// with no problem; any other failure counts as not held, with `NOT_A_FILE` or `UNREADABLE`.
pub fn flock_held(path: &Path) -> (bool, Option<String>, Option<&'static str>) {
    let fd = match open_regular(path) {
        Ok(fd) => fd,
        Err(OpenError::Os(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return (false, None, None);
        }
        Err(OpenError::NotRegular) => return (false, None, Some(NOT_A_FILE)),
        Err(OpenError::Os(_)) => return (false, None, Some(UNREADABLE)),
    };
    match rustix::fs::flock(&fd, FlockOperation::NonBlockingLockShared) {
        Ok(()) => match rustix::fs::flock(&fd, FlockOperation::Unlock) {
            Ok(()) => (false, None, None),
            Err(_) => (false, None, Some(UNREADABLE)),
        },
        Err(e) if e == Errno::WOULDBLOCK || e == Errno::AGAIN => {
            match read_once(&fd, FILE_READ_MAX) {
                Ok(raw) => {
                    let first = raw.split(|b| *b == b'\n').next().unwrap_or(&[]);
                    let text = String::from_utf8_lossy(first);
                    let text = text.trim_end_matches('\r');
                    (true, Some(text.chars().take(240).collect()), None)
                }
                Err(_) => (false, None, Some(UNREADABLE)),
            }
        }
        Err(_) => (false, None, Some(UNREADABLE)),
    }
}

/// `Tail`: new complete lines of a growing file from a saved byte offset (back to 0 when the file shrinks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tail {
    /// The file.
    pub file: PathBuf,
    /// The byte offset read so far (`None`: not started).
    pub offset: Option<u64>,
}

impl Tail {
    /// `Tail(file, offset)`.
    pub fn new(file: impl Into<PathBuf>, offset: Option<u64>) -> Self {
        Tail {
            file: file.into(),
            offset,
        }
    }

    /// `new_lines(start_at_end, limit)`: the complete new lines (records end at line feeds), `None` when the file
    /// cannot be opened as a regular file. The file is opened without waiting (a FIFO in its place answers at
    /// once), checked on the opened descriptor, and sized and read through it (R2a B1; Python sizes the path and
    /// then opens it blocking). A link to a regular file is still followed, as in Python.
    pub fn new_lines(&mut self, start_at_end: bool, limit: u64) -> Option<Vec<String>> {
        let (mut f, size) = open_log(&self.file)?;
        let mut offset = self.offset.unwrap_or(if start_at_end { size } else { 0 });
        if size < offset {
            offset = 0;
        }
        self.offset = Some(offset);
        f.seek(SeekFrom::Start(offset)).ok()?;
        let mut data = Vec::new();
        f.take(limit).read_to_end(&mut data).ok()?;
        let Some(cut) = data.iter().rposition(|b| *b == b'\n') else {
            return Some(Vec::new());
        };
        self.offset = Some(
            offset
                .saturating_add(u64::try_from(cut).unwrap_or(0))
                .saturating_add(1),
        );
        let text = String::from_utf8_lossy(data.get(..cut).unwrap_or(&[])).into_owned();
        Some(split_lines(&text).into_iter().map(str::to_string).collect())
    }
}

/// A log file for reading: opened read-only with `O_NONBLOCK | O_CLOEXEC` (links followed), and kept only when
/// the opened descriptor is a regular file. Returns the file and its size from that descriptor.
fn open_log(path: &Path) -> Option<(File, u64)> {
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    let st = rustix::fs::fstat(&fd).ok()?;
    if !FileType::from_raw_mode(st.st_mode).is_file() {
        return None;
    }
    Some((File::from(fd), u64::try_from(st.st_size).unwrap_or(0)))
}

/// `last_line(file, nbytes)`: the last record of the file's last `nbytes` bytes, or `None`. Opened as
/// `Tail::new_lines` opens (R2a B1): a FIFO or other non-regular file is `None` at once.
pub fn last_line(file: &Path, nbytes: u64) -> Option<String> {
    let (mut f, _) = open_log(file)?;
    let end = f.seek(SeekFrom::End(0)).ok()?;
    f.seek(SeekFrom::Start(end.saturating_sub(nbytes))).ok()?;
    let mut data = Vec::new();
    f.read_to_end(&mut data).ok()?;
    let text = String::from_utf8_lossy(&data).into_owned();
    split_lines(&text).last().map(|l| (*l).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct Dir(PathBuf);
    impl Dir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("mm-c5-read-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Dir(p)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn regular_files_only() {
        let d = Dir::new("regular");
        let f = d.0.join("f");
        std::fs::write(&f, b"one\r\ntwo\n").unwrap();
        assert_eq!(read_regular(&f, 3).as_deref(), Some(&b"one"[..]));
        let link = d.0.join("link");
        std::os::unix::fs::symlink(&f, &link).unwrap();
        assert!(matches!(open_regular(&link), Err(OpenError::NotRegular)));
        assert!(matches!(open_regular(&d.0), Err(OpenError::NotRegular)));
        let fifo = d.0.join("fifo");
        let made = std::process::Command::new("/usr/bin/mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        assert!(matches!(open_regular(&fifo), Err(OpenError::NotRegular)));
        assert!(
            matches!(open_regular(&d.0.join("none")), Err(OpenError::Os(e)) if e.kind() == std::io::ErrorKind::NotFound)
        );
        assert_eq!(read_regular(&link, 10), None);

        assert_eq!(flock_held(&f), (false, None, None));
        assert_eq!(flock_held(&link), (false, None, Some(NOT_A_FILE)));
        assert_eq!(flock_held(&d.0.join("none")), (false, None, None));
        let holder = File::open(&f).unwrap();
        rustix::fs::flock(&holder, FlockOperation::LockExclusive).unwrap();
        assert_eq!(flock_held(&f), (true, Some("one".to_string()), None));
        drop(holder);
        assert_eq!(flock_held(&f), (false, None, None));
    }

    #[test]
    fn tail_and_last_line() {
        let d = Dir::new("tail");
        let f = d.0.join("log");
        std::fs::write(&f, b"a\nb\n").unwrap();
        let mut t = Tail::new(&f, None);
        assert_eq!(t.new_lines(true, 1 << 20), Some(vec![]));
        std::fs::OpenOptions::new()
            .append(true)
            .open(&f)
            .unwrap()
            .write_all(b"c\nd")
            .unwrap();
        assert_eq!(t.new_lines(true, 1 << 20), Some(vec!["c".to_string()]));
        assert_eq!(t.offset, Some(6));
        std::fs::write(&f, b"x\n").unwrap();
        assert_eq!(
            t.new_lines(true, 1 << 20),
            Some(vec!["x".to_string()]),
            "a shrunk file starts again"
        );
        let mut from0 = Tail::new(&f, None);
        assert_eq!(from0.new_lines(false, 1 << 20), Some(vec!["x".to_string()]));
        assert_eq!(Tail::new(d.0.join("none"), None).new_lines(true, 10), None);
        std::fs::write(&f, b"first\nsecond\nthird\n").unwrap();
        assert_eq!(last_line(&f, 4096).as_deref(), Some("third"));
        assert_eq!(last_line(&f, 3).as_deref(), Some("rd"));
        assert_eq!(last_line(&d.0.join("none"), 10), None);
        std::fs::write(&f, b"").unwrap();
        assert_eq!(last_line(&f, 10), None);
    }

    #[test]
    fn logs_never_wait_on_a_fifo() {
        let d = Dir::new("fifo-log");
        let fifo = d.0.join("history.log");
        assert!(
            std::process::Command::new("/usr/bin/mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let link = d.0.join("link.log");
        std::os::unix::fs::symlink(&fifo, &link).unwrap();
        let t = std::time::Instant::now();
        assert_eq!(Tail::new(&fifo, None).new_lines(false, 1 << 20), None);
        assert_eq!(Tail::new(&link, Some(0)).new_lines(true, 1 << 20), None);
        assert_eq!(last_line(&fifo, 4096), None);
        assert_eq!(last_line(&link, 4096), None);
        assert_eq!(Tail::new(&d.0, None).new_lines(false, 10), None, "a folder");
        assert!(t.elapsed() < std::time::Duration::from_secs(2));
        // A link to a regular file is still read, as in Python.
        let real = d.0.join("real.log");
        std::fs::write(&real, b"a\nb\n").unwrap();
        let to_real = d.0.join("to-real.log");
        std::os::unix::fs::symlink(&real, &to_real).unwrap();
        assert_eq!(
            Tail::new(&to_real, None).new_lines(false, 1 << 20),
            Some(vec!["a".to_string(), "b".to_string()])
        );
        assert_eq!(last_line(&to_real, 4096).as_deref(), Some("b"));
    }
}
