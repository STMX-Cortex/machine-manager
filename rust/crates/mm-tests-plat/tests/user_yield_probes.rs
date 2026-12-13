// SPDX-License-Identifier: Apache-2.0
//! U1 probe tests: Linux DRM (T2), Linux sessions (T3), macOS ioreg plists (T4, runs on every platform),
//! and Linux-only real `/sys/class/drm` integration (T10).
//!
//! Signature assumptions not fixed verbatim in the specification are isolated in `mod api` below, in one block.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::path::Path;
use std::sync::Mutex;

use mm_read::Runner;
use mm_tests_plat::TempDir;

const DATA_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/user_yield");

fn fixture_str(name: &str) -> String {
    std::fs::read_to_string(Path::new(DATA_DIR).join(name))
        .unwrap_or_else(|e| panic!("missing fixture {name}: {e}"))
}

/// The scripted answer of one command: (exit code, stdout) for (argv, timeout_s).
type Handler = Box<dyn Fn(&[String], f64) -> (Option<i32>, String) + Send + Sync>;

/// Scripted `mm_read::Runner` for hermetic `loginctl` and `ioreg` tests (never spawns real commands).
struct ScriptRunner {
    handler: Handler,
    calls: Mutex<Vec<Vec<String>>>,
}

impl ScriptRunner {
    fn new(
        handler: impl Fn(&[String], f64) -> (Option<i32>, String) + Send + Sync + 'static,
    ) -> Self {
        Self {
            handler: Box::new(handler),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().clone()
    }
}

impl Runner for ScriptRunner {
    fn run(&self, argv: &[String], timeout: f64) -> (Option<i32>, String) {
        self.calls.lock().unwrap().push(argv.to_vec());
        (self.handler)(argv, timeout)
    }
}

/// Single-site adapter for open probe signatures in `mm-read`.
mod api {
    use std::path::{Path, PathBuf};

    use mm_read::Runner;
    use mm_read::user_yield::{
        IOREG_PATHS, LOGINCTL_PATHS, MacConsoleInfo, MacIdleProbe, first_fixed_program,
        parse_mac_console_plist, parse_mac_hid_idle_plist, probe_linux_sessions_bytes,
        probe_linux_sessions_bytes_with_paths, probe_mac_idle, probe_mac_idle_with_paths,
        read_drm_monitors,
    };

    pub fn loginctl_paths() -> &'static [&'static str] {
        LOGINCTL_PATHS
    }

    pub fn ioreg_paths() -> &'static [&'static str] {
        IOREG_PATHS
    }

    pub fn resolve_fixed(candidates: &[&str]) -> Option<PathBuf> {
        first_fixed_program(candidates)
    }

    pub fn linux_sessions_with_paths(
        runner: &dyn Runner,
        ignore_users: &str,
        self_user: &str,
        timeout_s: f64,
        candidates: &[&str],
    ) -> Result<Vec<String>, String> {
        probe_linux_sessions_bytes_with_paths(
            runner,
            ignore_users,
            own(self_user),
            timeout_s,
            candidates,
        )
    }

    pub fn mac_idle_with_paths(
        runner: &dyn Runner,
        timeout_s: f64,
        candidates: &[&str],
    ) -> Result<MacIdleProbe, String> {
        probe_mac_idle_with_paths(runner, timeout_s, candidates)
    }

    /// Reads connected DRM connectors under `drm_root` (`<drm_root>/card*-*/status`, 64-byte bound).
    /// Missing `drm_root` returns an empty list (not an error); an unreadable connector file is skipped.
    pub fn drm_monitors(drm_root: &Path) -> Vec<String> {
        read_drm_monitors(drm_root)
    }

    /// Probes active Linux desktop sessions via `runner` (`loginctl list-sessions --no-legend` +
    /// `loginctl show-session <id> -p Type -p State -p Class -p Name`).
    /// Returns `Ok(persons)` or `Err(reason)` on probe failure (missing/timeout/exit != 0/output > 64 KiB).
    pub fn linux_sessions(
        runner: &dyn Runner,
        ignore_users: &str,
        self_user: &str,
        timeout_s: f64,
    ) -> Result<Vec<String>, String> {
        let exe = test_exe();
        probe_linux_sessions_bytes_with_paths(
            runner,
            ignore_users,
            own(self_user),
            timeout_s,
            &[exe.as_str()],
        )
    }

    /// The default entry point with the fixed `LOGINCTL_PATHS` (the result depends on the host).
    pub fn linux_sessions_default(
        runner: &dyn Runner,
        ignore_users: &str,
        self_user: &str,
        timeout_s: f64,
    ) -> Result<Vec<String>, String> {
        probe_linux_sessions_bytes(runner, ignore_users, own(self_user), timeout_s)
    }

    /// mm's own user name as raw bytes, as the `_bytes` entry points take it (contract 2.6 N-D keeps only the
    /// bytes person path public); "" = none.
    fn own(self_user: &str) -> Option<&[u8]> {
        (!self_user.is_empty()).then_some(self_user.as_bytes())
    }

    /// A fixed candidate that exists on every host: this test binary. The fake runners match on the
    /// arguments, so the behaviour tests do not depend on loginctl or ioreg being installed.
    fn test_exe() -> String {
        std::env::current_exe()
            .unwrap()
            .to_str()
            .unwrap()
            .to_string()
    }

    /// Parses `ioreg -c IOHIDSystem -d 4 -a` XML plist -> idle seconds (first `HIDIdleTime` in ns / 1e9).
    pub fn mac_hid_idle_s(plist_xml: &[u8]) -> Result<f64, String> {
        parse_mac_hid_idle_plist(plist_xml)
    }

    /// Parses `ioreg -n Root -d 1 -a` XML plist -> console user presence and screen lock state.
    pub fn mac_console(plist_xml: &[u8]) -> Result<MacConsoleInfo, String> {
        parse_mac_console_plist(plist_xml)
    }

    /// Runs both `ioreg` probes through `runner` and evaluates whether a person is active for `mac_idle_s`.
    pub fn mac_idle(
        runner: &dyn Runner,
        timeout_s: f64,
        mac_idle_s: i64,
    ) -> Result<(MacIdleProbe, bool), String> {
        let exe = test_exe();
        let probe = probe_mac_idle_with_paths(runner, timeout_s, &[exe.as_str()])?;
        let active = probe.console_user && !probe.locked && probe.idle_s < (mac_idle_s as f64);
        Ok((probe, active))
    }

    /// The default entry point with the fixed `IOREG_PATHS` (the result depends on the host).
    pub fn mac_idle_default(runner: &dyn Runner, timeout_s: f64) -> Result<MacIdleProbe, String> {
        probe_mac_idle(runner, timeout_s)
    }
}

// ------------------------------------------------------------------------------------------------ T2: Linux DRM

#[test]
fn t2_linux_drm_connected_disconnected_case_and_missing_root() {
    // Missing root -> empty list, never an error.
    let tmp = TempDir::new().unwrap();
    let missing = tmp.path().join("no-such-drm");
    assert_eq!(api::drm_monitors(&missing), Vec::<String>::new());

    // Connected, disconnected, case-insensitive `Connected\n`, and non-matching entry names.
    let drm = TempDir::new().unwrap();
    drm.write("card0-HDMI-A-1/status", b"connected\n").unwrap();
    drm.write("card0-DP-1/status", b"disconnected\n").unwrap();
    drm.write("card1-eDP-1/status", b"  Connected\n").unwrap();
    drm.write("card1-VGA-1/status", b"unknown\n").unwrap();
    drm.write("renderD128/status", b"connected\n").unwrap(); // not card*-*
    drm.write("card0/status", b"connected\n").unwrap(); // no connector dash

    let mut got = api::drm_monitors(drm.path());
    got.sort();
    assert_eq!(got, vec!["card0-HDMI-A-1", "card1-eDP-1"]);
}

#[test]
fn t2_linux_drm_unreadable_file_skipped_and_10kb_file_bounded() {
    let drm = TempDir::new().unwrap();
    drm.write("card0-HDMI-A-1/status", b"connected\n").unwrap();
    // Directory at `status` is unreadable as a file even when tests run as root.
    drm.mkdir("card0-DP-2/status").unwrap();
    // Also a chmod 000 regular file (skipped on non-root; readable-empty on root -> still not connected).
    let unreadable = drm.write("card0-DP-3/status", b"disconnected\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
    }

    // 10 KB file starting with 100 spaces then `connected\n`: `connected` is past byte 64 -> NOT matched.
    let mut pad_before = vec![b' '; 100];
    pad_before.extend_from_slice(b"connected\n");
    pad_before.resize(10_240, b' ');
    drm.write("card0-DP-4/status", &pad_before).unwrap();

    // 10 KB file starting with `connected\n` followed by spaces: over the 64-byte bound, so it is not a status file
    // and is skipped (a real sysfs status is a few bytes; an oversize file never counts).
    let mut pad_after = b"connected\n".to_vec();
    pad_after.resize(10_240, b' ');
    drm.write("card0-DP-5/status", &pad_after).unwrap();

    // 10 KB file of 'x' -> bounded read does not fail or hang, and is not connected.
    drm.write("card0-DP-6/status", vec![b'x'; 10_240]).unwrap();

    let mut got = api::drm_monitors(drm.path());
    got.sort();

    // Restore permissions before TempDir drops.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o644));
    }

    assert_eq!(
        got,
        vec!["card0-HDMI-A-1"],
        "unreadable connector must be skipped and 10 KB file must respect 64-byte bound"
    );
}

// ------------------------------------------------------------------------------------------------ T3: Linux sessions

const DEFAULT_IGNORE: &str = "greeter,gdm,sddm,lightdm,root";

fn session_runner(list_out: String, show_out: String) -> ScriptRunner {
    ScriptRunner::new(move |argv, _timeout| {
        if argv.iter().any(|a| a == "list-sessions") {
            (Some(0), list_out.clone())
        } else if argv.iter().any(|a| a == "show-session") {
            (Some(0), show_out.clone())
        } else {
            (Some(1), String::new())
        }
    })
}

#[test]
fn t3_linux_sessions_classification_rules() {
    let list_one = fixture_str("loginctl_list_one.txt");

    // 1) wayland + active + Class=user + Name=alice -> person
    let r = session_runner(
        list_one.clone(),
        fixture_str("loginctl_show_wayland_active.txt"),
    );
    let persons = api::linux_sessions(&r, DEFAULT_IGNORE, "mmuser", 5.0).unwrap();
    assert_eq!(persons, vec!["alice"]);
    let calls = r.calls();
    assert!(
        calls.iter().any(|c| c.iter().any(|a| a == "list-sessions")),
        "expected list-sessions call: {calls:?}"
    );
    assert!(
        calls.iter().any(|c| c.iter().any(|a| a == "show-session")),
        "expected show-session call: {calls:?}"
    );

    // 1b) x11 + active + Class=user + Name=bob -> person
    let r = session_runner(
        list_one.clone(),
        fixture_str("loginctl_show_x11_active.txt"),
    );
    assert_eq!(
        api::linux_sessions(&r, DEFAULT_IGNORE, "mmuser", 5.0).unwrap(),
        vec!["bob"]
    );

    // 2) x11 + online (not active) -> no person
    let r = session_runner(
        list_one.clone(),
        fixture_str("loginctl_show_x11_online.txt"),
    );
    assert_eq!(
        api::linux_sessions(&r, DEFAULT_IGNORE, "mmuser", 5.0).unwrap(),
        Vec::<String>::new()
    );

    // 3) Name=greeter (in ignore_users) -> no person
    let r = session_runner(
        list_one.clone(),
        fixture_str("loginctl_show_greeter_user.txt"),
    );
    assert_eq!(
        api::linux_sessions(&r, DEFAULT_IGNORE, "mmuser", 5.0).unwrap(),
        Vec::<String>::new()
    );

    // 4) mm's own user -> no person
    let r = session_runner(list_one.clone(), fixture_str("loginctl_show_mm_self.txt"));
    assert_eq!(
        api::linux_sessions(&r, DEFAULT_IGNORE, "mmuser", 5.0).unwrap(),
        Vec::<String>::new()
    );

    // 5) Class=greeter (even with Name=alice, Type=wayland, State=active) -> no person
    let r = session_runner(list_one, fixture_str("loginctl_show_class_greeter.txt"));
    assert_eq!(
        api::linux_sessions(&r, DEFAULT_IGNORE, "mmuser", 5.0).unwrap(),
        Vec::<String>::new()
    );
}

#[test]
fn t3_linux_sessions_failures_return_error_for_unknown() {
    // 1) loginctl missing / timeout -> runner returns (None, "") -> Err (UNKNOWN)
    let missing = ScriptRunner::new(|_, _| (None, String::new()));
    assert!(
        api::linux_sessions(&missing, DEFAULT_IGNORE, "mmuser", 5.0).is_err(),
        "missing/timed-out loginctl must fail probe -> UNKNOWN"
    );

    // 2) loginctl exit 1 -> Err (UNKNOWN)
    let exit1 = ScriptRunner::new(|_, _| (Some(1), "Failed to connect to bus".into()));
    assert!(
        api::linux_sessions(&exit1, DEFAULT_IGNORE, "mmuser", 5.0).is_err(),
        "exit 1 must fail probe -> UNKNOWN"
    );

    // 3) 70 KB output (> 64 KiB bound) -> Err (UNKNOWN)
    let huge_list = "1 1000 alice seat0 tty1\n".repeat(3_000); // > 70 KB
    assert!(huge_list.len() > 70_000);
    let oversized = ScriptRunner::new(move |_, _| (Some(0), huge_list.clone()));
    assert!(
        api::linux_sessions(&oversized, DEFAULT_IGNORE, "mmuser", 5.0).is_err(),
        "70 KB loginctl output (> 64 KiB bound) must fail probe -> UNKNOWN"
    );

    // 4) show-session exit 1 after good list-sessions -> Err (UNKNOWN)
    let show_fail = ScriptRunner::new(|argv, _| {
        if argv.iter().any(|a| a == "list-sessions") {
            (Some(0), "1 1000 alice seat0 tty1\n".into())
        } else {
            (Some(1), String::new())
        }
    });
    assert!(
        api::linux_sessions(&show_fail, DEFAULT_IGNORE, "mmuser", 5.0).is_err(),
        "show-session failure must fail probe -> UNKNOWN"
    );
}

/// A word that masking changes: mask("<W>=/<W>") = "***/<W>" (contract 2.6 N-E: mm-read returns the error raw, the
/// supervisor masks it once).
const MASKED_WORD: &str = "Zq8xT4mN9pL2vR7kW3sY6hJ1cF5gD0bQ";

#[test]
fn n7c_probe_error_text_comes_back_raw_from_mm_read() {
    let detail = format!("spawn failed: {MASKED_WORD}=/{MASKED_WORD}");
    // the fixture itself: masking must change the text, or this test proves nothing
    assert_ne!(
        mm_base::text::mask(&detail),
        detail,
        "fixture: mask must change the detail"
    );

    // the runner could not start loginctl and returned its detail text: the error carries it unmasked
    let d = detail.clone();
    let failing = ScriptRunner::new(move |_, _| (None, d.clone()));
    let err = api::linux_sessions(&failing, DEFAULT_IGNORE, "mmuser", 5.0).unwrap_err();
    assert_eq!(
        err,
        format!("loginctl: {detail}"),
        "N-E: mm-read must not mask the error"
    );
    assert_ne!(
        mm_base::text::mask(&err),
        err,
        "the raw error is still maskable by the supervisor"
    );
}

// ------------------------------------------------------------------------------------------------ T4: macOS ioreg

fn ioreg_runner(hid_plist: String, root_plist: String) -> ScriptRunner {
    ScriptRunner::new(move |argv, _timeout| {
        if argv.iter().any(|a| a == "IOHIDSystem") {
            (Some(0), hid_plist.clone())
        } else if argv.iter().any(|a| a == "Root") {
            (Some(0), root_plist.clone())
        } else {
            (Some(1), String::new())
        }
    })
}

#[test]
fn t4_macos_plist_parsing_and_activity_on_every_platform() {
    let hid_10s = fixture_str("ioreg_hid_idle_10s.plist");
    let hid_900s = fixture_str("ioreg_hid_idle_900s.plist");
    let root_unlocked = fixture_str("ioreg_root_unlocked.plist");
    let root_locked = fixture_str("ioreg_root_locked.plist");
    let root_none = fixture_str("ioreg_root_no_console_user.plist");
    let bad_plist = fixture_str("ioreg_bad.plist");

    // Direct pure plist parser checks (run on Linux and macOS alike).
    assert!((api::mac_hid_idle_s(hid_10s.as_bytes()).unwrap() - 10.0).abs() < 1e-6);
    assert!((api::mac_hid_idle_s(hid_900s.as_bytes()).unwrap() - 900.0).abs() < 1e-6);
    let u = api::mac_console(root_unlocked.as_bytes()).unwrap();
    assert!(u.console_user && !u.locked);
    let l = api::mac_console(root_locked.as_bytes()).unwrap();
    assert!(l.console_user && l.locked);
    let n = api::mac_console(root_none.as_bytes()).unwrap();
    assert!(!n.console_user);

    // 1) idle 10 s unlocked -> active (USER_ACTIVE)
    let r = ioreg_runner(hid_10s.clone(), root_unlocked.clone());
    let (probe, active) = api::mac_idle(&r, 5.0, 300).unwrap();
    assert!(active, "idle 10s unlocked must be USER_ACTIVE: {probe:?}");

    // 2) idle 10 s locked -> away (IDLE_FULL)
    let r = ioreg_runner(hid_10s.clone(), root_locked);
    let (probe, active) = api::mac_idle(&r, 5.0, 300).unwrap();
    assert!(!active, "idle 10s locked must be IDLE_FULL: {probe:?}");

    // 3) idle 900 s unlocked (>= mac_idle_s 300) -> away (IDLE_FULL)
    let r = ioreg_runner(hid_900s, root_unlocked.clone());
    let (probe, active) = api::mac_idle(&r, 5.0, 300).unwrap();
    assert!(!active, "idle 900s must be IDLE_FULL: {probe:?}");

    // 4) no console user -> away (IDLE_FULL)
    let r = ioreg_runner(hid_10s, root_none);
    let (probe, active) = api::mac_idle(&r, 5.0, 300).unwrap();
    assert!(!active, "no console user must be IDLE_FULL: {probe:?}");

    // 5) bad plist -> Err (UNKNOWN)
    assert!(api::mac_hid_idle_s(bad_plist.as_bytes()).is_err());
    assert!(api::mac_console(bad_plist.as_bytes()).is_err());
    let r = ioreg_runner(bad_plist, root_unlocked);
    assert!(
        api::mac_idle(&r, 5.0, 300).is_err(),
        "bad plist must fail probe -> UNKNOWN"
    );
}

// ------------------------------------------------------------------------------------------------ T10: Linux /sys/class/drm

#[cfg(target_os = "linux")]
#[test]
fn t10_linux_real_sys_class_drm_read_does_not_fail_on_headless_host() {
    // Must not panic or fail on a headless Linux host (whether /sys/class/drm is empty, absent, or populated).
    let monitors = api::drm_monitors(Path::new("/sys/class/drm"));
    for name in &monitors {
        assert!(
            name.starts_with("card") && name.contains('-'),
            "unexpected connector name: {name:?}"
        );
    }
}

// ------------------------------------------------------------------------------------------------ T12: No PATH lookup

#[test]
fn t12_fixed_path_lists_and_resolver_skip_non_regular_or_non_executable() {
    assert_eq!(
        api::loginctl_paths(),
        [
            "/usr/bin/loginctl",
            "/bin/loginctl",
            "/run/current-system/sw/bin/loginctl",
        ]
    );
    assert_eq!(api::ioreg_paths(), ["/usr/sbin/ioreg"]);

    let tmp = TempDir::new().unwrap();
    let missing = tmp.path().join("missing-bin");
    let dir = tmp.mkdir("dir-bin").unwrap();
    let non_exec = tmp.write("non-exec", b"#!/bin/sh\nexit 0\n").unwrap();
    let exec = tmp.write("exec-bin", b"#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::set_permissions(&exec, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let missing_s = missing.to_str().unwrap();
    let dir_s = dir.to_str().unwrap();
    let non_exec_s = non_exec.to_str().unwrap();
    let exec_s = exec.to_str().unwrap();

    assert_eq!(
        api::resolve_fixed(&[missing_s, dir_s, non_exec_s]),
        None,
        "missing, directory, and non-executable candidates must not match"
    );
    assert_eq!(
        api::resolve_fixed(&[missing_s, dir_s, non_exec_s, exec_s]),
        Some(exec.clone()),
        "must pick the first existing regular executable"
    );

    // When a fixed path exists, probe passes that exact fixed path to the runner.
    let list_one = fixture_str("loginctl_list_one.txt");
    let show_ok = fixture_str("loginctl_show_wayland_active.txt");
    let r = session_runner(list_one, show_ok);
    let persons =
        api::linux_sessions_with_paths(&r, DEFAULT_IGNORE, "mmuser", 5.0, &[missing_s, exec_s])
            .unwrap();
    assert_eq!(persons, vec!["alice"]);
    let calls = r.calls();
    assert!(!calls.is_empty());
    assert!(
        calls
            .iter()
            .all(|c| c.first().map(String::as_str) == Some(exec_s)),
        "all calls must use the resolved fixed path, got {calls:?}"
    );
}

#[test]
fn t12_no_path_fake_loginctl_and_ioreg_on_path_are_never_run() {
    if std::env::var_os("MM_T12_CHILD").is_none() {
        let tmp = TempDir::new().unwrap();
        let fake_bin = tmp.mkdir("fake-bin").unwrap();
        let marker = tmp.path().join("fake-ran.marker");
        let script = format!("#!/bin/sh\necho ran > {}\nexit 0\n", marker.display());
        for name in ["loginctl", "ioreg"] {
            let p = tmp
                .write(&format!("fake-bin/{name}"), script.as_bytes())
                .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let old_path = std::env::var("PATH").unwrap_or_default();
        let new_path = format!("{}:{old_path}", fake_bin.display());
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "t12_no_path_fake_loginctl_and_ioreg_on_path_are_never_run",
                "--nocapture",
            ])
            .env("PATH", new_path)
            .env("MM_T12_CHILD", "1")
            .env("MM_T12_FAKE_BIN", fake_bin.to_str().unwrap())
            .env("MM_T12_MARKER", marker.to_str().unwrap())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "child failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !marker.exists(),
            "fake loginctl/ioreg placed first on PATH must never be executed"
        );
        return;
    }

    let fake_bin = std::env::var("MM_T12_FAKE_BIN").unwrap();
    let marker = std::path::PathBuf::from(std::env::var("MM_T12_MARKER").unwrap());
    let missing_fixed = ["/nonexistent/fixed/loginctl"];
    let missing_ioreg = ["/nonexistent/fixed/ioreg"];

    // 1) With no matching fixed path, probes return Err (UNKNOWN) and never call the runner,
    //    even though fake loginctl and ioreg sit first on PATH.
    let r = ScriptRunner::new(|_, _| (Some(0), String::new()));
    assert!(
        api::linux_sessions_with_paths(&r, DEFAULT_IGNORE, "mmuser", 5.0, &missing_fixed).is_err(),
        "missing fixed loginctl must fail probe -> UNKNOWN"
    );
    assert!(
        api::mac_idle_with_paths(&r, 5.0, &missing_ioreg).is_err(),
        "missing fixed ioreg must fail probe -> UNKNOWN"
    );
    assert!(
        r.calls().is_empty(),
        "runner must not be called when no fixed path exists: {:?}",
        r.calls()
    );

    // 2) Even with the real BoundedRunner, empty/missing fixed paths never execute PATH binaries.
    let real_runner = mm_read::user_yield::BoundedRunner::new(64 * 1024);
    assert!(
        api::linux_sessions_with_paths(&real_runner, DEFAULT_IGNORE, "mmuser", 2.0, &missing_fixed)
            .is_err()
    );
    assert!(api::mac_idle_with_paths(&real_runner, 2.0, &missing_ioreg).is_err());
    assert!(!marker.exists(), "PATH binary must never be executed");

    // 3) Default entry points never choose fake_bin from PATH.
    let r_linux = session_runner(
        fixture_str("loginctl_list_one.txt"),
        fixture_str("loginctl_show_wayland_active.txt"),
    );
    let _ = api::linux_sessions_default(&r_linux, DEFAULT_IGNORE, "mmuser", 5.0);
    for argv in r_linux.calls() {
        let prog = argv.first().map(String::as_str).unwrap_or("");
        assert!(
            !prog.starts_with(&fake_bin),
            "linux_sessions must never pick PATH binary: {argv:?}"
        );
        assert!(
            api::loginctl_paths().contains(&prog),
            "linux_sessions must only use fixed loginctl paths: {argv:?}"
        );
    }

    let r_mac = ioreg_runner(
        fixture_str("ioreg_hid_idle_10s.plist"),
        fixture_str("ioreg_root_unlocked.plist"),
    );
    let _ = api::mac_idle_default(&r_mac, 5.0);
    for argv in r_mac.calls() {
        let prog = argv.first().map(String::as_str).unwrap_or("");
        assert!(
            !prog.starts_with(&fake_bin),
            "mac_idle must never pick PATH binary: {argv:?}"
        );
        assert!(
            api::ioreg_paths().contains(&prog),
            "mac_idle must only use fixed ioreg path: {argv:?}"
        );
    }
    assert!(!marker.exists());
}

// ------------------------------------------------------------------------------------------------ T13: Missing show-session keys

#[test]
fn t13_linux_show_session_missing_any_required_key_is_unknown() {
    let list_one = fixture_str("loginctl_list_one.txt");

    // Missing any of Type=, State=, Class=, Name= -> Err (UNKNOWN).
    let missing_key_cases = [
        ("missing Class", "Type=wayland\nState=active\nName=alice\n"),
        ("missing Type", "State=active\nClass=user\nName=alice\n"),
        ("missing State", "Type=wayland\nClass=user\nName=alice\n"),
        ("missing Name", "Type=wayland\nState=active\nClass=user\n"),
        ("empty output", ""),
    ];
    for (label, show_out) in missing_key_cases {
        let r = session_runner(list_one.clone(), show_out.to_string());
        assert!(
            api::linux_sessions(&r, DEFAULT_IGNORE, "mmuser", 5.0).is_err(),
            "{label} must fail probe -> UNKNOWN"
        );
    }

    // All 4 keys present with an empty value -> Ok(empty) ("not a person", not UNKNOWN).
    let empty_value_cases = [
        "Type=wayland\nState=active\nClass=user\nName=\n",
        "Type=\nState=active\nClass=user\nName=alice\n",
        "Type=wayland\nState=\nClass=user\nName=alice\n",
        "Type=wayland\nState=active\nClass=\nName=alice\n",
    ];
    for show_out in empty_value_cases {
        let r = session_runner(list_one.clone(), show_out.to_string());
        assert_eq!(
            api::linux_sessions(&r, DEFAULT_IGNORE, "mmuser", 5.0).unwrap(),
            Vec::<String>::new(),
            "empty value must stay not-a-person: {show_out:?}"
        );
    }
}
