// SPDX-License-Identifier: Apache-2.0
//! mm-alerts: the alert rules, the alert store, the alert display, the evidence bundles and the small JSON
//! Schema checker of machine-manager (PORT.md, work group C2).
//!
//! Python sources: core/mmalerts.py (`conditions`), core/mmevidence.py (`evidence`), core/mmschema.py
//! (`schema`), and from core/mmcore.py AlertStore (`store`), LINE_MAX, shown_command, explain_hint, display_id,
//! shown_alert, find_alert, alert_line, collapse, read_pushed (`display`), SlotController and write_slots
//! (`slots`).
#![forbid(unsafe_code)]

pub mod base;
pub mod conditions;
pub mod display;
pub mod evidence;
pub mod pyfmt;
pub mod schema;
pub mod slots;
pub mod store;

pub use base::{MmError, Settings};
pub use conditions::{
    CondExt, Condition, Names, QueueCall, UNREADABLE_NAMED, cond, evaluate, evaluate_default,
    queue_calls,
};
pub use display::{
    LINE_MAX, READ_PUSHED_MAX_BYTES, Record, alert_line, collapse, display_id, explain_hint,
    find_alert, read_pushed, read_pushed_after, shown_alert, shown_command,
};
pub use evidence::{Bundle, EvidenceHost, EvidenceQueue, Proc, bundle, folder_for};
pub use slots::{SlotController, SlotInput, write_slots};
pub use store::{AlertStore, Clock, DEFAULT_EXCLUDE};

use serde_json::Value;

/// The vector functions of this crate.
pub const VECTOR_FUNCTIONS: [&str; 2] = ["conditions", "alert_line"];

/// The vector functions of this crate (`vectors/conditions`, `vectors/alert_line`); None: not this crate's.
pub fn vector(function: &str, input: &Value, s: &Settings) -> Option<Result<Value, MmError>> {
    match function {
        "conditions" => Some(conditions::conditions_vector(input, s)),
        "alert_line" => Some(alert_line_vector(input)),
        _ => None,
    }
}

/// `mmcore.alert_line(i["rec"])`
fn alert_line_vector(input: &Value) -> Result<Value, MmError> {
    let i = pyfmt::dict(input)?;
    let rec = pyfmt::dict(pyfmt::index(i, "rec")?)?;
    Ok(Value::String(alert_line(rec, LINE_MAX)))
}
