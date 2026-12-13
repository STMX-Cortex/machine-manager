// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_platform.py: the platform choice (core/mmplat.py, mm-base `paths` C0 and mm-plat C5),
//! the Linux backend's parsers (core/mmplat_linux.py, mm-plat) and the fail-closed readings (core/mmread.py,
//! mm-read). The CLI classes and the classes of other crates are in NOT-PORTED.md.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_plat::{almost_equal, fixture, fixture_bytes};
use serde_json::{Value, json};

/// The adapter: the only place that names the mm-base / mm-plat / mm-read API. Unwired functions panic.
mod api {
    use mm_plat::{Linux, Plat, Platform};
    use mm_read::SystemRunner;
    use mm_tests_plat::{FakePlat, TempDir, repo_root};
    use serde_json::{Value, json};
    use std::os::unix::ffi::OsStrExt;

    /// `mmplat.choose(env, system)`.
    pub fn choose(env: &str, system: &str) -> String {
        mm_plat::choose(Some(env), Some(system)).name().to_owned()
    }
    /// `mmplat.PLATFORM` of this process (from `MM_PLATFORM` and the build target).
    pub fn platform() -> String {
        mm_plat::platform().name().to_owned()
    }
    /// The backend that mm-read loads for this process: "darwin" or "linux" (`mmread.plat.__name__`).
    pub fn read_backend() -> String {
        mm_read::plat().name().to_owned()
    }
    /// `mmplat.default_base(env)` with `DARWIN` given.
    pub fn default_base(env: &[(&str, &str)], darwin: bool) -> String {
        let lookup = |k: &str| {
            env.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| (*v).to_owned())
        };
        mm_base::paths::default_base(lookup, if darwin { "darwin" } else { "linux" })
    }
    /// `mmcore.base_dir()` with this environment: the process environment is not changed in a test (that is
    /// `unsafe` in Rust 2024), so this test binary runs its child test `base_dir_child` with `env` and
    /// `MM_PLATFORM` (Python's `DARWIN` patch), and reads the line it prints.
    pub fn base_dir(env: &[(&str, &str)], darwin: bool) -> String {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "base_dir_child",
                "--nocapture",
                "--test-threads",
                "1",
            ])
            .env("MM_T3_BASE_DIR_CHILD", "1")
            .env("MM_PLATFORM", if darwin { "darwin" } else { "linux" })
            .envs(env.iter().copied())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{text}");
        text.lines()
            .find_map(|l| l.strip_prefix("base_dir="))
            .unwrap_or_else(|| panic!("no base_dir line: {text}"))
            .to_owned()
    }
    /// `mmplat.refusal(verb)` on a platform (Python patches `PLATFORM`; the Rust answer does not depend on it).
    pub fn refusal(verb: &str, _platform: &str) -> Option<String> {
        mm_plat::refusal(verb)
    }
    /// `mmplat_linux.parse_proc_stat_cpu(text)` (the `None` input is in NOT-PORTED.md: the Rust input is `&str`).
    pub fn parse_proc_stat_cpu(text: &str) -> Option<Vec<i64>> {
        mm_plat::parse_proc_stat_cpu(text)
    }
    /// `mmplat_linux.parse_proc_stat_btime(text)` (no `None` input, as above).
    pub fn parse_proc_stat_btime(text: &str) -> Option<f64> {
        mm_plat::parse_proc_stat_btime(text)
    }
    /// `mmplat_linux.parse_cmdline(raw)`: each word as its bytes (surrogateescape decoding keeps them).
    pub fn parse_cmdline(raw: Option<&[u8]>) -> Option<Vec<Vec<u8>>> {
        mm_plat::parse_cmdline(raw).map(|w| w.iter().map(|o| o.as_bytes().to_vec()).collect())
    }
    /// `mmread.sys_pct(prev, cur)`.
    pub fn sys_pct(prev: Option<&[i64]>, cur: Option<&[i64]>) -> Option<f64> {
        mm_read::sys_pct(prev, cur)
    }
    /// The Linux backend as Python's test imports it (root `/`; on macOS no /proc): `memory_readings()`,
    /// `sysctl_int`, `vm_stats() is None`, `CORES`.
    pub fn linux_memory_readings() -> Value {
        Value::Object(Linux::new().memory_readings())
    }
    pub fn linux_sysctl_int(name: &str) -> Option<i64> {
        Linux::new().sysctl_int(name)
    }
    /// `swapusage()` with `_read` patched to None: the backend reads an empty root.
    pub fn linux_swapusage_empty_root() -> Option<(f64, f64)> {
        let root = TempDir::new().unwrap();
        Linux::with_root(root.path().to_path_buf()).swapusage()
    }
    pub fn linux_vm_stats_is_none() -> bool {
        Linux::new().vm_stats().is_none()
    }
    pub fn linux_cores() -> u64 {
        Linux::new().cores
    }
    /// The Rust source of the Linux backend (the file that the Python test reads as text).
    pub fn linux_backend_source() -> String {
        std::fs::read_to_string(repo_root().join("rust/crates/mm-plat/src/linux.rs")).unwrap()
    }
    /// Every name the Python test requires on both backends. In Rust they are the `Plat` trait's methods (the
    /// constants are methods too): this list of method paths compiles only if the trait has each one, and both
    /// backends implement the trait, so a backend lacks none. The calls below read each through the backend.
    pub fn missing_backend_names(platform: &str) -> Vec<&'static str> {
        let p: &dyn Plat = mm_plat::backend_for(if platform == "darwin" {
            Platform::Darwin
        } else {
            Platform::Linux
        });
        let _ = (
            p.sysctl_raw("hw.ncpu"),
            p.sysctl_int("hw.ncpu"),
            p.swapusage(),
            p.vm_stats(),
            p.cpu_ticks(),
            p.memory_readings(),
            p.proc_argv(i64::from(std::process::id())),
            p.boot_time(),
            p.page(),
            p.cores(),
            p.ps_argv(),
            p.ps_args_argv(),
            p.ps_lstart_argv(1),
            p.lsof(),
            p.data_volume(),
            p.command_readings(),
            p.kernel_log(),
            p.pmset(),
            p.panic_dir(),
            p.user_temp_argv(),
            p.service(),
            p.evidence_argvs(),
            p.banner_argv("x"),
        );
        assert_eq!(p.name(), platform);
        Vec::new()
    }
    /// With the Linux backend: `memory_sample(0)[0]`, `command_readings()`, `check_readings()[0]`.
    pub fn linux_memory_sample() -> Value {
        Value::Object(
            mm_read::memory_sample(mm_plat::backend_for(Platform::Linux), json!(0), None).0,
        )
    }
    pub fn linux_command_readings() -> Value {
        Value::Object(mm_read::command_readings(
            mm_plat::backend_for(Platform::Linux),
            &SystemRunner,
        ))
    }
    pub fn linux_check_problems() -> Vec<String> {
        mm_read::check_readings(
            mm_plat::backend_for(Platform::Linux),
            &SystemRunner,
            json!(0),
        )
        .0
    }
    /// mm-read with the backend's LSOF / PS_ARGV replaced (None = the platform has no such command).
    pub fn file_writers_with_lsof(lsof: Option<&str>, path: &str) -> Option<Vec<i64>> {
        let mut p = FakePlat::new(mm_read::plat());
        p.lsof = Some(lsof.map(str::to_owned));
        mm_read::file_writers(&p, &SystemRunner, path, 5.0)
    }
    pub fn proc_cwd_with_lsof(lsof: Option<&str>, pid: u32) -> Option<String> {
        let mut p = FakePlat::new(mm_read::plat());
        p.lsof = Some(lsof.map(str::to_owned));
        mm_read::proc_cwd(&p, &SystemRunner, i64::from(pid), 5.0)
    }
    pub fn read_ps_with_argv(argv: Option<&[&str]>) -> Option<Value> {
        let mut p = FakePlat::new(mm_read::plat());
        p.ps_argv = Some(argv.map(|a| a.iter().map(|s| (*s).to_owned()).collect()));
        mm_read::read_ps(&p, &SystemRunner)
            .map(|v| Value::Array(v.iter().map(|x| x.to_value()).collect()))
    }
}

// ------------------------------------------------------------------------------------------------ 1. the choice

// from tests/test_platform.py: Choice.test_mm_platform_replaces_sys_platform
#[test]
fn mm_platform_replaces_sys_platform() {
    assert_eq!(api::choose("", "darwin"), "darwin");
    assert_eq!(api::choose("", "linux"), "linux");
    assert_eq!(
        api::choose("", "freebsd14"),
        "linux",
        "any other system loads as linux"
    );
    assert_eq!(api::choose("linux", "darwin"), "linux");
    assert_eq!(api::choose("darwin", "linux"), "darwin");
    assert_eq!(
        api::choose("windows", "darwin"),
        "darwin",
        "a value outside NAMES is ignored"
    );
}

// from tests/test_platform.py: Choice.test_the_platform_follows_the_environment
#[test]
fn the_platform_follows_the_environment() {
    let system = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let want = api::choose(&std::env::var("MM_PLATFORM").unwrap_or_default(), system);
    assert_eq!(api::platform(), want);
    assert_eq!(api::read_backend(), want);
}

// from tests/test_platform.py: Choice.test_the_linux_data_folder
#[test]
fn the_linux_data_folder() {
    assert_eq!(
        api::default_base(&[], false),
        "~/.local/share/machine-manager"
    );
    assert_eq!(
        api::default_base(&[("XDG_DATA_HOME", "/srv/xdg")], false),
        "/srv/xdg/machine-manager"
    );
    assert_eq!(
        api::default_base(&[("XDG_DATA_HOME", "rel/xdg")], false),
        "~/.local/share/machine-manager",
        "a relative XDG_DATA_HOME is ignored (XDG spec)"
    );
    assert_eq!(
        api::default_base(&[("XDG_DATA_HOME", "/srv/xdg")], true),
        "~/Library/Application Support/machine-manager"
    );
}

/// The child of `api::base_dir`: prints `mm_base::paths::base_dir()` when the parent asks for it.
#[test]
fn base_dir_child() {
    if std::env::var_os("MM_T3_BASE_DIR_CHILD").is_some() {
        println!("\nbase_dir={}", mm_base::paths::base_dir().display());
    }
}

// from tests/test_platform.py: Choice.test_mm_base_still_wins
#[test]
fn mm_base_still_wins() {
    assert_eq!(
        api::base_dir(&[("MM_BASE", "/srv/mm-base")], false),
        "/srv/mm-base"
    );
}

// from tests/test_platform.py: Choice.test_refusal_lines
#[test]
fn refusal_lines() {
    assert_eq!(api::refusal("install", "darwin"), None);
    for verb in [
        "install", "rollback", "stop", "start", "restart", "drill", "run", "status", "check",
        "watchdog", "hook", "place",
    ] {
        assert_eq!(api::refusal(verb, "linux"), None, "{verb}");
    }
}

// ------------------------------------------------------------------------------------------------ 2. the Linux backend

// from tests/test_platform.py: LinuxParsers.test_proc_stat_cpu
#[test]
fn proc_stat_cpu() {
    let t = api::parse_proc_stat_cpu(&fixture("proc-stat.txt"));
    assert_eq!(
        t,
        Some(vec![4705, 584, 3_699_176, 356, 23060, 0, 277, 12]),
        "user, system, idle, nice, then the rest"
    );
    assert_eq!(
        api::parse_proc_stat_cpu("cpu  1 2 3 4\n"),
        Some(vec![1, 3, 4, 2, 0, 0, 0, 0]),
        "an old kernel"
    );
    for bad in ["", "cpu0 1 2 3 4 5\n", "cpu  1 x 3 4\n", "cpu  1 2\n"] {
        assert_eq!(api::parse_proc_stat_cpu(bad), None, "{bad:?}");
    }
}

// from tests/test_platform.py: LinuxParsers.test_system_cpu_from_two_linux_readings
#[test]
fn system_cpu_from_two_linux_readings() {
    let a = api::parse_proc_stat_cpu("cpu  100 0 100 800 0 0 0 0\n").unwrap();
    let b = api::parse_proc_stat_cpu("cpu  150 0 150 850 50 0 0 0\n").unwrap();
    assert!(almost_equal(
        api::sys_pct(Some(&a), Some(&b)).unwrap(),
        25.0
    ));
}

// from tests/test_platform.py: LinuxParsers.test_proc_stat_btime
#[test]
fn proc_stat_btime() {
    assert_eq!(
        api::parse_proc_stat_btime(&fixture("proc-stat.txt")),
        Some(1_792_900_000.0)
    );
    for bad in ["", "btime\n", "btime x\n", "cpu 1 2 3 4\n"] {
        assert_eq!(api::parse_proc_stat_btime(bad), None, "{bad:?}");
    }
}

// from tests/test_platform.py: LinuxParsers.test_cmdline
#[test]
fn cmdline() {
    let words = |w: &[&str]| w.iter().map(|s| s.as_bytes().to_vec()).collect::<Vec<_>>();
    assert_eq!(
        api::parse_cmdline(Some(&fixture_bytes("proc-cmdline.bin"))),
        Some(words(&[
            "/usr/bin/python3",
            "-I",
            "/opt/example/queue/run-queued.py",
            "--",
            "go",
            "test",
            "./..."
        ]))
    );
    assert_eq!(
        api::parse_cmdline(Some(b"a\0\0b\0")),
        Some(words(&["a", "", "b"])),
        "an empty word stays a word"
    );
    assert_eq!(
        api::parse_cmdline(Some(b"no-final-nul")),
        Some(words(&["no-final-nul"]))
    );
    assert_eq!(
        api::parse_cmdline(Some(b"x\xff\0")),
        Some(vec![b"x\xff".to_vec()]),
        "bytes kept as macOS keeps them"
    );
    assert_eq!(
        api::parse_cmdline(Some(b"")),
        None,
        "a kernel thread or a zombie"
    );
    assert_eq!(api::parse_cmdline(None), None);
}

// from tests/test_platform.py: LinuxParsers.test_unknown_readings_and_no_macos_symbols
#[test]
fn unknown_readings_and_no_macos_symbols() {
    assert_eq!(api::linux_memory_readings()["comp_mb"], Value::Null);
    assert_eq!(api::linux_sysctl_int("hw.ncpu"), None);
    assert_eq!(api::linux_swapusage_empty_root(), None);
    assert!(api::linux_vm_stats_is_none());
    assert!(api::linux_cores() >= 1);
    let src = api::linux_backend_source();
    assert!(!src.is_empty());
    for word in [
        "unsafe",
        "libc::",
        "mm_sys::sysctl",
        "mm_sys::vm_statistics64",
        "mm_sys::cpu_load_ticks",
        "mm_sys::procargs2",
        "mach_host_self",
        "host_statistics",
    ] {
        assert!(!src.contains(word), "{word}");
    }
}

// from tests/test_platform.py: LinuxParsers.test_the_backends_carry_the_same_names
#[test]
fn the_backends_carry_the_same_names() {
    for platform in ["darwin", "linux"] {
        assert_eq!(
            api::missing_backend_names(platform),
            Vec::<&str>::new(),
            "{platform}"
        );
    }
}

// ------------------------------------------------------------------------------------------------ 3. MM_PLATFORM=linux

// from tests/test_platform.py: LinuxImports.test_every_module_loads_without_ctypes (the in-process part: the
// Linux backend's sample, no command readings, no readings check)
#[test]
fn linux_backend_sample_and_no_command_readings() {
    let s = api::linux_memory_sample();
    assert_eq!(
        (&s["linux"], &s["comp_mb"], &s["seg_pct"]),
        (&json!(1), &Value::Null, &Value::Null),
        "{s}"
    );
    assert_eq!(api::linux_command_readings(), json!({}));
    assert!(api::linux_check_problems().is_empty());
}

// ------------------------------------------------------------------------------------------------ 4. fail closed

// from tests/test_platform.py: FailClosedReads.test_missing_commands_read_as_unknown (the mm-read part; the
// mmrecover part is in NOT-PORTED.md)
#[test]
fn missing_commands_read_as_unknown() {
    assert_eq!(api::file_writers_with_lsof(None, "/dev/null"), None);
    assert_eq!(api::proc_cwd_with_lsof(None, std::process::id()), None);
    assert_eq!(api::read_ps_with_argv(None), None);
    assert_eq!(
        api::read_ps_with_argv(Some(&["/nonexistent/ps", "-axo", "pid="])),
        None
    );
}
