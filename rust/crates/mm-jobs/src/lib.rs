// SPDX-License-Identifier: Apache-2.0
//! mm-jobs: the machine-manager jobs that CHANGE the machine: self-recovery (`core/mmrecover.py`), deletions
//! (`core/mmdelete.py`), the memory drill (`core/mmdrill.py`), the guarded cache trim (`bin/cachetrim.py`) and the
//! per-user systemd units (`core/mmsystemd.py`).
//!
//! Every job takes its outside world as an [`outside::Outside`] (the process list, commands, signals, the
//! platform's paths), so tests run on temporary folders with fakes. [`outside::System`] is the real one.
//! Where the Python lets an exception go up, the Rust function returns [`error::JobError`] (its class and text);
//! where the Python catches it, the Rust code matches the error in the same place.
#![forbid(unsafe_code)]

pub mod cachetrim;
pub mod clear_at;
pub mod delete;
pub mod drill;
pub mod error;
pub mod fnmatch;
pub mod held;
pub mod hygiene;
pub mod outside;
pub mod pathx;
pub mod ping;
pub mod recover;
pub mod service;
pub mod systemd;

pub use error::{JobError, error_text};
pub use outside::{Outside, Proc, SYSTEM, Sig, System};

use mm_base::{MmError, Settings};
use serde_json::Value;

/// The vector functions of this crate: none (the decisions these jobs use, delete_guard, crash_loop, drill_stop,
/// resume_targets and reboot_check, are mm-decide's vectors). Always None.
pub fn vector(_function: &str, _input: &Value, _s: &Settings) -> Option<Result<Value, MmError>> {
    None
}
