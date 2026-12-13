// SPDX-License-Identifier: Apache-2.0
//! Fakes for the supervisor's outside APIs, and a temporary data folder. No real process is paused, signalled or
//! killed: the fake recovery records the pids it would stop or continue.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects
)]

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use mm_alerts::conditions::Condition;
use mm_base::{MmError, Settings};
use mm_super::deps::*;
use serde_json::{Map, Value, json};

pub fn obj(v: Value) -> Obj {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// mm-base's data folder is process-global (MM_DATA): tests that use it take this lock.
static DATA_LOCK: Mutex<()> = Mutex::new(());

/// A temporary data folder set as MM_DATA (and MM_CODE at the checkout), held for the test's life.
pub struct TempData {
    pub root: PathBuf,
    pub data: PathBuf,
    _guard: MutexGuard<'static, ()>,
}

impl TempData {
    pub fn new() -> TempData {
        let guard = lock(&DATA_LOCK);
        let base = std::env::temp_dir();
        let mut n = 0u32;
        let root = loop {
            let r = base.join(format!(
                "mm-c7-test-{}-{}-{n}",
                std::process::id(),
                mm_base::time::now() as u64
            ));
            if std::fs::create_dir(&r).is_ok() {
                break r;
            }
            n += 1;
        };
        let data = root.join("data");
        for d in ["state", "pools", "queue"] {
            std::fs::create_dir_all(data.join(d)).unwrap();
        }
        mm_base::paths::set_env("MM_DATA", data.to_str().unwrap());
        mm_base::paths::set_env("MM_BASE", root.join("base").to_str().unwrap());
        let code = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        mm_base::paths::set_env("MM_CODE", code.canonicalize().unwrap().to_str().unwrap());
        TempData {
            root,
            data,
            _guard: guard,
        }
    }

    pub fn file(&self, parts: &[&str]) -> PathBuf {
        let mut p = self.data.clone();
        for x in parts {
            p.push(x);
        }
        p
    }

    pub fn read(&self, parts: &[&str]) -> String {
        std::fs::read_to_string(self.file(parts)).unwrap_or_default()
    }

    pub fn json(&self, parts: &[&str]) -> Value {
        mm_base::pyjson::loads(&self.read(parts)).unwrap_or(Value::Null)
    }

    pub fn decisions(&self) -> String {
        self.read(&["state", "decisions.log"])
    }

    /// alerts.jsonl records.
    pub fn pushed(&self) -> Vec<Obj> {
        self.read(&["alerts.jsonl"])
            .lines()
            .filter_map(|l| mm_base::pyjson::loads(l).ok())
            .map(obj)
            .collect()
    }

    pub fn names(&self) -> Vec<String> {
        self.pushed()
            .iter()
            .map(|r| r["name"].as_str().unwrap_or("").to_string())
            .collect()
    }

    /// settings.toml from `section.key = value` lines (values as TOML text).
    pub fn settings(&self, kv: &[(&str, &str)]) {
        let mut by: Vec<(String, Vec<String>)> = Vec::new();
        for (k, v) in kv {
            let (sec, key) = k.split_once('.').unwrap();
            match by.iter_mut().find(|(s, _)| s == sec) {
                Some((_, l)) => l.push(format!("{key} = {v}")),
                None => by.push((sec.to_string(), vec![format!("{key} = {v}")])),
            }
        }
        let text: String = by
            .iter()
            .map(|(s, l)| format!("[{s}]\n{}\n", l.join("\n")))
            .collect();
        std::fs::write(self.file(&["settings.toml"]), text).unwrap();
        // a new mtime for the settings cache even within one clock tick
        let f = std::fs::File::options()
            .append(true)
            .open(self.file(&["settings.toml"]))
            .unwrap();
        let t = std::time::SystemTime::now()
            + std::time::Duration::from_secs(
                N.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1,
            );
        f.set_modified(t).unwrap();
    }
}

static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Drop for TempData {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

// ------------------------------------------------------------------------------------------------ host

#[derive(Default)]
pub struct FakeHostState {
    pub procs: Option<Vec<Proc>>,
    pub writers: Option<Vec<i64>>,
    pub argv: HashMap<i64, Vec<String>>,
    pub check: Vec<String>,
    pub command_samples: usize,
    pub service: Option<String>,
    pub killed: usize,
    pub alive: Vec<i64>,
    pub disk: Option<f64>,
}

#[derive(Default, Clone)]
pub struct FakeHost(pub Arc<Mutex<FakeHostState>>);

impl FakeHost {
    pub fn st(&self) -> MutexGuard<'_, FakeHostState> {
        lock(&self.0)
    }
}

pub fn calm_sample(now: f64) -> Obj {
    obj(
        json!({"t": now, "free_pct": 80, "swap_used_mb": 100, "swap_total_mb": 2048, "comp_mb": 300,
               "pressure": 1, "seg_pct": 1, "load1": 1, "load5": 1, "sys_pct": null, "sys_pct_fixture": 10}),
    )
}

pub struct EmptyTail;
impl TailFile for EmptyTail {
    fn new_lines(&mut self) -> Option<Vec<String>> {
        Some(Vec::new())
    }
    fn offset(&self) -> Option<u64> {
        Some(0)
    }
}

impl Host for FakeHost {
    fn kernel_log(&self) -> Option<String> {
        None
    }
    fn pmset(&self) -> Option<String> {
        None
    }
    fn service(&self) -> Option<String> {
        self.st().service.clone()
    }
    fn platform(&self) -> String {
        "darwin".into()
    }
    fn evidence_argvs(&self) -> Vec<Vec<String>> {
        Vec::new()
    }
    fn parse_kernel_line(&self, _line: &str) -> Option<Obj> {
        None
    }
    fn memory_sample(
        &self,
        now: f64,
        ticks: Option<Value>,
    ) -> Result<(Obj, Option<Value>), MmError> {
        Ok((calm_sample(now), ticks))
    }
    fn command_sample(
        &self,
        now: f64,
        ticks: Option<Value>,
    ) -> Result<(Obj, Option<Value>), MmError> {
        self.st().command_samples += 1;
        Ok((calm_sample(now), ticks))
    }
    fn check_readings(&self, _now: f64) -> Result<Vec<String>, MmError> {
        Ok(self.st().check.clone())
    }
    fn disk_free_gb(&self) -> Option<f64> {
        self.st().disk.or(Some(500.0))
    }
    fn disk_total_gb(&self) -> Result<Option<f64>, MmError> {
        Ok(Some(994.66))
    }
    fn machine_facts(&self) -> Result<Value, MmError> {
        Ok(
            json!({"cores": 10, "p_cores": 8, "e_cores": 2, "cpu_model": "Fake\u{7}CPU", "ram_mb": 65536}),
        )
    }
    fn read_ps(&self) -> Option<Vec<Proc>> {
        Some(self.st().procs.clone().unwrap_or_default())
    }
    fn run(&self, _argv: &[String], _timeout_s: f64) -> (Option<i64>, String) {
        (None, String::new())
    }
    fn parse_pmset(&self, _text: &str) -> Option<bool> {
        None
    }
    fn pid_alive(&self, pid: i64) -> bool {
        self.st().alive.contains(&pid)
    }
    fn live_named(&self, _procs: &[Proc], _spec: &Obj) -> Result<Vec<Proc>, MmError> {
        Ok(Vec::new())
    }
    fn file_writers(&self, _query: &str, _timeout_s: f64) -> Option<Vec<i64>> {
        self.st().writers.clone()
    }
    fn flock_held(&self, _path: &Path) -> bool {
        false
    }
    fn proc_argv(&self, pid: i64) -> Option<Vec<OsString>> {
        self.st()
            .argv
            .get(&pid)
            .map(|v| v.iter().map(OsString::from).collect())
    }
    fn proc_cwd(&self, _pid: i64, _timeout_s: f64) -> Option<String> {
        None
    }
    fn proc_interpreter(&self, _pid: i64, _launcher: &str) -> bool {
        true
    }
    fn kill_children(&self) -> usize {
        self.st().killed += 1;
        0
    }
    fn tail(&self, _file: &Path, _offset: Option<u64>) -> Box<dyn TailFile> {
        Box::new(EmptyTail)
    }
}

// ------------------------------------------------------------------------------------------------ recovery

#[derive(Default)]
pub struct FakeRecState {
    pub paused: Obj,
    pub births: HashMap<i64, String>,
    pub stopped: Vec<i64>,
    pub resumed: Vec<(String, Vec<i64>)>,
    pub logs: Vec<String>,
    pub clean_exits: usize,
    pub note: Option<StartNote>,
    pub safe: Vec<String>,
    pub stamps: Vec<f64>,
    pub watchdog_age: Option<f64>,
    pub start_ref: Option<f64>,
    /// Some: read_paused fails with this text (an unreadable pause record).
    pub paused_error: Option<String>,
}

#[derive(Default, Clone)]
pub struct FakeRecovery(pub Arc<Mutex<FakeRecState>>);

impl FakeRecovery {
    pub fn st(&self) -> MutexGuard<'_, FakeRecState> {
        lock(&self.0)
    }
}

impl Recovery for FakeRecovery {
    fn log(&self, line: &str, _now: Option<f64>) -> Result<(), MmError> {
        self.st().logs.push(line.to_string());
        Ok(())
    }
    fn start_time(&self, pid: i64) -> Option<String> {
        self.st().births.get(&pid).cloned()
    }
    fn read_paused(&self) -> Result<Obj, MmError> {
        let s = self.st();
        match &s.paused_error {
            Some(e) => Err(MmError::new("JSONDecodeError", e.clone(), "none")),
            None => Ok(s.paused.clone()),
        }
    }
    fn add_paused(&self, entries: &Obj) -> Result<(), MmError> {
        let mut s = self.st();
        for (k, v) in entries {
            s.paused.insert(k.clone(), v.clone());
        }
        Ok(())
    }
    fn drop_paused(&self, pids: &[String]) -> Result<(), MmError> {
        let mut s = self.st();
        for p in pids {
            s.paused.shift_remove(p);
        }
        Ok(())
    }
    fn stop_process(&self, pid: i64, _expected: &Value) -> Result<(), MmError> {
        self.st().stopped.push(pid);
        Ok(())
    }
    fn resume_paused(
        &self,
        why: &str,
        _now: Option<f64>,
        legacy: Option<&Obj>,
    ) -> Result<Vec<i64>, MmError> {
        let mut s = self.st();
        let mut pids: Vec<i64> = s.paused.keys().filter_map(|k| k.parse().ok()).collect();
        if let Some(l) = legacy {
            pids.extend(l.keys().filter_map(|k| k.parse::<i64>().ok()));
        }
        pids.sort_unstable();
        s.paused.clear();
        s.resumed.push((why.to_string(), pids.clone()));
        Ok(pids)
    }
    fn note_start(&self, _now: f64, _s: &Settings) -> Result<StartNote, MmError> {
        Ok(self.st().note.clone().unwrap_or(StartNote {
            starts: Vec::new(),
            safe: false,
            unclean: false,
        }))
    }
    fn starting_status(&self, _now: f64, _mid: &str) -> Result<(), MmError> {
        Ok(())
    }
    fn start_ref(&self, _now: f64) -> Result<Option<f64>, MmError> {
        Ok(self.st().start_ref)
    }
    fn note_clean_exit(&self) -> Result<(), MmError> {
        self.st().clean_exits += 1;
        Ok(())
    }
    fn enter_safe(&self, reason: &str, _now: f64, _mid: &str) -> Result<(), MmError> {
        self.st().safe.push(reason.to_string());
        Ok(())
    }
    fn mark_safe_slot_write(&self, _text: &str) -> Result<(), MmError> {
        Ok(())
    }
    fn boot_facts(&self, _expected_jobs: &[Value]) -> Result<Obj, MmError> {
        Ok(obj(
            json!({"boot_time": 1000.0, "panics": [], "missing_jobs": []}),
        ))
    }
    fn boot_record(&self) -> Result<Option<Value>, MmError> {
        Ok(None)
    }
    fn save_boot(&self, _rec: &Obj) -> Result<(), MmError> {
        Ok(())
    }
    fn stamp_watchdog(&self, now: f64) -> Result<(), MmError> {
        self.st().stamps.push(now);
        Ok(())
    }
    fn watchdog_age(&self, _now: f64) -> Result<Option<f64>, MmError> {
        Ok(self.st().watchdog_age)
    }
    fn ping(&self, _url: &str, _timeout_s: f64) -> String {
        "host=x status=200".into()
    }
    fn log_ping(&self, _result: &str, _now: f64) -> Result<(), MmError> {
        Ok(())
    }
    fn data_facts(&self) -> Result<(Option<bool>, Option<f64>), MmError> {
        Ok((Some(true), Some(100_000.0)))
    }
}

// ------------------------------------------------------------------------------------------------ deletes

/// The deletes seam: each pass returns `next` (default: an empty pass; its list when asked) and is recorded.
#[derive(Default)]
pub struct FakeDeletesState {
    pub next: Option<DeletePass>,
    /// (enabled, with_list) of each pass.
    pub passes: Vec<(bool, bool)>,
}

#[derive(Default, Clone)]
pub struct FakeDeletes(pub Arc<Mutex<FakeDeletesState>>);

impl FakeDeletes {
    pub fn st(&self) -> MutexGuard<'_, FakeDeletesState> {
        lock(&self.0)
    }
}

impl Deletes for FakeDeletes {
    fn pass(
        &self,
        _s: &Settings,
        _ctx: &DeleteCtx,
        enabled: bool,
        _now: f64,
        _live: &Obj,
        _mid: &str,
        with_list: bool,
    ) -> Result<DeletePass, MmError> {
        let mut st = self.st();
        st.passes.push((enabled, with_list));
        Ok(st.next.clone().unwrap_or_else(|| DeletePass {
            would: json!(0),
            freed: json!(0),
            list: with_list.then(|| Ok(Vec::new())),
            ..DeletePass::default()
        }))
    }
    fn pass_hygiene(
        &self,
        s: &Settings,
        ctx: &DeleteCtx,
        enabled: bool,
        now: f64,
        live: &Obj,
        mid: &str,
        with_list: bool,
        _hygiene: Option<&mm_super::deps::HygieneJob>,
    ) -> Result<DeletePass, MmError> {
        self.pass(s, ctx, enabled, now, live, mid, with_list)
    }
    fn cachetrim_argv(&self) -> Result<Vec<String>, MmError> {
        Ok(vec!["/bin/echo".into()])
    }
}

// ------------------------------------------------------------------------------------------------ queue

pub struct FakeQueue {
    pub dir: PathBuf,
    pub read: Mutex<Obj>,
    pub launcher_ok: bool,
}

impl FakeQueue {
    pub fn new(dir: &Path, slots: i64) -> FakeQueue {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("slots"), format!("{slots}\n")).unwrap();
        for f in ["load.log", "history.log"] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        FakeQueue {
            dir: dir.to_path_buf(),
            read: Mutex::new(obj(json!({"slots": slots, "busy": [], "tickets": []}))),
            launcher_ok: true,
        }
    }
}

impl QueueAdapter for FakeQueue {
    fn slots_path(&self) -> PathBuf {
        self.dir.join("slots")
    }
    fn history_log(&self) -> PathBuf {
        self.dir.join("history.log")
    }
    fn sample_log(&self) -> PathBuf {
        self.dir.join("load.log")
    }
    fn last_sample(&self, _now: f64) -> (Option<Obj>, Option<f64>) {
        (None, None)
    }
    fn read(&self, _now: f64) -> Result<Obj, String> {
        let mut r = lock(&self.read).clone();
        // the queue's slot count is the file's, as read_queue reads it
        if let Ok(t) = std::fs::read_to_string(self.slots_path())
            && let Ok(n) = t.trim().parse::<i64>()
        {
            r.insert("slots".into(), json!(n));
        }
        Ok(r)
    }
    fn parse_history(&self, _line: &str) -> Option<Obj> {
        None
    }
    fn slot_file(&self, name: &str) -> PathBuf {
        self.dir
            .join(Path::new(name).file_name().unwrap_or_default())
    }
    fn launcher(&self) -> Vec<String> {
        vec![
            "/usr/bin/python3".into(),
            "-I".into(),
            self.dir.join("launcher.py").to_string_lossy().into(),
        ]
    }
    fn runs_launcher(&self, argv: Option<&[OsString]>, _cwd: &dyn Fn() -> Option<String>) -> bool {
        self.launcher_ok
            && argv.is_some_and(|a| {
                a.iter()
                    .any(|w| w.to_string_lossy().ends_with("launcher.py"))
            })
    }
    fn exclusive_argv(&self, cmd: &[String]) -> Vec<String> {
        let mut v = self.launcher();
        v.extend(["--exclusive".into(), "--".into()]);
        v.extend(cmd.iter().cloned());
        v
    }
    fn exclusive_env(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    fn shared_argv(&self, cmd: &[String]) -> Vec<String> {
        let mut v = self.launcher();
        v.push("--".into());
        v.extend(cmd.iter().cloned());
        v
    }
    fn records(&self, _read: Option<&Value>, _s: &Settings, _now: f64, _part: &str) -> Vec<Value> {
        vec![
            json!({"resource": "service", "id": "queue", "location": null, "read_time": null,
                    "stale_after_s": null, "state": "UNKNOWN", "why": "fake"}),
        ]
    }
}

pub struct FakeAdapters {
    pub queue: Option<Arc<FakeQueue>>,
    pub pools: Vec<Arc<FakePool>>,
}

/// A legacy `[ci]` pool (not scoped): it counts its slow reads; a read's `errors` keys are the failing parts, and
/// each good part clears `SOURCE_STALE:gh-<part>`.
#[derive(Default)]
pub struct FakePool {
    pub jobs: Mutex<usize>,
}

impl PoolAdapter for FakePool {
    fn id(&self) -> String {
        "ci:example/project".into()
    }
    fn scoped(&self) -> bool {
        false
    }
    fn job(&self, _s: &Settings, now: f64) -> Result<Value, MmError> {
        *lock(&self.jobs) += 1;
        Ok(json!({"time": now, "errors": {}}))
    }
    fn settings(&self, s: &Settings) -> Settings {
        s.clone()
    }
    fn good_keys(&self, read: &Value) -> Vec<String> {
        let bad = read
            .get("errors")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        ["billing", "runs"]
            .iter()
            .filter(|p| !bad.contains_key(**p))
            .map(|p| format!("SOURCE_STALE:gh-{p}"))
            .collect()
    }
    fn conditions(
        &self,
        _read: Option<&Value>,
        _s: &Settings,
        _now: f64,
        _owner: &str,
    ) -> Result<Vec<Condition>, MmError> {
        Ok(Vec::new())
    }
    fn load_cache(&self) -> Option<Value> {
        None
    }
    fn supports_watch(&self) -> bool {
        false
    }
    fn load_watch(&self) -> Option<Value> {
        None
    }
    fn owns(&self, key: &str) -> bool {
        key.starts_with("SOURCE_STALE:gh-")
    }
    fn status(
        &self,
        _read: Option<&Value>,
        _s: &Settings,
        _now: f64,
        _keys: &[String],
    ) -> Result<Obj, MmError> {
        Ok(Obj::new())
    }
    fn records(&self, _read: Option<&Value>, _s: &Settings, _now: f64, _part: &str) -> Vec<Value> {
        Vec::new()
    }
}

impl Adapters for FakeAdapters {
    fn queue(&self, _profile: &Obj) -> Result<Option<Arc<dyn QueueAdapter>>, MmError> {
        Ok(self.queue.clone().map(|q| q as Arc<dyn QueueAdapter>))
    }
    fn pools(&self, _profile: &Obj) -> Result<Vec<Arc<dyn PoolAdapter>>, MmError> {
        Ok(self
            .pools
            .iter()
            .map(|p| Arc::clone(p) as Arc<dyn PoolAdapter>)
            .collect())
    }
    fn delivery(&self, _profile: &Obj) -> Result<Option<Arc<dyn DeliveryAdapter>>, MmError> {
        Ok(None)
    }
}

// ------------------------------------------------------------------------------------------------ service

#[derive(Default)]
pub struct FakeServiceState {
    pub calls: Vec<String>,
    pub loaded: bool,
    pub rc: Option<i64>,
}

#[derive(Default, Clone)]
pub struct FakeService(pub Arc<Mutex<FakeServiceState>>);

impl FakeService {
    pub fn st(&self) -> MutexGuard<'_, FakeServiceState> {
        lock(&self.0)
    }
}

impl Service for FakeService {
    fn labels(&self, _profile: &Obj) -> Result<(String, String), MmError> {
        Ok((
            "com.example.machine-manager-test".into(),
            "com.example.machine-manager-test.watchdog".into(),
        ))
    }
    fn is_loaded(&self, label: &str) -> Result<bool, MmError> {
        let mut s = self.st();
        s.calls.push(format!("print {label}"));
        Ok(s.loaded)
    }
    fn bootstrap(&self, label: &str) -> Result<Option<i64>, MmError> {
        let mut s = self.st();
        s.calls.push(format!("bootstrap {label}"));
        Ok(s.rc)
    }
    fn kickstart(&self, label: &str) -> Option<i64> {
        let mut s = self.st();
        s.calls.push(format!("kickstart {label}"));
        s.rc
    }
}

// ------------------------------------------------------------------------------------------------ the set

pub struct Fakes {
    pub host: FakeHost,
    pub rec: FakeRecovery,
    pub service: FakeService,
    pub deletes: FakeDeletes,
    pub queue: Option<Arc<FakeQueue>>,
    pub pools: Vec<Arc<FakePool>>,
}

impl Fakes {
    pub fn new(queue: Option<FakeQueue>) -> Fakes {
        let service = FakeService::default();
        {
            let mut s = service.st();
            s.loaded = true;
            s.rc = Some(0);
        }
        Fakes {
            host: FakeHost::default(),
            rec: FakeRecovery::default(),
            service,
            deletes: FakeDeletes::default(),
            queue: queue.map(Arc::new),
            pools: Vec::new(),
        }
    }

    pub fn deps(&self) -> Deps {
        Deps {
            host: Arc::new(self.host.clone()),
            recovery: Arc::new(self.rec.clone()),
            deletes: Arc::new(self.deletes.clone()),
            adapters: Arc::new(FakeAdapters {
                queue: self.queue.clone(),
                pools: self.pools.clone(),
            }),
            service: Arc::new(self.service.clone()),
        }
    }
}

pub fn profile(extra: Value) -> Obj {
    let mut p = obj(
        json!({"machine_id": "test-machine", "names": {"owner": "the owner"},
                            "service": {"label_prefix": "com.example.machine-manager-test"}}),
    );
    for (k, v) in obj(extra) {
        p.insert(k, v);
    }
    p
}

/// A fake pool condition (unused; keeps the Condition type in the fakes' scope).
pub fn no_conditions() -> Vec<Condition> {
    Vec::new()
}
