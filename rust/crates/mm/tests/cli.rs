// SPDX-License-Identifier: Apache-2.0
//! The `mm` binary as a process, in its own temporary folders (no live mm, no service, no network).
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;

struct Tmp {
    root: PathBuf,
}

impl Tmp {
    fn new(tag: &str) -> Tmp {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!("mm-cli-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(root.join("data").join("state")).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::write(
            root.join("profile.toml"),
            "name = \"t\"\nmachine_id = \"test-machine\"\n",
        )
        .unwrap();
        Tmp { root }
    }

    fn data(&self) -> PathBuf {
        self.root.join("data")
    }

    fn mm(&self, args: &[&str]) -> (i32, Vec<String>) {
        self.mm_env(args, &[])
    }

    fn mm_env(&self, args: &[&str], env: &[(&str, &str)]) -> (i32, Vec<String>) {
        let out = Command::new(env!("CARGO_BIN_EXE_mm"))
            .args(args)
            .env_remove("MM_TEST_TIME_OFFSET_S")
            .envs(env.iter().copied())
            .env("MM_DATA", self.data())
            .env("MM_BASE", self.root.join("base"))
            .env("MM_PROFILE", self.root.join("profile.toml"))
            .env("HOME", self.root.join("home"))
            .env_remove("MM_PLATFORM")
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{args:?}");
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        (
            out.status.code().unwrap_or(-1),
            text.lines().map(str::to_string).collect(),
        )
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn is_error_line(l: &str) -> bool {
    l.starts_with("E_") && l.contains("; fix: ")
}

fn write(p: &Path, s: &str) {
    std::fs::write(p, s).unwrap();
}

#[test]
fn help_and_usage() {
    let t = Tmp::new("help");
    let (rc, out) = t.mm(&["help"]);
    assert_eq!(rc, 0);
    assert_eq!(
        out.first().map(String::as_str),
        Some("mm - machine-manager. Global: --profile FILE|NAME, --data DIR, --json.")
    );
    // 31: `mm reclaim` has its own Owner line (hygiene contract V3-3), as tests/test_cli.py
    assert!(out.len() <= 31 && out.iter().all(|l| l.chars().count() <= 100));
    assert_eq!(t.mm(&[]).0, 2);
    for args in [
        &["frobnicate"][..],
        &["explain"],
        &["ack"],
        &["event", "x"],
        &["status", "--profile", "/nonexistent/p.toml"],
    ] {
        let (rc, out) = t.mm(args);
        assert_eq!(rc, 2, "{args:?}");
        assert_eq!(out.len(), 1, "{args:?} {out:?}");
        assert!(is_error_line(&out[0]), "{out:?}");
    }
    assert_eq!(
        t.mm(&["frobnicate"]).1,
        ["E_USAGE unknown verb 'frobnicate'; fix: mm help"]
    );
}

#[test]
fn status_missing_and_present() {
    let t = Tmp::new("status");
    let (rc, out) = t.mm(&["status"]);
    assert_eq!(rc, 3);
    assert!(
        out[0].starts_with("E_NO_STATUS no status.json in "),
        "{out:?}"
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    write(
        &t.data().join("status.json"),
        &format!(
            "{{\"kind\": \"machine\", \"time\": {now}, \"state\": \"AMBER\", \"reasons\": [\"free 45% < 50%\"], \"mode\": \"observe\", \"slots\": 5, \"slots_would\": 3, \"busy\": 2, \"waiting\": 1, \"disk_gb\": 107.2, \"machine_id\": \"test-machine\", \"readings\": {{\"free_pct\": 45, \"swap_used_mb\": 499.4, \"comp_mb\": 2100, \"pressure\": 2, \"load5\": 4.5, \"sys_pct\": 12.3}}}}"
        ),
    );
    let (rc, out) = t.mm(&["status"]);
    assert_eq!(rc, 0);
    assert_eq!(
        out,
        [
            "state=AMBER mode=observe slots=5 would=3 busy=2 waiting=1 machine=test-machine",
            "free_pct=45 swap_mb=499.4 comp_mb=2100 pressure=2 load5=4.5 sys_pct=12.3 disk_gb=107.2",
            "action=0 attention=0 info=0 top=none",
            "why=\"free 45% < 50%\"",
        ]
    );
    let (rc, out) = t.mm(&["status", "--json"]);
    assert_eq!((rc, out.len()), (0, 1));
    assert!(
        out[0].starts_with(
            "{\"active\": {\"ACTION\": 0, \"ATTENTION\": 0, \"INFO\": 0}, \"busy\": 2"
        ),
        "{out:?}"
    );
}

#[test]
fn off_on_slots_event_cleanup() {
    let t = Tmp::new("owner");
    let (rc, out) = t.mm(&["off", "--reason", "maintenance"]);
    assert_eq!(rc, 0);
    assert!(out[0].starts_with("actions=off since="));
    let off = std::fs::read_to_string(t.data().join("off.json")).unwrap();
    assert!(off.starts_with("{\"off\": true, \"since\": \""), "{off}");
    assert!(
        off.ends_with(
            "\"reason\": \"maintenance\", \"machine_id\": \"test-machine\", \"schema_version\": 1}"
        ),
        "{off}"
    );
    assert_eq!(t.mm(&["on"]), (0, vec!["actions=on".to_string()]));
    assert!(!t.data().join("off.json").exists());
    write(&t.data().join("safe.json"), "{\"safe\": true}");
    assert_eq!(t.mm(&["on"]).1, ["actions=on safe=cleared"]);
    let (rc, out) = t.mm(&["slots", "pin", "4", "--minutes", "60"]);
    assert_eq!(rc, 0);
    assert!(out[0].starts_with("pin=4 until="), "{out:?}");
    for args in [
        &["slots", "pin", "400", "--minutes", "60"][..],
        &["slots", "pin", "4"],
        &["slots", "pin", "x", "--minutes", "5"],
        &["slots"],
        &["slots", "pin", "4", "--minutes", "x"],
    ] {
        let (rc, out) = t.mm(args);
        assert_eq!((rc, out.len()), (2, 1), "{args:?}");
        assert!(is_error_line(&out[0]), "{out:?}");
    }
    assert_eq!(
        t.mm(&["slots", "pin", "4", "--minutes", "x"]).1,
        ["E_USAGE --minutes 'x' is not valid; fix: mm help"]
    );
    assert_eq!(t.mm(&["slots", "unpin"]).1, ["pin=none"]);
    assert_eq!(
        t.mm(&["cleanup"]),
        (1, vec!["cleanup=none reason=no_list_yet".to_string()])
    );
    write(
        &t.data().join("state").join("cleanup-list.json"),
        "{\"items\": [{\"rule\": \"R1\", \"path\": \"/w/a b\", \"bytes\": 4.2e9, \"command\": \"rm -r '/w/a b'\"}, {\"rule\": \"K\", \"path\": \"/x\", \"why\": \"a link\"}]}",
    );
    assert_eq!(
        t.mm(&["cleanup"]).1,
        [
            "rule=R1 gb=4.2 path=\"/w/a b\" do=\"rm -r '/w/a b'\"",
            "rule=K gb=none path=/x keep=\"a link\""
        ]
    );
    assert_eq!(
        t.mm(&["event", "timing-failure", "--note", "TOKEN=abcdefgh1234"])
            .1,
        ["event=timing-failure recorded=yes"]
    );
    let ev = std::fs::read_to_string(t.data().join("state").join("events.jsonl")).unwrap();
    assert!(ev.contains("\"note\": \"TOKEN=***\""), "{ev}");
}

#[test]
fn alerts_explain_ack_and_settings() {
    let t = Tmp::new("alerts");
    assert_eq!(t.mm(&["alerts"]), (1, vec!["alerts=none".to_string()]));
    write(
        &t.data().join("alerts-state.json"),
        "{\"active\": {\"DISK_LOW\": {\"key\": \"DISK_LOW\", \"name\": \"DISK_LOW\", \"level\": \"ACTION\", \"text\": \"disk 35 GB free\", \"command\": \"mm cleanup\", \"first\": 1800000000.0, \"last\": 1800000000.0, \"count\": 1}}, \"acks\": {}}",
    );
    assert_eq!(
        t.mm(&["alerts"]).1,
        ["ACTION DISK_LOW disk 35 GB free | do: mm cleanup"]
    );
    let (rc, out) = t.mm(&["explain", "DISK_LOW"]);
    assert_eq!(rc, 0);
    assert!(
        out[0].starts_with("id=DISK_LOW level=ACTION since=\""),
        "{out:?}"
    );
    assert_eq!(
        out[1..],
        ["text=\"disk 35 GB free\"", "command=\"mm cleanup\""]
    );
    assert_eq!(
        t.mm(&["explain", "NOPE"]),
        (1, vec!["alert=none id=NOPE".to_string()])
    );
    assert_eq!(t.mm(&["ack", "DISK_LOW"]).1, ["acked=yes id=DISK_LOW"]);
    assert_eq!(
        t.mm(&["alerts"]).1,
        ["ACTION DISK_LOW disk 35 GB free (acked) | do: mm cleanup"]
    );
    let (rc, out) = t.mm(&["settings", "show", "mode.observe"]);
    assert_eq!(
        (rc, out),
        (
            0,
            vec!["mode.observe=true default=true differs=no".to_string()]
        )
    );
    let (rc, out) = t.mm(&["settings", "show", "nope"]);
    assert_eq!((rc, out.len()), (2, 1));
}

#[test]
fn init_writes_a_profile() {
    let t = Tmp::new("init");
    let dir = t.root.join("profiles");
    let (rc, out) = t.mm(&["init", "--profile", "work", "--dir", dir.to_str().unwrap()]);
    assert_eq!(rc, 0, "{out:?}");
    let f = dir.join("work.toml");
    assert!(
        out[0].starts_with(&format!("profile={} data=", f.display())),
        "{out:?}"
    );
    assert!(
        std::fs::read_to_string(&f)
            .unwrap()
            .contains("Session: ([0-9a-f-]{36})")
    );
    let (rc, out) = t.mm(&["init", "--profile", "work", "--dir", dir.to_str().unwrap()]);
    assert_eq!(rc, 2);
    assert!(out[0].starts_with("E_EXISTS profile exists: "), "{out:?}");
    assert_eq!(
        t.mm(&["init", "--profile", "a b"]).1,
        ["E_USAGE bad profile name 'a b'; fix: use letters, digits, - and _"]
    );
}

#[test]
fn test_clock_offset() {
    let t = Tmp::new("clock");
    let year = |out: &[String]| -> i32 {
        let w = out[0].split("since=").nth(1).unwrap();
        w[..4].parse().unwrap()
    };
    let now = year(&t.mm(&["off"]).1);
    let ten = 10.0 * 366.0 * 86400.0;
    let later = year(
        &t.mm_env(&["off"], &[("MM_TEST_TIME_OFFSET_S", &ten.to_string())])
            .1,
    );
    assert!(later >= now + 10, "{now} {later}");
    assert_eq!(
        year(&t.mm_env(&["off"], &[("MM_TEST_TIME_OFFSET_S", "x")]).1),
        now
    );
    assert_eq!(
        year(&t.mm_env(&["off"], &[("MM_TEST_TIME_OFFSET_S", "inf")]).1),
        now
    );
}

#[test]
fn place_usage() {
    let t = Tmp::new("place");
    assert_eq!(
        t.mm(&["place", "--bogus"]).1,
        ["E_USAGE unknown words: --bogus; fix: mm help"]
    );
    assert_eq!(
        t.mm(&["place", "--shards", "x"]).1,
        ["E_USAGE --shards 'x' is not valid; fix: mm help"]
    );
    assert_eq!(
        t.mm(&["place", "--kind"]).1,
        ["E_USAGE --kind needs a value; fix: mm help"]
    );
    assert_eq!(
        t.mm(&["run", "--dryrun"]).1,
        ["E_USAGE mm run does not take --dryrun; fix: mm help"]
    );
}

#[test]
fn export_verbs_usage() {
    let t = Tmp::new("export");
    let (rc, out) = t.mm(&[
        "tailscale",
        "--peer",
        "box.tail1234.ts.net",
        "--user",
        "me",
        "--dry-run",
    ]);
    assert_eq!(rc, 0, "{out:?}");
    assert_eq!(
        out[0],
        "tunnel=planned status_url=http://127.0.0.1:19877/status.json"
    );
    assert!(
        out[1].starts_with("argv=\"[\\\"/usr/bin/ssh\\\", \\\"-F\\\""),
        "{out:?}"
    );
    assert_eq!(
        t.mm(&[
            "tailscale",
            "--peer",
            "example.com",
            "--user",
            "me",
            "--dry-run"
        ])
        .1,
        [
            "E_TAILSCALE need full peer MagicDNS name or Tailscale IP, SSH user and local port 1024..65535; fix: see TAILSCALE.md"
        ]
    );
    assert_eq!(t.mm(&["tailscale", "--json"]).0, 2);
    assert_eq!(
        t.mm(&["metrics", "x"]).1,
        [
            "E_USAGE metrics accepts no arguments or --json; fix: mm metrics [--profile FILE] [--data DIR]"
        ]
    );
    let (rc, out) = t.mm(&["metrics"]);
    assert_eq!(rc, 3, "no status.json: {out:?}");
    assert_eq!(
        t.mm(&["serve", "--bind", "0.0.0.0"]).1,
        ["E_RANGE serve needs a loopback IP and port 1..65535; fix: mm help"]
    );
    assert_eq!(
        t.mm(&["serve", "--json"]).1,
        ["E_USAGE serve accepts only --bind and --port; fix: mm help"]
    );
    assert_eq!(
        t.mm(&["storage", "--bogus", "x"]).1,
        ["E_USAGE storage accepts repeated --include PATH and --exclude PATH; fix: see STORAGE.md"]
    );
    assert_eq!(
        t.mm(&["storage", "io", "--interval", "x"]).1,
        ["E_STORAGE invalid I/O interval; fix: use 0.1 to 30 seconds; see STORAGE.md"]
    );
    assert_eq!(
        t.mm(&["storage", "record", "--interval", "99"]).1,
        ["E_STORAGE invalid I/O interval; fix: use 0.1 to 30 seconds; see STORAGE.md"]
    );
    assert_eq!(t.mm(&["__storage-worker", "nope"]).0, 2);
    assert_eq!(
        t.mm(&["__nope"]).1,
        ["E_USAGE unknown verb '__nope'; fix: mm help"]
    );
}

#[test]
fn later_verbs_usage() {
    let t = Tmp::new("later");
    let usage = |args: &[&str], want: &str| {
        let (rc, out) = t.mm(args);
        assert_eq!(rc, 2, "{args:?} {out:?}");
        assert!(
            out.len() == 1 && is_error_line(&out[0]) && out[0].starts_with(want),
            "{args:?} {out:?}"
        );
    };
    usage(&["notify"], "E_USAGE mm notify needs send, grant, revoke");
    usage(&["notify", "grant"], "E_USAGE notify grant needs a NAME");
    usage(
        &["notify", "grants", "x"],
        "E_USAGE mm notify grants does not take x",
    );
    usage(
        &["notify", "send", "--title", "t"],
        "E_USAGE notify send needs --level and --title",
    );
    usage(&["watch"], "E_USAGE watch needs a run id");
    usage(&["snapshot"], "E_USAGE snapshot needs an alert id");
    usage(&["collect", "x y"], "E_USAGE unknown words: \"x y\"");
    usage(
        &["run", "--tick-seconds", "0"],
        "E_RANGE --tick-seconds 0.0 is not a finite number above 0",
    );
    let (rc, out) = t.mm_env(&["watchdog", "--no-restart"], &[("MM_NOW", "soon")]);
    assert_eq!(rc, 2);
    assert_eq!(
        out,
        ["E_VALUE could not convert string to float: 'soon'; fix: unset MM_NOW (tests only)"]
    );
    let (rc, out) = t.mm(&["snapshot", "nope"]);
    assert_eq!((rc, out), (1, vec!["alert=none id=nope".to_string()]));
    let (rc, out) = t.mm(&["notify", "grants"]);
    assert_eq!((rc, out), (1, vec!["grants=none".to_string()]));
    // hidden fetch workers: extra words exit 2 with no output, a bad request exits 1 with no output
    let (rc, out) = t.mm(&["__fleet-fetch", "x"]);
    assert_eq!((rc, out.len()), (2, 0));
}

#[test]
fn mm_on_with_a_failed_clear_record_changes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let t = Tmp::new("clear");
    let state = t.data().join("state");
    std::fs::create_dir_all(&state).unwrap();
    write(&t.data().join("off.json"), "{\"off\": true}");
    write(&t.data().join("safe.json"), "{\"safe\": true}");
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o500)).unwrap();
    let got = t.mm(&["on"]);
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        got,
        (
            2,
            vec![
                "E_CLEAR the clear record state/self-check-clear.json was not written (PermissionError); safe \
                 mode and the unclean starts are kept; fix: make the data folder's state/ writable, then run it \
                 again"
                    .to_string()
            ]
        )
    );
    assert!(t.data().join("off.json").exists(), "off.json is kept");
    assert!(t.data().join("safe.json").exists(), "safe mode is kept");
    assert_eq!(
        t.mm(&["on"]),
        (0, vec!["actions=on safe=cleared".to_string()])
    );
    assert!(state.join("self-check-clear.json").exists());
}
