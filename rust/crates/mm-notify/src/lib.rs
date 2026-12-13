// SPDX-License-Identifier: Apache-2.0
//! Phone notifications (`mm notify`, NOTIFY.md): the port of `core/mmnotify.py` (the `[notify]` profile section,
//! grants and keys, state.json, the outbox, the mm alert feed, the limits and the sent log) and
//! `core/mmnotify_send.py` (the secret file, the URL rules, the request builder and one HTTP delivery).
//!
//! Off unless the profile's `[notify]` has `enabled = true`. Only the `mm notify` verbs call this crate; the
//! supervisor, the watchdog and the hook never do. Delivery is one-way: nothing a service returns triggers any
//! action. State lives in `<data>/notify/` (mode 0700, files 0600); `notify.lock` is never held during a delivery.
//!
//! Module map (Python name -> Rust):
//! - `mmnotify.config`, `check_line`, `section` -> [`config`]
//! - `mmnotify_send.validate_url`, `check_url` -> [`url`]
//! - `mmnotify_send.read_secret` -> [`secret`]
//! - `mmnotify_send.render` -> [`render`]
//! - `mmnotify_send.deliver` -> [`deliver`]
//! - state.json, the locks and sent.jsonl -> [`state`]
//! - `grant`, `revoke`, `list_grants`, `find_grant` -> [`grants`]
//! - `send`, `test`, `run`, `status`, `one_line`, `alert_sequence` -> [`notify`]
//!
//! Wall time comes only from `mm_base::time::now()` (it holds the test clock hook).
#![forbid(unsafe_code)]

pub mod config;
pub mod deliver;
pub mod grants;
mod http;
pub mod notify;
pub mod render;
pub mod secret;
pub mod state;
mod tls;
pub mod url;

use mm_base::{MmError, Settings};
use serde_json::Value;

pub use config::{Config, check_line, config, section};
pub use deliver::{DeliverResult, deliver};
pub use grants::{check_name, find_grant, grant, key_path, list_grants, read_grants, revoke};
pub use notify::{RunOutcome, alert_sequence, one_line, run, send, status, test};
pub use render::{Msg, Request, render};
pub use secret::read_secret;
pub use url::{check_url, is_loopback, validate_url};

/// The folder of the notify state inside the data folder.
pub const DIR: &str = "notify";
/// Message levels, lowest first (their order is the rank).
pub const MSG_LEVELS: [&str; 3] = ["quiet", "normal", "ring"];
/// mm alert levels.
pub const ALERT_LEVELS: [&str; 3] = ["INFO", "ATTENTION", "ACTION"];
pub const SERVICES: [&str; 2] = ["ntfy", "pushover"];
pub const PUSHOVER_URL: &str = "https://api.pushover.net/1/messages.json";
/// Sender names reserved for machine-manager's own alerts.
pub const RESERVED_NAMES: [&str; 1] = ["mm"];
pub const TITLE_MAX: usize = 100;
pub const TEXT_MAX: usize = 1000;
pub const SENDER_MAX: usize = 40;
pub const TAGS_MAX: usize = 4;
pub const GRANT_DEFAULT_LEVEL: &str = "normal";
pub const GRANT_DEFAULT_PER_HOUR: i64 = 5;
/// The range of a grant's `per_hour`.
pub const GRANT_PER_HOUR: (i64, i64) = (1, 60);
pub const GRANTS_MAX: usize = 100;
/// The duplicate window of agent messages, in seconds.
pub const DUPLICATE_S: f64 = 600.0;
pub const HOUR_S: f64 = 3600.0;
/// At most this many deliveries per run (retries first).
pub const RUN_DELIVERIES: usize = 20;
/// No new delivery of a run starts after this many seconds (the service template allows 300 s).
pub const RUN_DEADLINE_S: f64 = 240.0;
pub const BACKOFF_FIRST_S: i64 = 30;
pub const BACKOFF_MAX_S: i64 = 900;
pub const OUTBOX_MAX: usize = 100;
pub const OUTBOX_KEEP_S: f64 = 3600.0;
/// Over this size sent.jsonl first moves to sent.jsonl.1.
pub const SENT_MAX_BYTES: u64 = 1 << 20;
/// The largest JSON state file read (state.json, grants.json).
pub const STATE_MAX_BYTES: usize = 4 << 20;
/// The largest agent key file read.
pub const KEY_FILE_MAX: usize = 256;
/// Capacity of the duplicate memory (agent messages, all senders).
pub const RECENT_MAX: usize = 2000;
/// Capacity of the hour events (all senders).
pub const HOUR_MAX: usize = 10000;
/// Every integer of the state: 0 <= n <= INT_MAX.
pub const INT_MAX: i64 = 1 << 53;
/// Every time of the state: finite, abs below it.
pub const TIME_MAX: f64 = 1e12;
/// The delivery errors that are retried.
pub const RETRYABLE: [&str; 2] = ["E_NOTIFY_HTTP", "E_NOTIFY_NET"];

/// The rank of a message level (quiet 0, normal 1, ring 2), or None for another word.
pub fn rank(level: &str) -> Option<usize> {
    MSG_LEVELS.iter().position(|l| *l == level)
}

/// The vector functions of this crate: none (`vectors/` holds no notify function).
pub fn vector(_function: &str, _input: &Value, _s: &Settings) -> Option<Result<Value, MmError>> {
    None
}
