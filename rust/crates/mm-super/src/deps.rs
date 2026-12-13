// SPDX-License-Identifier: Apache-2.0
//! The outside APIs the supervisor calls: mm-read / mm-plat (C5), mm-jobs (C8: mmrecover, mmdelete, the service
//! manager, the cache trim) and mm-adapters (C9). This is the ONLY file that names those crates. The supervisor works
//! against these traits (the test seams; tests use fakes); the `Real*` types call the crates, and [`Deps::real`]
//! puts them together.
//!
//! Python shapes are kept where the Python passes free-form dicts on (a process row, a queue read, a pool read): they
//! are `Obj` (a JSON object), so the supervisor reads them the way the Python does (`.get` with a default).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mm_alerts::conditions::Condition;
use mm_base::{MmError, Settings};
use serde_json::{Map, Value};

/// A Python dict as JSON.
pub type Obj = Map<String, Value>;

/// One `mmread.read_ps()` row: `pid`, `ppid`, `rss_mb`, `cpu`, `comm`, and on Linux `start_time`, `name_truncated`,
/// `name_alias`, `alias_truncated` (free-form, as the Python dict).
pub type Proc = Obj;

/// `mmread.Tail`: new complete lines of a growing file from a saved byte offset.
pub trait TailFile: Send {
    /// `new_lines()`: None when the file cannot be read.
    fn new_lines(&mut self) -> Option<Vec<String>>;
    /// The current byte offset (None before the first read of a file not made yet).
    fn offset(&self) -> Option<u64>;
}

/// mm-read and mm-plat: readings, process facts, commands with time limits, the platform's command paths.
pub trait Host: Send + Sync {
    /// `mmread.plat.KERNEL_LOG` (macOS `/usr/bin/log`; None: no kernel stream).
    fn kernel_log(&self) -> Option<String>;
    /// `mmread.plat.PMSET` (None: the platform has no power reading).
    fn pmset(&self) -> Option<String>;
    /// `mmread.plat.SERVICE`: "launchd", "systemd", or None (no user service manager).
    fn service(&self) -> Option<String>;
    /// `mmplat.PLATFORM` ("darwin" or "linux").
    fn platform(&self) -> String;
    /// `mmplat.EVIDENCE_ARGVS`.
    fn evidence_argvs(&self) -> Vec<Vec<String>>;
    /// `mmread.parse_kernel_line(line)`: an event dict, or None.
    fn parse_kernel_line(&self, line: &str) -> Option<Obj>;
    /// `mmread.memory_sample(t, prev_ticks)` -> (sample, ticks).
    fn memory_sample(
        &self,
        now: f64,
        ticks: Option<Value>,
    ) -> Result<(Obj, Option<Value>), MmError>;
    /// `mmread.command_sample(t, prev_ticks)`: the fallback sampler.
    fn command_sample(
        &self,
        now: f64,
        ticks: Option<Value>,
    ) -> Result<(Obj, Option<Value>), MmError>;
    /// `mmread.check_readings(t)[0]`: the problems (empty: the fast readings match the commands).
    fn check_readings(&self, now: f64) -> Result<Vec<String>, MmError>;
    /// `mmread.disk_free_gb()`.
    fn disk_free_gb(&self) -> Option<f64>;
    /// `mmread.disk_total_gb()` (Err: the Python raised).
    fn disk_total_gb(&self) -> Result<Option<f64>, MmError>;
    /// `mmread.machine_facts()` (Err: the Python raised).
    fn machine_facts(&self) -> Result<Value, MmError>;
    /// `mmread.read_ps()`: None when ps is missing, fails or times out.
    fn read_ps(&self) -> Option<Vec<Proc>>;
    /// `mmread.run(argv, timeout)`: (returncode, stdout); (None, "") when it cannot run or times out.
    fn run(&self, argv: &[String], timeout_s: f64) -> (Option<i64>, String);
    /// `mmread.parse_pmset(text)`.
    fn parse_pmset(&self, text: &str) -> Option<bool>;
    /// `mmread.pid_alive(pid)`.
    fn pid_alive(&self, pid: i64) -> bool;
    /// `mmread.live_named(procs, spec)`: the live tool processes (empty: none). Err: a pattern Python's
    /// `re.compile` refuses (the Python raises in the tick).
    fn live_named(&self, procs: &[Proc], spec: &Obj) -> Result<Vec<Proc>, MmError>;
    /// `mmread.file_writers(path, timeout)`: pids with the file open for writing; None when lsof fails.
    fn file_writers(&self, query: &str, timeout_s: f64) -> Option<Vec<i64>>;
    /// `mmread.flock_held(path)[0]`.
    fn flock_held(&self, path: &Path) -> bool;
    /// `mmread.proc_argv(pid)`.
    fn proc_argv(&self, pid: i64) -> Option<Vec<OsString>>;
    /// `mmread.proc_cwd(pid, timeout)`.
    fn proc_cwd(&self, pid: i64, timeout_s: f64) -> Option<String>;
    /// `mmread.plat.proc_interpreter(pid, launcher)` (systemd only).
    fn proc_interpreter(&self, pid: i64, launcher: &str) -> bool;
    /// `mmread.kill_children()`: ends every running command; the count.
    fn kill_children(&self) -> usize;
    /// `mmread.Tail(file, offset)`.
    fn tail(&self, file: &Path, offset: Option<u64>) -> Box<dyn TailFile>;
    /// `mmread.descendants(procs, root_pid)`: the root and every descendant (the root first).
    fn descendants(&self, procs: &[Proc], root: i64) -> Vec<i64> {
        crate::pure::descendants(procs, root)
    }
    /// `[user_yield]` probes (Linux DRM + loginctl, or macOS ioreg). Called only when `user_yield.enabled` is true.
    /// `count_own_user` true = sessions of the user mm runs as count as a person (Linux; contract 6.2).
    fn probe_user_yield(
        &self,
        timeout_s: f64,
        ignore_users: &str,
        count_own_user: bool,
    ) -> crate::user_yield::ProbeFacts {
        crate::user_yield::run_real_probe(&self.platform(), timeout_s, ignore_users, count_own_user)
    }
    /// `[user_yield]` `manual_flags` check (contract 5.2): the present paths, or Err for an error other than not
    /// found. Called only when `user_yield.enabled` is true and `manual_flags` is not empty.
    fn probe_manual_flags(&self, paths: &[String]) -> Result<Vec<String>, String> {
        mm_read::check_manual_flags(paths)
    }
}

/// The result of `mmrecover.note_start`: the crash-loop record and whether the run before ended uncleanly.
#[derive(Debug, Clone, PartialEq)]
pub struct StartNote {
    /// The unclean starts kept inside self.crash_loop_minutes.
    pub starts: Vec<Value>,
    /// 3 unclean starts in the window: safe mode.
    pub safe: bool,
    pub unclean: bool,
}

/// mm-jobs: mmrecover (the pause record, starts, safe mode, the boot record, the watchdog stamp, the ping). An Err is
/// what the Python lets go up.
pub trait Recovery: Send + Sync {
    /// `mmrecover.log(line, now)`: one recovery.log line.
    fn log(&self, line: &str, now: Option<f64>) -> Result<(), MmError>;
    /// `mmrecover.start_time(pid)`: the birth identity, or None.
    fn start_time(&self, pid: i64) -> Option<String>;
    /// `mmrecover.read_paused()`: {pid text: start time}. Err: the record cannot be used (code
    /// `mm_jobs::recover::PAUSED_BROKEN`, the problem as its text; [`paused_problem`]): never "nothing paused".
    fn read_paused(&self) -> Result<Obj, MmError>;
    /// `mmrecover.add_paused(entries)`: record before the SIGSTOP. Err `PAUSED_BROKEN` (the problem): nothing
    /// recorded, no pid may be stopped.
    fn add_paused(&self, entries: &Obj) -> Result<(), MmError>;
    /// `mmrecover.drop_paused(pids)`.
    fn drop_paused(&self, pids: &[String]) -> Result<(), MmError>;
    /// `mmrecover.signal_process(pid, expected, SIGSTOP)`; Err is the Python OSError.
    fn stop_process(&self, pid: i64, expected: &Value) -> Result<(), MmError>;
    /// `mmrecover.resume_paused(why, now, legacy)`: the pids continued.
    fn resume_paused(
        &self,
        why: &str,
        now: Option<f64>,
        legacy: Option<&Obj>,
    ) -> Result<Vec<i64>, MmError>;
    /// `mmrecover.note_start(now, s)`.
    fn note_start(&self, now: f64, s: &Settings) -> Result<StartNote, MmError>;
    /// `mmrecover.starting_status(now, mid)`.
    fn starting_status(&self, now: f64, mid: &str) -> Result<(), MmError>;
    /// `mmrecover.start_ref(now)`.
    fn start_ref(&self, now: f64) -> Result<Option<f64>, MmError>;
    /// `mmrecover.note_clean_exit()`.
    fn note_clean_exit(&self) -> Result<(), MmError>;
    /// `mmrecover.enter_safe(reason, now, mid)`.
    fn enter_safe(&self, reason: &str, now: f64, mid: &str) -> Result<(), MmError>;
    /// `mmrecover.mark_safe_slot_write(text)`.
    fn mark_safe_slot_write(&self, text: &str) -> Result<(), MmError>;
    /// `{"boot_time": mmrecover.boot_time(), "panics": mmrecover.panic_names(), "missing_jobs":
    /// mmrecover.missing_jobs(expected)}` (the default `boot` seam of the Supervisor).
    fn boot_facts(&self, expected_jobs: &[Value]) -> Result<Obj, MmError>;
    /// `mmrecover.boot_record()`.
    fn boot_record(&self) -> Result<Option<Value>, MmError>;
    /// `mmrecover.save_boot(rec)`.
    fn save_boot(&self, rec: &Obj) -> Result<(), MmError>;
    /// `mmrecover.stamp_watchdog(now)`.
    fn stamp_watchdog(&self, now: f64) -> Result<(), MmError>;
    /// `mmrecover.watchdog_age(now)`.
    fn watchdog_age(&self, now: f64) -> Result<Option<f64>, MmError>;
    /// `mmrecover.ping(url, timeout)`: a short result text (never an error).
    fn ping(&self, url: &str, timeout_s: f64) -> String;
    /// `mmrecover.log_ping(result, now)`.
    fn log_ping(&self, result: &str, now: f64) -> Result<(), MmError>;
    /// `mmrecover.data_facts()`: (writable, free MB).
    fn data_facts(&self) -> Result<(Option<bool>, Option<f64>), MmError>;
    /// `mmrecover.read_clear()`: (cleared_at, problem) of the clear record state/self-check-clear.json. The
    /// default is the real reader (mm-jobs), so a test Recovery need not replace it.
    fn read_clear(&self) -> Result<(Option<f64>, Option<String>), MmError> {
        mm_jobs::recover::read_clear().map_err(job_err)
    }
}

/// One deletes pass: `mmdelete.Run(...)`, `run.all()`, and (when due) `mmdelete.cleanup_list(ctx, now)`.
#[derive(Debug, Clone, Default)]
pub struct DeletePass {
    /// `run.would`, `run.freed` (bytes).
    pub would: Value,
    pub freed: Value,
    /// The deletes.log lines of the rules (before a cleanup-list KEEP line).
    pub lines: Vec<String>,
    pub link_skipped: Vec<Value>,
    /// [rule id, error] pairs.
    pub errors: Vec<Value>,
    /// None: the list was not due. Err: `mmdelete.error_text(e)`; the pass has already logged its KEEP line
    /// (`run.log("KEEP", "cleanup_list", "-", guard="cleanup list failed: " + why)`).
    pub list: Option<Result<Vec<Obj>, String>>,
    /// R7 item 1: the data folder that the pass verified ([`mm_jobs::delete::Run::ensure_root`]); the state files
    /// go only through this fd. [`RealDeletes`] sets it on every Ok; None (a test fake): `deletes_job` verifies the
    /// data folder itself first.
    pub data: Option<std::sync::Arc<mm_jobs::held::Dir>>,
    /// The list part's `hygiene` (`mmhygiene.summary`): Some when the list ran and the hygiene survey gave a result.
    pub hygiene: Option<Obj>,
    /// `mmsuper.hygiene_survey` failed: `error_text(e)` (DELETES_FAILED `hygiene`; the pass logged its KEEP line).
    pub survey_error: Option<String>,
    /// `mmsuper.scheduled_reclaim` failed: `error_text(e)` (DELETES_FAILED `reclaim`; its KEEP line is logged).
    /// Set by `deletes_job` (the reclaim runs there, after `state/cleanup-list.json`); a pass leaves it None.
    pub reclaim_error: Option<String>,
    /// H2R2-3: the hygiene survey gave a result and hygiene.scheduled holds (`HygieneJob.reclaim`): `deletes_job`
    /// runs `mm reclaim --apply` ([`scheduled_reclaim`]) after the cleanup-list pass and its file, as Python's
    /// `deletes_job` calls `scheduled_reclaim` after `write_atomic(state/cleanup-list.json)`.
    pub reclaim_due: bool,
}

/// The hygiene part of a deletes pass (`mmsuper.deletes_job(..., profile, reclaim)`): the profile (its stale and
/// caches rules give the survey) and whether `mm reclaim --apply` runs after the list (hygiene.scheduled, with
/// hygiene.apply_enabled and actions on).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HygieneJob {
    pub profile: Obj,
    pub reclaim: bool,
}

impl PartialEq for DeletePass {
    /// Field by field; two `data` values are equal when both are None or both hold the same folder (`Dir.id`).
    fn eq(&self, other: &Self) -> bool {
        let DeletePass {
            would,
            freed,
            lines,
            link_skipped,
            errors,
            list,
            data,
            hygiene,
            survey_error,
            reclaim_error,
            reclaim_due,
        } = self;
        let same_data = match (data, &other.data) {
            (None, None) => true,
            (Some(a), Some(b)) => a.id == b.id,
            _ => false,
        };
        *would == other.would
            && *freed == other.freed
            && *lines == other.lines
            && *link_skipped == other.link_skipped
            && *errors == other.errors
            && *list == other.list
            && same_data
            && *hygiene == other.hygiene
            && *survey_error == other.survey_error
            && *reclaim_error == other.reclaim_error
            && *reclaim_due == other.reclaim_due
    }
}

/// What `mmdelete.Ctx(cfg, extra=...)` is made from.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeleteCtx {
    /// The profile's `deletes` table.
    pub cfg: Obj,
    /// The `delete_extra` test seam (Python: a dict of extra path variables).
    pub extra: Vec<(String, String)>,
}

/// mm-jobs: mmdelete, and the cache-trim command.
pub trait Deletes: Send + Sync {
    /// One pass of `mmsuper.deletes_job` up to the result record: the rules, then the list when `with_list`.
    #[allow(clippy::too_many_arguments)]
    fn pass(
        &self,
        s: &Settings,
        ctx: &DeleteCtx,
        enabled: bool,
        now: f64,
        live_spec: &Obj,
        mid: &str,
        with_list: bool,
    ) -> Result<DeletePass, MmError>;
    /// [`Deletes::pass`] with the hygiene part (`mmsuper.deletes_job(..., profile, reclaim)`): when the list runs and
    /// the profile has a stale or caches rule, the hygiene survey before the list, its items in the list, its summary,
    /// and `reclaim_due` (hygiene.scheduled; `deletes_job` runs the reclaim after the list's file).
    #[allow(clippy::too_many_arguments)]
    fn pass_hygiene(
        &self,
        s: &Settings,
        ctx: &DeleteCtx,
        enabled: bool,
        now: f64,
        live_spec: &Obj,
        mid: &str,
        with_list: bool,
        hygiene: Option<&HygieneJob>,
    ) -> Result<DeletePass, MmError>;
    /// The argv prefix of the cache trim (Python `[sys.executable, "-I", BIN/cachetrim.py]`; Rust: this program
    /// and the hidden verb `__cachetrim`). Err (E_EXE): this program's path cannot be established.
    fn cachetrim_argv(&self) -> Result<Vec<String>, MmError>;
}

/// The queue adapter (ad_queue_fifo.Queue).
pub trait QueueAdapter: Send + Sync {
    fn slots_path(&self) -> PathBuf;
    fn history_log(&self) -> PathBuf;
    fn sample_log(&self) -> PathBuf;
    /// `last_sample(now)`: the sampler's newest line as a sample, with its age.
    fn last_sample(&self, now: f64) -> (Option<Obj>, Option<f64>);
    /// `read(now)`; Err is the Python OSError text.
    fn read(&self, now: f64) -> Result<Obj, String>;
    fn parse_history(&self, line: &str) -> Option<Obj>;
    fn slot_file(&self, name: &str) -> PathBuf;
    fn launcher(&self) -> Vec<String>;
    /// `runs_launcher(argv, cwd)`.
    fn runs_launcher(&self, argv: Option<&[OsString]>, cwd: &dyn Fn() -> Option<String>) -> bool;
    fn exclusive_argv(&self, cmd: &[String]) -> Vec<String>;
    fn exclusive_env(&self) -> Vec<(String, String)>;
    fn shared_argv(&self, cmd: &[String]) -> Vec<String>;
    /// `mmadapters.records(queue, read, s, now, part)`.
    fn records(&self, read: Option<&Value>, s: &Settings, now: f64, part: &str) -> Vec<Value>;
}

/// A pool adapter (ad_ci_github, ad_pool_static, ad_pool_command).
pub trait PoolAdapter: Send + Sync {
    fn id(&self) -> String;
    /// A `[[pools]]` entry (its own worker, cache and keys), not the legacy `[ci]`.
    fn scoped(&self) -> bool;
    /// The slow read (`pool.job(s, now)`), run in a worker thread.
    fn job(&self, s: &Settings, now: f64) -> Result<Value, MmError>;
    /// `pool.settings(s)`: the settings with this pool's overrides.
    fn settings(&self, s: &Settings) -> Settings;
    /// `pool.good_keys(read)`: the alert keys a good read clears.
    fn good_keys(&self, read: &Value) -> Vec<String>;
    /// `pool.conditions(read, s, now, _c, owner)`.
    fn conditions(
        &self,
        read: Option<&Value>,
        s: &Settings,
        now: f64,
        owner: &str,
    ) -> Result<Vec<Condition>, MmError>;
    /// `pool.load_cache()` (or `read_json(pool.cache_file())`).
    fn load_cache(&self) -> Option<Value>;
    fn supports_watch(&self) -> bool;
    /// `pool.load_watch()` (or `read_json(pool.watch_file(), {})`); None: no watch file.
    fn load_watch(&self) -> Option<Value>;
    fn owns(&self, key: &str) -> bool;
    /// `pool.status(read, s, now, keys)`: the pool's status record.
    fn status(
        &self,
        read: Option<&Value>,
        s: &Settings,
        now: f64,
        keys: &[String],
    ) -> Result<Obj, MmError>;
    /// `mmadapters.records(pool, read, s, now, part)`.
    fn records(&self, read: Option<&Value>, s: &Settings, now: f64, part: &str) -> Vec<Value>;
}

/// The delivery adapter (ad_deliver_claude.Delivery).
pub trait DeliveryAdapter: Send + Sync {
    fn cache_5m(&self, now: f64) -> Value;
    fn usage_file(&self) -> Option<PathBuf>;
    /// `usage(now, s)`: None when the state is unreadable; else a dict with `age_s` and `stale_levels`.
    fn usage(&self, now: f64, s: &Settings) -> Option<Obj>;
    fn banner(&self, line: &str, enabled: bool);
    /// `open_tool_call(now)`: [tool, age s] of the oldest open tool call, or null.
    fn open_tool_call(&self, now: f64) -> Result<Value, MmError>;
    /// `jobs()`: (pid, rc file) pairs.
    fn jobs(&self) -> Vec<(i64, PathBuf)>;
    fn records(&self, read: Option<&Value>, s: &Settings, now: f64, part: &str) -> Vec<Value>;
}

/// `mmadapters.queue/pools/delivery(profile)`.
pub trait Adapters: Send + Sync {
    fn queue(&self, profile: &Obj) -> Result<Option<Arc<dyn QueueAdapter>>, MmError>;
    fn pools(&self, profile: &Obj) -> Result<Vec<Arc<dyn PoolAdapter>>, MmError>;
    fn delivery(&self, profile: &Obj) -> Result<Option<Arc<dyn DeliveryAdapter>>, MmError>;
}

/// mminstall's service calls (`mm_jobs::service`; launchctl / systemctl through MM_LAUNCHCTL / MM_SYSTEMCTL in tests).
pub trait Service: Send + Sync {
    /// `mminstall.labels(profile)`: (supervisor label, watchdog label). Err where the Python raises (no `service`
    /// table).
    fn labels(&self, profile: &Obj) -> Result<(String, String), MmError>;
    fn is_loaded(&self, label: &str) -> Result<bool, MmError>;
    /// The return code; None when the command could not run.
    fn bootstrap(&self, label: &str) -> Result<Option<i64>, MmError>;
    fn kickstart(&self, label: &str) -> Option<i64>;
}

/// Everything outside mm-base, mm-decide and mm-alerts that the supervisor and the watchdog call.
#[derive(Clone)]
pub struct Deps {
    pub host: Arc<dyn Host>,
    pub recovery: Arc<dyn Recovery>,
    pub deletes: Arc<dyn Deletes>,
    pub adapters: Arc<dyn Adapters>,
    pub service: Arc<dyn Service>,
}

impl std::fmt::Debug for Deps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Deps").finish_non_exhaustive()
    }
}

// ------------------------------------------------------------------------------------------------ mm-read (C5)

/// An mm-read row as the Python dict.
pub fn proc_obj(p: &mm_read::Proc) -> Proc {
    match p.to_value() {
        Value::Object(m) => m,
        _ => Obj::new(),
    }
}

/// A Python process dict as an mm-read row (missing numbers are 0, as a ps row cannot lack them).
pub fn proc_row(o: &Proc) -> mm_read::Proc {
    let text = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_string);
    let flag = |k: &str| o.get(k).map(mm_base::py::truthy);
    mm_read::Proc {
        pid: crate::pure::int_of(o.get("pid")).unwrap_or(0),
        ppid: crate::pure::int_of(o.get("ppid")).unwrap_or(0),
        rss_mb: o.get("rss_mb").and_then(Value::as_f64).unwrap_or(0.0),
        cpu: o.get("cpu").and_then(Value::as_f64).unwrap_or(0.0),
        comm: text("comm").unwrap_or_default(),
        start_time: o.get("start_time").map(|v| v.as_str().map(str::to_string)),
        name_alias: text("name_alias"),
        alias_truncated: flag("alias_truncated"),
        name_truncated: flag("name_truncated"),
    }
}

/// The profile's `live_tools` as an mm-read spec. A list that is not an array of strings (R4 B1) or a pattern
/// the regex engine refuses is an error, as Python's `set(7)` / `re.compile` raise; no malformed guard is empty.
pub fn live_spec(spec: &Obj) -> Result<mm_read::LiveSpec, MmError> {
    let texts = |k: &str| {
        mm_jobs::outside::live_texts(spec, k)
            .map_err(|e| MmError::new("E_PROFILE", e, "correct the profile; mm check"))
    };
    let mut regs = Vec::new();
    for r in texts("path_regexes")? {
        regs.push(regex::Regex::new(&r).map_err(|e| {
            MmError::new(
                "E_PROFILE",
                format!("live_tools.path_regexes: {e}"),
                "correct the profile; mm check",
            )
        })?);
    }
    Ok(mm_read::LiveSpec {
        names: texts("names")?,
        suffixes: texts("suffixes")?,
        path_regexes: regs,
    })
}

fn ticks_in(v: Option<&Value>) -> Option<Vec<i64>> {
    match v? {
        Value::Array(a) => a.iter().map(Value::as_i64).collect(),
        _ => None,
    }
}

fn ticks_out(t: Option<Vec<i64>>) -> Option<Value> {
    t.map(|v| Value::Array(v.into_iter().map(Value::from).collect()))
}

/// [`TailFile`] over `mm_read::Tail`.
#[derive(Debug)]
pub struct RealTail(pub mm_read::Tail);

impl TailFile for RealTail {
    fn new_lines(&mut self) -> Option<Vec<String>> {
        self.0.new_lines(true, 1 << 20)
    }
    fn offset(&self) -> Option<u64> {
        self.0.offset
    }
}

/// The real [`Host`]: mm-read with the chosen platform backend and the system runner.
#[derive(Debug, Clone, Copy)]
pub struct RealHost {
    pub plat: &'static dyn mm_plat::Plat,
}

impl Default for RealHost {
    fn default() -> Self {
        Self {
            plat: mm_read::plat(),
        }
    }
}

impl Host for RealHost {
    fn kernel_log(&self) -> Option<String> {
        self.plat.kernel_log().map(str::to_string)
    }
    fn pmset(&self) -> Option<String> {
        self.plat.pmset().map(str::to_string)
    }
    fn service(&self) -> Option<String> {
        Some(self.plat.service().to_string()).filter(|s| !s.is_empty())
    }
    fn platform(&self) -> String {
        self.plat.name().to_string()
    }
    fn evidence_argvs(&self) -> Vec<Vec<String>> {
        self.plat.evidence_argvs()
    }
    fn parse_kernel_line(&self, line: &str) -> Option<Obj> {
        match mm_read::parse_kernel_line(line)? {
            Value::Object(m) => Some(m),
            _ => None,
        }
    }
    fn memory_sample(
        &self,
        now: f64,
        ticks: Option<Value>,
    ) -> Result<(Obj, Option<Value>), MmError> {
        let prev = ticks_in(ticks.as_ref());
        let (s, t) = mm_read::memory_sample(self.plat, crate::pure::fnum(now)?, prev.as_deref());
        Ok((s, ticks_out(t)))
    }
    fn command_sample(
        &self,
        now: f64,
        ticks: Option<Value>,
    ) -> Result<(Obj, Option<Value>), MmError> {
        let prev = ticks_in(ticks.as_ref());
        let (s, t) = mm_read::command_sample(
            self.plat,
            &mm_read::SystemRunner,
            crate::pure::fnum(now)?,
            prev.as_deref(),
        );
        Ok((s, ticks_out(t)))
    }
    fn check_readings(&self, now: f64) -> Result<Vec<String>, MmError> {
        Ok(mm_read::check_readings(self.plat, &mm_read::SystemRunner, crate::pure::fnum(now)?).0)
    }
    fn disk_free_gb(&self) -> Option<f64> {
        mm_read::disk_free_gb(self.plat, None)
    }
    fn disk_total_gb(&self) -> Result<Option<f64>, MmError> {
        Ok(mm_read::disk_total_gb(self.plat, None))
    }
    fn machine_facts(&self) -> Result<Value, MmError> {
        Ok(self.plat.machine_facts().to_value())
    }
    fn read_ps(&self) -> Option<Vec<Proc>> {
        mm_read::read_ps(self.plat, &mm_read::SystemRunner)
            .map(|v| v.iter().map(proc_obj).collect())
    }
    fn run(&self, argv: &[String], timeout_s: f64) -> (Option<i64>, String) {
        let (rc, out) = mm_read::run(argv, timeout_s, None);
        (rc.map(i64::from), out)
    }
    fn parse_pmset(&self, text: &str) -> Option<bool> {
        mm_read::parse_pmset(text)
    }
    fn pid_alive(&self, pid: i64) -> bool {
        // an error other than ESRCH/EPERM counts as alive: the pid stays tracked and is asked again next tick (a
        // dropped paused pid could stay stopped forever); the error goes to errors.log
        mm_read::pid_alive(pid).unwrap_or_else(|e| {
            errors_line(&format!("pid_alive {pid}: {}('{e}')", e.class));
            true
        })
    }
    fn live_named(&self, procs: &[Proc], spec: &Obj) -> Result<Vec<Proc>, MmError> {
        let rows: Vec<mm_read::Proc> = procs.iter().map(proc_row).collect();
        Ok(mm_read::live_named(&rows, &live_spec(spec)?)
            .iter()
            .map(proc_obj)
            .collect())
    }
    fn file_writers(&self, query: &str, timeout_s: f64) -> Option<Vec<i64>> {
        mm_read::file_writers(self.plat, &mm_read::SystemRunner, query, timeout_s)
    }
    fn flock_held(&self, path: &Path) -> bool {
        mm_read::flock_held(path).0
    }
    fn proc_argv(&self, pid: i64) -> Option<Vec<OsString>> {
        self.plat.proc_argv(pid)
    }
    fn proc_cwd(&self, pid: i64, timeout_s: f64) -> Option<String> {
        mm_read::proc_cwd(self.plat, &mm_read::SystemRunner, pid, timeout_s)
    }
    fn proc_interpreter(&self, pid: i64, launcher: &str) -> bool {
        self.plat.proc_interpreter(pid, Path::new(launcher))
    }
    fn kill_children(&self) -> usize {
        mm_read::kill_children()
    }
    fn tail(&self, file: &Path, offset: Option<u64>) -> Box<dyn TailFile> {
        Box::new(RealTail(mm_read::Tail::new(file, offset)))
    }
    fn descendants(&self, procs: &[Proc], root: i64) -> Vec<i64> {
        crate::pure::descendants(procs, root)
    }
}

/// One errors.log line (masked); a failure to write it is ignored (it is a note, never a reason to stop).
fn errors_line(text: &str) {
    if let Ok(p) = crate::files::dpath(&["state", "errors.log"]) {
        let now = mm_base::time::now_local(None);
        let _ = crate::files::append(&p, &crate::files::mask(&format!("{now} {text}")));
    }
}

// ------------------------------------------------------------------------------------------------ mm-jobs (C8)

/// A Python exception from mm-jobs as an MmError: the code is its class (errors.log shows `Class('text')`).
/// `mmrecover.paused_problem(mmrecover.read_paused())` for a [`Recovery::read_paused`] result: `Ok(Some(problem))`
/// for the error state (`mm_jobs::recover::PAUSED_BROKEN`: the file cannot be used, "maybe paused"), `Ok(None)` for a
/// usable record; any other error goes up.
pub fn paused_problem(r: &Result<Obj, MmError>) -> Result<Option<String>, MmError> {
    match r {
        Ok(_) => Ok(None),
        Err(e) if e.code == mm_jobs::recover::PAUSED_BROKEN => Ok(Some(e.what.clone())),
        Err(e) => Err(e.clone()),
    }
}

pub fn job_err(e: mm_jobs::JobError) -> MmError {
    MmError::new(e.class, e.msg, "see state/recovery.log")
}

fn opt_float(v: Option<f64>) -> Result<Value, MmError> {
    v.map_or(Ok(Value::Null), mm_base::pyjson::float_value)
}

/// The real [`Recovery`]: `mm_jobs::recover` on the real machine.
#[derive(Debug, Clone, Copy, Default)]
pub struct RealRecovery;

impl Recovery for RealRecovery {
    fn log(&self, line: &str, now: Option<f64>) -> Result<(), MmError> {
        mm_jobs::recover::log(line, now).map_err(job_err)
    }
    fn start_time(&self, pid: i64) -> Option<String> {
        mm_jobs::recover::start_time(&mm_jobs::SYSTEM, pid)
    }
    fn read_paused(&self) -> Result<Obj, MmError> {
        mm_jobs::recover::read_paused().map_err(job_err)
    }
    fn add_paused(&self, entries: &Obj) -> Result<(), MmError> {
        mm_jobs::recover::add_paused(entries).map_err(job_err)
    }
    fn drop_paused(&self, pids: &[String]) -> Result<(), MmError> {
        mm_jobs::recover::drop_paused(pids).map_err(job_err)
    }
    fn stop_process(&self, pid: i64, expected: &Value) -> Result<(), MmError> {
        mm_jobs::recover::signal_process(&mm_jobs::SYSTEM, pid, expected, mm_jobs::Sig::Stop)
            .map_err(job_err)
    }
    fn resume_paused(
        &self,
        why: &str,
        now: Option<f64>,
        legacy: Option<&Obj>,
    ) -> Result<Vec<i64>, MmError> {
        mm_jobs::recover::resume_paused(&mm_jobs::SYSTEM, why, now, legacy).map_err(job_err)
    }
    fn note_start(&self, now: f64, s: &Settings) -> Result<StartNote, MmError> {
        let n = mm_jobs::recover::note_start(&mm_jobs::SYSTEM, now, s).map_err(job_err)?;
        Ok(StartNote {
            starts: n.crash_loop.starts.into_iter().map(Value::Number).collect(),
            safe: n.crash_loop.safe,
            unclean: n.unclean,
        })
    }
    fn starting_status(&self, now: f64, mid: &str) -> Result<(), MmError> {
        mm_jobs::recover::starting_status(&mm_jobs::SYSTEM, now, Some(mid)).map_err(job_err)
    }
    fn start_ref(&self, now: f64) -> Result<Option<f64>, MmError> {
        mm_jobs::recover::start_ref(now).map_err(job_err)
    }
    fn note_clean_exit(&self) -> Result<(), MmError> {
        mm_jobs::recover::note_clean_exit(&mm_jobs::SYSTEM).map_err(job_err)
    }
    fn enter_safe(&self, reason: &str, now: f64, mid: &str) -> Result<(), MmError> {
        mm_jobs::recover::enter_safe(reason, now, Some(mid))
            .map(|_| ())
            .map_err(job_err)
    }
    fn mark_safe_slot_write(&self, text: &str) -> Result<(), MmError> {
        mm_jobs::recover::mark_safe_slot_write(text).map_err(job_err)
    }
    fn boot_facts(&self, expected_jobs: &[Value]) -> Result<Obj, MmError> {
        let out = &mm_jobs::SYSTEM;
        let mut m = Obj::new();
        m.insert(
            "boot_time".into(),
            opt_float(mm_jobs::recover::boot_time(out))?,
        );
        m.insert(
            "panics".into(),
            mm_jobs::recover::panic_names(out, None)
                .map_or(Value::Null, |v| v.into_iter().map(Value::from).collect()),
        );
        m.insert(
            "missing_jobs".into(),
            mm_jobs::recover::missing_jobs(out, expected_jobs)
                .into_iter()
                .map(Value::from)
                .collect(),
        );
        Ok(m)
    }
    fn boot_record(&self) -> Result<Option<Value>, MmError> {
        mm_jobs::recover::boot_record().map_err(job_err)
    }
    fn save_boot(&self, rec: &Obj) -> Result<(), MmError> {
        mm_jobs::recover::save_boot(rec).map_err(job_err)
    }
    fn stamp_watchdog(&self, now: f64) -> Result<(), MmError> {
        mm_jobs::recover::stamp_watchdog(now).map_err(job_err)
    }
    fn watchdog_age(&self, now: f64) -> Result<Option<f64>, MmError> {
        mm_jobs::recover::watchdog_age(now).map_err(job_err)
    }
    fn ping(&self, url: &str, timeout_s: f64) -> String {
        mm_jobs::recover::ping(url, timeout_s)
    }
    fn log_ping(&self, result: &str, now: f64) -> Result<(), MmError> {
        mm_jobs::recover::log_ping(result, now).map_err(job_err)
    }
    fn data_facts(&self) -> Result<(Option<bool>, Option<f64>), MmError> {
        let (ok, free) = mm_jobs::recover::data_facts().map_err(job_err)?;
        Ok((Some(ok), free))
    }
}

/// The hidden verb that runs the cache trim (`mm_jobs::cachetrim::cachetrim_main`, routed by the binary).
pub const CACHETRIM_VERB: &str = "__cachetrim";

/// This program's real, absolute path (Python `sys.executable`). E_EXE when it cannot be established (a binary
/// unlinked or replaced while it runs): never a bare `mm` that PATH would resolve to another program (R5 S2).
pub fn this_exe() -> Result<String, MmError> {
    let fail = |why: String| {
        MmError::new(
            "E_EXE",
            format!("cannot find the path of this program: {why}"),
            "start mm again from its installed path",
        )
    };
    let exe = std::env::current_exe().map_err(|e| fail(e.to_string()))?;
    let real =
        std::fs::canonicalize(&exe).map_err(|e| fail(format!("{}: {e}", exe.to_string_lossy())))?;
    if !real.is_absolute() || !real.is_file() {
        return Err(fail(format!("{} is not a file", real.to_string_lossy())));
    }
    real.into_os_string()
        .into_string()
        .map_err(|p| fail(format!("{} is not UTF-8", p.to_string_lossy())))
}

/// The real [`Deletes`]: `mm_jobs::delete` on the real machine; the cache trim is this program with
/// [`CACHETRIM_VERB`] (or the injected `cachetrim` argv prefix).
#[derive(Debug, Clone, Default)]
pub struct RealDeletes {
    /// None: [`this_exe`] and [`CACHETRIM_VERB`], found at each use (an error when the path is unknown).
    pub cachetrim: Option<Vec<String>>,
    /// Test seam (Python patches `mmdelete.cleanup_list` to raise): Some(text) makes the cleanup list fail with
    /// `RuntimeError(text)` instead of running.
    #[doc(hidden)]
    pub cleanup_list_fault: Arc<std::sync::Mutex<Option<String>>>,
    /// Test seam (Python patches `mmdelete.Run.cache_entries` to raise for one rule): Some((rule id, text)) makes
    /// that rule fail with `RuntimeError(text)`; the other rules still run.
    #[doc(hidden)]
    pub rule_fault: Arc<std::sync::Mutex<Option<(String, String)>>>,
}

impl Deletes for RealDeletes {
    fn pass(
        &self,
        s: &Settings,
        ctx: &DeleteCtx,
        enabled: bool,
        now: f64,
        live_spec: &Obj,
        mid: &str,
        with_list: bool,
    ) -> Result<DeletePass, MmError> {
        self.pass_hygiene(s, ctx, enabled, now, live_spec, mid, with_list, None)
    }
    fn pass_hygiene(
        &self,
        s: &Settings,
        ctx: &DeleteCtx,
        enabled: bool,
        now: f64,
        live_spec: &Obj,
        mid: &str,
        with_list: bool,
        hygiene: Option<&HygieneJob>,
    ) -> Result<DeletePass, MmError> {
        use mm_jobs::delete::{Ctx, Run, RunOpts, cleanup_list_with};
        let out = &mm_jobs::SYSTEM;
        let c = Ctx::new(out, ctx.cfg.clone(), &ctx.extra, None).map_err(job_err)?;
        let opts = RunOpts {
            enabled: Some(enabled),
            now: Some(now),
            live_spec: Some(live_spec.clone()),
            mid: Some(mid.to_string()),
            cache_entries_fault: self.rule_fault.lock().map_or(None, |f| f.clone()),
            ..RunOpts::default()
        };
        let mut run = Run::new(s, &c, out, opts).map_err(job_err)?;
        // a refused data folder fails the pass (R6 fix 6, Python's raise): Err here, so deletes_job writes no state
        run.all(None).map_err(job_err)?;
        let mut pass = DeletePass {
            would: Value::from(run.would),
            freed: Value::from(run.freed),
            lines: Vec::new(),
            link_skipped: run.link_skipped.iter().cloned().map(Value::from).collect(),
            errors: Vec::new(),
            list: None,
            data: None,
            ..DeletePass::default()
        };
        if with_list {
            // the hygiene survey (mmsuper.hygiene_survey): only for a profile with a stale or caches rule; a survey
            // that fails is one DELETES_FAILED (`hygiene`) and one KEEP line; the cleanup list still runs
            let hy = hygiene.filter(|h| mm_base::hygiene::has_hygiene(&h.profile));
            let sv = match hy {
                None => None,
                Some(h) => match mm_jobs::hygiene::survey(&h.profile, s, now, &c, out) {
                    Ok(sv) => Some(sv),
                    Err(e) => {
                        let why = mm_jobs::error_text(&e);
                        let guard = format!("hygiene survey failed: {why}");
                        run.log("KEEP", "hygiene", "-", None, &guard, "")
                            .map_err(job_err)?;
                        pass.survey_error = Some(why);
                        None
                    }
                },
            };
            let fault = self.cleanup_list_fault.lock().map_or(None, |f| f.clone());
            let got = match fault {
                Some(msg) => Err(mm_jobs::JobError::new("RuntimeError", msg)),
                None => cleanup_list_with(out, &c, now, true, sv.as_ref()),
            };
            pass.list = Some(match got {
                Ok(items) => Ok(items),
                Err(e) => {
                    // the rules above ran; DELETES_FAILED names the list, deletes.log has its KEEP line
                    let why = mm_jobs::error_text(&e);
                    let guard = format!("cleanup list failed: {why}");
                    run.log("KEEP", "cleanup_list", "-", None, &guard, "")
                        .map_err(job_err)?;
                    Err(why)
                }
            });
            if let (Some(sv), Some(h)) = (&sv, hy) {
                pass.hygiene = Some(mm_jobs::hygiene::summary(sv, now).map_err(job_err)?);
                // hygiene.scheduled: the reclaim itself runs in deletes_job, after state/cleanup-list.json (H2R2-3)
                pass.reclaim_due = h.reclaim;
            }
        }
        // the lines and the errors AFTER the cleanup list's KEEP line: its failed append is in run.errors too
        pass.lines = run.lines.clone();
        pass.errors = run
            .errors
            .iter()
            .map(|(r, e)| Value::Array(vec![r.clone(), Value::from(e.clone())]))
            .collect();
        // R7 item 1: the state files go through the folder this pass verified
        pass.data = Some(std::sync::Arc::new(run.take_root().map_err(job_err)?));
        Ok(pass)
    }
    fn cachetrim_argv(&self) -> Result<Vec<String>, MmError> {
        match &self.cachetrim {
            Some(v) => Ok(v.clone()),
            None => Ok(vec![this_exe()?, CACHETRIM_VERB.to_string()]),
        }
    }
}

/// `mmsuper.scheduled_reclaim(profile, s, lst, run)` (hygiene.scheduled): `mm reclaim --apply` after the
/// cleanup-list pass and its file (H2R2-3: `deletes_job` calls it after writing state/cleanup-list.json, as Python).
/// A refused run (exit 3 or 4) raises no new alert: its receipt and deletes.log lines say why, and Ok(None) is
/// returned. A run that fails gives Ok(Some((error_text, log_errors))): one DELETES_FAILED `reclaim`, after its KEEP
/// line `rule=reclaim ... guard=scheduled reclaim failed: <why>` in deletes.log; log_errors holds the
/// `["deletes.log", "not written: .."]` entry when that append failed (as in the pass, a failed append is no failure
/// of the job). Err: the data folder of that line is refused (the job fails, as the pass does).
#[allow(clippy::too_many_arguments)]
pub fn scheduled_reclaim(
    s: &Settings,
    ctx: &DeleteCtx,
    profile: &Obj,
    enabled: bool,
    now: f64,
    live_spec: &Obj,
    mid: &str,
) -> Result<Option<(String, Vec<Value>)>, MmError> {
    let out = &mm_jobs::SYSTEM;
    let opts = mm_jobs::hygiene::RunOpts {
        apply: true,
        ..mm_jobs::hygiene::RunOpts::default()
    };
    let Err(e) = mm_jobs::hygiene::run(profile, s, &opts, out) else {
        return Ok(None);
    };
    let why = mm_jobs::error_text(&e);
    let guard = format!("scheduled reclaim failed: {why}");
    // the deletes pass's Run, made again for its log line only (same data folder, machine id and time)
    let c = mm_jobs::delete::Ctx::new(out, ctx.cfg.clone(), &ctx.extra, None).map_err(job_err)?;
    let ropts = mm_jobs::delete::RunOpts {
        enabled: Some(enabled),
        now: Some(now),
        live_spec: Some(live_spec.clone()),
        mid: Some(mid.to_string()),
        ..mm_jobs::delete::RunOpts::default()
    };
    let mut run = mm_jobs::delete::Run::new(s, &c, out, ropts).map_err(job_err)?;
    run.log("KEEP", "reclaim", "-", None, &guard, "")
        .map_err(job_err)?;
    // a failed append is no failure of the job (the pass's rule): its [deletes.log, "not written: .."] entry
    let log_errors = run
        .errors
        .iter()
        .map(|(r, e)| Value::Array(vec![r.clone(), Value::from(e.clone())]))
        .collect();
    Ok(Some((why, log_errors)))
}

/// The real [`Service`]: `mm_jobs::service` on the real machine.
#[derive(Debug, Clone, Copy, Default)]
pub struct RealService;

impl Service for RealService {
    fn labels(&self, profile: &Obj) -> Result<(String, String), MmError> {
        mm_jobs::service::labels(profile).map_err(job_err)
    }
    fn is_loaded(&self, label: &str) -> Result<bool, MmError> {
        mm_jobs::service::is_loaded(&mm_jobs::SYSTEM, label)
    }
    fn bootstrap(&self, label: &str) -> Result<Option<i64>, MmError> {
        Ok(mm_jobs::service::bootstrap(&mm_jobs::SYSTEM, label)?.map(i64::from))
    }
    fn kickstart(&self, label: &str) -> Option<i64> {
        mm_jobs::service::kickstart(&mm_jobs::SYSTEM, label).map(i64::from)
    }
}

// ------------------------------------------------------------------------------------------------ mm-adapters (C9)

fn obj(v: Value) -> Obj {
    match v {
        Value::Object(m) => m,
        _ => Obj::new(),
    }
}

/// The launcher interpreter as a full path: Python's `sys.executable` is absolute, and on systemd the pause check
/// compares `/proc/<pid>/exe` with it. A bare name (C9's default `python3`) is looked up on PATH.
fn absolute_interpreter(mut argv: Vec<String>) -> Vec<String> {
    let Some(first) = argv.first_mut() else {
        return argv;
    };
    if !first.contains('/') {
        let found = std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|d| d.join(first.as_str()))
                .find(|c| c.is_file())
        });
        if let Some(f) = found {
            *first = f.to_string_lossy().into_owned();
        }
    }
    argv
}

/// [`QueueAdapter`] over `mm_adapters::Queue`.
#[derive(Debug, Clone)]
pub struct RealQueue(pub mm_adapters::queue_fifo::Queue);

impl QueueAdapter for RealQueue {
    fn slots_path(&self) -> PathBuf {
        self.0.slots_path()
    }
    fn history_log(&self) -> PathBuf {
        self.0.history_log()
    }
    fn sample_log(&self) -> PathBuf {
        self.0.sample_log()
    }
    fn last_sample(&self, now: f64) -> (Option<Obj>, Option<f64>) {
        let (s, age) = self.0.last_sample(now);
        (s.map(|s| obj(s.to_value())), age)
    }
    fn read(&self, now: f64) -> Result<Obj, String> {
        self.0
            .read(now)
            .map(|r| obj(r.to_value()))
            .map_err(|e| mm_jobs::JobError::os(&e, None).msg)
    }
    fn parse_history(&self, line: &str) -> Option<Obj> {
        mm_adapters::queue_fifo::parse_history_line(line).map(|r| obj(r.to_value()))
    }
    fn slot_file(&self, name: &str) -> PathBuf {
        self.0.slot_file(name)
    }
    fn launcher(&self) -> Vec<String> {
        self.0.launcher()
    }
    fn runs_launcher(&self, argv: Option<&[OsString]>, cwd: &dyn Fn() -> Option<String>) -> bool {
        let Some(argv) = argv else {
            return false;
        };
        let argv: Vec<String> = argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        self.0.runs_launcher(&argv, Some(cwd))
    }
    fn exclusive_argv(&self, cmd: &[String]) -> Vec<String> {
        self.0.exclusive_argv(cmd)
    }
    fn exclusive_env(&self) -> Vec<(String, String)> {
        self.0
            .exclusive_env()
            .iter()
            .map(|(k, v)| (k.clone(), mm_base::py::str_of(v)))
            .collect()
    }
    fn shared_argv(&self, cmd: &[String]) -> Vec<String> {
        self.0.shared_argv(cmd)
    }
    fn records(&self, _read: Option<&Value>, _s: &Settings, now: f64, part: &str) -> Vec<Value> {
        // the queue adapter has no resources(): no records
        mm_adapters::records(part, now, None)
    }
}

/// [`PoolAdapter`] over `mm_adapters::PoolAdapter`.
#[derive(Debug, Clone)]
pub struct RealPool(pub mm_adapters::PoolAdapter);

impl PoolAdapter for RealPool {
    fn id(&self) -> String {
        self.0.id().to_string()
    }
    fn scoped(&self) -> bool {
        self.0.scoped()
    }
    fn job(&self, _s: &Settings, now: f64) -> Result<Value, MmError> {
        self.0.job(&mm_read::SystemRunner, now)
    }
    fn settings(&self, s: &Settings) -> Settings {
        self.0.settings(s)
    }
    fn good_keys(&self, read: &Value) -> Vec<String> {
        self.0.good_keys(Some(read))
    }
    fn conditions(
        &self,
        read: Option<&Value>,
        s: &Settings,
        now: f64,
        owner: &str,
    ) -> Result<Vec<Condition>, MmError> {
        self.0.conditions(read, s, now, owner)
    }
    fn load_cache(&self) -> Option<Value> {
        self.0.load_cache()
    }
    fn supports_watch(&self) -> bool {
        self.0.supports_watch()
    }
    fn load_watch(&self) -> Option<Value> {
        // `read_json(pool.watch_file(), {}) or {}`
        let f = self.0.watch_file().ok()?;
        Some(mm_base::fs::read_json(&f).unwrap_or_else(|| Value::Object(Obj::new())))
    }
    fn owns(&self, key: &str) -> bool {
        self.0.owns(key)
    }
    fn status(
        &self,
        read: Option<&Value>,
        s: &Settings,
        now: f64,
        keys: &[String],
    ) -> Result<Obj, MmError> {
        let keys: Vec<Value> = keys.iter().cloned().map(Value::from).collect();
        self.0.status(read, s, now, &keys).map(obj)
    }
    fn records(&self, read: Option<&Value>, s: &Settings, now: f64, part: &str) -> Vec<Value> {
        let call = || self.0.resources(read, s, now);
        mm_adapters::records(part, now, Some(&call))
    }
}

/// [`DeliveryAdapter`] over `mm_adapters::Delivery`. It keeps the last usage read, which `records` hands to the
/// adapter's `resources` (the Python passes the dict on).
#[derive(Debug)]
pub struct RealDelivery {
    pub d: mm_adapters::Delivery,
    pub plat: &'static dyn mm_plat::Plat,
    last: std::sync::Mutex<Option<mm_adapters::Usage>>,
}

impl RealDelivery {
    pub fn new(d: mm_adapters::Delivery, plat: &'static dyn mm_plat::Plat) -> Self {
        Self {
            d,
            plat,
            last: std::sync::Mutex::new(None),
        }
    }
}

impl DeliveryAdapter for RealDelivery {
    fn cache_5m(&self, now: f64) -> Value {
        self.d.cache_5m(now).unwrap_or(Value::Null)
    }
    fn usage_file(&self) -> Option<PathBuf> {
        self.d.usage_file()
    }
    fn usage(&self, now: f64, s: &Settings) -> Option<Obj> {
        let u = self.d.usage(now, s);
        let out = u.as_ref().map(|u| obj(u.to_value()));
        if let Ok(mut last) = self.last.lock() {
            *last = u;
        }
        out
    }
    fn banner(&self, line: &str, enabled: bool) {
        self.d
            .banner(&mm_read::SystemRunner, self.plat, line, enabled);
    }
    fn open_tool_call(&self, now: f64) -> Result<Value, MmError> {
        match self.d.open_tool_call(now) {
            None => Ok(Value::Null),
            Some((v, age)) => Ok(Value::Array(vec![v, crate::pure::fnum(age)?])),
        }
    }
    fn jobs(&self) -> Vec<(i64, PathBuf)> {
        self.d
            .jobs()
            .into_iter()
            .map(|(pid, rc)| (pid, PathBuf::from(rc)))
            .collect()
    }
    fn records(&self, read: Option<&Value>, s: &Settings, now: f64, part: &str) -> Vec<Value> {
        let usage = if read.is_some() {
            self.last.lock().ok().and_then(|l| l.clone())
        } else {
            None
        };
        let call = || self.d.resources(usage.as_ref(), s, now);
        mm_adapters::records(part, now, Some(&call))
    }
}

/// The real [`Adapters`]: `mm_adapters::queue/pools/delivery(profile)`.
#[derive(Debug, Clone, Copy)]
pub struct RealAdapters {
    pub plat: &'static dyn mm_plat::Plat,
}

impl Default for RealAdapters {
    fn default() -> Self {
        Self {
            plat: mm_read::plat(),
        }
    }
}

impl Adapters for RealAdapters {
    fn queue(&self, profile: &Obj) -> Result<Option<Arc<dyn QueueAdapter>>, MmError> {
        Ok(mm_adapters::queue(profile)?.map(|q| {
            let interp = absolute_interpreter(q.interpreter.clone());
            Arc::new(RealQueue(q.with_interpreter(interp))) as Arc<dyn QueueAdapter>
        }))
    }
    fn pools(&self, profile: &Obj) -> Result<Vec<Arc<dyn PoolAdapter>>, MmError> {
        Ok(mm_adapters::pools(profile)?
            .into_iter()
            .map(|p| Arc::new(RealPool(p)) as Arc<dyn PoolAdapter>)
            .collect())
    }
    fn delivery(&self, profile: &Obj) -> Result<Option<Arc<dyn DeliveryAdapter>>, MmError> {
        Ok(mm_adapters::delivery(profile)?
            .map(|d| Arc::new(RealDelivery::new(d, self.plat)) as Arc<dyn DeliveryAdapter>))
    }
}

impl Deps {
    /// The real outside: mm-read / mm-plat, mm-jobs and mm-adapters on this machine.
    pub fn real() -> Deps {
        Deps {
            host: Arc::new(RealHost::default()),
            recovery: Arc::new(RealRecovery),
            deletes: Arc::new(RealDeletes::default()),
            adapters: Arc::new(RealAdapters::default()),
            service: Arc::new(RealService),
        }
    }
}
