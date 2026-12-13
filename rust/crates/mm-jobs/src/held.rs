// SPDX-License-Identifier: Apache-2.0
//! Folder descriptors for the deletes (review R3b: S1, S2, B2). A rule opens its trusted root folder once, before
//! it lists anything; every later component is opened relative to a held descriptor without following a link
//! (`openat` with O_NOFOLLOW), and every delete is an `unlinkat` in a held folder. A held folder is also checked
//! against its path (device and inode) right before a delete, so a folder swapped after the find is refused.
//!
//! A recursive delete checks the whole tree first: every name must be UTF-8 (the port never lists or deletes other
//! names) and every entry must be on the candidate's file system (no mount point crossed). A refusal deletes
//! nothing. The delete itself checks the same again, for a change during the delete.

use std::io;

use mm_base::fs::plain_file;
use rustix::fd::OwnedFd;
use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat};

use crate::pathx::join;

/// A device id with all its bits: Darwin's `dev_t` is a signed 32-bit int (negative ids exist), Linux's an
/// unsigned 64-bit one; i128 holds both exactly, so two devices never share a key (R6 fix 5).
pub type Dev = i128;

/// A file system object: (device, inode), each with all the bits of the native field.
pub type Id = (Dev, i128);

/// The deepest folder tree a recursive delete enters (deeper: refused, nothing deleted).
pub const MAX_DEPTH: usize = 1024;

/// The key of a native (st_dev, st_ino) pair, losslessly.
pub fn key(dev: impl Into<i128>, ino: impl Into<i128>) -> Id {
    (dev.into(), ino.into())
}

/// The (device, inode) of a stat result.
pub fn id_of(st: &Stat) -> Id {
    key(st.st_dev, st.st_ino)
}

/// The file type of a stat result.
pub fn kind(st: &Stat) -> FileType {
    FileType::from_raw_mode(st.st_mode)
}

/// (device, inode) of a path, following links; None when it cannot be read.
pub fn path_id(p: &str) -> Option<Id> {
    rustix::fs::stat(p).ok().map(|s| id_of(&s))
}

fn dir_flags(nofollow: bool) -> OFlags {
    let f = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    if nofollow { f | OFlags::NOFOLLOW } else { f }
}

/// One held folder.
#[derive(Debug)]
pub struct Dir {
    fd: OwnedFd,
    /// (device, inode) of the folder when it was opened.
    pub id: Id,
    /// R7 R2-1: the configured path at which this folder was verified ([`Dir::label`]); None for a folder opened
    /// otherwise.
    label: Option<String>,
}

impl Dir {
    fn from_fd(fd: OwnedFd) -> io::Result<Dir> {
        let st = rustix::fs::fstat(&fd)?;
        Ok(Dir {
            id: id_of(&st),
            fd,
            label: None,
        })
    }

    /// R7 R2-1: this folder, labelled with the configured path at which it was verified.
    pub(crate) fn with_label(mut self, label: &str) -> Dir {
        self.label = Some(label.to_string());
        self
    }

    /// R7 R2-1: the configured path at which this folder was verified (`Ctx.data` of the pass, or the
    /// `paths::data_dir()` value of `delete::verify_data_folder`), so that a text after the verification names it
    /// without a second lookup of the configuration. None for a folder opened otherwise (a sub-folder, a rule root).
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// Open a trusted folder by its path: a link on the way is followed (the caller has checked the path).
    pub fn open(path: &str) -> io::Result<Dir> {
        Dir::from_fd(rustix::fs::open(path, dir_flags(false), Mode::empty())?)
    }

    /// Open a folder by its path; its last component must not be a link (ELOOP or ENOTDIR otherwise).
    pub fn open_nofollow(path: &str) -> io::Result<Dir> {
        Dir::from_fd(rustix::fs::open(path, dir_flags(true), Mode::empty())?)
    }

    /// `mmcore.append_line` for the file `name` in this held folder (R6 fixes 5, 6: the default deletes.log): over
    /// `max_bytes` it first moves to `<name>.1` (renameat in this folder), then the cleaned line is appended
    /// (openat O_WRONLY|O_APPEND|O_CREAT|O_NOFOLLOW|O_NONBLOCK: a link there is an error, never followed; a FIFO
    /// never blocks). Only a regular file with one link is written or rotated, and only one over a regular file
    /// with one link (or none): anything else (a FIFO, a device, a hard-linked file) is an error, nothing written.
    pub fn append_line(&self, name: &str, line: &str, max_bytes: u64) -> io::Result<()> {
        let old = format!("{name}.1");
        if let Ok(st) = self.stat(name)
            && u64::try_from(st.st_size).unwrap_or(0) > max_bytes
        {
            plain_file(&st, name)?;
            match self.stat(&old) {
                Ok(o) => plain_file(&o, &old)?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            // as Python's os.replace in a try: a failed move only means no rotation
            let _ = rustix::fs::renameat(&self.fd, name, &self.fd, old.as_str());
        }
        let fd = rustix::fs::openat(
            &self.fd,
            name,
            OFlags::WRONLY
                | OFlags::APPEND
                | OFlags::CREATE
                | OFlags::NOFOLLOW
                | OFlags::NONBLOCK
                | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR | Mode::RGRP | Mode::WGRP | Mode::ROTH | Mode::WOTH,
        )?;
        plain_file(&rustix::fs::fstat(&fd)?, name)?;
        let body = mm_base::text::clean(line.trim_end_matches('\n'), "");
        let mut f = std::fs::File::from(fd);
        std::io::Write::write_all(&mut f, format!("{body}\n").as_bytes())
    }

    /// R7 item 1: the sub-folder `name` (one component), opened without following a link (O_RDONLY|O_DIRECTORY|
    /// O_NOFOLLOW|O_CLOEXEC); when it is missing it is first made (mkdirat, mode 0o777 less the umask; one made by
    /// another process at the same time is fine). A link, a file or a folder that cannot be opened is an error.
    ///
    /// R7 R2-2: an entry that is there and is neither a folder nor a link (a regular file, a FIFO, a device, a
    /// socket) is EEXIST, the error of Python's `os.makedirs(exist_ok=True)` and of the base port's mkdir; such an
    /// entry is never opened (a FIFO never waits). The lstat (no follow, in this folder) only classifies: a folder
    /// is still opened with O_DIRECTORY|O_NOFOLLOW, and a link keeps its open error.
    pub fn sub_or_create(&self, name: &str) -> io::Result<Dir> {
        if self.occupied(name) {
            return Err(rustix::io::Errno::EXIST.into());
        }
        let got = match self.sub(name) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                match rustix::fs::mkdirat(&self.fd, name, Mode::RWXU | Mode::RWXG | Mode::RWXO) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                    Err(e) => return Err(e.into()),
                }
                self.sub(name)
            }
            other => other,
        };
        match got {
            // such an entry made after the first look (a race) gives the same error
            Err(_) if self.occupied(name) => Err(rustix::io::Errno::EXIST.into()),
            other => other,
        }
    }

    /// R7 R2-2: lstat of `name` (no follow) shows an entry that is neither a folder nor a link.
    fn occupied(&self, name: &str) -> bool {
        self.stat(name)
            .is_ok_and(|st| !matches!(kind(&st), FileType::Directory | FileType::Symlink))
    }

    /// R7 item 1: write the file `name` in this folder: a new temporary file `.<name>.<random>.tmp` (openat
    /// O_WRONLY|O_CREAT|O_EXCL|O_NOFOLLOW|O_CLOEXEC, mode 0o666 less the umask), the text, fsync, then renameat
    /// onto `name` in this same folder (a link there is replaced, never followed). On any failure the temporary
    /// file is removed.
    pub fn replace_file(&self, name: &str, text: &str) -> io::Result<()> {
        let (tmp, f) = self.create_temp(name)?;
        let r = (|| {
            let mut f = std::fs::File::from(f);
            std::io::Write::write_all(&mut f, text.as_bytes())?;
            f.sync_all()?;
            drop(f);
            Ok(rustix::fs::renameat(
                &self.fd,
                tmp.as_str(),
                &self.fd,
                name,
            )?)
        })();
        if r.is_err() {
            let _ = rustix::fs::unlinkat(&self.fd, tmp.as_str(), AtFlags::empty());
        }
        r
    }

    /// A new temporary file for [`Dir::replace_file`]: (its name, its fd). The same retry bound on a name that
    /// exists as `mm_base::fs`'s temporary files.
    fn create_temp(&self, name: &str) -> io::Result<(String, OwnedFd)> {
        for _ in 0..mm_base::fs::TEMP_NAME_TRIES {
            let tmp = format!(".{name}.{}.tmp", mm_base::fs::random_name()?);
            match rustix::fs::openat(
                &self.fd,
                tmp.as_str(),
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR | Mode::RGRP | Mode::WGRP | Mode::ROTH | Mode::WOTH,
            ) {
                Ok(fd) => return Ok((tmp, fd)),
                Err(rustix::io::Errno::EXIST) => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "no usable temporary file name",
        ))
    }

    /// R7 item 1: the bytes of the file `name` in this folder, or None (Python's read_json default) when it is
    /// missing, a link, a FIFO, a device, a folder or unreadable. It opens with O_RDONLY|O_NOFOLLOW|O_NONBLOCK|
    /// O_CLOEXEC (never a wait on a FIFO) and reads only after fstat shows a regular file.
    pub fn read_regular(&self, name: &str) -> Option<Vec<u8>> {
        let fd = rustix::fs::openat(
            &self.fd,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .ok()?;
        if kind(&rustix::fs::fstat(&fd).ok()?) != FileType::RegularFile {
            return None;
        }
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut std::fs::File::from(fd), &mut out).ok()?;
        Some(out)
    }

    /// The same folder again (a second fd of it, the same id).
    pub fn try_clone(&self) -> io::Result<Dir> {
        Ok(Dir {
            fd: self.fd.try_clone()?,
            id: self.id,
            label: self.label.clone(),
        })
    }

    /// The sub-folder `name` (one component), never through a link.
    pub fn sub(&self, name: &str) -> io::Result<Dir> {
        Dir::from_fd(rustix::fs::openat(
            &self.fd,
            name,
            dir_flags(true),
            Mode::empty(),
        )?)
    }

    /// The folder at the relative path `rel` (components joined by `/`, no `.` or `..`), every component opened
    /// without following a link. An empty `rel` is this folder again.
    pub fn walk(&self, rel: &str) -> io::Result<Dir> {
        let mut cur = Dir {
            fd: self.fd.try_clone()?,
            id: self.id,
            label: None,
        };
        for part in rel.split('/').filter(|p| !p.is_empty()) {
            if part == "." || part == ".." {
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            }
            cur = cur.sub(part)?;
        }
        Ok(cur)
    }

    /// lstat of the entry `name` in this folder.
    pub fn stat(&self, name: &str) -> io::Result<Stat> {
        Ok(rustix::fs::statat(
            &self.fd,
            name,
            AtFlags::SYMLINK_NOFOLLOW,
        )?)
    }

    /// lstat of the entry whose name is the bytes `name` (a name that need not be UTF-8).
    pub fn stat_bytes(&self, name: &[u8]) -> io::Result<Stat> {
        Ok(rustix::fs::statat(
            &self.fd,
            name,
            AtFlags::SYMLINK_NOFOLLOW,
        )?)
    }

    /// Remove the entry `name` (a folder with `folder`; a link is removed itself, never followed).
    pub fn unlink(&self, name: &str, folder: bool) -> io::Result<()> {
        let f = if folder {
            AtFlags::REMOVEDIR
        } else {
            AtFlags::empty()
        };
        Ok(rustix::fs::unlinkat(&self.fd, name, f)?)
    }

    /// The names in this folder (not `.` and `..`) as bytes, sorted.
    pub fn names(&self) -> io::Result<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        for e in rustix::fs::Dir::read_from(&self.fd)? {
            let b = e?.file_name().to_bytes().to_vec();
            if b != b"." && b != b".." {
                out.push(b);
            }
        }
        out.sort();
        Ok(out)
    }

    /// True when `path` (links followed, as the delete's path would be) names this folder now.
    pub fn is_at(&self, path: &str) -> bool {
        path_id(path) == Some(self.id)
    }
}

/// Why a tree stays whole: a refusal (the reason), or an error of the file system (the error and the path).
#[derive(Debug)]
pub enum TreeError {
    Refused(String),
    Os(io::Error, String),
}

impl TreeError {
    /// The reason text: a refusal's reason, or Python's OSError text with the path.
    pub fn text(&self) -> String {
        match self {
            TreeError::Refused(w) => w.clone(),
            TreeError::Os(e, p) => mm_base::py::oserror_text(e, Some(p)),
        }
    }
}

fn os(p: &str) -> impl Fn(io::Error) -> TreeError + '_ {
    move |e| TreeError::Os(e, p.to_string())
}

/// One walk over the folder `d` (path text `p`): every name must be UTF-8 and every entry on device `dev`; with
/// `delete`, each entry is removed after its own contents. Links are never entered.
fn walk_tree(d: &Dir, p: &str, dev: Dev, depth: usize, delete: bool) -> Result<(), TreeError> {
    if depth > MAX_DEPTH {
        return Err(TreeError::Refused(format!(
            "a folder tree deeper than {MAX_DEPTH}"
        )));
    }
    for raw in d.names().map_err(os(p))? {
        let Ok(name) = String::from_utf8(raw) else {
            return Err(TreeError::Refused(format!(
                "holds a name that is not UTF-8 (in {p})"
            )));
        };
        let child = join(p, &name);
        let st = d.stat(&name).map_err(os(&child))?;
        if id_of(&st).0 != dev {
            return Err(TreeError::Refused(format!(
                "another file system at {child}"
            )));
        }
        let folder = kind(&st) == FileType::Directory;
        if folder {
            let sub = d.sub(&name).map_err(os(&child))?;
            if sub.id != id_of(&st) {
                return Err(TreeError::Refused(format!(
                    "{child} changed during the walk"
                )));
            }
            walk_tree(&sub, &child, dev, depth.saturating_add(1), delete)?;
        }
        if delete {
            d.unlink(&name, folder).map_err(os(&child))?;
        }
    }
    Ok(())
}

/// Check the tree under the held folder `d` (path text `p`) without deleting: the reason it must stay, or Ok.
pub fn check_tree(d: &Dir, p: &str) -> Result<(), TreeError> {
    walk_tree(d, p, d.id.0, 0, false)
}

/// [`check_tree`] against the file system `dev`.
pub fn check_tree_on(d: &Dir, p: &str, dev: Dev) -> Result<(), TreeError> {
    walk_tree(d, p, dev, 0, false)
}

/// Remove the entry `name` of the held folder `parent` (`path` is its path text, for reasons): a file or a link
/// is unlinked itself; a folder must be on the parent's file system, its whole tree is checked first (UTF-8
/// names, one file system), then emptied and removed. A refusal before the first unlink deletes nothing.
pub fn remove_entry(parent: &Dir, name: &str, path: &str) -> Result<(), TreeError> {
    remove_entry_on(parent, name, path, parent.id.0)
}

/// [`remove_entry`] with the file system the whole tree must be on (`dev`; [`remove_entry`] gives the parent's).
pub fn remove_entry_on(parent: &Dir, name: &str, path: &str, dev: Dev) -> Result<(), TreeError> {
    let st = parent.stat(name).map_err(os(path))?;
    if kind(&st) != FileType::Directory {
        return parent.unlink(name, false).map_err(os(path));
    }
    if id_of(&st).0 != dev {
        return Err(TreeError::Refused(format!("another file system at {path}")));
    }
    let d = parent.sub(name).map_err(os(path))?;
    if d.id != id_of(&st) {
        return Err(TreeError::Refused(format!(
            "{path} changed during the walk"
        )));
    }
    walk_tree(&d, path, dev, 0, false)?;
    walk_tree(&d, path, dev, 0, true)?;
    parent.unlink(name, true).map_err(os(path))
}

/// The mtime of a stat result as Python's `st_mtime` (seconds and nanoseconds as one float).
pub fn mtime_of(st: &Stat) -> f64 {
    st.st_mtime as f64 + st.st_mtime_nsec as f64 * 1e-9
}

#[cfg(test)]
mod tests {
    use super::key;

    /// R6 fix 5: Darwin device ids can be negative; two distinct ones never share a key (they were both u64::MAX).
    #[test]
    fn negative_device_ids_stay_distinct() {
        assert_ne!(key(-1i32, 7u64), key(-2i32, 7u64));
        assert_ne!(key(-1i32, 7u64), key(u32::MAX, 7u64));
        assert_eq!(key(-16_777_216i32, 7u64), key(-16_777_216i32, 7u64));
        assert_ne!(
            key(i32::MIN, u64::MAX),
            key(i32::MIN.wrapping_add(1), u64::MAX)
        );
        assert_eq!(key(5u64, 9u64), (5, 9));
    }
}
