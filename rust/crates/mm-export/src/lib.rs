// SPDX-License-Identifier: Apache-2.0
//! mm-export: metrics, monitoring HTTP, Tailscale transport and fleet collection (PORT.md, group C12).
//!
//! Ports of `core/mmprometheus.py` ([`prometheus`]), `core/mmprometheus_storage.py` ([`prometheus_storage`]),
//! `core/mmserve.py` ([`serve`]), `core/mmtailscale.py` ([`tailscale`]), `core/mmfleet.py` ([`fleet`]) and
//! `core/mmstorage_fleet.py` ([`storage_fleet`]). Contracts: METRICS.md, MONITORING.md, TAILSCALE.md, STORAGE.md.
//!
//! File readers take the data folder as an argument (the binary passes `mm_base::paths::data_dir()`), so that tests
//! use their own folders. Network work happens only in the fetch workers ([`fleet::worker_main`],
//! [`storage_fleet::worker_main`]), which the binary runs as a hidden verb in a child process; the server listens on
//! loopback only. No function here starts ssh except [`tailscale::run`].
#![forbid(unsafe_code)]

pub mod fleet;
pub mod http;
pub mod json;
pub mod prometheus;
pub mod prometheus_storage;
pub mod schema;
pub mod serve;
pub mod storage_fleet;
pub mod tailscale;
pub mod url;

/// `mmfleet.ID.fullmatch(text)`: `[A-Za-z0-9][A-Za-z0-9_.-]{0,79}`.
pub fn ident_ok(text: &str) -> bool {
    let b = text.as_bytes();
    match b.split_first() {
        Some((first, rest)) => {
            first.is_ascii_alphanumeric()
                && rest.len() <= 79
                && rest
                    .iter()
                    .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(c))
        }
        None => false,
    }
}
