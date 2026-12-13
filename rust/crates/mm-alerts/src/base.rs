// SPDX-License-Identifier: Apache-2.0
//! The one place where mm-alerts meets mm-base (C0) and mm-decide (C1).
//!
//! Every call into those crates goes through a thin wrapper here, so a signature change there changes this file
//! only. `MmError` and `Settings` are mm-base's (mm-decide uses the same types).

use std::path::{Path, PathBuf};

use mm_base::pyjson::DumpOpts;
use serde_json::Value;

pub use mm_base::{MmError, Settings};

/// mmtext.WITHHELD_COMMAND
pub const WITHHELD_COMMAND: &str = mm_base::text::WITHHELD_COMMAND;

/// mmcore.SCHEMA_VERSION
pub const SCHEMA_VERSION: i64 = mm_base::SCHEMA_VERSION;

/// mmtext.clean(text, keep)
pub fn clean_keep(text: &str, keep: &str) -> String {
    mm_base::text::clean(text, keep)
}

/// mmtext.clean(text)
pub fn clean(text: &str) -> String {
    mm_base::text::clean(text, "")
}

/// mmtext.clean_obj(o)
pub fn clean_obj(v: &Value) -> Value {
    mm_base::text::clean_obj(v)
}

/// mmtext.has_controls(text)
pub fn has_controls(text: &str) -> bool {
    mm_base::text::has_controls(text)
}

/// mmtext.mask(text)
pub fn mask(text: &str) -> String {
    mm_base::text::mask(text)
}

/// mmtext.mask_keep_quotes(text)
pub fn mask_keep_quotes(text: &str) -> String {
    mm_base::text::mask_keep_quotes(text)
}

/// mmtext.mask_obj(o)
pub fn mask_obj(v: &Value) -> Value {
    mm_base::text::mask_obj(v)
}

/// mmtext.quoted(value), for a value already turned into text (Python `str(value)`).
pub fn quoted(value: &str) -> String {
    mm_base::text::quoted(value)
}

/// mmtext.command_with(template, *values): each `%s` of the template takes the next value, shell-quoted.
pub fn command_with(template: &str, values: &[&str]) -> String {
    mm_base::text::command_with(template, values)
}

/// shlex.quote
pub fn shell_quote(s: &str) -> String {
    mm_base::py::shlex_quote(s)
}

/// mmtext.log_text(text, keep)
pub fn log_text(text: &str, keep: &str) -> String {
    mm_base::text::log_text(text, keep)
}

/// mmtext.split_lines(text)
pub fn split_lines(text: &str) -> Vec<String> {
    mm_base::text::split_lines(text)
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// json.dumps(v) or json.dumps(v, sort_keys=True).
pub fn dumps(v: &Value, sort_keys: bool) -> String {
    if sort_keys {
        mm_base::pyjson::dumps_sorted(v)
    } else {
        mm_base::pyjson::dumps_default(v)
    }
}

/// json.dumps(v, indent=1)
pub fn dumps_indent1(v: &Value) -> String {
    mm_base::pyjson::dumps(v, &DumpOpts::indented(1))
}

/// json.loads; None where Python raises ValueError.
pub fn loads(s: &str) -> Option<Value> {
    mm_base::pyjson::loads(s).ok()
}

/// mmcore.read_json(target, None)
pub fn read_json(path: &Path) -> Option<Value> {
    mm_base::fs::read_json(path)
}

/// float.__repr__
pub fn float_repr(x: f64) -> String {
    mm_base::py::float_repr(x)
}

/// mmcore.write_atomic(target, text)
pub fn write_atomic(target: &Path, text: &str) -> Result<(), MmError> {
    mm_base::fs::write_atomic(target, text).map_err(|e| io_err(target, &e))
}

/// An OSError as an error value.
pub fn io_err(path: &Path, e: &std::io::Error) -> MmError {
    MmError::new(
        "E_IO",
        format!("{}: {e}", path.display()),
        "check the data folder",
    )
}

/// mmcore.Locked(target) (timeout 5 s): held until dropped. A busy lock is Python's TimeoutError.
pub type Locked = mm_base::fs::Locked;

/// `with mmcore.Locked(target):`
pub fn lock(target: &Path) -> Result<Locked, MmError> {
    mm_base::fs::Locked::acquire(target, 5.0).map_err(|e| io_err(target, &e))
}

/// mmcore.now_local(t) for a supplied time; E_TIME where the port cannot write that year (PORT.md exception 4).
pub fn now_local(t: f64) -> Result<String, MmError> {
    mm_base::time::now_local_checked(Some(t))
}

/// time.time()
pub fn now() -> f64 {
    mm_base::time::now()
}

/// mmcore.SCHEMA["schedule.metrics_s"][1]: the minimum of the metrics interval.
pub fn metrics_s_min() -> Result<f64, MmError> {
    mm_base::settings::schema_entry("schedule.metrics_s")
        .and_then(|e| e.lo)
        .and_then(|lo| lo.to_value().as_f64())
        .ok_or_else(|| {
            MmError::new(
                "E_SETTING",
                "schedule.metrics_s has no minimum",
                "report it",
            )
        })
}

/// mmcore.CODE: the code folder (schemas/ is in it).
pub fn code_dir() -> PathBuf {
    mm_base::paths::code_dir()
}

/// mmcore.path(*parts) under the live data folder.
pub fn data_path(parts: &[&str]) -> Result<PathBuf, MmError> {
    mm_base::paths::path(parts)
}

/// mmcore.machine_id(profile)
pub fn machine_id(profile: Option<&serde_json::Map<String, Value>>) -> String {
    mm_base::profile::machine_id(profile)
}

// ------------------------------------------------------------------------------------------------------------
// mm-decide (C1): the alert and slot decisions.
pub use mm_decide::{
    Absent, Condition, LEVELS, Raised, SlotDecision, SlotInput, SlotOutcome, alert_absent,
    alert_raise, level_rank, slot_decide, slot_decide_value,
};
