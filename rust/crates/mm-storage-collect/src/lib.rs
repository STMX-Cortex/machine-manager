// SPDX-License-Identifier: Apache-2.0
//! mm-storage-collect: the Mac and Linux storage collectors (PORT.md, work group C6).
//!
//! Ports `core/mmstorage_darwin.py`, `core/mmstorage_linux.py`, `core/mmstorage_io_darwin.py`,
//! `core/mmstorage_io_linux.py`, `core/mmstorage_collect.py` and `core/mmstorage_io_collect.py`.
//! The macOS system calls come only from `mm-sys`; this crate has no unsafe code.
#![forbid(unsafe_code)]

pub mod collect;
pub mod common;
pub mod darwin;
pub mod fail;
pub mod io_collect;
pub mod io_darwin;
pub mod io_linux;
pub mod linux;
pub mod model;
pub mod plist;
pub mod run;

use serde_json::Value;

pub use fail::{Fail, Res};

/// The vector functions of this crate (`tests/vector_functions.py`): `None` = not this crate's function.
pub fn vector_value(function: &str, input: &Value) -> Option<Res<Value>> {
    Some(match function {
        "storage_linux_stat" => io_linux::vector_stat(input),
        "storage_mac_ioreg" => io_darwin::parse_ioreg(input),
        "storage_mac_disks" => darwin::parse_disks(input).map(|d| d.to_value()),
        "storage_mac_apfs" => darwin::parse_apfs(input).map(|a| a.to_value()),
        "storage_linux_mounts" => linux::vector_mounts(input),
        _ => return None,
    })
}

/// The vector functions in the port's common form (PORT.md, Tests). A Python exception is an `E_STORAGE` error
/// whose text names the Python exception class (`Cut`, `ValueError`, `OSError`) and message.
pub fn vector(
    function: &str,
    input: &Value,
    _s: &mm_base::settings::Settings,
) -> Option<Result<Value, mm_base::MmError>> {
    vector_value(function, input).map(|r| r.map_err(|e| e.to_mm_error()))
}
