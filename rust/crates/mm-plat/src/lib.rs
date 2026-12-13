// SPDX-License-Identifier: Apache-2.0
//! mm-plat: the platform choice and its backends (`core/mmplat.py`, `mmplat_darwin.py`, `mmplat_linux.py`).
//!
//! `PLATFORM` is "darwin" (macOS with launchd) or "linux" (Linux with /proc readings and per-user systemd
//! services). `MM_PLATFORM` ("darwin" or "linux") replaces the choice, so the Linux path runs on a Mac. Both
//! backends carry the same names ([`Plat`]); a reading that cannot be taken is `None`, and a command the platform
//! lacks is `None`. The Linux backend is not cfg-gated: it reads `/proc` and `/sys` under a root path
//! ([`Linux::with_root`]) so tests feed fixture files. Only `mm-sys` holds foreign calls.
#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::OnceLock;

use serde_json::{Map, Value};

mod darwin;
mod linux;
mod posixpath;
mod pytext;

pub use darwin::{Darwin, SysctlReader};
pub use linux::{
    Linux, MemInfo, parse_cmdline, parse_cpuinfo_model, parse_meminfo, parse_meminfo_total_mb,
    parse_memory, parse_proc_start, parse_proc_stat_btime, parse_proc_stat_cpu, parse_psi,
};
pub use pytext::splitlines;

/// `mmplat.NAMES`.
pub const NAMES: [&str; 2] = ["darwin", "linux"];

/// A platform name of `NAMES`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// macOS with launchd.
    Darwin,
    /// Linux with /proc and per-user systemd services (also any other system).
    Linux,
}

impl Platform {
    /// "darwin" or "linux".
    pub fn name(self) -> &'static str {
        match self {
            Platform::Darwin => "darwin",
            Platform::Linux => "linux",
        }
    }
}

/// This program's `sys.platform` choice: "darwin" on macOS, else "linux" (the only other value that matters).
pub fn host_system() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else {
        std::env::consts::OS
    }
}

/// `mmplat.choose(env, system)`, pure: an `MM_PLATFORM` value in `NAMES` wins (another value is ignored), else
/// "darwin" for the system "darwin", else "linux". `None` reads the environment / this host.
pub fn choose(env: Option<&str>, system: Option<&str>) -> Platform {
    let from_env;
    let v = match env {
        Some(v) => v,
        None => {
            from_env = std::env::var("MM_PLATFORM").unwrap_or_default();
            from_env.as_str()
        }
    };
    match v {
        "darwin" => return Platform::Darwin,
        "linux" => return Platform::Linux,
        _ => {}
    }
    if system.unwrap_or(host_system()) == "darwin" {
        Platform::Darwin
    } else {
        Platform::Linux
    }
}

/// `mmplat.PLATFORM`: chosen once, at the first call (Python chooses at import).
pub fn platform() -> Platform {
    static P: OnceLock<Platform> = OnceLock::new();
    *P.get_or_init(|| choose(None, None))
}

/// `mmplat.DARWIN`.
pub fn darwin() -> bool {
    platform() == Platform::Darwin
}

/// `mmplat.refusal(verb)`: both backends implement every verb, so always `None`.
pub fn refusal(_verb: &str) -> Option<String> {
    None
}

/// `mmplat.backend()`: the backend of `PLATFORM`, built once.
pub fn backend() -> &'static dyn Plat {
    backend_for(platform())
}

/// The backend of a given platform, built once per process.
pub fn backend_for(p: Platform) -> &'static dyn Plat {
    static D: OnceLock<Darwin> = OnceLock::new();
    static L: OnceLock<Linux> = OnceLock::new();
    match p {
        Platform::Darwin => D.get_or_init(Darwin::new),
        Platform::Linux => L.get_or_init(Linux::new),
    }
}

/// The machine's static facts (`machine_facts()`), in the Python dict's key order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MachineFacts {
    /// Logical CPUs.
    pub cores: Option<i64>,
    /// Performance cores (macOS `hw.perflevel0.logicalcpu`).
    pub p_cores: Option<i64>,
    /// Efficiency cores (macOS `hw.perflevel1.logicalcpu`).
    pub e_cores: Option<i64>,
    /// The CPU name.
    pub cpu_model: Option<String>,
    /// Memory size in MB (2^20 bytes).
    pub ram_mb: Option<i64>,
}

impl MachineFacts {
    /// The Python dict: `{"cores", "p_cores", "e_cores", "cpu_model", "ram_mb"}`.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("cores".into(), self.cores.map_or(Value::Null, Value::from));
        m.insert(
            "p_cores".into(),
            self.p_cores.map_or(Value::Null, Value::from),
        );
        m.insert(
            "e_cores".into(),
            self.e_cores.map_or(Value::Null, Value::from),
        );
        m.insert(
            "cpu_model".into(),
            self.cpu_model.clone().map_or(Value::Null, Value::from),
        );
        m.insert(
            "ram_mb".into(),
            self.ram_mb.map_or(Value::Null, Value::from),
        );
        Value::Object(m)
    }
}

/// A Python `OSError` (or one of its subclasses) as the caller sees it: the class, the errno, the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsError {
    /// "OSError", "ProcessLookupError", "PermissionError", "FileNotFoundError", ...
    pub class: &'static str,
    /// The errno, when the error came from the system.
    pub errno: Option<i32>,
    /// The message (`strerror` for a system error).
    pub message: String,
}

impl OsError {
    /// `OSError(message)` without an errno.
    pub fn msg(class: &'static str, message: &str) -> Self {
        OsError {
            class,
            errno: None,
            message: message.to_string(),
        }
    }

    /// From a system error: Python's errno-to-class mapping and `strerror` text.
    pub fn from_io(e: &std::io::Error) -> Self {
        let errno = e.raw_os_error();
        let class = match errno {
            Some(n) if n == rustix::io::Errno::SRCH.raw_os_error() => "ProcessLookupError",
            Some(n)
                if n == rustix::io::Errno::PERM.raw_os_error()
                    || n == rustix::io::Errno::ACCESS.raw_os_error() =>
            {
                "PermissionError"
            }
            Some(n) if n == rustix::io::Errno::NOENT.raw_os_error() => "FileNotFoundError",
            _ => "OSError",
        };
        let text = e.to_string();
        let message = match text.rfind(" (os error ") {
            Some(i) if errno.is_some() => text.get(..i).unwrap_or(&text).to_string(),
            _ => text,
        };
        OsError {
            class,
            errno,
            message,
        }
    }

    /// Python `repr(exc)`: `OSError('text')` or `ProcessLookupError(3, 'No such process')`.
    pub fn py_repr(&self) -> String {
        let q = mm_base::py::repr_str(&self.message);
        match self.errno {
            Some(n) => format!("{}({n}, {q})", self.class),
            None => format!("{}({q})", self.class),
        }
    }
}

impl std::fmt::Display for OsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.errno {
            Some(n) => write!(f, "[Errno {n}] {}", self.message),
            None => write!(f, "{}", self.message),
        }
    }
}

impl std::error::Error for OsError {}

/// Why `signal_process` refused or failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignalError {
    /// Python `ValueError("only pause and resume signals are permitted")`.
    NotPermitted,
    /// Python `OSError` or a subclass (`ProcessLookupError("process identity changed")` among them).
    Os(OsError),
}

impl std::fmt::Display for SignalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SignalError::NotPermitted => write!(f, "only pause and resume signals are permitted"),
            SignalError::Os(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for SignalError {}

/// The host's `signal.SIGSTOP`.
pub fn sigstop() -> i32 {
    rustix::process::Signal::STOP.as_raw()
}

/// The host's `signal.SIGCONT`.
pub fn sigcont() -> i32 {
    rustix::process::Signal::CONT.as_raw()
}

/// One platform backend: the readings and command paths of `mmplat_darwin` / `mmplat_linux`, same names.
pub trait Plat: Send + Sync + std::fmt::Debug {
    /// "darwin" or "linux".
    fn name(&self) -> &'static str;
    /// `sysctl_raw(name)`; always `None` on Linux.
    fn sysctl_raw(&self, name: &str) -> Option<Vec<u8>>;
    /// `sysctl_int(name)`: a 4- or 8-byte little-endian signed value; always `None` on Linux.
    fn sysctl_int(&self, name: &str) -> Option<i64>;
    /// `swapusage()`: (total_mb, used_mb).
    fn swapusage(&self) -> Option<(f64, f64)>;
    /// `vm_stats()`: the host's vm_statistics64; `None` on Linux.
    fn vm_stats(&self) -> Option<mm_sys::VmStatistics64>;
    /// `cpu_ticks()`: macOS (user, system, idle, nice); Linux (user, system, idle, nice, iowait, irq, softirq,
    /// steal). The second value is system time and the third idle on both.
    fn cpu_ticks(&self) -> Option<Vec<i64>>;
    /// `PAGE`.
    fn page(&self) -> u64;
    /// `CORES`.
    fn cores(&self) -> u64;
    /// `memory_readings()`: the memory part of one fast sample, in the Python dict's key order.
    fn memory_readings(&self) -> Map<String, Value>;
    /// `proc_argv(pid)`: the exact argument words (bytes kept as they are; Python decodes them with
    /// surrogateescape, which keeps the bytes too), or `None`.
    fn proc_argv(&self, pid: i64) -> Option<Vec<OsString>>;
    /// `boot_time()`: epoch seconds, or `None`.
    fn boot_time(&self) -> Option<f64>;
    /// `machine_facts()`.
    fn machine_facts(&self) -> MachineFacts;

    /// `PS_ARGV`.
    fn ps_argv(&self) -> Option<Vec<String>>;
    /// `PS_ARGS_ARGV`.
    fn ps_args_argv(&self) -> Option<Vec<String>>;
    /// `ps_lstart_argv(pid)`.
    fn ps_lstart_argv(&self, pid: i64) -> Option<Vec<String>>;
    /// `LSOF`.
    fn lsof(&self) -> Option<String>;
    /// `DATA_VOLUME`.
    fn data_volume(&self) -> &'static str;
    /// `COMMAND_READINGS`.
    fn command_readings(&self) -> bool;
    /// `KERNEL_LOG`.
    fn kernel_log(&self) -> Option<&'static str>;
    /// `PMSET`.
    fn pmset(&self) -> Option<&'static str>;
    /// `PANIC_DIR`.
    fn panic_dir(&self) -> Option<&'static str>;
    /// `USER_TEMP_ARGV`.
    fn user_temp_argv(&self) -> Option<Vec<String>>;
    /// `SERVICE`: "launchd" or "systemd".
    fn service(&self) -> &'static str;
    /// `EVIDENCE_ARGVS`.
    fn evidence_argvs(&self) -> Vec<Vec<String>>;
    /// `banner_argv(text)`.
    fn banner_argv(&self, text: &str) -> Option<Vec<String>>;

    /// `proc_start(pid)` (Linux only; callers check `service() == "systemd"`): "linux:<boot id>:<start ticks>".
    fn proc_start(&self, _pid: i64) -> Option<String> {
        None
    }
    /// `proc_parent(pid)` (Linux only).
    fn proc_parent(&self, _pid: i64) -> Option<i64> {
        None
    }
    /// `proc_exe(pid)` (Linux only): the `/proc/<pid>/exe` link text.
    fn proc_exe(&self, _pid: i64) -> Option<PathBuf> {
        None
    }
    /// `proc_interpreter(pid, expected)` (Linux only): the process's executable is the file `expected`.
    fn proc_interpreter(&self, _pid: i64, _expected: &std::path::Path) -> bool {
        false
    }
    /// `signal_process(pid, expected, sig)` (Linux only): pause or resume through a pidfd, after checking the
    /// birth identity. The macOS backend has no such function (mmrecover signals there).
    fn signal_process(&self, _pid: i64, _expected: &str, _sig: i32) -> Result<(), SignalError> {
        Err(SignalError::Os(OsError::msg(
            "OSError",
            "signal_process is a Linux backend function",
        )))
    }
}

/// A finite float as a JSON number, else null (serde_json holds no NaN or infinity).
pub(crate) fn num(v: f64) -> Value {
    serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number)
}

/// An optional float as a JSON number or null.
pub(crate) fn opt_num(v: Option<f64>) -> Value {
    v.map_or(Value::Null, num)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choose_rules() {
        assert_eq!(choose(Some("linux"), Some("darwin")), Platform::Linux);
        assert_eq!(choose(Some("darwin"), Some("linux")), Platform::Darwin);
        assert_eq!(choose(Some(""), Some("darwin")), Platform::Darwin);
        assert_eq!(choose(Some("windows"), Some("darwin")), Platform::Darwin);
        assert_eq!(choose(Some("Linux"), Some("freebsd")), Platform::Linux);
        assert_eq!(choose(Some(""), Some("linux")), Platform::Linux);
        assert_eq!(Platform::Darwin.name(), "darwin");
        assert_eq!(refusal("install"), None);
        assert_eq!(NAMES, ["darwin", "linux"]);
    }

    #[test]
    fn backends_carry_the_same_surface() {
        let d = backend_for(Platform::Darwin);
        let l = backend_for(Platform::Linux);
        assert_eq!((d.name(), l.name()), ("darwin", "linux"));
        assert_eq!((d.service(), l.service()), ("launchd", "systemd"));
        assert!(d.command_readings() && !l.command_readings());
        assert_eq!(l.kernel_log(), None);
        assert_eq!(l.banner_argv("x"), None);
        assert!(l.evidence_argvs().is_empty());
        assert_eq!(d.evidence_argvs().len(), 3);
    }

    #[test]
    fn os_error_repr() {
        let e = OsError::from_io(&std::io::Error::from_raw_os_error(
            rustix::io::Errno::SRCH.raw_os_error(),
        ));
        assert_eq!(e.class, "ProcessLookupError");
        assert_eq!(
            e.py_repr(),
            format!(
                "ProcessLookupError({}, 'No such process')",
                e.errno.unwrap_or(0)
            )
        );
        assert_eq!(
            OsError::msg("OSError", "it's").py_repr(),
            "OSError(\"it's\")"
        );
        assert_eq!(
            OsError::msg("ProcessLookupError", "process identity changed").to_string(),
            "process identity changed"
        );
    }

    #[test]
    fn facts_value_keeps_key_order() {
        let f = MachineFacts {
            cores: Some(8),
            cpu_model: Some("x".into()),
            ..Default::default()
        };
        let keys: Vec<String> = f
            .to_value()
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        assert_eq!(keys, ["cores", "p_cores", "e_cores", "cpu_model", "ram_mb"]);
    }
}
