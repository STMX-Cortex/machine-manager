// SPDX-License-Identifier: Apache-2.0
//! `mmdelete.clear_entry_at` (contract V2-1, V3-T3): the removal of one direct entry of `mm reclaim`'s cache
//! folder through descriptors only, top down. Re-exported as `delete::clear_entry_at`.
//!
//! The cache folder is opened O_DIRECTORY|O_NOFOLLOW; the entry is looked at and opened at that descriptor without
//! following a link, and must keep the scan's (st_dev, st_ino). A folder is then walked the way Python's
//! `os.fwalk(dir_fd=..., follow_symlinks=False)` walks: every folder below is opened at its parent's descriptor
//! (here with O_NOFOLLOW, and its fstat must equal the lstat taken right before), and every file goes by `unlinkat`
//! in its folder; then the emptied folders go bottom up, deepest first. Nothing below the cache folder is opened or
//! removed by an absolute path. A link inside is never followed and never removed; an entry whose name is in
//! forbidden_parts, or whose path text `refuse(path)` names (a protect glob), is never entered and never removed.
//!
//! H2R2-1 (B1 late window): a folder is opened and listed before its names are acted on, so a folder (or one of its
//! ancestors below the entry) can be moved away and replaced by a link after it was opened. Right before the walk
//! acts on the names of a folder (removing files in pass 1, removing emptied folders in pass 2), every step of the
//! way from the entry down to that folder is looked at again (fstatat without following a link at the parent's
//! descriptor): it must still be a folder with the (st_dev, st_ino) the walk opened. Else nothing in that folder is
//! touched and the delete ends `link` (a link stands there) or `partial` (moved, gone or replaced). So no entry below
//! a swapped folder is ever unlinked through a descriptor that now points outside the cache.
//!
//! Port note (PORT.md exception 10, "names that are not UTF-8 are never listed or deleted"): an entry whose name is
//! not UTF-8 is left in place and the delete ends `partial`.

use std::io;
use std::path::Path;
use std::rc::Rc;

use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat};
use rustix::io::Errno;

use crate::error::{JobError, os_class};
use crate::held::{Id, id_of, kind};

/// The outcome of a delete that did not remove the whole entry: (reason, detail). The reason is one of "changed",
/// "gone", "link", "protected", "partial".
pub type Problem = (String, String);

/// `refuse(path)`: why an entry must stay (a protect glob it matches), or None.
pub type Refuse<'a> = &'a dyn Fn(&str) -> Option<String>;

/// The test seam of the walk (`hygiene::Seams::after_entry`): called with the full path of each folder the walk
/// hands to its consumer (the entry itself is depth 0, a folder directly in it depth 1, ...), after the folder was
/// opened and listed and before the consumer acts on its names.
pub type AfterEntry<'a> = &'a (dyn Fn(&Path, usize) + Sync);

fn problem(reason: &str, detail: impl Into<String>) -> Option<Problem> {
    Some((reason.to_string(), detail.into()))
}

fn dir_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

fn io_err(e: Errno) -> io::Error {
    io::Error::from(e)
}

fn class(e: Errno) -> &'static str {
    os_class(&io_err(e))
}

/// The JobError of an OSError the Python lets go up (it ends the item as KEEP error).
fn raise(e: Errno, what: &str) -> JobError {
    JobError::os(&io_err(e), Some(what))
}

/// st_blocks * 512 (allocated bytes, as du).
fn blocks(st: &Stat) -> Result<u64, JobError> {
    u64::try_from(st.st_blocks)
        .ok()
        .and_then(|b| b.checked_mul(512))
        .ok_or_else(|| JobError::new("OverflowError", "block count out of range"))
}

fn add(total: &mut u64, n: u64) -> Result<(), JobError> {
    *total = total
        .checked_add(n)
        .ok_or_else(|| JobError::new("OverflowError", "freed bytes out of range"))?;
    Ok(())
}

/// `os.path.normpath(os.path.join(show, dirpath, n))` for the walk's relative dirpath ("." or "./a/b").
fn where_(show: &str, dirpath: &str, n: &str) -> String {
    let rel = dirpath.strip_prefix('.').unwrap_or(dirpath);
    let rel = rel.trim_start_matches('/');
    if rel.is_empty() {
        format!("{show}/{n}")
    } else {
        format!("{show}/{rel}/{n}")
    }
}

/// `mmdelete.clear_entry_at(top, name, want, top_ident, forbidden_parts, refuse, max_entries)`: remove the entry
/// `name` of the folder `top` (a real path) through descriptors only. Ok((freed bytes, problem)): problem None when
/// the entry is gone; else (reason, detail) with reason "changed" (an identity differs), "gone", "link",
/// "protected" or "partial" (an entry could not be read or removed, or the limit was met). The bytes of whatever
/// was removed are counted in every case. Err: an OSError the Python lets go up (the caller ends the item as KEEP
/// error).
#[allow(clippy::too_many_arguments)]
pub fn clear_entry_at(
    top: &str,
    name: &str,
    want: Option<Id>,
    top_ident: Option<Id>,
    forbidden_parts: &[String],
    refuse: Option<Refuse<'_>>,
    max_entries: Option<u64>,
    after_entry: Option<AfterEntry<'_>>,
) -> Result<(u64, Option<Problem>), JobError> {
    let show = format!("{}/{name}", top.trim_end_matches('/'));
    let tfd = match rustix::fs::open(top, dir_flags(), Mode::empty()) {
        Ok(fd) => fd,
        Err(e) if e == Errno::NOENT => {
            return Ok((
                0,
                problem("gone", format!("the cache folder {top} is gone")),
            ));
        }
        Err(e) if e == Errno::LOOP || e == Errno::NOTDIR => {
            return Ok((
                0,
                problem(
                    "changed",
                    format!("the cache folder {top} is no longer a folder (a link?)"),
                ),
            ));
        }
        Err(e) => {
            return Ok((
                0,
                problem("partial", format!("cannot open {top} ({})", class(e))),
            ));
        }
    };
    if let Some(ti) = top_ident {
        let st = rustix::fs::fstat(&tfd).map_err(|e| raise(e, top))?;
        if id_of(&st) != ti {
            return Ok((
                0,
                problem(
                    "changed",
                    format!("the cache folder {top} changed since the scan"),
                ),
            ));
        }
    }
    let st = match rustix::fs::statat(&tfd, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st) => st,
        Err(e) if e == Errno::NOENT => return Ok((0, problem("gone", "gone since the scan"))),
        Err(e) => return Err(raise(e, name)),
    };
    if kind(&st) == FileType::Symlink {
        return Ok((0, problem("link", format!("a link: {show}"))));
    }
    if want != Some(id_of(&st)) {
        return Ok((0, problem("changed", "identity changed since the scan")));
    }
    if kind(&st) != FileType::Directory {
        rustix::fs::unlinkat(&tfd, name, AtFlags::empty()).map_err(|e| raise(e, name))?;
        return Ok((blocks(&st)?, None));
    }
    let cfd = match rustix::fs::openat(&tfd, name, dir_flags(), Mode::empty()) {
        Ok(fd) => fd,
        Err(e) if e == Errno::LOOP || e == Errno::NOTDIR => {
            return Ok((
                0,
                problem(
                    "link",
                    format!("a link: {show} (swapped in after the checks)"),
                ),
            ));
        }
        Err(e) => return Err(raise(e, name)),
    };
    let cst = rustix::fs::fstat(&cfd).map_err(|e| raise(e, name))?;
    if Some(id_of(&cst)) != want {
        return Ok((0, problem("changed", "identity changed since the scan")));
    }
    let walk = Walk {
        show: &show,
        forbidden_parts,
        refuse,
        max_entries,
        after_entry,
    };
    let (freed, got) = walk.clear(cfd)?;
    if got.is_some() {
        return Ok((freed, got));
    }
    let st2 = match rustix::fs::statat(&tfd, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st) => st,
        Err(e) if e == Errno::NOENT => {
            return Ok((freed, problem("gone", "gone during the delete")));
        }
        Err(e) => return Err(raise(e, name)),
    };
    if kind(&st2) != FileType::Directory || id_of(&st2) != id_of(&cst) {
        return Ok((
            freed,
            problem("changed", "identity changed during the delete"),
        ));
    }
    if let Err(e) = rustix::fs::unlinkat(&tfd, name, AtFlags::REMOVEDIR) {
        return Ok((
            freed,
            problem("partial", format!("{show} not removed ({})", class(e))),
        ));
    }
    let mut total = freed;
    add(&mut total, blocks(&st2)?)?;
    Ok((total, None))
}

/// The first detail per reason (Python `first.setdefault(reason, detail)`).
#[derive(Default)]
struct Notes(Vec<(String, String)>);

impl Notes {
    fn note(&mut self, reason: &str, detail: String) {
        if !self.0.iter().any(|(r, _)| r == reason) {
            self.0.push((reason.to_string(), detail));
        }
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The reason that wins: link, then protected, then partial.
    fn first(&self) -> Option<Problem> {
        ["link", "protected", "partial"].iter().find_map(|r| {
            self.0
                .iter()
                .find(|(x, _)| x == r)
                .map(|(x, d)| (x.clone(), d.clone()))
        })
    }
}

/// One step of the way from the entry down to a folder of the walk: the folder `name` at the descriptor `parent`,
/// opened with the identity `id` (H2R2-1).
struct Hop {
    parent: Rc<OwnedFd>,
    name: String,
    dirpath: String,
    id: Id,
}

/// One folder of the walk as Python's fwalk yields it: its relative path ("." for the top), its sub-folders
/// (`entry.is_dir()`, links to folders included), its other names, its descriptor, and the way down to it from the
/// entry (empty for the entry itself).
struct Listed {
    dirpath: String,
    dirs: Vec<String>,
    nondirs: Vec<String>,
    fd: Rc<OwnedFd>,
    depth: usize,
    chain: Vec<Rc<Hop>>,
}

/// A folder still to walk: (parent descriptor, name, relative path, depth, the way down to the parent), or a listed
/// folder itself.
enum Step {
    Walk {
        parent: Rc<OwnedFd>,
        name: String,
        dirpath: String,
        depth: usize,
        chain: Vec<Rc<Hop>>,
    },
    Yield(Listed),
}

struct Walk<'a> {
    show: &'a str,
    forbidden_parts: &'a [String],
    refuse: Option<Refuse<'a>>,
    max_entries: Option<u64>,
    after_entry: Option<AfterEntry<'a>>,
}

impl Walk<'_> {
    fn full(&self, dirpath: &str) -> String {
        let rel = dirpath.strip_prefix('.').unwrap_or(dirpath);
        format!("{}{rel}", self.show)
    }

    /// Open the folder `name` at `parent` as fwalk does with follow_symlinks=False: lstat, then open (here without
    /// following a link), then the fstat must equal the lstat; a folder that became a link or another object is
    /// passed over without a word (Python's samestat check). An lstat or open error goes to `errors` (onerror).
    fn open_sub(
        parent: &OwnedFd,
        name: &str,
        errors: &mut Vec<&'static str>,
    ) -> Option<(OwnedFd, Id)> {
        let st = match rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => st,
            Err(e) => {
                errors.push(class(e));
                return None;
            }
        };
        if kind(&st) != FileType::Directory {
            return None;
        }
        let fd = match rustix::fs::openat(parent, name, dir_flags(), Mode::empty()) {
            Ok(fd) => fd,
            Err(e) if e == Errno::LOOP || e == Errno::NOTDIR => return None,
            Err(e) => {
                errors.push(class(e));
                return None;
            }
        };
        match rustix::fs::fstat(&fd) {
            Ok(f) if id_of(&f) == id_of(&st) => Some((fd, id_of(&f))),
            Ok(_) => None,
            Err(e) => {
                errors.push(class(e));
                None
            }
        }
    }

    /// The names of an open folder, split as fwalk splits them. A name that is not UTF-8 is left out and noted
    /// (`partial`: it stays, PORT.md exception 10).
    fn list(
        &self,
        fd: &OwnedFd,
        dirpath: &str,
        notes: &mut Notes,
    ) -> io::Result<(Vec<String>, Vec<String>)> {
        let (mut dirs, mut nondirs) = (Vec::new(), Vec::new());
        for e in rustix::fs::Dir::read_from(fd.as_fd()).map_err(io_err)? {
            let e = e.map_err(io_err)?;
            let raw = e.file_name().to_bytes();
            if raw == b"." || raw == b".." {
                continue;
            }
            let Ok(n) = std::str::from_utf8(raw) else {
                notes.note(
                    "partial",
                    format!(
                        "{} has a name that is not UTF-8 (not removed)",
                        self.full(dirpath)
                    ),
                );
                continue;
            };
            match rustix::fs::statat(fd, n, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(st) if kind(&st) == FileType::Directory => dirs.push(n.to_string()),
                // H2R2-8 (N-1): a link is never followed, not even by a stat to sort it; it goes with the other
                // names, and the consumer keeps it (KEEP link) whichever list holds it
                Ok(st) if kind(&st) == FileType::Symlink => nondirs.push(n.to_string()),
                Ok(_) => nondirs.push(n.to_string()),
                Err(_) => {} // gone since the listing
            }
        }
        Ok((dirs, nondirs))
    }

    /// One fwalk step: open (unless it is the top), list. None: passed over (or an error noted in `errors`).
    #[allow(clippy::too_many_arguments)]
    fn visit(
        &self,
        step_parent: &Rc<OwnedFd>,
        name: &str,
        dirpath: String,
        depth: usize,
        mut chain: Vec<Rc<Hop>>,
        errors: &mut Vec<&'static str>,
        notes: &mut Notes,
    ) -> Option<Listed> {
        let (fd, id) = Self::open_sub(step_parent, name, errors)?;
        chain.push(Rc::new(Hop {
            parent: Rc::clone(step_parent),
            name: name.to_string(),
            dirpath: dirpath.clone(),
            id,
        }));
        match self.list(&fd, &dirpath, notes) {
            Ok((dirs, nondirs)) => Some(Listed {
                dirpath,
                dirs,
                nondirs,
                fd: Rc::new(fd),
                depth,
                chain,
            }),
            Err(e) => {
                errors.push(os_class(&e));
                None
            }
        }
    }

    /// fwalk's root (the entry itself, opened again at its descriptor): an error there goes up (Python raises).
    fn top(&self, cfd: &OwnedFd, notes: &mut Notes) -> Result<Listed, JobError> {
        let fd = rustix::fs::openat(cfd, ".", dir_flags(), Mode::empty())
            .map_err(|e| raise(e, self.show))?;
        let (dirs, nondirs) = self
            .list(&fd, ".", notes)
            .map_err(|e| JobError::os(&e, Some(self.show)))?;
        Ok(Listed {
            dirpath: ".".into(),
            dirs,
            nondirs,
            fd: Rc::new(fd),
            depth: 0,
            chain: Vec::new(),
        })
    }

    /// H2R2-1: every folder of the way from the entry down to `l` is still where the walk opened it (fstatat at the
    /// parent's descriptor, no link followed: a folder with the identity the walk opened). Else Some((reason,
    /// detail)): "link" when a link stands in the place of one, "partial" when one was moved, removed or replaced.
    /// Nothing in `l` may be acted on then: its descriptor may point outside the cache.
    fn moved(l: &Listed, show: &str) -> Option<(&'static str, String)> {
        for hop in &l.chain {
            let p = where_(show, &hop.dirpath, "");
            let p = p.trim_end_matches('/');
            match rustix::fs::statat(&*hop.parent, hop.name.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
                Ok(st) if kind(&st) == FileType::Symlink => {
                    return Some((
                        "link",
                        format!(
                            "holds a link: {p} (swapped in during the delete; not followed, not removed)"
                        ),
                    ));
                }
                Ok(st) if kind(&st) == FileType::Directory && id_of(&st) == hop.id => {}
                Ok(_) => {
                    return Some((
                        "partial",
                        format!("{p} was replaced during the delete (not entered)"),
                    ));
                }
                Err(e) => {
                    return Some((
                        "partial",
                        format!(
                            "{p} was moved or removed during the delete ({}; not entered)",
                            class(e)
                        ),
                    ));
                }
            }
        }
        None
    }

    fn seam(&self, l: &Listed) {
        if let Some(f) = self.after_entry {
            f(Path::new(&self.full(&l.dirpath)), l.depth);
        }
    }

    /// `mmdelete._clear_fd`: the contents of the open folder cfd: (freed bytes, problem or None). Pass 1 (top down)
    /// removes the files and prunes links and protected names; pass 2 (bottom up, only when pass 1 met nothing to
    /// keep) removes the emptied folders.
    fn clear(&self, cfd: OwnedFd) -> Result<(u64, Option<Problem>), JobError> {
        let mut freed = 0u64;
        let mut notes = Notes::default();
        let mut errors: Vec<&'static str> = Vec::new();
        let mut seen = 0u64;
        // ---- pass 1: top down
        let mut stack: Vec<Step> = vec![Step::Yield(self.top(&cfd, &mut notes)?)];
        'walk: while let Some(step) = stack.pop() {
            let mut l = match step {
                Step::Yield(l) => l,
                Step::Walk {
                    parent,
                    name,
                    dirpath,
                    depth,
                    chain,
                } => match self.visit(
                    &parent,
                    &name,
                    dirpath,
                    depth,
                    chain,
                    &mut errors,
                    &mut notes,
                ) {
                    Some(l) => l,
                    None => continue,
                },
            };
            self.seam(&l);
            if let Some((reason, detail)) = Self::moved(&l, self.show) {
                notes.note(reason, detail);
                continue;
            }
            let mut keep_dirs: Vec<String> = Vec::new();
            let names: Vec<String> = l.dirs.iter().chain(l.nondirs.iter()).cloned().collect();
            for n in names {
                seen = seen.saturating_add(1);
                if let Some(m) = self.max_entries
                    && seen > m
                {
                    notes.note("partial", format!("over {m} entries: stopped"));
                    break 'walk;
                }
                let p = where_(self.show, &l.dirpath, &n);
                let st = match rustix::fs::statat(&*l.fd, n.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
                    Ok(st) => st,
                    Err(e) if e == Errno::NOENT => continue,
                    Err(e) => return Err(raise(e, &p)),
                };
                if kind(&st) == FileType::Symlink {
                    notes.note(
                        "link",
                        format!("holds a link: {p} (not followed, not removed)"),
                    );
                    continue;
                }
                if self.forbidden_parts.contains(&n) {
                    notes.note(
                        "protected",
                        format!("holds a {n} entry (deletes.forbidden_parts): {p}"),
                    );
                    continue;
                }
                if let Some(why) = self.refuse.and_then(|f| f(&p)) {
                    notes.note("protected", why);
                    continue;
                }
                if kind(&st) == FileType::Directory {
                    keep_dirs.push(n);
                    continue;
                }
                match rustix::fs::unlinkat(&*l.fd, n.as_str(), AtFlags::empty()) {
                    Ok(()) => add(&mut freed, blocks(&st)?)?,
                    Err(e) if e == Errno::NOENT => {}
                    Err(e) => notes.note("partial", format!("{p} not removed ({})", class(e))),
                }
            }
            l.dirs.retain(|d| keep_dirs.contains(d));
            let parent = Rc::clone(&l.fd);
            for d in l.dirs.iter().rev() {
                stack.push(Step::Walk {
                    parent: Rc::clone(&parent),
                    name: d.clone(),
                    dirpath: format!("{}/{d}", l.dirpath),
                    depth: l.depth.saturating_add(1),
                    chain: l.chain.clone(),
                });
            }
        }
        drop(stack);
        if let Some(e) = errors.first() {
            notes.note("partial", format!("an entry could not be read ({e})"));
        }
        if !notes.is_empty() {
            return Ok((freed, notes.first()));
        }
        // ---- pass 2: bottom up (children before their folder)
        let mut stack: Vec<Step> = Vec::new();
        Self::expand(&mut stack, self.top(&cfd, &mut notes)?);
        while let Some(step) = stack.pop() {
            match step {
                Step::Walk {
                    parent,
                    name,
                    dirpath,
                    depth,
                    chain,
                } => {
                    if let Some(l) = self.visit(
                        &parent,
                        &name,
                        dirpath,
                        depth,
                        chain,
                        &mut errors,
                        &mut notes,
                    ) {
                        Self::expand(&mut stack, l);
                    }
                }
                Step::Yield(l) => self.sweep(&l, &mut freed, &mut notes)?,
            }
        }
        if let Some(e) = errors.first() {
            notes.note("partial", format!("an entry could not be read ({e})"));
        }
        Ok((freed, notes.first()))
    }

    /// Bottom up: the folder's own yield goes under its sub-folders' walks.
    fn expand(stack: &mut Vec<Step>, l: Listed) {
        let parent = Rc::clone(&l.fd);
        let chain = l.chain.clone();
        let subs: Vec<(String, String, usize)> = l
            .dirs
            .iter()
            .map(|d| {
                (
                    d.clone(),
                    format!("{}/{d}", l.dirpath),
                    l.depth.saturating_add(1),
                )
            })
            .collect();
        stack.push(Step::Yield(l));
        for (name, dirpath, depth) in subs.into_iter().rev() {
            stack.push(Step::Walk {
                parent: Rc::clone(&parent),
                name,
                dirpath,
                depth,
                chain: chain.clone(),
            });
        }
    }

    /// Pass 2 for one folder: a file here came during the delete (pass 1 removed every file it met); each emptied
    /// sub-folder goes by rmdir at this folder's descriptor.
    fn sweep(&self, l: &Listed, freed: &mut u64, notes: &mut Notes) -> Result<(), JobError> {
        if let Some((reason, detail)) = Self::moved(l, self.show) {
            notes.note(reason, detail);
            return Ok(());
        }
        for n in &l.nondirs {
            let p = where_(self.show, &l.dirpath, n);
            match rustix::fs::statat(&*l.fd, n.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
                Err(e) if e == Errno::NOENT => {}
                Err(e) => notes.note("partial", format!("{p} unreadable ({})", class(e))),
                Ok(st) if kind(&st) == FileType::Symlink => notes.note(
                    "link",
                    format!(
                        "holds a link: {p} (appeared during the delete; not followed, not removed)"
                    ),
                ),
                Ok(_) => notes.note("partial", format!("{p} appeared during the delete")),
            }
        }
        for n in &l.dirs {
            let p = where_(self.show, &l.dirpath, n);
            let st = match rustix::fs::statat(&*l.fd, n.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
                Ok(st) => st,
                Err(e) if e == Errno::NOENT => continue,
                Err(e) => {
                    notes.note("partial", format!("{p} not removed ({})", class(e)));
                    continue;
                }
            };
            if kind(&st) == FileType::Symlink {
                notes.note(
                    "link",
                    format!(
                        "holds a link: {p} (swapped in during the delete; not followed, not removed)"
                    ),
                );
                continue;
            }
            if kind(&st) != FileType::Directory {
                notes.note("partial", format!("{p} changed during the delete"));
                continue;
            }
            match rustix::fs::unlinkat(&*l.fd, n.as_str(), AtFlags::REMOVEDIR) {
                Ok(()) => add(freed, blocks(&st)?)?,
                Err(e) if e == Errno::NOENT => {}
                Err(e) => notes.note("partial", format!("{p} not removed ({})", class(e))),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    fn ident(p: &Path) -> Option<Id> {
        let m = std::fs::symlink_metadata(p).ok()?;
        Some(crate::held::key(m.dev(), m.ino()))
    }

    fn tmp(name: &str) -> std::path::PathBuf {
        let base = std::env::var("MM_TEST_TMP")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        let d = base.join(format!("mm-clear-at-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::canonicalize(&d).unwrap()
    }

    #[test]
    fn clears_a_tree_and_keeps_links_and_their_targets() {
        let t = tmp("links");
        let cache = t.join("cache");
        let outside = t.join("outside");
        std::fs::create_dir_all(cache.join("e/a/b")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("victim"), "v").unwrap();
        std::fs::write(cache.join("e/a/b/f"), "x").unwrap();
        std::fs::write(cache.join("e/top"), "x").unwrap();
        let (_, got) = clear_entry_at(
            cache.to_str().unwrap(),
            "e",
            ident(&cache.join("e")),
            ident(&cache),
            &[],
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(got, None);
        assert!(!cache.join("e").exists());
        assert!(cache.exists());

        std::fs::create_dir_all(cache.join("g/a")).unwrap();
        std::fs::write(cache.join("g/a/f"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, cache.join("g/a/l")).unwrap();
        let (_, got) = clear_entry_at(
            cache.to_str().unwrap(),
            "g",
            ident(&cache.join("g")),
            None,
            &[],
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(got.unwrap().0, "link");
        assert!(outside.join("victim").exists());
        assert!(cache.join("g/a/l").symlink_metadata().is_ok());
        assert!(!cache.join("g/a/f").exists());

        // a folder swapped for a link right after its parent is listed: never followed
        std::fs::create_dir_all(cache.join("h/a/b/c")).unwrap();
        std::fs::write(cache.join("h/a/b/c/f"), "x").unwrap();
        let moved = t.join("moved");
        let swap = |p: &Path, depth: usize| {
            if depth == 2 && p.ends_with("h/a/b") && !moved.exists() {
                std::fs::rename(p.join("c"), &moved).unwrap();
                std::os::unix::fs::symlink(&outside, p.join("c")).unwrap();
            }
        };
        let (_, got) = clear_entry_at(
            cache.to_str().unwrap(),
            "h",
            ident(&cache.join("h")),
            None,
            &[],
            None,
            None,
            Some(&swap),
        )
        .unwrap();
        assert_eq!(got.unwrap().0, "link");
        assert!(outside.join("victim").exists());
        assert!(moved.join("f").exists());

        // identities
        let (n, got) = clear_entry_at(
            cache.to_str().unwrap(),
            "h",
            Some((0, 0)),
            None,
            &[],
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!((n, got.unwrap().0.as_str()), (0, "changed"));
        let (_, got) = clear_entry_at(
            cache.to_str().unwrap(),
            "h",
            ident(&cache.join("h")),
            Some((0, 0)),
            &[],
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(got.unwrap().0, "changed");
        let (_, got) = clear_entry_at(
            cache.to_str().unwrap(),
            "nope",
            None,
            None,
            &[],
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(got.unwrap().0, "gone");

        // a forbidden name and a refused path stay
        std::fs::create_dir_all(cache.join("k/.ssh")).unwrap();
        std::fs::create_dir_all(cache.join("k/keepme")).unwrap();
        let refuse = |p: &str| p.ends_with("keepme").then(|| format!("holds {p}"));
        let (_, got) = clear_entry_at(
            cache.to_str().unwrap(),
            "k",
            ident(&cache.join("k")),
            None,
            &[".ssh".to_string()],
            Some(&refuse),
            None,
            None,
        )
        .unwrap();
        assert_eq!(got.unwrap().0, "protected");
        assert!(cache.join("k/.ssh").exists() && cache.join("k/keepme").exists());
    }

    fn files_under(p: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![p.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap() {
                let e = e.unwrap();
                let t = e.file_type().unwrap();
                if t.is_dir() {
                    stack.push(e.path());
                }
                out.push(e.path().strip_prefix(p).unwrap().display().to_string());
            }
        }
        out.sort();
        out
    }

    /// H2R2-1: the folder handed to the seam (already opened and listed) is moved out and a link left in its
    /// place, or one of its ancestors is: nothing in the moved folder is removed, the link stays, KEEP link.
    #[test]
    fn late_swap_of_an_opened_folder_or_its_ancestor_removes_nothing_outside() {
        for (case, seam_rel, swap_rel) in
            [("self", "e/a/b", "e/a/b"), ("ancestor", "e/a/b/c", "e/a")]
        {
            let t = tmp(&format!("late-{case}"));
            let cache = t.join("cache");
            let outside = t.join("outside");
            std::fs::create_dir_all(cache.join("e/a/b/c")).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            for d in ["e", "e/a", "e/a/b", "e/a/b/c"] {
                std::fs::write(cache.join(d).join("f.o"), "x").unwrap();
            }
            let target = cache.join(swap_rel);
            let seam_at = cache.join(seam_rel);
            let moved = t.join("moved");
            // the folder handed to the seam, seen in its new place (its ancestors' own files went before the swap,
            // inside the cache)
            let below = seam_at.strip_prefix(&target).unwrap().to_path_buf();
            let moved_seam = moved.join(&below);
            let before = files_under(&seam_at);
            let swap = |p: &Path, _depth: usize| {
                if p == seam_at && !moved.exists() {
                    std::fs::rename(&target, &moved).unwrap();
                    std::os::unix::fs::symlink(&outside, &target).unwrap();
                }
            };
            let (_, got) = clear_entry_at(
                cache.to_str().unwrap(),
                "e",
                ident(&cache.join("e")),
                ident(&cache),
                &[],
                None,
                None,
                Some(&swap),
            )
            .unwrap();
            assert!(moved.exists(), "{case}: the swap happened");
            assert_eq!(got.unwrap().0, "link", "{case}");
            assert_eq!(
                files_under(&moved_seam),
                before,
                "{case}: the moved folder is untouched"
            );
            assert!(target.symlink_metadata().unwrap().is_symlink(), "{case}");
            assert!(files_under(&outside).is_empty(), "{case}");
            assert!(cache.is_dir(), "{case}");
        }
    }

    /// H2R2-1: a folder replaced by another folder (not a link) after it was opened is not entered: partial.
    #[test]
    fn late_replace_of_an_opened_folder_is_partial() {
        let t = tmp("late-replace");
        let cache = t.join("cache");
        std::fs::create_dir_all(cache.join("e/a/b")).unwrap();
        std::fs::write(cache.join("e/a/b/f.o"), "x").unwrap();
        let target = cache.join("e/a");
        let moved = t.join("moved");
        let swap = |p: &Path, _depth: usize| {
            if p == target && !moved.exists() {
                std::fs::rename(&target, &moved).unwrap();
                std::fs::create_dir(&target).unwrap();
            }
        };
        let (_, got) = clear_entry_at(
            cache.to_str().unwrap(),
            "e",
            ident(&cache.join("e")),
            None,
            &[],
            None,
            None,
            Some(&swap),
        )
        .unwrap();
        assert_eq!(got.unwrap().0, "partial");
        assert!(moved.join("b/f.o").exists());
    }
}
