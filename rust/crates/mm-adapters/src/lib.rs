// SPDX-License-Identifier: Apache-2.0
//! mm-adapters: the machine-manager adapters (adapters/ad_queue_fifo.py, ad_ci_github.py, ad_pool_generic.py,
//! ad_pool_static.py, ad_pool_command.py, ad_deliver_claude.py) and the adapter table (core/mmadapters.py).
//!
//! Outside commands go through mm-read's `Runner` (`gh`, the banner) and `run_bounded` (the command pool); `MM_GH`,
//! `MM_GUARD`, `MM_BANNER_CMD`, `MM_RECIPIENT_FILE`, `MM_JOBS_FILE` and `MM_NOW` are the same test hooks as in the
//! Python. Nothing here pushes, dispatches or runs a placement command: those are printed.
#![forbid(unsafe_code)]

pub mod ci_github;
pub mod compat;
pub mod decimal;
pub mod deliver_claude;
pub mod exec;
pub mod hook;
pub mod pool_generic;
pub mod pytime;
pub mod pyval;
pub mod queue_fifo;
pub mod registry;
mod vector;

pub use ci_github::{BillingError, BillingFailure, GithubPool, parse_billing, pool_resources};
pub use decimal::Dec;
pub use deliver_claude::{Delivery, Usage, read_usage, usage_resources};
pub use pool_generic::{GenericKind, GenericPool};
pub use queue_fifo::{
    HistoryRow, LoadSample, Queue, QueueRead, parse_history_line, parse_load_line, read_queue,
};
pub use registry::{PoolAdapter, delivery, pool, pool_configs, pools, queue, records, settings};
pub use vector::{VECTOR_FUNCTIONS, vector};
