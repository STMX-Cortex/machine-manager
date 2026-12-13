// SPDX-License-Identifier: Apache-2.0
//! `core/mmstorage_collect.py`: explicit storage collection on the actual host, independent of `MM_PLATFORM`
//! test overrides.

use serde_json::Value;

use crate::fail::Res;

/// `collect(machine_id, include, exclude, timeout_s)`: the macOS collector on macOS, else the Linux one.
pub fn collect(
    machine_id: &str,
    include: &[String],
    exclude: &[String],
    timeout_s: f64,
) -> Res<Value> {
    if crate::common::host_platform() == "darwin" {
        crate::darwin::collect(machine_id, include, exclude, timeout_s)
    } else {
        crate::linux::collect(machine_id, include, exclude, timeout_s)
    }
}

/// The worker entry of `mm __storage-worker <module> <args>`: `linux`, `darwin` or `io`; `None` for an unknown
/// module. The binary prints the line (if any) and exits with the code.
pub fn worker_main(module: &str, args: &[String]) -> Option<(i32, Option<String>)> {
    Some(match module {
        "linux" => crate::linux::worker_main(args),
        "darwin" => crate::darwin::worker_main(args),
        "io" => crate::io_collect::worker_main(args),
        _ => return None,
    })
}
