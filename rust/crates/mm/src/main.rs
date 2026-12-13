// SPDX-License-Identifier: Apache-2.0
//! `mm`: the machine-manager command (bin/mm). Run `mm help` for the verbs.
#![forbid(unsafe_code)]

fn main() {
    let argv: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    std::process::exit(mm::main_os(&argv));
}
