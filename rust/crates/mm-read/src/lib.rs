// SPDX-License-Identifier: Apache-2.0
//! mm-read: machine-manager readings (`core/mmread.py`). Fast readings come from the platform backend
//! ([`mm_plat::Plat`]; [`plat`] is the chosen one); the slower ones run one command each with a time limit
//! ([`run`], [`run_bounded`]). Every parser takes text, so tests feed fake inputs. A reading the platform
//! cannot take is `None`.
//!
//! Functions that run commands take a [`Runner`], and functions that read the platform take a `&dyn Plat`, where
//! the Python tests patch `mmread.run` and `mmread.plat`. [`SystemRunner`] and [`plat`] are the real ones.
#![forbid(unsafe_code)]

use mm_base::MmError;
use mm_base::settings::Settings;
use serde_json::Value;

mod files;
mod parse;
pub mod plist;
mod procs;
mod readings;
mod run;
mod transport;
pub mod user_yield;

pub use files::{
    FILE_READ_MAX, NOT_A_FILE, OpenError, Tail, UNREADABLE, flock_held, last_line, open_regular,
    read_regular,
};
pub use parse::{
    Proc, parse_df_free_gb, parse_kernel_line, parse_loadavg, parse_memory_pressure, parse_pmset,
    parse_ps, parse_swapusage, parse_vm_stat,
};
pub use procs::{
    LiveSpec, basename, descendants, file_writers, live_named, pid_alive, proc_cwd, read_ps,
};
pub use readings::{
    CHECK_KEYS, check_limit, check_readings, command_readings, command_sample, compare_readings,
    cpu_pct, disk_free_gb, disk_total_gb, memory_sample, sys_pct,
};
pub use run::{
    Bounded, Captured, kill_children, run, run_bounded, run_capture, run_capture_env, run_overlay,
};
pub use transport::{transport_probe, transport_probe_one, transport_probe_with};
pub use user_yield::{
    BoundedRunner, DRM_ROOT, DRM_STATUS_MAX_BYTES, DrmMonitors, IOREG_DEPTH_MAX, IOREG_MAX_BYTES,
    IOREG_NODES_MAX, IOREG_PATHS, LINUX_COMM_BYTES, LOGINCTL_MAX_BYTES, LOGINCTL_PATHS,
    LinuxPersons, MAX_SESSIONS, MacConsoleInfo, MacIdleProbe, SessionInfo, check_manual_flags,
    first_fixed_program, is_active_person_bytes, match_yield_proc_names, match_yield_procs,
    parse_loginctl_sessions, parse_loginctl_show_checked, parse_mac_console_plist,
    parse_mac_hid_idle_plist, probe_linux_persons, probe_linux_persons_with_paths,
    probe_linux_sessions_bytes, probe_linux_sessions_bytes_with_paths, probe_mac_idle,
    probe_mac_idle_with_paths, read_drm_monitor_states, read_drm_monitors, split_name_list,
};

/// `mmread.plat`: the platform backend of `MM_PLATFORM` / this system.
pub fn plat() -> &'static dyn mm_plat::Plat {
    mm_plat::backend()
}

/// Runs one command with a time limit: `mmread.run(argv, timeout)` -> (return code, stdout text).
pub trait Runner {
    /// (return code, stdout); `(None, "")` when the command cannot run or times out.
    fn run(&self, argv: &[String], timeout: f64) -> (Option<i32>, String);
}

/// The real [`run`], with the inherited environment.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&self, argv: &[String], timeout: f64) -> (Option<i32>, String) {
        run::run(argv, timeout, None)
    }
}

/// A finite float as a JSON number, else null.
pub(crate) fn num(v: f64) -> Value {
    serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number)
}

/// An optional float as a JSON number or null.
pub(crate) fn opt_num(v: Option<f64>) -> Value {
    v.map_or(Value::Null, num)
}

fn input_error(function: &str, what: &str) -> MmError {
    MmError::new(
        "E_VECTOR",
        format!("{function}: {what}"),
        "give the input as tests/vector_functions.py does",
    )
}

/// The vector functions of this crate (`tests/vector_functions.py`): `parse_kernel_line` ({"line"}) and
/// `compare_readings` ({"fast", "cmd"}). `None` for another function.
pub fn vector(function: &str, input: &Value, _s: &Settings) -> Option<Result<Value, MmError>> {
    match function {
        "parse_kernel_line" => Some(match input.get("line") {
            Some(Value::String(line)) => Ok(parse_kernel_line(line).unwrap_or(Value::Null)),
            _ => Err(input_error(function, "line is missing or not a string")),
        }),
        "compare_readings" => Some(match (input.get("fast"), input.get("cmd")) {
            (Some(Value::Object(fast)), Some(Value::Object(cmd))) => Ok(Value::from(
                compare_readings(fast, cmd)
                    .into_iter()
                    .map(Value::from)
                    .collect::<Vec<_>>(),
            )),
            _ => Err(input_error(function, "fast and cmd must be objects")),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vectors(function: &str) -> Vec<(String, Value)> {
        let dir = format!("{}/../../../vectors/{function}", env!("CARGO_MANIFEST_DIR"));
        let mut out = Vec::new();
        for e in std::fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_some_and(|x| x == "json") {
                let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
                out.push((p.display().to_string(), v));
            }
        }
        assert!(!out.is_empty(), "{dir}");
        out
    }

    #[test]
    fn every_vector_passes() {
        let s = Settings::from_flat(serde_json::Map::new())
            .unwrap_or_else(|_| panic!("empty settings"));
        let mut n = 0;
        for f in ["parse_kernel_line", "compare_readings"] {
            for (name, v) in vectors(f) {
                let got = vector(f, &v["input"], &s).unwrap().unwrap();
                assert_eq!(got, v["expected"], "{name}");
                n += 1;
            }
        }
        assert_eq!(n, 6);
        assert!(vector("mask", &Value::Null, &s).is_none());
        assert!(
            vector("compare_readings", &Value::Null, &s)
                .unwrap()
                .is_err()
        );
    }

    #[test]
    fn system_runner_runs() {
        assert_eq!(
            SystemRunner.run(&["/bin/echo".into(), "hi".into()], 10.0),
            (Some(0), "hi\n".into())
        );
        assert!(matches!(plat().name(), "darwin" | "linux"));
    }
}
