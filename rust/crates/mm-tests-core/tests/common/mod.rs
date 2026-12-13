// SPDX-License-Identifier: Apache-2.0
//! Shared helpers of the ported tests (Python: tests/mmtest.py, tests/slot_trial_helpers.py).
//!
//! The functions here have the Python shapes (JSON values in, JSON values out), so that each test body stays a 1:1
//! copy of its Python test. Each helper calls the crate under test; no helper decides anything itself.
//!
//! Tests that need a data folder (Python `TempData`: MM_DATA, MM_BASE, MM_PROFILE, HOME) run their body in a child
//! process of the same test binary, with those variables set for the child only (`data_test!`). The test process never
//! changes its own environment.
#![allow(
    dead_code,
    clippy::too_many_arguments,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value, json};

/// A flat settings map (`section.key` -> value), as Python's `mmcore.defaults()` gives it.
pub type Flat = Map<String, Value>;

/// Python `NOW = 1_800_000_000.0` (test_core, slot_trial_helpers, test_guard_settings, ...).
pub const NOW: f64 = 1_800_000_000.0;

// ------------------------------------------------------------------------------------------------ paths and folders

/// The repository root (the Python code, `tests/fixtures`, `vectors/`, `schemas/`).
pub fn code_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap()
}

/// `tests/fixtures/<name>` of the Python tests.
pub fn fixture(name: &str) -> PathBuf {
    code_dir().join("tests").join("fixtures").join(name)
}

/// Python `mmtest.PROFILE`.
pub fn test_profile() -> PathBuf {
    fixture("profile-test.toml")
}

static SEQ: AtomicU64 = AtomicU64::new(0);

/// A new empty folder under the system temporary folder; the caller removes it (`TempDir` does on drop).
#[derive(Debug)]
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(prefix: &str) -> TempDir {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        let p =
            std::env::temp_dir().join(format!("mm-t2-{prefix}-{}-{n}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if std::env::var("MM_KEEP_TMP").as_deref() != Ok("1") {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

/// The child-process side of `data_test!`: the data folder, when this process is the child for `name`.
fn child_data(name: &str) -> Option<PathBuf> {
    if std::env::var("MM_T2_CHILD").ok()? == name {
        std::env::var_os("MM_DATA").map(PathBuf::from)
    } else {
        None
    }
}

/// Python `TempData.write_settings(**over)`: settings.toml in the data folder with these flat keys, and an mtime one
/// second after its write (Python: `os.utime(p, (st.st_atime, st.st_mtime + 1))` after the write).
pub fn write_settings(data: &Path, over: &[(&str, Value)]) {
    let texts: Vec<(&str, String)> = over.iter().map(|(k, v)| (*k, toml_value(v))).collect();
    let refs: Vec<(&str, &str)> = texts.iter().map(|(k, t)| (*k, t.as_str())).collect();
    write_settings_text(data, &refs);
}

/// `write_settings` with each value as its TOML text, for values a JSON value cannot hold (`nan`, `inf`): Python's
/// tomllib reads them as floats.
pub fn write_settings_text(data: &Path, over: &[(&str, &str)]) {
    let mut secs: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for (k, v) in over {
        let (sec, key) = k.split_once('.').unwrap();
        match secs.iter_mut().find(|(s, _)| s == sec) {
            Some((_, body)) => body.push((key.to_string(), (*v).to_string())),
            None => secs.push((sec.to_string(), vec![(key.to_string(), (*v).to_string())])),
        }
    }
    let mut lines = Vec::new();
    for (sec, body) in secs {
        lines.push(format!("[{sec}]"));
        for (k, v) in body {
            lines.push(format!("{k} = {v}"));
        }
    }
    let p = data.join("settings.toml");
    std::fs::write(&p, lines.join("\n") + "\n").unwrap();
    let base = std::fs::metadata(&p).unwrap().modified().unwrap();
    bump_mtime(&p, base, 1);
}

/// `json.dumps(v)` as the Python helper writes it into TOML (mm-base's `json.dumps`; `null` stays `null`, which is
/// not TOML: the Python helper writes the same bad file).
fn toml_value(v: &Value) -> String {
    mm_base::pyjson::dumps_default(v)
}

/// Set a file's mtime to `base + secs` seconds (Python `os.utime(p, (atime, mtime + secs))`).
pub fn bump_mtime(p: &Path, base: std::time::SystemTime, secs: u64) {
    let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
    f.set_modified(base + std::time::Duration::from_secs(secs))
        .unwrap();
}

/// Run `body` with a fresh data folder (Python `mmtest.TempData`), in a child process of this test binary that has
/// MM_DATA, MM_BASE, MM_PROFILE, HOME and XDG_CONFIG_HOME set. `full_name` is `module_path!()::name`.
pub fn in_data_dir(full_name: &str, body: impl FnOnce(&Path)) {
    let name = full_name
        .split_once("::")
        .map_or(full_name, |(_, rest)| rest);
    if let Some(data) = child_data(name) {
        body(&data);
        return;
    }
    let root = TempDir::new("data");
    let data = root.path().join("data");
    std::fs::create_dir_all(data.join("state")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    write_settings(
        &data,
        &[
            ("slots.cores", json!(10)),
            ("slots.floor", json!(3)),
            ("slots.ceiling", json!(10)),
        ],
    );
    let exe = std::env::current_exe().unwrap();
    let out = Command::new(exe)
        .args([name, "--exact", "--nocapture", "--test-threads", "1"])
        .env("MM_T2_CHILD", name)
        .env("MM_DATA", &data)
        .env("MM_BASE", root.path().join("base"))
        .env("MM_PROFILE", test_profile())
        .env("HOME", root.path().join("home"))
        .env("XDG_CONFIG_HOME", root.path().join("config"))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "child test {name} failed:\n{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("test result: ok. 1 passed"),
        "child ran no test {name}:\n{stdout}\n{stderr}"
    );
}

/// A `#[test]` whose body runs in its own data folder (Python `TempData` tests). The body gets the data folder path.
#[macro_export]
macro_rules! data_test {
    ($(#[$m:meta])* fn $name:ident($d:ident) $body:block) => {
        $(#[$m])*
        #[test]
        fn $name() {
            $crate::common::in_data_dir(concat!(module_path!(), "::", stringify!($name)), |$d: &std::path::Path| $body);
        }
    };
}

// ------------------------------------------------------------------------------------------------ JSON helpers

/// A JSON object from a `json!({...})` value.
pub fn obj(v: Value) -> Flat {
    match v {
        Value::Object(m) => m,
        other => panic!("not an object: {other}"),
    }
}

/// `dict(a, **b)`: a copy of `a` with `b`'s keys on top.
pub fn with(a: &Value, b: Value) -> Value {
    let mut out = obj(a.clone());
    for (k, v) in obj(b) {
        out.insert(k, v);
    }
    Value::Object(out)
}

/// A JSON number as f64 (int or float), for value comparisons (Python `==` between int and float).
pub fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

// ------------------------------------------------------------------------------------------------ settings (mm-base)

/// Python `mmcore.defaults()`: settings.default.toml flattened, in its order.
pub fn defaults() -> Flat {
    mm_base::settings::defaults()
}

/// Python `mmtest.base_settings(**over)`: the defaults with cores 10, floor 3, ceiling 10, then `over`.
pub fn base_settings(over: Value) -> Flat {
    let mut flat = defaults();
    for (k, v) in [
        ("slots.cores", 10),
        ("slots.floor", 3),
        ("slots.ceiling", 10),
    ] {
        flat.insert(k.to_string(), json!(v));
    }
    for (k, v) in obj(over) {
        flat.insert(k, v);
    }
    flat
}

/// Python `slot_trial_helpers.settings(**over)`. These trials call the controller without free_pct:
/// slots.raise_free_margin_pct 0 keeps the raise as it was before the hysteresis (test_slot_hysteresis.py tests it).
pub fn trial_settings(over: Value) -> Flat {
    base_settings(with(
        &json!({"slots.green_load1_per_core": 0.8, "slots.raise_free_margin_pct": 0}),
        over,
    ))
}

/// Python `mmcore.validate(flat)`.
pub fn validate(flat: &Flat) -> Vec<String> {
    validate_real(flat, None)
}

/// Python `mmcore.validate(flat, real_slots)`.
pub fn validate_real(flat: &Flat, real_slots: Option<&str>) -> Vec<String> {
    mm_base::settings::validate(flat, real_slots.map(Path::new))
}

/// Python `mmcore.resolve(flat)`.
pub fn resolve(flat: &Flat) -> Flat {
    mm_base::settings::resolve(flat)
}

/// Python `mmcore.SCHEMA[key]`: (kind, lo, hi), or None when the key is not in the table.
pub fn schema_entry(key: &str) -> Option<(String, Option<f64>, Option<f64>)> {
    mm_base::settings::schema_entry(key).map(|e| {
        (
            e.kind.to_string(),
            e.lo.map(|l| l.as_f64()),
            e.hi.map(|h| h.as_f64()),
        )
    })
}

/// Python `len(mmcore.SCHEMA)`.
pub fn schema_len() -> usize {
    mm_base::settings::SCHEMA.len()
}

/// Python `mmcore.settings_json_schema()`.
pub fn settings_json_schema() -> Value {
    mm_base::settings::settings_json_schema()
}

/// Python `open(mmcore.DEFAULT_SETTINGS).read()`: the code's settings.default.toml.
pub fn default_settings_text() -> String {
    mm_base::settings::DEFAULT_SETTINGS_TOML.to_string()
}

/// Python `mmcore.Settings()` in the current data folder (MM_DATA): `load()`, `problem`.
#[derive(Debug)]
pub struct Loader(mm_base::settings::SettingsFile);

impl Loader {
    /// Python `mmcore.Settings()`.
    pub fn new() -> Loader {
        Loader(mm_base::settings::SettingsFile::new(None, None).unwrap())
    }

    /// Python `Settings.load()`: the values in force (None when there are none).
    pub fn load(&mut self) -> Option<Flat> {
        self.0.load(true).map(|s| s.values().clone())
    }

    /// Python `Settings.load(save=False)`.
    pub fn load_nosave(&mut self) -> Option<Flat> {
        self.0.load(false).map(|s| s.values().clone())
    }

    /// Python `Settings.problem`.
    pub fn problem(&self) -> Option<String> {
        self.0.problem.clone()
    }
}

/// Python `mmtest.restored_without(*keys)`, in the current data folder (it rewrites settings.toml and the last good
/// file there): the values the Settings reader restores from a last good file without `keys`, with the machine values.
pub fn restored_without(data: &Path, keys: &[&str]) -> Flat {
    let kept: Flat = defaults()
        .into_iter()
        .filter(|(k, _)| !keys.contains(&k.as_str()))
        .collect();
    std::fs::create_dir_all(data.join("state")).unwrap();
    std::fs::write(
        data.join("state").join("settings.lastgood.json"),
        mm_base::pyjson::dumps_default(&Value::Object(kept)),
    )
    .unwrap();
    std::fs::write(data.join("settings.toml"), "[slots\n").unwrap(); // not TOML: the last good values are restored
    let mut st = Loader::new();
    let values = st.load_nosave();
    assert!(
        st.problem().is_some() && values.is_some(),
        "{:?}",
        st.problem()
    );
    let mut out = values.unwrap();
    for (k, v) in [
        ("slots.cores", 10),
        ("slots.floor", 3),
        ("slots.ceiling", 10),
    ] {
        out.insert(k.to_string(), json!(v));
    }
    out
}

// ------------------------------------------------------------------------------------------------ mm-base: the rest

/// Python `mmcore.mask(text)`.
pub fn mask(text: &str) -> String {
    mm_base::text::mask(text)
}

/// Python `mmcore.mask_obj(o)`.
pub fn mask_obj(o: &Value) -> Value {
    mm_base::text::mask_obj(o)
}

/// Python `mmcore.append_line(path, line, max_bytes)`.
pub fn append_line(path: &Path, line: &str, max_bytes: u64) {
    mm_base::fs::append_line(path, line, max_bytes).unwrap();
}

/// Python `mmcore.write_atomic(path, text)`.
pub fn write_atomic(path: &Path, text: &str) {
    mm_base::fs::write_atomic(path, text).unwrap();
}

/// Python `mmcore.PROFILE_DEFAULTS`.
pub fn profile_defaults() -> Value {
    Value::Object(mm_base::profile::PROFILE_DEFAULTS.clone())
}

/// Python `mmcore.load_toml(path)`.
pub fn load_toml(path: &Path) -> Value {
    Value::Object(mm_base::settings::load_toml(path).unwrap())
}

/// Python `mmcore.load_profile(path)`.
pub fn load_profile(path: Option<&Path>) -> Value {
    Value::Object(mm_base::profile::load_profile(path).unwrap())
}

/// Python `mmcore.stamp(record, mid=mid)`.
pub fn stamp(record: Value, mid: &str) -> Value {
    Value::Object(mm_base::profile::stamp(&obj(record), None, Some(mid)))
}

/// Python `mmcore.now_local(t)`.
pub fn now_local(t: f64) -> String {
    mm_base::time::now_local(Some(t))
}

// ------------------------------------------------------------------------------------------------ mm-decide

/// The settings as mm-decide takes them.
fn decide_settings(s: &Flat) -> mm_base::Settings {
    mm_base::Settings::from_flat(s.clone()).unwrap()
}

/// One of mm-decide's vector functions (its public entry with the Python input shapes); an error fails the test, as
/// a raise fails the Python test.
fn decide_vector(function: &str, input: &Value, s: &Flat) -> Value {
    match mm_decide::vector(function, input, &decide_settings(s)) {
        Some(Ok(v)) => v,
        Some(Err(e)) => panic!("mm_decide {function} raised: {e}"),
        None => panic!("mm_decide has no vector function {function}"),
    }
}

/// Python `mmdecide.classify(window, s, disk_gb, kernel_event)`: `[state, reasons, complete]`.
pub fn classify(window: &Value, s: &Flat, disk_gb: Option<f64>, kernel_event: bool) -> Value {
    decide_vector(
        "classify",
        &json!({"window": window, "disk_gb": disk_gb, "kernel_event": kernel_event}),
        s,
    )
}

/// Python `mmdecide.slot_decide(state, inp, s)`: `{"slots", "why", "state"}`.
pub fn slot_decide(state: &Value, inp: &Value, s: &Flat) -> Value {
    decide_vector("slot_decide", &json!({"state": state, "inp": inp}), s)
}

/// Python `mmdecide.timing_warnings(ctx, s)`.
pub fn timing_warnings(ctx: &Value, s: &Flat) -> Vec<String> {
    let out = decide_vector("timing_warnings", ctx, s);
    out.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect()
}

/// Python `mmdecide.GITHUB_STALE_MINUTES_MAX`.
pub fn github_stale_minutes_max() -> f64 {
    mm_decide::GITHUB_STALE_MINUTES_MAX
}

/// Python `mmdecide.sample_problems(sample)`.
pub fn sample_problems(sample: &Value) -> Value {
    json!(mm_decide::sample_problems(sample.as_object().unwrap()))
}

/// Python `mmdecide.queue_idle(slots, busy, waiting, state)`; the counts as JSON values (Python passes any type).
pub fn queue_idle(slots: &Value, busy: &Value, waiting: &Value, state: &str) -> bool {
    mm_decide::queue_idle(slots, busy, waiting, state)
}

/// Python `mmdecide.machine_resource(st, mid, now, s)`.
pub fn machine_resource(st: &Value, mid: &Value, now: f64, s: &Flat) -> Value {
    match mm_decide::machine_resource(st, mid, now, &decide_settings(s)) {
        Ok(m) => Value::Object(m),
        Err(e) => panic!("machine_resource raised: {e}"),
    }
}

/// Python `mmdecide.resource_row(rec, now, s)` (a dict; key order kept).
pub fn resource_row(rec: &Value, now: f64, s: &Flat) -> Value {
    match mm_decide::resource_row(rec, now, &decide_settings(s)) {
        Ok(m) => Value::Object(m),
        Err(e) => panic!("resource_row raised: {e}"),
    }
}

// ------------------------------------------------------------------------------------------------ mm-alerts

/// The settings as mm-alerts takes them.
fn alert_settings(s: &Flat) -> mm_base::Settings {
    mm_base::Settings::from_flat(s.clone()).unwrap()
}

/// Python `mmalerts.evaluate(snap, s, now, active=..., names=...)`: the condition dicts.
pub fn evaluate(
    snap: &Value,
    s: &Flat,
    now: f64,
    active: &[&str],
    names: Option<&Value>,
) -> Vec<Value> {
    let active: std::collections::BTreeSet<String> =
        active.iter().map(|k| (*k).to_string()).collect();
    let names = names.map(|n| mm_alerts::Names::from_map(Some(n.as_object().unwrap())));
    match mm_alerts::evaluate(
        snap.as_object().unwrap(),
        &alert_settings(s),
        now,
        &active,
        names.as_ref(),
    ) {
        Ok(conds) => conds.iter().map(mm_alerts::Condition::to_value).collect(),
        Err(e) => panic!("mmalerts.evaluate raised: {e}"),
    }
}

/// Python `mmcore.alert_line(rec)`.
pub fn alert_line(rec: &Value) -> String {
    mm_alerts::alert_line(rec.as_object().unwrap(), mm_alerts::LINE_MAX)
}

/// Python `mmschema.load(name)`: `<code>/schemas/<name>.schema.json`. The code folder of a test is the repository
/// (a test binary is not under the install's `bin/`, and the tests set no MM_CODE).
pub fn schema_load(name: &str) -> Value {
    mm_alerts::schema::load_from(&code_dir().join("schemas"), name).unwrap()
}

/// Python `mmschema.validate(v, schema)` (every ported call gives no `root`).
pub fn schema_validate(v: &Value, schema: &Value, root: Option<&Value>) -> Vec<String> {
    assert!(root.is_none(), "no ported test passes a root");
    match mm_alerts::schema::validate(v, schema) {
        Ok(problems) => problems,
        Err(e) => panic!("mmschema.validate raised: {e}"),
    }
}

/// Python `mmcore.SlotController(s, state)`.
#[derive(Debug)]
pub struct Ctl(mm_alerts::SlotController);

impl Ctl {
    pub fn new(s: &Flat, st: Value) -> Ctl {
        Ctl(mm_alerts::SlotController::new(alert_settings(s), Some(&st)))
    }

    /// Python `decide(now, mac_state, reasons, slots, busy, waiting, wx_waiting)`: the new slot count (index 0).
    pub fn decide(
        &mut self,
        now: f64,
        mac: &str,
        reasons: &[&str],
        slots: i64,
        busy: i64,
        waiting: i64,
        wx: bool,
    ) -> Option<i64> {
        self.decide_full(now, mac, reasons, slots, busy, waiting, wx, None, &[])
            .0
    }

    /// Python `decide(..., override=..., events=...)`: (slots, why). The input dict is the one the Python wrapper
    /// builds for `mmdecide.slot_decide`.
    pub fn decide_full(
        &mut self,
        now: f64,
        mac: &str,
        reasons: &[&str],
        slots: i64,
        busy: i64,
        waiting: i64,
        wx: bool,
        override_: Option<Value>,
        events: &[&str],
    ) -> (Option<i64>, Option<String>) {
        let inp = json!({"now": now, "mac_state": mac, "reasons": reasons, "slots": slots, "busy": busy,
                         "waiting": waiting, "wx_waiting": wx, "override": override_, "events": events});
        let inp = mm_decide::SlotInput::from_value(&inp).unwrap();
        match self.0.decide(&inp) {
            Ok(r) => r,
            Err(e) => panic!("SlotController.decide raised: {e}"),
        }
    }

    /// Python `ctl.st`.
    pub fn st(&self) -> Value {
        Value::Object(self.0.st.clone())
    }
}

/// Python `mmcore.write_slots(path, n)`.
pub fn write_slots(path: &Path, n: i64) {
    mm_alerts::write_slots(path, n).unwrap();
}

/// A clock the test sets and the store reads (Python `clock=lambda: clock["t"]`).
#[derive(Debug, Clone)]
pub struct SharedClock(std::sync::Arc<std::sync::Mutex<f64>>);

impl SharedClock {
    pub fn new(t: f64) -> SharedClock {
        SharedClock(std::sync::Arc::new(std::sync::Mutex::new(t)))
    }

    pub fn get(&self) -> f64 {
        *self.0.lock().unwrap()
    }

    pub fn set(&self, t: f64) {
        *self.0.lock().unwrap() = t;
    }
}

/// Python `mmcore.AlertStore(s, clock=..., mid=...)` in the current data folder.
#[derive(Debug)]
pub struct Store(mm_alerts::AlertStore);

impl Store {
    pub fn new(s: &Flat, clock: SharedClock, mid: Option<&str>) -> Store {
        let data = mm_base::paths::data_dir().unwrap();
        // Python: `mid or machine_id()`, and machine_id() with no profile is the host name
        let mid = mid.map_or_else(|| mm_base::profile::machine_id(None), str::to_string);
        Store(
            mm_alerts::AlertStore::new(alert_settings(s), &data, mid)
                .with_clock(Box::new(move || clock.get())),
        )
    }

    pub fn begin(&mut self) {
        self.0.begin();
    }

    /// Python `raise_(key, name, level, text)`.
    pub fn raise_text(&mut self, key: &str, name: &str, level: &str, text: &str) {
        self.raise_cond(&json!({"key": key, "name": name, "level": level, "text": text, "value": null, "band": null,
                                "worse": "up"}));
    }

    /// Python `raise_(c["key"], c["name"], c["level"], c["text"], value=c["value"], band=c["band"], worse=c["worse"])`
    /// (no command, no investigate).
    pub fn raise_cond(&mut self, c: &Value) {
        let mut cond = mm_alerts::Condition::new(
            c["key"].as_str().unwrap(),
            c["name"].as_str().unwrap(),
            c["level"].as_str().unwrap(),
            c["text"].as_str().unwrap(),
        );
        cond.value = c["value"].clone();
        cond.band = c["band"].clone();
        cond.worse = c["worse"].as_str().unwrap().to_string();
        if let Err(e) = self.0.raise_(&cond) {
            panic!("AlertStore.raise_ raised: {e}");
        }
    }

    pub fn finish(&mut self) {
        if let Err(e) = self.0.finish(None, &mm_alerts::DEFAULT_EXCLUDE) {
            panic!("AlertStore.finish raised: {e}");
        }
    }

    pub fn ack(&mut self, key: &str) -> bool {
        match self.0.ack(key) {
            Ok(b) => b,
            Err(e) => panic!("AlertStore.ack raised: {e}"),
        }
    }

    /// Python `st.pushed`.
    pub fn pushed(&self) -> Vec<Value> {
        self.0.pushed.iter().cloned().map(Value::Object).collect()
    }
}

/// The machine side of an evidence bundle in the tests: no process list, no commands. The ported test checks the
/// bundle's metrics.csv rows only; the Python test ran the real ps and vm_stat, whose output it never reads.
#[derive(Debug)]
struct NoHost;

impl mm_alerts::EvidenceHost for NoHost {
    fn read_ps(&self) -> Option<Vec<mm_alerts::Proc>> {
        None
    }

    fn evidence_argvs(&self) -> Vec<Vec<String>> {
        Vec::new()
    }

    fn run(&self, _argv: &[String], _timeout_s: f64) -> (Option<i64>, String) {
        (None, String::new())
    }

    fn platform(&self) -> String {
        mm_base::paths::platform().to_string()
    }
}

/// Python `mmevidence.bundle(rec, s, now, extra={"profile": profile})`: the bundle folder.
pub fn evidence_bundle(rec: &Value, s: &Flat, now: f64, profile: &Value) -> PathBuf {
    let data = mm_base::paths::data_dir().unwrap();
    let mid = mm_base::profile::machine_id(profile.as_object());
    let b = mm_alerts::Bundle {
        rec: rec.as_object().unwrap(),
        now,
        data_dir: &data,
        machine_id: &mid,
        queue: None,
        host: &NoHost,
        slot: None,
        sizes: None,
        usage_file: None,
    };
    mm_alerts::bundle(&b, &alert_settings(s)).unwrap()
}

// ------------------------------------------------------------------------------------------------ vectors

/// Python `run_vectors.load_all()` for one function: (case name, vector, settings).
pub fn vectors_of(function: &str) -> Vec<(String, Value, Flat)> {
    let dir = code_dir().join("vectors").join(function);
    let mut names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    names.sort();
    let mut out = Vec::new();
    for n in names {
        let name = n.to_string_lossy().to_string();
        if !name.ends_with(".json") {
            continue;
        }
        let v: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(&name)).unwrap()).unwrap();
        let s = vector_settings(&v);
        out.push((name, v, s));
    }
    out
}

/// The settings of one vector (Python `run_vectors.load_all`): `vectors/_settings/base.json` with the vector's
/// `settings_over` on top.
fn vector_settings(v: &Value) -> Flat {
    let text = std::fs::read_to_string(
        code_dir()
            .join("vectors")
            .join("_settings")
            .join("base.json"),
    )
    .unwrap();
    let mut s = obj(serde_json::from_str(&text).unwrap());
    if let Some(Value::Object(over)) = v.get("settings_over") {
        for (k, x) in over {
            s.insert(k.clone(), x.clone());
        }
    }
    s
}

// ------------------------------------------------------------------------------------------------ fixtures

/// Python `slot_trial_helpers.sample(t, **over)`.
pub fn sample(t: f64, over: Value) -> Value {
    with(
        &json!({"t": t, "free_pct": 80.0, "swap_used_mb": 100.0, "swap_total_mb": 2048.0, "comp_mb": 300.0,
                "pressure": 1, "seg_pct": 5.0, "load1": 2.0, "load5": 4.0, "sys_pct": 10.0}),
        over,
    )
}
