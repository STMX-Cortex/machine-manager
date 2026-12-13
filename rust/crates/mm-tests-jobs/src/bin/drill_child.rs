// SPDX-License-Identifier: Apache-2.0
//! The drill's memory holder for the tests: `mm_jobs::drill::child_main` on stdin and stdout (the mm binary's
//! drill child verb runs the same function). Started by the adapter's `drill_real_child`.
#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    match mm_jobs::drill::child_main(stdin.lock(), stdout.lock()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}", mm_jobs::error_text(&e));
            std::process::ExitCode::from(1)
        }
    }
}
