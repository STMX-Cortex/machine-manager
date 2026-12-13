// SPDX-License-Identifier: Apache-2.0
//! bin/cachetrim.py for the tests: `mm_jobs::cachetrim::main` with the real outside world, stdout, stderr, sleep and
//! clock. Started by the adapter's `cachetrim_via_queue` as an exclusive call of the fixture queue.
#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    let mut sleep = |s: f64| std::thread::sleep(std::time::Duration::from_secs_f64(s.max(0.0)));
    let mut now = mm_base::time::now;
    let mut io = mm_jobs::cachetrim::TrimIo {
        stdout: &mut stdout,
        stderr: &mut stderr,
        sleep: &mut sleep,
        now: &mut now,
    };
    let rc = mm_jobs::cachetrim::main(&argv, &mm_jobs::SYSTEM, &mut io);
    std::process::ExitCode::from(u8::try_from(rc).unwrap_or(2))
}
