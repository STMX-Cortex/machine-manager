// SPDX-License-Identifier: Apache-2.0
//! The port's `mm` command for the CLI cases of mm-tests-parity: the same entry point as `crates/mm/src/main.rs`.
#![forbid(unsafe_code)]

fn main() {
    let argv: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    std::process::exit(mm::main_os(&argv));
}
