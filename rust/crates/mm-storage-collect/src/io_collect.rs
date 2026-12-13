// SPDX-License-Identifier: Apache-2.0
//! `core/mmstorage_io_collect.py`: opt-in two-sample I/O collection. Bounded workers, no cache or service changes.

use mm_storage::num::Num;
use serde_json::{Value, json};

use crate::common;
use crate::fail::{Fail, Res};
use crate::run::Bounded;

/// The time limit of one sample worker.
pub const SAMPLE_TIMEOUT: f64 = 2.0;
/// The most bytes of one sample worker's output.
pub const WORK_BYTES: usize = 2 << 20;

/// What `collect` reads from its host, so that tests can replace it (the Python tests patch `snapshot`,
/// `time.sleep` and `sys.platform`).
pub trait IoEnv {
    /// Python `sys.platform`.
    fn platform(&self) -> &str;
    /// `time.time()`.
    fn time(&mut self) -> f64;
    /// `time.sleep(seconds)`.
    fn sleep(&mut self, seconds: f64);
    /// `snapshot()`: one bounded sample worker; `(doc, None)` or `(None, reason)`.
    fn snapshot(&mut self) -> (Option<Value>, Option<&'static str>);
}

/// `snapshot()`'s reading of one finished worker run.
pub fn interpret(run: &Bounded) -> (Option<Value>, Option<&'static str>) {
    if let Some(reason) = run.reason() {
        return (None, Some(reason));
    }
    if run.rc != Some(0) {
        return (None, Some("read_failed"));
    }
    let Ok(doc) = common::strict_json(&run.out) else {
        return (None, Some("invalid_data"));
    };
    if let Some(e) = common::worker_error(&doc) {
        return (None, Some(e));
    }
    if !mm_storage::io::snapshot_valid(&doc) {
        return (None, Some("invalid_data"));
    }
    (Some(doc), None)
}

/// The real host: sample workers of `worker` (`common::worker_argv("io")` in the mm binary).
#[derive(Debug, Clone)]
pub struct HostIo {
    /// The worker argv prefix.
    pub worker: Vec<String>,
}

impl IoEnv for HostIo {
    fn platform(&self) -> &str {
        common::host_platform()
    }

    fn time(&mut self) -> f64 {
        common::wall_time()
    }

    fn sleep(&mut self, seconds: f64) {
        std::thread::sleep(std::time::Duration::from_secs_f64(seconds.clamp(0.0, 30.0)));
    }

    fn snapshot(&mut self) -> (Option<Value>, Option<&'static str>) {
        interpret(&common::run_worker(
            &self.worker,
            "--sample",
            None,
            SAMPLE_TIMEOUT,
            WORK_BYTES,
        ))
    }
}

fn seconds(n: Num) -> f64 {
    match n {
        #[allow(clippy::cast_precision_loss)] // the range check bounds it to 0.1..=30
        Num::Int(i) => i as f64,
        Num::Float(f) => f,
    }
}

/// `collect(machine_id, interval_s)` on this host, with workers of this executable.
pub fn collect(machine_id: &str, interval_s: Num) -> Res<Value> {
    let mut env = HostIo {
        worker: common::worker_argv("io")?,
    };
    collect_with(&mut env, machine_id, interval_s)
}

/// `collect(...)` with a replaceable host. `Err` for invalid arguments (Python `ValueError`).
pub fn collect_with(env: &mut dyn IoEnv, machine_id: &str, interval_s: Num) -> Res<Value> {
    use mm_storage::io::{REQUESTED_MAX, REQUESTED_MIN};
    if !mm_storage::io::safe(machine_id, 120)
        || !mm_storage::num::in_range(interval_s, REQUESTED_MIN, REQUESTED_MAX)
    {
        return Err(Fail::Invalid("invalid I/O collection arguments"));
    }
    let platform = env.platform();
    if platform != "linux" && platform != "darwin" {
        let now = env.time();
        return Ok(mm_storage::io::envelope(
            machine_id,
            Num::Float(now),
            interval_s,
            Some("unsupported"),
        ));
    }
    let (before, failure) = env.snapshot();
    env.sleep(seconds(interval_s)); // explicit CLI wait; never called by the supervisor
    let (after, error) = env.snapshot();
    let after = match (after, error) {
        (_, Some(e)) => {
            let now = env.time();
            return Ok(mm_storage::io::envelope(
                machine_id,
                Num::Float(now),
                interval_s,
                Some(e),
            ));
        }
        (Some(a), None) => a,
        (None, None) => return Err(Fail::Invalid("invalid I/O observation inputs")),
    };
    mm_storage::io::observation(machine_id, before.as_ref(), &after, interval_s, failure)
        .map_err(|e| Fail::Invalid(e.0))
}

/// The worker process (`python -I mmstorage_io_collect.py --sample`): the exit code and the one output line.
pub fn worker_main(args: &[String]) -> (i32, Option<String>) {
    if !matches!(args, [mode] if mode == "--sample") {
        return (2, None);
    }
    let result = match common::host_platform() {
        "linux" => crate::io_linux::sample(),
        "darwin" => crate::io_darwin::sample(),
        _ => Err(Fail::from(rustix::io::Errno::NOSYS)), // NotImplementedError: unsupported
    }
    .and_then(|r| {
        if mm_storage::io::snapshot_valid(&r) {
            Ok(r)
        } else {
            Err(Fail::Invalid("invalid I/O snapshot"))
        }
    });
    let value = result.unwrap_or_else(|e| json!({"error": e.reason()}));
    (0, Some(common::worker_line(&value)))
}
