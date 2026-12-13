// SPDX-License-Identifier: Apache-2.0
//! Review R5's concrete inputs against the `mm` binary, each in its own temporary folders (temporary HOME, fake
//! launchctl and gh, no live mm, no service, no network).
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Tmp {
    root: PathBuf,
}

/// This checkout (MM_CODE): its schemas and test fixtures.
fn code() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap()
}

impl Tmp {
    fn new(tag: &str) -> Tmp {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!("mm-r5-{tag}-{}-{n}", std::process::id()));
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

    fn cmd(&self, args: &[OsString], env: &[(&str, &str)]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_mm"));
        c.args(args)
            .env_remove("MM_TEST_TIME_OFFSET_S")
            .env_remove("MM_PLATFORM")
            .env("MM_DATA", self.data())
            .env("MM_BASE", self.root.join("base"))
            .env("MM_PROFILE", self.root.join("profile.toml"))
            .env("MM_CODE", code())
            .env("HOME", self.root.join("home"))
            .env("MM_LAUNCHCTL", "/usr/bin/true")
            .env("MM_GH", "/usr/bin/false")
            .env("MM_TEST_CHECK_READINGS", "empty")
            .envs(env.iter().copied());
        c
    }

    fn mm_env(&self, args: &[&str], env: &[(&str, &str)]) -> (i32, Vec<String>) {
        let a: Vec<OsString> = args.iter().map(OsString::from).collect();
        let out = self.cmd(&a, env).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        (
            out.status.code().unwrap_or(-1),
            text.lines().map(str::to_string).collect(),
        )
    }

    fn mm(&self, args: &[&str]) -> (i32, Vec<String>) {
        self.mm_env(args, &[])
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn write(p: &Path, s: &str) {
    std::fs::write(p, s).unwrap();
}

fn first(out: &[String]) -> &str {
    out.first().map_or("", String::as_str)
}

#[cfg(target_os = "macos")]
#[test]
fn b1_install_refuses_its_own_settings_file() {
    let t = Tmp::new("b1");
    let sf = t.data().join("settings.toml");
    let body = "# mine\n[mode]\nobserve = true\n";
    write(&sf, body);
    let link = t.root.join("link.toml");
    std::os::unix::fs::symlink(&sf, &link).unwrap();
    for src in [sf.clone(), link] {
        let (rc, out) = t.mm(&["install", "--settings", src.to_str().unwrap()]);
        assert_eq!(rc, 2, "{out:?}");
        assert!(first(&out).starts_with("E_SAME_FILE "), "{out:?}");
        assert_eq!(std::fs::read_to_string(&sf).unwrap(), body);
    }
    assert!(
        !t.root.join("home/Library/LaunchAgents").exists(),
        "no service file written"
    );
}

#[test]
fn b2_a_non_utf8_argument_is_refused_before_any_write() {
    let t = Tmp::new("b2");
    let mut bad = t.root.join("mm-").into_os_string().into_vec();
    bad.push(0xff);
    let bad = OsString::from_vec(bad);
    let args = vec![OsString::from("--data"), bad.clone(), OsString::from("off")];
    let out = t.cmd(&args, &[]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "E_USAGE argument 2 is not valid UTF-8; fix: pass paths and words as UTF-8 text\n"
    );
    assert!(!Path::new(&bad).exists());
    let lossy = t.root.join("mm-\u{fffd}");
    assert!(!lossy.exists());
    assert!(!t.data().join("off.json").exists());
}

#[test]
fn b4_sigint_cleans_up_and_exits_2() {
    let t = Tmp::new("b4");
    let fixture = code().join("tests/fixtures/profile-test.toml");
    let args: Vec<OsString> = [
        "run",
        "--dry-run",
        "--no-kernel-stream",
        "--tick-seconds",
        "0.2",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    let mut child = t
        .cmd(&args, &[("MM_PROFILE", fixture.to_str().unwrap())])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let status = t.data().join("status.json");
    let t0 = std::time::Instant::now();
    while !status.exists() && t0.elapsed().as_secs() < 30 {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(status.exists(), "the supervisor wrote no status.json");
    assert!(
        child.try_wait().unwrap().is_none(),
        "the supervisor ended by itself"
    );
    let pid = rustix::process::Pid::from_child(&child);
    rustix::process::kill_process(pid, rustix::process::Signal::INT).unwrap();
    let t1 = std::time::Instant::now();
    let rc = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st.code();
        }
        assert!(t1.elapsed().as_secs() < 20, "no exit after SIGINT");
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert_eq!(
        rc,
        Some(2),
        "Python: KeyboardInterrupt, exit 2 (not a death by signal)"
    );
}

#[test]
fn b6_on_and_unpin_stop_when_the_removal_fails() {
    use std::os::unix::fs::PermissionsExt;
    let t = Tmp::new("b6");
    write(&t.data().join("settings.toml"), "");
    write(
        &t.data().join("off.json"),
        "{\"off\": true, \"since\": \"x\", \"reason\": \"r\"}",
    );
    write(
        &t.data().join("override.json"),
        "{\"slots\": 2, \"until\": 9999999999, \"reason\": \"r\"}",
    );
    let set = |mode: u32| {
        std::fs::set_permissions(t.data(), std::fs::Permissions::from_mode(mode)).unwrap()
    };
    set(0o555);
    let on = t.mm(&["on"]);
    let unpin = t.mm(&["slots", "unpin"]);
    set(0o755);
    // Python d0fe3fe (live-risks Addendum 2): the guard is checked again after the removal: E_CLEAR, exit 2
    assert_eq!(on.0, 2, "{on:?}");
    assert!(
        first(&on.1)
            .starts_with("E_CLEAR off.json was not removed (PermissionError); actions stay off"),
        "{on:?}"
    );
    assert_eq!(unpin.0, 2, "{unpin:?}");
    assert!(
        first(&unpin.1).starts_with("E_WRITE cannot remove "),
        "{unpin:?}"
    );
    assert!(t.data().join("off.json").exists());
    assert!(t.data().join("override.json").exists());
}

#[test]
fn b7_a_status_the_port_rejects_is_an_error() {
    let t = Tmp::new("b7");
    write(
        &t.data().join("status.json"),
        "{\"time\": NaN, \"state\": \"RED\"}",
    );
    for args in [&["status"][..], &["place", "--kind", "other"][..]] {
        let (rc, out) = t.mm(args);
        assert_eq!(rc, 2, "{args:?} {out:?}");
        assert!(
            first(&out).starts_with("E_JSON_NUMBER "),
            "{args:?} {out:?}"
        );
    }
}

#[test]
fn b9_status_age_is_an_exact_int_or_an_error() {
    let t = Tmp::new("b9");
    write(
        &t.data().join("status.json"),
        "{\"time\": -100000000000000000000, \"state\": \"GREEN\"}",
    );
    let (rc, out) = t.mm(&["status", "--json"]);
    assert_eq!(rc, 3, "{out:?}");
    let line = first(&out);
    let at = line.find("\"status_age_s\": ").unwrap() + "\"status_age_s\": ".len();
    let num: String = line[at..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    assert!(
        num.len() == 21 && num.starts_with("10000000000"), // round(now + 1e20): an exact 21-digit int, never null
        "{line}"
    );
    write(
        &t.data().join("status.json"),
        "{\"time\": \"-inf\", \"state\": \"GREEN\"}",
    );
    let (rc, out) = t.mm(&["status"]);
    assert_eq!(
        (rc, first(&out)),
        (
            2,
            "E_VALUE cannot convert float infinity to integer; fix: correct the time in the file"
        )
    );
}

#[test]
fn b10_explain_fails_on_a_time_it_cannot_show() {
    let t = Tmp::new("b10");
    let state = |first: &str| {
        format!(
            "{{\"active\": {{\"X\": {{\"key\": \"X\", \"name\": \"X\", \"level\": \"INFO\", \"text\": \"t\", \
             \"first\": {first}, \"last\": 1, \"count\": 1}}}}, \"acks\": {{}}}}"
        )
    };
    write(&t.data().join("alerts-state.json"), &state("253402300800"));
    let (rc, out) = t.mm(&["explain", "X", "--json"]);
    assert_eq!(rc, 2, "{out:?}");
    assert!(first(&out).starts_with("E_TIME "), "{out:?}");
    write(&t.data().join("alerts-state.json"), &state("\"soon\""));
    let (rc, out) = t.mm(&["explain", "X"]);
    assert_eq!(rc, 2, "{out:?}");
    assert!(first(&out).starts_with("E_VALUE "), "{out:?}");
    write(&t.data().join("alerts-state.json"), &state("1"));
    let (rc, out) = t.mm(&["explain", "X"]);
    assert_eq!(rc, 0, "{out:?}");
}

#[test]
fn b11_a_big_valid_integer_reaches_the_range_check() {
    let t = Tmp::new("b11");
    let (rc, out) = t.mm(&["serve", "--port", "9223372036854775808"]);
    assert_eq!(
        (rc, first(&out)),
        (
            2,
            "E_RANGE serve needs a loopback IP and port 1..65535; fix: mm help"
        )
    );
    let (rc, out) = t.mm(&["serve", "--port", "x9"]);
    assert_eq!(
        (rc, first(&out)),
        (2, "E_USAGE --port 'x9' is not valid; fix: mm help")
    );
    let (rc, out) = t.mm(&["slots", "pin", "99999999999999999999", "--minutes", "5"]);
    assert_eq!(rc, 2, "{out:?}");
    assert!(
        first(&out).starts_with("E_RANGE slots 99999999999999999999 outside "),
        "{out:?}"
    );
    let (rc, out) = t.mm(&[
        "notify",
        "grant",
        "a",
        "--per-hour",
        "1_000_000_000_000_000_000_000",
    ]);
    assert_eq!(rc, 2, "{out:?}");
    assert!(
        first(&out).starts_with("E_RANGE --per-hour must be a whole number from 1 to 60"),
        "{out:?}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn s1_s3_the_services_carry_mm_code_and_check_names_a_binary_plist() {
    let t = Tmp::new("s1");
    let (rc, out) = t.mm(&["install"]);
    assert_eq!(rc, 0, "{out:?}");
    let agents = t.root.join("home/Library/LaunchAgents");
    let sup = agents.join(format!("{}.plist", mm_base::DEFAULT_LABEL_PREFIX));
    let text = std::fs::read_to_string(&sup).unwrap();
    let want = format!(
        "<key>MM_CODE</key>\n\t\t<string>{}</string>",
        code().display()
    );
    assert!(text.contains(&want), "{text}");
    // S3: a binary plist is an E_PLIST line, never a silent skip
    write(&sup, "bplist00\u{1}\u{2}");
    let (rc, out) = t.mm(&["check"]);
    assert_eq!(rc, 1, "{out:?}");
    let line = format!(
        "E_PLIST cannot check a binary plist: {}; fix: run mm install again",
        sup.display()
    );
    assert!(out.contains(&line), "{out:?}");
}

#[test]
fn b7_an_unreadable_off_or_safe_file_is_shown_and_mm_on_ends_it() {
    use std::os::unix::fs::PermissionsExt;
    let t = Tmp::new("b7off");
    write(
        &t.data().join("status.json"),
        "{\"time\": 1, \"state\": \"GREEN\"}",
    );
    let off = t.data().join("off.json");
    // Python d0fe3fe (live-risks Fix 1): a broken off.json is the switch ON, and mm status names its problem
    // (broken=, also in --json), never "off=no"; the exit code is the usual one (3: this status.json is stale)
    write(&off, "{");
    let (rc, out) = t.mm(&["status"]);
    assert_eq!(rc, 3, "{out:?}");
    assert!(
        out.join("\n")
            .contains("broken=\"off.json: cannot be read (JSONDecodeError)\""),
        "{out:?}"
    );
    // unreadable: the same, with the OSError class
    write(&off, "{\"off\": true}");
    std::fs::set_permissions(&off, std::fs::Permissions::from_mode(0o000)).unwrap();
    let (rc, out) = t.mm(&["status"]);
    std::fs::set_permissions(&off, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(rc, 3, "{out:?}");
    assert!(
        out.join("\n")
            .contains("broken=\"off.json: cannot be read (PermissionError)\""),
        "{out:?}"
    );
    // a malformed safe.json: mm on removes it unread (the owner's way back) and says safe mode was cleared
    std::fs::remove_file(&off).unwrap();
    let safe = t.data().join("safe.json");
    write(&safe, "{");
    let (rc, out) = t.mm(&["on"]);
    assert_eq!(rc, 0, "{out:?}");
    assert_eq!(first(&out), "actions=on safe=cleared", "{out:?}");
    assert!(!safe.exists());
}

/// R6 fix 1 (item 7): `mm check` lists each TOML date or time in an own_files rule as Python does
/// (`json.dumps(n, default=repr)`), as a name of the wrong kind, and never stops on it.
#[test]
fn r6_check_reports_toml_dates_in_own_files_as_python() {
    let rel = "; fix: use a name relative to the data folder, inside it";
    let ty = "; fix: correct its type (README.md, Profile)";
    let run = |fields: &str| {
        let t = Tmp::new("r6dates");
        write(
            &t.root.join("profile.toml"),
            &format!(
                "name = \"t\"\nmachine_id = \"test-machine\"\n\n[[deletes.rules]]\nid = \"S1\"\ntype = \
                 \"own_files\"\n{fields}\n"
            ),
        );
        let (rc, out) = t.mm(&["check"]);
        let lines: Vec<String> = out
            .iter()
            .filter_map(|l| l.strip_prefix("E_PROFILE deletes rule S1: "))
            .map(String::from)
            .collect();
        (rc, lines, out)
    };
    let (rc, lines, out) = run(
        "files = [1979-05-27,07:32:00,1979-05-27T07:32:00Z,1979-05-27T07:32:00,[1979-05-27],\"good\"]",
    );
    let values = [
        r#""datetime.date(1979, 5, 27)""#,
        r#""datetime.time(7, 32)""#,
        r#""datetime.datetime(1979, 5, 27, 7, 32, tzinfo=datetime.timezone.utc)""#,
        r#""datetime.datetime(1979, 5, 27, 7, 32)""#,
        r#"["datetime.date(1979, 5, 27)"]"#,
    ];
    assert_eq!(
        lines,
        values.map(|v| format!("files {v} is not a text name{rel}")),
        "{out:?}"
    );
    assert_eq!(rc, 1, "{out:?}");
    let (rc, lines, out) = run("slot_dir = 1979-05-27\nslot_pattern = 07:32:00");
    assert_eq!(
        lines,
        [
            "slot_dir is not a name",
            "slot_pattern is not a text pattern"
        ]
        .map(|l| format!("{l}{ty}")),
        "{out:?}"
    );
    assert_eq!(rc, 1, "{out:?}");
}
