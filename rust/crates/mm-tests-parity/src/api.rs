// SPDX-License-Identifier: Apache-2.0
//! The adapter: the ONLY place that names the code under test of the T6 ports (C13's slot hysteresis and
//! IDLE_WITH_WORK work in mm-base, mm-decide, mm-alerts, mm-jobs, mm-super, and the `mm` binary). Each function has
//! the Python name and meaning. Wired to C13's API at 5cd57b0; `unwired` stays for an API that is not on the branch
//! yet (a test that needs one fails with its text).
#![allow(clippy::missing_panics_doc)]

use mm_base::{MmError, Settings};
use serde_json::{Map, Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

pub type Obj = Map<String, Value>;

/// The panic of an API C13 has not committed yet.
#[track_caller]
pub fn unwired(what: &str) -> ! {
    panic!("unwired: {what} (C13's API is not wired into the T6 adapter yet)")
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn obj_of(v: &Value) -> Obj {
    v.as_object()
        .cloned()
        .unwrap_or_else(|| panic!("not a JSON object: {v}"))
}

/// A float as a JSON value (finite only: a Rust JSON value cannot hold NaN or an infinity).
pub fn f(x: f64) -> Value {
    mm_base::pyjson::float_value(x).unwrap_or_else(|e| panic!("{x}: {e}"))
}

/// The number of a JSON value as f64 (an int or a float), or None.
pub fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => mm_base::pyjson::number_to_f64(n).ok(),
        _ => None,
    }
}

pub mod settings {
    //! mmcore: the settings defaults, the validator and the settings file.
    use super::*;

    /// `mmcore.defaults()`.
    pub fn defaults() -> Obj {
        mm_base::settings::defaults()
    }

    /// `mmcore.validate(flat)`.
    pub fn validate(flat: &Obj) -> Vec<String> {
        mm_base::settings::validate(flat, None)
    }

    /// `st = mmcore.Settings(); values = st.load(save=False)`: (st.problem, values).
    pub fn load_file() -> (Option<String>, Option<Settings>) {
        let mut f = mm_base::settings::SettingsFile::new(None, None).unwrap();
        let v = f.load(false).cloned();
        (f.problem.clone(), v)
    }
}

pub mod decide {
    //! mmdecide (pure).
    use super::*;

    /// `mmdecide.slot_decide(state, inp, s)` as a dict: `{"slots", "why", "held", "problem", "state"}`.
    pub fn slot_decide(state: &Value, inp: &Value, s: &Settings) -> Value {
        let i = mm_decide::SlotInput::from_value(inp).unwrap_or_else(|e| panic!("SlotInput: {e}"));
        let st = match state {
            Value::Null => None,
            other => Some(other),
        };
        mm_decide::slot_decide_value(st, &i, s)
            .unwrap_or_else(|e| panic!("slot_decide raised: {e}"))
            .to_value()
    }

    /// `mmdecide.classify(window, s)`: (state, reasons, complete).
    pub fn classify(window: &[Value], s: &Settings) -> (String, Vec<String>, bool) {
        let w: Vec<mm_decide::Sample> = window
            .iter()
            .map(|v| mm_decide::Sample::from_value(v).unwrap())
            .collect();
        let c = mm_decide::classify(&w, s, None, false).unwrap();
        (c.state, c.reasons, c.complete)
    }

    /// `mmdecide.self_check({}, inp, s)` as a dict (`inp` may hold `cleared_at`).
    pub fn self_check(inp: &Value, s: &Settings) -> Value {
        let st = mm_decide::SelfState::from_value(&json!({})).unwrap();
        let i = mm_decide::SelfInput::from_map(&obj_of(inp))
            .unwrap_or_else(|e| panic!("SelfInput: {e}"));
        mm_decide::self_check(&st, &i, s).unwrap().to_value()
    }

    /// `mmdecide.ready_free(would, busy)`.
    pub fn ready_free(would: Option<i64>, busy: i64) -> i64 {
        let w = would.map(Value::from);
        mm_decide::ready_free(w.as_ref(), Some(&Value::from(busy)))
            .unwrap_or_else(|e| panic!("ready_free: {e}"))
    }

    /// `mmdecide.ready_since(since, free, ready, now)`.
    pub fn ready_since(since: Option<f64>, free: i64, ready: i64, now: f64) -> Option<f64> {
        mm_decide::ready_since(since, free, ready, now)
    }
}

pub mod alerts {
    //! mmalerts.
    use super::*;

    /// `mmalerts.evaluate(snap, s, now)`: the condition records.
    pub fn evaluate(snap: &Value, s: &Settings, now: f64) -> Vec<Value> {
        let active = std::collections::BTreeSet::new();
        match mm_alerts::evaluate(&obj_of(snap), s, now, &active, None) {
            Ok(conds) => conds.iter().map(mm_alerts::Condition::to_value).collect(),
            Err(e) => panic!("mmalerts.evaluate raised: {e}"),
        }
    }
}

pub mod schema {
    //! mmschema.
    use super::*;

    /// `mmschema.load(name)`.
    pub fn load(name: &str) -> Value {
        mm_alerts::schema::load(name).unwrap_or_else(|e| panic!("schema {name}: {e}"))
    }

    /// `mmschema.validate(value, schema)`.
    pub fn validate(v: &Value, schema: &Value) -> Vec<String> {
        mm_alerts::schema::validate(v, schema).unwrap_or_else(|e| panic!("validate: {e}"))
    }
}

pub mod fleet {
    //! mmfleet.
    use super::*;

    /// `mmfleet.validate_status(st, {"id", "stale_after_s", "status_url"}, now)`: the checked status, or the
    /// FleetError text.
    pub fn validate_status(
        st: &Value,
        id: &str,
        stale_after_s: i64,
        url: &str,
        now: f64,
    ) -> Result<Value, String> {
        let cfg = mm_export::fleet::MachineConfig::for_status(
            id,
            url,
            mm_storage::num::Num::Int(i128::from(stale_after_s)),
        );
        mm_export::fleet::validate_status(st, &cfg, now).map_err(|e| e.0)
    }

    /// `mmfleet._strict_json(raw)`.
    pub fn strict_json(raw: &[u8]) -> Value {
        mm_export::fleet::strict_json(raw, 1 << 20)
            .unwrap_or_else(|e| panic!("strict_json: {}", e.0))
    }
}

pub mod profile {
    //! mmcore: the profile.
    use super::*;

    /// `mmcore.load_profile(path)`: the profile, or the MMError code.
    pub fn load(path: &Path) -> Result<Obj, String> {
        mm_base::profile::load_profile(Some(path)).map_err(|e| e.code.clone())
    }

    /// `mmcore.expand(p)`.
    pub fn expand(p: &str) -> String {
        mm_base::paths::expand(p, &[])
    }
}

pub mod recover {
    //! mmrecover: safe mode and the self-check clear record.
    use super::*;

    /// `mmcore.safe_state()`.
    pub fn safe_state() -> Option<Obj> {
        mm_base::settings::safe_state().unwrap_or_else(|e| panic!("safe_state: {e}"))
    }

    /// `mmcore.off_state()`.
    pub fn off_state() -> Option<Obj> {
        mm_base::settings::off_state().unwrap_or_else(|e| panic!("off_state: {e}"))
    }

    /// `mmrecover.enter_safe(reason, now)`.
    pub fn enter_safe(reason: &str, now: f64) {
        mm_jobs::recover::enter_safe(reason, now, None)
            .unwrap_or_else(|e| panic!("enter_safe: {e:?}"));
    }

    /// `mmrecover.clear_safe(why, now=now)`: the old safe record, or the MMError (code, text). Its writes go through
    /// the faults this thread set (`faults::write_atomic_permission`, `faults::recover_log_fails`).
    pub fn clear_safe(why: &str, now: f64) -> Result<Option<Obj>, (String, String)> {
        mm_jobs::recover::clear_safe_with(why, Some(now), &super::faults::FaultClearIo).map_err(
            |e| {
                let code = if e.class == "MMError" {
                    e.msg.split_whitespace().next().unwrap_or("").to_string()
                } else {
                    e.class.clone()
                };
                (code, e.msg.clone())
            },
        )
    }

    /// `mmrecover.read_clear()`: (cleared_at, problem).
    pub fn read_clear() -> (Option<f64>, Option<String>) {
        mm_jobs::recover::read_clear().unwrap_or_else(|e| panic!("read_clear raised: {e}"))
    }

    /// The self-check clear record's path (`mmrecover.CLEAR_FILE` in the data folder).
    pub fn clear_file() -> std::path::PathBuf {
        mm_base::paths::path(&["state", "self-check-clear.json"]).unwrap()
    }
}

pub mod ready {
    //! mmready: the ready-work reader and the idle timer record.
    use super::*;

    /// `mmready.FILES_MAX`.
    pub const FILES_MAX: usize = mm_super::ready::FILES_MAX;
    /// `mmready.STATE_NAME`.
    pub const STATE_NAME: &str = mm_super::ready::STATE_NAME;

    /// `mmready.read_file(path, name, now, stale_minutes)`: one owner record.
    pub fn read_file(path: &Path, name: &str, now: f64, stale_minutes: f64) -> Value {
        mm_super::ready::read_file(path, name, now, stale_minutes, None)
            .to_value()
            .unwrap_or_else(|e| panic!("read_file record: {e}"))
    }

    /// `mmready.load_since()`: (since, error).
    pub fn load_since() -> (Option<f64>, Option<String>) {
        mm_super::ready::load_since()
    }
}

pub mod faults {
    //! The module patches of the Python tests (`mock.patch.object(...)`), each undone when its guard drops. They hold
    //! for the test's own thread (the supervisor ticks on it): mm-super's keep_copy patch, and the adapter's own
    //! fault table, which the supervisor's `fail_write` / `ready_open` seams and the clear record's `ClearIo` read.
    use mm_jobs::error::JobError;
    use std::cell::RefCell;
    use std::path::Path;

    /// The faults this thread set.
    #[derive(Default)]
    struct Table {
        /// `mmcore.write_atomic` raises PermissionError(13) for a target whose name starts with one of these.
        write_permission: Vec<String>,
        /// `mmcore.write_atomic` / `mmcore.append_line` raise OSError(28) for a target with one of these names.
        no_space: Vec<String>,
        /// `mmrecover.log` raises OSError(28).
        log_fails: bool,
        /// Runs right after the ready-work folder is opened.
        ready_open: Option<Box<dyn FnMut() + Send>>,
    }

    thread_local! {
        static TABLE: RefCell<Table> = RefCell::default();
    }

    /// Undoes one fault when dropped.
    pub struct Fault {
        undo: Option<Box<dyn FnOnce()>>,
        _keep_copy: Option<mm_super::ctlfile::KeepCopyGuard>,
    }

    impl std::fmt::Debug for Fault {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Fault")
        }
    }

    impl Drop for Fault {
        fn drop(&mut self) {
            if let Some(u) = self.undo.take() {
                u();
            }
        }
    }

    fn with<R>(f: impl FnOnce(&mut Table) -> R) -> R {
        TABLE.with(|t| f(&mut t.borrow_mut()))
    }

    fn undo(f: impl FnOnce(&mut Table) + 'static) -> Fault {
        Fault {
            undo: Some(Box::new(move || with(f))),
            _keep_copy: None,
        }
    }

    fn base(p: &Path) -> String {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// `mock.patch.object(mmsuper, "keep_copy", lambda *a, **k: (None, why))`.
    pub fn keep_copy_fails(why: &str) -> Fault {
        let why = why.to_string();
        let g =
            mm_super::ctlfile::patch_keep_copy(Box::new(move |_, _, _| (None, Some(why.clone()))));
        Fault {
            undo: None,
            _keep_copy: Some(g),
        }
    }

    /// `mmcore.write_atomic` raises `PermissionError(13)` for a target whose name starts with `prefix`
    /// (the clear record: "self-check-clear").
    pub fn write_atomic_permission(prefix: &str) -> Fault {
        let p = prefix.to_string();
        with(|t| t.write_permission.push(p.clone()));
        undo(move |t| t.write_permission.retain(|x| *x != p))
    }

    /// `mmcore.write_atomic` raises `OSError(28, "No space left on device")` for a target named `name`
    /// (the idle timer record: "ready-work.json").
    pub fn write_atomic_no_space(name: &str) -> Fault {
        let n = name.to_string();
        with(|t| t.no_space.push(n.clone()));
        undo(move |t| {
            if let Some(i) = t.no_space.iter().position(|x| *x == n) {
                t.no_space.remove(i);
            }
        })
    }

    /// `mmcore.append_line` raises `OSError(28)` for a target named `name` ("errors.log").
    pub fn append_line_no_space(name: &str) -> Fault {
        write_atomic_no_space(name)
    }

    /// `mock.patch.object(mmrecover, "log", ...)` raising `OSError(28)`.
    pub fn recover_log_fails() -> Fault {
        with(|t| t.log_fails = true);
        undo(|t| t.log_fails = false)
    }

    /// `os.open` patched: `f()` runs right after the ready-work folder is opened (the pinned folder fd).
    pub fn after_ready_folder_open(f: Box<dyn FnMut() + Send>) -> Fault {
        with(|t| t.ready_open = Some(f));
        undo(|t| t.ready_open = None)
    }

    /// The supervisor's `fail_write` seam: the error for a write of `p`, if a fault names it.
    pub(crate) fn fail_write(p: &Path) -> Option<std::io::Error> {
        let b = base(p);
        with(|t| t.no_space.contains(&b)).then(|| std::io::Error::from_raw_os_error(28))
    }

    /// The supervisor's `ready_open` seam (the hook runs outside the table's borrow).
    pub(crate) fn ready_open() {
        let hook = with(|t| t.ready_open.take());
        if let Some(mut h) = hook {
            h();
            with(|t| {
                if t.ready_open.is_none() {
                    t.ready_open = Some(h);
                }
            });
        }
    }

    /// The clear record's writes with this thread's faults (`mmcore.write_atomic`, `mmrecover.log` patched).
    #[derive(Debug)]
    pub(crate) struct FaultClearIo;

    impl mm_jobs::recover::ClearIo for FaultClearIo {
        fn write(&self, path: &Path, text: &str) -> Result<(), JobError> {
            let b = base(path);
            let p = path.to_string_lossy();
            if with(|t| t.write_permission.iter().any(|x| b.starts_with(x.as_str()))) {
                return Err(JobError::os(
                    &std::io::Error::from_raw_os_error(13),
                    Some(&p),
                ));
            }
            if with(|t| t.no_space.contains(&b)) {
                return Err(JobError::os(
                    &std::io::Error::from_raw_os_error(28),
                    Some(&p),
                ));
            }
            mm_jobs::recover::RealClearIo.write(path, text)
        }
        fn log(&self, line: &str, now: Option<f64>) -> Result<(), JobError> {
            if with(|t| t.log_fails) {
                return Err(JobError::os(&std::io::Error::from_raw_os_error(28), None));
            }
            mm_jobs::recover::RealClearIo.log(line, now)
        }
    }
}

pub mod sup {
    //! mm-super: `mmsuper.Supervisor(profile, kernel=False, clock=..., sampler=..., sizes=False, slow_jobs=False,
    //! check_readings=False, boot=...)` on the real dependencies, each wrapped by a test type for the Python patches:
    //! `mmread.disk_free_gb`, `sup.queue.read`, `sup._control` (the fixed `would`), and records of the signals and
    //! commands (the Python `os.kill`/`Pauser`/`Trim._start` recorders).
    use super::*;
    use mm_super::{Host, Obj, QueueAdapter, Recovery};
    use std::ffi::OsString;
    use std::path::PathBuf;

    /// A fixed test clock that the test moves (`clock = {"t": ...}; clock=lambda: clock["t"]`).
    #[derive(Debug, Clone)]
    pub struct TestClock(Arc<Mutex<f64>>);

    impl TestClock {
        pub fn new(t: f64) -> TestClock {
            TestClock(Arc::new(Mutex::new(t)))
        }
        pub fn get(&self) -> f64 {
            *lock(&self.0)
        }
        pub fn set(&self, t: f64) {
            *lock(&self.0) = t;
        }
        pub fn add(&self, dt: f64) {
            *lock(&self.0) += dt;
        }
    }

    /// `sampler(now, ticks) -> (sample, ticks)`: the sample at `now`.
    pub type SampleFn = Box<dyn FnMut(f64) -> Obj + Send>;
    /// `sup.queue.read = lambda now: f(now, read(now))`: given the real read (an empty dict when it failed).
    pub type QueueRead = Box<dyn FnMut(f64, Obj) -> Obj + Send>;

    /// The keyword arguments.
    #[derive(Default)]
    pub struct Opts {
        pub clock: Option<TestClock>,
        pub sampler: Option<SampleFn>,
        /// `boot=lambda: {...}`; None: the real boot facts.
        pub boot: Option<Value>,
        pub dry_run: bool,
        /// `mmread.disk_free_gb` replaced by this free disk (GB).
        pub disk_free_gb: Option<f64>,
        pub queue_read: Option<QueueRead>,
        /// `sup._control` replaced by `sup.state["virtual_slots"] = would` (test_idle_work's fixed `would`).
        pub would: Option<Arc<Mutex<i64>>>,
    }

    impl std::fmt::Debug for Opts {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Opts")
                .field("dry_run", &self.dry_run)
                .finish_non_exhaustive()
        }
    }

    #[derive(Default)]
    struct Hooks {
        disk_free_gb: Mutex<Option<f64>>,
        queue_read: Mutex<Option<QueueRead>>,
        signals: Mutex<Vec<(i64, String)>>,
        commands: Mutex<Vec<Vec<String>>>,
    }

    struct TestHost {
        real: mm_super::RealHost,
        h: Arc<Hooks>,
    }

    impl Host for TestHost {
        fn kernel_log(&self) -> Option<String> {
            self.real.kernel_log()
        }
        fn pmset(&self) -> Option<String> {
            self.real.pmset()
        }
        fn service(&self) -> Option<String> {
            self.real.service()
        }
        fn platform(&self) -> String {
            self.real.platform()
        }
        fn evidence_argvs(&self) -> Vec<Vec<String>> {
            self.real.evidence_argvs()
        }
        fn parse_kernel_line(&self, line: &str) -> Option<Obj> {
            self.real.parse_kernel_line(line)
        }
        fn memory_sample(
            &self,
            now: f64,
            ticks: Option<Value>,
        ) -> Result<(Obj, Option<Value>), MmError> {
            self.real.memory_sample(now, ticks)
        }
        fn command_sample(
            &self,
            now: f64,
            ticks: Option<Value>,
        ) -> Result<(Obj, Option<Value>), MmError> {
            self.real.command_sample(now, ticks)
        }
        fn check_readings(&self, now: f64) -> Result<Vec<String>, MmError> {
            self.real.check_readings(now)
        }
        fn disk_free_gb(&self) -> Option<f64> {
            match *lock(&self.h.disk_free_gb) {
                Some(gb) => Some(gb),
                None => self.real.disk_free_gb(),
            }
        }
        fn disk_total_gb(&self) -> Result<Option<f64>, MmError> {
            self.real.disk_total_gb()
        }
        fn machine_facts(&self) -> Result<Value, MmError> {
            self.real.machine_facts()
        }
        fn read_ps(&self) -> Option<Vec<mm_super::Proc>> {
            self.real.read_ps()
        }
        fn run(&self, argv: &[String], timeout_s: f64) -> (Option<i64>, String) {
            lock(&self.h.commands).push(argv.to_vec());
            self.real.run(argv, timeout_s)
        }
        fn parse_pmset(&self, text: &str) -> Option<bool> {
            self.real.parse_pmset(text)
        }
        fn pid_alive(&self, pid: i64) -> bool {
            self.real.pid_alive(pid)
        }
        fn live_named(
            &self,
            procs: &[mm_super::Proc],
            spec: &Obj,
        ) -> Result<Vec<mm_super::Proc>, MmError> {
            self.real.live_named(procs, spec)
        }
        fn file_writers(&self, query: &str, timeout_s: f64) -> Option<Vec<i64>> {
            self.real.file_writers(query, timeout_s)
        }
        fn flock_held(&self, path: &Path) -> bool {
            self.real.flock_held(path)
        }
        fn proc_argv(&self, pid: i64) -> Option<Vec<OsString>> {
            self.real.proc_argv(pid)
        }
        fn proc_cwd(&self, pid: i64, timeout_s: f64) -> Option<String> {
            self.real.proc_cwd(pid, timeout_s)
        }
        fn proc_interpreter(&self, pid: i64, launcher: &str) -> bool {
            self.real.proc_interpreter(pid, launcher)
        }
        fn kill_children(&self) -> usize {
            lock(&self.h.signals).push((0, "kill_children".into()));
            self.real.kill_children()
        }
        fn tail(&self, file: &Path, offset: Option<u64>) -> Box<dyn mm_super::TailFile> {
            self.real.tail(file, offset)
        }
        fn descendants(&self, procs: &[mm_super::Proc], root: i64) -> Vec<i64> {
            self.real.descendants(procs, root)
        }
    }

    /// The real recovery; each SIGSTOP and SIGCONT is recorded.
    struct TestRecovery {
        real: mm_super::RealRecovery,
        h: Arc<Hooks>,
    }

    impl Recovery for TestRecovery {
        fn log(&self, line: &str, now: Option<f64>) -> Result<(), MmError> {
            self.real.log(line, now)
        }
        fn start_time(&self, pid: i64) -> Option<String> {
            self.real.start_time(pid)
        }
        fn read_paused(&self) -> Result<Obj, MmError> {
            self.real.read_paused()
        }
        fn add_paused(&self, entries: &Obj) -> Result<(), MmError> {
            self.real.add_paused(entries)
        }
        fn drop_paused(&self, pids: &[String]) -> Result<(), MmError> {
            self.real.drop_paused(pids)
        }
        fn stop_process(&self, pid: i64, expected: &Value) -> Result<(), MmError> {
            lock(&self.h.signals).push((pid, "SIGSTOP".into()));
            self.real.stop_process(pid, expected)
        }
        fn resume_paused(
            &self,
            why: &str,
            now: Option<f64>,
            legacy: Option<&Obj>,
        ) -> Result<Vec<i64>, MmError> {
            let pids = self.real.resume_paused(why, now, legacy)?;
            lock(&self.h.signals).extend(pids.iter().map(|p| (*p, "SIGCONT".to_string())));
            Ok(pids)
        }
        fn note_start(&self, now: f64, s: &Settings) -> Result<mm_super::StartNote, MmError> {
            self.real.note_start(now, s)
        }
        fn starting_status(&self, now: f64, mid: &str) -> Result<(), MmError> {
            self.real.starting_status(now, mid)
        }
        fn start_ref(&self, now: f64) -> Result<Option<f64>, MmError> {
            self.real.start_ref(now)
        }
        fn note_clean_exit(&self) -> Result<(), MmError> {
            self.real.note_clean_exit()
        }
        fn enter_safe(&self, reason: &str, now: f64, mid: &str) -> Result<(), MmError> {
            self.real.enter_safe(reason, now, mid)
        }
        fn mark_safe_slot_write(&self, text: &str) -> Result<(), MmError> {
            self.real.mark_safe_slot_write(text)
        }
        fn boot_facts(&self, expected_jobs: &[Value]) -> Result<Obj, MmError> {
            self.real.boot_facts(expected_jobs)
        }
        fn boot_record(&self) -> Result<Option<Value>, MmError> {
            self.real.boot_record()
        }
        fn save_boot(&self, rec: &Obj) -> Result<(), MmError> {
            self.real.save_boot(rec)
        }
        fn stamp_watchdog(&self, now: f64) -> Result<(), MmError> {
            self.real.stamp_watchdog(now)
        }
        fn watchdog_age(&self, now: f64) -> Result<Option<f64>, MmError> {
            self.real.watchdog_age(now)
        }
        fn ping(&self, url: &str, timeout_s: f64) -> String {
            self.real.ping(url, timeout_s)
        }
        fn log_ping(&self, result: &str, now: f64) -> Result<(), MmError> {
            self.real.log_ping(result, now)
        }
        fn data_facts(&self) -> Result<(Option<bool>, Option<f64>), MmError> {
            self.real.data_facts()
        }
    }

    /// The real adapters; the queue's read goes through the test's `queue_read`.
    struct TestAdapters {
        real: mm_super::RealAdapters,
        h: Arc<Hooks>,
    }

    impl mm_super::Adapters for TestAdapters {
        fn queue(&self, profile: &Obj) -> Result<Option<Arc<dyn QueueAdapter>>, MmError> {
            Ok(self.real.queue(profile)?.map(|inner| {
                Arc::new(TestQueue {
                    inner,
                    h: self.h.clone(),
                }) as Arc<dyn QueueAdapter>
            }))
        }
        fn pools(&self, profile: &Obj) -> Result<Vec<Arc<dyn mm_super::PoolAdapter>>, MmError> {
            self.real.pools(profile)
        }
        fn delivery(
            &self,
            profile: &Obj,
        ) -> Result<Option<Arc<dyn mm_super::DeliveryAdapter>>, MmError> {
            self.real.delivery(profile)
        }
    }

    struct TestQueue {
        inner: Arc<dyn QueueAdapter>,
        h: Arc<Hooks>,
    }

    impl QueueAdapter for TestQueue {
        fn slots_path(&self) -> PathBuf {
            self.inner.slots_path()
        }
        fn history_log(&self) -> PathBuf {
            self.inner.history_log()
        }
        fn sample_log(&self) -> PathBuf {
            self.inner.sample_log()
        }
        fn last_sample(&self, now: f64) -> (Option<Obj>, Option<f64>) {
            self.inner.last_sample(now)
        }
        fn read(&self, now: f64) -> Result<Obj, String> {
            let r = self.inner.read(now);
            match lock(&self.h.queue_read).as_mut() {
                Some(f) => Ok(f(now, r.unwrap_or_default())),
                None => r,
            }
        }
        fn parse_history(&self, line: &str) -> Option<Obj> {
            self.inner.parse_history(line)
        }
        fn slot_file(&self, name: &str) -> PathBuf {
            self.inner.slot_file(name)
        }
        fn launcher(&self) -> Vec<String> {
            self.inner.launcher()
        }
        fn runs_launcher(
            &self,
            argv: Option<&[OsString]>,
            cwd: &dyn Fn() -> Option<String>,
        ) -> bool {
            self.inner.runs_launcher(argv, cwd)
        }
        fn exclusive_argv(&self, cmd: &[String]) -> Vec<String> {
            self.inner.exclusive_argv(cmd)
        }
        fn exclusive_env(&self) -> Vec<(String, String)> {
            self.inner.exclusive_env()
        }
        fn shared_argv(&self, cmd: &[String]) -> Vec<String> {
            self.inner.shared_argv(cmd)
        }
        fn records(&self, read: Option<&Value>, s: &Settings, now: f64, part: &str) -> Vec<Value> {
            self.inner.records(read, s, now, part)
        }
    }

    fn deps(h: &Arc<Hooks>) -> mm_super::Deps {
        mm_super::Deps {
            host: Arc::new(TestHost {
                real: mm_super::RealHost::default(),
                h: h.clone(),
            }),
            recovery: Arc::new(TestRecovery {
                real: mm_super::RealRecovery,
                h: h.clone(),
            }),
            deletes: Arc::new(mm_super::RealDeletes::default()),
            adapters: Arc::new(TestAdapters {
                real: mm_super::RealAdapters::default(),
                h: h.clone(),
            }),
            service: Arc::new(mm_super::RealService),
        }
    }

    pub struct Supervisor {
        pub inner: mm_super::Supervisor,
        h: Arc<Hooks>,
        would: Option<Arc<Mutex<i64>>>,
        /// How often the slot controller ran (the replaced `_control` of test_idle_work counts its calls).
        pub control_calls: usize,
        deletes_kicks: Arc<Mutex<usize>>,
    }

    impl std::fmt::Debug for Supervisor {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Supervisor")
                .field("inner", &self.inner)
                .finish_non_exhaustive()
        }
    }

    impl Supervisor {
        /// `mmsuper.Supervisor(profile, kernel=False, sizes=False, slow_jobs=False, check_readings=False, ...)`.
        pub fn new(profile: &Obj, o: Opts) -> Supervisor {
            let h = Arc::new(Hooks::default());
            *lock(&h.disk_free_gb) = o.disk_free_gb;
            *lock(&h.queue_read) = o.queue_read;
            let clock = o
                .clock
                .map(|c| Arc::new(move || c.get()) as mm_super::Clock);
            let sampler = o.sampler.map(|mut f| {
                Box::new(move |t: f64, ticks: Option<Value>| Ok((f(t), ticks))) as mm_super::Sampler
            });
            let boot = o
                .boot
                .map(|b| Box::new(move || Ok(obj_of(&b))) as mm_super::BootFn);
            let opts = mm_super::Options {
                dry_run: o.dry_run,
                kernel: false,
                allow_live_slots: false,
                clock,
                sampler,
                sizes: false,
                slow_jobs: false,
                delete_extra: Vec::new(),
                check_readings: false,
                boot,
            };
            let mut inner = mm_super::Supervisor::new(profile.clone(), opts, deps(&h))
                .unwrap_or_else(|e| panic!("Supervisor: {e:?}"));
            if o.would.is_some() {
                inner.seams.no_control = true;
            }
            // the adapter's fault table (faults::*): with no fault set, both seams change nothing
            inner.seams.fail_write = Some(Box::new(|p: &Path| super::faults::fail_write(p)));
            inner.seams.ready_open = Some(Box::new(|_: &Path| super::faults::ready_open()));
            Supervisor {
                inner,
                h,
                would: o.would,
                control_calls: 0,
                deletes_kicks: Arc::new(Mutex::new(0)),
            }
        }

        /// `sup.tick()` (with the fixed `would` set where the replaced `_control` sets it).
        pub fn tick(&mut self) {
            if let Some(w) = &self.would {
                let w = *lock(w);
                self.inner
                    .state
                    .insert("virtual_slots".into(), Value::from(w));
            }
            self.control_calls += 1;
            self.inner.tick().unwrap_or_else(|e| panic!("tick: {e:?}"));
        }

        /// `sup.check_self(tick_s, tick_errors)`.
        pub fn check_self(&mut self, tick_s: f64, tick_errors: i64) -> Value {
            self.inner
                .check_self(tick_s, tick_errors)
                .unwrap_or_else(|e| panic!("check_self: {e:?}"))
                .to_value()
        }

        /// `sup.state.get(key)`.
        pub fn state_get(&self, key: &str) -> Option<Value> {
            self.inner.state.get(key).cloned()
        }

        /// `sup.state[key] = v`.
        pub fn state_set(&mut self, key: &str, v: Value) {
            self.inner.state.insert(key.to_string(), v);
        }

        /// `sup.state.get("controller") or {}`: the slot controller's own state.
        pub fn controller(&self) -> Obj {
            self.inner
                .state
                .get("controller")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default()
        }

        /// `sup.deletes.kick = lambda *a: calls.append(a)`: the kicks are counted, none starts.
        pub fn record_deletes_kicks(&mut self) {
            let n = self.deletes_kicks.clone();
            self.inner.seams.deletes_kick = Some(Box::new(move |_| {
                *lock(&n) += 1;
                false
            }));
        }

        /// How many deletes kicks the recorder saw.
        pub fn deletes_kicks(&self) -> usize {
            *lock(&self.deletes_kicks)
        }

        /// Every SIGSTOP, SIGCONT and child kill the supervisor sent so far.
        pub fn signals_sent(&self) -> Vec<(i64, String)> {
            lock(&self.h.signals).clone()
        }

        /// Every command the supervisor's host ran so far.
        pub fn commands_run(&self) -> Vec<Vec<String>> {
            lock(&self.h.commands).clone()
        }
    }
}
