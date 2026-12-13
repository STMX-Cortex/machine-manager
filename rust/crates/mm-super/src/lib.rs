// SPDX-License-Identifier: Apache-2.0
//! mm-super: the machine-manager supervisor loop (`core/mmsuper.py`) and the watchdog check (`core/mmwatch.py`).
//!
//! Reliability is the reason for this crate: one bad tick, one failed slow job or one stuck child never ends or
//! hangs the loop. A tick error is a value (`MmError`) or a caught panic; the loop logs it and goes on, as the
//! Python catches `Exception`. A slow job runs in a [`worker::Worker`] thread, its panic caught at the job boundary.
//!
//! Everything outside mm-base, mm-decide and mm-alerts is reached through the traits in [`deps`] (the test seams):
//! [`deps::RealHost`] is mm-read/mm-plat; recovery, deletes, the adapters and the service manager come with their
//! crates (C8, C9).
#![forbid(unsafe_code)]

pub mod ctlfile;
pub mod deps;
pub mod files;
pub mod jobs;
pub mod kernel;
pub mod pauser;
pub mod pure;
pub mod ready;
pub mod run;
pub mod supervisor;
pub mod trim;
pub mod user_yield;
pub mod watch;
pub mod worker;

pub use deps::{
    Adapters, DeleteCtx, DeletePass, Deletes, DeliveryAdapter, Deps, Host, HygieneJob, Obj,
    PoolAdapter, Proc, QueueAdapter, RealAdapters, RealDeletes, RealDelivery, RealHost, RealPool,
    RealQueue, RealRecovery, RealService, Recovery, Service, StartNote, TailFile, this_exe,
};
pub use kernel::{KERNEL_PREDICATE, KernelStop, KernelStream};
pub use pauser::{PauseResult, Pauser};
pub use pure::{
    CAP_HOLD_PREFIXES, CAP_READINGS, FACT_KEYS, cap_holds, critical, list_part, machine_facts,
    memory_readings_present, pause_readings_present, tick_wait_s,
};
pub use run::{ExitFn, RunOptions, run_loop, run_loop_with};
pub use supervisor::{BootFn, Cache, Clock, CtlBad, ModeFlags, Options, Sampler, Supervisor};
#[doc(hidden)]
pub use supervisor::{FailWriteFn, GhSeam, ReadyOpenFn, Seams, SlotDecideFn, UserYieldProbeFn};
pub use trim::Trim;
pub use worker::Worker;

/// Failed ticks in a row that raise SUPERVISOR_ERROR.
pub const TICK_ERRORS_ALERT: i64 = 3;
/// The repeat settings of an alert store without valid settings.
pub const FALLBACK_REPEAT: [(&str, i64); 3] = [
    ("repeat.action_minutes", 30),
    ("repeat.attention_hours", 3),
    ("repeat.clear_after_minutes", 5),
];
/// A self-check restart: the service manager starts the supervisor again.
pub const EXIT_RESTART: i32 = 75;
/// Without settings: seconds from a SIGTERM to the forced end.
pub const STOP_DEADLINE_S: f64 = 8.0;
/// How long MAC_REBOOTED is held.
pub const HELD_REBOOT_S: f64 = 3600.0;
/// How long SELF_RESTART, SELF_CHECK, PAUSE_MAX and SLOT_STATE are held.
pub const HELD_SELF_S: f64 = 1800.0;
/// Every READY_WORK_STALE key (mm-alerts `ready_work`).
pub const READY_KEY_PREFIX: &str = "READY_STALE:";
