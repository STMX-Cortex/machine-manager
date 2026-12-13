// SPDX-License-Identifier: Apache-2.0
//! `mmsuper.Supervisor`: readings, the machine state, the slot controller, the alerts, the deletes, the trim.
//!
//! One tick every schedule.tick_s. The slower jobs run on the first tick at or after their [schedule] interval.
//! Each tick writes status.json (the machine's status record and heartbeat) atomically. Safety actions are local
//! and never wait on the network; slow reads (sizes, the pools, the delete scan) run in worker threads. Observe mode
//! and the off switch turn every action into a logged WOULD line; a dry run reads live data and writes only into
//! its data folder.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use mm_alerts::conditions::{CondExt, Condition, Names, cond};
use mm_alerts::store::{AlertStore, DEFAULT_EXCLUDE};
use mm_alerts::{EvidenceHost, EvidenceQueue};
use mm_base::settings::SettingsFile;
use mm_base::{MmError, Settings, py};
use mm_decide::{CountInput, PyNum, Sample, SelfCheck, SelfInput, SelfState, SlotInput};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::ctlfile;
use crate::deps::{
    DeleteCtx, DeliveryAdapter, Deps, HygieneJob, Obj, PoolAdapter, Proc, QueueAdapter, TailFile,
    paused_problem,
};
use crate::files::{self, dpath, now_local};
use crate::jobs::{deletes_job_with, sizes_job};
use crate::kernel::{KernelStream, kernel_argv};
use crate::pauser::{Pauser, newest_busy};
use crate::pure::{
    self, cap_holds, critical, err_repr, f_of, fnum, fround, int_of, list_part, machine_facts,
    pause_readings_present, pid_list,
};
use crate::ready;
use crate::trim::Trim;
use crate::worker::Worker;
use crate::{FALLBACK_REPEAT, HELD_REBOOT_S, HELD_SELF_S, READY_KEY_PREFIX};

/// The supervisor's wall clock (Python `clock=time.time`).
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;
/// A memory sampler: `(now, ticks) -> (sample, ticks)`.
pub type Sampler =
    Box<dyn FnMut(f64, Option<Value>) -> Result<(Obj, Option<Value>), MmError> + Send>;
/// The boot facts seam: `{boot_time, panics, missing_jobs}`.
pub type BootFn = Box<dyn Fn() -> Result<Obj, MmError> + Send>;

/// The Supervisor's arguments after the profile (the Python keyword arguments and test seams).
pub struct Options {
    pub dry_run: bool,
    /// Start the kernel event stream (where the platform has `log`).
    pub kernel: bool,
    pub allow_live_slots: bool,
    pub clock: Option<Clock>,
    /// None: the platform's fast sampler (and the readings check may run).
    pub sampler: Option<Sampler>,
    pub sizes: bool,
    pub slow_jobs: bool,
    pub delete_extra: Vec<(String, String)>,
    pub check_readings: bool,
    pub boot: Option<BootFn>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            dry_run: false,
            kernel: true,
            allow_live_slots: false,
            clock: None,
            sampler: None,
            sizes: true,
            slow_jobs: true,
            delete_extra: Vec::new(),
            check_readings: true,
            boot: None,
        }
    }
}

impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Options")
            .field("dry_run", &self.dry_run)
            .field("kernel", &self.kernel)
            .finish_non_exhaustive()
    }
}

/// Result of one tick's `[user_yield]` step inside [`Supervisor::tick`].
struct UserYieldStep {
    cap: Option<i64>,
    why: Option<String>,
    deferred_state: Option<Obj>,
    clear_alert: bool,
    had_held: bool,
}

/// The supervisor's tick cache (Python `self.cache`).
#[derive(Debug, Default)]
pub struct Cache {
    pub history_hour: Vec<Obj>,
    pub kernel_events: Vec<Obj>,
    pub kills_held: Vec<(f64, String)>,
    pub refused: Vec<Obj>,
    /// (time, gap) of the last wake from sleep.
    pub resumed: Option<(f64, f64)>,
    /// Outer None: never read; inner None: ps failed.
    pub procs: Option<Option<Vec<Proc>>>,
    pub queue: Option<Obj>,
    /// Outer None: never read.
    pub disk: Option<Option<f64>>,
    pub top_outside: Value,
    pub slot_cpu: Value,
    pub fsev_mb: Value,
    pub on_ac: Value,
    pub stale_sources: Option<Obj>,
    pub recipient_wait: Value,
    pub jobs_dead: Value,
    pub usage: Option<Obj>,
    pub sizes: Option<Value>,
    pub github: Option<Value>,
    pub deletes: Option<Value>,
    /// Cached `[user_yield]` probe result (refreshed on `schedule.ps_s` when `user_yield.enabled` is true).
    pub user_yield_probe: Option<crate::user_yield::ProbeFacts>,
}

/// The supervisor.
pub struct Supervisor {
    pub p: Obj,
    pub mid: String,
    pub dry: bool,
    pub allow_live: bool,
    pub clock: Clock,
    /// None: the platform's sampler.
    pub sampler: Option<Sampler>,
    pub fallback: bool,
    pub check_on: bool,
    pub sizes: bool,
    pub queue: Option<Arc<dyn QueueAdapter>>,
    pub pools: Vec<Arc<dyn PoolAdapter>>,
    pub delivery: Option<Arc<dyn DeliveryAdapter>>,
    pub settings: SettingsFile,
    pub kernel: Option<KernelStream>,
    pub live_spec: Obj,
    /// controller.json.
    pub state: Obj,
    hist: Box<dyn TailFile>,
    kills: Box<dyn TailFile>,
    events: Box<dyn TailFile>,
    pub window: VecDeque<Obj>,
    ticks: Option<Value>,
    mono0: Instant,
    wall0: f64,
    pub started: f64,
    pub last: HashMap<String, f64>,
    pub cache: Cache,
    pub tick_n: i64,
    pub slow_jobs: bool,
    pub delete_ctx: DeleteCtx,
    pub bg: Worker<Value>,
    pub pool_workers: HashMap<String, Worker<Value>>,
    pub deletes: Worker<Value>,
    pub trim: Trim,
    pub pool_reads: HashMap<String, Option<Value>>,
    pub counts: Obj,
    pub free_pct: Value,
    pub self_state: SelfState,
    pub reading_problems: Vec<String>,
    pub ping: Worker<String>,
    pub facts: Obj,
    pub deps: Deps,
    /// `ctl_bad`: state/controller.json did not read and its copy is not yet kept (then it is never replaced, and
    /// no raise is made).
    pub ctl_bad: Option<CtlBad>,
    /// The IDLE_WITH_WORK timer's start (it outlives a restart in state/ready-work.json).
    pub ready_since: Option<f64>,
    /// Why state/ready-work.json does not read (READY_STALE:_state), or None.
    pub ready_error: Option<String>,
    /// The record's value (None: missing, or not read).
    pub ready_saved: Option<f64>,
    /// The last ready_work part (kept when a read fails unexpectedly).
    pub ready_last: Option<Value>,
    /// This tick's ready_work part for status.json.
    ready_status: Option<Value>,
    /// This tick's user_yield object for status.json.
    user_yield_status: Value,
    /// True once user_yield has run enabled (to write the IDLE banner once when toggled off; R2-11 N7).
    user_yield_was_enabled: bool,
    /// Last banner line written for user_yield.
    user_yield_banner_last: Option<String>,
    /// Last banner state written for user_yield.
    user_yield_banner_state: Option<String>,
    /// Last banner write timestamp (epoch s; R2-11 N7 60 s cadence).
    user_yield_banner_at: Option<f64>,
    /// Last banner error log timestamp (epoch s; R2-11 N7 600 s throttle).
    user_yield_banner_err_at: Option<f64>,
    /// Last failed banner write try (epoch s; at most one try per 60 s after a failure). None after a success.
    user_yield_banner_fail_at: Option<f64>,
    /// True once a disabled tick has run since the start (for the IDLE line on the first disabled tick).
    user_yield_disabled_seen: bool,
    /// True while the IDLE line is still to be written on disabled ticks (retried at most once per 60 s).
    user_yield_idle_pending: bool,
    /// The `[capacity]` settings of the last loaded tick (None = `capacity.enabled` false; U2 only reports).
    capacity_cfg: Option<mm_decide::CapacityConfig>,
    /// True once an unusable capacity host name was logged (one errors.log line per start).
    capacity_host_warned: bool,
    /// The `[transport]` settings of the last loaded tick (None = `transport.enabled` false: no probe, no key).
    transport_cfg: Option<mm_decide::TransportConfig>,
    /// Each configured peer with its in-memory link state (a restart starts every peer at UNKNOWN).
    transport_peers: Vec<(mm_decide::TransportPeer, mm_decide::PeerState)>,
    /// Test seams (the Python attributes the tests replace); the default is the real behaviour.
    #[doc(hidden)]
    pub seams: Seams,
}

/// The unreadable state/controller.json (`Supervisor.ctl_bad`): why it did not read and the bytes its copy keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CtlBad {
    pub why: String,
    pub data: Vec<u8>,
}

/// A write a test makes fail: `Some(error)` for a path whose write fails (`mock.patch.object(mmcore, "write_atomic",
/// ...)` / `append_line`).
#[doc(hidden)]
pub type FailWriteFn = Box<dyn Fn(&Path) -> Option<std::io::Error> + Send>;

/// Runs right after the ready-work folder is opened (a test seam).
#[doc(hidden)]
pub type ReadyOpenFn = Box<dyn FnMut(&Path) + Send>;

/// `mmdecide.slot_decide(state, inp, s)` replaced by a test.
#[doc(hidden)]
pub type SlotDecideFn = Box<
    dyn FnMut(Option<&Obj>, &SlotInput, &Settings) -> Result<mm_decide::SlotDecision, MmError>
        + Send,
>;

/// `[user_yield]` probe replaced by a test (called only when `user_yield.enabled` is true).
#[doc(hidden)]
pub type UserYieldProbeFn = Box<dyn FnMut() -> crate::user_yield::ProbeFacts + Send>;

/// `[transport]` probe round replaced by a test: (addresses, connect time limit) -> one (ok, elapsed ms) per
/// address, in order. Called only when `transport.enabled` is true, at most once per `transport.probe_s`.
#[doc(hidden)]
pub type TransportProbeFn =
    Box<dyn FnMut(&[std::net::SocketAddr], std::time::Duration) -> Vec<(bool, u64)> + Send>;

/// The legacy `[ci]` pool's worker (Python `sup.gh`).
#[doc(hidden)]
#[derive(Debug, Clone, Default, PartialEq)]
pub enum GhSeam {
    /// The real worker.
    #[default]
    Real,
    /// `sup.gh = None`: no read is taken or started.
    Off,
    /// `sup.gh = OneRead(rec)`: `take()` gives rec once, then nothing; `kick` starts nothing.
    OneRead(Option<Value>),
}

/// Test seams in place of what the Python tests replace on a Supervisor. Each `None`/default is the real code.
#[doc(hidden)]
#[derive(Default)]
pub struct Seams {
    /// `sup.deletes.kick = f`: f(enabled) -> started, in place of starting the deletes job.
    pub deletes_kick: Option<Box<dyn FnMut(bool) -> bool + Send>>,
    /// `sup.bg.kick = f`: f() -> started, in place of starting the sizes job.
    pub sizes_kick: Option<Box<dyn FnMut() -> bool + Send>>,
    /// `sup.gh = ...`.
    pub gh: GhSeam,
    /// `sup._control = lambda *a, **kw: None`: the slot controller does nothing.
    pub no_control: bool,
    /// `mmdecide.slot_decide = f`.
    pub slot_decide: Option<SlotDecideFn>,
    /// Writes of the ready-work feature that fail: state/ready-work.json (`mmready.save_since`) and state/errors.log
    /// (best effort, dropped).
    pub fail_write: Option<FailWriteFn>,
    /// Runs right after `mmready.scan` opened the folder (the Python test patches `os.open` to swap it then).
    pub ready_open: Option<ReadyOpenFn>,
    /// Replaces `[user_yield]` hardware/command probing (called only when `user_yield.enabled` is true).
    pub user_yield_probe: Option<UserYieldProbeFn>,
    /// Replaces the `[transport]` probe round `mm_read::transport_probe` (called only when `transport.enabled` is
    /// true). No test needs a real network.
    pub transport_probe: Option<TransportProbeFn>,
}

impl std::fmt::Debug for Seams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Seams")
            .field("deletes_kick", &self.deletes_kick.is_some())
            .field("sizes_kick", &self.sizes_kick.is_some())
            .field("gh", &self.gh)
            .field("no_control", &self.no_control)
            .field("slot_decide", &self.slot_decide.is_some())
            .field("fail_write", &self.fail_write.is_some())
            .field("ready_open", &self.ready_open.is_some())
            .field("user_yield_probe", &self.user_yield_probe.is_some())
            .field("transport_probe", &self.transport_probe.is_some())
            .finish()
    }
}

impl std::fmt::Debug for Supervisor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Supervisor")
            .field("mid", &self.mid)
            .field("tick_n", &self.tick_n)
            .finish_non_exhaustive()
    }
}

fn obj_of(v: Option<&Value>) -> Obj {
    match v {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    }
}

fn list_of(v: Option<&Value>) -> Vec<Value> {
    match v {
        Some(Value::Array(a)) => a.clone(),
        _ => Vec::new(),
    }
}

/// `len(x or [])` of a list value.
fn len_of(v: Option<&Value>) -> usize {
    match v {
        Some(Value::Array(a)) => a.len(),
        Some(Value::Object(m)) => m.len(),
        _ => 0,
    }
}

/// Python `float(v)` of a number or a numeric text.
fn py_float(v: &Value) -> Result<f64, MmError> {
    match v {
        Value::Number(n) => n.as_f64().ok_or_else(|| bad("a number out of range")),
        Value::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => py::parse_float(s).ok_or_else(|| {
            bad(&format!(
                "could not convert string to float: {}",
                py::repr_str(s)
            ))
        }),
        _ => Err(bad("float() argument must be a string or a number")),
    }
}

fn bad(what: &str) -> MmError {
    MmError::new("E_TICK", what, "see errors.log")
}

/// `os.path.realpath(p)`.
fn realpath(p: &str) -> String {
    mm_base::paths::realpath(p)
}

/// The text of a settings key (`s[key]`).
fn s_str(s: &Settings, key: &str) -> Result<String, MmError> {
    Ok(s.str(key)?.to_string())
}

/// A truthy settings value (`if s[key]:`).
fn s_true(s: &Settings, key: &str) -> Result<bool, MmError> {
    s.get(key)
        .map(py::truthy)
        .ok_or_else(|| MmError::new("E_SETTINGS", format!("missing setting {key}"), "mm check"))
}

/// `"%Y%m%d-%H%M%S"` local time of `t`.
fn stamp_name(t: f64) -> Result<String, MmError> {
    Ok(now_local(t)?.replace(['-', ':'], "").replace(' ', "-"))
}

/// The data folder's alert store with this clock.
fn store_with(s: Settings, mid: &str, clock: &Clock) -> Result<AlertStore, MmError> {
    let c = Arc::clone(clock);
    Ok(AlertStore::new(s, &mm_base::paths::data_dir()?, mid).with_clock(Box::new(move || c())))
}

/// The fallback settings for an alert store without valid settings.
pub fn fallback_settings() -> Settings {
    let mut m = Map::new();
    for (k, v) in FALLBACK_REPEAT {
        m.insert(k.to_string(), Value::from(v));
    }
    Settings::from_flat(m).unwrap_or_else(|_| Settings::defaults())
}

/// A raised condition with a command.
fn cmd(c: Condition, command: &str) -> Condition {
    c.command(Some(command.to_string()))
}

/// `mmcore.off_state()` / `safe_state()` with `mmcore.record_problem()`: the record and the reader's problem. A
/// control file that cannot be used counts as on (no automatic action): its record is
/// `mm_base::settings::control_broken_record` and the problem names the file (the JSON rule: a control file's read
/// error is never "file missing"; the problem never comes from a field of the user's file).
fn control(name: &str, flag: &str) -> (Option<Obj>, Option<String>) {
    match mm_base::settings::control_state(name, flag) {
        Ok(c) => (c.record, c.problem),
        Err(e) => {
            let p = format!("{name}: cannot be read ({})", e.code);
            (
                Some(mm_base::settings::control_broken_record(flag, &p)),
                Some(p),
            )
        }
    }
}

struct HostEvidence<'a>(&'a Deps);

impl EvidenceHost for HostEvidence<'_> {
    fn read_ps(&self) -> Option<Vec<mm_alerts::Proc>> {
        self.0.host.read_ps().map(|v| {
            v.iter()
                .map(|p| mm_alerts::Proc {
                    pid: int_of(p.get("pid")).unwrap_or(0),
                    ppid: int_of(p.get("ppid")).unwrap_or(0),
                    rss_mb: f_of(p.get("rss_mb")).unwrap_or(0.0),
                    cpu: f_of(p.get("cpu")).unwrap_or(0.0),
                    comm: p.get("comm").map_or_else(String::new, py::str_of),
                })
                .collect()
        })
    }
    fn evidence_argvs(&self) -> Vec<Vec<String>> {
        self.0.host.evidence_argvs()
    }
    fn run(&self, argv: &[String], timeout_s: f64) -> (Option<i64>, String) {
        self.0.host.run(argv, timeout_s)
    }
    fn platform(&self) -> String {
        self.0.host.platform()
    }
}

struct QueueEvidence<'a>(&'a dyn QueueAdapter);

impl EvidenceQueue for QueueEvidence<'_> {
    fn sample_log(&self) -> PathBuf {
        self.0.sample_log()
    }
    fn history_log(&self) -> PathBuf {
        self.0.history_log()
    }
    fn read(&self, now: f64) -> Result<Value, String> {
        self.0.read(now).map(Value::Object)
    }
}

/// The bytes of a link's line (`"symbolic link to %s\n" % os.readlink(f)`, encoded with "replace": each byte that
/// is not UTF-8 becomes `?`).
fn link_line(f: &Path) -> Vec<u8> {
    match std::fs::read_link(f) {
        Ok(t) => {
            use std::os::unix::ffi::OsStrExt;
            let mut out = String::from("symbolic link to ");
            for chunk in t.as_os_str().as_bytes().utf8_chunks() {
                out.push_str(chunk.valid());
                out.extend(std::iter::repeat_n('?', chunk.invalid().len()));
            }
            out.push('\n');
            out.into_bytes()
        }
        Err(e) => format!("symbolic link ({})\n", files::exc_name(&e)).into_bytes(),
    }
}

/// `_load_state`: state/controller.json. Only a real absence (no entry at all, not even a dangling link) is a first
/// start: {}. Anything else that is not a JSON object (a read error, a link, not a regular file, bad JSON) is not
/// "no record": the state starts fresh as `{"controller": {"raise_hold_since": now}}` and the caller keeps its bytes
/// (`keep_bad`: never replaced, never deleted) with the clock's `now`. A NaN, an infinity, a float beyond the float
/// range or a lone surrogate in the file makes it unreadable (`ValueError`; PORT.md exception 1).
fn load_state(clock: &Clock) -> Result<(Obj, Option<(CtlBad, f64)>), MmError> {
    let f = dpath(&["state", "controller.json"])?;
    if std::fs::symlink_metadata(&f).is_err() {
        return Ok((Map::new(), None));
    }
    let (data, mut why) = ctlfile::read_nofollow(&f);
    if why.as_deref() == Some("missing") {
        // gone since the lexists: no record
        return Ok((Map::new(), None));
    }
    if why.is_none() {
        let raw = data.as_deref().unwrap_or(&[]);
        why = Some(match std::str::from_utf8(raw) {
            Err(_) => "UnicodeDecodeError".into(),
            Ok(t) => match mm_base::pyjson::loads(t) {
                Ok(Value::Object(m)) => return Ok((m, None)),
                Ok(_) => "not a JSON object".into(),
                Err(e)
                    if e.code == "E_JSON"
                        && e.what.starts_with("maximum recursion depth exceeded") =>
                {
                    "RecursionError".into()
                }
                Err(e) if e.code == "E_JSON" => "JSONDecodeError".into(),
                Err(_) => "ValueError".into(),
            },
        });
    }
    let why = why.unwrap_or_default();
    let data = if why == "a link" {
        link_line(&f)
    } else if data.is_none() || why == "not a regular file" {
        format!("{why}\n").into_bytes()
    } else {
        data.unwrap_or_default()
    };
    let now = clock();
    let mut st = Map::new();
    st.insert("controller".into(), json!({"raise_hold_since": fnum(now)?}));
    Ok((st, Some((CtlBad { why, data }, now))))
}

impl Supervisor {
    /// `Supervisor(profile, ...)`: reads controller.json, opens the log tails, resumes what an earlier run left
    /// paused, and checks for a reboot.
    pub fn new(profile: Obj, opts: Options, deps: Deps) -> Result<Supervisor, MmError> {
        let mid = mm_base::profile::machine_id(Some(&profile));
        let clock: Clock = opts.clock.unwrap_or_else(|| Arc::new(mm_base::time::now));
        let check_on = opts.check_readings && opts.sampler.is_none();
        let queue = deps.adapters.queue(&profile)?;
        let pools = deps.adapters.pools(&profile)?;
        let delivery = deps.adapters.delivery(&profile)?;
        let settings = SettingsFile::new(None, queue.as_ref().map(|q| q.slots_path()))?;
        let kernel = match deps.host.kernel_log() {
            Some(log) if opts.kernel => {
                let h = Arc::clone(&deps.host);
                Some(KernelStream::new(
                    kernel_argv(&log),
                    Arc::new(move |l: &str| h.parse_kernel_line(l)),
                    Arc::clone(&clock),
                ))
            }
            _ => None,
        };
        // `profile.get("live_tools") or {}`; a truthy value that is not a table is no empty guard (R4 B7): it is
        // marked, and every live-tool check (the delete passes, the cache trim) refuses it, where Python's
        // spec.get raises before any action
        let live_spec = match profile.get("live_tools").filter(|v| py::truthy(v)) {
            None => Obj::new(),
            Some(Value::Object(m)) => m.clone(),
            Some(_) => {
                let mut m = Obj::new();
                m.insert(
                    mm_jobs::outside::LIVE_INVALID.into(),
                    Value::from("not a table of names, suffixes and path_regexes"),
                );
                m
            }
        };
        let (mut state, ctl_bad) = load_state(&clock)?;
        let offs = obj_of(state.get("offsets"));
        state.insert("offsets".into(), Value::Object(offs.clone()));
        let start = |file: &Path, saved: Option<&Value>| -> Option<u64> {
            match saved.and_then(Value::as_u64) {
                Some(o) => Some(o),
                // first start: the end of a file that exists, 0 for a file not made yet
                None => Some(std::fs::metadata(file).map_or(0, |m| m.len())),
            }
        };
        let hf = queue
            .as_ref()
            .map_or_else(|| PathBuf::from("/nonexistent"), |q| q.history_log());
        let kills_log = obj_of(profile.get("memory_guard"))
            .get("kills_log")
            .filter(|v| py::truthy(v))
            .map_or_else(|| "/nonexistent".to_string(), py::str_of);
        let kf = PathBuf::from(mm_base::paths::expand(&kills_log, &[]));
        let ef = dpath(&["state", "events.jsonl"])?;
        let hist = deps.host.tail(&hf, start(&hf, offs.get("history")));
        let kills = deps.host.tail(&kf, start(&kf, offs.get("kills")));
        let events = deps.host.tail(&ef, start(&ef, offs.get("events")));
        let wall0 = clock();
        let delete_ctx = DeleteCtx {
            cfg: obj_of(profile.get("deletes")),
            extra: opts.delete_extra,
        };
        let pool_workers = pools.iter().map(|p| (p.id(), Worker::new())).collect();
        let trim = Trim::new(
            queue.clone(),
            obj_of(profile.get("trim")),
            live_spec.clone(),
            &mid,
            Arc::clone(&deps.host),
            deps.deletes.cachetrim_argv(),
        );
        let pool_reads: HashMap<String, Option<Value>> =
            pools.iter().map(|p| (p.id(), p.load_cache())).collect();
        let mut cache = Cache::default();
        if let Some(first) = pools.first()
            && !first.scoped()
        {
            cache.github = pool_reads.get(&first.id()).cloned().flatten();
        }
        cache.deletes = files::read_json(&dpath(&["state", "deletes-last.json"])?)?;
        let counts = match files::read_json(&dpath(&["state", "counts.json"])?)? {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        };
        let sdir = dpath(&["state"])?;
        std::fs::create_dir_all(&sdir).map_err(|e| files::io_err(&sdir, &e))?;
        if !state.contains_key("held") {
            state.insert("held".into(), json!({}));
        }
        let facts = machine_facts(deps.host.as_ref())?;
        let mut sup = Supervisor {
            p: profile,
            mid,
            dry: opts.dry_run,
            allow_live: opts.allow_live_slots,
            clock,
            sampler: opts.sampler,
            fallback: false,
            check_on,
            sizes: opts.sizes,
            queue,
            pools,
            delivery,
            settings,
            kernel,
            live_spec,
            state,
            hist,
            kills,
            events,
            window: VecDeque::new(),
            ticks: None,
            mono0: Instant::now(),
            wall0,
            started: wall0,
            last: HashMap::new(),
            cache,
            tick_n: 0,
            slow_jobs: opts.slow_jobs,
            delete_ctx,
            bg: Worker::new(),
            pool_workers,
            deletes: Worker::new(),
            trim,
            pool_reads,
            counts,
            free_pct: Value::Null,
            self_state: SelfState::default(),
            reading_problems: Vec::new(),
            ping: Worker::new(),
            facts,
            deps,
            ctl_bad: None,
            ready_since: None,
            ready_error: None,
            ready_saved: None,
            ready_last: None,
            ready_status: None,
            user_yield_status: mm_decide::user_yield_off_status(),
            user_yield_was_enabled: false,
            user_yield_banner_last: None,
            user_yield_banner_state: None,
            user_yield_banner_at: None,
            user_yield_banner_err_at: None,
            user_yield_banner_fail_at: None,
            user_yield_disabled_seen: false,
            user_yield_idle_pending: false,
            capacity_cfg: None,
            capacity_host_warned: false,
            transport_cfg: None,
            transport_peers: Vec::new(),
            seams: Seams::default(),
        };
        if let Some((bad, now)) = ctl_bad {
            sup.ctl_bad = Some(bad);
            sup.keep_bad(now)?;
        }
        // the IDLE_WITH_WORK timer: its start outlives a restart (an unreadable record is kept)
        (sup.ready_since, sup.ready_error) = ready::load_since();
        sup.ready_saved = sup.ready_since;
        // every start: no process stays stopped by an earlier run (a crash or a kill during a pause)
        let legacy = sup.state.shift_remove("paused");
        let legacy_obj = legacy
            .as_ref()
            .and_then(Value::as_object)
            .filter(|m| !m.is_empty());
        let legacy_truthy = legacy.as_ref().is_some_and(py::truthy);
        // a record that cannot be used is "maybe paused": resume_paused refuses it and continues only legacy pids
        let rec = sup.deps.recovery.read_paused();
        let any = match paused_problem(&rec)? {
            Some(_) => true,
            None => !rec?.is_empty(),
        };
        if any || legacy_truthy {
            let got = sup.deps.recovery.resume_paused("start", None, legacy_obj)?;
            let line = format!(
                "{} RESUME pids {} (start)",
                now_local(sup.wall0)?,
                pid_list(&got)
            );
            sup.log_decision(&line)?;
        }
        sup.boot_check(opts.boot.as_ref())?;
        Ok(sup)
    }

    /// An event alert raised on every tick until `until` (kept in controller.json, so it outlives a restart).
    pub fn hold(
        &mut self,
        key: &str,
        name: &str,
        level: &str,
        text: &str,
        until: f64,
        command: Option<&str>,
    ) -> Result<(), MmError> {
        if !matches!(self.state.get("held"), Some(Value::Object(_))) {
            self.state.insert("held".into(), json!({}));
        }
        if let Some(Value::Object(h)) = self.state.get_mut("held") {
            h.insert(
                key.into(),
                json!({"name": name, "level": level, "text": text, "until": fnum(until)?, "command": command}),
            );
        }
        Ok(())
    }

    /// controller.json. While the unreadable original is not yet kept (ctl_bad), the copy is tried again and the
    /// file is never replaced before it works.
    pub fn save_state(&mut self) -> Result<(), MmError> {
        if self.ctl_bad.is_some() {
            let now = (self.clock)();
            self.keep_bad(now)?;
            if self.ctl_bad.is_some() {
                return Ok(());
            }
        }
        files::write(
            &dpath(&["state", "controller.json"])?,
            &files::dumps_sorted(&Value::Object(self.state.clone())),
        )
    }

    fn errors_log(&self, line: &str) {
        if let Ok(p) = dpath(&["state", "errors.log"]) {
            if self
                .seams
                .fail_write
                .as_ref()
                .is_some_and(|f| f(&p).is_some())
            {
                return;
            }
            let _ = files::append(&p, &files::mask(line));
        }
    }

    /// One try to keep the unreadable controller.json (`_keep_bad`) as a copy, with its SLOT_STATE text.
    fn keep_bad(&mut self, now: f64) -> Result<(), MmError> {
        let Some(bad) = self.ctl_bad.clone() else {
            return Ok(());
        };
        let folder = dpath(&["state"])?;
        let (name, err) = ctlfile::keep_copy_seam(&folder, "controller.json.unreadable", &bad.data);
        let text = match name {
            Some(name) => {
                self.ctl_bad = None;
                if let Some(Value::Object(ctl)) = self.state.get_mut("controller") {
                    // one full hold from the time the fresh record may be written
                    ctl.insert("raise_hold_since".into(), fnum(now)?);
                }
                format!(
                    "state/controller.json unreadable ({}), kept as state/{name}; a fresh record starts, no raise \
                     for one full hold (slots.raise_hold_after_down_minutes)",
                    bad.why
                )
            }
            None => format!(
                "state/controller.json unreadable ({}), its copy failed ({}); the file is kept and not replaced, \
                 no raise until the copy works (tried each tick)",
                bad.why,
                err.unwrap_or_default()
            ),
        };
        self.slot_state_alert(now, &text, "SLOT_STATE", "mm explain SLOT_STATE")
    }

    /// SLOT_STATE (ATTENTION, held HELD_SELF_S): the slot controller's state was invalid or unreadable and was
    /// repaired (or, while its copy fails, is kept); SLOT_STATE:pin: override.json is not a valid pin
    /// (`mm_decide::slot_pin`), so no pin is used. One recovery-log line per new text.
    fn slot_state_alert(
        &mut self,
        now: f64,
        text: &str,
        key: &str,
        command: &str,
    ) -> Result<(), MmError> {
        let same = obj_of(obj_of(self.state.get("held")).get(key))
            .get("text")
            .and_then(Value::as_str)
            == Some(text);
        self.hold(
            key,
            "SLOT_STATE",
            "ATTENTION",
            text,
            now + HELD_SELF_S,
            Some(command),
        )?;
        if !same {
            // a copy that keeps failing raises it on every tick: one log line per new text
            self.deps
                .recovery
                .log(&format!("SLOT_STATE {text}"), Some(now))?;
        }
        Ok(())
    }

    /// A GREEN raise the hysteresis refused (`mmdecide.raise_hold`): one HOLD decision line, at most once per 10 min
    /// while the same kind of hold lasts (the text without its numbers); a new kind logs at once.
    fn log_hold(&mut self, now: f64, cur: i64, held: Option<&str>) -> Result<(), MmError> {
        let Some(held) = held.filter(|h| !h.is_empty()) else {
            self.state.shift_remove("raise_held");
            return Ok(());
        };
        let kind: String = held
            .chars()
            .filter(|c| !(c.is_ascii_digit() || *c == '.'))
            .collect();
        let last = obj_of(self.state.get("raise_held").filter(|v| py::truthy(v)));
        if last.get("kind").and_then(Value::as_str) == Some(kind.as_str())
            && now - f_of(last.get("at")).unwrap_or(0.0) < 600.0
        {
            return Ok(());
        }
        self.state
            .insert("raise_held".into(), json!({"kind": kind, "at": fnum(now)?}));
        self.log_decision(&format!("{} HOLD slots {cur}: {held}", now_local(now)?))
    }

    /// One errors.log line for the ready-work feature, best effort.
    fn ready_log(&self, now: f64, text: &str) {
        if let Ok(t) = now_local(now) {
            self.errors_log(&format!("{t} {text}"));
        }
    }

    /// The snapshot's ready_work part (`_ready_read`), or None when the feature is off. Never fails out of the tick:
    /// an error is logged and the last part stays (so its alerts neither flap nor clear).
    fn ready_work(&mut self, now: f64, s: &Settings, q: Option<&Obj>) -> Option<Value> {
        match self.ready_read(now, s, q) {
            Ok(v) => self.ready_last = v,
            Err(e) => self.ready_log(now, &format!("ready-work {}", err_repr(&e))),
        }
        self.ready_last.clone()
    }

    /// `mmready.save_since` through the fail_write seam.
    fn ready_save(&self, since: Option<f64>) -> Result<(), MmError> {
        let p = ready::state_file()?;
        if let Some(e) = self.seams.fail_write.as_ref().and_then(|f| f(&p)) {
            return Err(files::io_err(&p, &e));
        }
        ready::save_since(since)
    }

    /// `mmready.scan`, `mmdecide.ready_free` and `ready_since`; None when the profile names no ready_work_dir or
    /// nothing is at it. A reading only: the same in every mode. Before every write of the timer record it is read
    /// again: a record that exists but does not read is kept unchanged (READY_STALE:_state), and the timer runs in
    /// memory.
    fn ready_read(
        &mut self,
        now: f64,
        s: &Settings,
        q: Option<&Obj>,
    ) -> Result<Option<Value>, MmError> {
        let folder = ready::folder(&self.p);
        let expected: Vec<String> =
            list_of(self.p.get("ready_work_owners").filter(|v| py::truthy(v)))
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
        let stale = s.num("ready_work.stale_minutes")?;
        let found = match self.seams.ready_open.as_mut() {
            Some(f) => ready::scan_with(folder.as_deref(), now, stale, &expected, Some(f.as_mut())),
            None => ready::scan(folder.as_deref(), now, stale, &expected),
        };
        let busy = Value::from(len_of(q.and_then(|q| q.get("busy"))));
        let free = mm_decide::ready_free(self.state.get("virtual_slots"), Some(&busy))?;
        let ready_units = found.as_ref().map_or(0, ready::ReadyScan::ready);
        self.ready_since = if found.is_some() {
            mm_decide::ready_since(self.ready_since, free, ready_units, now)
        } else {
            None
        };
        if self.ready_error.is_some() || self.ready_since != self.ready_saved {
            let (saved, err) = ready::load_since();
            self.ready_error = err;
            if self.ready_error.is_none() {
                self.ready_saved = saved;
                if self.ready_since != saved {
                    match self.ready_save(self.ready_since) {
                        Ok(()) => self.ready_saved = self.ready_since,
                        // the timer still runs in memory; the next tick tries again
                        Err(e) => {
                            self.ready_log(now, &format!("ready-work state {}", err_repr(&e)))
                        }
                    }
                }
            }
        }
        let Some(found) = found else {
            return Ok(None);
        };
        let mut m = found.to_map()?;
        m.insert("free".into(), Value::from(free));
        m.insert("ready".into(), Value::from(ready_units));
        m.insert(
            "state_error".into(),
            self.ready_error.clone().map_or(Value::Null, Value::from),
        );
        m.insert(
            "idle_minutes".into(),
            self.ready_since
                .map_or(Ok(Value::Null), |t| fnum((now - t) / 60.0))?,
        );
        Ok(Some(Value::Object(m)))
    }

    /// IDLE_WITH_WORK and READY_WORK_STALE clear on the first tick their condition is false (not after
    /// repeat.clear_after_minutes, like the other alerts).
    fn ready_clear(&self, store: &mut AlertStore, active_before: &BTreeSet<String>, now: f64) {
        for key in active_before {
            if (key == "IDLE_WITH_WORK" || key.starts_with(READY_KEY_PREFIX))
                && !store.seen.contains(key)
                && let Err(e) = store.clear(key)
            {
                // never stop a tick; the general clear rule still clears them later
                self.ready_log(now, &format!("ready-work clear {}", err_repr(&e)));
                return;
            }
        }
    }

    /// At start: a reboot since the last run gives MAC_REBOOTED (mmdecide.reboot_check).
    fn boot_check(&mut self, boot: Option<&BootFn>) -> Result<(), MmError> {
        let now = self.wall0;
        let got = match boot {
            Some(f) => f(),
            None => {
                let rec = obj_of(self.p.get("recovery"));
                let jobs = list_of(rec.get("expected_jobs"));
                self.deps.recovery.boot_facts(&jobs)
            }
        };
        let mut cur = match got {
            Ok(c) => c,
            Err(e) => {
                // the check must never stop the start
                self.errors_log(&format!("{} boot check {}", now_local(now)?, err_repr(&e)));
                return Ok(());
            }
        };
        cur.insert("now".into(), fnum(now)?);
        let mut prev = self.deps.recovery.boot_record()?;
        let last = obj_of(files::read_json(&dpath(&["status.json"])?)?.as_ref());
        if let Some(Value::Object(p)) = prev.as_mut() {
            for (k, src) in [
                ("last_tick", "time"),
                ("last_state", "state"),
                ("last_slots", "slots"),
            ] {
                p.insert(k.into(), last.get(src).cloned().unwrap_or(Value::Null));
            }
        }
        let prev_obj = prev.as_ref().and_then(Value::as_object);
        if let Some(r) = mm_decide::reboot_check(prev_obj, &cur)? {
            let f = dpath(&["state", &format!("reboot-{}.json", stamp_name(now)?)])?;
            let mut rec = obj_of(Some(&r.to_value()));
            rec.insert("previous".into(), prev.clone().unwrap_or(Value::Null));
            rec.insert("current".into(), Value::Object(cur.clone()));
            let doc = mm_base::profile::stamp(&rec, None, Some(&self.mid));
            files::write(&f, &files::dumps_sorted_indent1(&Value::Object(doc)))?;
            self.hold(
                "MAC_REBOOTED",
                "MAC_REBOOTED",
                &r.level,
                &r.text,
                now + HELD_REBOOT_S,
                Some("mm explain MAC_REBOOTED"),
            )?;
            let base = f
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            self.deps
                .recovery
                .log(&format!("MAC_REBOOTED {} ({base})", r.text), Some(now))?;
        }
        let mut panics = cur.get("panics").cloned().unwrap_or(Value::Null);
        if panics.is_null()
            && let Some(p) = prev_obj
        {
            // unreadable now: keep the names seen before
            panics = p.get("panics").cloned().unwrap_or(Value::Null);
        }
        if !py::truthy(&panics) {
            panics = json!([]);
        }
        let mut rec = Map::new();
        rec.insert(
            "boot_time".into(),
            cur.get("boot_time").cloned().unwrap_or(Value::Null),
        );
        rec.insert("panics".into(), panics);
        rec.insert("seen".into(), fnum(now)?);
        self.deps.recovery.save_boot(&rec)
    }

    /// `mmdecide.self_check` on this tick's facts; the caller acts on "restart".
    pub fn check_self(&mut self, tick_s: f64, tick_errors: i64) -> Result<SelfCheck, MmError> {
        let Some(s) = self.settings.load(true).cloned() else {
            return Ok(SelfCheck {
                state: self.self_state,
                action: "ok".into(),
                reasons: Vec::new(),
            });
        };
        let now = (self.clock)();
        let me = i64::from(std::process::id());
        let mut rss = None;
        if let Some(Some(procs)) = &self.cache.procs {
            for p in procs {
                if int_of(p.get("pid")) == Some(me) {
                    rss = f_of(p.get("rss_mb"));
                }
            }
        }
        let (writable, free) = self.deps.recovery.data_facts()?;
        let safe = control("safe.json", "safe").0;
        let slot_changes: Vec<f64> = list_of(self.state.get("slot_changes"))
            .iter()
            .filter_map(Value::as_f64)
            .collect();
        let (cleared, problem) = self.deps.recovery.read_clear()?;
        if let Some(problem) = problem
            && now - f_of(self.state.get("clear_unreadable_at")).unwrap_or(0.0) >= 600.0
        {
            self.state.insert("clear_unreadable_at".into(), fnum(now)?);
            let line = format!(
                "SELF-CHECK clear record unreadable ({problem}); every slot change of the hour counts"
            );
            self.deps.recovery.log(&line, Some(now))?;
            self.log_decision(&format!("{} {line}", now_local(now)?))?;
        }
        #[allow(clippy::cast_precision_loss)]
        let inp = SelfInput {
            now,
            rss_mb: rss,
            tick_s,
            tick_errors: tick_errors as f64,
            reading_problems: self.reading_problems.clone(),
            data_writable: writable,
            data_free_mb: free,
            slot_changes,
            safe: safe.is_some(),
            cleared_at: cleared,
        };
        let r = mm_decide::self_check(&self.self_state, &inp, &s)?;
        self.self_state = r.state;
        let why = r.reasons.join("; ");
        match r.action.as_str() {
            "restart" => {
                self.deps
                    .recovery
                    .log(&format!("SELF RESTART: {why}"), Some(now))?;
                self.hold(
                    "SELF_RESTART",
                    "SELF_RESTART",
                    "ACTION",
                    &format!("machine-manager restarted itself: {why}"),
                    now + HELD_SELF_S,
                    Some("mm status"),
                )?;
                self.deps
                    .recovery
                    .resume_paused("self restart", Some(now), None)?;
                self.save_state()?;
            }
            "safe" => {
                self.deps
                    .recovery
                    .enter_safe(&format!("self-check: {why}"), now, &self.mid)?;
                self.deps
                    .recovery
                    .resume_paused("safe mode", Some(now), None)?;
            }
            "alert" => {
                self.hold(
                    "SELF_CHECK",
                    "SELF_CHECK",
                    "ATTENTION",
                    &format!("self-check in safe mode: {why}"),
                    now + HELD_SELF_S,
                    Some("mm on"),
                )?;
                self.save_state()?;
            }
            _ => {}
        }
        Ok(r)
    }

    /// True on the first tick at or after `every` s since the job last ran (always on its first tick).
    pub fn due(&mut self, name: &str, every: f64, now: f64) -> bool {
        if now - self.last.get(name).copied().unwrap_or(mm_decide::FAR_PAST) >= every {
            self.last.insert(name.to_string(), now);
            return true;
        }
        false
    }

    /// One decisions.log line (masked part by part, so agent values keep their quotes).
    pub fn log_decision(&self, line: &str) -> Result<(), MmError> {
        files::append(
            &dpath(&["state", "decisions.log"])?,
            &mm_base::text::mask_keep_quotes(line),
        )
    }

    /// One tick.
    pub fn tick(&mut self) -> Result<(), MmError> {
        let now = (self.clock)();
        let mono = Instant::now();
        self.tick_n = self.tick_n.saturating_add(1);
        let Some(s) = self.settings.load(true).cloned() else {
            let mut st = store_with(fallback_settings(), &self.mid, &self.clock)?;
            st.begin();
            let problem = self.settings.problem.clone().unwrap_or_default();
            st.raise_(&cmd(
                cond(
                    "SETTINGS_BAD",
                    "SETTINGS_BAD",
                    "ACTION",
                    format!("settings invalid and no last good values: the tool reads and controls nothing: {problem}"),
                ),
                "mm check",
            ))?;
            return self.status(
                now,
                "UNKNOWN",
                &["no valid settings".into()],
                None,
                None,
                "no valid settings",
                None,
            );
        };
        let mut store = store_with(s.clone(), &self.mid, &self.clock)?;
        store.begin();
        // [capacity] (U2): report only. A setting that cannot be read means no capacity key; a host key that does
        // not match the pattern omits it too (one errors.log line per start).
        self.capacity_cfg = mm_decide::CapacityConfig::from_settings(&s).ok().flatten();
        if let Some(cfg) = &self.capacity_cfg
            && !self.capacity_host_warned
        {
            let probe = mm_decide::CapacityInput {
                machine_id: self.mid.clone(),
                ..mm_decide::CapacityInput::default()
            };
            if let Err(e) = mm_decide::capacity_host(&probe, cfg) {
                self.capacity_host_warned = true;
                self.errors_log(&format!(
                    "{} capacity omitted: {}",
                    now_local(now)?,
                    err_repr(&e)
                ));
            }
        }
        // [transport] (U3): a reading in every mode (act, observe, off, safe, dry run); report only
        self.transport_round(&s, now);
        let mut snap = Map::new();
        let (off, off_problem) = control("off.json", "off");
        let (safe, safe_problem) = control("safe.json", "safe");
        let observe = s_true(&s, "mode.observe")?;
        // a control file that cannot be used: no slot write at all, as for the off switch
        let writes_on = !observe && off.is_none() && !self.dry && safe_problem.is_none();
        let actions_on = writes_on && safe.is_none();
        snap.insert("off".into(), off.clone().map_or(Value::Null, Value::Object));
        // sleep detection: the wall clock moved more than the monotonic clock
        let wall_d = now - self.wall0;
        let mono_d = mono.duration_since(self.mono0).as_secs_f64();
        self.wall0 = now;
        self.mono0 = mono;
        if wall_d - mono_d > s.num("other.resume_gap_s")? {
            self.cache.resumed = Some((now, wall_d - mono_d));
        }
        if let Some((t, gap)) = self.cache.resumed
            && now - t < 1800.0
        {
            snap.insert("resumed_gap_s".into(), fnum(gap)?);
        }

        // the macOS change check: at start and every schedule.readings_check_hours
        if self.check_on
            && self.due(
                "readings_check",
                s.num("schedule.readings_check_hours")? * 3600.0,
                now,
            )
        {
            let bad = match self.deps.host.check_readings(now) {
                Ok(b) => b,
                Err(e) => vec![format!("check failed: {}", err_repr(&e))],
            };
            self.state.insert(
                "readings_check".into(),
                json!({"time": fnum(now)?, "problems": bad}),
            );
            self.fallback = !bad.is_empty();
            if !bad.is_empty() {
                self.log_decision(&format!(
                    "{} READINGS_MISMATCH {}: the fallback sampler is on",
                    now_local(now)?,
                    bad.join("; ")
                ))?;
            }
        }
        let mismatch = obj_of(self.state.get("readings_check"))
            .get("problems")
            .filter(|v| py::truthy(v))
            .cloned()
            .unwrap_or_else(|| json!([]));
        snap.insert("readings_mismatch".into(), mismatch);

        // fast memory sample, every tick
        let ticks = self.ticks.take();
        let (sample, t2) = if self.fallback {
            self.deps.host.command_sample(now, ticks)?
        } else if let Some(f) = self.sampler.as_mut() {
            f(now, ticks)?
        } else {
            self.deps.host.memory_sample(now, ticks)?
        };
        self.ticks = t2;
        let mut sample = mm_decide::linux_sample(&sample, &s)?;
        let sys = sample.shift_remove("sys_pct").unwrap_or(Value::Null);
        sample.insert("sys_pct_interval".into(), sys);
        self.reading_problems = mm_decide::sample_problems(&sample);
        if let Some(fx) = sample.shift_remove("sys_pct_fixture") {
            sample.insert("sys_pct".into(), fx);
        }
        let (lp, ll_age) = match &self.queue {
            Some(q) => q.last_sample(now),
            None => (None, None),
        };
        // the sys rule uses the queue sampler's top-based value (the measure its thresholds use) when fresh
        if !sample.contains_key("sys_pct") {
            let v = match (&lp, ll_age) {
                (Some(lp), Some(age)) if !lp.is_empty() && age < 150.0 => {
                    lp.get("sys_pct").cloned().unwrap_or(Value::Null)
                }
                _ if self.queue.is_some() && !sample.get("linux").is_some_and(py::truthy) => {
                    Value::Null
                }
                _ => sample
                    .get("sys_pct_interval")
                    .cloned()
                    .unwrap_or(Value::Null),
            };
            sample.insert("sys_pct".into(), v);
        }
        self.window.push_back(sample.clone());
        while self
            .window
            .front()
            .is_some_and(|w| now - pure::sample_t(w) > 1900.0)
        {
            self.window.pop_front();
        }
        let win: Vec<Obj> = self.window.iter().cloned().collect();

        // kernel events (held 30 min for the alert, 2 min for RED)
        if let Some(k) = self.kernel.as_mut() {
            k.ensure();
            let evs = k.drain();
            let kl = dpath(&["state", "kernel.jsonl"])?;
            for mut ev in evs {
                ev.insert("seen".into(), fnum(now)?);
                self.cache.kernel_events.push(ev.clone());
                files::append(
                    &kl,
                    &files::dumps(&mm_base::text::mask_obj(&Value::Object(ev))),
                )?;
            }
        }
        self.cache
            .kernel_events
            .retain(|e| f_of(e.get("seen")).is_some_and(|t| now - t < 1800.0));
        snap.insert(
            "kernel_events".into(),
            Value::Array(
                self.cache
                    .kernel_events
                    .iter()
                    .cloned()
                    .map(Value::Object)
                    .collect(),
            ),
        );
        let recent_kernel = self
            .cache
            .kernel_events
            .iter()
            .any(|e| f_of(e.get("seen")).is_some_and(|t| now - t < 120.0));

        // free disk every schedule.disk_s (the trend over 6 h)
        if self.due("disk", s.num("schedule.disk_s")?, now) || self.cache.disk.is_none() {
            let d = self.deps.host.disk_free_gb();
            self.cache.disk = Some(d);
            let mut hist = list_of(self.state.get("disk_hist"));
            if let Some(d) = d {
                hist.push(json!([fnum(now)?, fnum(d)?]));
            }
            hist.retain(|x| f_of(x.get(0)).is_some_and(|t| now - t < 6.0 * 3600.0));
            self.state.insert("disk_hist".into(), Value::Array(hist));
        }
        let disk_gb = self.cache.disk.flatten();
        snap.insert("disk_gb".into(), disk_gb.map_or(Ok(Value::Null), fnum)?);
        let hist: Vec<(f64, f64)> = list_of(self.state.get("disk_hist"))
            .iter()
            .filter_map(|x| Some((f_of(x.get(0))?, f_of(x.get(1))?)))
            .collect();
        snap.insert(
            "disk_rate_gb_h".into(),
            mm_decide::disk_rate(&hist, now).map_or(Ok(Value::Null), fnum)?,
        );

        let samples: Vec<Sample> = win.iter().map(Sample::from_map).collect::<Result<_, _>>()?;
        let c = mm_decide::classify(&samples, &s, disk_gb, recent_kernel)?;
        let (mac_state, reasons, complete) = (c.state.clone(), c.reasons.clone(), c.complete);
        snap.insert("state".into(), json!([mac_state, reasons]));
        let alt: Vec<Sample> = win
            .iter()
            .map(|x| {
                let mut y = x.clone();
                y.insert(
                    "sys_pct".into(),
                    x.get("sys_pct_interval").cloned().unwrap_or(Value::Null),
                );
                Sample::from_map(&y)
            })
            .collect::<Result<_, _>>()?;
        let alt_state = mm_decide::classify(&alt, &s, disk_gb, recent_kernel)?.state;
        self.counts = mm_decide::count_state(
            Some(&self.counts),
            &CountInput {
                now,
                state: mac_state.clone(),
                reasons: reasons.clone(),
                alt_state,
            },
        )?;
        self.free_pct = sample.get("free_pct").cloned().unwrap_or(Value::Null);

        // every schedule.ps_s: ps and the queue (and user_yield probes when enabled)
        let uy_enabled = s_true(&s, "user_yield.enabled")?;
        let mut uy_probe_ran = false;
        if self.due("ps", s.num("schedule.ps_s")?, now) || self.cache.procs.is_none() {
            self.cache.procs = Some(self.deps.host.read_ps());
            self.cache.queue = match &self.queue {
                Some(q) => q.read(now).ok(),
                None => None,
            };
            self.proc_facts(now)?;
            if uy_enabled {
                self.cache.user_yield_probe = Some(self.run_user_yield_probe(&s)?);
                uy_probe_ran = true;
            } else {
                self.cache.user_yield_probe = None;
            }
        } else if uy_enabled && self.cache.user_yield_probe.is_none() {
            self.cache.user_yield_probe = Some(self.run_user_yield_probe(&s)?);
            uy_probe_ran = true;
        } else if !uy_enabled {
            self.cache.user_yield_probe = None;
        }
        let q = self.cache.queue.clone();
        snap.insert("queue".into(), q.clone().map_or(Value::Null, Value::Object));
        snap.insert("top_outside".into(), self.cache.top_outside.clone());
        snap.insert("slot_cpu".into(), self.cache.slot_cpu.clone());
        snap.insert("fsev_mb".into(), self.cache.fsev_mb.clone());

        // every schedule.minute_s: history, kills, events, power, sources, the recipient
        let mut events: Vec<String> = Vec::new();
        if self.due("minute", s.num("schedule.minute_s")?, now) {
            self.minute(now, &s, &mut events)?;
        }
        // usage rows may expire or become current between minute checks
        if let Some(d) = self.delivery.clone()
            && d.usage_file().is_some()
        {
            let u = d.usage(now, &s);
            self.cache.usage = u.clone();
            let mut stale: Obj = self
                .cache
                .stale_sources
                .clone()
                .unwrap_or_default()
                .into_iter()
                .filter(|(k, _)| k != "usage" && !k.starts_with("usage:"))
                .collect();
            match &u {
                None => {
                    stale.insert("usage".into(), json!("state unreadable"));
                }
                Some(u) => {
                    let age = f_of(u.get("age_s")).unwrap_or(0.0);
                    if age > s.num("usage.watch_state_max_age_s")? {
                        stale.insert(
                            "usage".into(),
                            json!(format!("state {} min old", py::fmt_f(age / 60.0, 0))),
                        );
                    }
                    for (level, why) in obj_of(u.get("stale_levels")) {
                        stale.insert(format!("usage:{level}"), why);
                    }
                }
            }
            self.cache.stale_sources = Some(stale);
        }
        let hour = |v: &[Obj]| -> Value {
            Value::Array(
                v.iter()
                    .filter(|c| f_of(c.get("end")).is_some_and(|e| now - e < 3600.0))
                    .cloned()
                    .map(Value::Object)
                    .collect(),
            )
        };
        snap.insert("history_hour".into(), hour(&self.cache.history_hour));
        snap.insert("refused_recent".into(), hour(&self.cache.refused));
        snap.insert(
            "kills_new".into(),
            Value::Array(
                self.cache
                    .kills_held
                    .iter()
                    .filter(|(t, _)| now - t < 1800.0)
                    .map(|(_, k)| Value::String(k.clone()))
                    .collect(),
            ),
        );
        snap.insert("on_ac".into(), self.cache.on_ac.clone());
        snap.insert(
            "stale_sources".into(),
            self.cache
                .stale_sources
                .clone()
                .map_or(Value::Null, Value::Object),
        );
        snap.insert("recipient_wait".into(), self.cache.recipient_wait.clone());
        snap.insert("jobs_dead".into(), self.cache.jobs_dead.clone());
        snap.insert(
            "usage".into(),
            self.cache.usage.clone().map_or(Value::Null, Value::Object),
        );
        let sizes_cfg = self.p.get("sizes").filter(|v| py::truthy(v)).cloned();
        if self.sizes
            && let Some(paths) = sizes_cfg
            && self.due("sizes", s.num("disk.sizes_interval_minutes")? * 60.0, now)
        {
            if let Some(k) = self.seams.sizes_kick.as_mut() {
                k();
            } else {
                let host = Arc::clone(&self.deps.host);
                let delivery = self.delivery.clone();
                let paths = obj_of(Some(&paths));
                self.bg.kick(now, move || {
                    sizes_job(host.as_ref(), &paths, delivery.as_ref()).map_err(|e| err_repr(&e))
                });
            }
        }
        if let Some(got) = self.bg.take().filter(py::truthy) {
            self.cache.sizes = Some(got);
        }
        let sz = obj_of(self.cache.sizes.as_ref());
        if !sz.is_empty() {
            snap.insert(
                "cache_gb".into(),
                obj_of(sz.get("sizes"))
                    .get("cache")
                    .cloned()
                    .unwrap_or(Value::Null),
            );
            snap.insert(
                "cache5m".into(),
                sz.get("cache5m").cloned().unwrap_or(Value::Null),
            );
        }

        // each pool has its own worker, snapshot, clock and alert keys
        let mut pool_conditions: Vec<Condition> = Vec::new();
        let owner = obj_of(self.p.get("names"))
            .get("owner")
            .map_or_else(|| "the owner".to_string(), py::str_of);
        for pool in self.pools.clone() {
            let id = pool.id();
            let key = if pool.scoped() {
                format!("gh:{id}")
            } else {
                "gh".to_string()
            };
            let ps = pool.settings(&s);
            // Python `worker = ... if pool.scoped else self.gh`; a None worker takes and starts nothing
            let seam = if pool.scoped() {
                GhSeam::Real
            } else {
                self.seams.gh.clone()
            };
            if self.slow_jobs && seam != GhSeam::Off {
                let got = match seam {
                    GhSeam::OneRead(_) => match &mut self.seams.gh {
                        GhSeam::OneRead(r) => r.take(),
                        _ => None,
                    },
                    _ => self.pool_workers.get(&id).and_then(Worker::take),
                };
                if let Some(got) = got {
                    self.pool_reads.insert(id.clone(), Some(got.clone()));
                    if !pool.scoped() {
                        self.cache.github = Some(got.clone());
                    }
                    for k in pool.good_keys(&got) {
                        store.clear(&k)?;
                    }
                }
                let read_due = self.due(&key, ps.num("github.read_interval_s")?, now);
                if read_due || self.watch_pending(now, &ps, pool.as_ref())? {
                    let (p2, s2) = (Arc::clone(&pool), s.clone());
                    if seam == GhSeam::Real
                        && let Some(w) = self.pool_workers.get_mut(&id)
                    {
                        w.kick(now, move || p2.job(&s2, now).map_err(|e| err_repr(&e)));
                    }
                }
            }
            let read = if pool.scoped() {
                self.pool_reads.get(&id).cloned().flatten()
            } else {
                self.cache.github.clone()
            };
            let first_read_pending =
                read.is_none() && now - self.started < ps.num("github.stale_minutes")? * 60.0;
            if !first_read_pending {
                pool_conditions.extend(pool.conditions(read.as_ref(), &s, now, &owner)?);
            }
        }
        let gh = self.cache.github.clone();
        // the deletion scan (WOULD-DELETE unless deletes are on) and the cleanup list
        let deletes_on = s_true(&s, "deletes.enabled")? && actions_on;
        if self.slow_jobs {
            if let Some(got) = self.deletes.take() {
                self.cache.deletes = Some(got);
            }
            let last = f_of(self.state.get("cleanup_at")).unwrap_or(0.0);
            if self.due("deletes", s.num("deletes.interval_minutes")? * 60.0, now) {
                let with_list = now - last >= s.num("deletes.cleanup_list_hours")? * 3600.0
                    || (disk_gb.is_some_and(|d| {
                        d < s.num("disk.cache_action_disk_gb").unwrap_or(f64::NAN)
                    }) && now - last >= 3600.0);
                let hooked = self.seams.deletes_kick.as_mut().map(|k| k(deletes_on));
                // hygiene.scheduled: mm reclaim --apply after the list, only with apply_enabled and actions on
                let reclaim = s.get("hygiene.scheduled").is_some_and(py::truthy)
                    && s.get("hygiene.apply_enabled").is_some_and(py::truthy)
                    && actions_on;
                let hy = HygieneJob {
                    profile: self.p.clone(),
                    reclaim,
                };
                let (dj, s2, ctx, live, mid) = (
                    Arc::clone(&self.deps.deletes),
                    s.clone(),
                    self.delete_ctx.clone(),
                    self.live_spec.clone(),
                    self.mid.clone(),
                );
                let kicked = hooked.unwrap_or_else(|| {
                    self.deletes.kick(now, move || {
                        deletes_job_with(
                            dj.as_ref(),
                            &s2,
                            now,
                            deletes_on,
                            &ctx,
                            with_list,
                            &live,
                            &mid,
                            Some(&hy),
                        )
                        .map_err(|e| err_repr(&e))
                    })
                });
                if kicked && with_list {
                    self.state.insert("cleanup_at".into(), fnum(now)?);
                }
            }
        }
        let dl = obj_of(self.cache.deletes.as_ref());
        let lst = list_part(self.cache.deletes.as_ref()); // the cleanup list's alerts hold until it runs again
        if let Some(Value::Object(h)) = lst.get("hygiene")
            && mm_base::hygiene::has_hygiene(&self.p)
        {
            snap.insert("hygiene".into(), Value::Object(h.clone())); // STALE_WORKTREES, CACHE_BLOAT
        }
        if let Some(c) = lst.get("cleanup").filter(|c| py::truthy(c)) {
            snap.insert("cleanup".into(), c.clone());
        }
        let mut link_skipped = list_of(dl.get("link_skipped"));
        let known: Vec<Value> = link_skipped.clone();
        for p in list_of(lst.get("link_skipped")) {
            if !known.contains(&p) {
                link_skipped.push(p);
            }
        }
        snap.insert("link_skipped".into(), Value::Array(link_skipped));
        let mut failed = list_of(dl.get("errors"));
        failed.extend(list_of(lst.get("errors")));
        if let Some(e) = self.deletes.error() {
            // the whole deletes job failed (outside any rule): no result of that pass
            failed.push(json!(["deletes_job", e]));
        }
        snap.insert("deletes_failed".into(), Value::Array(failed));
        let qo = q.clone().unwrap_or_default();
        snap.insert(
            "queue_unreadable".into(),
            Value::Array(list_of(qo.get("unreadable"))),
        );
        snap.insert(
            "pause_refused".into(),
            self.state
                .get("pause_refused")
                .cloned()
                .unwrap_or(Value::Null),
        );
        // a slot or ticket path that is not a regular file: from the queue read, and from the pause's own check
        let mut naf: BTreeSet<String> = list_of(qo.get("not_files"))
            .iter()
            .map(py::str_of)
            .collect();
        if let Some(p) = self.state.get("pause_not_a_file").filter(|v| py::truthy(v)) {
            naf.insert(py::str_of(p));
        }
        snap.insert(
            "slot_not_a_file".into(),
            json!(naf.into_iter().collect::<Vec<_>>()),
        );
        // the guarded cache trim
        let procs = self.cache.procs.clone().flatten();
        let q_truthy = q.as_ref().is_some_and(|m| !m.is_empty());
        let drained = q_truthy
            && !qo.get("busy").is_some_and(py::truthy)
            && !qo.get("tickets").is_some_and(py::truthy)
            && match &procs {
                Some(p) => self.deps.host.live_named(p, &self.live_spec)?.is_empty(),
                None => false,
            };
        let gc = f_of(snap.get("cache_gb"));
        let cond_ = match gc {
            Some(gc) => {
                gc > s.num("disk.cache_attention_gb")?
                    || disk_gb
                        .is_some_and(|d| d < s.num("disk.cache_action_disk_gb").unwrap_or(f64::NAN))
            }
            None => false,
        };
        let deletes_log = dpath(&["deletes.log"])?;
        let mut tst = obj_of(self.state.get("trim"));
        let trim_out = self.trim.step(
            &mut tst,
            now,
            &s,
            cond_,
            drained,
            deletes_on,
            &mut events,
            &deletes_log,
        );
        self.state.insert("trim".into(), Value::Object(tst));
        snap.insert("trim".into(), Value::Object(trim_out?));
        let low = s.num("disk.low_gb")?;
        snap.insert(
            "trim_needed_ok".into(),
            Value::Bool(disk_gb.is_some_and(|d| d < low)),
        );

        // idle room
        let idle_now = q_truthy
            && mm_decide::queue_idle(
                qo.get("slots").unwrap_or(&Value::Null),
                &Value::from(len_of(qo.get("busy"))),
                &Value::from(len_of(qo.get("tickets"))),
                &mac_state,
            );
        if idle_now {
            if !self.state.contains_key("idle_since") {
                self.state.insert("idle_since".into(), fnum(now)?);
            }
        } else {
            self.state.shift_remove("idle_since");
        }
        let idle_minutes =
            f_of(self.state.get("idle_since").filter(|v| py::truthy(v))).map(|t| (now - t) / 60.0);
        if let Some(m) = idle_minutes {
            snap.insert("idle_minutes".into(), fnum(m)?);
        }

        // [user_yield] decision (pure), alert, banner, and controller cap
        let uy_step = self.step_user_yield(now, &s, q.as_ref(), uy_probe_ran)?;

        // the slot controller
        if self.queue.is_some() && !self.seams.no_control {
            self.control(
                now,
                &s,
                &mac_state,
                &reasons,
                q.as_ref(),
                &events,
                writes_on,
                safe.as_ref(),
                uy_step.cap,
                uy_step.why.as_deref(),
            )?;
        }
        if let Some(mut uy_st) = uy_step.deferred_state {
            // merge only into a controller that is an object after control(). A present controller that is
            // not an object (control() wrote nothing this tick) stays as it is, so the next control() still sees
            // and reports it (SLOT_STATE, raise hold). A missing controller (no queue, or no control) is not
            // invalid state: it starts as an object, as before.
            if !self.state.contains_key("controller") {
                self.state.insert("controller".into(), json!({}));
            }
            if let Some(Value::Object(ctl)) = self.state.get_mut("controller") {
                // R2-2: keep restore_to, last_ramp_at and the RED/AMBER step-down stamp that control() wrote.
                if let Some(Value::Object(cur_uy)) = ctl.get("user_yield") {
                    for k in [
                        "restore_to",
                        "last_ramp_at",
                        mm_decide::USER_YIELD_DOWN_HOLD_KEY,
                    ] {
                        if let Some(v) = cur_uy.get(k)
                            && !v.is_null()
                        {
                            uy_st.insert(k.into(), v.clone());
                        }
                    }
                }
                ctl.insert("user_yield".into(), Value::Object(uy_st));
            }
        }

        // ready work: free slots (this tick's would - busy) while owners' ready units wait
        self.ready_status = None;
        if let Some(rw) = self.ready_work(now, &s, q.as_ref()) {
            self.ready_status = Some(rw.clone());
            snap.insert("ready_work".into(), rw);
        }

        // alerts
        if let Some(problem) = self.settings.problem.clone() {
            store.raise_(&cmd(
                cond(
                    "SETTINGS_BAD",
                    "SETTINGS_BAD",
                    "ACTION",
                    format!("settings invalid; the last good values stay: {problem}"),
                ),
                "mm check",
            ))?;
        }
        let active_before: BTreeSet<String> =
            obj_of(obj_of(files::read_json(&store.state_file)?.as_ref()).get("active"))
                .keys()
                .cloned()
                .collect();
        let names = Names::from_map(self.p.get("names").and_then(Value::as_object));
        let mut conds = mm_alerts::evaluate(&snap, &s, now, &active_before, Some(&names))?;
        conds.extend(pool_conditions);
        conds.extend(self.recovery_conditions(
            now,
            &s,
            safe.as_ref(),
            safe_problem.as_deref(),
            off_problem.as_deref(),
        )?);
        for c in &conds {
            store.raise_(c)?;
        }
        self.ready_clear(&mut store, &active_before, now);
        if uy_step.clear_alert && (uy_step.had_held || active_before.contains("USER_YIELD")) {
            store.clear("USER_YIELD")?;
        }
        store.finish(None, &DEFAULT_EXCLUDE)?;
        for rec in store.pushed.clone() {
            if rec.get("level").and_then(Value::as_str) == Some("ACTION")
                && let Some(d) = &self.delivery
            {
                d.banner(
                    &mm_alerts::alert_line(&rec, mm_alerts::LINE_MAX),
                    s_true(&s, "banner.enabled")? && !self.dry,
                );
            }
            if rec.get("investigate").is_some_and(py::truthy)
                && rec.get("why").and_then(Value::as_str) != Some("cleared")
                && let Err(e) = self.evidence(&rec, &s, now, sz.get("sizes"))
            {
                // a bundle is help, never a reason to stop the loop
                self.errors_log(&format!("{} evidence {}", now_local(now)?, err_repr(&e)));
            }
        }

        // the pause (the launch gate is in the hook)
        let readings_ok = pause_readings_present(complete, &win);
        self.gate_and_pause(
            now,
            &s,
            &mac_state,
            &reasons,
            actions_on,
            safe.as_ref(),
            readings_ok,
        )?;

        // files
        let active = obj_of(obj_of(files::read_json(&store.state_file)?.as_ref()).get("active"));
        let mode = ModeFlags {
            observe,
            off: off.is_some(),
            safe: safe.is_some(),
        };
        self.status(
            now,
            &mac_state,
            &reasons,
            q.as_ref(),
            Some(&sample),
            "ok",
            Some((&active, mode, idle_minutes)),
        )?;
        for pool in self.pools.clone() {
            let read = if pool.scoped() {
                self.pool_reads.get(&pool.id()).cloned().flatten()
            } else {
                gh.clone()
            };
            self.pool_status(now, &s, read.as_ref(), &active, pool.as_ref())?;
        }
        self.resources(now, &s, gh.as_ref(), q.as_ref());
        if self.due("metrics", s.num("schedule.metrics_s")?, now) {
            self.metrics(now, &sample, &mac_state, q.as_ref())?;
            files::write(
                &dpath(&["state", "counts.json"])?,
                &files::dumps_sorted(&Value::Object(self.counts.clone())),
            )?;
        }
        let off_v = |o: Option<u64>| o.map_or(Value::Null, Value::from);
        self.state.insert(
            "offsets".into(),
            json!({"history": off_v(self.hist.offset()), "kills": off_v(self.kills.offset()),
                   "events": off_v(self.events.offset())}),
        );
        self.save_state()
    }

    fn evidence(
        &self,
        rec: &Map<String, Value>,
        s: &Settings,
        now: f64,
        sizes: Option<&Value>,
    ) -> Result<(), MmError> {
        let data = mm_base::paths::data_dir()?;
        let host = HostEvidence(&self.deps);
        let qe = self.queue.as_deref().map(QueueEvidence);
        let usage = self.delivery.as_ref().and_then(|d| d.usage_file());
        let b = mm_alerts::Bundle {
            rec,
            now,
            data_dir: &data,
            machine_id: &self.mid,
            queue: qe.as_ref().map(|q| q as &dyn EvidenceQueue),
            host: &host,
            slot: None,
            sizes,
            usage_file: usage.as_deref(),
        };
        mm_alerts::bundle(&b, s).map(|_| ())
    }

    /// Safe mode, held events (a reboot, a self restart), the watchdog's stamp and the dead-man ping.
    fn recovery_conditions(
        &mut self,
        now: f64,
        s: &Settings,
        safe: Option<&Obj>,
        safe_problem: Option<&str>,
        off_problem: Option<&str>,
    ) -> Result<Vec<Condition>, MmError> {
        let mut out = Vec::new();
        if let Some(problem) = safe_problem {
            out.push(cmd(
                cond(
                    "SAFE_MODE",
                    "SAFE_MODE",
                    "ACTION",
                    format!("safe mode: {problem}; automatic actions stay off"),
                ),
                "mm on",
            ));
        } else if let Some(safe) = safe {
            // a field of the file: shown only when it is a time
            let since = match safe.get("since") {
                Some(Value::Number(n)) => mm_base::pyjson::number_to_f64(n)
                    .ok()
                    .filter(|t| t.is_finite() && t.abs() < 1e11),
                _ => None,
            };
            let since = match since {
                Some(t) => py::slice(&now_local(t)?, Some(11), Some(16)).to_string(),
                None => "?".to_string(),
            };
            let reason = safe
                .get("reason")
                .map_or_else(|| "?".to_string(), py::str_of);
            out.push(cmd(
                cond(
                    "SAFE_MODE",
                    "SAFE_MODE",
                    "ACTION",
                    format!("safe mode since {since}: {reason}; automatic actions off"),
                ),
                "mm on",
            ));
        }
        for (name, problem) in [("off.json", off_problem), ("safe.json", safe_problem)] {
            if let Some(problem) = problem {
                out.push(cmd(
                    cond(
                        format!("CONTROL_FILE_BROKEN:{name}"),
                        "CONTROL_FILE_BROKEN",
                        "ACTION",
                        format!(
                            "{problem}; automatic actions stay off until the file is good again or removed (mm on \
                             removes it)"
                        ),
                    ),
                    "mm on",
                ));
            }
        }
        if let Some(problem) = paused_problem(&self.deps.recovery.read_paused())? {
            let (text, command) = mm_jobs::recover::paused_broken_alert(&problem);
            out.push(cmd(
                cond("PAUSED_FILE_BROKEN", "PAUSED_FILE_BROKEN", "ACTION", text),
                &command,
            ));
        }
        let mut held = obj_of(self.state.get("held"));
        held.retain(|_, h| f_of(h.get("until")).is_none_or(|u| u > now));
        let mut keys: Vec<&String> = held.keys().collect();
        keys.sort();
        for k in keys {
            let h = obj_of(held.get(k));
            let txt = |f: &str| h.get(f).map_or_else(String::new, py::str_of);
            let mut c = cond(k, &txt("name"), &txt("level"), txt("text"));
            c.command = h.get("command").cloned().unwrap_or(Value::Null);
            out.push(c);
        }
        self.state.insert("held".into(), Value::Object(held));
        // the watchdog: installed runs only (the install record names this data folder), with a service manager
        let rec = mm_base::paths::install_record();
        let data = mm_base::paths::data_dir()?.to_string_lossy().into_owned();
        let installed_here = rec.as_ref().is_some_and(|r| {
            !r.is_empty() && {
                let d = r
                    .get("data")
                    .filter(|v| py::truthy(v))
                    .map_or_else(|| "/".to_string(), py::str_of);
                realpath(&d) == realpath(&data)
            }
        });
        if !self.dry
            && self.deps.host.service().is_some()
            && installed_here
            && !dpath(&["state", "stopped.json"])?.exists()
        {
            let age = self.deps.recovery.watchdog_age(now)?;
            if age.unwrap_or(now - self.started) > s.num("self.watchdog_stale_s")? {
                let text = match age {
                    None => "watchdog never ran".to_string(),
                    Some(a) => format!("watchdog last ran {} s ago", py::fmt_f(a, 0)),
                };
                let wd = self.deps.service.labels(&self.p)?.1;
                if now - f_of(self.state.get("watchdog_kick")).unwrap_or(0.0) >= 600.0 {
                    self.state.insert("watchdog_kick".into(), fnum(now)?);
                    self.state.insert("watchdog_unloaded".into(), Value::Null);
                    if self.deps.service.is_loaded(&wd)? {
                        let rc = self.deps.service.kickstart(&wd);
                        self.deps.recovery.log(
                            &format!("WATCHDOG_STALE {text}; kickstart rc={}", pure::opt_int(rc)),
                            Some(now),
                        )?;
                    } else {
                        // kickstart needs a loaded service: load it again
                        let rc = self.deps.service.bootstrap(&wd)?;
                        self.state.insert(
                            "watchdog_unloaded".into(),
                            rc.map_or(Value::Null, Value::from),
                        );
                        self.deps.recovery.log(
                            &format!(
                                "WATCHDOG_UNLOADED {text}; bootstrap rc={}",
                                pure::opt_int(rc)
                            ),
                            Some(now),
                        )?;
                    }
                }
                if let Some(rc) = self.state.get("watchdog_unloaded").filter(|v| !v.is_null()) {
                    out.push(cmd(
                        cond(
                            "SELF_UNLOADED:watchdog",
                            "SELF_UNLOADED",
                            "ACTION",
                            format!(
                                "the watchdog was not loaded; loaded it again (rc={})",
                                py::str_of(rc)
                            ),
                        ),
                        "mm status",
                    ));
                }
                out.push(cmd(
                    cond(
                        "WATCHDOG_STALE",
                        "WATCHDOG_STALE",
                        "ATTENTION",
                        format!(
                            "{text}; restarted it; nothing restarts a stuck supervisor meanwhile"
                        ),
                    ),
                    "mm status",
                ));
            }
        }
        // the outside dead-man ping (off unless heartbeat.url is set)
        if s_true(s, "heartbeat.url")? && !self.dry {
            if let Some(got) = self.ping.take().filter(|g| !g.is_empty()) {
                self.deps.recovery.log_ping(&got, now)?;
            }
            if self.due("ping", s.num("heartbeat.every_min")? * 60.0, now) {
                let (rec, url, timeout) = (
                    Arc::clone(&self.deps.recovery),
                    s_str(s, "heartbeat.url")?,
                    s.num("heartbeat.timeout_s")?,
                );
                self.ping.kick(now, move || Ok(rec.ping(&url, timeout)));
            }
        }
        Ok(out)
    }

    fn watch_pending(
        &mut self,
        now: f64,
        s: &Settings,
        pool: &dyn PoolAdapter,
    ) -> Result<bool, MmError> {
        if !pool.supports_watch() {
            return Ok(false);
        }
        let Some(Value::Object(w)) = pool.load_watch() else {
            return Ok(false);
        };
        let open = w.values().any(|v| {
            v.as_object()
                .is_some_and(|m| !m.get("done_at").is_some_and(py::truthy))
        });
        if open {
            let key = if pool.scoped() {
                format!("gh_watch:{}", pool.id())
            } else {
                "gh_watch".to_string()
            };
            return Ok(self.due(&key, s.num("github.watch_interval_s")?, now));
        }
        Ok(false)
    }

    /// The per-call CPU (SLOT_CPU, sustained over 2 reads), the top processes outside the slots, fseventsd's size.
    pub fn proc_facts(&mut self, _now: f64) -> Result<(), MmError> {
        let procs = match &self.cache.procs {
            Some(Some(p)) if !p.is_empty() => p.clone(),
            _ => {
                self.state.insert("call_cpu_prev".into(), json!({}));
                self.cache.slot_cpu = json!({});
                self.cache.top_outside = json!([]);
                self.cache.fsev_mb = Value::Null;
                return Ok(());
            }
        };
        let busy = list_of(self.cache.queue.as_ref().and_then(|q| q.get("busy")));
        let prev_all = obj_of(self.state.get("call_cpu_prev"));
        let mut in_slots: std::collections::HashSet<i64> = std::collections::HashSet::new();
        let mut slot_cpu = Map::new();
        let mut current = Map::new();
        for (call, qc) in mm_alerts::queue_calls(&busy)? {
            let pids: std::collections::HashSet<i64> = match int_of(Some(&qc.pid)) {
                Some(pid) => self
                    .deps
                    .host
                    .descendants(&procs, pid)
                    .into_iter()
                    .collect(),
                None => std::collections::HashSet::new(),
            };
            in_slots.extend(pids.iter().copied());
            let cpu: f64 = procs
                .iter()
                .filter(|p| int_of(p.get("pid")).is_some_and(|x| pids.contains(&x)))
                .map(|p| f_of(p.get("cpu")).unwrap_or(0.0))
                .sum::<f64>()
                / 100.0;
            let prev = f_of(prev_all.get(&call));
            for slot in &qc.slots {
                let v = prev.map_or(0.0, |pv| cpu.min(pv));
                slot_cpu.insert(py::str_of(slot), fnum(v)?);
            }
            current.insert(call, fnum(cpu)?);
        }
        self.state
            .insert("call_cpu_prev".into(), Value::Object(current));
        let mut outside: Vec<&Proc> = procs
            .iter()
            .filter(|p| int_of(p.get("pid")).is_none_or(|x| !in_slots.contains(&x)))
            .collect();
        outside.sort_by(|a, b| {
            f_of(b.get("rss_mb"))
                .unwrap_or(0.0)
                .total_cmp(&f_of(a.get("rss_mb")).unwrap_or(0.0))
        });
        let top: Vec<Value> = outside
            .iter()
            .take(3)
            .map(|p| {
                let comm = p.get("comm").map_or_else(String::new, py::str_of);
                let base = comm.rsplit('/').next().unwrap_or("").to_string();
                json!([base, p.get("rss_mb").cloned().unwrap_or(Value::Null)])
            })
            .collect();
        self.cache.top_outside = Value::Array(top);
        self.cache.slot_cpu = Value::Object(slot_cpu);
        let fse: Vec<f64> = procs
            .iter()
            .filter(|p| {
                p.get("comm")
                    .and_then(Value::as_str)
                    .is_some_and(|c| c.ends_with("fseventsd"))
            })
            .filter_map(|p| f_of(p.get("rss_mb")))
            .collect();
        self.cache.fsev_mb = fse
            .into_iter()
            .reduce(f64::max)
            .map_or(Ok(Value::Null), fnum)?;
        Ok(())
    }

    fn minute(&mut self, now: f64, s: &Settings, events: &mut Vec<String>) -> Result<(), MmError> {
        if let Some(q) = self.queue.clone() {
            for line in self.hist.new_lines().unwrap_or_default() {
                let Some(c) = q.parse_history(&line) else {
                    continue;
                };
                self.cache.history_hour.push(c.clone());
                let mode = c.get("mode").and_then(Value::as_str);
                if matches!(mode, Some("A" | "P"))
                    || c.get("mem").and_then(Value::as_str) == Some("na")
                {
                    self.cache.refused.push(c);
                }
            }
        }
        let fresh = |c: &Obj| f_of(c.get("end")).is_some_and(|e| now - e < 3600.0);
        self.cache.history_hour.retain(fresh);
        self.cache.refused.retain(fresh);
        for line in self.kills.new_lines().unwrap_or_default() {
            let l = py::strip(&line, None);
            if !l.is_empty() {
                self.cache.kills_held.push((now, l.to_string()));
                events.push("guard-kill".into());
            }
        }
        self.cache.kills_held.retain(|(t, _)| now - t < 1800.0);
        for line in self.events.new_lines().unwrap_or_default() {
            // Python: ev.get on a JSON value that is not an object raises AttributeError (a tick error); skipped here
            if let Ok(Value::Object(ev)) = mm_base::pyjson::loads(&line)
                && ev.get("event").and_then(Value::as_str) == Some("timing-failure")
            {
                events.push("timing-failure".into());
            }
        }
        self.cache.on_ac = match self.deps.host.pmset() {
            Some(pm) => {
                let (rc, out) = self.deps.host.run(&[pm, "-g".into(), "batt".into()], 10.0);
                if rc == Some(0) {
                    self.deps
                        .host
                        .parse_pmset(&out)
                        .map_or(Value::Null, Value::Bool)
                } else {
                    Value::Null // unknown: no POWER alert
                }
            }
            None => Value::Null,
        };
        let mut stale = Map::new();
        if let Some(q) = &self.queue {
            match std::fs::metadata(q.sample_log()).and_then(|m| m.modified()) {
                Ok(t) => {
                    let mtime = t
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0.0, |d| d.as_secs_f64());
                    let age = now - mtime;
                    if age > s.num("other.load_log_max_age_s")? {
                        stale.insert(
                            "queue-sampler".into(),
                            json!(format!("last line {} s old", py::fmt_f(age, 0))),
                        );
                    }
                }
                Err(_) => {
                    stale.insert("queue-sampler".into(), json!("missing"));
                }
            }
        }
        let mg = obj_of(self.p.get("memory_guard"));
        if let Some(sf) = mg.get("state_file").filter(|v| py::truthy(v)) {
            let sw = files::read_json(Path::new(&mm_base::paths::expand(&py::str_of(sf), &[])))?;
            let hb_key = mg
                .get("heartbeat_key")
                .map_or_else(|| "heartbeat_epoch".into(), py::str_of);
            let pid_key = mg.get("pid_key").map_or_else(|| "pid".into(), py::str_of);
            let (sw_age, pid) = match &sw {
                Some(Value::Object(m)) => {
                    let hb = m.get(&hb_key).map_or(Ok(0.0), py_float)?;
                    let pid = match m.get(&pid_key).filter(|v| py::truthy(v)) {
                        Some(v) => {
                            int_of(Some(v)).ok_or_else(|| bad("int() of the guard's pid"))?
                        }
                        None => 0,
                    };
                    (Some(now - hb), pid)
                }
                _ => (None, 0),
            };
            let max_age = f_of(mg.get("max_age_s")).unwrap_or(60.0);
            if sw_age.is_none_or(|a| a > max_age) || !self.deps.host.pid_alive(pid) {
                let why = match sw_age {
                    None => "heartbeat missing".to_string(),
                    Some(a) => format!("heartbeat {} s old or its pid is dead", py::fmt_f(a, 0)),
                };
                stale.insert("memory-guard".into(), json!(why));
            }
        }
        if self.kernel.as_ref().is_some_and(|k| !k.alive()) {
            stale.insert("kernel-stream".into(), json!("log stream is not running"));
        }
        if matches!(self.cache.procs, None | Some(None)) {
            stale.insert("ps".into(), json!("ps failed"));
        }
        self.cache.stale_sources = Some(stale);
        if let Some(d) = self.delivery.clone() {
            self.cache.recipient_wait = d.open_tool_call(now)?;
            let dead: Vec<Value> = d
                .jobs()
                .into_iter()
                .filter(|(pid, rc)| !self.deps.host.pid_alive(*pid) && !rc.exists())
                .map(|(pid, rc)| json!([pid, rc.to_string_lossy()]))
                .collect();
            self.cache.jobs_dead = Value::Array(dead);
        }
        Ok(())
    }

    /// `[transport]` (contract 3.2, 3.3): keep each configured peer's state (a new peer, or a changed address or
    /// port, starts at UNKNOWN; a removed peer is dropped) and run one probe round when `transport.probe_s` has
    /// passed since the last one (the first tick runs one). `transport.enabled` false, or settings that cannot be
    /// read: no probe, no thread, no state, and the next enabled tick probes at once.
    fn transport_round(&mut self, s: &Settings, now: f64) {
        let Some(cfg) = mm_decide::TransportConfig::from_settings(s).ok().flatten() else {
            self.transport_cfg = None;
            self.transport_peers.clear();
            self.last.remove("transport");
            return;
        };
        self.transport_peers = mm_decide::transport_sync(&self.transport_peers, &cfg);
        if self.due("transport", cfg.probe_s, now) {
            let addrs: Vec<std::net::SocketAddr> =
                self.transport_peers.iter().map(|(p, _)| p.addr).collect();
            let timeout = std::time::Duration::from_millis(cfg.timeout_ms);
            // only (ok, ms) comes back: a connect error never reaches a log or an output
            let results = match self.seams.transport_probe.as_mut() {
                Some(f) => f(addrs.as_slice(), timeout),
                None => mm_read::transport_probe(addrs.as_slice(), timeout),
            };
            mm_decide::transport_apply(&mut self.transport_peers, &results, now, &cfg);
        }
        self.transport_cfg = Some(cfg);
    }

    /// Run `[user_yield]` probes via seam or real host. Must only be called when `user_yield.enabled` is true.
    /// Then adds the `yield_procs` matches from the process list this supervisor already read (`cache.procs`; no new
    /// process) and the `manual_flags` check (`Host::probe_manual_flags`), contract 5.2. A process list that is not
    /// available with `yield_procs` set fails the run as `procs`; a manual flag error fails it as `manual_flags` (the
    /// first failure of a run is the one named).
    fn run_user_yield_probe(
        &mut self,
        s: &Settings,
    ) -> Result<crate::user_yield::ProbeFacts, MmError> {
        let mut facts = if let Some(f) = self.seams.user_yield_probe.as_mut() {
            f()
        } else {
            let timeout_s = s.num("user_yield.probe_timeout_s")?;
            let ignore_users = s_str(s, "user_yield.ignore_users")?;
            let count_own_user = s_true(s, "user_yield.count_own_user")?;
            self.deps
                .host
                .probe_user_yield(timeout_s, &ignore_users, count_own_user)
        };
        let names = mm_read::split_name_list(&s_str(s, "user_yield.yield_procs")?);
        if !names.is_empty() {
            match &self.cache.procs {
                Some(Some(procs)) => {
                    let linux = self.deps.host.platform() == "linux";
                    let pairs: Vec<(&str, Option<&str>)> = procs
                        .iter()
                        .map(|p| {
                            (
                                p.get("comm").and_then(Value::as_str).unwrap_or(""),
                                p.get("name_alias").and_then(Value::as_str),
                            )
                        })
                        .collect();
                    let hits = mm_read::match_yield_proc_names(&pairs, &names, linux);
                    crate::user_yield::merge_hits(&mut facts.procs_hit, hits);
                }
                _ => crate::user_yield::mark_failed(
                    &mut facts,
                    "procs",
                    "process list not available".to_string(),
                ),
            }
        }
        let flags = mm_read::split_name_list(&s_str(s, "user_yield.manual_flags")?);
        if !flags.is_empty() {
            match self.deps.host.probe_manual_flags(&flags) {
                Ok(hits) => crate::user_yield::merge_hits(&mut facts.manual_hit, hits),
                Err(e) => crate::user_yield::mark_failed(&mut facts, "manual_flags", e),
            }
        }
        Ok(facts)
    }

    /// Log a banner write error at most once per 600 s (R2-11 N7).
    fn log_banner_error(&mut self, now: f64, e: &MmError) {
        if self
            .user_yield_banner_err_at
            .is_none_or(|t| now - t >= 600.0)
        {
            self.user_yield_banner_err_at = Some(now);
            self.errors_log(&format!("user_yield banner write failed: {e}"));
        }
    }

    /// A banner write may be tried now: no failed try yet, or the last failed try is at least 60 s old.
    fn banner_try_ok(&self, now: f64) -> bool {
        self.user_yield_banner_fail_at
            .is_none_or(|t| now - t >= 60.0)
    }

    /// Evaluate `[user_yield]` for this tick.
    /// When `controller` is a non-object or `controller["user_yield"]` is invalid (R2-2 S1), `deferred_state` holds
    /// the new valid state so `self.control` still sees and reports the invalid entry through `slot_state_clean`.
    fn step_user_yield(
        &mut self,
        now: f64,
        s: &Settings,
        q: Option<&Obj>,
        probe_ran: bool,
    ) -> Result<UserYieldStep, MmError> {
        let enabled = s_true(s, "user_yield.enabled")?;
        if !enabled {
            self.user_yield_status = mm_decide::user_yield_off_status();
            // R2-11: the IDLE line once when the feature goes from enabled to disabled, and once on the
            // first disabled tick after a start when the banner file exists (a banner left by an earlier run). Only
            // with banner_file set; a failed write is tried again at most once per 60 s until it works.
            let banner_name = s_str(s, "user_yield.banner_file")?;
            let first_disabled = !self.user_yield_disabled_seen;
            self.user_yield_disabled_seen = true;
            if banner_name.is_empty() {
                self.user_yield_idle_pending = false;
            } else {
                let data_dir = mm_base::paths::data_dir()?;
                if self.user_yield_was_enabled
                    || (first_disabled
                        && std::fs::symlink_metadata(data_dir.join(&banner_name)).is_ok())
                {
                    self.user_yield_idle_pending = true;
                }
                if self.user_yield_idle_pending && self.banner_try_ok(now) {
                    let ceiling = s.int("slots.ceiling")?;
                    let line = crate::user_yield::format_banner(&crate::user_yield::BannerParams {
                        state: "IDLE_FULL".to_string(),
                        ceiling,
                        ..crate::user_yield::BannerParams::default()
                    });
                    match crate::user_yield::write_banner(&data_dir, &banner_name, &line) {
                        Ok(()) => {
                            self.user_yield_idle_pending = false;
                            self.user_yield_banner_fail_at = None;
                        }
                        Err(e) => {
                            self.user_yield_banner_fail_at = Some(now);
                            self.log_banner_error(now, &e);
                        }
                    }
                }
            }
            self.user_yield_was_enabled = false;
            self.user_yield_banner_last = None;
            self.user_yield_banner_state = None;
            self.user_yield_banner_at = None;
            let had_held = self
                .state
                .get_mut("held")
                .and_then(Value::as_object_mut)
                .is_some_and(|h| h.shift_remove("USER_YIELD").is_some());
            return Ok(UserYieldStep {
                cap: None,
                why: None,
                deferred_state: None,
                clear_alert: had_held,
                had_held,
            });
        }
        self.user_yield_was_enabled = true;
        self.user_yield_idle_pending = false;

        let probe = self.cache.user_yield_probe.clone().unwrap_or_default();
        let qo = q.cloned().unwrap_or_default();
        let busy = i64::try_from(len_of(qo.get("busy"))).unwrap_or(i64::MAX);
        let ceiling = s.int("slots.ceiling")?;

        let pnow = PyNum::Float(now);
        // R2-2 (S1): a present controller that is not an object must not be overwritten before control() sees it.
        let ctl_non_object = matches!(self.state.get("controller"), Some(v) if !v.is_object());
        let existing_uy = self
            .state
            .get("controller")
            .and_then(Value::as_object)
            .and_then(|c| c.get("user_yield"));
        let prev_invalid = existing_uy.is_some_and(|v| !mm_decide::user_yield_state_valid(v, pnow));
        let prev_uy = if ctl_non_object || prev_invalid {
            None
        } else {
            existing_uy.and_then(Value::as_object).cloned()
        };

        let platform = self.deps.host.platform();
        let mac_idle = if platform == "darwin" {
            Some(mm_decide::MacIdleFacts {
                idle_s: probe.mac_idle_s,
                console_user: probe.mac_console_user,
                locked: probe.mac_locked,
            })
        } else {
            None
        };
        // R2-9: the only place a probe error is masked (once), so status reasons, the decision log and the
        // alert all get the same masked text; the probes (mm-read, run_real_probe, the test seam) return it as it is.
        let masked_err = probe.error.as_deref().map(files::mask);
        let probe_error = match (&probe.failed_probe, &masked_err) {
            (Some(p), Some(e)) => Some(format!("{p}: {e}")),
            (Some(p), None) => Some(format!("{p} failed")),
            (None, Some(e)) => Some(e.clone()),
            (None, None) => None,
        };
        let inp = mm_decide::UserYieldInput {
            enabled: true,
            platform,
            monitors: probe.monitors.clone(),
            monitors_asleep: probe.monitors_asleep.clone(),
            procs_hit: probe.procs_hit.clone(),
            manual_hit: probe.manual_hit.clone(),
            persons: probe.persons.clone(),
            remote_persons: probe.remote_persons.clone(),
            mac_idle,
            probe_ok: probe.probe_ok,
            probe_error,
            busy,
            ceiling,
            prev: prev_uy.clone(),
            now,
        };
        let mut dec = mm_decide::user_yield_decide(&inp, s)?;
        // R2-7 (S6): USER_YIELD counts failed probe RUNS, not cached ticks.
        let prev_failed_runs = prev_uy
            .as_ref()
            .and_then(|m| m.get("unknown_ticks"))
            .and_then(Value::as_i64)
            .unwrap_or(0)
            .max(0);
        let failed_runs = if probe_ran {
            if dec.state == mm_decide::YieldState::Unknown {
                prev_failed_runs.saturating_add(1)
            } else {
                0
            }
        } else {
            prev_failed_runs
        };
        dec.yield_state
            .insert("unknown_ticks".into(), Value::from(failed_runs));
        self.user_yield_status = dec.status_value();

        let (clear_alert, had_held) = if dec.state == mm_decide::YieldState::Unknown {
            if failed_runs >= 3 {
                let pname = probe.failed_probe.as_deref().unwrap_or("probe");
                let err = masked_err.as_deref().unwrap_or("probe failed");
                let text =
                    format!("user_yield probe {pname} failed: {err}; cap stays at USER_ACTIVE");
                self.hold(
                    "USER_YIELD",
                    "USER_YIELD",
                    "ATTENTION",
                    &text,
                    now + HELD_SELF_S,
                    Some("mm explain USER_YIELD"),
                )?;
            }
            (false, false)
        } else if probe_ran {
            let had_held = self
                .state
                .get_mut("held")
                .and_then(Value::as_object_mut)
                .is_some_and(|h| h.shift_remove("USER_YIELD").is_some());
            (true, had_held)
        } else {
            (false, false)
        };

        let banner_name = s_str(s, "user_yield.banner_file")?;
        if !banner_name.is_empty() {
            let drain_pairs = s.int("user_yield.drain_pairs")?;
            let line = crate::user_yield::format_banner(&crate::user_yield::BannerParams {
                state: dec.state.as_str().to_string(),
                drain_pairs,
                busy,
                ceiling,
                cap: dec.cap,
                drain_eta_s: dec.drain_eta_s,
                failed_probe: probe.failed_probe.clone(),
            });
            let state_changed = self.user_yield_banner_state.as_deref() != Some(dec.state.as_str());
            let line_changed = self.user_yield_banner_last.as_deref() != Some(line.as_str());
            let cadence_ok = self.user_yield_banner_at.is_none_or(|t| now - t >= 60.0);
            // after a failed write, the next try waits at least 60 s (also on a state change)
            if !line.is_empty()
                && (state_changed || (line_changed && cadence_ok))
                && self.banner_try_ok(now)
            {
                let data_dir = mm_base::paths::data_dir()?;
                match crate::user_yield::write_banner(&data_dir, &banner_name, &line) {
                    Ok(()) => {
                        self.user_yield_banner_last = Some(line);
                        self.user_yield_banner_state = Some(dec.state.as_str().to_string());
                        self.user_yield_banner_at = Some(now);
                        self.user_yield_banner_fail_at = None;
                    }
                    Err(e) => {
                        self.user_yield_banner_fail_at = Some(now);
                        self.log_banner_error(now, &e);
                    }
                }
            }
        }

        let yield_why = dec.why();
        let deferred_state =
            if ctl_non_object || prev_invalid || self.queue.is_none() || self.seams.no_control {
                Some(dec.yield_state)
            } else {
                if !matches!(self.state.get("controller"), Some(Value::Object(_))) {
                    self.state.insert("controller".into(), json!({}));
                }
                if let Some(Value::Object(ctl)) = self.state.get_mut("controller") {
                    ctl.insert("user_yield".into(), Value::Object(dec.yield_state));
                }
                None
            };
        Ok(UserYieldStep {
            cap: dec.cap,
            why: yield_why,
            deferred_state,
            clear_alert,
            had_held,
        })
    }

    /// The slot controller. `actions_on`: slot writes allowed by mode, the off switch and the dry run. In safe mode
    /// the count is once lowered to at most safe_mode.slots, and after that the controller may only lower it.
    #[allow(clippy::too_many_arguments)]
    fn control(
        &mut self,
        now: f64,
        s: &Settings,
        mac_state: &str,
        reasons: &[String],
        q: Option<&Obj>,
        events: &[String],
        actions_on: bool,
        safe: Option<&Obj>,
        yield_cap: Option<i64>,
        yield_why: Option<&str>,
    ) -> Result<(), MmError> {
        let mode = if actions_on {
            s_str(s, "mode.slot_writes")?
        } else {
            "off".to_string()
        };
        let target_file: Option<PathBuf> = match mode.as_str() {
            "test" => s
                .get("mode.slots_file")
                .filter(|v| py::truthy(v))
                .map(|v| PathBuf::from(py::str_of(v))),
            "live" if self.allow_live => self.queue.as_ref().map(|q| q.slots_path()),
            _ => None,
        };
        let mut cur: Option<i64> = None;
        if let Some(tf) = &target_file {
            // act mode: the file is the truth at every tick, and every decision steps from it; unreadable: no
            // decision, no write
            let got = std::fs::read_to_string(tf)
                .map_err(|e| files::exc_name(&e).to_string())
                .and_then(|t| {
                    let w = py::split_ws(&t).first().map(|w| w.to_string());
                    match w {
                        None => Err("IndexError".to_string()),
                        Some(w) => py::parse_int(&w).ok_or_else(|| "ValueError".to_string()),
                    }
                });
            match got {
                Ok(n) => cur = Some(n),
                Err(cls) => {
                    self.state.insert("virtual_slots".into(), Value::Null);
                    if now - f_of(self.state.get("slots_unreadable_at")).unwrap_or(0.0) >= 600.0 {
                        self.state.insert("slots_unreadable_at".into(), fnum(now)?);
                        self.log_decision(&format!(
                            "{} SKIP slots: {} unreadable ({cls}); no decision until it reads",
                            now_local(now)?,
                            tf.display()
                        ))?;
                    }
                    return Ok(());
                }
            }
        }
        let qo = q.cloned().unwrap_or_default();
        let cur = match cur {
            Some(c) => c,
            // observe (or writes off): the controller's own count, which may differ from the file
            None => [self.state.get("virtual_slots"), qo.get("slots")]
                .into_iter()
                .flatten()
                .find(|v| py::truthy(v))
                .and_then(|v| int_of(Some(v)))
                .map_or_else(|| s.int("slots.floor"), Ok)?,
        };
        let tickets = list_of(qo.get("tickets"));
        // never ends the tick: a record that cannot be used is no pin, or a pin slot_pin rejects (SLOT_STATE:pin)
        let (override_, override_refused) =
            match files::read_override_checked(&dpath(&["override.json"])?) {
                Ok(v) => (v, None),
                // a document over this port's bound: an invalid pin (no pin; the ceiling applies)
                Err(why) => (None, Some(format!("override.json {why}"))),
            };
        let wx = tickets
            .iter()
            .any(|t| matches!(t.get("mode").and_then(Value::as_str), Some("W" | "X")));
        #[allow(clippy::cast_precision_loss)]
        let inp = SlotInput {
            now,
            mac_state: mac_state.to_string(),
            reasons: reasons.to_vec(),
            slots: cur,
            busy: len_of(qo.get("busy")) as f64,
            waiting: tickets.len() as f64,
            wx_waiting: wx,
            override_,
            events: events.to_vec(),
            free_pct: mm_decide::free_pct_of(Some(&self.free_pct)),
            yield_cap,
            yield_why: yield_why.map(str::to_string),
        };
        // a present "controller" that is not an object (also null, [], false, 0, "") is invalid state, not "none yet"
        let ctl = match self.state.get("controller") {
            None => Value::Object(Map::new()),
            Some(Value::Null) => Value::Array(Vec::new()),
            Some(v) => v.clone(),
        };
        let r = match self.seams.slot_decide.as_mut() {
            Some(f) => mm_decide::SlotOutcome {
                decision: f(ctl.as_object(), &inp, s)?,
                held: None,
                problem: None,
            },
            None => mm_decide::slot_decide_value(Some(&ctl), &inp, s)?,
        };
        let pnow = PyNum::Float(now);
        // last_change and last_down follow the tick's FINAL count (safe mode below may change slot_decide's
        // target): the decided state without slot_decide's own marks, marked again after safe mode
        let (before, bad) = mm_decide::slot_state_clean(Some(&ctl), pnow)?;
        let mut decided = r.decision.state.clone();
        for k in ["last_change", "last_down"] {
            match before.get(k) {
                Some(v) => {
                    decided.insert(k.into(), v.clone());
                }
                None => {
                    decided.shift_remove(k);
                }
            }
        }
        self.log_hold(now, cur, r.held.as_deref())?;
        // r.problem joins both texts below; each has its own alert (a bad pin holds no raise)
        if !bad.is_empty() {
            self.slot_state_alert(
                now,
                &format!(
                    "slot controller state invalid: {}; no raise for one full hold \
                     (slots.raise_hold_after_down_minutes)",
                    bad.join(", ")
                ),
                "SLOT_STATE",
                "mm explain SLOT_STATE",
            )?;
        }
        let pin_bad = match &override_refused {
            Some(why) => Some(why.clone()),
            None => mm_decide::slot_pin(inp.override_.as_ref(), pnow)
                .1
                .map(str::to_string),
        };
        if let Some(pin_bad) = pin_bad {
            self.slot_state_alert(
                now,
                &format!(
                    "slot pin invalid: {pin_bad}; override.json is not used, no pin (mm slots pin or mm slots \
                     unpin replaces it)"
                ),
                "SLOT_STATE:pin",
                "mm slots unpin",
            )?;
        }
        let r = r.decision;
        let verb = if target_file.is_some() {
            "SET"
        } else {
            "WOULD"
        };
        let (slots, why) = match safe {
            Some(sf) if sf.get("slot_write").is_none_or(Value::is_null) => {
                let cap = s.int("safe_mode.slots")?;
                let to = cur.min(cap);
                self.deps
                    .recovery
                    .mark_safe_slot_write(&format!("{verb} {cur} -> {to}"))?;
                if to < cur {
                    (Some(to), Some(format!("safe mode: at most {cap} slots")))
                } else {
                    (None, None)
                }
            }
            // safe mode: no raise
            Some(_) if r.slots.is_some_and(|n| n > cur) => (None, None),
            None if self.ctl_bad.is_some() && r.slots.is_some_and(|n| n > cur) => {
                // a conservative state while the unreadable file is not kept: steps down only
                self.log_hold(
                    now,
                    cur,
                    Some("raise held: state/controller.json unreadable and not yet kept"),
                )?;
                (None, None)
            }
            _ => (r.slots, r.why.clone()),
        };
        self.state.insert(
            "controller".into(),
            Value::Object(mm_decide::slot_mark(&decided, cur, slots, pnow)?),
        );
        let Some(to) = slots else {
            self.state.insert("virtual_slots".into(), Value::from(cur));
            return Ok(());
        };
        if to != cur {
            let mut ch: Vec<Value> = list_of(self.state.get("slot_changes"))
                .into_iter()
                .filter(|t| f_of(Some(t)).is_some_and(|t| now - t < 3600.0))
                .collect();
            ch.push(fnum(now)?);
            self.state.insert("slot_changes".into(), Value::Array(ch));
        }
        let mut line = format!(
            "{} {verb} slots {cur} -> {to}: {}",
            now_local(now)?,
            why.unwrap_or_else(|| "None".into())
        );
        if mode == "live" && !self.allow_live {
            line.push_str(" (live writes refused: this run lacks --allow-live-slots)");
        }
        if let Some(tf) = &target_file
            && let Err(e) = mm_alerts::write_slots(tf, to)
        {
            line.push_str(&format!(" (write failed: {e})"));
        }
        self.state.insert("virtual_slots".into(), Value::from(to));
        self.log_decision(&line)
    }

    /// The pause. `readings_ok`: every memory reading is present throughout classify's growth window; without it
    /// neither the calm span nor the cap count advances.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn gate_and_pause(
        &mut self,
        now: f64,
        s: &Settings,
        mac_state: &str,
        reasons: &[String],
        actions_on: bool,
        safe: Option<&Obj>,
        readings_ok: bool,
    ) -> Result<(), MmError> {
        let mut gate = obj_of(self.state.get("gate"));
        if mac_state == "RED" {
            if !gate.contains_key("red_since") {
                gate.insert("red_since".into(), fnum(now)?);
            }
        } else {
            gate.shift_remove("red_since");
        }
        self.state.insert("gate".into(), Value::Object(gate));
        if let Some(problem) = paused_problem(&self.deps.recovery.read_paused())? {
            // fail closed (PAUSED_FILE_BROKEN): no pause and no resume from a record that cannot be used; logged once
            if self.state.get("paused_broken").and_then(Value::as_str) != Some(problem.as_str()) {
                self.log_decision(&format!(
                    "{} PAUSE-REFUSED {problem}; no pause and no resume while it cannot be used",
                    now_local(now)?
                ))?;
            }
            self.state
                .insert("paused_broken".into(), Value::String(problem));
            return Ok(());
        }
        self.state.shift_remove("paused_broken");
        let p = Pauser::new(Arc::clone(&self.deps.host), Arc::clone(&self.deps.recovery));
        if !s_true(s, "pause_newest_call.enabled")? {
            self.state.insert("pause_refused".into(), Value::Null);
            self.state.insert("pause_not_a_file".into(), Value::Null);
            self.state.shift_remove("green_for_pause"); // no calm span carries across a disabled period
            if !p.st()?.is_empty() {
                // turning pausing off releases what it paused
                let got = p.resume("pausing disabled")?;
                self.log_decision(&format!(
                    "{} RESUME pids {} (pausing disabled)",
                    now_local(now)?,
                    pid_list(&got)
                ))?;
            }
            self.drop_pause_time();
            return Ok(());
        }
        let q = self.cache.queue.clone();
        let q_truthy = q.as_ref().is_some_and(|m| !m.is_empty());
        if mac_state == "RED" && critical(reasons) && p.st()?.is_empty() && q_truthy {
            let qo = q.unwrap_or_default();
            let busy_all = list_of(qo.get("busy"));
            let mut refusal = Value::Null;
            let mut not_a_file = Value::Null;
            if !actions_on {
                if let Some(newest) = newest_busy(&busy_all)
                    && now - f_of(self.state.get("would_pause_at")).unwrap_or(0.0) > 600.0
                {
                    self.state.insert("would_pause_at".into(), fnum(now)?);
                    let label = newest
                        .get("label")
                        .filter(|v| py::truthy(v))
                        .map_or_else(String::new, py::str_of);
                    self.log_decision(&format!(
                        "{} WOULD-PAUSE {} (actions off)",
                        now_local(now)?,
                        files::quoted(&label)
                    ))?;
                }
            } else if let Some(queue) = self.queue.clone() {
                let got = p.pause(
                    &busy_all,
                    queue.as_ref(),
                    s.num("pause_newest_call.lsof_timeout_s")?,
                )?;
                if let Some(got) = got {
                    let label = got
                        .busy
                        .get("label")
                        .filter(|v| py::truthy(v))
                        .map_or_else(String::new, py::str_of);
                    if !got.paused.is_empty() {
                        self.drop_pause_time();
                        self.state.insert("paused_at".into(), fnum(now)?); // max_minutes counts from here
                        self.state
                            .insert("paused_call".into(), Value::String(label.clone()));
                        self.log_decision(&format!(
                            "{} PAUSE {} pids {}",
                            now_local(now)?,
                            files::quoted(&label),
                            pid_list(&got.paused)
                        ))?;
                    }
                    if let Some(naf) = &got.not_a_file {
                        // SLOT_NOT_A_FILE; nothing paused through it
                        not_a_file = Value::String(naf.clone());
                        if Some(&not_a_file) != self.state.get("pause_not_a_file") {
                            self.log_decision(&format!(
                                "{} PAUSE-REFUSED {naf} is not a regular file",
                                now_local(now)?
                            ))?;
                        }
                    }
                    if !got.refused.is_empty() || got.failed.is_some() {
                        let why = got.failed.clone().unwrap_or_else(|| {
                            let ids: Vec<String> =
                                got.refused.iter().map(ToString::to_string).collect();
                            format!(
                                "pids {} have it open and do not run the queue launcher",
                                ids.join(",")
                            )
                        });
                        let tail = if got.paused.is_empty() {
                            "nothing paused".to_string()
                        } else {
                            format!("paused pids {}", pid_list(&got.paused))
                        };
                        refusal = json!({"text": format!("pause refused at {}: {why}; {tail}", got.slot),
                                         "pids": got.refused});
                    }
                }
            }
            if !refusal.is_null() && Some(&refusal) != self.state.get("pause_refused") {
                let text = refusal.get("text").map_or_else(String::new, py::str_of);
                self.log_decision(&format!("{} PAUSE-REFUSED {text}", now_local(now)?))?;
            }
            self.state.insert("pause_refused".into(), refusal); // the PAUSE_REFUSED alert while it holds
            self.state.insert("pause_not_a_file".into(), not_a_file); // the SLOT_NOT_A_FILE alert
        } else if p.st()?.is_empty() {
            // no pause check and nothing paused: the refusal no longer holds
            self.state.insert("pause_refused".into(), Value::Null);
            self.state.insert("pause_not_a_file".into(), Value::Null);
        }
        if readings_ok && matches!(mac_state, "GREEN" | "STEADY") {
            // calm: GREEN, or calm but busy
            if !self.state.contains_key("green_for_pause") {
                self.state.insert("green_for_pause".into(), fnum(now)?);
            }
            let gs = f_of(self.state.get("green_for_pause")).unwrap_or(now);
            if !p.st()?.is_empty() && now - gs >= s.num("pause_newest_call.resume_after_green_s")? {
                let got = p.resume("green")?;
                self.log_decision(&format!(
                    "{} RESUME pids {}",
                    now_local(now)?,
                    pid_list(&got)
                ))?;
            }
        } else {
            self.state.shift_remove("green_for_pause");
        }
        let cap = s.num("pause_newest_call.max_minutes")?; // 0: no limit
        let held = !p.st()?.is_empty();
        if cap != 0.0 && held && {
            if !self.state.contains_key("paused_at") {
                self.state.insert("paused_at".into(), fnum(now)?);
            }
            now - f_of(self.state.get("paused_at")).unwrap_or(now) >= cap * 60.0
        } {
            // from the cap time on, count clear ticks: every memory reading present and no RED memory reason that
            // holds the pause; any other tick starts the count again
            let n = if readings_ok && !cap_holds(mac_state, reasons) {
                int_of(self.state.get("cap_clear_ticks"))
                    .unwrap_or(0)
                    .saturating_add(1)
            } else {
                0
            };
            self.state.insert("cap_clear_ticks".into(), Value::from(n));
            if n >= s.int("slots.sustain_samples")? {
                self.resume_at_cap(now, cap, mac_state, &p)?;
            }
        } else {
            self.state.shift_remove("cap_clear_ticks");
        }
        let off = control("off.json", "off").0;
        if !p.st()?.is_empty() && (off.is_some() || self.dry || safe.is_some()) {
            let why = if safe.is_some() {
                "safe mode"
            } else {
                "off switch"
            };
            let got = p.resume(why)?;
            self.log_decision(&format!(
                "{} RESUME pids {} ({why})",
                now_local(now)?,
                pid_list(&got)
            ))?;
        }
        if p.st()?.is_empty() {
            self.drop_pause_time();
        }
        Ok(())
    }

    fn drop_pause_time(&mut self) {
        for k in ["paused_at", "paused_call", "cap_clear_ticks"] {
            self.state.shift_remove(k);
        }
    }

    /// No calm span came in time: continue the call and say so. Each capped pause raises its own PAUSE_MAX (keyed
    /// by the call and its pause time).
    fn resume_at_cap(
        &mut self,
        now: f64,
        cap: f64,
        mac_state: &str,
        p: &Pauser,
    ) -> Result<(), MmError> {
        let call = self
            .state
            .get("paused_call")
            .filter(|v| py::truthy(v))
            .map_or_else(String::new, py::str_of);
        let paused_at = py::repr(self.state.get("paused_at").unwrap_or(&Value::Null));
        let digest = Sha256::digest(format!("{call}|{paused_at}").as_bytes());
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let key = format!("PAUSE_MAX:{}", py::slice(&hex, None, Some(12)));
        let pids = p.resume("max pause time")?;
        let capg = py::fmt_g(cap);
        self.log_decision(&format!(
            "{} RESUME pids {} (max {capg} min paused, state {mac_state})",
            now_local(now)?,
            pid_list(&pids)
        ))?;
        let st = p.st()?;
        let qc = files::quoted(&call);
        let text = if !pids.is_empty() {
            let mut t = format!(
                "paused call {qc} continued after {capg} min paused with no calm span (pause_newest_call.max_minutes; \
                 state {mac_state}): pids {}",
                pid_list(&pids)
            );
            if pids.iter().any(|pid| st.contains_key(&pid.to_string())) {
                t.push_str("; updated pause record was not written; recovery will retry");
            }
            t
        } else if !st.is_empty() {
            // the record is still there: the resume itself failed; the next tick tries again
            format!(
                "paused call {qc} reached {capg} min paused (pause_newest_call.max_minutes; state {mac_state}), but \
                 the resume failed; pause record kept for retry"
            )
        } else {
            // the call ended while it was stopped; nothing continued
            format!(
                "paused call {qc} was gone at {capg} min paused (pause_newest_call.max_minutes; state {mac_state}): \
                 it ended while stopped, no pid to continue"
            )
        };
        self.hold(
            &key,
            "PAUSE_MAX",
            "ATTENTION",
            &text,
            now + HELD_SELF_S,
            Some("mm status"),
        )?;
        Ok(())
    }

    /// status.json: the machine's status record and the heartbeat, every tick (schemas/status.schema.json).
    #[allow(clippy::too_many_arguments)]
    pub fn status(
        &self,
        now: f64,
        mac_state: &str,
        reasons: &[String],
        q: Option<&Obj>,
        sample: Option<&Obj>,
        note: &str,
        extra: Option<(&Obj, ModeFlags, Option<f64>)>,
    ) -> Result<(), MmError> {
        let gate = obj_of(self.state.get("gate"));
        let empty = Map::new();
        let sample = sample.unwrap_or(&empty);
        let (active, flags, idle) = match extra {
            Some((a, f, i)) => (Some(a), f, i),
            None => (None, ModeFlags::default(), None),
        };
        let mut counts = Map::new();
        for l in ["ACTION", "ATTENTION", "INFO"] {
            counts.insert(l.into(), Value::from(0));
        }
        for a in active.into_iter().flat_map(|a| a.values()) {
            let level = a
                .get("level")
                .map_or_else(|| "INFO".to_string(), py::str_of);
            let n = int_of(counts.get(&level)).unwrap_or(0).saturating_add(1);
            counts.insert(level, Value::from(n));
        }
        let mode = if self.dry {
            "dry"
        } else if flags.off {
            "off"
        } else if flags.safe {
            "safe"
        } else if flags.observe {
            "observe"
        } else {
            "act"
        };
        let mut readings = Map::new();
        for k in [
            "free_pct",
            "swap_used_mb",
            "swap_total_mb",
            "comp_mb",
            "pressure",
            "seg_pct",
            "load5",
            "sys_pct",
            "cpu_pct",
            "psi_some_pct",
            "psi_full_pct",
        ] {
            let v = match sample.get(k) {
                Some(Value::Number(n)) if n.is_f64() => fround(n.as_f64().unwrap_or(0.0), 2)?,
                Some(v) => v.clone(),
                None => Value::Null,
            };
            readings.insert(k.into(), v);
        }
        let qo = q.cloned();
        let calls = match &qo {
            Some(q) => Value::from(mm_alerts::queue_calls(&list_of(q.get("busy")))?.len()),
            None => Value::Null,
        };
        let disk = self
            .cache
            .disk
            .flatten()
            .map_or(Ok(Value::Null), |d| fround(d, 1))?;
        let mut rec = Map::new();
        rec.insert("kind".into(), json!("machine"));
        rec.insert("time".into(), fnum(now)?);
        rec.insert("state".into(), json!(mac_state));
        rec.insert("reasons".into(), json!(reasons));
        rec.insert(
            "red_since".into(),
            gate.get("red_since").cloned().unwrap_or(Value::Null),
        );
        rec.insert("mode".into(), json!(mode));
        rec.insert(
            "slots".into(),
            qo.as_ref()
                .and_then(|q| q.get("slots"))
                .cloned()
                .unwrap_or(Value::Null),
        );
        rec.insert(
            "slots_would".into(),
            self.state
                .get("virtual_slots")
                .cloned()
                .unwrap_or(Value::Null),
        );
        rec.insert(
            "busy".into(),
            Value::from(len_of(qo.as_ref().and_then(|q| q.get("busy")))),
        );
        rec.insert(
            "waiting".into(),
            Value::from(len_of(qo.as_ref().and_then(|q| q.get("tickets")))),
        );
        rec.insert("readings".into(), Value::Object(readings));
        rec.insert("disk_gb".into(), disk);
        rec.insert(
            "sampler".into(),
            json!(if self.fallback { "commands" } else { "fast" }),
        );
        rec.insert("alerts".into(), Value::Object(counts));
        rec.insert("facts".into(), Value::Object(self.facts.clone()));
        rec.insert("calls".into(), calls);
        rec.insert(
            "idle_minutes".into(),
            idle.map_or(Ok(Value::Null), |m| fround(m, 1))?,
        );
        rec.insert(
            "heartbeat".into(),
            json!({"pid": std::process::id(), "tick": self.tick_n, "note": note}),
        );
        if extra.is_some()
            && let Some(Value::Object(rw)) = &self.ready_status
        {
            rec.insert("ready_work".into(), ready::status_part(rw));
        }
        rec.insert("user_yield".into(), self.user_yield_status.clone());
        let mut doc = mm_base::profile::stamp(&rec, None, Some(&self.mid));
        // [capacity] (U2, contract 2.5): only on full ticks with capacity.enabled; the inputs come from this record
        // alone. A host key that does not match the pattern omits the key (tick() logs it once).
        if extra.is_some()
            && let Some(cfg) = &self.capacity_cfg
            && let Ok(cap) = mm_decide::capacity_block(
                &mm_decide::CapacityInput::from_status(&doc, q.is_some()),
                cfg,
            )
        {
            doc.insert("capacity".into(), cap);
        }
        // [transport] (U3, contract 3.4): only with transport.enabled; no address and no port in it
        if let Some(cfg) = &self.transport_cfg
            && let Ok(t) = mm_decide::transport_block(now, cfg, &self.transport_peers)
        {
            doc.insert("transport".into(), t);
        }
        files::write(
            &dpath(&["status.json"])?,
            &files::dumps_sorted(&Value::Object(doc)),
        )
    }

    fn pool_status(
        &self,
        now: f64,
        s: &Settings,
        read: Option<&Value>,
        active: &Obj,
        pool: &dyn PoolAdapter,
    ) -> Result<(), MmError> {
        let keys: Vec<String> = active.keys().filter(|k| pool.owns(k)).cloned().collect();
        let rec = pool.status(read, s, now, &keys)?;
        let safe: String = pool
            .id()
            .chars()
            .map(|c| {
                if py::is_alnum(c) || "-_.".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        files::write(
            &dpath(&["pools", &format!("{safe}.json")])?,
            &files::dumps_sorted(&Value::Object(rec)),
        )
    }

    /// resources.json: every adapter's resource records, capped, each with this tick's time. Written on every good
    /// tick, even when empty; a failure costs one errors.log line, never the rest of the tick.
    fn resources(&self, now: f64, s: &Settings, gh: Option<&Value>, q: Option<&Obj>) {
        let r = (|| -> Result<(), MmError> {
            let mut recs: Vec<Value> = Vec::new();
            for pool in &self.pools {
                let read = if pool.scoped() {
                    self.pool_reads.get(&pool.id()).cloned().flatten()
                } else {
                    gh.cloned()
                };
                let part = if pool.scoped() {
                    format!("pool:{}", pool.id())
                } else {
                    "ci".to_string()
                };
                recs.extend(pool.records(read.as_ref(), s, now, &part));
            }
            if let Some(d) = &self.delivery {
                let u = self.cache.usage.clone().map(Value::Object);
                recs.extend(d.records(u.as_ref(), s, now, "delivery"));
            }
            if let Some(qa) = &self.queue {
                let qv = q.cloned().map(Value::Object);
                recs.extend(qa.records(qv.as_ref(), s, now, "queue"));
            }
            let capped = mm_decide::cap_records(&Value::Array(recs), &fnum(now)?);
            let t = fnum(now)?;
            let recs: Vec<Value> = capped
                .into_iter()
                .map(|r| {
                    let mut m = obj_of(Some(&r));
                    m.insert("time".into(), t.clone());
                    Value::Object(m)
                })
                .collect();
            let mut doc = Map::new();
            doc.insert("kind".into(), json!("resources"));
            doc.insert("time".into(), fnum(now)?);
            doc.insert("resources".into(), Value::Array(recs));
            let doc = mm_base::profile::stamp(&doc, None, Some(&self.mid));
            files::write(
                &dpath(&["resources.json"])?,
                &files::dumps_sorted(&Value::Object(doc)),
            )
        })();
        if let Err(e) = r {
            // resources.json is a view for agents, never a reason to stop the tick (nor is its log line)
            self.errors_log(&format!(
                "{} resources.json {}",
                mm_base::time::now_local(Some(now)),
                err_repr(&e)
            ));
        }
    }

    fn metrics(
        &self,
        now: f64,
        sample: &Obj,
        mac_state: &str,
        q: Option<&Obj>,
    ) -> Result<(), MmError> {
        let f = dpath(&["metrics.csv"])?;
        let cols = [
            "time",
            "machine_id",
            "state",
            "free_pct",
            "swap_used_mb",
            "swap_total_mb",
            "comp_mb",
            "pressure",
            "seg_pct",
            "load1",
            "load5",
            "sys_pct",
            "sys_pct_interval",
            "slots",
            "busy",
            "waiting",
            "disk_gb",
        ];
        let mut row = Map::new();
        row.insert("time".into(), json!(now_local(now)?));
        row.insert("machine_id".into(), json!(self.mid));
        row.insert("state".into(), json!(mac_state));
        row.insert(
            "slots".into(),
            self.state
                .get("virtual_slots")
                .cloned()
                .unwrap_or(Value::Null),
        );
        row.insert(
            "busy".into(),
            Value::from(len_of(q.and_then(|q| q.get("busy")))),
        );
        row.insert(
            "waiting".into(),
            Value::from(len_of(q.and_then(|q| q.get("tickets")))),
        );
        row.insert(
            "disk_gb".into(),
            self.cache.disk.flatten().map_or(Ok(Value::Null), fnum)?,
        );
        for c in cols {
            if let Some(v) = sample.get(c) {
                row.insert(c.into(), v.clone());
            }
        }
        let mut new = !f.exists();
        if !new && std::fs::metadata(&f).is_ok_and(|m| m.len() > 8 << 20) {
            let mut old = f.clone().into_os_string();
            old.push(".1");
            if std::fs::rename(&f, PathBuf::from(old)).is_ok() {
                new = true; // rotation of its own log
            }
        }
        let mut text = String::new();
        if new {
            text.push_str(&cols.join(","));
            text.push('\n');
        }
        let cells: Vec<String> = cols
            .iter()
            .map(|c| match row.get(*c) {
                None | Some(Value::Null) => String::new(),
                Some(Value::Number(n)) if n.is_f64() => py::fmt_f(n.as_f64().unwrap_or(0.0), 2),
                Some(v) => py::str_of(v),
            })
            .collect();
        text.push_str(&cells.join(","));
        text.push('\n');
        use std::io::Write as _;
        let mut out = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&f)
            .map_err(|e| files::io_err(&f, &e))?;
        out.write_all(text.as_bytes())
            .map_err(|e| files::io_err(&f, &e))
    }
}

/// The mode words of status.json.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModeFlags {
    pub observe: bool,
    pub off: bool,
    pub safe: bool,
}
