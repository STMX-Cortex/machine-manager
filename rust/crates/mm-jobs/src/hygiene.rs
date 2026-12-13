// SPDX-License-Identifier: Apache-2.0
//! `core/mmhygiene.py`: worktree and cache hygiene (README.md, "Worktree and cache hygiene").
//!
//! Detection ([`survey`], [`scan`]) only reads. It runs inside the cleanup-list pass, never on the tick: for each
//! worktree that the cleanup list already accepts from a git_worktrees rule with `stale_hours` (listed by git, its
//! `.git` file checked, not kept by `keep`) it gathers clean, merged, locked, pinned, superseded, the newest change
//! time (max of mtime and ctime of every entry) and the size (one bounded walk, no link followed, no forbidden part
//! entered), and `mm_decide::worktree_stale` decides; for each path of a `caches` rule it measures the size the same
//! way, and `mm_decide::cache_bloat` decides. The result part (`hygiene` in deletes-last.json) feeds the
//! STALE_WORKTREES and CACHE_BLOAT alerts and the `mm status` hygiene line.
//!
//! [`run`] is `mm reclaim`. A fresh scan, then every refusal for each item (`mm_decide::reclaim_refusal` names the
//! first, in `mm_decide::REFUSAL_ORDER`). Without apply it deletes nothing. With apply, right before each action every
//! refusal is checked again from a new scan of that item, and the cheap checks (identity, existence, queue,
//! .gate.lock) once more right before the action itself; then a worktree goes only by `git -C <repo> worktree remove
//! <path>` (`delete::git`, with its GIT_GUARDS; never --force, no shell), and a cache entry only through
//! `delete::clear_entry_at` (descriptors from the cache folder down, no link followed, nothing below the cache folder
//! by an absolute path; the cache folder stays). Anything that cannot be read (a holds file, a pin set, the queue,
//! lsof or /proc) refuses; it never passes; an item whose bounded walk did not finish is KEEP walk_unknown, whatever
//! its stale state. One run at a time: an exclusive flock on state/reclaim.lock (held: exit 4, reclaim_running, the
//! old receipt kept). An error while an item is handled ends that item as KEEP error and stops the run (exit 3); the
//! receipt is always written. Each item gives one deletes.log line (RECLAIMED, WOULD-RECLAIM or KEEP) and one
//! receipt item (state/reclaim-last.json, mm.reclaim-receipt.v1).
//!
//! Every external process (git, hold_command, lsof) goes through [`Outside`]; the Linux /proc scan reads files.
//! The queue read (R1) is the fifo-gates adapter's read of mm-adapters (`queue_fifo::read_queue`), ported here in
//! the part R1 needs (the busy slots, the files that cannot be read), because mm-jobs does not depend on
//! mm-adapters.

use std::collections::{BTreeSet, HashMap};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mm_base::hygiene::{cleanup_rules, has_placeholder, hygiene_problems};
use mm_base::{MmError, Settings, paths, py, pyjson};
use mm_decide::{PyNum, reclaim_refusal, worktree_stale};
use rustix::fd::OwnedFd;
use rustix::fs::{FileType, FlockOperation, Mode, OFlags};
use serde_json::{Map, Value};

use crate::clear_at::{Problem, clear_entry_at};
use crate::delete::{
    self, Ctx, Listed, children, forbidden, git, gitfile_check, link_refusal, listed_worktrees,
};
use crate::error::{JobError, error_text};
use crate::fnmatch::fnmatchcase;
use crate::held::{Id, key};
use crate::outside::{Outside, Ran};
use crate::pathx::{basename, dirname, isdir, islink, join, lexists, realpath, splitlines};

/// A JSON object.
pub type Obj = Map<String, Value>;

/// `mmhygiene.RECEIPT_SCHEMA`.
pub const RECEIPT_SCHEMA: &str = "mm.reclaim-receipt.v1";
/// Bytes read from a holds or pins file; a longer file is unreadable (fail closed).
pub const LIST_FILE_MAX: usize = 1 << 20;
/// One `git worktree remove` (s).
pub const GIT_REMOVE_TIMEOUT_S: f64 = 1800.0;
/// Exit codes of `mm reclaim`.
pub const OK: i64 = 0;
pub const REFUSED: i64 = 3;
pub const QUEUE_BUSY: i64 = 4;
/// Outcomes of a cache entry's delete kept as their own reason; any other is "partial".
pub const CLEAR_REASONS: [&str; 4] = ["gone", "changed", "link", "protected"];
/// The detail of KEEP walk_unknown: an item whose bounded walk did not finish (limit, time or an unreadable entry).
pub const WALK_UNKNOWN: &str = "protect globs and forbidden_parts not checked";
/// The queue adapters the profile may name (mm-adapters' registry QUEUE).
const QUEUE_ADAPTERS: [&str; 1] = ["fifo-gates"];

// ------------------------------------------------------------------------------------------------ the interface

/// Which queue read a [`Seams::queue_read`] call announces: the scan's (once per run, with an empty path), an
/// item's re-check, or the item's last check right before its action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueCall {
    Scan,
    Recheck,
    LastCheck,
}

/// The type of [`Seams::before_action`].
pub type BeforeAction<'a> = &'a (dyn Fn(&Map<String, Value>) + Sync);
/// The type of [`Seams::queue_read`].
pub type QueueRead<'a> = &'a (dyn Fn(QueueCall, &str) + Sync);
pub use crate::clear_at::AfterEntry;
/// A borrowed walk guard ([`Guard`]).
pub type GuardRef<'a> = &'a (dyn Fn(&str) -> Option<String> + Send + Sync);

/// The test seams of [`run`] (all None in the product).
#[derive(Default)]
pub struct Seams<'a> {
    /// Python's `before_action(item)`: called once per eligible item after the scan and before its re-check, with
    /// {"kind", "rule", "path", "bytes"}.
    pub before_action: Option<BeforeAction<'a>>,
    /// Called right before each queue read, with the item's path ("" for the scan's read).
    pub queue_read: Option<QueueRead<'a>>,
    /// Called in the cache delete walk after the walk hands a folder to its consumer and before the consumer acts on
    /// it: the folder's full path and its depth (the cache entry itself is 0, a folder directly in it 1, ...).
    pub after_entry: Option<AfterEntry<'a>>,
}

impl std::fmt::Debug for Seams<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Seams")
            .field("before_action", &self.before_action.is_some())
            .field("queue_read", &self.queue_read.is_some())
            .field("after_entry", &self.after_entry.is_some())
            .finish()
    }
}

/// The options of [`run`] (Python's keyword arguments). `allow_dirty` stays in the interface only: Version 2
/// removed the option (a dirty tree is always KEEP dirty).
#[derive(Default)]
pub struct RunOpts<'a> {
    pub apply: bool,
    pub paths: Vec<String>,
    pub allow_dirty: bool,
    /// None: now.
    pub now: Option<f64>,
    /// None: deletes.log in the data folder.
    pub log_file: Option<PathBuf>,
    /// None: state/reclaim-last.json in the data folder.
    pub receipt_file: Option<PathBuf>,
    pub seams: Seams<'a>,
}

impl std::fmt::Debug for RunOpts<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunOpts")
            .field("apply", &self.apply)
            .field("paths", &self.paths)
            .field("now", &self.now)
            .field("log_file", &self.log_file)
            .field("receipt_file", &self.receipt_file)
            .field("seams", &self.seams)
            .finish_non_exhaustive()
    }
}

// ------------------------------------------------------------------------------------------------ small facts

fn obj(v: Option<&Value>) -> Obj {
    v.and_then(Value::as_object).cloned().unwrap_or_default()
}

fn need<'a>(r: &'a Obj, k: &str) -> Result<&'a Value, JobError> {
    r.get(k).ok_or_else(|| JobError::key(k))
}

/// `s[key]` as a number (a bool counts as 0 or 1, as Python's arithmetic does).
fn snum(s: &Settings, k: &str) -> Result<f64, JobError> {
    match s.get(k) {
        Some(Value::Number(n)) => Ok(pyjson::number_to_f64(n)?),
        Some(Value::Bool(b)) => Ok(f64::from(u8::from(*b))),
        Some(_) => Err(JobError::type_error(format!("{k} is not a number"))),
        None => Err(JobError::key(k)),
    }
}

/// A number of the profile as f64 (a bool counts as 0 or 1); TypeError otherwise.
pub(crate) fn num(v: &Value, what: &str) -> Result<f64, JobError> {
    match v {
        Value::Number(n) => Ok(pyjson::number_to_f64(n)?),
        Value::Bool(b) => Ok(f64::from(u8::from(*b))),
        _ => Err(JobError::type_error(format!("{what} is not a number"))),
    }
}

/// The value of a list as Python iterates it for these keys (`x or []`): a list's items; nothing for a false value.
fn items_of(v: Option<&Value>) -> Vec<Value> {
    match v {
        Some(Value::Array(a)) => a.clone(),
        Some(v) if py::truthy(v) => vec![v.clone()],
        _ => Vec::new(),
    }
}

fn texts(v: Option<&Value>) -> Result<Vec<String>, JobError> {
    match v {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| {
                x.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| JobError::type_error("expected str"))
            })
            .collect(),
        Some(_) => Err(JobError::type_error("expected a list of str")),
    }
}

/// `under(a, b)`: the path a is b or inside b (a text compare, case-sensitive).
pub fn under(a: &str, b: &str) -> bool {
    a == b || a.starts_with(&format!("{}/", b.trim_end_matches('/')))
}

/// `related(a, b)`: a is b, inside b, or above b.
pub fn related(a: &str, b: &str) -> bool {
    under(a, b) || under(b, a)
}

fn rule_type(r: &Obj) -> Option<&str> {
    r.get("type").and_then(Value::as_str)
}

/// The git_worktrees rules with stale_hours (only they find stale trees).
pub fn worktree_rules(profile: &Obj) -> Vec<Obj> {
    cleanup_rules(profile)
        .into_iter()
        .filter(|r| rule_type(r) == Some("git_worktrees") && r.contains_key("stale_hours"))
        .cloned()
        .collect()
}

/// The caches rules.
pub fn cache_rules(profile: &Obj) -> Vec<Obj> {
    cleanup_rules(profile)
        .into_iter()
        .filter(|r| rule_type(r) == Some("caches"))
        .cloned()
        .collect()
}

/// `ident(p)`: (st_dev, st_ino) of p itself (lstat), or None when it cannot be read.
pub fn ident(p: &str) -> Option<Id> {
    std::fs::symlink_metadata(p)
        .ok()
        .map(|m| key(m.dev(), m.ino()))
}

/// The entry's newest change time: max(st_mtime, st_ctime) (a copy that keeps old mtimes still has a new ctime).
fn changed_at(m: &std::fs::Metadata) -> f64 {
    let mt = m.mtime() as f64 + m.mtime_nsec() as f64 * 1e-9;
    let ct = m.ctime() as f64 + m.ctime_nsec() as f64 * 1e-9;
    mt.max(ct)
}

fn blocks(m: &std::fs::Metadata) -> Option<u64> {
    m.blocks().checked_mul(512)
}

/// The result of one bounded walk ([`walk`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WalkOut {
    /// Allocated bytes (as du).
    pub bytes: u64,
    /// The newest max(mtime, ctime) of the path and every entry below it.
    pub newest: f64,
    /// Regular files.
    pub files: u64,
    pub links: u64,
    /// The first link's path.
    pub link: Option<String>,
    /// The first entry met that protects the path (a name in forbidden_parts, or one that the guard names).
    pub refused: Option<String>,
}

/// The walk's guard: why an entry protects the walked path (a protect glob it matches), or None.
pub type Guard = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// `mmhygiene.walk(p, limit_s, max_files, forbidden_parts, guard)`: one bounded walk of p, never following a link
/// and never entering an entry whose name is in forbidden_parts. None (UNKNOWN) when p cannot be read, an entry
/// cannot be read, the walk takes longer than limit_s or meets more than max_files entries.
pub fn walk(
    p: &str,
    limit_s: f64,
    max_files: f64,
    forbidden_parts: &[String],
    guard: Option<GuardRef<'_>>,
) -> Option<WalkOut> {
    // H2R2-8 (S-2): a limit that is not a finite number never disables the deadline or the count: UNKNOWN
    if !limit_s.is_finite() || !max_files.is_finite() {
        return None;
    }
    let deadline =
        Some(Instant::now().checked_add(Duration::try_from_secs_f64(limit_s.max(0.0)).ok()?)?);
    let st = std::fs::symlink_metadata(p).ok()?;
    let mut out = WalkOut {
        bytes: blocks(&st)?,
        newest: changed_at(&st),
        ..WalkOut::default()
    };
    let ft = st.file_type();
    if ft.is_symlink() {
        out.links = 1;
        out.link = Some(p.to_string());
        return Some(out);
    }
    if !ft.is_dir() {
        out.files = u64::from(ft.is_file());
        return Some(out);
    }
    let mut stack = vec![PathBuf::from(p)];
    let mut seen = 0u64;
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).ok()? {
            let e = e.ok()?;
            seen = seen.checked_add(1)?;
            if seen as f64 > max_files || deadline.is_some_and(|t| Instant::now() > t) {
                return None;
            }
            let path = e.path();
            let shown = path.to_string_lossy().into_owned();
            let est = std::fs::symlink_metadata(&path).ok()?;
            out.bytes = out.bytes.checked_add(blocks(&est)?)?;
            out.newest = out.newest.max(changed_at(&est));
            let name = e.file_name();
            if let Some(n) = name.to_str()
                && forbidden_parts.iter().any(|f| f == n)
            {
                if out.refused.is_none() {
                    out.refused = Some(format!(
                        "holds a {n} entry (deletes.forbidden_parts): {shown}"
                    ));
                }
                continue; // never entered
            }
            if let Some(why) = guard.and_then(|g| g(&shown))
                && out.refused.is_none()
            {
                out.refused = Some(why);
            }
            let et = est.file_type();
            if et.is_symlink() {
                out.links = out.links.checked_add(1)?;
                if out.link.is_none() {
                    out.link = Some(shown);
                }
            } else if et.is_dir() {
                stack.push(path);
            } else if et.is_file() {
                out.files = out.files.checked_add(1)?;
            }
        }
    }
    Some(out)
}

fn walk_of(
    s: &Settings,
    p: &str,
    ctx: Option<&Ctx>,
    guard: Option<GuardRef<'_>>,
) -> Result<Option<WalkOut>, JobError> {
    let parts: &[String] = ctx.map_or(&[], |c| c.forbidden_parts.as_slice());
    Ok(walk(
        p,
        snum(s, "hygiene.walk_limit_s")?,
        snum(s, "hygiene.walk_max_files")?,
        parts,
        guard,
    ))
}

/// `read_json_file(p)`: the JSON value of a small regular file (opened without following a link and without
/// waiting); Err(why) when it is missing, not a regular file, unreadable, over LIST_FILE_MAX bytes, not UTF-8 or not
/// JSON.
pub fn read_json_file(p: &str) -> Result<Value, String> {
    if p.contains('\0') {
        return Err("not a usable path".into());
    }
    let Some(data) = mm_read::read_regular(Path::new(p), LIST_FILE_MAX.saturating_add(1)) else {
        return Err("missing or unreadable".into());
    };
    if data.len() > LIST_FILE_MAX {
        return Err(format!("over {LIST_FILE_MAX} bytes"));
    }
    let Ok(text) = String::from_utf8(data) else {
        return Err("not JSON (UnicodeDecodeError)".into());
    };
    pyjson::loads(&text).map_err(|_| "not JSON (JSONDecodeError)".to_string())
}

/// `abs_paths(v, ctx)`: the real paths of a list of absolute path texts, or None when v is not such a list (a text
/// holding a NUL is not an absolute path).
pub fn abs_paths(v: Option<&Value>, ctx: &Ctx) -> Option<Vec<String>> {
    let Some(Value::Array(a)) = v else {
        return None;
    };
    let mut out = Vec::new();
    for x in a {
        let Value::String(t) = x else { return None };
        if t.is_empty() || t.contains('\0') {
            return None;
        }
        out.push(ctx.x(t));
    }
    if !out.iter().all(|x| x.starts_with('/') && !x.contains('\0')) {
        return None;
    }
    Some(out.iter().map(|x| realpath(x)).collect())
}

/// `profile_path(p, ctx)`: the expanded text of a path of the profile, or None when it does not expand to an
/// absolute path (not a text, a NUL, an unknown `{placeholder}` or `~user` left as written, `~` with a HOME that is
/// not absolute). A None path is never used relative to the current folder: the caller refuses.
pub fn profile_path(p: Option<&Value>, ctx: &Ctx) -> Option<String> {
    let Some(Value::String(t)) = p else {
        return None;
    };
    if t.is_empty() {
        return None;
    }
    let x = ctx.x(t);
    if x.is_empty() || x.contains('\0') || !x.starts_with('/') || has_placeholder(&x) {
        return None;
    }
    Some(x)
}

/// The detail of a path of the profile that does not expand to an absolute path.
pub fn unusable_text(what: &str, p: Option<&Value>) -> String {
    format!(
        "unusable {what} {} (it does not expand to an absolute path)",
        py::repr(p.unwrap_or(&Value::Null))
    )
}

/// `pin_set(r, ctx)`: the real paths of `pins` and of the readable `pins_file`; `why` = the reason the pin set
/// cannot be used (every tree of the rule counts as pinned), else None; `from_file` = a readable pins_file gave a pin
/// set (a tree not related to it is superseded).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pins {
    pub pins: Vec<String>,
    pub why: Option<String>,
    pub from_file: bool,
}

pub fn pin_set(r: &Obj, ctx: &Ctx) -> Pins {
    let raw = match r.get("pins") {
        None | Some(Value::Null) => Value::Array(Vec::new()),
        Some(v) => v.clone(),
    };
    let got: Vec<Option<String>> = match &raw {
        Value::Array(a) => a.iter().map(|x| profile_path(Some(x), ctx)).collect(),
        _ => vec![None],
    };
    if let Some(bad) = got.iter().position(Option::is_none) {
        let shown = match &raw {
            Value::Array(a) => a.get(bad).cloned().unwrap_or(Value::Null),
            v => v.clone(),
        };
        return Pins {
            pins: Vec::new(),
            why: Some(format!(
                "pin set unknown: pins entry {} does not expand to an absolute path",
                py::repr(&shown)
            )),
            from_file: false,
        };
    }
    let pins: Vec<String> = got.into_iter().flatten().map(|x| realpath(&x)).collect();
    if !r.contains_key("pins_file") {
        return Pins {
            pins,
            why: None,
            from_file: false,
        };
    }
    let Some(f) = profile_path(r.get("pins_file"), ctx) else {
        return Pins {
            pins,
            why: Some(format!(
                "pin set unknown: {}",
                unusable_text("pins_file", r.get("pins_file"))
            )),
            from_file: false,
        };
    };
    let doc = match read_json_file(&f) {
        Ok(d) => d,
        Err(e) => {
            return Pins {
                pins,
                why: Some(format!("pin set unknown: pins_file {f} {e}")),
                from_file: false,
            };
        }
    };
    let doc = match doc {
        Value::Object(m) => m.get("paths").cloned(),
        other => Some(other),
    };
    match abs_paths(doc.as_ref(), ctx) {
        None => Pins {
            pins,
            why: Some(format!(
                "pin set unknown: pins_file {f} is not a list of absolute paths"
            )),
            from_file: false,
        },
        Some(listed) => Pins {
            pins: pins.into_iter().chain(listed).collect(),
            why: None,
            from_file: true,
        },
    }
}

/// The pins that pin the tree real: a pin equal to, under or above it.
pub fn pinned_by<'a>(real: &str, pins: &'a [String]) -> Vec<&'a String> {
    pins.iter().filter(|x| related(real, x)).collect()
}

/// `hold_roots(cfg, ctx)`: Ok(the real paths held by the holds files: each list key of holds_keys, and the "paths"
/// of each key that starts with "added"); Err(why) when a holds file is missing, unreadable, not a JSON object, a
/// named key is not a list of absolute paths, or an "added" key's value is not an object with a list "paths" of
/// absolute paths (or a list of such objects) (holds_unreadable).
pub fn hold_roots(cfg: &Obj, ctx: &Ctx) -> Result<Vec<String>, String> {
    let mut roots = Vec::new();
    for raw in items_of(cfg.get("holds_files")) {
        let Some(f) = profile_path(Some(&raw), ctx) else {
            return Err(unusable_text("holds file", Some(&raw)));
        };
        let doc = read_json_file(&f).map_err(|e| format!("holds file {f} {e}"))?;
        let Value::Object(doc) = doc else {
            return Err(format!("holds file {f} is not a JSON object"));
        };
        for k in items_of(cfg.get("holds_keys")) {
            let got = match &k {
                Value::String(name) => abs_paths(doc.get(name), ctx),
                _ => None,
            };
            let Some(got) = got else {
                return Err(format!(
                    "holds file {f}: {} is not a list of absolute paths",
                    py::str_of(&k)
                ));
            };
            roots.extend(got);
        }
        let mut keys: Vec<&String> = doc.keys().collect();
        keys.sort();
        for k in keys {
            if !k.starts_with("added") {
                continue;
            }
            let v = doc.get(k).cloned().unwrap_or(Value::Null);
            let objs = match v {
                Value::Array(a) => a,
                other => vec![other],
            };
            for o in objs {
                let got = match &o {
                    Value::Object(m) => abs_paths(m.get("paths"), ctx),
                    _ => None,
                };
                let Some(got) = got else {
                    return Err(format!(
                        "holds file {f}: {k} is not an object with a list paths of absolute paths (or a list of \
                         such objects)"
                    ));
                };
                roots.extend(got);
            }
        }
    }
    Ok(roots)
}

/// `held(real, roots)`.
pub fn held(real: &str, roots: &[String]) -> Option<String> {
    roots
        .iter()
        .find(|root| related(real, root))
        .map(|root| format!("held by {root}"))
}

/// `hold_command(cfg, ctx, real)`: None when the profile's hold_command passes the path (exit 0), else why
/// (held_command). No shell; the path is the last word; a timeout or a start error refuses.
pub fn hold_command(cfg: &Obj, ctx: &Ctx, real: &str, out: &dyn Outside) -> Option<String> {
    let argv = cfg.get("hold_command").filter(|v| py::truthy(v))?;
    let words: Vec<Value> = match argv {
        Value::Array(a) => a.clone(),
        other => vec![other.clone()],
    };
    let first = words.first();
    let Some(prog) = profile_path(first, ctx) else {
        return Some(format!("hold_command {}", unusable_text("program", first)));
    };
    let t = cfg
        .get("hold_command_timeout_s")
        .and_then(|v| num(v, "hold_command_timeout_s").ok())
        .unwrap_or(10.0);
    let mut cmd = vec![prog];
    cmd.extend(words.iter().skip(1).map(py::str_of));
    cmd.push(real.to_string());
    match out.run(&cmd, t, &[]).0 {
        Some(0) => None,
        Some(rc) => Some(format!("hold_command exit {rc}")),
        None => Some("hold_command timed out or did not start".into()),
    }
}

// ------------------------------------------------------------------------------------------------ protect (R4)

fn is_glob(x: &str) -> bool {
    x.contains(['*', '?', '['])
}

/// `glob_forms(x)`: the forms of an expanded protect glob to match: as written, and with its literal folder prefix
/// (the parts before the first part holding a glob character) made real.
pub fn glob_forms(x: &str) -> Vec<String> {
    let parts: Vec<&str> = x.split('/').collect();
    let i = parts.iter().position(|p| is_glob(p)).unwrap_or(parts.len());
    let prefix = parts.get(..i).unwrap_or(&[]).join("/");
    if prefix.is_empty() {
        return vec![x.to_string()];
    }
    let real = realpath(&prefix);
    let real = real.trim_end_matches('/');
    let rest = parts.get(i..).unwrap_or(&[]).join("/");
    let set: BTreeSet<String> = [x.to_string(), format!("{real}/{rest}")]
        .into_iter()
        .collect();
    set.into_iter().collect()
}

/// The `protect` list, each entry expanded: globs = [(text as written, forms)], plains = [(text as written, real
/// path)], bad = the first entry that does not expand to an absolute path (it refuses every item: protected).
struct ProtectEntries {
    globs: Vec<(String, Vec<String>)>,
    plains: Vec<(String, String)>,
    bad: Option<Value>,
}

fn protect_entries(cfg: &Obj, ctx: &Ctx) -> ProtectEntries {
    let mut out = ProtectEntries {
        globs: Vec::new(),
        plains: Vec::new(),
        bad: None,
    };
    for p in items_of(cfg.get("protect")) {
        match profile_path(Some(&p), ctx) {
            None => {
                if out.bad.is_none() {
                    out.bad = Some(p);
                }
            }
            Some(x) if is_glob(&x) => out.globs.push((py::str_of(&p), glob_forms(&x))),
            Some(x) => out.plains.push((py::str_of(&p), realpath(&x))),
        }
    }
    out
}

fn glob_hit<'a>(path: &str, globs: &'a [(String, Vec<String>)]) -> Option<&'a str> {
    globs
        .iter()
        .find(|(_, forms)| forms.iter().any(|g| fnmatchcase(path, g)))
        .map(|(p, _)| p.as_str())
}

/// real and every folder above it, up to /.
fn ancestors(real: &str) -> Vec<String> {
    let mut out = vec![real.to_string()];
    loop {
        let last = out.last().cloned().unwrap_or_default();
        let up = dirname(&last);
        if up == last {
            return out;
        }
        out.push(up);
    }
}

/// `protected(real, cfg, ctx)`: why the real path is protected (R4), or None: equal to, under or above a `protect`
/// path; it or a folder above it matching a `protect` glob; under deletes.forbidden_parts or
/// deletes.protected_roots; or a protected root or the mm data folder under it. A protect entry that does not
/// expand to an absolute path protects every path.
pub fn protected(real: &str, cfg: &Obj, ctx: &Ctx) -> Option<String> {
    let e = protect_entries(cfg, ctx);
    if let Some(bad) = &e.bad {
        return Some(format!(
            "unusable protect entry {} (it does not expand to an absolute path)",
            py::repr(bad)
        ));
    }
    for a in ancestors(real) {
        if let Some(hit) = glob_hit(&a, &e.globs) {
            return Some(if a == real {
                format!("matches protect {hit}")
            } else {
                format!("under {a} (matches protect {hit})")
            });
        }
    }
    for (p, x) in &e.plains {
        if related(real, x) {
            return Some(format!("protect {p}"));
        }
    }
    if forbidden(real, ctx) {
        return Some("under deletes.forbidden_parts or deletes.protected_roots".into());
    }
    for root in &ctx.protected {
        if under(root, real) {
            return Some(format!("holds the protected root {root}"));
        }
    }
    let data = realpath(&ctx.data);
    if under(&data, real) {
        return Some(format!("holds the mm data folder {data}"));
    }
    None
}

/// `entry_guard(cfg, ctx)`: the walk's guard naming an entry that matches a `protect` glob, or None without globs.
pub fn entry_guard(cfg: &Obj, ctx: &Ctx) -> Option<Guard> {
    let globs = protect_entries(cfg, ctx).globs;
    if globs.is_empty() {
        return None;
    }
    Some(Box::new(move |path: &str| {
        glob_hit(path, &globs).map(|hit| format!("holds {path} (matches protect {hit})"))
    }))
}

// ------------------------------------------------------------------------------------------------ the queue (R1)

/// The queue folder of the profile's queue adapter (`mmadapters.queue(profile)` and the adapter's `dir`): Ok(None)
/// without a queue adapter; Err when the adapter cannot be made (the queue is unknown, so busy).
fn queue_dir(profile: &Obj) -> Result<Option<String>, JobError> {
    let cfg = profile.get("queue");
    let Some(name) = cfg.and_then(|c| c.get("adapter")).filter(|v| py::truthy(v)) else {
        return Ok(None);
    };
    if !name.as_str().is_some_and(|n| QUEUE_ADAPTERS.contains(&n)) {
        return Err(MmError::new(
            "E_PROFILE",
            format!("unknown queue adapter {}", py::repr(name)),
            format!("use one of {}", QUEUE_ADAPTERS.join(", ")),
        )
        .into());
    }
    let cfg = obj(cfg);
    let dir = match cfg.get("dir") {
        Some(Value::String(d)) => paths::expand(d, &[]),
        _ => {
            return Err(MmError::new(
                "E_PROFILE",
                "queue dir is missing",
                "set [queue] dir in the profile",
            )
            .into());
        }
    };
    if let Some(Value::Array(list)) = cfg.get("kind_patterns") {
        for item in list {
            let (Some(p), Some(_)) = (
                item.get(0).and_then(Value::as_str),
                item.get(1).and_then(Value::as_str),
            ) else {
                return Err(MmError::new(
                    "E_PROFILE",
                    "a queue kind_patterns entry is not [pattern, kind]",
                    "correct [queue] kind_patterns",
                )
                .into());
            };
            if regex::Regex::new(p).is_err() {
                return Err(MmError::new(
                    "E_PROFILE",
                    format!(
                        "a queue kind pattern is not a usable pattern: {}",
                        py::repr_str(p)
                    ),
                    "use a regular expression without look-around or back-references",
                )
                .into());
            }
        }
    }
    Ok(Some(dir))
}

/// The busy slots and the files that cannot be read of a queue folder (`queue_fifo::read_queue`'s busy,
/// unreadable and not_files). Err: the folder cannot be listed.
fn read_queue(d: &str) -> Result<(Vec<String>, Vec<String>), JobError> {
    let os = |e: std::io::Error| JobError::os(&e, Some(d));
    let mut slot_names: Vec<(i64, String)> = Vec::new();
    for e in std::fs::read_dir(d).map_err(os)? {
        let name = e.map_err(os)?.file_name().to_string_lossy().into_owned();
        if let Some(n) = name.strip_prefix(".slot.")
            && !n.is_empty()
            && n.bytes().all(|b| b.is_ascii_digit())
        {
            slot_names.push((n.parse::<i64>().unwrap_or(i64::MAX), name));
        }
    }
    slot_names.sort_by_key(|a| a.0);
    let (mut busy, mut unreadable, mut not_files) = (Vec::new(), Vec::new(), Vec::new());
    let names =
        std::iter::once(".gate.lock".to_string()).chain(slot_names.into_iter().map(|x| x.1));
    for name in names {
        let p = join(d, &name);
        let (is_held, _, problem) = mm_read::flock_held(Path::new(&p));
        match problem {
            Some(mm_read::NOT_A_FILE) => not_files.push(p.clone()),
            Some(_) => unreadable.push(p.clone()),
            None => {}
        }
        if is_held {
            busy.push(name);
        }
    }
    let qdir = join(d, "queue");
    let mut entries: Vec<String> = match std::fs::read_dir(&qdir) {
        Ok(rd) => rd
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    };
    entries.sort();
    for name in entries.iter().filter(|n| !n.starts_with('.')) {
        let p = join(&qdir, name);
        match mm_read::flock_held(Path::new(&p)).2 {
            Some(mm_read::NOT_A_FILE) => not_files.push(p),
            Some(_) => unreadable.push(p),
            None => {}
        }
    }
    unreadable.extend(not_files);
    Ok((busy, unreadable))
}

/// `queue_busy(profile)`: None when the profile's queue shows no busy slot and its .gate.lock is free (or the
/// profile has no queue); else why. A queue that cannot be read counts as busy.
pub fn queue_busy(profile: &Obj) -> Option<String> {
    let d = match queue_dir(profile) {
        Ok(None) => return None,
        Ok(Some(d)) => d,
        Err(e) => return Some(format!("queue unknown: {}", error_text(&e))),
    };
    let (busy, bad) = match read_queue(&d) {
        Ok(x) => x,
        Err(e) => return Some(format!("queue unreadable: {}", error_text(&e))),
    };
    if let Some(b) = bad.first() {
        return Some(format!("queue file unreadable: {b}"));
    }
    if !busy.is_empty() {
        let first: Vec<&str> = busy.iter().take(4).map(String::as_str).collect();
        return Some(format!("busy: {}", first.join(",")));
    }
    let (is_held, _, problem) = mm_read::flock_held(Path::new(&join(&d, ".gate.lock")));
    if let Some(problem) = problem {
        return Some(format!("queue .gate.lock unreadable ({problem})"));
    }
    if is_held {
        return Some("queue .gate.lock held".into());
    }
    None
}

// ------------------------------------------------------------------------------------------------ in use (R2)

/// (pid, path) pairs of open files, folders and mappings; Err(why) when they cannot be known.
type OpenPaths = Result<Vec<(String, String)>, String>;

/// `lsof_paths(root, timeout)`: the files, folders and mappings lsof finds under root (a folder: +D; anything else:
/// the path itself); Err when lsof is missing, fails, times out, or exits 1 with an error on stderr.
pub fn lsof_paths(out: &dyn Outside, root: &str, timeout: f64) -> OpenPaths {
    let Some(lsof) = out.lsof() else {
        return Err("lsof not available".into());
    };
    let is_dir = match std::fs::symlink_metadata(root) {
        Ok(m) => m.file_type().is_dir(),
        Err(e) => {
            return Err(format!(
                "cannot look at {root} ({})",
                crate::error::os_class(&e)
            ));
        }
    };
    let mut argv: Vec<String> = [lsof.as_str(), "-n", "-P", "-F", "pn"]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    argv.push(if is_dir { "+D" } else { "--" }.to_string());
    argv.push(root.to_string());
    let (rc, stdout, stderr) = match out.run_full(&argv, timeout) {
        Ran::Done { rc, stdout, stderr } => (rc, stdout, stderr),
        Ran::Timeout => {
            return Err(format!("lsof timed out after {} s", py::fmt_g(timeout)));
        }
        Ran::Spawn(class) => return Err(format!("lsof failed: {class}")),
    };
    if rc != 0 && rc != 1 {
        return Err(format!("lsof exit {rc}"));
    }
    let err = py::strip(&stderr, None);
    if rc == 1 && !err.is_empty() {
        let first = splitlines(err).first().copied().unwrap_or("");
        let joined = py::split_ws(first).join(" ");
        return Err(format!(
            "lsof exit 1: {}",
            py::slice(&joined, None, Some(120))
        ));
    }
    let mut found = Vec::new();
    let mut pid: Option<String> = None;
    for line in splitlines(&stdout) {
        if let Some(p) = line.strip_prefix('p') {
            pid = Some(p.to_string());
        } else if let Some(n) = line.strip_prefix('n')
            && let Some(p) = pid.as_ref().filter(|p| !p.is_empty())
        {
            found.push((p.clone(), n.to_string()));
        }
    }
    Ok(found)
}

/// `proc_paths(timeout, proc)`: every readable process's working folder, open files and mapped files (Linux
/// /proc); Err when /proc cannot be listed, the scan takes longer than timeout, or an entry of a process this user
/// owns cannot be read. A process that ends during the scan is skipped; other users' processes that cannot be read
/// are skipped.
///
/// H2R2-7 (Linux, PR_SET_DUMPABLE=0): a non-dumpable process of this user (`systemd --user`, `(sd-pam)`,
/// `sshd-session`) has /proc/<pid> owned by this user while its cwd, fd and maps are owned by root and refuse with
/// EACCES. Such a process is skipped ([`non_dumpable`]): the entry that refused is owned by root (lstat) and the
/// process is not this one. This process's own entries, and an entry owned by anyone but root, still refuse the scan.
/// Port note: Python's proc_paths refuses the scan here (PORT.md exception 13).
///
/// H2R2-8 (S-2): a timeout that is not a finite number (or a deadline out of range) refuses the scan.
pub fn proc_paths(timeout: f64, proc: &str) -> OpenPaths {
    let deadline = if timeout.is_finite() {
        Duration::try_from_secs_f64(timeout.max(0.0))
            .ok()
            .and_then(|d| Instant::now().checked_add(d))
    } else {
        None
    };
    let Some(deadline) = deadline else {
        return Err(format!(
            "{proc} scan limit {} s is not usable",
            py::fmt_g(timeout)
        ));
    };
    let own = std::process::id().to_string();
    let mut pids: Vec<String> = match std::fs::read_dir(proc) {
        Ok(rd) => rd
            .filter_map(Result::ok)
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
            .collect(),
        Err(e) => {
            return Err(format!(
                "{proc} unreadable ({})",
                crate::error::os_class(&e)
            ));
        }
    };
    pids.sort();
    let uid = rustix::process::getuid().as_raw();
    let mut found = Vec::new();
    for pid in pids {
        if Instant::now() > deadline {
            return Err(format!("{proc} scan took over {} s", py::fmt_g(timeout)));
        }
        let base = join(proc, &pid);
        let mine = match std::fs::metadata(&base) {
            Ok(m) => m.uid() == uid,
            Err(_) => continue, // ended
        };
        if let Err(e) = proc_one(&base, &pid, &own, &mut found)
            && (mine || pid == own)
        {
            return Err(format!(
                "{proc}/{pid} unreadable ({})",
                crate::error::os_class(&e)
            ));
        }
    }
    Ok(found)
}

fn link_text(p: &str) -> std::io::Result<String> {
    Ok(std::fs::read_link(p)?.to_string_lossy().into_owned())
}

fn proc_gone(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::NotFound
        || e.raw_os_error() == Some(rustix::io::Errno::SRCH.raw_os_error())
}

/// H2R2-7: on Linux, a same-UID process restricted by PR_SET_DUMPABLE=0 or ptrace_may_access
/// (e.g. `systemd --user`, `(sd-pam)`, `sshd-session`) returns EACCES on `/proc/<pid>/{cwd,fd,maps}` even when
/// `/proc/<pid>` (and on some kernels `cwd`/`maps`) is owned by this user. Skip PermissionDenied on another process
/// while still reading its remaining readable entries; never skip for this process itself (`own`).
fn skip_denied(e: &std::io::Error, pid: &str, own: &str) -> bool {
    e.kind() == std::io::ErrorKind::PermissionDenied && pid != own
}

/// One process's cwd, open files and mapped files into `found`.
fn proc_one(
    base: &str,
    pid: &str,
    own: &str,
    found: &mut Vec<(String, String)>,
) -> std::io::Result<()> {
    match link_text(&join(base, "cwd")) {
        Ok(t) => found.push((pid.to_string(), t)),
        Err(e) if proc_gone(&e) => return Ok(()),
        Err(e) if skip_denied(&e, pid, own) => {}
        Err(e) => return Err(e),
    }
    let fd_dir = join(base, "fd");
    match std::fs::read_dir(&fd_dir) {
        Ok(rd) => {
            for e in rd {
                let e = match e {
                    Ok(v) => v,
                    Err(e) if proc_gone(&e) => return Ok(()),
                    Err(e) if skip_denied(&e, pid, own) => break,
                    Err(e) => return Err(e),
                };
                let p = join(&fd_dir, &e.file_name().to_string_lossy());
                match link_text(&p) {
                    Ok(t) => found.push((pid.to_string(), t)),
                    Err(e) if proc_gone(&e) => continue, // closed since the listing
                    Err(e) if skip_denied(&e, pid, own) => continue,
                    Err(e) => return Err(e),
                }
            }
        }
        Err(e) if proc_gone(&e) => return Ok(()),
        Err(e) if skip_denied(&e, pid, own) => {}
        Err(e) => return Err(e),
    }
    let maps = match std::fs::read(join(base, "maps")) {
        Ok(v) => v,
        Err(e) if proc_gone(&e) => return Ok(()),
        Err(e) if skip_denied(&e, pid, own) => return Ok(()),
        Err(e) => return Err(e),
    };
    let text = String::from_utf8_lossy(&maps);
    for line in text.split('\n') {
        let parts = py::split_ws(line);
        if parts.len() >= 6 {
            // the sixth field keeps its inner white space (Python split(None, 5))
            let mut rest = line;
            for _ in 0..5 {
                rest = rest.trim_start_matches(py::is_space);
                let n = rest.find(py::is_space).unwrap_or(rest.len());
                rest = rest.get(n..).unwrap_or("");
            }
            let name = rest.trim_start_matches(py::is_space);
            if name.starts_with('/') {
                found.push((pid.to_string(), name.to_string()));
            }
        }
    }
    Ok(())
}

fn holder(found: &[(String, String)], real: &str) -> Option<String> {
    found
        .iter()
        .find(|(_, p)| under(p, real))
        .map(|(pid, p)| format!("pid {pid} has {p}"))
}

// ------------------------------------------------------------------------------------------------ items

/// One candidate of the scan (a worktree, a cache entry, or one KEEP item for a cache or a path of the profile),
/// with the facts the refusals read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Item {
    pub kind: &'static str,
    pub rule: Value,
    pub path: String,
    pub repo: Option<String>,
    pub r: Obj,
    pub ident: Option<Id>,
    pub state: Option<String>,
    pub why: Option<String>,
    pub immediate: bool,
    pub bytes: Option<u64>,
    pub newest: Option<f64>,
    pub link: Option<String>,
    pub walk_unknown: Option<String>,
    pub stale_unknown: bool,
    pub merged_clean: bool,
    pub stale_gb: Option<Value>,
    pub pinned: Option<String>,
    pub locked: Option<String>,
    pub dirty: Option<String>,
    pub unmerged: Option<String>,
    /// worktree_stale of the tree with pinned, pin_unknown, locked false and clean true: its age state.
    pub age: Option<Obj>,
    pub protected_walk: Option<String>,
    pub protected_rule: Option<String>,
    /// A path of the profile that does not expand to an absolute path: what it is ("repo path", ...).
    pub unusable: Option<&'static str>,
    pub cache: Option<String>,
    pub cache_ident: Option<Id>,
    pub max_gb: Option<Value>,
    /// The cache path as configured and as a real path (what `--path` names).
    pub conf: Vec<String>,
    pub cache_link: bool,
    pub fresh: Option<String>,
    pub kept: Option<String>,
    pub changed: Option<String>,
}

/// The main repository's worktrees ([`Listed`]), "locked" (trees that `git worktree list --porcelain` marks locked)
/// and "locked_ok" (false: that list failed; every tree counts as locked).
#[derive(Debug, Clone, Default)]
struct Listing {
    listed: Listed,
    locked: BTreeSet<String>,
    locked_ok: bool,
}

fn words(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_string()).collect()
}

fn listing(out: &dyn Outside, repo: &str) -> Listing {
    let listed = listed_worktrees(out, repo);
    let (rc, o) = if listed.common.is_some() {
        git(
            out,
            &words(&["worktree", "list", "--porcelain", "-z"]),
            repo,
            60.0,
            None,
        )
    } else {
        (None, String::new())
    };
    let mut locked = BTreeSet::new();
    let mut cur: Option<String> = None;
    if rc == Some(0) {
        for w in o.split('\0') {
            if let Some(t) = w.strip_prefix("worktree ") {
                cur = Some(t.to_string());
            } else if (w == "locked" || w.starts_with("locked "))
                && let Some(c) = cur.as_ref().filter(|c| !c.is_empty())
            {
                locked.insert(c.clone());
            } else if w.is_empty() {
                cur = None;
            }
        }
    }
    Listing {
        listed,
        locked,
        locked_ok: rc == Some(0),
    }
}

/// `tree_paths(ctx, r, trees, roots)`: (path, None) for each folder under roots; (root, why) for a root refused for a
/// link, and (path, why) for an entry that is a link to a listed worktree (both KEEP link, never followed).
fn tree_paths(
    ctx: &Ctx,
    trees: &BTreeSet<String>,
    roots: &[String],
) -> Vec<(String, Option<String>)> {
    let mut found = Vec::new();
    for root in roots {
        if let Some(bad) = link_refusal(root, None) {
            found.push((root.clone(), Some(bad)));
            continue;
        }
        for p in children(root, &["*".to_string()], false, &ctx.forbidden_parts) {
            if islink(&p) {
                if trees.contains(&realpath(&p)) {
                    let why = format!("a link: {p}");
                    found.push((p, Some(why)));
                }
            } else if isdir(&p) {
                found.push((p, None));
            }
        }
    }
    found
}

/// `tree_gate(r, p, lst)`: whether the folder p is a candidate tree of rule r: None; ("changed", why) when git does
/// not list it; ("kept", why) when the rule's `keep` keeps it.
fn tree_gate(r: &Obj, p: &str, lst: &Listing) -> Result<Option<(&'static str, String)>, JobError> {
    if !lst.listed.trees.contains(&realpath(p)) {
        return Ok(Some(("changed", "not a listed worktree".into())));
    }
    let keep = texts(r.get("keep"))?;
    if let Some(pat) = keep.iter().find(|x| fnmatchcase(basename(p), x)) {
        return Ok(Some(("kept", format!("kept by the profile (keep: {pat})"))));
    }
    Ok(None)
}

/// `merged_facts(r, p, tree)`: (merged, unmerged why or None): merged = HEAD is an ancestor of merged_into; unmerged
/// when the rule has merged_into, HEAD is not in it, and no upstream of the branch holds HEAD.
fn merged_facts(out: &dyn Outside, r: &Obj, p: &str, tree: (&str, &str)) -> (bool, Option<String>) {
    let Some(into) = r.get("merged_into") else {
        return (false, None);
    };
    let into = py::str_of(into);
    let (rc, _) = git(
        out,
        &words(&["merge-base", "--is-ancestor", "HEAD", &into]),
        p,
        60.0,
        Some(tree),
    );
    if rc == Some(0) {
        return (true, None);
    }
    let (rc, up) = git(
        out,
        &words(&[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ]),
        p,
        60.0,
        Some(tree),
    );
    let up = if rc == Some(0) {
        py::strip(&up, None).to_string()
    } else {
        String::new()
    };
    if !up.is_empty()
        && git(
            out,
            &words(&["merge-base", "--is-ancestor", "HEAD", &up]),
            p,
            60.0,
            Some(tree),
        )
        .0 == Some(0)
    {
        return (false, None);
    }
    (
        false,
        Some(format!("HEAD is not in {into} and no upstream holds it")),
    )
}

/// What a scan needs besides the rule: the profile's context, the settings, the clock, the processes.
#[derive(Clone, Copy)]
struct Env<'a> {
    ctx: &'a Ctx,
    s: &'a Settings,
    now: f64,
    out: &'a dyn Outside,
    guard: Option<GuardRef<'a>>,
}

fn stale_map(f: &Obj, now: f64) -> Result<Obj, JobError> {
    Ok(worktree_stale(f, now)?)
}

fn opt_text(v: Option<String>) -> Value {
    v.map_or(Value::Null, Value::from)
}

/// `tree_item(...)`: the facts and the hygiene state of one tree folder p of rule r, or None when it is not a
/// candidate (git does not list it, or `keep` keeps it).
fn tree_item(
    env: Env<'_>,
    r: &Obj,
    p: &str,
    lst: &Listing,
    pins: &Pins,
) -> Result<Option<Item>, JobError> {
    if tree_gate(r, p, lst)?.is_some() {
        return Ok(None);
    }
    let real = realpath(p);
    let mut item = Item {
        kind: "worktree",
        rule: need(r, "id")?.clone(),
        path: real.clone(),
        repo: profile_path(r.get("repo"), env.ctx),
        r: r.clone(),
        ident: ident(&real),
        ..Item::default()
    };
    let none = BTreeSet::new();
    let check = gitfile_check(p, lst.listed.gitdirs.get(&real).unwrap_or(&none));
    let link = link_refusal(p, None).or_else(|| check.as_ref().err().cloned());
    if let Some(link) = link {
        item.link = Some(link);
        return Ok(Some(item));
    }
    let gitdir = check.unwrap_or_default();
    let common = lst.listed.common.clone().unwrap_or_default();
    let tree = (gitdir.as_str(), common.as_str());
    let (rc, st) = git(
        env.out,
        &words(&[
            "status",
            "--porcelain",
            "--untracked-files=normal",
            "--ignore-submodules=all",
        ]),
        p,
        60.0,
        Some(tree),
    );
    let marker = r
        .get("superseded_marker")
        .filter(|v| py::truthy(v))
        .map(py::str_of);
    // the rule's own marker file, untracked at the top, is not a change (git worktree remove still refuses it unless
    // git ignores it: then the item ends as KEEP git_failed)
    let changes: Vec<&str> = splitlines(&st)
        .into_iter()
        .filter(|x| {
            !py::strip(x, None).is_empty()
                && !marker.as_ref().is_some_and(|m| *x == format!("?? {m}"))
        })
        .collect();
    let clean = rc == Some(0) && changes.is_empty();
    let (merged, unmerged) = merged_facts(env.out, r, p, tree);
    let by = pinned_by(&real, &pins.pins);
    let marked = marker.as_ref().is_some_and(|m| {
        std::fs::symlink_metadata(join(&real, m)).is_ok_and(|md| md.file_type().is_file())
    });
    let w = walk_of(env.s, &real, Some(env.ctx), env.guard)?;
    if w.is_none() {
        item.walk_unknown = Some(WALK_UNKNOWN.into());
    }
    let is_locked = lst.locked.contains(&real) || !lst.locked_ok;
    let newest = w.as_ref().map(|w| w.newest);
    let mut f = Obj::new();
    f.insert("pinned".into(), Value::Bool(!by.is_empty()));
    f.insert("pin_unknown".into(), Value::Bool(pins.why.is_some()));
    f.insert("locked".into(), Value::Bool(is_locked));
    f.insert("clean".into(), Value::Bool(clean));
    f.insert(
        "superseded".into(),
        Value::Bool(marked || (pins.from_file && by.is_empty())),
    );
    f.insert(
        "newest_mtime".into(),
        match newest {
            Some(n) => pyjson::float_value(n)?,
            None => Value::Null,
        },
    );
    f.insert(
        "stale_hours".into(),
        r.get("stale_hours").cloned().unwrap_or(Value::Null),
    );
    let mut d = stale_map(&f, env.now)?;
    let mut aged = f.clone();
    for (k, v) in [
        ("pinned", false),
        ("pin_unknown", false),
        ("locked", false),
        ("clean", true),
    ] {
        aged.insert(k.into(), Value::Bool(v));
    }
    let age = stale_map(&aged, env.now)?;
    let text = |m: &Obj, k: &str| m.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    if w.is_none() && text(&d, "state") == "STALE" {
        // V5-2: stale (superseded) but the walk did not finish: never eligible (KEEP walk_unknown), so it counts
        // under `unknown`, gets no cleanup-list command and raises no alert by itself
        let why = format!("walk_unknown: {WALK_UNKNOWN} ({})", text(&d, "why"));
        d = Obj::new();
        d.insert("state".into(), Value::from("UNKNOWN"));
        d.insert("why".into(), Value::from(why));
        d.insert("immediate".into(), Value::Bool(false));
        item.stale_unknown = true;
    }
    item.state = Some(text(&d, "state"));
    item.why = Some(text(&d, "why"));
    item.immediate = d.get("immediate").is_some_and(py::truthy);
    item.bytes = w.as_ref().map(|w| w.bytes);
    item.newest = newest;
    item.merged_clean = merged && clean;
    item.stale_gb = r.get("stale_gb").cloned();
    item.pinned = match by.first() {
        Some(x) => Some(format!("pinned by {x}")),
        None => pins.why.clone(),
    };
    item.locked = if !is_locked {
        None
    } else if lst.locked_ok {
        Some("git marks it locked".into())
    } else {
        Some("git worktree list failed (counted as locked)".into())
    };
    item.dirty = if clean {
        None
    } else if rc != Some(0) {
        Some("git status failed".into())
    } else {
        Some(format!("{} changed or untracked paths", changes.len()))
    };
    item.unmerged = unmerged;
    item.age = Some(age);
    item.protected_walk = w.and_then(|w| w.refused);
    Ok(Some(item))
}

/// `unusable_item(r, kind, what, p)`: one KEEP protected item for a path of rule r that does not expand to an
/// absolute path: never used relative to the current folder, nothing under it offered.
fn unusable_item(
    r: &Obj,
    kind: &'static str,
    what: &'static str,
    p: Option<&Value>,
) -> Result<Item, JobError> {
    let path = match p {
        Some(Value::String(t)) => t.clone(),
        other => py::repr(other.unwrap_or(&Value::Null)),
    };
    Ok(Item {
        kind,
        rule: need(r, "id")?.clone(),
        path,
        r: r.clone(),
        protected_rule: Some(unusable_text(what, p)),
        unusable: Some(what),
        ..Item::default()
    })
}

fn rule_trees(env: Env<'_>, r: &Obj) -> Result<Vec<Item>, JobError> {
    let Some(repo) = profile_path(r.get("repo"), env.ctx) else {
        return Ok(vec![unusable_item(
            r,
            "worktree",
            "repo path",
            r.get("repo"),
        )?]);
    };
    let mut found = Vec::new();
    let mut roots = Vec::new();
    for x in items_of(r.get("roots")) {
        match profile_path(Some(&x), env.ctx) {
            None => found.push(unusable_item(r, "worktree", "roots path", Some(&x))?),
            Some(got) => roots.push(got),
        }
    }
    let lst = listing(env.out, &repo);
    let pins = pin_set(r, env.ctx);
    for (p, bad) in tree_paths(env.ctx, &lst.listed.trees, &roots) {
        if let Some(bad) = bad {
            found.push(Item {
                kind: "worktree",
                rule: need(r, "id")?.clone(),
                ident: ident(&p),
                path: p,
                r: r.clone(),
                link: Some(bad),
                ..Item::default()
            });
            continue;
        }
        if let Some(item) = tree_item(env, r, &p, &lst, &pins)? {
            found.push(item);
        }
    }
    Ok(found)
}

// ------------------------------------------------------------------------------------------------ caches

/// `cache_item(ctx, r, s, now, c)`: the size and the bloat state of one cache path, or None when it is not a folder.
fn cache_item(env: Env<'_>, r: &Obj, c: &str) -> Result<Option<Item>, JobError> {
    let real = realpath(c);
    let mut item = Item {
        kind: "cache",
        rule: need(r, "id")?.clone(),
        path: real.clone(),
        cache: Some(real.clone()),
        r: r.clone(),
        ident: ident(c),
        max_gb: r.get("max_gb").cloned(),
        ..Item::default()
    };
    if let Some(bad) = link_refusal(c, None) {
        item.link = Some(bad);
        return Ok(Some(item));
    }
    if !isdir(c) {
        return Ok(None);
    }
    let w = walk_of(env.s, &real, Some(env.ctx), None)?;
    item.bytes = w.as_ref().map(|w| w.bytes);
    item.newest = w.as_ref().map(|w| w.newest);
    item.state = Some(match r.get("max_gb").filter(|v| !v.is_null()) {
        None => if w.is_none() { "UNKNOWN" } else { "OK" }.to_string(),
        Some(mg) => {
            let limit = PyNum::arith(mg)?
                .ok_or_else(|| JobError::type_error("max_gb is not a number"))?
                .times(PyNum::Float(1e9))?;
            match item.bytes {
                None => "UNKNOWN".to_string(),
                Some(b) if PyNum::Int(i128::from(b)).ge(limit) => "BLOAT".to_string(),
                Some(_) => "OK".to_string(),
            }
        }
    });
    Ok(Some(item))
}

/// `child_item(...)`: the facts of one direct child p of a cache folder (an entry `mm reclaim` may clear). cache is
/// a real path, so p is the child's own path (a link stays a link and is refused).
fn child_item(
    env: Env<'_>,
    r: &Obj,
    cache: &str,
    p: &str,
    cache_ident: Option<Id>,
) -> Result<Item, JobError> {
    let mut item = Item {
        kind: "cache",
        rule: need(r, "id")?.clone(),
        path: p.to_string(),
        cache: Some(cache.to_string()),
        cache_ident,
        r: r.clone(),
        ident: ident(p),
        ..Item::default()
    };
    if let Some(bad) = link_refusal(p, Some(cache)) {
        item.link = Some(bad);
        return Ok(item);
    }
    let w = walk_of(env.s, p, Some(env.ctx), env.guard)?;
    if let Some(w) = &w {
        if w.refused.is_some() {
            item.protected_walk = w.refused.clone();
        }
        if w.links > 0 {
            item.link = Some(format!(
                "holds a link: {}",
                w.link.as_deref().unwrap_or("None")
            ));
            return Ok(item);
        }
    }
    let hours = match r.get("min_age_hours") {
        Some(v) => num(v, "min_age_hours")?,
        None => 1.0,
    };
    let Some(w) = w else {
        item.walk_unknown = Some(WALK_UNKNOWN.into()); // V3-1: never eligible
        return Ok(item);
    };
    item.bytes = Some(w.bytes);
    item.newest = Some(w.newest);
    let age = (env.now - w.newest) / 3600.0;
    if w.newest > env.now {
        item.fresh = Some("changed in the future".into());
    } else if age < hours {
        item.fresh = Some(format!(
            "touched {} h ago (min_age_hours {})",
            py::fmt_f(age, 1),
            py::fmt_g(hours)
        ));
    } else {
        item.why = Some(format!(
            "untouched {} h (min_age_hours {})",
            py::fmt_f(age, 1),
            py::fmt_g(hours)
        ));
    }
    Ok(item)
}

// ------------------------------------------------------------------------------------------------ detection

/// `mmhygiene.survey(profile, s, now, ctx)`: every tree of the stale rules and every path of the caches rules.
/// Reads only.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Survey {
    pub trees: Vec<Item>,
    pub caches: Vec<Item>,
}

pub fn survey(
    profile: &Obj,
    s: &Settings,
    now: f64,
    ctx: &Ctx,
    out: &dyn Outside,
) -> Result<Survey, JobError> {
    let env = Env {
        ctx,
        s,
        now,
        out,
        guard: None,
    };
    let mut sv = Survey::default();
    for r in worktree_rules(profile) {
        for mut t in rule_trees(env, &r)? {
            // V7-1: an unusable `repo` or `roots` entry counts as unknown (as an unusable cache path does)
            if t.unusable.is_some() {
                t.state = Some("UNKNOWN".into());
            }
            sv.trees.push(t);
        }
    }
    for r in cache_rules(profile) {
        for c in items_of(r.get("paths")) {
            match profile_path(Some(&c), ctx) {
                None => {
                    // V5-1: never measured relative to the current folder; counts as unknown
                    let mut item = unusable_item(&r, "cache", "cache path", Some(&c))?;
                    item.state = Some("UNKNOWN".into());
                    item.max_gb = r.get("max_gb").cloned();
                    sv.caches.push(item);
                }
                Some(x) => {
                    if let Some(item) = cache_item(env, &r, &x)? {
                        sv.caches.push(item);
                    }
                }
            }
        }
    }
    Ok(sv)
}

/// `gb(nbytes)`: round(nbytes / 1e9, 2), or null.
pub fn gb(nbytes: Option<u64>) -> Result<Value, JobError> {
    match nbytes {
        None => Ok(Value::Null),
        Some(n) => Ok(pyjson::float_value(py::round(n as f64 / 1e9, 2))?),
    }
}

/// `age_h(newest, now)`: round(max(now - newest, 0) / 3600, 1), or null.
pub fn age_h(newest: Option<f64>, now: f64) -> Result<Value, JobError> {
    match newest {
        None => Ok(Value::Null),
        Some(n) => Ok(pyjson::float_value(py::round(
            (now - n).max(0.0) / 3600.0,
            1,
        ))?),
    }
}

/// `summary(sv, now)`: the result part of deletes-last.json: {"stale": [[path, gb|null, age_h|null]...] (STALE trees
/// only), "large": [[path, gb, age_h|null]...] (trees at or over their rule's stale_gb that are not STALE), "bloat":
/// [[path, gb, limit_gb]...], "unknown": [path...]}.
pub fn summary(sv: &Survey, now: f64) -> Result<Obj, JobError> {
    let (mut stale, mut large, mut bloat, mut unknown) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for t in &sv.trees {
        let Some(state) = t.state.as_deref() else {
            continue;
        };
        let row = Value::Array(vec![
            Value::from(t.path.clone()),
            gb(t.bytes)?,
            age_h(t.newest, now)?,
        ]);
        if state == "STALE" {
            stale.push(row);
        } else if let (Some(sg), Some(b)) = (t.stale_gb.as_ref().filter(|v| !v.is_null()), t.bytes)
        {
            let limit = PyNum::arith(sg)?
                .ok_or_else(|| JobError::type_error("stale_gb is not a number"))?
                .times(PyNum::Float(1e9))?;
            if PyNum::Int(i128::from(b)).ge(limit) {
                large.push(row);
            }
        }
        if state == "UNKNOWN" {
            unknown.push(Value::from(t.path.clone()));
        }
    }
    for c in &sv.caches {
        match c.state.as_deref() {
            Some("BLOAT") => bloat.push(Value::Array(vec![
                Value::from(c.path.clone()),
                gb(c.bytes)?,
                c.max_gb.clone().unwrap_or(Value::Null),
            ])),
            Some("UNKNOWN") => unknown.push(Value::from(c.path.clone())),
            _ => {}
        }
    }
    let mut m = Obj::new();
    m.insert("stale".into(), Value::Array(stale));
    m.insert("large".into(), Value::Array(large));
    m.insert("bloat".into(), Value::Array(bloat));
    m.insert("unknown".into(), Value::Array(unknown));
    Ok(m)
}

/// The profile's deletes table as `mmdelete.Ctx` takes it.
fn deletes_cfg(profile: &Obj) -> Obj {
    obj(profile.get("deletes"))
}

/// `mmhygiene.scan(profile, s, now)`: the section 3 result part for the profile now ({"stale", "large", "bloat",
/// "unknown"}).
pub fn scan(
    profile: &Obj,
    s: &Settings,
    now: f64,
    out: &dyn Outside,
) -> Result<Map<String, Value>, JobError> {
    let ctx = Ctx::new(out, deletes_cfg(profile), &[], None)?;
    summary(&survey(profile, s, now, &ctx, out)?, now)
}

/// `mmdelete.hygiene_item(rid, t, now, why, command)`: a cleanup-list item of the hygiene survey, with the fields
/// kind, state, immediate and newest_age_h (a KEEP item without a command).
pub fn hygiene_item(
    t: &Item,
    now: f64,
    why: &str,
    command: Option<String>,
) -> Result<Obj, JobError> {
    let mut m = Obj::new();
    m.insert("rule".into(), t.rule.clone());
    m.insert("path".into(), Value::from(t.path.clone()));
    m.insert("why".into(), Value::from(why));
    m.insert("bytes".into(), t.bytes.map_or(Value::Null, Value::from));
    let keep = command.is_none();
    m.insert("command".into(), opt_text(command));
    m.insert("kind".into(), Value::from(t.kind));
    m.insert("state".into(), opt_text(t.state.clone()));
    m.insert("immediate".into(), Value::Bool(t.immediate));
    m.insert("newest_age_h".into(), age_h(t.newest, now)?);
    if keep {
        m.insert("verb".into(), Value::from("KEEP"));
    }
    Ok(m)
}

/// `mmdelete.reclaim_command(p)`.
pub fn reclaim_command(p: &str) -> String {
    delete::shell_command(&words(&["mm", "reclaim", "--apply", "--path", p]))
}

// ------------------------------------------------------------------------------------------------ mm reclaim

/// Per receipt item: the stable reason word (KEEP only), whether the run acts on it, its path.
#[derive(Debug, Clone)]
struct Mark {
    word: Option<String>,
    named: bool,
    path: String,
}

/// (reason, detail) of a refusal.
type Refusal = (String, String);

fn refusal_of(m: Option<Obj>) -> Option<Refusal> {
    m.map(|m| {
        let g = |k: &str| m.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        (g("reason"), g("detail"))
    })
}

fn decide(f: &Obj) -> Option<Refusal> {
    refusal_of(reclaim_refusal(f))
}

fn put(f: &mut Obj, k: &str, v: Option<String>) {
    f.insert(k.into(), opt_text(v));
}

fn truthy_text(f: &Obj, k: &str) -> Option<String> {
    f.get(k)
        .filter(|v| py::truthy(v))
        .map(|v| v.as_str().map_or_else(|| py::str_of(v), str::to_string))
}

/// One `mm reclaim` run: the scan, the refusals, the actions and the records.
struct Reclaim<'a> {
    p: &'a Obj,
    s: &'a Settings,
    now: f64,
    ctx: &'a Ctx,
    out: &'a dyn Outside,
    seams: &'a Seams<'a>,
    cfg: Obj,
    mid: Value,
    log: delete::Run<'a>,
    items: Vec<Obj>,
    freed: u64,
    marks: Vec<Mark>,
    roots: Vec<String>,
    holds_why: Option<String>,
    queue: Option<String>,
    guard: Option<Guard>,
    stopped: Option<String>,
    hold_stop: Option<String>,
    open: HashMap<String, OpenPaths>,
}

impl<'a> Reclaim<'a> {
    fn env(&self) -> Env<'_> {
        Env {
            ctx: self.ctx,
            s: self.s,
            now: self.now,
            out: self.out,
            guard: self.guard.as_deref(),
        }
    }

    // ---- the candidates

    /// Every candidate of the scan: each tree of the stale rules (a refused root too), each direct child of each
    /// cache (one item for a cache that is protected or a link).
    fn candidates(&self) -> Result<Vec<Item>, JobError> {
        let mut found = Vec::new();
        for r in worktree_rules(self.p) {
            found.extend(rule_trees(self.env(), &r)?);
        }
        for r in cache_rules(self.p) {
            for c in items_of(r.get("paths")) {
                match profile_path(Some(&c), self.ctx) {
                    None => found.push(unusable_item(&r, "cache", "cache path", Some(&c))?),
                    Some(x) => found.extend(self.cache_children(&r, &x)?),
                }
            }
        }
        Ok(found)
    }

    /// The items of the configured cache path c: one per direct entry; one KEEP link item for a cache path that is
    /// (or passes through) a link; one KEEP protected item for a protected cache; none for an empty or missing
    /// cache. Each carries "conf": the cache path as configured and as a real path.
    fn cache_children(&self, r: &Obj, c: &str) -> Result<Vec<Item>, JobError> {
        let real = realpath(c);
        let conf = vec![c.to_string(), real.clone()];
        if let Some(bad) = link_refusal(c, None) {
            return Ok(vec![Item {
                kind: "cache",
                rule: need(r, "id")?.clone(),
                path: c.to_string(),
                cache: Some(c.to_string()),
                conf,
                cache_link: true,
                r: r.clone(),
                ident: ident(c),
                link: Some(bad),
                ..Item::default()
            }]);
        }
        if !isdir(c) {
            return Ok(Vec::new());
        }
        if r.get("protected").is_some_and(py::truthy) {
            return Ok(vec![Item {
                kind: "cache",
                rule: need(r, "id")?.clone(),
                path: real.clone(),
                cache: Some(real.clone()),
                conf,
                r: r.clone(),
                ident: ident(&real),
                protected_rule: Some("protected cache (protected = true): reported only".into()),
                ..Item::default()
            }]);
        }
        let top = ident(&real);
        let mut found = Vec::new();
        for p in children(&real, &["*".to_string()], false, &[]) {
            let mut i = child_item(self.env(), r, &real, &p, top)?;
            i.conf = conf.clone();
            found.push(i);
        }
        Ok(found)
    }

    /// Every cache path of the caches rules, as configured (expanded) and as a real path.
    fn configured_caches(&self) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        for r in cache_rules(self.p) {
            for c in items_of(r.get("paths")) {
                if let Some(x) = profile_path(Some(&c), self.ctx) {
                    found.insert(realpath(&x));
                    found.insert(x);
                }
            }
        }
        found
    }

    /// The same item scanned again now (the re-check right before its action).
    fn rescan(&self, item: &Item) -> Result<Item, JobError> {
        let r = &item.r;
        if item.kind == "cache" {
            return child_item(
                self.env(),
                r,
                item.cache.as_deref().unwrap_or(""),
                &item.path,
                item.cache_ident,
            );
        }
        let Some(repo) = item.repo.as_deref() else {
            let mut x = item.clone();
            x.changed = Some("not a candidate any more".into());
            return Ok(x);
        };
        let lst = listing(self.out, repo);
        if let Some((k, why)) = tree_gate(r, &item.path, &lst)? {
            let mut x = item.clone();
            if k == "kept" {
                x.kept = Some(why);
            } else {
                x.changed = Some(why);
            }
            return Ok(x);
        }
        let pins = pin_set(r, self.ctx);
        match tree_item(self.env(), r, &item.path, &lst, &pins)? {
            Some(got) => Ok(got),
            None => {
                let mut x = item.clone();
                x.changed = Some("not a candidate any more".into());
                Ok(x)
            }
        }
    }

    // ---- the refusals

    /// R2 for one item: lsof per tree and per cache entry (macOS), each with hygiene.lsof_timeout_s; on Linux one
    /// /proc scan for the whole scan. The re-check (fresh) asks again.
    fn in_use(&mut self, item: &Item, fresh: bool) -> Result<(String, Option<String>), JobError> {
        let linux = cfg!(target_os = "linux");
        let k = if linux {
            "/proc".to_string()
        } else {
            item.path.clone()
        };
        if fresh || !self.open.contains_key(&k) {
            let t = snum(self.s, "hygiene.lsof_timeout_s")?;
            let got = if linux {
                proc_paths(t, "/proc")
            } else {
                lsof_paths(self.out, &k, t)
            };
            self.open.insert(k.clone(), got);
        }
        Ok(match self.open.get(&k) {
            Some(Ok(found)) => ("in_use".into(), holder(found, &item.path)),
            Some(Err(why)) => ("in_use_unknown".into(), Some(why.clone())),
            None => ("in_use_unknown".into(), Some("not known".into())),
        })
    }

    /// R1 for one item (None: free or not asked).
    fn queue_free(&self, item: &Item, fresh: bool, call: QueueCall) -> Option<String> {
        if item.kind == "cache" && item.r.get("queue_independent").is_some_and(py::truthy) {
            return None;
        }
        if !fresh {
            return self.queue.clone();
        }
        if let Some(seam) = self.seams.queue_read {
            seam(call, &item.path);
        }
        queue_busy(self.p)
    }

    /// The first refusal of an item, or None. The facts that start a process (the queue read, hold_command, lsof)
    /// are gathered only when nothing before refused. scan: the item of the scan, for the re-check (its identity,
    /// gone); fresh: ask the queue, the holds and lsof again.
    fn refusal(
        &mut self,
        item: &Item,
        scan: Option<&Item>,
        fresh: bool,
    ) -> Result<Option<Refusal>, JobError> {
        let mut f = Obj::new();
        if let Some(scan) = scan {
            if !lexists(&item.path) {
                put(&mut f, "gone", Some("gone since the scan".into()));
            } else if scan.ident.is_none() || ident(&item.path) != scan.ident {
                put(
                    &mut f,
                    "changed",
                    Some("identity changed since the scan".into()),
                );
            }
        }
        let changed = truthy_text(&f, "changed").or_else(|| item.changed.clone());
        put(&mut f, "changed", changed);
        put(&mut f, "kept", item.kept.clone());
        put(&mut f, "link", item.link.clone());
        let prot = item
            .protected_rule
            .clone()
            .filter(|t| !t.is_empty())
            .or_else(|| protected(&item.path, &self.cfg, self.ctx))
            .or_else(|| item.protected_walk.clone());
        put(&mut f, "protected", prot);
        put(&mut f, "walk_unknown", item.walk_unknown.clone());
        let (roots, why) = if fresh {
            match hold_roots(&self.cfg, self.ctx) {
                Ok(r) => (r, None),
                Err(w) => (Vec::new(), Some(w)),
            }
        } else {
            (self.roots.clone(), self.holds_why.clone())
        };
        put(&mut f, "holds_unreadable", why);
        put(&mut f, "held", held(&item.path, &roots));
        if item.kind == "worktree" && item.link.is_none() {
            put(&mut f, "pinned", item.pinned.clone());
            put(&mut f, "locked", item.locked.clone());
            put(&mut f, "dirty", item.dirty.clone());
            put(&mut f, "unmerged", item.unmerged.clone());
            let (state, why) = match &item.age {
                Some(a) => (
                    a.get("state").and_then(Value::as_str).unwrap_or(""),
                    a.get("why").and_then(Value::as_str).unwrap_or(""),
                ),
                None => ("UNKNOWN", "age unknown"),
            };
            let fresh_why = matches!(state, "FRESH" | "UNKNOWN").then(|| why.to_string());
            put(&mut f, "fresh", fresh_why);
        } else if item.kind == "cache" {
            put(&mut f, "fresh", item.fresh.clone());
        }
        if let Some(got) = decide(&f) {
            return Ok(Some(got));
        }
        let q = self.queue_free(item, fresh, QueueCall::Recheck);
        let held_cmd = if q.as_ref().is_some_and(|x| !x.is_empty()) {
            None
        } else {
            hold_command(&self.cfg, self.ctx, &item.path, self.out)
        };
        put(&mut f, "queue_busy", q);
        put(&mut f, "held_command", held_cmd);
        if let Some(got) = decide(&f) {
            return Ok(Some(Self::gone_or(item, got)));
        }
        let (k, v) = self.in_use(item, fresh)?;
        put(&mut f, &k, v);
        Ok(decide(&f).map(|got| Self::gone_or(item, got)))
    }

    /// V4-3: the path vanished while the checks that start a process ran: KEEP gone, which never makes the exit code
    /// 3, in place of the refusal that the missing path caused.
    fn gone_or(item: &Item, got: Refusal) -> Refusal {
        if !lexists(&item.path) {
            return ("gone".into(), "gone during the checks".into());
        }
        got
    }

    /// The cheap checks once more right before the action: existence, identity, the queue and its .gate.lock.
    fn last_check(&self, scan: &Item) -> Option<Refusal> {
        let mut f = Obj::new();
        if !lexists(&scan.path) {
            put(&mut f, "gone", Some("gone right before the action".into()));
        } else if scan.ident.is_none() || ident(&scan.path) != scan.ident {
            put(
                &mut f,
                "changed",
                Some("identity changed right before the action".into()),
            );
        } else {
            let q = self.queue_free(scan, true, QueueCall::LastCheck);
            // V4-3, V6-2: the queue read can take time; the path can vanish or change while it runs. Look again after
            // it, so that `git worktree remove` never runs on a missing path.
            if !lexists(&scan.path) {
                return Some(("gone".into(), "gone during the last check".into()));
            }
            if ident(&scan.path) != scan.ident {
                return Some((
                    "changed".into(),
                    "identity changed during the last check".into(),
                ));
            }
            put(&mut f, "queue_busy", q);
        }
        decide(&f)
    }

    // ---- the actions

    /// (bytes, None) when `git worktree remove` removed the tree, else (0, why).
    fn remove_tree(&self, item: &Item) -> (u64, Option<String>) {
        let Some(repo) = item.repo.as_deref() else {
            return (
                0,
                Some("the rule's repo path does not expand to an absolute path".into()),
            );
        };
        let (rc, o) = git(
            self.out,
            &words(&["worktree", "remove", &item.path]),
            repo,
            GIT_REMOVE_TIMEOUT_S,
            None,
        );
        if rc != Some(0) {
            let stripped = py::strip(&o, None);
            let first = splitlines(stripped).first().copied().unwrap_or("");
            let first = py::slice(first, None, Some(120));
            let why = if first.is_empty() {
                format!(
                    "exit {}",
                    rc.map_or_else(|| "None".to_string(), |c| c.to_string())
                )
            } else {
                first.to_string()
            };
            return (0, Some(why));
        }
        (item.bytes.unwrap_or(0), None)
    }

    /// (bytes, problem) of the cache entry's delete through descriptors (`delete::clear_entry_at`): the cache folder
    /// and the entry must still have the scan's identities.
    fn clear_child(&self, scan: &Item) -> Result<(u64, Option<Problem>), JobError> {
        let cache = scan.cache.clone().unwrap_or_default();
        if dirname(&scan.path) != cache {
            return Ok((
                0,
                Some((
                    "changed".into(),
                    format!("{} is not a direct entry of {cache}", scan.path),
                )),
            ));
        }
        let max = snum(self.s, "hygiene.walk_max_files")?;
        // H2R2-8 (N-3): only a finite, non-negative limit is cast; anything else stops the delete at its first entry
        // (KEEP partial), never an unbounded walk
        let max = Some(if max.is_finite() && max >= 0.0 {
            max.floor() as u64
        } else {
            0
        });
        let refuse = self
            .guard
            .as_deref()
            .map(|g| g as &dyn Fn(&str) -> Option<String>);
        clear_entry_at(
            &cache,
            basename(&scan.path),
            scan.ident,
            scan.cache_ident,
            &self.ctx.forbidden_parts,
            refuse,
            max,
            self.seams.after_entry,
        )
    }

    // ---- the records

    /// One receipt item and one deletes.log line. A KEEP item's receipt reason is the log's guard text:
    /// "<word>: <detail>" when a detail exists, else "<word>"; a pass item's is its why.
    fn record(
        &mut self,
        item: &Item,
        verb: &str,
        reason: &str,
        detail: &str,
        nbytes: Option<u64>,
        named: bool,
    ) -> Result<(), JobError> {
        let (guard, text) = if verb == "KEEP" {
            let g = if detail.is_empty() {
                reason.to_string()
            } else {
                format!("{reason}: {detail}")
            };
            (g.clone(), g)
        } else {
            (format!("pass: {reason}"), reason.to_string())
        };
        let mut m = Obj::new();
        m.insert("kind".into(), Value::from(item.kind));
        m.insert("rule".into(), item.rule.clone());
        m.insert("path".into(), Value::from(item.path.clone()));
        m.insert("verb".into(), Value::from(verb));
        m.insert("reason".into(), Value::from(text));
        m.insert("bytes".into(), nbytes.map_or(Value::Null, Value::from));
        self.items.push(m);
        self.marks.push(Mark {
            word: (verb == "KEEP").then(|| reason.to_string()),
            named,
            path: item.path.clone(),
        });
        let rule = py::str_of(&item.rule);
        self.log.log(verb, &rule, &item.path, nbytes, &guard, "")
    }

    fn fail(&mut self, item: &Item, e: &JobError, named: bool) -> Result<(), JobError> {
        let why = error_text(e);
        self.stopped = Some(why.clone());
        self.record(item, "KEEP", "error", &why, None, named)
    }

    fn receipt(&self, mode: &str, code: i64, reason: Option<&str>) -> Result<Obj, JobError> {
        let mut m = Obj::new();
        m.insert("schema".into(), Value::from(RECEIPT_SCHEMA));
        m.insert("time".into(), pyjson::float_value(self.now)?);
        m.insert("machine".into(), self.mid.clone());
        m.insert("mode".into(), Value::from(mode));
        m.insert("exit".into(), Value::from(code));
        m.insert("reason".into(), reason.map_or(Value::Null, Value::from));
        m.insert(
            "items".into(),
            Value::Array(self.items.iter().cloned().map(Value::Object).collect()),
        );
        m.insert("freed_bytes".into(), Value::from(self.freed));
        Ok(m)
    }

    /// A refusal of the whole run (exit 3, also in a dry run): one KEEP line, no item acted on.
    fn refuse_run(&mut self, mode: &str, reason: &str, detail: &str) -> Result<Obj, JobError> {
        self.log.log(
            "KEEP",
            "reclaim",
            "-",
            None,
            &format!("{reason}: {detail}"),
            "",
        )?;
        self.receipt(mode, REFUSED, Some(reason))
    }

    fn log_quietly(&mut self, guard: &str) {
        let _ = self.log.log("KEEP", "reclaim", "-", None, guard, "");
    }

    // ---- the run

    fn why(item: &Item) -> String {
        if item.kind == "worktree" {
            return item
                .age
                .as_ref()
                .and_then(|a| a.get("why"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
        }
        item.why.clone().unwrap_or_default()
    }

    fn go(&mut self, apply: bool, paths: &[String]) -> Result<Obj, JobError> {
        let mode = if apply { "apply" } else { "dry-run" };
        if let Some(first) = hygiene_problems(self.p).first() {
            return self.refuse_run(mode, "profile", first);
        }
        if apply
            && !py::truthy(
                self.s
                    .get("hygiene.apply_enabled")
                    .ok_or_else(|| JobError::key("hygiene.apply_enabled"))?,
            )
        {
            return self.refuse_run(mode, "apply_disabled", "hygiene.apply_enabled is false");
        }
        match hold_roots(&self.cfg, self.ctx) {
            Ok(r) => (self.roots, self.holds_why) = (r, None),
            Err(w) => (self.roots, self.holds_why) = (Vec::new(), Some(w)),
        }
        let items = self.candidates()?;
        let mut via_cache: BTreeSet<String> = BTreeSet::new();
        let mut picked: Vec<bool> = vec![true; items.len()];
        let mut chosen_link = false;
        if !paths.is_empty() {
            let named: Vec<String> = paths.iter().map(|p| realpath(p)).collect();
            let want: BTreeSet<&String> = named.iter().collect();
            // a configured cache path is a candidate even when it has no entry now (V3-5: exit 0, reclaim=none)
            let mut known: BTreeSet<String> = items.iter().map(|i| i.path.clone()).collect();
            known.extend(self.configured_caches());
            if let Some(missing) = named.iter().find(|p| !known.contains(*p)) {
                let missing = missing.clone();
                return self.refuse_run(mode, "not_a_candidate", &missing);
            }
            for (k, i) in items.iter().enumerate() {
                let hit = want.contains(&i.path) || i.conf.iter().any(|c| want.contains(c));
                if let Some(slot) = picked.get_mut(k) {
                    *slot = hit;
                }
                if hit {
                    chosen_link = chosen_link || i.cache_link;
                    if !want.contains(&i.path) && !i.cache_link {
                        via_cache.insert(i.path.clone());
                    }
                }
            }
        }
        let mine = |k: usize| picked.get(k).copied().unwrap_or(false);
        // V4-4: the receipt lists every candidate of the scan. One not chosen by --path keeps its scan verb, is never
        // acted on, and never changes the exit code.
        if let Some(why) = self.holds_why.clone() {
            // R3: a holds file that cannot be used refuses every item of the run
            for (k, i) in items.iter().enumerate() {
                self.record(i, "KEEP", "holds_unreadable", &why, None, mine(k))?;
            }
            return self.receipt(mode, REFUSED, Some("holds_unreadable"));
        }
        if let Some(seam) = self.seams.queue_read {
            seam(QueueCall::Scan, "");
        }
        self.queue = queue_busy(self.p);
        let mut eligible: Vec<Item> = Vec::new();
        for (k, i) in items.iter().enumerate() {
            if self.stopped.is_some() {
                self.record(
                    i,
                    "KEEP",
                    "error",
                    "not tried: an earlier item failed",
                    None,
                    mine(k),
                )?;
                continue;
            }
            match self.refusal(i, None, false) {
                Err(e) => self.fail(i, &e, mine(k))?,
                Ok(Some((reason, detail))) => {
                    self.record(i, "KEEP", &reason, &detail, None, mine(k))?;
                }
                Ok(None) if !apply || !mine(k) => {
                    self.record(i, "WOULD-RECLAIM", &Self::why(i), "", i.bytes, mine(k))?;
                }
                Ok(None) => eligible.push(i.clone()),
            }
        }
        // V3-5: a cache path that `--path` names and that is a link cannot be used: KEEP link, exit 3
        let link_named = !paths.is_empty() && chosen_link;
        if !apply {
            let code = if self.stopped.is_some() || link_named {
                REFUSED
            } else {
                OK
            };
            return self.receipt(mode, code, None);
        }
        let failed = self.act(&eligible)?;
        if self.stopped.is_some() {
            return self.receipt(mode, REFUSED, None);
        }
        let acted: Vec<(&Obj, &Mark)> = self
            .items
            .iter()
            .zip(self.marks.iter())
            .filter(|(_, m)| m.named)
            .collect();
        let verb = |x: &Obj| {
            x.get("verb")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let done = acted.iter().filter(|(x, _)| verb(x) == "RECLAIMED").count();
        let keeps: Vec<&Mark> = acted
            .iter()
            .filter(|(x, m)| verb(x) == "KEEP" && m.word.as_deref() != Some("gone"))
            .map(|(_, m)| *m)
            .collect();
        if done == 0
            && keeps
                .iter()
                .any(|m| m.word.as_deref() == Some("queue_busy"))
        {
            return self.receipt(mode, QUEUE_BUSY, None);
        }
        let refused = keeps
            .iter()
            .any(|m| !(via_cache.contains(&m.path) && m.word.as_deref() == Some("fresh")));
        if failed || (!paths.is_empty() && refused) {
            return self.receipt(mode, REFUSED, None);
        }
        self.receipt(mode, OK, None)
    }

    /// Re-check and act on each eligible item. Returns whether any eligible item was not done (gone excepted).
    fn act(&mut self, eligible: &[Item]) -> Result<bool, JobError> {
        let mut failed = false;
        for i in eligible {
            if self.stopped.is_some() {
                self.record(
                    i,
                    "KEEP",
                    "error",
                    "not tried: an earlier item failed",
                    None,
                    true,
                )?;
                failed = true;
                continue;
            }
            match self.act_one(i) {
                Ok(f) => failed = f || failed,
                Err(e) => {
                    self.fail(i, &e, true)?;
                    failed = true;
                }
            }
        }
        Ok(failed)
    }

    /// One eligible item: the test seam, the full re-check, the cheap checks once more, the action. Returns whether
    /// it was not done (gone excepted).
    fn act_one(&mut self, i: &Item) -> Result<bool, JobError> {
        if let Some(seam) = self.seams.before_action {
            let mut m = Obj::new();
            m.insert("kind".into(), Value::from(i.kind));
            m.insert("rule".into(), i.rule.clone());
            m.insert("path".into(), Value::from(i.path.clone()));
            m.insert("bytes".into(), i.bytes.map_or(Value::Null, Value::from));
            seam(&m);
        }
        if let Some(why) = self.hold_stop.clone() {
            self.record(i, "KEEP", "holds_unreadable", &why, None, true)?;
            return Ok(true);
        }
        let fresh = self.rescan(i)?;
        let got = match self.refusal(&fresh, Some(i), true)? {
            Some(g) => Some(g),
            None => self.last_check(i),
        };
        if let Some((reason, detail)) = got {
            self.record(i, "KEEP", &reason, &detail, None, true)?;
            if reason == "holds_unreadable" {
                self.hold_stop = Some(detail);
            }
            return Ok(reason != "gone");
        }
        if i.kind == "worktree" {
            let (nbytes, why) = self.remove_tree(&fresh);
            if let Some(why) = why {
                self.record(i, "KEEP", "git_failed", &why, None, true)?;
                return Ok(true);
            }
            self.freed = self
                .freed
                .checked_add(nbytes)
                .ok_or_else(|| JobError::new("OverflowError", "freed bytes out of range"))?;
            self.record(i, "RECLAIMED", &Self::why(&fresh), "", Some(nbytes), true)?;
            return Ok(false);
        }
        let (nbytes, problem) = self.clear_child(i)?;
        self.freed = self
            .freed
            .checked_add(nbytes)
            .ok_or_else(|| JobError::new("OverflowError", "freed bytes out of range"))?;
        let Some((reason, detail)) = problem else {
            self.record(i, "RECLAIMED", &Self::why(&fresh), "", Some(nbytes), true)?;
            return Ok(false);
        };
        let reason = if CLEAR_REASONS.contains(&reason.as_str()) {
            reason
        } else {
            "partial".to_string()
        };
        self.record(i, "KEEP", &reason, &detail, Some(nbytes), true)?;
        Ok(reason != "gone")
    }
}

/// `take_run_lock(p)`: an open descriptor that holds the exclusive flock of p (made when missing; opened without
/// following a link and without waiting), or None when another process holds it. Err when p cannot be opened or is
/// not a regular file.
fn take_run_lock(p: &Path) -> Result<Option<OwnedFd>, JobError> {
    let shown = p.to_string_lossy().into_owned();
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| JobError::os(&e, Some(&parent.to_string_lossy())))?;
    }
    let fd = rustix::fs::open(
        p,
        OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )
    .map_err(|e| JobError::os(&std::io::Error::from(e), Some(&shown)))?;
    let st = rustix::fs::fstat(&fd).map_err(|e| JobError::os(&std::io::Error::from(e), None))?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(JobError::new(
            "OSError",
            format!("{shown} is not a regular file"),
        ));
    }
    match rustix::fs::flock(&fd, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(Some(fd)),
        Err(e) if e == rustix::io::Errno::WOULDBLOCK || e == rustix::io::Errno::AGAIN => Ok(None),
        Err(e) => Err(JobError::os(&std::io::Error::from(e), None)),
    }
}

/// `mmhygiene.run(profile, s, apply, paths, allow_dirty, now, before_action, log_file, receipt_file)`: `mm reclaim`.
/// The receipt (mm.reclaim-receipt.v1, with "exit" and "reason") after its lines went to deletes.log and the receipt
/// to state/reclaim-last.json (atomic, always written; not when the run lock is held or cannot be taken). Err: what
/// the Python lets go up (the run could not be set up, or the receipt could not be written).
pub fn run(
    profile: &Map<String, Value>,
    s: &Settings,
    opts: &RunOpts,
    out: &dyn Outside,
) -> Result<Map<String, Value>, JobError> {
    let now = opts.now.unwrap_or_else(mm_base::time::now);
    let mode = if opts.apply { "apply" } else { "dry-run" };
    let ctx = Ctx::new(out, deletes_cfg(profile), &[], None)?;
    let cfg = obj(profile.get("hygiene"));
    let mid = mm_base::profile::machine_id_value(Some(profile));
    let log = delete::Run::new(
        s,
        &ctx,
        out,
        delete::RunOpts {
            enabled: Some(false),
            now: Some(now),
            log_file: opts.log_file.clone(),
            mid: Some(mm_base::profile::machine_id(Some(profile))),
            ..delete::RunOpts::default()
        },
    )?;
    let guard = entry_guard(&cfg, &ctx);
    let mut rc = Reclaim {
        p: profile,
        s,
        now,
        ctx: &ctx,
        out,
        seams: &opts.seams,
        cfg,
        mid,
        log,
        items: Vec::new(),
        freed: 0,
        marks: Vec::new(),
        roots: Vec::new(),
        holds_why: None,
        queue: None,
        guard,
        stopped: None,
        hold_stop: None,
        open: HashMap::new(),
    };
    // V3-7: one run at a time (manual or scheduled). Another run holds the lock: exit 4 reclaim_running, nothing
    // done, the old receipt kept. A lock that cannot be taken (an error, not a holder): exit 3 error, receipt kept.
    let lock_path = paths::path(&["state", "reclaim.lock"])?;
    let shown = lock_path.to_string_lossy().into_owned();
    let lock = match take_run_lock(&lock_path) {
        Ok(Some(fd)) => fd,
        Ok(None) => {
            rc.log_quietly(&format!(
                "reclaim_running: another mm reclaim holds {shown}"
            ));
            return rc.receipt(mode, QUEUE_BUSY, Some("reclaim_running"));
        }
        Err(e) => {
            rc.log_quietly(&format!("error: run lock {shown}: {}", error_text(&e)));
            return rc.receipt(mode, REFUSED, Some("error"));
        }
    };
    let rec = match rc.go(opts.apply, &opts.paths) {
        Ok(r) => r,
        Err(e) => {
            // never a traceback: the run ends refused, the receipt says why
            let why = error_text(&e);
            rc.stopped = Some(why.clone());
            rc.log_quietly(&format!("error: {why}"));
            rc.receipt(mode, REFUSED, Some("error"))?
        }
    };
    let target = match &opts.receipt_file {
        Some(f) => f.clone(),
        None => paths::path(&["state", "reclaim-last.json"])?,
    };
    // H2R2-8 (N-2): a bare file name has the empty parent (the working folder): nothing to create
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| JobError::os(&e, Some(&parent.to_string_lossy())))?;
    }
    mm_base::fs::write_atomic(&target, &pyjson::dumps_sorted(&Value::Object(rec.clone())))
        .map_err(|e| JobError::os(&e, Some(&target.to_string_lossy())))?;
    drop(lock); // closing the descriptor ends the flock
    Ok(rec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_relations() {
        assert!(under("/a/b", "/a"));
        assert!(!under("/a", "/a/"));
        assert!(!under("/ab", "/a"));
        assert!(under("/x", "/"));
        assert!(related("/a", "/a/b/c"));
        assert_eq!(ancestors("/a/b"), ["/a/b", "/a", "/"]);
        assert_eq!(glob_forms("*/kits/*"), ["*/kits/*"]);
        assert!(glob_forms("/nonexistent-x/y/*").contains(&"/nonexistent-x/y/*".to_string()));
    }

    #[test]
    fn walk_counts_and_stops() {
        let base = std::env::var("MM_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        let d = base.join(format!("mm-hygiene-walk-{}", std::process::id()));
        std::fs::create_dir_all(d.join("a/.ssh")).unwrap();
        std::fs::write(d.join("a/f"), "x").unwrap();
        std::fs::write(d.join("a/.ssh/k"), "x").unwrap();
        let p = d.to_str().unwrap();
        let w = walk(p, 60.0, 1000.0, &[".ssh".to_string()], None).unwrap();
        assert_eq!(w.files, 1);
        assert!(w.refused.unwrap().starts_with("holds a .ssh entry"));
        assert!(walk(p, 60.0, 1.0, &[], None).is_none());
        let g = |x: &str| x.ends_with("/f").then(|| format!("holds {x}"));
        let w = walk(p, 60.0, 1000.0, &[], Some(&g)).unwrap();
        assert!(w.refused.unwrap().ends_with("a/f"));
        // H2R2-8: a limit that is not a finite number is UNKNOWN, never an unbounded walk
        for bad in [f64::NAN, f64::INFINITY] {
            assert!(walk(p, bad, 1000.0, &[], None).is_none());
            assert!(walk(p, 60.0, bad, &[], None).is_none());
        }
    }

    fn fake_proc(name: &str) -> PathBuf {
        let base = std::env::var("MM_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        let d = base.join(format!("mm-hygiene-proc-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A fake /proc/<pid> of this user: cwd -> /srv/example/tree, fd/3 -> /srv/example/tree/f, one mapped file;
    /// with `maps_unreadable` its maps is a folder (reading it fails with EISDIR).
    fn fake_pid(proc: &Path, pid: &str, maps_unreadable: bool) {
        let b = proc.join(pid);
        std::fs::create_dir_all(b.join("fd")).unwrap();
        std::os::unix::fs::symlink("/srv/example/tree", b.join("cwd")).unwrap();
        std::os::unix::fs::symlink("/srv/example/tree/f", b.join("fd/3")).unwrap();
        if maps_unreadable {
            std::fs::create_dir(b.join("maps")).unwrap();
        } else {
            std::fs::write(
                b.join("maps"),
                "7f00-7f01 r-xp 00000000 08:01 42   /srv/example/tree/lib a.so\n7f01-7f02 rw-p 0 0:0 0\n",
            )
            .unwrap();
        }
    }

    #[test]
    fn non_dumpable_skip_decision() {
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let other = std::io::Error::from(std::io::ErrorKind::IsADirectory);
        // another process refusing with EACCES (PR_SET_DUMPABLE=0 / ptrace_may_access): skipped
        assert!(skip_denied(&denied, "4242", "100"));
        // this process itself: never skipped
        assert!(!skip_denied(&denied, "100", "100"));
        // any error but PermissionDenied: refuse
        assert!(!skip_denied(&other, "4242", "100"));
    }

    #[test]
    fn proc_paths_reads_and_refuses_unreadable_entries_of_this_user() {
        let proc = fake_proc("read");
        fake_pid(&proc, "4242", false);
        let p = proc.to_str().unwrap();
        let got = proc_paths(20.0, p).unwrap();
        let want: Vec<(String, String)> = [
            "/srv/example/tree",
            "/srv/example/tree/f",
            "/srv/example/tree/lib a.so",
        ]
        .iter()
        .map(|x| ("4242".to_string(), (*x).to_string()))
        .collect();
        assert_eq!(got, want);
        // a process that ended (no cwd): skipped
        std::fs::create_dir_all(proc.join("4243")).unwrap();
        assert_eq!(proc_paths(20.0, p).unwrap(), want);
        // an entry owned by this user that cannot be read (maps is a folder: EISDIR): the scan refuses
        fake_pid(&proc, "4244", true);
        let e = proc_paths(20.0, p).unwrap_err();
        assert!(e.starts_with(&format!("{p}/4244 unreadable (")), "{e}");

        // this process's own entries that cannot be read: refused
        let own_proc = fake_proc("own");
        fake_pid(&own_proc, &std::process::id().to_string(), true);
        let q = own_proc.to_str().unwrap();
        let e = proc_paths(20.0, q).unwrap_err();
        assert!(
            e.starts_with(&format!("{q}/{} unreadable (", std::process::id())),
            "{e}"
        );
    }

    #[test]
    fn proc_paths_refuses_a_limit_that_is_not_finite() {
        let proc = fake_proc("limit");
        fake_pid(&proc, "4242", false);
        let p = proc.to_str().unwrap();
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let e = proc_paths(bad, p).unwrap_err();
            assert!(e.contains("is not usable"), "{e}");
        }
    }

    /// H2R2-7 on a real Linux host: the user's own non-dumpable processes (systemd --user, sd-pam, an ssh session)
    /// no longer refuse the scan, and this process's working folder is found.
    #[cfg(target_os = "linux")]
    #[test]
    fn proc_paths_on_the_real_proc() {
        let got = proc_paths(60.0, "/proc").unwrap();
        let own = std::process::id().to_string();
        let cwd = std::fs::read_link("/proc/self/cwd").unwrap();
        assert!(got.contains(&(own, cwd.to_string_lossy().into_owned())));
    }
}
