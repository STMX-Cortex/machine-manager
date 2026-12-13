// SPDX-License-Identifier: Apache-2.0
//! fs, profile and paths in temporary folders (the behaviour of mmcore's files, locks and profile).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)] // test code (PORT.md)

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use mm_base::{fs, paths, profile, text};
use serde_json::{Value, json};

fn temp(tag: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!("mm-c0-files-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    base
}

#[test]
fn atomic_writes() {
    let dir = temp("atomic");
    let t = dir.join("a").join("b.json");
    fs::write_atomic(&t, "one").unwrap();
    assert_eq!(std::fs::read_to_string(&t).unwrap(), "one");
    // a link at the old fixed temporary name is never followed (R1 S1)
    let victim = dir.join("victim");
    std::fs::write(&victim, "keep").unwrap();
    let fixed = dir
        .join("a")
        .join(format!(".b.json.{}.tmp", std::process::id()));
    std::os::unix::fs::symlink(&victim, &fixed).unwrap();
    fs::write_atomic(&t, "one again").unwrap();
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
    assert_eq!(std::fs::read_to_string(&t).unwrap(), "one again");
    std::fs::remove_file(&fixed).unwrap();
    // the ordinary writer's final mode is 0o666 less the umask: the same as a plain new file
    let plain = dir.join("a").join("plain");
    std::fs::write(&plain, "").unwrap();
    let want = std::fs::metadata(&plain).unwrap().permissions().mode() & 0o777;
    std::fs::remove_file(&plain).unwrap();
    assert_eq!(
        std::fs::metadata(&t).unwrap().permissions().mode() & 0o777,
        want
    );
    fs::write_atomic_mode(&t, "two", 0o640).unwrap();
    assert_eq!(std::fs::read_to_string(&t).unwrap(), "two");
    assert_eq!(
        std::fs::metadata(&t).unwrap().permissions().mode() & 0o777,
        0o640
    );
    let left: Vec<_> = std::fs::read_dir(dir.join("a")).unwrap().collect();
    assert_eq!(left.len(), 1, "no temporary file left");
    assert_eq!(fs::read_json(&t), None);
    fs::write_atomic(&t, "{\"a\": [1, 2.0]}").unwrap();
    assert_eq!(fs::read_json(&t), Some(json!({"a": [1, 2.0]})));
    assert_eq!(fs::read_json(&dir.join("missing")), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn append_and_rotate() {
    let dir = temp("append");
    let log = dir.join("x.log");
    fs::append_line(&log, "a|b\n", 10).unwrap();
    fs::append_line(&log, "c", 10).unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "a?b\nc\n");
    fs::append_line(&log, "0123456789", 3).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("x.log.1")).unwrap(),
        "a?b\nc\n"
    );
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "0123456789\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lock_is_exclusive_with_timeout() {
    let dir = temp("lock");
    let p = dir.join("state").join("alerts.lock");
    let held = fs::Locked::new(&p).unwrap();
    let e = fs::Locked::acquire(&p, 0.1).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
    assert_eq!(e.to_string(), format!("lock busy: {}", p.display()));
    drop(held);
    assert!(fs::Locked::acquire(&p, 0.1).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn profiles() {
    let dir = temp("profile");
    let missing = dir.join("none.toml");
    let e = profile::load_profile(Some(&missing)).unwrap_err();
    assert_eq!(
        e.to_string(),
        format!(
            "E_PROFILE profile not found: {}; fix: mm init --profile <name>",
            missing.display()
        )
    );
    let f = dir.join("p.toml");
    std::fs::write(&f, "machine_id = \"m\"\n").unwrap();
    assert_eq!(
        profile::load_profile(Some(&f)).unwrap_err().to_string(),
        format!(
            "E_PROFILE profile has no name: {}; fix: add name = \"<project>\"",
            f.display()
        )
    );
    std::fs::write(&f, "name = \"w\"\ntext_line_max = 10\n").unwrap();
    assert_eq!(
        profile::load_profile(Some(&f)).unwrap_err().what,
        format!(
            "text_line_max must be a whole number from 256 to 1048576: {}",
            f.display()
        )
    );
    std::fs::write(
        &f,
        "name = \"w\"\ntext_line_max = 300\n[names]\nowner = \"o\"\n[queue]\nx = 1\n",
    )
    .unwrap();
    let p = profile::load_profile(Some(&f)).unwrap();
    assert_eq!(text::text_line_max(), 300);
    text::set_text_line_max(text::TEXT_LINE_MAX_DEFAULT);
    assert_eq!(p["names"]["owner"], json!("o"));
    assert_eq!(p["names"]["recipient"], json!("the recipient"));
    assert_eq!(p["queue"], json!({"x": 1}));
    assert_eq!(p["_file"], json!(f.to_string_lossy()));
    std::fs::write(&f, "name = [\n").unwrap();
    let e = profile::load_profile(Some(&f)).unwrap_err();
    assert!(
        e.what
            .starts_with(&format!("profile unreadable: {}: ", f.display())),
        "{e}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn data_paths_and_args() {
    // the only test in this binary that sets the environment overrides
    let dir = temp("paths");
    let argv: Vec<String> = ["mm", "--data", dir.to_str().unwrap(), "status", "--profile"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(
        profile::take_data_arg(&argv),
        vec!["mm", "status", "--profile"]
    );
    assert_eq!(paths::env_var("MM_DATA").as_deref(), dir.to_str());
    assert_eq!(paths::data_dir().unwrap(), dir);
    assert_eq!(
        paths::path(&["state", "x"]).unwrap(),
        dir.join("state").join("x")
    );
    assert_eq!(
        paths::expand("{data}/a{z}", &[("z", "Z")]),
        format!("{}/aZ", dir.display())
    );
    assert!(paths::env_overrides().iter().any(|(k, _)| k == "MM_DATA"));
    assert_eq!(mm_base::settings::off_state().unwrap(), None);
    fs::write_atomic(&dir.join("off.json"), "{\"off\": true, \"reason\": \"r\"}").unwrap();
    assert_eq!(
        mm_base::settings::off_state().unwrap().unwrap()["reason"],
        Value::from("r")
    );
    // a value Python reads but the port rejects: an error, never "no off record" (PORT.md, JSON numbers)
    fs::write_atomic(&dir.join("off.json"), "{\"off\": NaN}").unwrap();
    assert_eq!(
        mm_base::settings::off_state().unwrap_err().code,
        "E_JSON_NUMBER"
    );
    assert_eq!(fs::read_json(&dir.join("off.json")), None);
    assert_eq!(
        fs::read_json_checked(&dir.join("off.json"))
            .unwrap_err()
            .code,
        "E_JSON_NUMBER"
    );
    // a damaged or unreadable control file is an error, never "no record" (R3a B1; Python reads it as absent)
    let off = dir.join("off.json");
    fs::write_atomic(&off, "{\"off\": tru").unwrap();
    let e = mm_base::settings::off_state().unwrap_err();
    assert_eq!(e.code, "E_JSON");
    assert!(
        e.what.starts_with(&format!("{}: Expecting", off.display())),
        "{}",
        e.what
    );
    fs::write_atomic(&off, "{").unwrap();
    assert_eq!(mm_base::settings::off_state().unwrap_err().code, "E_JSON");
    fs::write_atomic(&off, "").unwrap();
    assert_eq!(mm_base::settings::off_state().unwrap_err().code, "E_JSON");
    std::fs::write(&off, b"{\"off\": \"\xff\"}").unwrap();
    let e = mm_base::settings::off_state().unwrap_err();
    assert_eq!(
        (e.code.as_str(), e.what.ends_with("not UTF-8 text (byte 9)")),
        ("E_JSON", true),
        "{}",
        e.what
    );
    fs::write_atomic(&off, "[\"\\ud800\"]").unwrap();
    assert_eq!(
        mm_base::settings::off_state().unwrap_err().code,
        "E_JSON_UNICODE"
    );
    fs::write_atomic(&off, "{\"off\": 1e400}").unwrap();
    assert_eq!(
        mm_base::settings::off_state().unwrap_err().code,
        "E_JSON_NUMBER"
    );
    // unreadable: mode 000 (as the owner; root reads it anyway), and a folder in its place
    fs::write_atomic(&off, "{\"off\": true}").unwrap();
    std::fs::set_permissions(&off, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
    if std::fs::read(&off).is_err() {
        let e = mm_base::settings::off_state().unwrap_err();
        assert_eq!(e.code, "E_READ");
        assert!(
            e.what.starts_with("[Errno 13] Permission denied: '"),
            "{}",
            e.what
        );
    }
    std::fs::remove_file(&off).unwrap();
    std::fs::create_dir(&off).unwrap();
    let e = mm_base::settings::off_state().unwrap_err();
    assert!(
        e.code == "E_READ" && e.what.starts_with("[Errno 21] Is a directory"),
        "{}",
        e.what
    );
    std::fs::remove_dir(&off).unwrap();
    assert_eq!(mm_base::settings::off_state().unwrap(), None); // missing: the only None
    assert_eq!(fs::read_json_control(&off).unwrap(), None);
    // valid JSON of the wrong shape: an error, never "no record" (R4 B2; Python reads it as absent)
    for bad in [
        "[1]",
        "[]",
        "7",
        "null",
        "{}",
        "{\"off\": 1}",
        "{\"off\": null}",
        "{\"off\": \"yes\"}",
        "{\"off\": []}",
    ] {
        fs::write_atomic(&off, bad).unwrap();
        assert_eq!(
            mm_base::settings::off_state().unwrap_err().code,
            "E_CONTROL",
            "{bad}"
        );
    }
    fs::write_atomic(&off, "{\"off\": false}").unwrap();
    assert_eq!(mm_base::settings::off_state().unwrap(), None);
    std::fs::remove_file(&off).unwrap();
    fs::write_atomic(&dir.join("safe.json"), "{").unwrap();
    assert_eq!(mm_base::settings::safe_state().unwrap_err().code, "E_JSON");
    fs::write_atomic(&dir.join("safe.json"), "{\"safe\": []}").unwrap();
    let e = mm_base::settings::safe_state().unwrap_err();
    assert!(
        e.code == "E_CONTROL" && e.what.ends_with("\"safe\" is not true or false"),
        "{}",
        e.what
    );
    fs::write_atomic(&dir.join("safe.json"), "{\"safe\": false}").unwrap();
    assert_eq!(mm_base::settings::safe_state().unwrap(), None);
    paths::set_env("MM_PROFILE", "work");
    assert!(
        paths::profile_file()
            .unwrap()
            .ends_with("profiles/work.toml")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn realpath_matches_python() {
    // tests/data/realpath_cases.json: Python 3.14's os.path.realpath in the same fixture
    let data: Value = serde_json::from_str(include_str!("data/realpath_cases.json")).unwrap();
    let dir = temp("realpath");
    let root = std::fs::canonicalize(&dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    for item in data["fixture"].as_array().unwrap() {
        let p = format!("{root}/{}", item[1].as_str().unwrap());
        match item[0].as_str().unwrap() {
            "dir" => std::fs::create_dir(&p).unwrap(),
            "file" => std::fs::write(&p, "").unwrap(),
            _ => std::os::unix::fs::symlink(item[2].as_str().unwrap().replace("{root}", &root), &p)
                .unwrap(),
        }
    }
    for c in data["cases"].as_array().unwrap() {
        let q = c["query"].as_str().unwrap();
        let full = if q.starts_with('/') {
            q.to_string()
        } else {
            format!("{root}/{q}")
        };
        let want = c["expected"].as_str().unwrap().replace("{root}", &root);
        assert_eq!(paths::realpath(&full), want, "query {q:?}");
    }
    // the test-mode slots guard sees an alias, a missing final target and a dangling final link (R1 B1)
    let real = format!("{root}/real/slots");
    for alias in [
        format!("{root}/link/../slots"),
        format!("{root}/real/sub/back"),
        format!("{root}/rel/../slots"),
    ] {
        let mut flat = mm_base::settings::defaults();
        flat.insert("mode.slot_writes".into(), json!("test"));
        flat.insert("mode.slots_file".into(), json!(alias));
        assert_eq!(
            mm_base::settings::validate(&flat, Some(std::path::Path::new(&real))),
            vec!["mode.slot_writes test must not name the real gates/slots"],
            "{alias}"
        );
    }
    let missing = format!("{root}/real/missing");
    let mut flat = mm_base::settings::defaults();
    flat.insert("mode.slot_writes".into(), json!("test"));
    flat.insert("mode.slots_file".into(), json!(format!("{root}/dangling")));
    assert_eq!(
        mm_base::settings::validate(&flat, Some(std::path::Path::new(&missing))),
        vec!["mode.slot_writes test must not name the real gates/slots"]
    );
    flat.insert(
        "mode.slots_file".into(),
        json!(format!("{root}/real/sub/../missing")),
    );
    assert_eq!(
        mm_base::settings::validate(&flat, Some(std::path::Path::new(&missing))).len(),
        1
    );
    flat.insert(
        "mode.slots_file".into(),
        json!(format!("{root}/real/other")),
    );
    assert!(mm_base::settings::validate(&flat, Some(std::path::Path::new(&missing))).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
