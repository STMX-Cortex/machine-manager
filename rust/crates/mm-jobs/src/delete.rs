// SPDX-License-Identifier: Apache-2.0
//! `core/mmdelete.py`: the profile's SAFE-AUTO rules behind their guards, and the owner's cleanup list.
//!
//! deletes.enabled false (the default): every rule logs WOULD-DELETE, WOULD-RUN or KEEP and deletes nothing.
//! Each line goes to deletes.log in the data folder:
//!   `<time> DELETE|WOULD-DELETE|KEEP|RAN|WOULD-RUN|NOTE rule=<id> path=<p> [bytes=<n>] guard=<...> machine=<id> v=1`
//! The decision for one candidate is the pure `mm_decide::delete_guard`; this module gathers its facts (age, lsof,
//! live tools). Cleanup-list items are never deleted here: they go to the list with sizes and exact commands.
//! A path holding a forbidden part is never touched, never entered and never listed. Links (rule 48): every
//! component of a configured folder's path and of each entry below it is checked with lstat ([`link_refusal`]).
//! Git (rule 46): git runs in a tree only when its `.git` is a regular file reading exactly its listed gitdir, with
//! that gitdir on the command line and the guards of [`GIT_GUARDS`].
//!
//! Where the Rust port refuses more than the Python (each one keeps a file the Python could delete; none deletes
//! more): a directory entry whose name is not UTF-8 is never a candidate and never listed; an `own_files` name
//! must stay inside the data folder (the Python joins an absolute name as is); a rule's `command` must be a list.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use mm_base::fs::{self as bfs, LOG_MAX_BYTES};
use mm_base::{SCHEMA_VERSION, Settings, paths, py, time};
use mm_decide::{GuardFacts, delete_guard};
use regex::Regex;
use rustix::fs::{FileType, Mode, OFlags};
use serde_json::{Map, Value};

use crate::error::{JobError, error_text};
use crate::fnmatch::{fnmatchcase, fnmatchcase_points};
use crate::held::{self, Dir, Id, path_id};
use crate::outside::{FILE_READ_MAX, Outside, Proc, universal_newlines};
use crate::pathx::{self, basename, dirname, head, isabs, isdir, islink, join, mtime, realpath};

/// `mmdelete.clear_entry_at`: the descriptor-only delete of one cache entry (`mm reclaim`).
pub use crate::clear_at::clear_entry_at;

// ------------------------------------------------------------------------------------------------ Python values

fn need<'a>(r: &'a Map<String, Value>, key: &str) -> Result<&'a Value, JobError> {
    r.get(key).ok_or_else(|| JobError::key(key))
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn as_str(v: &Value) -> Result<&str, JobError> {
    v.as_str().ok_or_else(|| {
        JobError::type_error(format!(
            "expected str, bytes or os.PathLike object, not {}",
            type_name(v)
        ))
    })
}

fn need_str<'a>(r: &'a Map<String, Value>, key: &str) -> Result<&'a str, JobError> {
    as_str(need(r, key)?)
}

fn as_num(v: &Value) -> Result<f64, JobError> {
    match v {
        Value::Number(n) => n
            .as_f64()
            .ok_or_else(|| JobError::type_error("not a number")),
        Value::Bool(b) => Ok(f64::from(u8::from(*b))),
        other => Err(JobError::type_error(format!(
            "unsupported operand type(s) for *: '{}' and 'int'",
            type_name(other)
        ))),
    }
}

fn as_obj(v: &Value) -> Result<&Map<String, Value>, JobError> {
    v.as_object().ok_or_else(|| {
        JobError::type_error(format!("'{}' object is not subscriptable", type_name(v)))
    })
}

/// The texts of a Python iterable of str: a list's items (each must be a str); a str iterates its characters.
fn strs(v: &Value) -> Result<Vec<String>, JobError> {
    match v {
        Value::Array(a) => a.iter().map(|x| as_str(x).map(str::to_string)).collect(),
        Value::String(s) => Ok(s.chars().map(String::from).collect()),
        Value::Object(m) => Ok(m.keys().cloned().collect()),
        other => Err(JobError::type_error(format!(
            "'{}' object is not iterable",
            type_name(other)
        ))),
    }
}

fn get_strs(r: &Map<String, Value>, key: &str, default: &[&str]) -> Result<Vec<String>, JobError> {
    match r.get(key) {
        Some(v) => strs(v),
        None => Ok(default.iter().map(|s| (*s).to_string()).collect()),
    }
}

fn get_str<'a>(
    r: &'a Map<String, Value>,
    key: &str,
    default: &'a str,
) -> Result<&'a str, JobError> {
    match r.get(key) {
        Some(v) => as_str(v),
        None => Ok(default),
    }
}

fn truthy_key(r: &Map<String, Value>, key: &str) -> bool {
    r.get(key).is_some_and(py::truthy)
}

/// `str(v)` of a rule's id (`%s`).
fn id_text(v: &Value) -> String {
    py::str_of(v)
}

fn lossy(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// The sorted names of a folder (`sorted(os.listdir(root))`); a name that is not UTF-8 is left out (refused).
fn listdir(root: &str) -> std::io::Result<Vec<String>> {
    let mut names = Vec::new();
    for e in std::fs::read_dir(root)? {
        let e = e?;
        if let Ok(n) = e.file_name().into_string() {
            names.push(n);
        }
    }
    names.sort();
    Ok(names)
}

// ------------------------------------------------------------------------------------------------ the context

/// `mmdelete.user_tmp()`: the {user_tmp} placeholder: macOS's per-user temp folder (getconf
/// DARWIN_USER_TEMP_DIR); where the platform has no such command, the temporary folder.
pub fn user_tmp(out: &dyn Outside) -> String {
    let Some(argv) = out.user_temp_argv() else {
        // tempfile.gettempdir(): TMPDIR, TEMP or TMP when it names a folder, else /tmp
        let tmp = ["TMPDIR", "TEMP", "TMP"]
            .iter()
            .filter_map(|k| paths::env_var(k))
            .find(|d| !d.is_empty() && isdir(d))
            .unwrap_or_else(|| "/tmp".into());
        let t = realpath(&tmp);
        let t = t.trim_end_matches('/');
        return if t.is_empty() {
            "/nonexistent-user-temp".into()
        } else {
            t.to_string()
        };
    };
    let (rc, o) = out.run(&argv, 10.0, &[]);
    let p = if rc == Some(0) {
        py::strip(&o, None)
    } else {
        ""
    };
    if p.is_empty() {
        "/nonexistent-user-temp".into()
    } else {
        realpath(p).trim_end_matches('/').to_string()
    }
}

/// `mmdelete.Ctx`: everything a pass needs from outside: the profile's deletes section, the placeholders, the data
/// folder.
#[derive(Debug, Clone, PartialEq)]
pub struct Ctx {
    /// The profile's `deletes` section.
    pub cfg: Map<String, Value>,
    pub data: String,
    /// The placeholder values ({claude_tmp}, {data}, {user_tmp} and the caller's own), in order.
    pub vals: Vec<(String, String)>,
    pub forbidden_parts: Vec<String>,
    pub protected: Vec<String>,
    /// (device, inode) of each protected root that exists (R3b S3: an alias spelling is the same object).
    pub protected_ids: Vec<Id>,
    /// (device, inode) of the data folder, when it exists.
    pub data_id: Option<Id>,
}

impl Ctx {
    /// `Ctx(cfg, extra, data)`: `data` None is the data folder (an error when there is none).
    pub fn new(
        out: &dyn Outside,
        cfg: Map<String, Value>,
        extra: &[(String, String)],
        data: Option<&str>,
    ) -> Result<Ctx, JobError> {
        let data = match data {
            Some(d) if !d.is_empty() => d.to_string(),
            _ => lossy(&paths::data_dir()?),
        };
        let uid = rustix::process::getuid().as_raw();
        let mut vals = vec![
            (
                "claude_tmp".to_string(),
                format!("/private/tmp/claude-{uid}"),
            ),
            ("data".to_string(), data.clone()),
        ];
        for (k, v) in extra {
            set_val(&mut vals, k, v);
        }
        if !vals.iter().any(|(k, _)| k == "user_tmp") {
            let u = user_tmp(out);
            vals.push(("user_tmp".into(), u));
        }
        let forbidden_parts = get_strs(&cfg, "forbidden_parts", &[".ssh"])?;
        let mut ctx = Ctx {
            cfg,
            data,
            vals,
            forbidden_parts,
            protected: Vec::new(),
            protected_ids: Vec::new(),
            data_id: None,
        };
        let roots = get_strs(&ctx.cfg, "protected_roots", &[])?;
        ctx.protected = roots.iter().map(|p| realpath(&ctx.x(p))).collect();
        ctx.protected_ids = ctx.protected.iter().filter_map(|p| path_id(p)).collect();
        ctx.data_id = path_id(&realpath(&ctx.data));
        Ok(ctx)
    }

    /// `ctx.x(p)`: `~` and the {name} placeholders.
    pub fn x(&self, p: &str) -> String {
        let pairs: Vec<(&str, &str)> = self
            .vals
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        paths::expand(p, &pairs)
    }

    fn xv(&self, v: &Value) -> Result<String, JobError> {
        Ok(self.x(as_str(v)?))
    }
}

fn set_val(vals: &mut Vec<(String, String)>, k: &str, v: &str) {
    match vals.iter_mut().find(|(n, _)| n == k) {
        Some(slot) => slot.1 = v.to_string(),
        None => vals.push((k.to_string(), v.to_string())),
    }
}

/// `mmdelete.forbidden(p, ctx)`: a forbidden part in the real path, or inside a protected root (the data folder
/// itself is never protected). Besides the Python's text comparison, the (device, inode) of the real path and of
/// each of its ancestors is compared with the protected roots and the data folder (R3b S3): on a case-insensitive
/// volume another spelling of a protected root is the same object.
pub fn forbidden(p: &str, ctx: &Ctx) -> bool {
    let real = realpath(p);
    if real
        .split('/')
        .any(|part| ctx.forbidden_parts.iter().any(|f| f == part))
    {
        return true;
    }
    let ids = ancestor_ids(&real);
    let data = realpath(&ctx.data);
    if real == data
        || real.starts_with(&format!("{data}/"))
        || ctx.data_id.is_some_and(|d| ids.contains(&d))
    {
        return false;
    }
    ctx.protected
        .iter()
        .any(|r| real == *r || real.starts_with(&format!("{r}/")))
        || ids.iter().any(|i| ctx.protected_ids.contains(i))
}

/// (device, inode) of an absolute real path and of each of its ancestors that can be read.
fn ancestor_ids(real: &str) -> Vec<Id> {
    let mut out = Vec::new();
    let mut cur = real.trim_end_matches('/').to_string();
    loop {
        let here = if cur.is_empty() { "/" } else { cur.as_str() };
        if let Some(i) = path_id(here) {
            out.push(i);
        }
        if cur.is_empty() {
            break;
        }
        cur = dirname(&cur).trim_end_matches('/').to_string();
    }
    out
}

/// The sorted entries of the held folder `at` (path text `root`) whose name matches a pattern (not in skip), as
/// (path, name); with dirs_only only real folders (lstat: no link). Names that are not UTF-8 are never listed.
pub fn children_at(
    at: &Dir,
    root: &str,
    patterns: &[String],
    dirs_only: bool,
    skip: &[String],
) -> Vec<(String, String)> {
    let Ok(names) = at.names() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for raw in names {
        let Ok(n) = String::from_utf8(raw) else {
            continue;
        };
        if skip.contains(&n) || !patterns.iter().any(|pat| fnmatchcase(&n, pat)) {
            continue;
        }
        if dirs_only
            && !at
                .stat(&n)
                .is_ok_and(|st| held::kind(&st) == FileType::Directory)
        {
            continue;
        }
        out.push((join(root, &n), n));
    }
    out
}

/// `mmdelete.link_refusal(p, root)`: why `p` must not be deleted, pruned or listed (rule 48), or None. Every
/// component of p's absolute path is checked with lstat: a link owned by root is allowed, any other link refuses.
/// With `root`, p's real path must stay inside root's real path. A component that does not exist refuses nothing.
pub fn link_refusal(p: &str, root: Option<&str>) -> Option<String> {
    let a = if isabs(p) {
        p.to_string()
    } else {
        let cwd = std::env::current_dir()
            .map(|c| lossy(&c))
            .unwrap_or_else(|_| "/".into());
        join(&cwd, p)
    };
    let mut cur = "/".to_string();
    for part in a.split('/') {
        if part.is_empty() {
            continue;
        }
        cur = join(&cur, part);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) => {
                use std::os::unix::fs::MetadataExt;
                if m.file_type().is_symlink() && m.uid() != 0 {
                    return Some(format!("a link: {cur}"));
                }
            }
            Err(e) => {
                let class = crate::error::os_class(&e);
                if class == "FileNotFoundError" || class == "NotADirectoryError" {
                    return None;
                }
                return Some(format!("cannot check {cur} ({class})"));
            }
        }
    }
    if let Some(root) = root {
        let (real, top) = (realpath(&a), realpath(root));
        if real != top && !real.starts_with(&format!("{top}/")) {
            return Some(format!("real path {real} is outside {top}"));
        }
    }
    None
}

/// `mmdelete.children(root, patterns, dirs_only, skip)`: the sorted entries of root whose name matches a pattern
/// (not in skip); with dirs_only only real folders (no link). An unreadable root has none.
pub fn children(root: &str, patterns: &[String], dirs_only: bool, skip: &[String]) -> Vec<String> {
    let Ok(names) = listdir(root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for n in names {
        if skip.contains(&n) || !patterns.iter().any(|pat| fnmatchcase(&n, pat)) {
            continue;
        }
        let p = join(root, &n);
        if dirs_only && !(isdir(&p) && !islink(&p)) {
            continue;
        }
        out.push(p);
    }
    out
}

// ------------------------------------------------------------------------------------------------ one pass

/// The process list a pass reads (tests give a fixed one).
pub type Procs<'a> = Box<dyn Fn() -> Option<Vec<Proc>> + 'a>;

/// `mmdelete.Run`: one pass of the rules.
pub struct Run<'a> {
    pub s: &'a Settings,
    pub c: &'a Ctx,
    pub out: &'a dyn Outside,
    pub enabled: bool,
    pub now: f64,
    pub procs: Procs<'a>,
    pub live_spec: Map<String, Value>,
    pub log_file: PathBuf,
    pub mid: String,
    /// Every line written, in order.
    pub lines: Vec<String>,
    pub freed: u64,
    pub would: u64,
    /// (rule, folder, minutes) -> count: young items get one summary line, not one line each.
    young: BTreeMap<(String, String), Vec<(f64, u64)>>,
    /// Paths refused for a link (rule 48): the LINK_SKIPPED alerts; each once.
    pub link_skipped: Vec<String>,
    link_seen: HashSet<String>,
    /// [rule id, error] of each rule that failed (the DELETES_FAILED alerts); the others still run.
    pub errors: Vec<(Value, String)>,
    /// [`RunOpts::cache_entries_fault`].
    cache_entries_fault: Option<(String, String)>,
    /// Where the lines go (R6 fix 5).
    log_sink: LogSink,
    /// A failed append was already put in `errors` (once per pass, at the moment it failed; never a second KEEP
    /// line).
    log_failed: bool,
    /// The refusal that failed this pass (R6 fix 6): an own_files root or the default deletes.log folder that cannot
    /// be resolved or verified. From then on nothing is written anywhere and [`Run::all`] returns this error.
    root_refused: Option<JobError>,
    /// The data folder (`Ctx.data`), verified ONCE per pass before any rule runs ([`Run::ensure_root`], R6 fix 7):
    /// its fd and canonical path; the own_files rules and the default deletes.log use this one fd.
    root: Option<(Dir, String)>,
}

/// Where a pass writes its lines.
enum LogSink {
    /// A log file the caller named ([`RunOpts::log_file`]): by its path, as before.
    Path,
    /// The default deletes.log in the data folder: only through that folder's verified fd ([`verify_folder`]);
    /// None until the first line, Err (the refusal) when the folder cannot be verified: then nothing is written.
    Data(Option<Result<Dir, String>>),
}

/// The note in a line that is never written (only in `lines`) because the pass failed on a refused data folder.
const NOT_LOGGED: &str = " (not in deletes.log: the data folder is refused, the pass failed)";

/// The error class of a pass that a refused data folder failed (Python raises FileNotFoundError from the append).
pub const ROOT_REFUSED: &str = "DataFolderRefused";

impl std::fmt::Debug for Run<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Run")
            .field("enabled", &self.enabled)
            .field("now", &self.now)
            .field("log_file", &self.log_file)
            .field("lines", &self.lines.len())
            .finish_non_exhaustive()
    }
}

/// The options of [`Run::new`] (the Python keyword arguments); `Default` is the Python default of each.
#[derive(Default)]
pub struct RunOpts<'a> {
    /// None: the setting deletes.enabled.
    pub enabled: Option<bool>,
    /// None: now.
    pub now: Option<f64>,
    /// None: the real process list (`Outside::read_ps`).
    pub procs: Option<Procs<'a>>,
    pub live_spec: Option<Map<String, Value>>,
    /// None: deletes.log in the data folder.
    pub log_file: Option<PathBuf>,
    /// None: the machine id.
    pub mid: Option<String>,
    /// Test seam (the Python tests patch `Run.cache_entries` to raise for one rule): Some((rule id, text)) makes
    /// `cache_entries` of the rule with that string id fail with `RuntimeError(text)` before it reads anything.
    #[doc(hidden)]
    pub cache_entries_fault: Option<(String, String)>,
}

impl std::fmt::Debug for RunOpts<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunOpts")
            .field("enabled", &self.enabled)
            .field("now", &self.now)
            .finish_non_exhaustive()
    }
}

/// The guard facts and the bytes of one candidate.
type Facts = (GuardFacts, u64);

impl<'a> Run<'a> {
    pub fn new(
        s: &'a Settings,
        c: &'a Ctx,
        out: &'a dyn Outside,
        o: RunOpts<'a>,
    ) -> Result<Run<'a>, JobError> {
        let enabled = match o.enabled {
            Some(e) => e,
            None => s
                .get("deletes.enabled")
                .map(py::truthy)
                .ok_or_else(|| JobError::key("deletes.enabled"))?,
        };
        let now = match o.now {
            Some(t) if t != 0.0 => t,
            _ => time::now(),
        };
        let (log_file, log_sink) = match o.log_file {
            Some(f) => (f, LogSink::Path),
            None => (paths::path(&["deletes.log"])?, LogSink::Data(None)),
        };
        let mid = match o.mid {
            Some(m) if !m.is_empty() => m,
            _ => mm_base::profile::machine_id(None),
        };
        let procs = o.procs.unwrap_or_else(|| Box::new(move || out.read_ps()));
        Ok(Run {
            s,
            c,
            out,
            enabled,
            now,
            procs,
            live_spec: o.live_spec.unwrap_or_default(),
            log_file,
            mid,
            lines: Vec::new(),
            freed: 0,
            would: 0,
            young: BTreeMap::new(),
            link_skipped: Vec::new(),
            link_seen: HashSet::new(),
            errors: Vec::new(),
            cache_entries_fault: o.cache_entries_fault,
            log_sink,
            log_failed: false,
            root_refused: None,
            root: None,
        })
    }

    // ---- log

    /// `Run.log(verb, rule, p, nbytes, guard, extra)`: one line in deletes.log (and in `lines`).
    pub fn log(
        &mut self,
        verb: &str,
        rule: &str,
        p: &str,
        nbytes: Option<u64>,
        guard: &str,
        extra: &str,
    ) -> Result<(), JobError> {
        self.log_line(verb, rule, &bfs::log_path(p), nbytes, guard, extra)
    }

    /// One line with the path already in its log form.
    fn log_line(
        &mut self,
        verb: &str,
        rule: &str,
        shown: &str,
        nbytes: Option<u64>,
        guard: &str,
        extra: &str,
    ) -> Result<(), JobError> {
        if let Some(e) = &self.root_refused {
            // the pass already failed: nothing more is written
            return Err(e.clone());
        }
        if let LogSink::Data(None) = self.log_sink {
            // the default deletes.log: in the data folder it uses the pass's one verified fd (R6 fix 7); a log
            // folder elsewhere is verified once the same way
            let folder = self.log_file.parent().map(lossy).unwrap_or_default();
            let v = if folder == self.c.data {
                self.ensure_root()?;
                match self.root.as_ref().map(|(d, _)| d.try_clone()) {
                    Some(Ok(d)) => Ok(d),
                    Some(Err(e)) => Err(format!(
                        "refused: the data folder cannot be held ({})",
                        crate::error::os_class(&e)
                    )),
                    None => Err("refused: the data folder is not verified".to_string()),
                }
            } else {
                verify_folder(&folder)
                    .map(|(d, _)| d)
                    .map_err(|(shown, why)| format!("{why}: {}", bfs::log_path_bytes(&shown)))
            };
            self.log_sink = LogSink::Data(Some(v));
        }
        if let LogSink::Data(Some(Err(why))) = &self.log_sink {
            let why = why.clone();
            return Err(self.fail_pass(
                verb,
                rule,
                shown,
                nbytes,
                guard,
                extra,
                &format!("deletes.log folder {why}"),
            ));
        }
        let line = self.format_line(verb, rule, shown, nbytes, guard, extra, "");
        self.lines.push(line.clone());
        let name = self
            .log_file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let written = match &self.log_sink {
            LogSink::Path => bfs::append_line(&self.log_file, &line, LOG_MAX_BYTES),
            LogSink::Data(Some(Ok(d))) => d.append_line(&name, &line, LOG_MAX_BYTES),
            LogSink::Data(_) => Ok(()),
        };
        // a failed append is no rule failure: the line stays in `lines`; the first one goes to `errors` at once
        // (R6 fix 6: also when it is the cleanup list's KEEP line, after `all`)
        if let Err(e) = written
            && !self.log_failed
        {
            self.log_failed = true;
            let why = error_text(&JobError::os(&e, Some(&lossy(&self.log_file))));
            self.errors
                .push((Value::from("deletes.log"), format!("not written: {why}")));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn format_line(
        &self,
        verb: &str,
        rule: &str,
        shown: &str,
        nbytes: Option<u64>,
        guard: &str,
        extra: &str,
        note: &str,
    ) -> String {
        format!(
            "{} {verb} rule={rule} path={shown}{} guard={guard}{extra}{note} machine={} v={}",
            time::now_local(Some(self.now)),
            nbytes.map(|n| format!(" bytes={n}")).unwrap_or_default(),
            self.mid,
            SCHEMA_VERSION
        )
    }

    /// A refused data folder fails the pass (R6 fix 6, Python's raise): this line goes to `lines` only, with
    /// [`NOT_LOGGED`], never to any log file; the error is kept and returned by every later log call and by
    /// [`Run::all`], so the caller writes no state for this pass.
    #[allow(clippy::too_many_arguments)]
    fn fail_pass(
        &mut self,
        verb: &str,
        rule: &str,
        shown: &str,
        nbytes: Option<u64>,
        guard: &str,
        extra: &str,
        why: &str,
    ) -> JobError {
        let line = self.format_line(verb, rule, shown, nbytes, guard, extra, NOT_LOGGED);
        self.lines.push(line);
        let e = JobError::new(ROOT_REFUSED, why);
        self.root_refused = Some(e.clone());
        e
    }

    /// R6 fix 7: the data folder is verified ONCE per pass, at its start ([`Run::all`] calls this before any rule;
    /// the cleanup scan and the state writes come after `all`). A refusal fails the pass at once: one line in
    /// `lines` only ([`Run::fail_pass`], rule `-`), Err [`ROOT_REFUSED`]; the latch makes every later call fail too.
    /// (Python writes state for an empty pass even with a missing data folder; this port does not.)
    pub fn ensure_root(&mut self) -> Result<(), JobError> {
        if let Some(e) = &self.root_refused {
            return Err(e.clone());
        }
        if self.root.is_some() {
            return Ok(());
        }
        match verify_folder(&self.c.data) {
            Ok(x) => {
                self.root = Some(x);
                Ok(())
            }
            Err((shown, why)) => {
                let (at, what) = root_refusal(&shown, &why);
                Err(self.fail_pass("KEEP", "-", &at, None, &why, "", &what))
            }
        }
    }

    /// R7 item 1: the pass's one verified data folder ([`Run::ensure_root`]), handed over for the state writes
    /// after the pass (`state/cleanup-list.json`, `state/deletes-last.json`). A refused pass gives its error.
    pub fn take_root(&mut self) -> Result<Dir, JobError> {
        self.ensure_root()?;
        match self.root.take() {
            Some((d, _)) => Ok(d),
            None => Err(JobError::new(
                ROOT_REFUSED,
                "the data folder is not verified",
            )),
        }
    }

    fn keep(&mut self, rule: &str, p: &str, guard: &str) -> Result<(), JobError> {
        self.log("KEEP", rule, p, None, guard, "")
    }

    /// A KEEP line for a path held as bytes (a name that may not be UTF-8): each such byte is Python's `\udcXX`
    /// ([`bfs::log_path_bytes`]).
    fn keep_bytes(&mut self, rule: &str, p: &[u8], guard: &str) -> Result<(), JobError> {
        self.log_line("KEEP", rule, &bfs::log_path_bytes(p), None, guard, "")
    }

    /// `Run.refuse(rule, p, why)`: a folder or entry refused for a link: a KEEP line, and the path for LINK_SKIPPED.
    pub fn refuse(&mut self, rule: &str, p: &str, why: &str) -> Result<(), JobError> {
        self.keep(rule, p, why)?;
        if self.link_seen.insert(p.to_string()) {
            self.link_skipped.push(p.to_string());
        }
        Ok(())
    }

    // ---- facts

    /// `Run.live_tools()`: `pid:name` of each live tool run (not this process); `["ps failed"]` without a list.
    pub fn live_tools(&self) -> Result<Vec<String>, JobError> {
        live_list(self.out, (self.procs)(), &self.live_spec)
    }

    /// `Run.untouched(p, minutes)`: (true, bytes, None) when nothing under p changed within `minutes`; a forbidden
    /// name inside, an unreadable entry or a change counts as touched (the item stays), with the reason. The port
    /// also keeps a tree that holds a name that is not UTF-8 (R3b B2) or another file system (R3b S2).
    pub fn untouched(&self, p: &str, minutes: f64) -> (bool, u64, Option<String>) {
        use std::os::unix::fs::MetadataExt;
        let limit = self.now - minutes * 60.0;
        let ago = |t: f64| py::fmt_f((self.now - t) / 60.0, 0);
        let Ok(st) = std::fs::symlink_metadata(p) else {
            return (false, 0, Some("unreadable".into()));
        };
        if mtime(&st) > limit {
            return (
                false,
                0,
                Some(format!("changed {} min ago", ago(mtime(&st)))),
            );
        }
        if !st.is_dir() {
            return (true, st.size(), None);
        }
        let mut total: u64 = 0;
        let mut stack = vec![PathBuf::from(p)];
        while let Some(d) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else {
                return (false, 0, Some("unreadable folder".into()));
            };
            for e in rd {
                let Ok(e) = e else {
                    return (false, 0, Some("unreadable folder".into()));
                };
                let name = e.file_name();
                if let Some(f) = self
                    .c
                    .forbidden_parts
                    .iter()
                    .find(|f| f.as_bytes() == name.as_bytes())
                {
                    return (false, 0, Some(format!("holds a {f} folder (protected)")));
                }
                if name.to_str().is_none() {
                    return (false, 0, Some("holds a name that is not UTF-8".into()));
                }
                let Ok(est) = std::fs::symlink_metadata(e.path()) else {
                    return (false, 0, Some("unreadable entry".into()));
                };
                if est.dev() != st.dev() {
                    return (false, 0, Some("holds another file system".into()));
                }
                if mtime(&est) > limit {
                    return (
                        false,
                        0,
                        Some(format!("an entry changed {} min ago", ago(mtime(&est)))),
                    );
                }
                total = total.saturating_add(est.blocks().saturating_mul(512));
                if est.is_dir() {
                    stack.push(e.path());
                }
            }
        }
        (true, total, None)
    }

    /// `Run.held(p)`: None when no live process holds a file, a socket or its working folder under p; else the
    /// reason. A missing, failed or timed-out lsof counts as held. Err: output that is not UTF-8 (the Python's
    /// UnicodeDecodeError: the rule fails, and its files stay).
    pub fn held(&self, p: &str) -> Result<Option<String>, JobError> {
        let tv = self
            .s
            .get("deletes.lsof_timeout_s")
            .ok_or_else(|| JobError::key("deletes.lsof_timeout_s"))?
            .clone();
        let t = as_num(&tv)?;
        let Some(lsof) = self.out.lsof() else {
            return Ok(Some("lsof not available".into()));
        };
        let argv = vec![lsof.clone(), "-t".into(), "+D".into(), p.to_string()];
        let (rc, o, _) = match capture_text(&argv, t, &tv, &[]) {
            Ok(r) => r?,
            Err(why) => return Ok(Some(format!("lsof failed: {}", head(&why, 60)))),
        };
        let pids = py::split_ws(&o);
        if !pids.is_empty() {
            let first: Vec<&str> = pids.iter().take(5).copied().collect();
            return Ok(Some(format!("lsof=pids {}", first.join(","))));
        }
        if !matches!(rc, Some(0) | Some(1)) {
            return Ok(Some(format!("lsof rc={}", rc_text(rc))));
        }
        let argv = vec![lsof, "-U".into(), "-F".into(), "pn".into()];
        let (_, u, _) = match capture_text(&argv, t, &tv, &[]) {
            Ok(r) => r?,
            Err(why) => return Ok(Some(format!("lsof -U failed: {}", head(&why, 60)))),
        };
        let mut pid: Option<String> = None;
        let a = format!("{}/", realpath(p));
        let b = format!("{}/", p.trim_end_matches('/'));
        for line in mm_base::text::split_lines(&u) {
            if let Some(rest) = line.strip_prefix('p') {
                pid = Some(rest.to_string());
            } else if let Some(name) = line.strip_prefix('n')
                && (name.starts_with(&a) || name.starts_with(&b))
            {
                return Ok(Some(format!(
                    "unix socket of pid {}",
                    pid.as_deref().unwrap_or("None")
                )));
            }
        }
        Ok(None)
    }

    fn facts(
        &self,
        p: &str,
        minutes: f64,
        parents: &[String],
        needs_no_live_tools: bool,
    ) -> Result<Facts, JobError> {
        let mut f = GuardFacts {
            enabled: self.enabled,
            forbidden: forbidden(p, self.c),
            age_minutes: minutes,
            needs_no_live_tools,
            ..GuardFacts::default()
        };
        if f.forbidden {
            return Ok((f, 0));
        }
        let parent = dirname(p.trim_end_matches('/'));
        let rp = realpath(&parent);
        f.parent_ok = parents
            .iter()
            .filter(|x| !x.is_empty())
            .any(|x| realpath(x) == rp);
        f.symlink = islink(p);
        f.keep_file = pathx::exists(join(p, ".keep"));
        if !f.parent_ok || f.symlink || f.keep_file {
            return Ok((f, 0));
        }
        let (ok, nbytes, why) = self.untouched(p, minutes);
        f.untouched = Some((ok, why.unwrap_or_default()));
        if !ok {
            return Ok((f, 0));
        }
        f.held = self.held(p)?;
        if needs_no_live_tools && f.held.as_deref().is_none_or(str::is_empty) {
            f.live_tools = self.live_tools()?;
        }
        Ok((f, nbytes))
    }

    /// `Run.remove(rule, p, minutes, parents, needs_no_live_tools)`: the guard, and the delete when it passes again
    /// right before it. True when deleted (or, dry, when it would be). `at` is p's parent folder, held since before
    /// the find (R3b S1): the delete goes through it, and only while p's parent path still names it.
    pub fn remove(
        &mut self,
        rule: &str,
        p: &str,
        minutes: f64,
        parents: &[String],
        needs_no_live_tools: bool,
        at: &Dir,
    ) -> Result<bool, JobError> {
        let (f, nbytes) = self.facts(p, minutes, parents, needs_no_live_tools)?;
        let d = delete_guard(&f);
        if d.verb == "KEEP" {
            let why = f.untouched.as_ref().map(|(_, w)| w.as_str()).unwrap_or("");
            if why.starts_with("changed ") || why.starts_with("an entry changed ") {
                self.young_add(rule, &dirname(p.trim_end_matches('/')), minutes);
                return Ok(false);
            }
            self.keep(rule, p, &d.guard)?;
            return Ok(false);
        }
        if d.verb == "WOULD-DELETE" {
            self.would = self.would.saturating_add(nbytes);
            self.log("WOULD-DELETE", rule, p, Some(nbytes), &d.guard, "")?;
            return Ok(true);
        }
        let (f2, nbytes2) = self.facts(p, minutes, parents, needs_no_live_tools)?;
        let d2 = delete_guard(&f2);
        if d2.verb != "DELETE" {
            self.keep(rule, p, &format!("re-check: {}", d2.guard))?;
            return Ok(false);
        }
        let trimmed = p.trim_end_matches('/');
        if !at.is_at(&dirname(trimmed)) {
            self.keep(rule, p, "re-check: the folder changed after the find")?;
            return Ok(false);
        }
        if let Err(e) = held::remove_entry(at, basename(trimmed), p) {
            self.keep(rule, p, &tree_guard(&e))?;
            return Ok(false);
        }
        self.freed = self.freed.saturating_add(nbytes2);
        self.log("DELETE", rule, p, Some(nbytes2), &d2.guard, "")?;
        Ok(true)
    }

    fn young_add(&mut self, rule: &str, folder: &str, minutes: f64) {
        let v = self
            .young
            .entry((rule.to_string(), folder.to_string()))
            .or_default();
        match v.iter_mut().find(|(m, _)| *m == minutes) {
            Some(slot) => slot.1 = slot.1.saturating_add(1),
            None => v.push((minutes, 1)),
        }
    }

    // ---- rule types

    /// The own_files root (R6 fix 4): the data folder as one held fd and its verified real path, or the path to show
    /// (bytes) and the reason of the one KEEP line that refuses the whole rule. In this order:
    /// (a) open the configured folder once (O_DIRECTORY; a link on the way is followed, as Python's realpath does);
    /// (b) fstat that fd ([`Dir::open`]);
    /// (c) canonicalize the configured path: it must resolve, its bytes must be UTF-8 (this port holds the path as
    ///     text, so a lossy path could name a sibling), and the configured path must not hold U+FFFD (it may stand
    ///     for such a byte). No text compare: on case-insensitive APFS a path in another case is the same folder;
    /// (d) lstat the canonical path: not a link, and the same (st_dev, st_ino) as the fd.
    /// After that only the fd is used; the canonical path is the text of the log lines.
    ///
    /// R6 fix 7: the pass's one verified data folder ([`Run::ensure_root`]), held again for this rule and checked
    /// again against its fd (the canonical path must still name it); any refusal fails the pass, also for a rule
    /// without an id (shown as `?`).
    fn own_root(&mut self, r: &Map<String, Value>) -> Result<(Dir, String), JobError> {
        self.ensure_root()?;
        let id = r.get("id").map_or_else(|| "?".to_string(), id_text);
        let copy = match self.root.as_ref() {
            Some((d, text)) => d.try_clone().map(|d| (d, text.clone())),
            None => Err(std::io::Error::other("the data folder is not verified")),
        };
        let (dfd, data) = match copy {
            Ok(x) => x,
            Err(e) => {
                let at = bfs::log_path(&self.c.data);
                let why = format!(
                    "refused: the data folder cannot be held ({})",
                    crate::error::os_class(&e)
                );
                let what = format!("own_files root {why}: {at}");
                return Err(self.fail_pass("KEEP", &id, &at, None, &why, "", &what));
            }
        };
        let same = rustix::fs::lstat(data.as_str())
            .is_ok_and(|b| held::kind(&b) != FileType::Symlink && held::id_of(&b) == dfd.id);
        if !same {
            let at = bfs::log_path(&data);
            let why = "refused: the data folder changed while it was opened";
            let what = format!("own_files root {why}: {at}");
            return Err(self.fail_pass("KEEP", &id, &at, None, why, "", &what));
        }
        Ok((dfd, data))
    }

    /// `own_files`: the tool's own evidence slots and rotated logs (in the data folder), older than a setting's days.
    /// The data folder is opened ONCE and verified first ([`Run::own_root`]: its fd must be the folder its real path
    /// names, else the whole rule is refused with one KEEP line), and every check and delete is made through folder
    /// fds from it, never by path. Names
    /// must be plain relative parts ([`own_name_problem`]); a link part refuses its name; a value of the wrong type
    /// ([`own_files_shape`]) refuses all its names. Each refusal is one KEEP line; a refused slot_dir gives no slot
    /// candidates; a name that cannot be checked is one KEEP line and the other names still run.
    pub fn own_files(&mut self, r: &Map<String, Value>) -> Result<(), JobError> {
        let key = get_str(r, "age_days_setting", "deletes.evidence_keep_days")?;
        let days = as_num(self.s.get(key).ok_or_else(|| JobError::key(key))?)?;
        let shape = own_files_shape(r);
        // the root first: a refused data folder is exactly one KEEP line (R6 fix 4)
        // a refused root fails the pass: the line in memory only, no log file, no state (R6 fixes 6, 7)
        let (dfd, data) = self.own_root(r)?;
        for (_, why) in &shape {
            let id = id_text(need(r, "id")?);
            self.keep(&id, &data, &format!("refused: {why}"))?;
        }
        let has = |k: &str| shape.iter().any(|(sk, _)| *sk == k);
        let id = || -> Result<String, JobError> { Ok(id_text(need(r, "id")?)) };
        let mut cands: Vec<Vec<String>> = Vec::new();
        if !has("slot_dir") && !has("slot_pattern") {
            let name = r
                .get("slot_dir")
                .map_or("evidence", |v| v.as_str().unwrap_or(""));
            let mut bad = own_name_problem(&Value::from(name)).map(str::to_string);
            let mut sfd = None;
            if bad.is_none() {
                let parts: Vec<&str> = name.split('/').collect();
                match open_dir_at(&dfd, &parts, &data) {
                    Ok((d, why)) => {
                        sfd = d;
                        bad = why;
                    }
                    Err(e) => {
                        bad = Some(format!(
                            "cannot be checked ({})",
                            crate::error::os_class(&e)
                        ))
                    }
                }
            }
            if let Some(bad) = bad {
                self.keep(
                    &id()?,
                    &own_path(&data, &Value::from(name)),
                    &format!("refused: slot_dir {bad}"),
                )?;
            } else if let Some(sfd) = sfd {
                let pat = r
                    .get("slot_pattern")
                    .and_then(Value::as_str)
                    .unwrap_or("[0-9][0-9]");
                match sfd.names() {
                    Err(e) => self.keep(
                        &id()?,
                        &own_path(&data, &Value::from(name)),
                        &format!(
                            "refused: slot_dir cannot be listed ({})",
                            crate::error::os_class(&e)
                        ),
                    )?,
                    Ok(names) => {
                        // Python's names are surrogateescape str: sorted and matched by code point (a byte that is
                        // not UTF-8 is U+DC80 + byte); the bytes stay for the *at calls and the log text
                        let mut names: Vec<(Vec<u32>, Vec<u8>)> = names
                            .into_iter()
                            .map(|raw| (py::surrogateescape_points(&raw), raw))
                            .collect();
                        names.sort();
                        for (points, raw) in names {
                            if !fnmatchcase_points(&points, pat) {
                                continue;
                            }
                            let mut parts: Vec<String> =
                                name.split('/').map(str::to_string).collect();
                            let mut slot = join(&data, name).into_bytes();
                            if !slot.ends_with(b"/") {
                                slot.push(b'/');
                            }
                            slot.extend_from_slice(&raw);
                            let utf8 = String::from_utf8(raw.clone()).ok();
                            // each slot on its own: one that fails never ends the list
                            match sfd.stat_bytes(&raw) {
                                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {} // gone since the listing
                                Err(e) => self.keep_bytes(
                                    &id()?,
                                    &slot,
                                    &format!("refused: slot cannot be checked ({})", crate::error::os_class(&e)),
                                )?,
                                Ok(st) if held::kind(&st) == FileType::Symlink => {
                                    self.keep_bytes(&id()?, &slot, "refused: slot is a link")?;
                                }
                                Ok(st) if held::kind(&st) == FileType::Directory => match utf8 {
                                    Some(n) => {
                                        parts.push(n);
                                        cands.push(parts);
                                    }
                                    // never silent: this port never deletes a name that is not UTF-8
                                    None => self.keep_bytes(
                                        &id()?,
                                        &slot,
                                        "refused: slot name is not UTF-8 text (this port never deletes it)",
                                    )?,
                                },
                                Ok(_) => {}
                            }
                        }
                    }
                }
            }
        }
        let files: Vec<Value> = if has("files") {
            Vec::new()
        } else {
            match r.get("files") {
                Some(Value::Array(a)) => a.clone(),
                _ => Vec::new(),
            }
        };
        for n in &files {
            let mut bad = own_name_problem(n).map(str::to_string);
            if bad.is_none()
                && let Some(text) = n.as_str()
            {
                let parts: Vec<&str> = text.split('/').collect();
                let (dirs, leaf) = parts.split_at(parts.len().saturating_sub(1));
                let leaf = leaf.first().copied().unwrap_or("");
                match open_dir_at(&dfd, dirs, &data) {
                    Err(e) => {
                        bad = Some(format!(
                            "cannot be checked ({})",
                            crate::error::os_class(&e)
                        ))
                    }
                    Ok((None, why)) => bad = why,
                    Ok((Some(pfd), _)) => match pfd.stat(leaf) {
                        Ok(st) if held::kind(&st) == FileType::Symlink => {
                            bad = Some(format!(
                                "is a link inside the data folder: {}",
                                join(&data, text)
                            ));
                        }
                        Ok(_) => cands.push(parts.iter().map(|x| (*x).to_string()).collect()),
                        Err(e) if missing(&e) => {} // nothing there: nothing to delete
                        Err(e) => {
                            bad = Some(format!(
                                "cannot be checked ({})",
                                crate::error::os_class(&e)
                            ))
                        }
                    },
                }
            }
            if let Some(bad) = bad {
                self.keep(
                    &id()?,
                    &own_path(&data, n),
                    &format!("refused: files name {bad}"),
                )?;
            }
        }
        let guard = format!("pass: own file, age>{}d", py::fmt_g(days));
        for parts in cands {
            let p = join(&data, &parts.join("/"));
            let (ok, nbytes, why) = untouched_at(
                &dfd,
                &parts,
                self.now,
                days * 1440.0,
                &self.c.forbidden_parts,
                &data,
            );
            if !ok {
                self.keep(&id()?, &p, why.as_deref().unwrap_or(""))?;
                continue;
            }
            if !self.enabled {
                self.would = self.would.saturating_add(nbytes);
                self.log("WOULD-DELETE", &id()?, &p, Some(nbytes), &guard, "")?;
                continue;
            }
            match remove_at(&dfd, &parts, &data) {
                Ok(None) => {
                    self.freed = self.freed.saturating_add(nbytes);
                    self.log("DELETE", &id()?, &p, Some(nbytes), &guard, "")?;
                }
                Ok(Some(bad)) => self.keep(&id()?, &p, &format!("refused: {bad}"))?,
                Err(e) => self.keep(&id()?, &p, &tree_guard(&e))?,
            }
        }
        Ok(())
    }

    /// `folders`: top-level entries matching patterns directly inside the roots, untouched age_minutes, not held.
    pub fn folders(&mut self, r: &Map<String, Value>) -> Result<(), JobError> {
        let roots = need(r, "roots")?;
        let parents: Vec<String> = strs(roots)?.iter().map(|x| self.c.x(x)).collect();
        for root in &parents {
            let pats = strs(need(r, "patterns")?)?;
            // the root is held before it is listed (R3b S1); an unreadable root has no entries
            let Ok(at) = Dir::open(root) else {
                continue;
            };
            for (p, _) in children_at(
                &at,
                root,
                &pats,
                truthy_key(r, "dirs_only"),
                &self.c.forbidden_parts,
            ) {
                let id = id_text(need(r, "id")?);
                let age = as_num(need(r, "age_minutes")?)?;
                self.remove(&id, &p, age, &parents, truthy_key(r, "no_live_tools"), &at)?;
            }
        }
        Ok(())
    }

    /// `cache_entries`: entries of a content-addressed cache unused age_minutes; no live tool before and after the
    /// find.
    pub fn cache_entries(&mut self, r: &Map<String, Value>) -> Result<(), JobError> {
        if let Some((rule, text)) = &self.cache_entries_fault
            && r.get("id").and_then(Value::as_str) == Some(rule.as_str())
        {
            return Err(JobError::new("RuntimeError", text.clone()));
        }
        let c = self.c.xv(need(r, "cache")?)?;
        let id = || -> Result<String, JobError> { Ok(id_text(need(r, "id")?)) };
        if let Some(bad) = link_refusal(&c, None) {
            return self.refuse(&id()?, &c, &bad);
        }
        let marker_file = match r.get("marker_file") {
            Some(v) if py::truthy(v) => Some(as_str(v)?.to_string()),
            _ => None,
        };
        let marker_text = match r.get("marker_text") {
            Some(v) if py::truthy(v) => as_str(v)?.to_string(),
            _ => String::new(),
        };
        if !has_marker(self.out, &c, marker_file.as_deref(), &marker_text) {
            return Ok(());
        }
        if forbidden(&c, self.c) {
            return self.keep(&id()?, &c, "forbidden path (protected)");
        }
        let check = truthy_key(r, "no_live_tools");
        let live = if check {
            self.live_tools()?
        } else {
            Vec::new()
        };
        if !live.is_empty() {
            return self.keep(&id()?, &c, &format!("live_tools={}", first(&live, 3)));
        }
        let mut links = Vec::new();
        let age = as_num(need(r, "age_minutes")?)?;
        let rx = get_str(r, "entry_regex", "[0-9a-f]{2}")?;
        let (files, nbytes) = old_cache_entries(&c, age, self.now, rx, Some(&mut links))?;
        for p in &links {
            self.refuse(&id()?, p, "an entry folder that is a link")?;
        }
        let live = if check {
            self.live_tools()?
        } else {
            Vec::new()
        };
        if !live.is_empty() {
            return self.keep(
                &id()?,
                &c,
                &format!("live_tools after the find={}", first(&live, 3)),
            );
        }
        if files.is_empty() {
            return Ok(());
        }
        let guard = "pass: live_tools=none before and after";
        if !self.enabled {
            self.would = self.would.saturating_add(nbytes);
            let extra = format!(" entries={}", files.len());
            return self.log("WOULD-DELETE", &id()?, &c, Some(nbytes), guard, &extra);
        }
        if let Some(bad) = link_refusal(&c, None) {
            return self.refuse(&id()?, &c, &format!("re-check: {bad}"));
        }
        let mut links = Vec::new();
        let (n, b) = delete_entries(&files, Some(&mut links));
        for p in &links {
            self.refuse(&id()?, p, "re-check: a link (swapped after the find)")?;
        }
        self.freed = self.freed.saturating_add(b);
        self.log(
            "DELETE",
            &id()?,
            &c,
            Some(b),
            guard,
            &format!(" entries={n}"),
        )
    }

    /// `app_folders`: an app's build folders: one set only while the app is closed, one set any time; then the
    /// app's own command.
    pub fn app_folders(&mut self, r: &Map<String, Value>) -> Result<(), JobError> {
        let base = self.c.xv(need(r, "base")?)?;
        if !isdir(&base) {
            return Ok(());
        }
        let procs = (self.procs)();
        let id = || -> Result<String, JobError> { Ok(id_text(need(r, "id")?)) };
        let app_open = match &procs {
            None => true,
            Some(ps) if ps.is_empty() => false,
            Some(ps) => {
                let app = need(r, "app")?;
                ps.iter()
                    .any(|p| Value::String(basename(&p.comm).to_string()) == *app)
            }
        };
        if let Some(wc) = r.get("while_closed").filter(|v| py::truthy(v)) {
            let wc = as_obj(wc)?;
            let d = join(&base, need_str(wc, "dir")?);
            if app_open {
                let app = py::str_of(need(r, "app")?);
                let guard = if procs.is_some() {
                    format!("{app} is running: left alone")
                } else {
                    format!("ps failed: {app} may be running; left alone")
                };
                self.keep(&id()?, &d, &guard)?;
            } else if let Ok(at) = Dir::open(&d) {
                for (p, _) in children_at(&at, &d, &["*".into()], true, &[]) {
                    let age = as_num(need(wc, "age_minutes")?)?;
                    self.remove(&id()?, &p, age, std::slice::from_ref(&d), false, &at)?;
                }
            }
        }
        if let Some(at) = r.get("any_time").filter(|v| py::truthy(v)) {
            let at = as_obj(at)?;
            let pat = need_str(at, "dir_pattern")?.to_string();
            let held_base = Dir::open(&base);
            let sets = match &held_base {
                Ok(b) => children_at(b, &base, &[pat], true, &[]),
                Err(_) => Vec::new(),
            };
            for (ds, name) in sets {
                let Some(dsd) = held_base.as_ref().ok().and_then(|b| b.sub(&name).ok()) else {
                    continue;
                };
                for (p, _) in children_at(&dsd, &ds, &["*".into()], true, &[]) {
                    let age = as_num(need(at, "age_minutes")?)?;
                    self.remove(&id()?, &p, age, std::slice::from_ref(&ds), false, &dsd)?;
                }
            }
        }
        if let Some(cmd) = r.get("command").filter(|v| py::truthy(v)) {
            let Value::Array(_) = cmd else {
                return Err(JobError::type_error(
                    "an app's command must be a list of words",
                ));
            };
            let argv = strs(cmd)?;
            let text = shell_command(&argv);
            if !self.enabled {
                self.log(
                    "WOULD-RUN",
                    &id()?,
                    &text,
                    None,
                    "the app's own command",
                    "",
                )?;
            } else {
                let (rc, _) = self.out.run(&argv, 300.0, &[]);
                self.log(
                    "RAN",
                    &id()?,
                    &text,
                    None,
                    &format!("rc={}", rc_text(rc)),
                    "",
                )?;
            }
        }
        Ok(())
    }

    /// `command_per_dir`: a tool's own prune command for each folder (the tool's lock decides; a lock timeout
    /// skips it).
    pub fn command_per_dir(&mut self, r: &Map<String, Value>) -> Result<(), JobError> {
        for d in strs(need(r, "dirs")?)? {
            let d = self.c.x(&d);
            if !isdir(&d) {
                continue;
            }
            let id = || -> Result<String, JobError> { Ok(id_text(need(r, "id")?)) };
            if let Some(bad) = link_refusal(&d, None) {
                self.refuse(&id()?, &d, &bad)?;
                continue;
            }
            let argv: Vec<String> = strs(need(r, "argv")?)?
                .iter()
                .map(|x| x.replace("{dir}", &d))
                .collect();
            let Some(a0) = argv.first().cloned() else {
                return Err(JobError::new("IndexError", "list index out of range"));
            };
            let exe = pathx::which(&a0).unwrap_or_else(|| a0.clone());
            if !self.enabled {
                let guard = format!("{} (the tool's own lock)", shell_command(&argv));
                self.log("WOULD-RUN", &id()?, &d, None, &guard, "")?;
                continue;
            }
            let tv = r.get("timeout_s").cloned().unwrap_or(Value::from(120));
            let t = as_num(&tv)?;
            let mut env = Vec::new();
            if let Some(e) = r.get("env") {
                for (k, v) in as_obj(e)? {
                    env.push((k.clone(), as_str(v)?.to_string()));
                }
            }
            let mut full = vec![exe];
            full.extend(argv.iter().skip(1).cloned());
            let (rc, tail) = match capture_text(&full, t, &tv, &env) {
                Ok(r) => {
                    let (rc, o, e) = r?;
                    let both = format!("{o}{e}");
                    let lines = pathx::splitlines(py::strip(&both, None));
                    (
                        rc,
                        lines.last().map(|l| (*l).to_string()).unwrap_or_default(),
                    )
                }
                Err(why) => (None, head(&why, 80).to_string()),
            };
            if rc == Some(0) {
                self.log(
                    "RAN",
                    &id()?,
                    &d,
                    None,
                    &format!("{a0}: {}", head(&tail, 120)),
                    "",
                )?;
            } else {
                let guard = format!(
                    "skipped, in use or failed (rc={}): {}",
                    rc_text(rc),
                    head(&tail, 120)
                );
                self.keep(&id()?, &d, &guard)?;
            }
        }
        Ok(())
    }

    /// `note`: one NOTE line.
    pub fn note(&mut self, r: &Map<String, Value>) -> Result<(), JobError> {
        let id = id_text(need(r, "id")?);
        let p = r.get("path").map_or_else(|| "-".to_string(), py::str_of);
        let note = r.get("note").map_or_else(String::new, py::str_of);
        self.log("NOTE", &id, &p, None, &note, "")
    }

    /// `trim`: nothing here (the supervisor's guarded trim runs in its own exclusive queue call).
    pub fn trim(&mut self, _r: &Map<String, Value>) -> Result<(), JobError> {
        Ok(())
    }

    fn rule(&mut self, r: &Map<String, Value>) -> Result<(), JobError> {
        let t = need(r, "type")?;
        let Value::String(t) = t else {
            return Err(JobError::type_error(format!(
                "attribute name must be string, not '{}'",
                type_name(t)
            )));
        };
        match t.as_str() {
            "own_files" => self.own_files(r),
            "folders" => self.folders(r),
            "cache_entries" => self.cache_entries(r),
            "app_folders" => self.app_folders(r),
            "command_per_dir" => self.command_per_dir(r),
            "note" => self.note(r),
            "trim" => self.trim(r),
            other => Err(JobError::new(
                "AttributeError",
                format!("'Run' object has no attribute {}", py::repr_str(other)),
            )),
        }
    }

    /// `Run.all(ids)`: every rule (or those with the given ids); one failing rule never stops the others. Then one
    /// summary line per (rule, folder, minutes) of young items. Returns the lines written.
    pub fn all(&mut self, ids: Option<&[Value]>) -> Result<&[String], JobError> {
        // R6 fix 7: a refused Run runs no rule; the data folder is verified once, before every rule
        self.ensure_root()?;
        let rules: Vec<Value> = match self.c.cfg.get("rules") {
            Some(Value::Array(a)) => a.clone(),
            None => Vec::new(),
            Some(other) => {
                return Err(JobError::type_error(format!(
                    "'{}' object is not iterable",
                    type_name(other)
                )));
            }
        };
        for rv in &rules {
            let r = as_obj(rv)?;
            if let Some(ids) = ids
                && !ids.contains(need(r, "id")?)
            {
                continue;
            }
            if let Err(e) = self.rule(r) {
                if let Some(e) = &self.root_refused {
                    // a refused data folder ends the pass (Python's raise): no "rule failed" line, no more rules
                    return Err(e.clone());
                }
                let why = error_text(&e);
                let rid = r.get("id").cloned().unwrap_or(Value::from("?"));
                self.errors.push((rid.clone(), why.clone()));
                self.keep(&id_text(&rid), "-", &format!("rule failed: {why}"))?;
            }
        }
        let young = std::mem::take(&mut self.young);
        for ((rule, folder), mut by_min) in young {
            by_min.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (minutes, n) in by_min {
                let guard = format!(
                    "young: {n} entries changed within {} min",
                    py::fmt_g(minutes)
                );
                self.keep(&rule, &folder, &guard)?;
            }
        }
        Ok(&self.lines)
    }
}

/// The live tool runs of a process list as `pid:name` (not this process); `["ps failed"]` without a list
/// (`Run.live_tools`, `cachetrim.live`).
pub fn live_list(
    out: &dyn Outside,
    procs: Option<Vec<Proc>>,
    spec: &Map<String, Value>,
) -> Result<Vec<String>, JobError> {
    // a malformed spec is an error before any answer, also without a process list (R4 B1)
    crate::outside::live_spec(spec)?;
    let Some(procs) = procs else {
        return Ok(vec!["ps failed".into()]);
    };
    let me = out.getpid();
    Ok(out
        .live_named(&procs, spec)?
        .iter()
        .filter(|p| p.pid != me)
        .map(|p| format!("{}:{}", p.pid, basename(&p.comm)))
        .collect())
}

fn first(v: &[String], n: usize) -> String {
    v.iter().take(n).cloned().collect::<Vec<_>>().join(",")
}

fn rc_text(rc: Option<i32>) -> String {
    rc.map_or_else(|| "None".to_string(), |r| r.to_string())
}

/// Python `str(TimeoutExpired)`: `Command '[...]' timed out after <t> seconds`.
fn timeout_text(argv: &[String], t: &Value) -> String {
    let words: Vec<String> = argv.iter().map(|a| py::repr_str(a)).collect();
    format!(
        "Command '[{}]' timed out after {} seconds",
        words.join(", "),
        py::str_of(t)
    )
}

/// Python `bytes.decode()` for subprocess text: UTF-8 or the UnicodeDecodeError.
fn decode(b: &[u8]) -> Result<String, JobError> {
    match std::str::from_utf8(b) {
        Ok(s) => Ok(universal_newlines(s)),
        Err(e) => {
            let pos = e.valid_up_to();
            let byte = b.get(pos).copied().unwrap_or(0);
            let msg = match e.error_len() {
                None => format!(
                    "'utf-8' codec can't decode bytes in position {}-{}: unexpected end of data",
                    pos,
                    b.len().saturating_sub(1)
                ),
                Some(_)
                    if (0x80..=0xbf).contains(&byte)
                        || byte >= 0xf5
                        || byte == 0xc0
                        || byte == 0xc1 =>
                {
                    format!(
                        "'utf-8' codec can't decode byte 0x{byte:02x} in position {pos}: invalid start byte"
                    )
                }
                Some(_) => format!(
                    "'utf-8' codec can't decode byte 0x{byte:02x} in position {pos}: invalid continuation byte"
                ),
            };
            Err(JobError::new("UnicodeDecodeError", msg))
        }
    }
}

type Decoded = Result<(Option<i32>, String, String), JobError>;

/// Python `subprocess.run(argv, capture_output=True, text=True, timeout=t, env=...)`: Ok(the decoded result, or
/// the UnicodeDecodeError), or Err(`str(e)` of the OSError or TimeoutExpired).
fn capture_text(
    argv: &[String],
    t: f64,
    tv: &Value,
    env: &[(String, String)],
) -> Result<Decoded, String> {
    // mm-read's runner (R4 B4): one deadline over the exit and both pipes, so a descendant that keeps a pipe open
    // is a time out, as in Python; no reader thread outlives the call
    match mm_read::run_capture_env(argv, t, None, None, env) {
        mm_read::Captured::Done { rc, stdout, stderr } => {
            Ok(decode(&stdout).and_then(|o| Ok((Some(rc), o, decode(&stderr)?))))
        }
        mm_read::Captured::Timeout => Err(timeout_text(argv, tv)),
        mm_read::Captured::Spawn(e) => Err(py::oserror_text(&e, argv.first().map(String::as_str))),
    }
}

// ------------------------------------------------------------------------------------------------ cache helpers

/// `mmdelete.has_marker(c, marker_file, marker_text)`: the cache's marker file holds the marker text. The marker is
/// read without following a link and without waiting, a regular file only, at most FILE_READ_MAX bytes, invalid
/// UTF-8 replaced. No marker file named: c is a folder.
pub fn has_marker(
    out: &dyn Outside,
    c: &str,
    marker_file: Option<&str>,
    marker_text: &str,
) -> bool {
    let Some(mf) = marker_file.filter(|m| !m.is_empty()) else {
        return isdir(c);
    };
    match out.read_regular(Path::new(&join(c, mf)), FILE_READ_MAX) {
        Some(data) => String::from_utf8_lossy(&data).contains(marker_text),
        None => false,
    }
}

/// What [`old_cache_entries`] found: the cache folder held since before the find, and each old file with the
/// (device, inode) of its entry folder and of itself, so that [`delete_entries`] removes exactly those objects.
#[derive(Debug, Default)]
pub struct CacheFind {
    /// The cache folder's path text and its held descriptor (None: nothing was found).
    root: Option<(String, Dir)>,
    /// `<cache>/<entry>/<name>` of each old regular file, in the find's order.
    pub files: Vec<PathBuf>,
    /// For each file: entry name, entry folder id, file name, file id.
    bound: Vec<(String, Id, String, Id)>,
}

impl CacheFind {
    /// The number of old files found.
    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// True when nothing was found.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

/// `mmdelete.old_cache_entries(c, minutes, now, entry_regex, links)`: regular files `c/<entry>/*` unused for
/// `minutes` (the build tool marks use in the mtime), and their bytes. An entry folder that is a link is never
/// entered; its path goes to `links`. Err: the cache or an entry folder cannot be listed, or a bad regex.
/// The port holds the cache folder (opened without following a link) before it lists it, opens each entry folder
/// relative to it without following a link, skips an entry folder on another file system (R3b S1, S2), and never
/// lists a name that is not UTF-8 (R3b B2).
pub fn old_cache_entries(
    c: &str,
    minutes: f64,
    now: f64,
    entry_regex: &str,
    mut links: Option<&mut Vec<String>>,
) -> Result<(CacheFind, u64), JobError> {
    let limit = now - minutes * 60.0;
    // re.fullmatch(entry_regex, d)
    let rx = Regex::new(&format!(r"\A(?:{entry_regex})\z"))
        .map_err(|e| JobError::new("PatternError", e.to_string()))?;
    let root = Dir::open_nofollow(c).map_err(|e| JobError::os(&e, Some(c)))?;
    let names = root.names().map_err(|e| JobError::os(&e, Some(c)))?;
    let mut found = CacheFind::default();
    let mut total: u64 = 0;
    for raw in names {
        let Ok(d) = String::from_utf8(raw) else {
            continue;
        };
        if !rx.is_match(&d) {
            continue;
        }
        let dp = join(c, &d);
        let Ok(dst) = root.stat(&d) else {
            continue;
        };
        match held::kind(&dst) {
            FileType::Symlink => {
                if let Some(l) = links.as_deref_mut() {
                    l.push(dp);
                }
                continue;
            }
            FileType::Directory => {}
            _ => continue,
        }
        if held::id_of(&dst).0 != root.id.0 {
            continue;
        }
        let entry = root.sub(&d).map_err(|e| JobError::os(&e, Some(&dp)))?;
        if entry.id != held::id_of(&dst) {
            continue;
        }
        for raw in entry.names().map_err(|e| JobError::os(&e, Some(&dp)))? {
            let Ok(n) = String::from_utf8(raw) else {
                continue;
            };
            let Ok(st) = entry.stat(&n) else {
                continue;
            };
            if held::kind(&st) == FileType::RegularFile && held::mtime_of(&st) < limit {
                found.files.push(PathBuf::from(join(&dp, &n)));
                found.bound.push((d.clone(), entry.id, n, held::id_of(&st)));
                total = total.saturating_add(u64::try_from(st.st_size).unwrap_or(0));
            }
        }
    }
    found.root = Some((c.to_string(), root));
    Ok((found, total))
}

/// One entry folder of a find: its id and its (file name, file id) pairs.
type Group<'a> = (Id, Vec<(&'a str, Id)>);

/// `mmdelete.delete_entries(files, links)`: remove the files that old_cache_entries found, through the held cache
/// folder and entry folders opened without following a link: a cache or entry folder swapped for a link after the
/// find is never entered (its path goes to `links`), a folder or file that is no longer the object found is left,
/// and only regular files go. Returns (count, bytes).
pub fn delete_entries(found: &CacheFind, mut links: Option<&mut Vec<String>>) -> (u64, u64) {
    let (mut n, mut b) = (0u64, 0u64);
    let Some((cache, root)) = &found.root else {
        return (0, 0);
    };
    if found.bound.is_empty() {
        return (0, 0);
    }
    // the cache path must still be the folder held since the find (a link put there is reported)
    match rustix::fs::lstat(cache.as_str()) {
        Ok(st) if held::kind(&st) == FileType::Symlink => {
            if let Some(l) = links.as_deref_mut() {
                l.push(cache.clone());
            }
            return (0, 0);
        }
        Ok(st) if held::id_of(&st) == root.id => {}
        _ => return (0, 0),
    }
    let mut groups: BTreeMap<&str, Group<'_>> = BTreeMap::new();
    for (entry, eid, name, fid) in &found.bound {
        groups
            .entry(entry.as_str())
            .or_insert_with(|| (*eid, Vec::new()))
            .1
            .push((name.as_str(), *fid));
    }
    for (entry, (eid, names)) in groups {
        let dir = match root.sub(entry) {
            Ok(d) => d,
            Err(_) => {
                let is_link = root
                    .stat(entry)
                    .is_ok_and(|st| held::kind(&st) == FileType::Symlink);
                if is_link && let Some(l) = links.as_deref_mut() {
                    l.push(join(cache, entry));
                }
                continue;
            }
        };
        if dir.id != eid {
            continue;
        }
        for (name, fid) in names {
            let Ok(st) = dir.stat(name) else {
                continue;
            };
            if held::kind(&st) != FileType::RegularFile || held::id_of(&st) != fid {
                continue;
            }
            if dir.unlink(name, false).is_ok() {
                n = n.saturating_add(1);
                b = b.saturating_add(u64::try_from(st.st_size).unwrap_or(0));
            }
        }
    }
    (n, b)
}

// ------------------------------------------------------------------------------------------------ the cleanup list

// ------------------------------------------------------------------------------------------------ own_files

/// `mmdelete.own_name_problem(name)`: why an own_files name (slot_dir, a `files` name) is refused before any file is
/// looked at, or None, as words that follow "files name". A name must be a non-empty text with no NUL, relative, and
/// made of plain parts: no `..` part (even one that stays inside), no `.` or empty part ("state/decisions.log.1" is
/// fine). The parts are used as written, never normalized. `mm check` shows the same problems (E_PROFILE).
pub fn own_name_problem(name: &Value) -> Option<&'static str> {
    let Value::String(name) = name else {
        return Some("is not a text name");
    };
    if name.is_empty() {
        return Some("is an empty name");
    }
    if name.contains('\0') {
        return Some("has a NUL character");
    }
    if name.starts_with('/') {
        return Some("is an absolute name");
    }
    let parts: Vec<&str> = name.split('/').collect();
    if parts.contains(&"..") {
        return Some("has a .. part");
    }
    if parts.iter().any(|x| x.is_empty() || *x == ".") {
        return Some("has a . or empty part");
    }
    None
}

/// A trusted folder opened and verified as [`Run::own_root`] describes (the own_files root, the default
/// deletes.log folder): the fd and its canonical path, or the path to show and the refusal.
/// The path shown (log form) and the error text of a refused data folder ([`Run::ensure_root`]).
fn root_refusal(shown: &[u8], why: &str) -> (String, String) {
    let at = bfs::log_path_bytes(shown);
    let what = format!("data folder {why}: {at}");
    (at, what)
}

/// R7 item 1: the data folder (`Ctx.data` of `Ctx::new(.., None)`) verified exactly as [`Run::ensure_root`] does,
/// for a caller that holds no pass's fd (a test fake of the pass). A refusal is Err [`ROOT_REFUSED`] with the same
/// text.
pub fn verify_data_folder() -> Result<Dir, JobError> {
    let data = lossy(&paths::data_dir()?);
    match verify_folder(&data) {
        Ok((d, _)) => Ok(d),
        Err((shown, why)) => Err(JobError::new(ROOT_REFUSED, root_refusal(&shown, &why).1)),
    }
}

fn verify_folder(configured: &str) -> Result<(Dir, String), (Vec<u8>, String)> {
    // the path shown before the real path is known: Python's realpath text of the configured path
    let shown = || realpath(configured).into_bytes();
    let class = |e: &std::io::Error| crate::error::os_class(e);
    // a folder swapped BEFORE this open is the accepted residual risk (live-risks Addendum 4; Python has the same gap)
    let dfd = Dir::open(configured).map_err(|e| {
        (
            shown(),
            format!(
                "refused: the data folder cannot be opened without following a link ({})",
                class(&e)
            ),
        )
    })?;
    let real = std::fs::canonicalize(configured).map_err(|e| {
        (
            shown(),
            format!(
                "refused: the data folder's real path cannot be resolved ({})",
                class(&e)
            ),
        )
    })?;
    let bytes = real.as_os_str().as_bytes().to_vec();
    let Ok(text) = String::from_utf8(bytes.clone()) else {
        return Err((
            bytes,
            "refused: the data folder's real path is not UTF-8 text (this port never acts on it)"
                .to_string(),
        ));
    };
    if configured.contains('\u{FFFD}') {
        return Err((
            bytes,
            "refused: the data folder's path holds U+FFFD (it may stand for a byte that is not UTF-8)"
                .to_string(),
        ));
    }
    let same = rustix::fs::lstat(real.as_path())
        .is_ok_and(|b| held::kind(&b) != FileType::Symlink && held::id_of(&b) == dfd.id);
    if !same {
        return Err((
            bytes,
            "refused: the data folder changed while it was opened".to_string(),
        ));
    }
    // R7 R2-1: the folder carries the configured path it was verified at, for the texts that come after
    Ok((dfd.with_label(configured), text))
}

/// `mmdelete.own_files_shape(r)`: (key, problem) for an own_files rule's values of the wrong type, sorted by key:
/// `files` not a list, `slot_dir` not a text, `slot_pattern` not a text. `mm check` shows them too.
pub fn own_files_shape(r: &Map<String, Value>) -> Vec<(&'static str, &'static str)> {
    let mut out = Vec::new();
    if r.get("files").is_some_and(|v| !v.is_array()) {
        out.push(("files", "files is not a list of names"));
    }
    if r.get("slot_dir").is_some_and(|v| !v.is_string()) {
        out.push(("slot_dir", "slot_dir is not a name"));
    }
    if r.get("slot_pattern").is_some_and(|v| !v.is_string()) {
        out.push(("slot_pattern", "slot_pattern is not a text pattern"));
    }
    out
}

/// `Run._own_path(data, name)`: the path a refused own_files name shows in its KEEP line (the data folder for a name
/// that is not a text; a NUL shown as `?`).
fn own_path(data: &str, name: &Value) -> String {
    let Value::String(name) = name else {
        return data.to_string();
    };
    let name = name.replace('\0', "?");
    if name.starts_with('/') {
        name
    } else {
        join(data, &name)
    }
}

/// An error that means "nothing there" (Python's FileNotFoundError or NotADirectoryError).
fn missing(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

/// `mmdelete.open_dir_at(dfd, parts, show)`: the folder parts[0]/parts[1]/... below the held folder `dfd`, each
/// part checked with lstat at its parent and opened without following a link. `(Some(folder), None)`; `(None,
/// Some(why))` for a part that is a link ("is a link inside the data folder: <show>/<part path>"); `(None, None)`
/// when a part is missing or not a folder (nothing there). Other errors go to the caller.
fn open_dir_at(
    dfd: &Dir,
    parts: &[&str],
    show: &str,
) -> std::io::Result<(Option<Dir>, Option<String>)> {
    let mut fd = dfd.walk("")?;
    let mut done: Vec<&str> = Vec::new();
    for part in parts {
        let st = match fd.stat(part) {
            Ok(st) => st,
            Err(e) if missing(&e) => return Ok((None, None)),
            Err(e) => return Err(e),
        };
        done.push(part);
        if held::kind(&st) == FileType::Symlink {
            return Ok((
                None,
                Some(format!(
                    "is a link inside the data folder: {}",
                    join(show, &done.join("/"))
                )),
            ));
        }
        if held::kind(&st) != FileType::Directory {
            return Ok((None, None));
        }
        fd = fd.sub(part)?;
    }
    Ok((Some(fd), None))
}

/// One reason a folder candidate counts as touched (Python's `_Touched`).
enum Touched {
    Why(String),
    Unreadable,
}

/// `mmdelete.untouched_at(dfd, parts, now, minutes, forbidden_parts, show)`: Run.untouched for parts below the data
/// folder fd, read through folder fds only (never by path): (true, bytes, None) when nothing under it changed within
/// `minutes`; a link, a forbidden folder inside or an unreadable entry counts as touched. A link anywhere inside a
/// folder refuses the folder ("refused: holds a link: <path>"): a recursive delete would remove the link with it. A
/// name that is not UTF-8 inside it refuses it too (the port never deletes such a name).
fn untouched_at(
    dfd: &Dir,
    parts: &[String],
    now: f64,
    minutes: f64,
    forbidden: &[String],
    show: &str,
) -> (bool, u64, Option<String>) {
    let limit = now - minutes * 60.0;
    let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    let (dirs, leaf) = refs.split_at(refs.len().saturating_sub(1));
    let leaf = leaf.first().copied().unwrap_or("");
    let pfd = match open_dir_at(dfd, dirs, show) {
        Ok((Some(d), _)) => d,
        Ok((None, why)) => return (false, 0, Some(why.unwrap_or_else(|| "gone".into()))),
        Err(_) => return (false, 0, Some("unreadable".into())),
    };
    let Ok(st) = pfd.stat(leaf) else {
        return (false, 0, Some("unreadable".into()));
    };
    if held::kind(&st) == FileType::Symlink {
        return (false, 0, Some("a link".into()));
    }
    let m = held::mtime_of(&st);
    if m > limit {
        return (
            false,
            0,
            Some(format!(
                "changed {} min ago",
                py::fmt_f((now - m) / 60.0, 0)
            )),
        );
    }
    if held::kind(&st) != FileType::Directory {
        return (true, u64::try_from(st.st_size).unwrap_or(0), None);
    }
    fn walk(
        d: &Dir,
        where_: &str,
        depth: usize,
        limit: f64,
        now: f64,
        forbidden: &[String],
    ) -> Result<u64, Touched> {
        if depth > held::MAX_DEPTH {
            return Err(Touched::Unreadable); // Python's RecursionError
        }
        let mut total: u64 = 0;
        for raw in d.names().map_err(|_| Touched::Unreadable)? {
            let Ok(name) = String::from_utf8(raw) else {
                return Err(Touched::Why(format!(
                    "refused: holds a name that is not UTF-8 (in {where_})"
                )));
            };
            if forbidden.contains(&name) {
                return Err(Touched::Why(format!("holds a {name} folder (protected)")));
            }
            let est = d.stat(&name).map_err(|_| Touched::Unreadable)?;
            if held::kind(&est) == FileType::Symlink {
                return Err(Touched::Why(format!(
                    "refused: holds a link: {}",
                    join(where_, &name)
                )));
            }
            let m = held::mtime_of(&est);
            if m > limit {
                return Err(Touched::Why(format!(
                    "an entry changed {} min ago",
                    py::fmt_f((now - m) / 60.0, 0)
                )));
            }
            total = total.saturating_add(
                u64::try_from(est.st_blocks)
                    .unwrap_or(0)
                    .saturating_mul(512),
            );
            if held::kind(&est) == FileType::Directory {
                let sub = d.sub(&name).map_err(|_| Touched::Unreadable)?;
                total = total.saturating_add(walk(
                    &sub,
                    &join(where_, &name),
                    depth.saturating_add(1),
                    limit,
                    now,
                    forbidden,
                )?);
            }
        }
        Ok(total)
    }
    let Ok(top) = pfd.sub(leaf) else {
        return (false, 0, Some("unreadable".into()));
    };
    match walk(
        &top,
        &join(show, &parts.join("/")),
        0,
        limit,
        now,
        forbidden,
    ) {
        Ok(n) => (true, n, None),
        Err(Touched::Why(w)) => (false, 0, Some(w)),
        Err(Touched::Unreadable) => (false, 0, Some("unreadable entry".into())),
    }
}

/// `mmdelete.remove_at(dfd, parts, show)`: delete parts[-1] below the data folder fd through folder fds (the parts
/// are walked again, so a part swapped for a link after the checks is refused): lstat at its folder, then unlink
/// there (a folder: `held::remove_entry`, which never follows a link). Ok(None) when deleted, Ok(Some(why)) when
/// refused, Err for a file system error (a KEEP "delete failed" line).
fn remove_at(dfd: &Dir, parts: &[String], show: &str) -> Result<Option<String>, held::TreeError> {
    let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    let (dirs, leaf) = refs.split_at(refs.len().saturating_sub(1));
    let leaf = leaf.first().copied().unwrap_or("");
    let p = join(show, &parts.join("/"));
    let fd = match open_dir_at(dfd, dirs, show) {
        Ok((Some(d), _)) => d,
        Ok((None, why)) => {
            return Ok(Some(
                why.unwrap_or_else(|| "a folder part is gone (re-check)".into()),
            ));
        }
        Err(e) => return Err(held::TreeError::Os(e, p)),
    };
    // Python's error names the syscall's relative name (the leaf), as its os.stat, unlink and rmtree with dir_fd
    // do; the KEEP line's path= keeps the full path
    let st = fd
        .stat(leaf)
        .map_err(|e| held::TreeError::Os(e, leaf.to_string()))?;
    if held::kind(&st) == FileType::Symlink {
        return Ok(Some(format!(
            "is a link inside the data folder: {p} (swapped in after the checks)"
        )));
    }
    match held::remove_entry(&fd, leaf, leaf) {
        Ok(()) => Ok(None),
        Err(held::TreeError::Refused(w)) => Ok(Some(w)),
        Err(e) => Err(e),
    }
}

/// The KEEP guard of a delete that did not happen: a refusal (`re-check: <why>`), or Python's
/// `delete failed: <OSError text, 80 chars>`.
fn tree_guard(e: &held::TreeError) -> String {
    match e {
        held::TreeError::Refused(w) => format!("re-check: {w}"),
        held::TreeError::Os(..) => format!("delete failed: {}", head(&e.text(), 80)),
    }
}

/// `mmdelete.du_bytes(p)`: `nice -n 19 du -sk p` in bytes, or None.
pub fn du_bytes(out: &dyn Outside, p: &str) -> Option<i64> {
    let argv: Vec<String> = ["/usr/bin/nice", "-n", "19", "/usr/bin/du", "-sk", p]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let (rc, o) = out.run(&argv, 300.0, &[]);
    if rc != Some(0) {
        return None;
    }
    py::split_ws(&o)
        .first()
        .and_then(|w| py::parse_int(w))
        .and_then(|k| k.checked_mul(1024))
}

/// git's empty tree (an unknown value also means empty).
pub const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Rule 46: every git call of the cleanup list writes no optional lock and runs no fsmonitor and no hook, and reads
/// the attributes from the empty tree (no filter driver from an agent-written config runs).
pub const GIT_GUARDS: [&str; 7] = [
    "--no-optional-locks",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "attr.tree=4b825dc642cb6eb9a060e54bf8d69288fbee4904",
];

/// Bytes read from a `.git` or `gitdir` file.
pub const PATH_FILE_MAX: usize = 4096;

/// `mmdelete.git(args, cwd, timeout, tree)`: git in `cwd` with GIT_GUARDS. `tree`: (git folder, common folder) of
/// a checked worktree: git takes both from here and never reads the tree's `.git` file.
pub fn git(
    out: &dyn Outside,
    args: &[String],
    cwd: &str,
    timeout: f64,
    tree: Option<(&str, &str)>,
) -> (Option<i32>, String) {
    let mut argv: Vec<String> = vec!["/usr/bin/git".into()];
    argv.extend(GIT_GUARDS.iter().map(|s| (*s).to_string()));
    let mut env = Vec::new();
    if let Some((gitdir, common)) = tree {
        argv.push(format!("--git-dir={gitdir}"));
        argv.push(format!("--work-tree={cwd}"));
        env.push(("GIT_COMMON_DIR".to_string(), common.to_string()));
    }
    argv.push("-C".into());
    argv.push(cwd.into());
    argv.extend(args.iter().cloned());
    out.run(&argv, timeout, &env)
}

/// `mmdelete.read_path_file(p)`: the text of a small regular file, opened without following a link and without
/// waiting; None when it is not a regular file, cannot be read, or (Rust) is not UTF-8.
pub fn read_path_file(p: &str) -> Option<String> {
    use std::io::Read;
    let fd = rustix::fs::open(
        p,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    let st = rustix::fs::fstat(&fd).ok()?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return None;
    }
    let mut f = std::fs::File::from(fd);
    let mut buf = vec![0u8; PATH_FILE_MAX + 1];
    let n = f.read(&mut buf).ok()?;
    buf.truncate(n);
    String::from_utf8(buf).ok()
}

/// The worktrees git lists for a repository (rule 46).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Listed {
    pub trees: BTreeSet<String>,
    /// tree -> the git folders under the common folder whose `gitdir` file names that tree's `.git`.
    pub gitdirs: BTreeMap<String, BTreeSet<String>>,
    pub common: Option<String>,
}

/// `mmdelete.listed_worktrees(repo)`. Empty when git fails.
pub fn listed_worktrees(out: &dyn Outside, repo: &str) -> Listed {
    let a = |v: &[&str]| v.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
    let (rc, common) = git(
        out,
        &a(&["rev-parse", "--path-format=absolute", "--git-common-dir"]),
        repo,
        60.0,
        None,
    );
    let common = if rc == Some(0) {
        common.trim_end_matches('\n').to_string()
    } else {
        String::new()
    };
    if common.is_empty() {
        return Listed::default();
    }
    let (rc, o) = git(
        out,
        &a(&["worktree", "list", "--porcelain", "-z"]),
        repo,
        60.0,
        None,
    );
    if rc != Some(0) {
        return Listed::default();
    }
    let trees: BTreeSet<String> = o
        .split('\0')
        .filter_map(|w| w.strip_prefix("worktree "))
        .map(str::to_string)
        .collect();
    let mut gitdirs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let admin = join(&common, "worktrees");
    for n in listdir(&admin).unwrap_or_default() {
        let text = read_path_file(&join(&join(&admin, &n), "gitdir"));
        let gd = text
            .as_deref()
            .map(|t| t.trim_end_matches('\n'))
            .unwrap_or("");
        if isabs(gd) && basename(gd) == ".git" && trees.contains(&dirname(gd)) {
            gitdirs
                .entry(dirname(gd))
                .or_default()
                .insert(join(&admin, &n));
        }
    }
    Listed {
        trees,
        gitdirs,
        common: Some(common),
    }
}

/// `mmdelete.gitfile_check(tree, gitdirs)`: Ok(git folder) when the tree's `.git` is a regular file reading exactly
/// `gitdir: <one of its listed git folders>` (one ending newline allowed); else Err(the reason).
pub fn gitfile_check(tree: &str, gitdirs: &BTreeSet<String>) -> Result<String, String> {
    let g = join(tree, ".git");
    let Ok(m) = std::fs::symlink_metadata(&g) else {
        return Err("no .git".into());
    };
    let ft = m.file_type();
    if !ft.is_file() {
        let kind = if ft.is_symlink() {
            "a link"
        } else if ft.is_dir() {
            "a folder"
        } else {
            "not a file"
        };
        return Err(format!(".git is {kind}, not a regular file"));
    }
    let text = read_path_file(&g);
    for d in gitdirs {
        if let Some(t) = &text
            && (*t == format!("gitdir: {d}\n") || *t == format!("gitdir: {d}"))
        {
            return Ok(d.clone());
        }
    }
    Err(".git does not read exactly its listed gitdir".into())
}

/// `mmdelete.untouched_simple(p, minutes, now, skip)`: nothing under p (no link followed; the `skip` folders left
/// out) changed within `minutes`. An entry that cannot be read counts as changed; a folder that cannot be listed is
/// passed over (Python `os.walk` without onerror).
pub fn untouched_simple(p: &str, minutes: f64, now: f64, skip: &[String]) -> bool {
    let limit = now - minutes * 60.0;
    let Ok(st) = std::fs::symlink_metadata(p) else {
        return false;
    };
    if mtime(&st) > limit {
        return false;
    }
    if !isdir(p) || islink(p) {
        return true;
    }
    let mut stack = vec![PathBuf::from(p)];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        let mut entries = Vec::new();
        for e in rd {
            let Ok(e) = e else { break };
            entries.push(e);
        }
        for e in entries {
            let path = e.path();
            // os.walk puts an entry in `dirs` when it is a folder, a link to one included (is_dir follows)
            let is_dir = std::fs::metadata(&path).is_ok_and(|m| m.is_dir());
            let name = e.file_name();
            if is_dir && skip.iter().any(|s| s.as_bytes() == name.as_bytes()) {
                continue;
            }
            let Ok(est) = std::fs::symlink_metadata(&path) else {
                return false;
            };
            if mtime(&est) > limit {
                return false;
            }
            if is_dir && !est.file_type().is_symlink() {
                stack.push(path);
            }
        }
    }
    true
}

/// `mmdelete.shell_command(argv)`: one printed command line, every word quoted for a POSIX shell.
pub fn shell_command(argv: &[String]) -> String {
    argv.iter()
        .map(|a| py::shlex_quote(a))
        .collect::<Vec<_>>()
        .join(" ")
}

fn words(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_string()).collect()
}

/// One cleanup-list item, keys in the Python order.
fn item(
    rule: &Value,
    p: &str,
    why: Value,
    bytes: Option<i64>,
    command: Option<String>,
) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("rule".into(), rule.clone());
    m.insert("path".into(), Value::from(p));
    m.insert("why".into(), why);
    m.insert("bytes".into(), bytes.map_or(Value::Null, Value::from));
    m.insert("command".into(), command.map_or(Value::Null, Value::from));
    m
}

struct Items<'a> {
    out: &'a dyn Outside,
    sizes: bool,
    items: Vec<Map<String, Value>>,
}

impl Items<'_> {
    fn add(&mut self, rule: &Value, p: &str, why: Value, cmd: String) {
        let bytes = if self.sizes {
            du_bytes(self.out, p)
        } else {
            None
        };
        self.items.push(item(rule, p, why, bytes, Some(cmd)));
    }

    /// A skipped tree, folder or entry: a KEEP item with its reason and no command; `link` marks a refusal for a
    /// link (rule 48), which also raises LINK_SKIPPED.
    fn keep(&mut self, rule: &Value, p: &str, why: &str, link: bool) {
        let mut m = Map::new();
        m.insert("rule".into(), rule.clone());
        m.insert("path".into(), Value::from(p));
        m.insert("verb".into(), Value::from("KEEP"));
        m.insert("why".into(), Value::from(why));
        m.insert("bytes".into(), Value::Null);
        m.insert("command".into(), Value::Null);
        if link {
            m.insert("link".into(), Value::Bool(true));
        }
        self.items.push(m);
    }
}

/// `mmdelete.cleanup_list(ctx, now, sizes)`: candidates for the person the profile names, each with its size and
/// exact command, and KEEP items (a skipped tree, folder or entry, with its reason and no command). Reads only (git
/// with GIT_GUARDS). Nothing here deletes. Err: what the Python lets go up (a missing key, a wrong type).
pub fn cleanup_list(
    out: &dyn Outside,
    ctx: &Ctx,
    now: f64,
    sizes: bool,
) -> Result<Vec<Map<String, Value>>, JobError> {
    cleanup_list_with(out, ctx, now, sizes, None)
}

/// `mmdelete.cleanup_list(ctx, now, sizes, hygiene)`. hygiene: [`crate::hygiene::survey`]'s result, or None: a
/// STALE tree of a rule with stale_hours that the merged-and-clean test does not list becomes an item with the
/// command `mm reclaim --apply --path <p>` (a superseded tree whose bounded walk did not finish: a KEEP item with the
/// reason walk_unknown, no command); a BLOAT cache of a `caches` rule becomes an item with that command (a protected
/// cache: a KEEP item, no command); a stale rule's `repo` or `roots` entry that does not expand to an absolute path
/// is a KEEP protected item with no command, never read (V7-1).
pub fn cleanup_list_with(
    out: &dyn Outside,
    ctx: &Ctx,
    now: f64,
    sizes: bool,
    hygiene: Option<&crate::hygiene::Survey>,
) -> Result<Vec<Map<String, Value>>, JobError> {
    let empty = crate::hygiene::Survey::default();
    let hy = hygiene.unwrap_or(&empty);
    let mut it = Items {
        out,
        sizes,
        items: Vec::new(),
    };
    let rules: Vec<Value> = match ctx.cfg.get("cleanup") {
        Some(Value::Array(a)) => a.clone(),
        None => Vec::new(),
        Some(other) => {
            return Err(JobError::type_error(format!(
                "'{}' object is not iterable",
                type_name(other)
            )));
        }
    };
    for rv in &rules {
        let r = as_obj(rv)?;
        let t = need(r, "type")?;
        match t.as_str() {
            Some("git_worktrees") => git_worktrees(&mut it, ctx, r, hygiene, now)?,
            Some("git_branches") => {
                let repo = ctx.xv(need(r, "repo")?)?;
                let pats_v = need(r, "patterns")?;
                let pats = strs(pats_v)?;
                let remote_name = get_str(r, "remote", "origin")?;
                let mut args = words(&["branch", "-a", "--format=%(refname:short)", "--list"]);
                args.extend(pats.iter().cloned());
                args.extend(pats.iter().map(|x| format!("{remote_name}/{x}")));
                let (rc, o) = git(out, &args, &repo, 60.0, None);
                let remote = format!("{remote_name}/");
                let shown = py::str_of(pats_v);
                if rc == Some(0) {
                    for b in py::split_ws(&o) {
                        if let Some(name) = b.strip_prefix(&remote) {
                            let cmd = shell_command(&words(&[
                                "git",
                                "-C",
                                &repo,
                                "push",
                                remote_name,
                                "--delete",
                                name,
                            ]));
                            let why = format!("remote branch matching {shown}");
                            it.items.push(item(
                                need(r, "id")?,
                                b,
                                Value::from(why),
                                None,
                                Some(cmd),
                            ));
                        } else {
                            let cmd =
                                shell_command(&words(&["git", "-C", &repo, "branch", "-D", b]));
                            let why = format!("local branch matching {shown}");
                            it.items.push(item(
                                need(r, "id")?,
                                b,
                                Value::from(why),
                                None,
                                Some(cmd),
                            ));
                        }
                    }
                }
            }
            Some("stale_children") => stale_children(&mut it, ctx, r, now)?,
            Some("paths") => {
                for p in strs(need(r, "paths")?)? {
                    let p = ctx.x(&p);
                    if !isdir(&p) {
                        continue;
                    }
                    let id = need(r, "id")?;
                    if let Some(bad) = link_refusal(&p, None) {
                        it.keep(id, &p, &bad, true);
                        continue;
                    }
                    let why = r.get("why").cloned().unwrap_or(Value::from("listed path"));
                    it.add(id, &p, why, shell_command(&words(&["rm", "-rf", &p])));
                }
            }
            Some("caches") => {
                let id = need(r, "id")?;
                for c in &hy.caches {
                    if c.rule != *id || c.state.as_deref() != Some("BLOAT") {
                        continue;
                    }
                    let limit = match &c.max_gb {
                        Some(v) => crate::hygiene::num(v, "max_gb")?,
                        None => return Err(JobError::type_error("max_gb is not a number")),
                    };
                    let why = format!(
                        "holds {} GB (limit {} GB)",
                        py::fmt_f(c.bytes.unwrap_or(0) as f64 / 1e9, 1),
                        py::fmt_g(limit)
                    );
                    if truthy_key(r, "protected") {
                        let why = format!("protected cache (reported only): {why}");
                        it.items
                            .push(crate::hygiene::hygiene_item(c, now, &why, None)?);
                    } else {
                        let cmd = crate::hygiene::reclaim_command(&c.path);
                        it.items
                            .push(crate::hygiene::hygiene_item(c, now, &why, Some(cmd))?);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(it.items)
}

fn git_worktrees(
    it: &mut Items<'_>,
    ctx: &Ctx,
    r: &Map<String, Value>,
    hygiene: Option<&crate::hygiene::Survey>,
    now: f64,
) -> Result<(), JobError> {
    let out = it.out;
    let stale_rule = r.contains_key("stale_hours"); // a stale rule needs no merged_into; any other rule as before
    let mut bad_roots: BTreeSet<String> = BTreeSet::new();
    if let Some(hy) = hygiene.filter(|_| stale_rule) {
        // V7-1: a `repo` or `roots` entry of a stale rule that does not expand to an absolute path: a KEEP protected
        // item with no command; it is never used relative to the current folder
        let rid = need(r, "id")?;
        let bad: Vec<&crate::hygiene::Item> = hy
            .trees
            .iter()
            .filter(|x| x.rule == *rid && x.unusable.is_some())
            .collect();
        for x in &bad {
            let why = format!("protected: {}", x.protected_rule.as_deref().unwrap_or(""));
            it.items
                .push(crate::hygiene::hygiene_item(x, now, &why, None)?);
        }
        if bad.iter().any(|x| x.unusable == Some("repo path")) {
            return Ok(());
        }
        bad_roots = bad
            .iter()
            .filter(|x| x.unusable == Some("roots path"))
            .map(|x| x.path.clone())
            .collect();
    }
    let repo = ctx.xv(need(r, "repo")?)?;
    let listed = listed_worktrees(out, &repo);
    let common = listed.common.clone().unwrap_or_default();
    let none = BTreeSet::new();
    for root in strs(need(r, "roots")?)? {
        if bad_roots.contains(&root) {
            continue;
        }
        let root = ctx.x(&root);
        let id = || need(r, "id");
        if let Some(bad) = link_refusal(&root, None) {
            it.keep(id()?, &root, &bad, true);
            continue;
        }
        for p in children(&root, &["*".into()], true, &ctx.forbidden_parts) {
            let real = realpath(&p); // root has no link but root's own, and p is no link
            if !listed.trees.contains(&real) {
                continue; // git does not list it: not a worktree, never entered (C-2)
            }
            let keeps = get_strs(r, "keep", &[])?;
            if let Some(pat) = keeps.iter().find(|pat| fnmatchcase(basename(&p), pat)) {
                it.keep(
                    id()?,
                    &p,
                    &format!("kept by the profile (keep: {pat})"),
                    false,
                );
                continue;
            }
            let gitdir = match gitfile_check(&p, listed.gitdirs.get(&real).unwrap_or(&none)) {
                Ok(g) => g,
                Err(why) => {
                    it.keep(id()?, &p, &why, false);
                    continue;
                }
            };
            let tree = Some((gitdir.as_str(), common.as_str()));
            let status = words(&[
                "status",
                "--porcelain",
                "--untracked-files=normal",
                "--ignore-submodules=all",
            ]);
            let (rc, st) = git(out, &status, &p, 60.0, tree);
            let mut rc2 = None;
            if r.contains_key("merged_into") || !stale_rule {
                let merged = need_str(r, "merged_into")?;
                rc2 = git(
                    out,
                    &words(&["merge-base", "--is-ancestor", "HEAD", merged]),
                    &p,
                    60.0,
                    tree,
                )
                .0;
            }
            let is_listed = rc == Some(0) && py::strip(&st, None).is_empty() && rc2 == Some(0);
            if is_listed {
                let merged = need_str(r, "merged_into")?;
                let cmd = shell_command(&words(&["git", "-C", &repo, "worktree", "remove", &p]));
                it.add(
                    id()?,
                    &p,
                    Value::from(format!("merged into {merged} and clean")),
                    cmd,
                );
            }
            let rid = id()?;
            let hy_tree = hygiene.filter(|_| stale_rule).and_then(|hy| {
                hy.trees
                    .iter()
                    .rev()
                    .find(|t| t.rule == *rid && t.path == real)
            });
            if let Some(t) = hy_tree.filter(|_| !is_listed) {
                let why = t.why.clone().unwrap_or_default();
                if t.state.as_deref() == Some("STALE") {
                    let cmd = crate::hygiene::reclaim_command(&t.path);
                    it.items
                        .push(crate::hygiene::hygiene_item(t, now, &why, Some(cmd))?);
                } else if t.stale_unknown {
                    // V5-2: superseded, but its bounded walk did not finish: no command (reclaim would end KEEP
                    // walk_unknown); a KEEP item with the reason
                    it.items
                        .push(crate::hygiene::hygiene_item(t, now, &why, None)?);
                }
            }
            for sub in get_strs(r, "inner_caches", &[])? {
                let cache = join(&p, &sub);
                if !isdir(&cache) {
                    continue;
                }
                let inner_id = match r.get("inner_id") {
                    Some(v) => v,
                    None => id()?,
                };
                if let Some(bad) = link_refusal(&cache, Some(&p)) {
                    it.keep(inner_id, &cache, &bad, true);
                    continue;
                }
                let why = Value::from("a worktree's own cache (goes with its worktree)");
                it.add(
                    inner_id,
                    &cache,
                    why,
                    shell_command(&words(&["rm", "-rf", &cache])),
                );
            }
        }
    }
    Ok(())
}

fn stale_children(
    it: &mut Items<'_>,
    ctx: &Ctx,
    r: &Map<String, Value>,
    now: f64,
) -> Result<(), JobError> {
    let root = ctx.xv(need(r, "root")?)?;
    let id = || need(r, "id");
    if let Some(bad) = link_refusal(&root, None) {
        it.keep(id()?, &root, &bad, true);
        return Ok(());
    }
    let parents = match r.get("parent_patterns").filter(|v| py::truthy(v)) {
        Some(pp) => children(&root, &strs(pp)?, true, &ctx.forbidden_parts),
        None => vec![root.clone()],
    };
    let skip = get_strs(r, "skip", &[])?;
    let pats = get_strs(r, "patterns", &["*"])?;
    for par in parents {
        let Ok(names) = listdir(&par) else { continue };
        for n in names {
            if ctx.forbidden_parts.contains(&n) || skip.iter().any(|x| fnmatchcase(&n, x)) {
                continue;
            }
            if !pats.iter().any(|x| fnmatchcase(&n, x)) {
                continue;
            }
            let p = join(&par, &n);
            if truthy_key(r, "dirs_only") && !(isdir(&p) && !islink(&p)) {
                continue;
            }
            let age = as_num(need(r, "age_minutes")?)?;
            if untouched_simple(&p, age, now, &ctx.forbidden_parts) {
                if let Some(bad) = link_refusal(&p, Some(&root)) {
                    it.keep(id()?, &p, &bad, true);
                    continue;
                }
                let why = match r.get("why") {
                    Some(w) => w.clone(),
                    None => Value::from(format!(
                        "untouched {} min",
                        py::fmt_d(age).ok_or_else(|| JobError::new(
                            "OverflowError",
                            "cannot convert float infinity to integer"
                        ))?
                    )),
                };
                it.add(id()?, &p, why, shell_command(&words(&["rm", "-rf", &p])));
            }
        }
    }
    Ok(())
}
