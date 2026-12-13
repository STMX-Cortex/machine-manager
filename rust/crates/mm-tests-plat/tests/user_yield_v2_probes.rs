// SPDX-License-Identifier: Apache-2.0
//! U4 probe tests (contract 5.2, tests 5.5.1 and 5.5.2): the loginctl `LockedHint` rule and the DRM screen-sleep
//! (`dpms`) split into awake and asleep monitors.
//!
//! Hermetic: fixed loginctl text through a scripted `Runner`, temp DRM roots. Every name the U4 code adds is guessed
//! in `mod api` below, in one block, so the lead can align the names in one place.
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

/// Scripted `mm_read::Runner` (never spawns a real command).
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

/// Single-site adapter: every U4 name below is a guess (the U4 API does not exist on this branch).
mod api {
    use std::path::Path;

    use mm_read::Runner;
    use mm_read::user_yield::{parse_loginctl_show_checked, probe_linux_sessions_bytes_with_paths};

    /// GUESS: `SessionInfo` gains `locked: bool` (true when `LockedHint=yes`, any case; false when the key is
    /// missing). `parse_loginctl_show_checked` keeps its name and still requires Type, State, Class and Name.
    pub fn parse_show_locked(text: &str) -> Result<bool, String> {
        parse_loginctl_show_checked(text).map(|i| i.locked)
    }

    /// Existing entry point (U1): persons from loginctl through `runner`, with this test binary as the fixed
    /// candidate (the runner matches on the arguments; loginctl need not be installed).
    pub fn linux_sessions(
        runner: &dyn Runner,
        ignore_users: &str,
        self_user: &str,
    ) -> Result<Vec<String>, String> {
        let exe = std::env::current_exe()
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let own = (!self_user.is_empty()).then_some(self_user.as_bytes());
        probe_linux_sessions_bytes_with_paths(runner, ignore_users, own, 5.0, &[exe.as_str()])
    }

    /// `mm_read::user_yield::read_drm_monitor_states(drm_root) -> DrmMonitors { connected, asleep }` with
    /// `awake()`: the connected `card*-*` connectors split by their sibling `dpms` file (64-byte bound; missing or
    /// unreadable = awake; trimmed `on`, any case = awake; any other text = asleep). Both lists sorted by name.
    pub fn drm_awake_asleep(drm_root: &Path) -> (Vec<String>, Vec<String>) {
        let m = mm_read::user_yield::read_drm_monitor_states(drm_root);
        let awake = m.awake();
        (awake, m.asleep)
    }
}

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

// ------------------------------------------------------------------------------------------------ 5.5.1 LockedHint

#[test]
fn u4_p1_parse_show_session_with_five_keys_and_with_four() {
    // 5 keys: LockedHint=yes (any case) = locked
    for v in ["yes", "Yes", "YES", " yes "] {
        let text = format!("Type=wayland\nState=active\nClass=user\nName=alice\nLockedHint={v}\n");
        assert_eq!(
            api::parse_show_locked(&text),
            Ok(true),
            "LockedHint={v:?} is locked"
        );
    }
    // 5 keys: LockedHint=no = not locked
    assert_eq!(
        api::parse_show_locked(&fixture_str("loginctl_show_wayland_unlocked.txt")),
        Ok(false)
    );
    assert_eq!(
        api::parse_show_locked(&fixture_str("loginctl_show_wayland_locked.txt")),
        Ok(true)
    );
    // 4 keys (older systemd, no LockedHint): parses, not locked
    assert_eq!(
        api::parse_show_locked(&fixture_str("loginctl_show_wayland_active.txt")),
        Ok(false),
        "a missing LockedHint key = not locked, never an error"
    );
    // the other four keys stay required, even with LockedHint present
    for (label, text) in [
        (
            "missing Class",
            "Type=wayland\nState=active\nName=alice\nLockedHint=no\n",
        ),
        (
            "missing Type",
            "State=active\nClass=user\nName=alice\nLockedHint=no\n",
        ),
        (
            "missing State",
            "Type=wayland\nClass=user\nName=alice\nLockedHint=no\n",
        ),
        (
            "missing Name",
            "Type=wayland\nState=active\nClass=user\nLockedHint=no\n",
        ),
        ("only LockedHint", "LockedHint=yes\n"),
    ] {
        assert!(
            api::parse_show_locked(text).is_err(),
            "{label}: must stay an error (UNKNOWN)"
        );
    }
}

#[test]
fn u4_p1_locked_session_is_not_a_person_unlocked_and_missing_key_are() {
    let list_one = fixture_str("loginctl_list_one.txt");

    // LockedHint=yes: an active wayland user session is NOT a person
    let r = session_runner(
        list_one.clone(),
        fixture_str("loginctl_show_wayland_locked.txt"),
    );
    assert_eq!(
        api::linux_sessions(&r, DEFAULT_IGNORE, "mmuser").unwrap(),
        Vec::<String>::new(),
        "a locked session must not count as a person"
    );
    // show-session asks for LockedHint
    let show = r
        .calls()
        .into_iter()
        .find(|c| c.iter().any(|a| a == "show-session"))
        .expect("a show-session call");
    assert!(
        show.windows(2)
            .any(|w| w[0] == "-p" && w[1] == "LockedHint"),
        "show-session must pass `-p LockedHint`: {show:?}"
    );
    for key in ["Type", "State", "Class", "Name"] {
        assert!(
            show.windows(2).any(|w| w[0] == "-p" && w[1] == key),
            "show-session still asks for {key}: {show:?}"
        );
    }

    // LockedHint=no and a missing LockedHint key: the person counts
    for fx in [
        "loginctl_show_wayland_unlocked.txt",
        "loginctl_show_wayland_active.txt",
    ] {
        let r = session_runner(list_one.clone(), fixture_str(fx));
        assert_eq!(
            api::linux_sessions(&r, DEFAULT_IGNORE, "mmuser").unwrap(),
            vec!["alice"],
            "{fx}: an unlocked active session is a person"
        );
    }

    // upper case YES is locked too
    let r = session_runner(
        list_one,
        "Type=x11\nState=active\nClass=user\nName=bob\nLockedHint=YES\n".to_string(),
    );
    assert_eq!(
        api::linux_sessions(&r, DEFAULT_IGNORE, "mmuser").unwrap(),
        Vec::<String>::new()
    );
}

#[test]
fn u4_p1_one_locked_and_one_unlocked_session_gives_only_the_unlocked_person() {
    let r = ScriptRunner::new(|argv, _| {
        if argv.iter().any(|a| a == "list-sessions") {
            (Some(0), fixture_str("loginctl_list_two.txt"))
        } else if argv.iter().any(|a| a == "show-session") && argv.iter().any(|a| a == "1") {
            (Some(0), fixture_str("loginctl_show_wayland_locked.txt")) // alice, locked
        } else if argv.iter().any(|a| a == "show-session") && argv.iter().any(|a| a == "2") {
            (
                Some(0),
                "Type=x11\nState=active\nClass=user\nName=bob\nLockedHint=no\n".to_string(),
            )
        } else {
            (Some(1), String::new())
        }
    });
    assert_eq!(
        api::linux_sessions(&r, DEFAULT_IGNORE, "mmuser").unwrap(),
        vec!["bob"]
    );
}

// ------------------------------------------------------------------------------------------------ 5.5.2 DRM dpms

#[test]
fn u4_p2_dpms_on_is_awake_off_standby_suspend_are_asleep_missing_is_awake() {
    let drm = TempDir::new().unwrap();
    drm.write("card0-HDMI-A-1/status", b"connected\n").unwrap();
    drm.write("card0-HDMI-A-1/dpms", b"On\n").unwrap();
    drm.write("card0-DP-1/status", b"connected\n").unwrap();
    drm.write("card0-DP-1/dpms", b"Off\n").unwrap();
    drm.write("card0-DP-2/status", b"connected\n").unwrap();
    drm.write("card0-DP-2/dpms", b"Standby\n").unwrap();
    drm.write("card0-DP-3/status", b"connected\n").unwrap();
    drm.write("card0-DP-3/dpms", b"Suspend\n").unwrap();
    // no dpms file at all = awake
    drm.write("card1-eDP-1/status", b"connected\n").unwrap();
    // case and spaces: ` ON ` = awake
    drm.write("card1-HDMI-A-2/status", b"connected\n").unwrap();
    drm.write("card1-HDMI-A-2/dpms", b"  ON \n").unwrap();
    // a disconnected connector is neither awake nor asleep, whatever its dpms says
    drm.write("card1-DP-4/status", b"disconnected\n").unwrap();
    drm.write("card1-DP-4/dpms", b"Off\n").unwrap();
    drm.write("card1-DP-5/status", b"disconnected\n").unwrap();
    drm.write("card1-DP-5/dpms", b"On\n").unwrap();
    // not a connector name
    drm.write("renderD128/status", b"connected\n").unwrap();
    drm.write("renderD128/dpms", b"Off\n").unwrap();

    let (mut awake, mut asleep) = api::drm_awake_asleep(drm.path());
    awake.sort();
    asleep.sort();
    assert_eq!(
        awake,
        vec!["card0-HDMI-A-1", "card1-HDMI-A-2", "card1-eDP-1"]
    );
    assert_eq!(asleep, vec!["card0-DP-1", "card0-DP-2", "card0-DP-3"]);
}

#[test]
fn u4_p2_unreadable_dpms_is_awake() {
    let drm = TempDir::new().unwrap();
    drm.write("card0-HDMI-A-1/status", b"connected\n").unwrap();
    // a directory at `dpms` cannot be read as a file, even as root
    drm.mkdir("card0-HDMI-A-1/dpms").unwrap();
    drm.write("card0-DP-1/status", b"connected\n").unwrap();
    let locked = drm.write("card0-DP-1/dpms", b"Off\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    }
    // root can still read a mode 000 file: then `Off` is read and the connector is asleep
    let readable_anyway = std::fs::read(&locked).is_ok();

    let (mut awake, asleep) = api::drm_awake_asleep(drm.path());
    awake.sort();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644));
    }

    assert!(
        awake.contains(&"card0-HDMI-A-1".to_string()),
        "a dpms directory = awake: {awake:?}"
    );
    if readable_anyway {
        assert_eq!(
            asleep,
            vec!["card0-DP-1"],
            "readable `Off` = asleep (running as root)"
        );
    } else {
        assert_eq!(
            awake,
            vec!["card0-DP-1", "card0-HDMI-A-1"],
            "unreadable dpms = awake"
        );
        assert!(asleep.is_empty(), "{asleep:?}");
    }
}

#[test]
fn u4_p2_mixed_awake_and_asleep_and_all_asleep() {
    // mixed: one awake, one asleep
    let drm = TempDir::new().unwrap();
    drm.write("card0-HDMI-A-1/status", b"connected\n").unwrap();
    drm.write("card0-HDMI-A-1/dpms", b"On\n").unwrap();
    drm.write("card0-DP-1/status", b"connected\n").unwrap();
    drm.write("card0-DP-1/dpms", b"Off\n").unwrap();
    assert_eq!(
        api::drm_awake_asleep(drm.path()),
        (
            vec!["card0-HDMI-A-1".to_string()],
            vec!["card0-DP-1".to_string()]
        )
    );

    // all asleep
    let drm = TempDir::new().unwrap();
    drm.write("card0-HDMI-A-1/status", b"connected\n").unwrap();
    drm.write("card0-HDMI-A-1/dpms", b"Off\n").unwrap();
    drm.write("card0-DP-1/status", b"connected\n").unwrap();
    drm.write("card0-DP-1/dpms", b"Suspend\n").unwrap();
    let (awake, mut asleep) = api::drm_awake_asleep(drm.path());
    asleep.sort();
    assert!(awake.is_empty(), "{awake:?}");
    assert_eq!(asleep, vec!["card0-DP-1", "card0-HDMI-A-1"]);

    // no DRM root at all: no monitors, not an error
    let tmp = TempDir::new().unwrap();
    assert_eq!(
        api::drm_awake_asleep(&tmp.path().join("no-such-drm")),
        (Vec::<String>::new(), Vec::<String>::new())
    );
}

#[test]
fn u4_p2_oversize_dpms_is_bounded_and_counts_as_awake() {
    // contract 5.2.2: the same 64-byte bound as `status`. A dpms file over the bound is not read as a value
    // (like an oversize status file is skipped), so it is treated like an unreadable file: awake.
    let drm = TempDir::new().unwrap();
    drm.write("card0-HDMI-A-1/status", b"connected\n").unwrap();
    let mut big = b"Off\n".to_vec();
    big.resize(10_240, b' ');
    drm.write("card0-HDMI-A-1/dpms", &big).unwrap();
    let (awake, asleep) = api::drm_awake_asleep(drm.path());
    assert_eq!(awake, vec!["card0-HDMI-A-1"], "oversize dpms = awake");
    assert!(asleep.is_empty(), "{asleep:?}");
}
