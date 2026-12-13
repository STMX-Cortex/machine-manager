// SPDX-License-Identifier: Apache-2.0
//! Test helper: the transport worker that mm-export's `fetch` starts (`mmfleet.py --fetch`,
//! `mmstorage_fleet.py --fetch`). Argument `fleet` or `storage`; the request is on stdin, the bytes go to stdout;
//! any error is exit status 1 with no output. The `mm` binary's own worker verb comes with C11.
#![forbid(unsafe_code)]

use std::io::{Read, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut request = Vec::new();
    if std::io::stdin()
        .take(1 << 16)
        .read_to_end(&mut request)
        .is_err()
    {
        return ExitCode::from(1);
    }
    let out = match std::env::args().nth(1).as_deref() {
        Some("fleet") => mm_export::fleet::worker_main(&request),
        Some("storage") => mm_export::storage_fleet::worker_main(&request),
        _ => return ExitCode::from(2),
    };
    match out {
        Ok(bytes) if std::io::stdout().write_all(&bytes).is_ok() => ExitCode::SUCCESS,
        _ => ExitCode::from(1),
    }
}
