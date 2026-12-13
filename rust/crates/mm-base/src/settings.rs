// SPDX-License-Identifier: Apache-2.0
//! The settings part of `core/mmcore.py`: SCHEMA, flatten, load_toml, defaults, merge, resolve, validate, the
//! settings file (Python's `Settings` class: [`SettingsFile`]), settings_json_schema, off_state and safe_state.
//!
//! [`Settings`] is the flat `section.key` map that the pure functions read (Python passes the dict itself).

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde_json::{Map, Number, Value, json};

use crate::{MmError, fs, paths, py, pyjson};

pub use crate::settings_schema::SCHEMA;

/// The code's default settings (settings.default.toml at the repository root), in the binary.
pub const DEFAULT_SETTINGS_TOML: &str = include_str!("../../../../settings.default.toml");

/// A bound of a checked value, an int or a float as the Python SCHEMA holds it (it shows in messages).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Lim {
    I(i64),
    F(f64),
}

impl Lim {
    #[allow(clippy::cast_precision_loss)]
    pub fn as_f64(self) -> f64 {
        match self {
            Lim::I(i) => i as f64,
            Lim::F(f) => f,
        }
    }

    /// `str(bound)`: `5`, `0.1`.
    pub fn text(self) -> String {
        match self {
            Lim::I(i) => i.to_string(),
            Lim::F(f) => py::float_repr(f),
        }
    }

    pub fn to_value(self) -> Value {
        match self {
            Lim::I(i) => Value::Number(i.into()),
            Lim::F(f) => Number::from_f64(f).map_or(Value::Null, Value::Number),
        }
    }
}

/// One checked value of SCHEMA.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SchemaEntry {
    pub key: &'static str,
    /// int, num, bool, str or choice:a|b
    pub kind: &'static str,
    pub lo: Option<Lim>,
    pub hi: Option<Lim>,
}

/// SCHEMA[key].
pub fn schema_entry(key: &str) -> Option<&'static SchemaEntry> {
    SCHEMA.iter().find(|e| e.key == key)
}

// ------------------------------------------------------------------------------------------------ Settings

/// The settings values: a flat `section.key` map. A getter returns `Result`: a missing key or a wrong type is an
/// error value (E_SETTING), never a panic.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Settings {
    values: Map<String, Value>,
}

fn setting_error(key: &str, what: &str) -> MmError {
    MmError::new(
        "E_SETTING",
        format!("setting {key} {what}"),
        "correct settings.toml; mm check",
    )
}

impl Settings {
    /// The settings from a flat map, as it is (the vectors' `_settings/base.json` with `settings_over`).
    pub fn from_flat(flat: Map<String, Value>) -> Result<Settings, MmError> {
        Ok(Settings { values: flat })
    }

    /// The code's defaults, resolved (`resolve(defaults())`).
    pub fn defaults() -> Settings {
        Settings {
            values: resolve(&defaults()),
        }
    }

    /// `s.get(key)`.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    /// `s[key]` as a number (an int or a float; a bool is no number here; an int too large for a float is an
    /// error, as Python's float conversion raises).
    pub fn num(&self, key: &str) -> Result<f64, MmError> {
        match self.values.get(key) {
            None => Err(setting_error(key, "is missing")),
            Some(Value::Number(n)) => pyjson::number_to_f64(n)
                .ok()
                .ok_or_else(|| setting_error(key, "is not a number")),
            Some(_) => Err(setting_error(key, "is not a number")),
        }
    }

    /// `s[key]` as a whole number (a JSON int; a float is not one; beyond the i64 range is an error).
    pub fn int(&self, key: &str) -> Result<i64, MmError> {
        match self.values.get(key) {
            None => Err(setting_error(key, "is missing")),
            Some(Value::Number(n)) => pyjson::number_to_i64(n)
                .ok()
                .ok_or_else(|| setting_error(key, "is not a whole number")),
            Some(_) => Err(setting_error(key, "is not a whole number")),
        }
    }

    /// `s[key]` as a bool.
    pub fn bool(&self, key: &str) -> Result<bool, MmError> {
        match self.values.get(key) {
            None => Err(setting_error(key, "is missing")),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(setting_error(key, "is not true or false")),
        }
    }

    /// `s[key]` as a str.
    pub fn str(&self, key: &str) -> Result<&str, MmError> {
        match self.values.get(key) {
            None => Err(setting_error(key, "is missing")),
            Some(Value::String(s)) => Ok(s),
            Some(_) => Err(setting_error(key, "is not a string")),
        }
    }

    /// `s[key] = v` (tests and overrides).
    pub fn set(&mut self, key: &str, v: Value) {
        self.values.insert(key.to_string(), v);
    }

    /// The flat map.
    pub fn values(&self) -> &Map<String, Value> {
        &self.values
    }

    pub fn into_map(self) -> Map<String, Value> {
        self.values
    }
}

// ------------------------------------------------------------------------------------------------ TOML

/// Why a TOML file could not be read: the file (an OSError in Python) or its text (tomllib's ValueError).
#[derive(Debug)]
pub enum TomlError {
    Io(std::io::Error),
    Parse(String),
}

impl TomlError {
    /// `str(e)` as Python would give it (an OSError with the path).
    pub fn text(&self, file: &Path) -> String {
        match self {
            TomlError::Io(e) => py::oserror_text(e, Some(&file.to_string_lossy())),
            TomlError::Parse(m) => m.clone(),
        }
    }

    pub fn is_not_found(&self) -> bool {
        matches!(self, TomlError::Io(e) if e.kind() == std::io::ErrorKind::NotFound)
    }
}

/// The key of the one-key object that stands for a TOML date or time where the type must stay (an own_files rule's
/// `slot_dir`, `slot_pattern` and `files`, item 7 of R6): its value is Python's `repr()` of the tomllib value
/// (`datetime.date(1979, 5, 27)`). Such a value is not a text, so the delete pass and `mm check` refuse it as
/// Python's own_files_shape and own_name_problem do. Everywhere else a datetime is its TOML text.
pub const TOML_DATETIME_KEY: &str = "$toml_datetime";

/// The own_files fields whose TOML datetimes keep their type ([`TOML_DATETIME_KEY`]).
const OWN_FILES_TYPED: [&str; 3] = ["slot_dir", "slot_pattern", "files"];

/// Where a TOML value sits, by the real keys and array items of the tree (never by a joined text: a literal key
/// `"deletes.rules[0]"` is a top-level key of its own, as in Python).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// The document.
    Root,
    /// The top-level table `deletes`.
    Deletes,
    /// The array `deletes.rules`.
    Rules,
    /// One item of `deletes.rules`: a delete rule.
    Rule,
    /// Anywhere else.
    Other,
}

impl Place {
    /// The place of the value at `key` of a table here.
    fn key(self, key: &str) -> Place {
        match (self, key) {
            (Place::Root, "deletes") => Place::Deletes,
            (Place::Deletes, "rules") => Place::Rules,
            _ => Place::Other,
        }
    }

    /// The place of an item of an array here.
    fn item(self) -> Place {
        if self == Place::Rules {
            Place::Rule
        } else {
            Place::Other
        }
    }
}

fn toml_table(t: toml::Table, at: &str, place: Place) -> Result<Map<String, Value>, String> {
    let own_files =
        place == Place::Rule && t.get("type").and_then(toml::Value::as_str) == Some("own_files");
    let mut out = Map::new();
    for (k, v) in t {
        let path = if at.is_empty() {
            k.clone()
        } else {
            format!("{at}.{k}")
        };
        let typed = own_files && OWN_FILES_TYPED.contains(&k.as_str());
        let child = place.key(&k);
        out.insert(k, toml_value(v, &path, typed, child)?);
    }
    Ok(out)
}

/// Python's `repr()` of the tomllib value of a TOML date, time or datetime: `datetime.date(1979, 5, 27)`,
/// `datetime.time(7, 32)`, `datetime.datetime(1979, 5, 27, 7, 32, tzinfo=datetime.timezone.utc)`. Zero seconds and
/// microseconds are left out as Python does; a fraction is cut to microseconds (tomllib reads 6 digits); an
/// offset of 0 is `timezone.utc`, another is `timezone(timedelta(...))` in Python's normal form.
pub fn py_datetime_repr(d: &toml::value::Datetime) -> String {
    use toml::value::Offset;
    let time_args = |t: &toml::value::Time| {
        let us = t.nanosecond / 1000;
        let mut a = format!("{}, {}", t.hour, t.minute);
        if us != 0 {
            a.push_str(&format!(", {}, {us}", t.second));
        } else if t.second != 0 {
            a.push_str(&format!(", {}", t.second));
        }
        a
    };
    match (&d.date, &d.time) {
        (Some(dt), None) => format!("datetime.date({}, {}, {})", dt.year, dt.month, dt.day),
        (None, Some(t)) => format!("datetime.time({})", time_args(t)),
        (Some(dt), Some(t)) => {
            let tz = match d.offset {
                None => String::new(),
                Some(Offset::Z) | Some(Offset::Custom { minutes: 0 }) => {
                    ", tzinfo=datetime.timezone.utc".to_string()
                }
                Some(Offset::Custom { minutes }) => {
                    let secs = i32::from(minutes).saturating_mul(60);
                    let delta = if secs < 0 {
                        format!("days=-1, seconds={}", secs.saturating_add(86_400))
                    } else {
                        format!("seconds={secs}")
                    };
                    format!(", tzinfo=datetime.timezone(datetime.timedelta({delta}))")
                }
            };
            format!(
                "datetime.datetime({}, {}, {}, {}{tz})",
                dt.year,
                dt.month,
                dt.day,
                time_args(t)
            )
        }
        (None, None) => d.to_string(),
    }
}

/// The Python repr a [`TOML_DATETIME_KEY`] object stands for, or None for any other value.
pub fn datetime_repr(v: &Value) -> Option<&str> {
    match v {
        Value::Object(m) if m.len() == 1 => m.get(TOML_DATETIME_KEY).and_then(Value::as_str),
        _ => None,
    }
}

/// The value as Python's `json.dumps(v, default=repr)` sees it: each [`TOML_DATETIME_KEY`] object becomes its
/// repr text, at any depth.
pub fn with_datetime_repr(v: &Value) -> Value {
    if let Some(r) = datetime_repr(v) {
        return Value::from(r);
    }
    match v {
        Value::Array(a) => Value::Array(a.iter().map(with_datetime_repr).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, x)| (k.clone(), with_datetime_repr(x)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn toml_to_json(v: toml::Value, at: &str, place: Place) -> Result<Value, String> {
    toml_value(v, at, false, place)
}

/// A TOML value as JSON; with `typed`, a datetime (also inside arrays and tables) is a [`TOML_DATETIME_KEY`]
/// object instead of its text.
fn toml_value(v: toml::Value, at: &str, typed: bool, place: Place) -> Result<Value, String> {
    if typed {
        match v {
            toml::Value::Datetime(d) => {
                let mut m = Map::new();
                m.insert(TOML_DATETIME_KEY.into(), Value::from(py_datetime_repr(&d)));
                return Ok(Value::Object(m));
            }
            toml::Value::Array(a) => {
                return Ok(Value::Array(
                    a.into_iter()
                        .enumerate()
                        .map(|(i, x)| toml_value(x, &format!("{at}[{i}]"), true, Place::Other))
                        .collect::<Result<_, _>>()?,
                ));
            }
            toml::Value::Table(t) => {
                let mut out = Map::new();
                for (k, x) in t {
                    let path = format!("{at}.{k}");
                    out.insert(k, toml_value(x, &path, true, Place::Other)?);
                }
                return Ok(Value::Object(out));
            }
            other => return toml_to_json(other, at, Place::Other),
        }
    }
    Ok(match v {
        toml::Value::String(s) => Value::String(s),
        toml::Value::Integer(i) => Value::Number(i.into()),
        // TOML nan and inf: Python keeps the float; a Value cannot hold it (PORT.md, JSON numbers: rejected)
        toml::Value::Float(f) => Number::from_f64(f)
            .map(Value::Number)
            .ok_or_else(|| format!("Unsupported TOML number {} at {at}", py::float_repr(f)))?,
        toml::Value::Boolean(b) => Value::Bool(b),
        toml::Value::Datetime(d) => Value::String(d.to_string()),
        toml::Value::Array(a) => Value::Array(
            a.into_iter()
                .enumerate()
                .map(|(i, x)| toml_to_json(x, &format!("{at}[{i}]"), place.item()))
                .collect::<Result<_, _>>()?,
        ),
        toml::Value::Table(t) => Value::Object(toml_table(t, at, place)?),
    })
}

/// A TOML text as a JSON-shaped map (a datetime as its text; in an own_files rule's slot_dir, slot_pattern and
/// files a [`TOML_DATETIME_KEY`] object). The error is one line: `<message> (at line L,
/// column C)` (the TOML crate's wording, PORT.md: diagnostics), or `Unsupported TOML number nan at <key>` for a
/// nan or inf value (rejected, never null).
pub fn parse_toml(text: &str) -> Result<Map<String, Value>, String> {
    match text.parse::<toml::Table>() {
        Ok(t) => toml_table(t, "", Place::Root),
        Err(e) => {
            let msg = e.message().trim().replace('\n', " ");
            match e.span() {
                Some(span) => {
                    let before = text.get(..span.start).unwrap_or(text);
                    let line = before.matches('\n').count().saturating_add(1);
                    let col = before
                        .rsplit('\n')
                        .next()
                        .map_or(0, py::str_len)
                        .saturating_add(1);
                    Err(format!("{msg} (at line {line}, column {col})"))
                }
                None => Err(msg),
            }
        }
    }
}

/// `load_toml(file)`.
pub fn load_toml(file: &Path) -> Result<Map<String, Value>, TomlError> {
    let bytes = std::fs::read(file).map_err(TomlError::Io)?;
    let text = String::from_utf8(bytes).map_err(|e| {
        TomlError::Parse(format!(
            "'utf-8' codec can't decode byte at position {}",
            e.utf8_error().valid_up_to()
        ))
    })?;
    parse_toml(&text).map_err(TomlError::Parse)
}

/// A TOML document {section: {key: value}} -> {"section.key": value} (one level of sections).
pub fn flatten(doc: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for (section, body) in doc {
        match body {
            Value::Object(m) => {
                for (key, v) in m {
                    out.insert(format!("{section}.{key}"), v.clone());
                }
            }
            other => {
                out.insert(section.clone(), other.clone());
            }
        }
    }
    out
}

static DEFAULTS: LazyLock<Map<String, Value>> = LazyLock::new(|| {
    parse_toml(DEFAULT_SETTINGS_TOML)
        .map(|d| flatten(&d))
        .unwrap_or_default()
});

/// The default settings, flat (from the embedded settings.default.toml).
pub fn defaults() -> Map<String, Value> {
    DEFAULTS.clone()
}

/// The default settings with a data folder's overrides on top; the unknown keys (sorted) are a problem.
pub fn merge(over: &Map<String, Value>) -> (Map<String, Value>, Vec<String>) {
    let mut flat = defaults();
    let mut unknown: Vec<String> = over
        .keys()
        .filter(|k| schema_entry(k).is_none())
        .cloned()
        .collect();
    unknown.sort();
    for (k, v) in over {
        flat.insert(k.clone(), v.clone());
    }
    (flat, unknown)
}

/// Python `v == 0` for a JSON value (0, 0.0 and False).
fn equals_zero(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Number(n)) => !py::truthy(&Value::Number(n.clone())),
        Some(Value::Bool(b)) => !b,
        _ => false,
    }
}

/// The core count as Python's `os.cpu_count() or 1`: the system's logical CPUs (mm_sys::cpu_count), not the
/// parallelism this process may use.
pub fn cpu_count() -> i64 {
    mm_sys::cpu_count()
        .and_then(|n| i64::try_from(n).ok())
        .filter(|n| *n > 0)
        .unwrap_or(1)
}

/// Values that depend on the machine: slots.cores 0 = the core count.
pub fn resolve(flat: &Map<String, Value>) -> Map<String, Value> {
    let mut out = flat.clone();
    if equals_zero(out.get("slots.cores")) {
        out.insert("slots.cores".to_string(), Value::Number(cpu_count().into()));
    }
    out
}

fn is_number(v: &Value) -> bool {
    matches!(v, Value::Number(_))
}

fn is_int(v: &Value) -> bool {
    pyjson::value_is_int(v)
}

fn as_f64(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Number(n)) => pyjson::number_to_f64(n).unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

fn kind_ok(kind: &str, v: &Value) -> bool {
    match kind {
        "bool" => v.is_boolean(),
        "str" => v.is_string(),
        "int" => is_int(v),
        k if k.starts_with("choice:") => {
            let choices = k.get(7..).unwrap_or("");
            v.as_str()
                .is_some_and(|s| choices.split('|').any(|c| c == s))
        }
        _ => is_number(v),
    }
}

/// A list of problems; empty when every checked value has its type and range and the pairs agree.
pub fn validate(flat: &Map<String, Value>, real_slots: Option<&Path>) -> Vec<String> {
    let mut bad = Vec::new();
    for e in SCHEMA {
        let Some(v) = flat.get(e.key) else {
            bad.push(format!("{}: missing", e.key));
            continue;
        };
        let mut ok = kind_ok(e.kind, v);
        if ok && let (Some(lo), Some(hi)) = (e.lo, e.hi) {
            let x = as_f64(Some(v));
            if !(lo.as_f64() <= x && x <= hi.as_f64()) {
                ok = false;
            }
        }
        if !ok {
            let range = match (e.lo, e.hi) {
                (Some(lo), Some(hi)) => format!(" in {}..{}", lo.text(), hi.text()),
                _ => String::new(),
            };
            bad.push(format!(
                "{}: {} is not {}{}",
                e.key,
                py::repr(v),
                e.kind,
                range
            ));
        }
    }
    if bad.is_empty() {
        let n = |k: &str| as_f64(flat.get(k));
        if n("slots.floor") > n("slots.ceiling") {
            bad.push("slots.floor > slots.ceiling".to_string());
        }
        if n("disk.low_gb") >= n("disk.recover_gb") {
            bad.push("disk.low_gb >= disk.recover_gb".to_string());
        }
        if n("usage.codex_attention_pct") > n("usage.codex_action_pct") {
            bad.push("usage.codex_attention_pct > usage.codex_action_pct".to_string());
        }
        if n("slots.red_free_pct") > n("slots.amber_free_pct") {
            bad.push("slots.red_free_pct > slots.amber_free_pct".to_string());
        }
        let green = n("slots.green_disk_gb");
        if green != 0.0 && green < n("slots.red_disk_gb") {
            bad.push("slots.green_disk_gb must be 0 or >= slots.red_disk_gb".to_string());
        }
        if n("github.near_minutes") > n("github.stop_minutes") {
            bad.push("github.near_minutes > github.stop_minutes".to_string());
        }
        let url = flat
            .get("heartbeat.url")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !url.is_empty() && !(url.starts_with("https://") || url.starts_with("http://")) {
            bad.push("heartbeat.url must be empty or an http(s) URL".to_string());
        }
        let writes = flat.get("mode.slot_writes").and_then(Value::as_str);
        if let (Some("test"), Some(real)) = (writes, real_slots) {
            let real = real.to_string_lossy();
            if !real.is_empty() {
                let file = flat
                    .get("mode.slots_file")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let file = if file.is_empty() { "/" } else { file };
                if paths::realpath(file) == paths::realpath(&real) {
                    bad.push(
                        "mode.slot_writes test must not name the real gates/slots".to_string(),
                    );
                }
            }
        }
    }
    bad
}

// ------------------------------------------------------------------------------------------------ the file

/// The mtime that `SettingsFile::load` compares (Python: `st.st_mtime`, or "none" for no file).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mtime {
    NoFile,
    At(f64),
}

/// Python's `Settings` class: the code's defaults with the data folder's settings.toml on top (only changed keys).
/// Read at each tick when the file changed. A bad file keeps the last good values (and says why in `problem`).
#[derive(Debug, Clone)]
pub struct SettingsFile {
    pub file: PathBuf,
    pub real_slots: Option<PathBuf>,
    pub last_good_file: PathBuf,
    /// The resolved values (None before a good read).
    pub values: Option<Settings>,
    /// The values before resolve (slots.cores 0 stays 0): `mm settings show`.
    pub flat: Option<Map<String, Value>>,
    pub problem: Option<String>,
    pub mtime: Option<Mtime>,
}

fn mtime_of(file: &Path) -> Result<Mtime, String> {
    match std::fs::metadata(file) {
        Ok(st) => {
            use std::os::unix::fs::MetadataExt;
            #[allow(clippy::cast_precision_loss)]
            let t = st.mtime() as f64 + st.mtime_nsec() as f64 * 1e-9;
            Ok(Mtime::At(t))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Mtime::NoFile),
        Err(e) => Err(py::oserror_text(&e, Some(&file.to_string_lossy()))),
    }
}

impl SettingsFile {
    /// `Settings(file, real_slots)`: file defaults to `<data>/settings.toml` (E_NO_PROFILE when no data folder).
    pub fn new(
        file: Option<PathBuf>,
        real_slots: Option<PathBuf>,
    ) -> Result<SettingsFile, MmError> {
        let file = match file {
            Some(f) => f,
            None => paths::path(&["settings.toml"])?,
        };
        Ok(SettingsFile {
            file,
            real_slots,
            last_good_file: paths::path(&["state", "settings.lastgood.json"])?,
            values: None,
            flat: None,
            problem: None,
            mtime: None,
        })
    }

    fn try_load(&mut self, save: bool) -> Result<(), String> {
        let mtime = mtime_of(&self.file)?;
        if self.values.is_some() && Some(mtime) == self.mtime && self.problem.is_none() {
            return Ok(());
        }
        let over = match mtime {
            Mtime::NoFile => Map::new(),
            Mtime::At(_) => flatten(&load_toml(&self.file).map_err(|e| e.text(&self.file))?),
        };
        let (flat, unknown) = merge(&over);
        let mut bad: Vec<String> = unknown
            .iter()
            .map(|k| format!("{k}: unknown setting"))
            .collect();
        bad.extend(validate(&flat, self.real_slots.as_deref()));
        if !bad.is_empty() {
            return Err(bad.iter().take(5).cloned().collect::<Vec<_>>().join("; "));
        }
        self.values = Some(Settings {
            values: resolve(&flat),
        });
        if save {
            // an OSError here is ignored, as in the Python
            let _ = fs::write_atomic(
                &self.last_good_file,
                &pyjson::dumps_sorted(&Value::Object(flat.clone())),
            );
        }
        self.flat = Some(flat);
        self.problem = None;
        self.mtime = Some(mtime);
        Ok(())
    }

    /// The merged, validated values; a good read is saved as settings.lastgood.json unless save is false.
    pub fn load(&mut self, save: bool) -> Option<&Settings> {
        if let Err(msg) = self.try_load(save) {
            self.problem = Some(py::slice(&msg, None, Some(400)).to_string());
            if self.values.is_none()
                && let Some(Value::Object(kept)) = fs::read_json(&self.last_good_file)
            {
                let mut restored = defaults();
                for (k, v) in kept {
                    restored.insert(k, v);
                }
                if validate(&restored, self.real_slots.as_deref()).is_empty() {
                    self.values = Some(Settings {
                        values: resolve(&restored),
                    });
                    self.flat = Some(restored);
                }
            }
        }
        self.values.as_ref()
    }

    /// load() that writes no file (for `mm status`, which only reads).
    pub fn peek(&mut self) -> Option<&Settings> {
        self.load(false)
    }

    /// `settings[key]` (None before a good read or for a missing key).
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.as_ref().and_then(|s| s.get(key))
    }
}

// ------------------------------------------------------------------------------------------------ JSON schema

/// The settings contract as a JSON Schema (schemas/settings.schema.json is this, indent 1 and a final line feed).
pub fn settings_json_schema() -> Value {
    let mut entries: Vec<&SchemaEntry> = SCHEMA.iter().collect();
    entries.sort_by(|a, b| a.key.cmp(b.key));
    let mut props = Map::new();
    for e in &entries {
        let mut p = Map::new();
        match e.kind {
            "bool" => {
                p.insert("type".into(), json!("boolean"));
            }
            "str" => {
                p.insert("type".into(), json!("string"));
            }
            k if k.starts_with("choice:") => {
                let choices: Vec<Value> = k
                    .get(7..)
                    .unwrap_or("")
                    .split('|')
                    .map(|c| json!(c))
                    .collect();
                p.insert("enum".into(), Value::Array(choices));
            }
            k => {
                p.insert(
                    "type".into(),
                    json!(if k == "int" { "integer" } else { "number" }),
                );
                if let (Some(lo), Some(hi)) = (e.lo, e.hi) {
                    p.insert("minimum".into(), lo.to_value());
                    p.insert("maximum".into(), hi.to_value());
                }
            }
        }
        props.insert(e.key.to_string(), Value::Object(p));
    }
    let required: Vec<Value> = entries.iter().map(|e| json!(e.key)).collect();
    let mut out = Map::new();
    out.insert(
        "$schema".into(),
        json!("https://json-schema.org/draft/2020-12/schema"),
    );
    out.insert(
        "title".into(),
        json!("machine-manager settings (flat keys)"),
    );
    out.insert("type".into(), json!("object"));
    out.insert("required".into(), Value::Array(required));
    out.insert("properties".into(), Value::Object(props));
    out.insert("additionalProperties".into(), json!(false));
    Value::Object(out)
}

// ------------------------------------------------------------------------------------------------ off and safe

/// The record of a control file, or None. None ONLY for a missing file, or an object whose flag is `false`. An
/// existing file that cannot be read or is not valid JSON is an error (`fs::read_json_control`, R3a B1); so is
/// valid JSON of the wrong shape (R4 B2): a value that is not an object (`[]`), or an object whose flag is missing or
/// not a boolean (`{"safe": []}`). The caller keeps the actions blocked and shows the error. Python reads all of
/// these as no record (a Python bug for a guard; PORT.md, Explicit exceptions).
fn flag_record(name: &str, flag: &str) -> Result<Option<Map<String, Value>>, MmError> {
    let p = paths::path(&[name])?;
    let shape = |what: String| {
        MmError::new(
            "E_CONTROL",
            format!("{}: {what}", p.to_string_lossy()),
            "write the control file again (mm off, mm on), or remove it on purpose",
        )
    };
    let read = match fs::read_json_control(&p)? {
        // a dangling link is not "no file": the guard is set (as control_problem, Python d0fe3fe)
        None if std::fs::symlink_metadata(&p).is_ok() => {
            return Err(shape("a dangling link".into()));
        }
        other => other,
    };
    match read {
        None => Ok(None),
        Some(Value::Object(d)) => match d.get(flag) {
            Some(Value::Bool(true)) => Ok(Some(d)),
            Some(Value::Bool(false)) => Ok(None),
            Some(_) => Err(shape(format!("\"{flag}\" is not true or false"))),
            None => Err(shape(format!("no \"{flag}\" flag"))),
        },
        Some(_) => Err(shape("not a JSON object".into())),
    }
}

/// `mm off` writes off.json in the data folder: every automatic action is off. The record, or None; Err for an
/// off.json that exists but cannot be read, is not valid JSON or has the wrong shape (actions stay off: never read
/// it as absent).
pub fn off_state() -> Result<Option<Map<String, Value>>, MmError> {
    flag_record("off.json", "off")
}

/// Safe mode (safe.json in the data folder, written by the supervisor). The record, or None; Err as [`off_state`].
pub fn safe_state() -> Result<Option<Map<String, Value>>, MmError> {
    flag_record("safe.json", "safe")
}

/// The Python OSError subclass name of an open or read error (`cannot be read (<class>)`).
fn os_class_name(e: &std::io::Error) -> &'static str {
    use std::io::ErrorKind as K;
    match e.kind() {
        K::PermissionDenied => "PermissionError",
        K::IsADirectory => "IsADirectoryError",
        K::NotADirectory => "NotADirectoryError",
        K::NotFound => "FileNotFoundError",
        _ => "OSError",
    }
}

/// The Python exception class name of a JSON read error (`json.load`): RecursionError for deep nesting,
/// JSONDecodeError for invalid JSON, ValueError for the port's own refusals (E_JSON_NUMBER, E_JSON_UNICODE: Python
/// reads those values; PORT.md, Explicit exception 1).
pub fn json_error_class(e: &MmError) -> &'static str {
    match e.code.as_str() {
        "E_JSON" if e.what.contains("maximum recursion depth exceeded") => "RecursionError",
        "E_JSON" => "JSONDecodeError",
        _ => "ValueError",
    }
}

/// A control file's record (None: no record) and the reader's problem (None: it can be used).
pub type ControlRead = (Option<Map<String, Value>>, Option<String>);

/// `mmcore.control_problem(name, flag)`: why the control file `name` (off.json, safe.json) cannot be used, with its
/// record: `(record or None, problem or None)`. The fail-closed rule: missing (no entry at all) is no guard; a JSON
/// object whose `flag` is a JSON bool is used as it is (`false`: no record); anything else (a read error, a
/// dangling link, invalid JSON, not an object, the flag missing or not true/false) is a problem, and the guard
/// counts as SET. The problem text is the reader's own (`off.json: not a JSON object`), never a field of the file.
/// Err only when the data folder path itself cannot be made.
pub fn control_problem(name: &str, flag: &str) -> Result<ControlRead, MmError> {
    let p = paths::path(&[name])?;
    let bytes = match std::fs::read(&p) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let dangling = std::fs::symlink_metadata(&p).is_ok();
            return Ok((None, dangling.then(|| format!("{name}: a dangling link"))));
        }
        Err(e) => {
            return Ok((
                None,
                Some(format!("{name}: cannot be read ({})", os_class_name(&e))),
            ));
        }
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok((
            None,
            Some(format!("{name}: cannot be read (UnicodeDecodeError)")),
        ));
    };
    let d = match pyjson::loads(&text) {
        Ok(Value::Object(d)) => d,
        Ok(_) => return Ok((None, Some(format!("{name}: not a JSON object")))),
        Err(e) => {
            return Ok((
                None,
                Some(format!("{name}: cannot be read ({})", json_error_class(&e))),
            ));
        }
    };
    match d.get(flag) {
        None => Ok((None, Some(format!("{name}: no {flag} flag")))),
        Some(Value::Bool(true)) => Ok((Some(d), None)),
        Some(Value::Bool(false)) => Ok((None, None)),
        Some(_) => Ok((None, Some(format!("{name}: {flag} is not true or false")))),
    }
}

/// `mmcore.ControlBroken(flag, problem)`: the record shown for a control file that cannot be used, a SET guard:
/// `{flag: true, "broken": problem, "reason": "<problem>; automatic actions stay off"}`; safe.json also has
/// `"slot_write": "none (safe.json broken)"` (no slot write at all is made for it). Only the reader's problem (from
/// [`control_problem`]) makes a record broken: a user-written "broken" field means nothing.
pub fn control_broken_record(flag: &str, problem: &str) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert(flag.into(), Value::Bool(true));
    m.insert("broken".into(), Value::from(problem));
    m.insert(
        "reason".into(),
        Value::from(format!("{problem}; automatic actions stay off")),
    );
    if flag == "safe" {
        m.insert("slot_write".into(), Value::from("none (safe.json broken)"));
    }
    m
}

/// One control file as the supervisor uses it: the record (a [`control_broken_record`] when it cannot be used) and
/// the reader's problem, or None.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ControlState {
    pub record: Option<Map<String, Value>>,
    pub problem: Option<String>,
}

/// `mmcore.off_state()` / `safe_state()` as Python returns them now (`_flag_state`): the record, None, or the
/// broken record with its problem ([`ControlState`]).
pub fn control_state(name: &str, flag: &str) -> Result<ControlState, MmError> {
    let (rec, problem) = control_problem(name, flag)?;
    Ok(match problem {
        Some(p) => ControlState {
            record: Some(control_broken_record(flag, &p)),
            problem: Some(p),
        },
        None => ControlState {
            record: rec,
            problem: None,
        },
    })
}

/// `mmcore.control_broken()`: the problems of off.json and safe.json, empty when both can be used.
pub fn control_broken() -> Result<Vec<String>, MmError> {
    let mut out = Vec::new();
    for (name, flag) in [("off.json", "off"), ("safe.json", "safe")] {
        if let Some(p) = control_problem(name, flag)?.1 {
            out.push(p);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        let d = defaults();
        assert!(d.len() >= SCHEMA.len(), "{}", d.len());
        assert_eq!(validate(&d, None), Vec::<String>::new());
        assert_eq!(merge(&Map::new()).1, Vec::<String>::new());
    }

    #[test]
    fn toml_non_finite_is_rejected() {
        assert_eq!(
            parse_toml("[a]\nb = [1, nan]\n").unwrap_err(),
            "Unsupported TOML number nan at a.b[1]"
        );
        assert_eq!(
            parse_toml("x = -inf").unwrap_err(),
            "Unsupported TOML number -inf at x"
        );
        let big = Settings::from_flat(
            serde_json::from_str::<Map<String, Value>>(r#"{"a": 18446744073709551617, "b": 1.0}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(big.int("a").unwrap_err().code, "E_SETTING");
        assert_eq!(big.num("a").unwrap(), 18446744073709551616.0);
        assert!(big.int("b").is_err());
    }

    #[test]
    fn own_files_datetimes_keep_python_repr() {
        // Python 3.14 json.dumps(tomllib value, default=repr), probed on main d0fe3fe
        let cases = [
            ("1979-05-27", "datetime.date(1979, 5, 27)"),
            ("0001-01-01", "datetime.date(1, 1, 1)"),
            ("07:32:00", "datetime.time(7, 32)"),
            ("07:32:05", "datetime.time(7, 32, 5)"),
            ("07:32:00.5", "datetime.time(7, 32, 0, 500000)"),
            ("07:32:00.123456789", "datetime.time(7, 32, 0, 123456)"),
            ("00:00:00", "datetime.time(0, 0)"),
            (
                "1979-05-27T07:32:00Z",
                "datetime.datetime(1979, 5, 27, 7, 32, tzinfo=datetime.timezone.utc)",
            ),
            (
                "1979-05-27T07:32:00",
                "datetime.datetime(1979, 5, 27, 7, 32)",
            ),
            (
                "1979-05-27 07:32:00",
                "datetime.datetime(1979, 5, 27, 7, 32)",
            ),
            (
                "1979-05-27T00:00:00",
                "datetime.datetime(1979, 5, 27, 0, 0)",
            ),
            (
                "1979-05-27T07:32:05.25",
                "datetime.datetime(1979, 5, 27, 7, 32, 5, 250000)",
            ),
            (
                "1979-05-27T07:32:00+05:30",
                "datetime.datetime(1979, 5, 27, 7, 32, tzinfo=datetime.timezone(datetime.timedelta(seconds=19800)))",
            ),
            (
                "1979-05-27T07:32:00-07:00",
                "datetime.datetime(1979, 5, 27, 7, 32, tzinfo=datetime.timezone(datetime.timedelta(days=-1, \
                 seconds=61200)))",
            ),
            (
                "1979-05-27T07:32:00-00:00",
                "datetime.datetime(1979, 5, 27, 7, 32, tzinfo=datetime.timezone.utc)",
            ),
            (
                "1979-05-27T07:32:00+00:00",
                "datetime.datetime(1979, 5, 27, 7, 32, tzinfo=datetime.timezone.utc)",
            ),
            (
                "1979-05-27T07:32:00.999999Z",
                "datetime.datetime(1979, 5, 27, 7, 32, 0, 999999, tzinfo=datetime.timezone.utc)",
            ),
            (
                "1979-05-27T07:32:00.5+01:00",
                "datetime.datetime(1979, 5, 27, 7, 32, 0, 500000, tzinfo=datetime.timezone(datetime.timedelta(\
                 seconds=3600)))",
            ),
        ];
        for (toml_text, want) in cases {
            let doc = parse_toml(&format!(
                "[[deletes.rules]]\nid = \"a\"\ntype = \"own_files\"\nslot_dir = {toml_text}\nfiles = [{toml_text}]\n\
                 [[deletes.rules]]\nid = \"b\"\ntype = \"folders\"\nslot_dir = {toml_text}\n\
                 [x]\nwhen = {toml_text}\n"
            ))
            .unwrap();
            let rules = &doc["deletes"]["rules"];
            assert_eq!(
                datetime_repr(&rules[0]["slot_dir"]),
                Some(want),
                "{toml_text}"
            );
            assert_eq!(
                with_datetime_repr(&rules[0]["files"]),
                json!([want]),
                "{toml_text}"
            );
            // other rule types and other settings keep the text
            assert!(rules[1]["slot_dir"].is_string(), "{toml_text}");
            assert!(doc["x"]["when"].is_string(), "{toml_text}");
        }
    }

    /// R6 fix 4 (item 7): the rule place comes from the TOML tree, never from a joined key text. A literal table key
    /// `"deletes.rules[0]"` (or a `rules` array outside the top-level `deletes`) is no delete rule: its datetimes stay
    /// text, as Python keeps such a key apart from the real rules.
    #[test]
    fn own_files_datetimes_are_tagged_only_in_the_real_rules() {
        let doc = parse_toml(
            "[\"deletes.rules[0]\"]\ntype = \"own_files\"\nslot_dir = 1979-05-27\nfiles = [1979-05-27]\n\
             [x.deletes]\nrules = [{type = \"own_files\", slot_dir = 1979-05-27}]\n\
             [deletes.y]\nrules = [{type = \"own_files\", slot_dir = 1979-05-27}]\n\
             [[deletes.rules]]\ntype = \"own_files\"\nslot_dir = 1979-05-27\n",
        )
        .unwrap();
        let lit = &doc["deletes.rules[0]"];
        assert_eq!(lit["slot_dir"], json!("1979-05-27"), "{lit}");
        assert_eq!(lit["files"], json!(["1979-05-27"]));
        assert_eq!(
            doc["x"]["deletes"]["rules"][0]["slot_dir"],
            json!("1979-05-27")
        );
        assert_eq!(
            doc["deletes"]["y"]["rules"][0]["slot_dir"],
            json!("1979-05-27")
        );
        assert_eq!(
            datetime_repr(&doc["deletes"]["rules"][0]["slot_dir"]),
            Some("datetime.date(1979, 5, 27)")
        );
    }

    #[test]
    fn getters() {
        let s = Settings::defaults();
        assert_eq!(s.int("slots.floor").unwrap(), 2);
        assert_eq!(s.num("slots.green_load1_per_core").unwrap(), 0.8);
        assert!(s.int("slots.green_load1_per_core").is_err());
        assert!(s.bool("mode.observe").unwrap());
        assert_eq!(s.str("mode.slot_writes").unwrap(), "off");
        assert!(s.num("no.such").is_err());
        assert!(s.int("slots.cores").unwrap() >= 1);
    }

    #[test]
    fn validate_messages() {
        let mut d = defaults();
        d.insert("slots.floor".into(), json!(0));
        d.insert("mode.slot_writes".into(), json!("x"));
        d.insert("linux.psi_warn_pct".into(), json!("a'b"));
        d.remove("banner.enabled");
        let bad = validate(&d, None);
        assert!(
            bad.contains(&"slots.floor: 0 is not int in 1..16".to_string()),
            "{bad:?}"
        );
        assert!(bad.contains(&"mode.slot_writes: 'x' is not choice:off|test|live".to_string()));
        assert!(bad.contains(&"linux.psi_warn_pct: \"a'b\" is not num in 0.1..100".to_string()));
        assert!(bad.contains(&"banner.enabled: missing".to_string()));
        let (_, unknown) =
            merge(&serde_json::from_str::<Map<String, Value>>(r#"{"z.z": 1, "a.a": 2}"#).unwrap());
        assert_eq!(unknown, vec!["a.a", "z.z"]);
    }
}
