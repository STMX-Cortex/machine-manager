// SPDX-License-Identifier: Apache-2.0
//! mm-decide: the pure decisions of machine-manager (core/mmdecide.py and core/mmreplay.py; PORT.md, group C1).
//!
//! Readings and context in, decisions out: no file, process, clock or network access (the time comes in as `now`).
//! The same inputs give the same outputs, and the same texts, as the Python. An input that would make the Python
//! raise (a missing key, a wrong type in arithmetic) is an `MmError` here (code `E_INPUT`).
//!
//! Inputs with fixed keys are typed structs, each with a `from_value`/`from_map` that keeps the Python's `.get()`
//! tolerance. Dicts that the caller stores and passes back (the slot controller state, an alert entry, the counts)
//! and the free-form resource records stay `serde_json::Map`/`Value`, so their keys and their order are kept.
#![forbid(unsafe_code)]

mod alerts;
mod capacity;
mod guard;
mod helpers;
pub mod hygiene;
pub mod num;
mod place;
pub mod pyfmt;
mod recover;
mod replay;
mod resources;
mod schedule;
mod slots;
mod state;
mod transport;
pub mod user_yield;
mod vector;

pub use mm_base::{LEVELS, MmError, Settings, py};

pub use alerts::{
    Absent, Condition, Raised, alert_absent, alert_absent_at, alert_raise, alert_raise_at,
    level_rank, repeat_s,
};
pub use capacity::{
    CAPACITY_RAM_SLOTS_MAX, CAPACITY_REASON_CHARS, CAPACITY_REASONS_MAX, CAPACITY_SCHEMA_VERSION,
    CapacityConfig, CapacityInput, capacity_block, capacity_entry, capacity_entry_with,
    capacity_host, capacity_line, platform_tag, platform_tag_for,
};
pub use guard::{GuardDecision, GuardFacts, delete_guard};
pub use helpers::{CountInput, DrillInput, count_state, disk_rate, drill_stop, reason_kind};
pub use hygiene::{
    REFUSAL_ORDER, cache_bloat, cache_bloat_value, reclaim_refusal, worktree_stale,
    worktree_stale_at,
};
pub use num::PyNum;
pub use place::{
    Call, EXIT, GUARD_SKIP, PlaceAnswer, PlaceContext, PlaceMachine, PlaceRequest, Pool, PoolGuard,
    Queue, RemoteMachine, exit_code, expected_wait, expected_wait_at, place, place_fleet,
};
pub use recover::{
    CrashLoop, Reboot, SAMPLE_KEYS, SelfCheck, SelfInput, SelfState, crash_loop, py_eq,
    reboot_check, resume_targets, sample_problems, self_check,
};
pub use replay::{Evaluate, ReplayRow, ReplaySample, replay, replay_vector};
pub use resources::{
    FIXED, RECORDS_MAX, STATES, VALUES_MAX, cap_records, is_value_key, is_word, machine_resource,
    queue_idle, ready_free, ready_since, resource_row, status_fresh,
};
pub use schedule::{
    GITHUB_STALE_MINUTES_MAX, TimingContext, UNDER_TICK, status_gap_s, timing_warnings,
};
pub use slots::{
    SLOT_NULLABLE, SLOT_STAMPS, STAMP_FUTURE_S, SlotDecision, SlotInput, SlotOutcome,
    USER_YIELD_DOWN_HOLD_KEY, free_pct_of, raise_hold, slot_decide, slot_decide_at,
    slot_decide_value, slot_decide_value_at, slot_mark, slot_pin, slot_state_clean, stamp_ok,
};
pub use state::{Classified, Sample, classify, linux_sample};
pub use transport::{
    LinkState, PeerState, TRANSPORT_SCHEMA_VERSION, TransportConfig, TransportPeer,
    transport_apply, transport_block, transport_lines, transport_peer_entry, transport_step,
    transport_sync,
};
pub use user_yield::{
    LAST_ACTIVE_KEY, MacIdleFacts, UserYieldDecision, UserYieldInput, YieldState,
    user_yield_decide, user_yield_off_status, user_yield_state_valid,
};
pub use vector::{VECTOR_FUNCTIONS, vector};

/// `mmdecide.FAR_PAST`: the time of a thing that never happened.
pub const FAR_PAST: f64 = -1e18;
