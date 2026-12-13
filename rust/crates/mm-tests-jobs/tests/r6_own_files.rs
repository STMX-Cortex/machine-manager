// SPDX-License-Identifier: Apache-2.0
//! own_files validation, KEEP evidence, and independent file/slot processing.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
use mm_base::fs::{DeleteLine, parse_delete_line};
use mm_tests_jobs::{
    api::{RunArgs, jobs},
    *,
};
use serde_json::{Value, json};
use std::{os::unix::fs::symlink, path::Path};

fn run(data: &Path, fields: Value, enabled: bool) -> Vec<DeleteLine> {
    let mut rule = json!({"id":"S1","type":"own_files"});
    rule.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    let cfg = json!({"rules":[rule],"cleanup":[],"protected_roots":[],"forbidden_parts":[".records",".ssh"]});
    let tmp = s(data);
    let result = jobs::run_all(RunArgs {
        s: &base_settings(&[]),
        cfg: &cfg,
        data,
        extra: &[("user_tmp", &tmp)],
        enabled,
        procs: Box::new(|| Some(vec![])),
        live_spec: &json!({"names":[],"suffixes":[],"path_regexes":[]}),
        mid: "fixture",
    });
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    result
        .lines
        .iter()
        .map(|l| parse_delete_line(l).unwrap().unwrap())
        .filter(|r| r.rule == "S1")
        .collect()
}
fn old_file(p: &Path) {
    write(p, "fixture");
    set_time(p, old());
}

#[test]
fn valid_rotations_and_nested_slots_are_removed_only_when_old() {
    let td = TempData::new("r6-good");
    let slots = td.data.join("history/evidence");
    make(&slots.join("01"));
    make_with(&slots.join("02"), &["young"], now());
    let names = [
        "metrics.csv.1",
        "alerts.jsonl.1",
        "deletes.log.1",
        "state/decisions.log.1",
        "old..log",
    ];
    for name in names {
        old_file(&td.data.join(name));
    }
    let alias = td.root.join("alias");
    symlink(&td.data, &alias).unwrap();
    let rows = run(
        &alias,
        json!({"files":names,"slot_dir":"history/evidence"}),
        true,
    );
    assert_eq!(
        rows.iter().filter(|r| r.verb == "DELETE").count(),
        6,
        "{rows:?}"
    );
    assert!(slots.join("02/young").exists());
    assert!(!slots.join("01").exists());
    for name in names {
        assert!(!td.data.join(name).exists());
    }
}

#[test]
fn each_invalid_file_has_its_own_guard_and_valid_names_still_run() {
    let td = TempData::new("r6-names");
    let retained = td.data.join("retained");
    old_file(&retained);
    let absolute = s(&real(&retained));
    let cases = [
        (absolute.as_str(), "is an absolute name"),
        ("../unused", "has a .. part"),
        ("state/../retained", "has a .. part"),
        ("", "is an empty name"),
        (".", "has a . or empty part"),
        ("state/./x", "has a . or empty part"),
        ("state//x", "has a . or empty part"),
        ("state/", "has a . or empty part"),
        ("state\0/x", "has a NUL character"),
    ];
    for enabled in [false, true] {
        for (bad, why) in cases {
            let good = td.data.join("state/good.log");
            old_file(&good);
            let rows = run(&td.data, json!({"files":[bad,"state/good.log"]}), enabled);
            assert!(retained.exists(), "{bad:?}");
            assert_eq!(good.exists(), !enabled, "{rows:?}");
            assert_eq!(rows.len(), 2, "{bad:?} {rows:?}");
            let guard = format!("refused: files name {why}");
            assert!(
                rows.iter().any(|r| r.verb == "KEEP" && r.guard == guard),
                "{bad:?} {rows:?}"
            );
            assert!(rows.iter().any(
                |r| r.verb == if enabled { "DELETE" } else { "WOULD-DELETE" }
                    && r.path.ends_with("state/good.log")
            ));
        }
    }
}

#[test]
fn invalid_slot_dir_or_pattern_keeps_the_slots_but_runs_the_files() {
    for (key, bad, reason) in [
        ("slot_dir", json!(7), "is not a name"),
        ("slot_dir", json!(null), "is not a name"),
        ("slot_dir", json!(""), "is an empty name"),
        ("slot_dir", json!("state/../evidence"), "has a .. part"),
        ("slot_dir", json!("evi\0dence"), "has a NUL character"),
        ("slot_pattern", json!([]), "is not a text pattern"),
        ("slot_pattern", json!(null), "is not a text pattern"),
    ] {
        let td = TempData::new("r6-slot-rule");
        make(&td.data.join("evidence/01"));
        old_file(&td.data.join("good"));
        let rows = run(&td.data, json!({(key):bad,"files":["good"]}), true);
        assert!(td.data.join("evidence/01").is_dir());
        assert!(!td.data.join("good").exists());
        assert_eq!(
            rows.iter()
                .filter(|r| r.verb == "KEEP" && r.guard == format!("refused: {key} {reason}"))
                .count(),
            1,
            "{rows:?}"
        );
    }
}

#[test]
fn malformed_files_field_leaves_slots_running_and_is_never_iterated_as_names() {
    for bad in [
        json!("abc"),
        json!(5),
        json!({"a":1}),
        Value::Null,
        json!(true),
    ] {
        let td = TempData::new("r6-bad-files");
        for name in ["a", "b", "c", "abc"] {
            old_file(&td.data.join(name));
        }
        make(&td.data.join("evidence/01"));
        let rows = run(&td.data, json!({"files":bad}), true);
        for name in ["a", "b", "c", "abc"] {
            assert!(td.data.join(name).exists());
        }
        assert!(!td.data.join("evidence/01").exists());
        assert!(
            rows.iter()
                .any(|r| r.verb == "KEEP" && r.guard == "refused: files is not a list of names"),
            "{rows:?}"
        );
    }
}

#[test]
fn linked_file_and_parent_directory_are_refused() {
    let td = TempData::new("r6-linked");
    old_file(&td.data.join("state/original"));
    symlink(td.data.join("state"), td.data.join("linked-dir")).unwrap();
    symlink(td.data.join("state/original"), td.data.join("linked-file")).unwrap();
    let rows = run(
        &td.data,
        json!({"files":["linked-dir/original","linked-file"]}),
        true,
    );
    assert!(td.data.join("state/original").exists());
    for name in ["linked-dir", "linked-file"] {
        let guard = format!(
            "refused: files name is a link inside the data folder: {}/{name}",
            real(&td.data).display()
        );
        assert!(
            rows.iter().any(|r| r.verb == "KEEP" && r.guard == guard),
            "{rows:?}"
        );
    }
}

#[test]
fn slots_with_links_get_explicit_keep_lines_while_plain_siblings_are_processed() {
    let td = TempData::new("r6-slot-links");
    let dir = td.data.join("evidence");
    let nested = dir.join("01/sub/deeper");
    make(&nested);
    old_file(&td.root.join("marker"));
    symlink(td.root.join("marker"), nested.join("link")).unwrap();
    age(&dir.join("01"), old());
    symlink(&nested, dir.join("02")).unwrap();
    make(&dir.join("03"));
    let rows = run(&td.data, json!({"files":[]}), true);
    assert!(nested.join("link").is_symlink());
    assert!(dir.join("02").is_symlink());
    assert!(!dir.join("03").exists());
    assert_eq!(read(&td.root.join("marker")), "fixture");
    for (name, guard) in [
        (
            "01",
            format!("refused: holds a link: {}/link", real(&nested).display()),
        ),
        ("02", "refused: slot is a link".into()),
    ] {
        assert!(
            rows.iter()
                .any(|r| r.verb == "KEEP" && r.path.ends_with(name) && r.guard == guard),
            "{rows:?}"
        );
    }
}

#[test]
fn one_oversize_or_wrong_type_name_does_not_end_the_pass() {
    let td = TempData::new("r6-continuation");
    old_file(&td.data.join("after"));
    make(&td.data.join("evidence/01"));
    let rows = run(
        &td.data,
        json!({"files":["x".repeat(300),7,"missing","after"]}),
        true,
    );
    assert_eq!(
        rows.iter()
            .filter(|r| r.verb == "KEEP" && r.guard.starts_with("refused: "))
            .count(),
        2,
        "{rows:?}"
    );
    assert!(!td.data.join("after").exists());
    assert!(!td.data.join("evidence/01").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn non_utf8_directory_entry_is_escaped_in_a_utf8_log() {
    use std::os::unix::ffi::OsStrExt;
    let td = TempData::new("r6-log");
    make(&td.data.join("evidence/01"));
    let odd = td
        .data
        .join("evidence")
        .join(std::ffi::OsStr::from_bytes(b"0\xff"));
    make(&odd);
    old_file(&td.data.join("après"));
    run(
        &td.data,
        json!({"files":["après"],"slot_pattern":"0*"}),
        true,
    );
    let log = std::fs::read_to_string(td.data.join("deletes.log")).unwrap();
    assert_eq!(
        log.lines()
            .filter(|l| l.contains(r"evidence/0\udcff"))
            .count(),
        1,
        "{log}"
    );
    assert!(log.contains("après"));
    assert!(!td.data.join("après").exists() && !td.data.join("evidence/01").exists());
}

#[test]
fn an_absolute_or_linked_slot_directory_gives_one_keep_and_never_claims_its_slots() {
    for enabled in [false, true] {
        for link in [false, true] {
            let td = TempData::new("r6-slot-root");
            let dir = td.root.join("archive");
            make(&dir.join("01"));
            make(&dir.join("02"));
            old_file(&td.data.join("old.log"));
            let (slot, why) = if link {
                let alias = td.data.join("archive");
                symlink(&dir, &alias).unwrap();
                (
                    "archive".into(),
                    format!(
                        "is a link inside the data folder: {}/archive",
                        real(&td.data).display()
                    ),
                )
            } else {
                (s(&dir), "is an absolute name".into())
            };
            let rows = run(
                &td.data,
                json!({"slot_dir":slot,"files":["old.log"]}),
                enabled,
            );
            assert!(dir.join("01/a.o").exists() && dir.join("02/a.o").exists());
            assert_eq!(td.data.join("old.log").exists(), !enabled);
            assert_eq!(rows.len(), 2, "{rows:?}");
            assert_eq!(
                rows.iter()
                    .filter(|r| r.verb == "KEEP" && r.guard == format!("refused: slot_dir {why}"))
                    .count(),
                1,
                "{rows:?}"
            );
        }
    }
}

#[test]
fn an_unreadable_slot_keeps_its_contents_and_other_slots_are_processed() {
    use std::{fs, os::unix::fs::PermissionsExt};
    if rustix::process::geteuid().is_root() {
        return;
    }
    let td = TempData::new("r6-slot-permission");
    let slots = td.data.join("evidence");
    for leaf in ["01", "02", "03"] {
        make(&slots.join(leaf));
    }
    let unreadable = slots.join("02");
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
    let rows = run(&td.data, json!({}), true);
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(unreadable.join("a.o").exists());
    assert!(!slots.join("01").exists() && !slots.join("03").exists());
    assert!(
        rows.iter()
            .any(|r| r.verb == "KEEP" && r.path.ends_with("/02") && !r.guard.is_empty()),
        "{rows:?}"
    );
}

fn toml_rule(td: &TempData, field: &str) -> Value {
    td.profile_with(&format!(
        "\n[[deletes.rules]]\nid = \"S1\"\ntype = \"own_files\"\n{field}\n"
    ));
    let profile = td.profile();
    let rules = profile["deletes"]["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 1);
    rules[0].clone()
}

#[test]
fn review_toml_date_in_files_keeps_the_named_entry() {
    let td = TempData::new("r6-date-file");
    let candidate = td.data.join("2001-01-02");
    old_file(&candidate);
    let rule = toml_rule(&td, "files = [2001-01-02]");
    let rows = run(&td.data, rule, true);
    assert!(candidate.is_file(), "{rows:?}");
    assert_eq!(read(&candidate), "fixture");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].verb, "KEEP");
    assert_eq!(rows[0].guard, "refused: files name is not a text name");
}

#[test]
fn review_toml_date_in_slot_dir_keeps_its_old_slot() {
    let td = TempData::new("r6-date-dir");
    let slot = make(&td.data.join("2001-01-02/01"));
    let rule = toml_rule(&td, "slot_dir = 2001-01-02");
    let rows = run(&td.data, rule, true);
    assert!(slot.join("a.o").is_file(), "{rows:?}");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].verb, "KEEP");
    assert_eq!(rows[0].guard, "refused: slot_dir is not a name");
}

#[cfg(target_os = "linux")]
#[test]
fn review_non_utf8_data_folder_keeps_the_rule_and_both_folders() {
    use std::{ffi::OsStr, fs, os::unix::ffi::OsStrExt};
    let td = TempData::new("r6-data-identity");
    let raw = td.root.join(OsStr::from_bytes(b"root-\xff"));
    let replacement = td.root.join("root-\u{fffd}");
    fs::create_dir(&raw).unwrap();
    fs::create_dir(&replacement).unwrap();
    old_file(&raw.join("rotation"));
    old_file(&replacement.join("sibling-only"));
    let alias = td.root.join("data-alias");
    symlink(&raw, &alias).unwrap();
    let log = alias.join("deletes.log");
    assert_refused_pass(Some(&alias), &log);
    assert!(!log.exists());
    assert_eq!(read(&raw.join("rotation")), "fixture");
    assert_eq!(read(&replacement.join("sibling-only")), "fixture");
}

#[cfg(target_os = "linux")]
#[test]
fn review_raw_slot_link_gets_one_keep_with_its_escaped_name() {
    use std::{ffi::OsStr, fs, os::unix::ffi::OsStrExt};
    let td = TempData::new("r6-slot-bytes");
    let slots = td.data.join("evidence");
    fs::create_dir(&slots).unwrap();
    let target = make(&td.root.join("target"));
    let link = slots.join(OsStr::from_bytes(b"0\xff"));
    symlink(&target, &link).unwrap();
    let rows = run(&td.data, json!({"slot_pattern":"0*","files":[]}), true);
    let expected = format!(r"{}/0\udcff", real(&slots).display());
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].verb, "KEEP");
    assert_eq!(rows[0].path, expected);
    assert_eq!(rows[0].guard, "refused: slot is a link");
    let log = fs::read_to_string(td.data.join("deletes.log")).unwrap();
    assert!(log.contains(&expected), "{log}");
    assert!(link.is_symlink() && target.join("a.o").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn recheck_case_alias_of_the_data_folder_processes_its_rotation() -> std::io::Result<()> {
    use std::{fs, os::unix::fs::MetadataExt};
    let td = TempData::new("r6-case-alias");
    let actual = td.root.join("CaseFolder");
    let configured = td.root.join("casefolder");
    fs::create_dir(&actual).unwrap();
    let identity = fs::metadata(&actual).unwrap();
    let alias = match fs::metadata(&configured) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("SKIP: temporary folder is case-sensitive");
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    assert_eq!((identity.dev(), identity.ino()), (alias.dev(), alias.ino()));
    let rotation = actual.join("old.log");
    old_file(&rotation);
    let rows = run(&configured, json!({"files":["old.log"]}), true);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].verb, "DELETE", "{rows:?}");
    assert!(!rotation.exists());
    Ok(())
}

fn explicit_log_pass(
    data: Option<&Path>,
    rule: Value,
    log: &Path,
) -> (Result<(), mm_jobs::JobError>, Vec<String>) {
    use mm_jobs::delete::{Ctx, Run, RunOpts};

    let ctx = Ctx::new(
        &mm_jobs::SYSTEM,
        [("rules".into(), json!([rule]))].into_iter().collect(),
        &[("user_tmp".into(), s(log.parent().unwrap()))],
        data.map(s).as_deref(),
    )
    .unwrap();
    let settings = base_settings(&[]);
    let options = RunOpts {
        enabled: Some(true),
        procs: Some(Box::new(|| Some(Vec::new()))),
        live_spec: Some(Default::default()),
        log_file: Some(log.to_path_buf()),
        mid: Some("fixture".into()),
        ..Default::default()
    };
    let mut pass = Run::new(&settings, &ctx, &mm_jobs::SYSTEM, options).unwrap();
    let outcome = pass.all(None).map(|_| ());
    (outcome, pass.lines)
}

fn assert_refused_pass(data: Option<&Path>, log: &Path) {
    let rule = json!({"id":"S1","type":"own_files","files":["rotation"]});
    let (outcome, lines) = explicit_log_pass(data, rule, log);
    assert_eq!(outcome.unwrap_err().class, "DataFolderRefused");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains(" KEEP rule=- "), "{lines:?}");
    assert!(
        lines[0].contains(" (not in deletes.log: the data folder is refused, the pass failed)"),
        "{lines:?}"
    );
}

#[cfg(target_os = "linux")]
mod recheck_linux {
    use super::*;
    use std::{ffi::OsStr, fs, os::unix::ffi::OsStrExt};

    fn logged_pass(td: &TempData, data: &Path, fields: Value) -> Vec<String> {
        let log = td.root.join("recheck-deletes.log");
        let mut rule = json!({"id":"S1","type":"own_files"});
        rule.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        explicit_log_pass(Some(data), rule, &log).0.unwrap();
        fs::read_to_string(log)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn missing_raw_data_target_gets_one_rule_refusal() {
        let td = TempData::new("r6-missing-root");
        let alias = td.root.join("alias");
        let raw = td.root.join(OsStr::from_bytes(b"data-\xff"));
        let sibling = td.root.join("data-\u{fffd}");
        fs::create_dir(&sibling).unwrap();
        let marker = sibling.join("sibling-marker");
        old_file(&marker);
        symlink(&raw, &alias).unwrap();
        let log = td.root.join("refusal-audit.log");
        assert_refused_pass(Some(&alias), &log);
        assert!(!log.exists(), "refusal created {}", log.display());
        assert!(!raw.exists() && alias.is_symlink());
        assert_eq!(read(&marker), "fixture");
    }

    fn slot(td: &TempData, name: &[u8]) {
        make(&td.data.join("evidence").join(OsStr::from_bytes(name)));
    }

    #[test]
    fn range_across_surrogates_keeps_both_slots_in_python_order() {
        let td = TempData::new("r6-byte-range");
        slot(&td, b"\xff-a");
        slot(&td, b"\xfe-z");
        slot(&td, b"A");
        let rows = logged_pass(
            &td,
            &td.data,
            json!({"slot_pattern":"[\u{d7ff}-\u{e000}]*"}),
        );
        assert_eq!(rows.len(), 2, "{rows:?}");
        for (line, leaf) in rows.iter().zip([r"\udcfe-z", r"\udcff-a"]) {
            assert!(
                line.contains(" KEEP rule=S1 ") && line.contains(&format!("/evidence/{leaf} ")),
                "{line}"
            );
        }
    }

    #[test]
    fn quoted_byte_name_uses_one_surrogate_escape() {
        let td = TempData::new("r6-quoted-byte");
        slot(&td, b"0 \xff");
        let rows = logged_pass(&td, &td.data, json!({"slot_pattern":"0*"}));
        assert_eq!(rows.len(), 1, "{rows:?}");
        let path = format!(r#"path="{}/evidence/0 \udcff""#, real(&td.data).display());
        assert!(
            rows[0].contains(" KEEP rule=S1 ") && rows[0].contains(&path),
            "{rows:?}"
        );
    }

    #[test]
    fn valid_maximum_unicode_scalar_is_logged_unchanged() {
        let td = TempData::new("r6-max-scalar");
        slot(&td, "0\u{10ffff}".as_bytes());
        let rows = logged_pass(&td, &td.data, json!({"slot_pattern":"0*"}));
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].contains("/evidence/0\u{10ffff} "), "{rows:?}");
    }
}

#[test]
fn recheck3_python_quoted_delete_log_path_can_be_read_back() {
    let td = TempData::new("r6-read-delete-log");
    let log = td.data.join("deletes.log");
    // Bytes from mmdelete.Run.log on d0fe3fe. Quoting is required by the space.
    let line = br#"2027-01-15 08:00:00 KEEP rule=S1 path="/fixture/slot \udcff" guard=slot retained machine=fixture v=1
"#;
    std::fs::write(&log, line).unwrap();
    let text = std::fs::read_to_string(&log).unwrap();
    let record = parse_delete_line(&text).unwrap().unwrap();
    assert_eq!(record.path, r"/fixture/slot \udcff");
    assert_eq!(record.time, "2027-01-15 08:00:00");
    assert_eq!((record.verb.as_str(), record.rule.as_str()), ("KEEP", "S1"));
    assert_eq!(record.guard, "slot retained");
    assert_eq!(record.machine_id, "fixture");
    assert_eq!(record.schema_version, 1);
    assert_eq!(record.bytes, None);
}

#[cfg(target_os = "linux")]
#[test]
fn recheck3_root_refusal_reports_keep_to_an_independent_sink() {
    use std::{ffi::OsStr, fs, os::unix::ffi::OsStrExt, process::Command};

    const CHILD: &str = "R6_TEST_CHILD_RAW_DATA";
    if let Some(root) = std::env::var_os(CHILD) {
        let expected = Path::new(&root).join(OsStr::from_bytes(b"data-\xff"));
        assert_eq!(
            std::env::var_os("MM_DATA").as_deref(),
            Some(expected.as_os_str())
        );
        let audit = TempDir::new("r6-refusal-audit");
        let log = audit.path.join("deletes.log");
        assert_refused_pass(None, &log);
        assert!(!log.exists());
        println!("refusal returned one KEEP");
        return;
    }

    let td = TempData::new("r6-refusal-sibling");
    let missing = td.root.join(OsStr::from_bytes(b"data-\xff"));
    let sibling = td.root.join("data-\u{fffd}");
    let current = sibling.join("deletes.log");
    let previous = sibling.join("deletes.log.1");
    write(&current, b"current\0\n");
    write(&previous, b"previous\xff\n");
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "recheck3_root_refusal_reports_keep_to_an_independent_sink",
            "--nocapture",
        ])
        .envs(mm_base::paths::env_overrides())
        .env(CHILD, &td.root)
        .env("MM_DATA", &missing)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("refusal returned one KEEP"), "{stdout}");
    assert!(!missing.exists());
    assert_eq!(names(&sibling), ["deletes.log", "deletes.log.1"]);
    assert_eq!(fs::read(&current).unwrap(), b"current\0\n");
    assert_eq!(fs::read(&previous).unwrap(), b"previous\xff\n");
}

#[test]
fn recheck4_root_refusal_leaves_an_explicit_audit_log_untouched() {
    let td = TempData::new("r6-refusal-log");
    let log = td.root.join("audit.log");
    write(&log, b"existing audit\n");
    let missing = td.root.join("absent");
    assert_refused_pass(Some(&missing), &log);
    assert_eq!(std::fs::read(&log).unwrap(), b"existing audit\n");
    assert!(!missing.exists());
}

#[test]
fn recheck4_two_escaped_bytes_keep_their_spelling_and_bytes() {
    let line =
        r#"2027-01-15 08:00:00 KEEP rule=S1 path="\udcc3\udca9" guard=fixture machine=fixture v=1"#;
    let record = parse_delete_line(line).unwrap().unwrap();
    assert_eq!(record.path_bytes, b"\xc3\xa9");
    assert_eq!(record.path, r"\udcc3\udca9");
}

fn pass_with_default_log(td: &TempData) -> mm_super::DeletePass {
    use mm_super::{DeleteCtx, Deletes, RealDeletes};

    // Two refusal lines exercise error deduplication, with no delete candidates.
    let cfg = json!({"rules":[{"id":"S1","type":"own_files","files":["","."]}],"cleanup":[]});
    let ctx = DeleteCtx {
        cfg: cfg.as_object().unwrap().clone(),
        extra: vec![("user_tmp".into(), s(&td.root))],
    };
    RealDeletes::default()
        .pass(
            &base_settings(&[]),
            &ctx,
            false,
            now(),
            &Default::default(),
            "fixture",
            false,
        )
        .unwrap()
}

#[test]
fn recheck4_fifo_audit_log_reports_one_write_error_within_deadline() {
    const CHILD: &str = "R6_FIFO_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let argv = [
            s(&std::env::current_exe().unwrap()),
            "--exact".into(),
            "recheck4_fifo_audit_log_reports_one_write_error_within_deadline".into(),
            "--nocapture".into(),
        ];
        let result =
            mm_read::run_capture_env(&argv, 30.0, None, None, &[(CHILD.into(), "1".into())]);
        match result {
            mm_read::Captured::Done { rc, stdout, stderr } => {
                assert_eq!(rc, 0, "{}", String::from_utf8_lossy(&stderr));
                assert!(String::from_utf8_lossy(&stdout).contains("1 passed"));
            }
            other => panic!("FIFO test child: {other:?}"),
        }
        return;
    }
    let td = TempData::new("r6-audit-fifo");
    let log = td.data.join("deletes.log");
    mkfifo(&log);
    // An attached reader makes the file-type check independent of a FIFO open blocking.
    use rustix::fs::{Mode, OFlags, open};
    let _reader = open(&log, OFlags::RDONLY | OFlags::NONBLOCK, Mode::empty()).unwrap();
    let pass = pass_with_default_log(&td);
    assert_eq!(pass.errors.len(), 1, "{:?}", pass.errors);
    assert_eq!(pass.errors[0][0], "deletes.log");
    assert!(
        pass.errors[0][1]
            .as_str()
            .unwrap()
            .starts_with("not written: "),
        "{:?}",
        pass.errors
    );
}

#[test]
fn recheck4_audit_log_with_a_second_name_preserves_both_names() {
    use std::fs;
    let td = TempData::new("r6-audit-links");
    let log = td.data.join("deletes.log");
    let archive = td.root.join("archived-audit");
    let before = b"previous audit record\n";
    write(&log, before);
    fs::hard_link(&log, &archive).unwrap();
    let pass = pass_with_default_log(&td);
    assert_eq!(pass.lines.len(), 2, "{:?}", pass.lines);
    let current = fs::read(&log).unwrap();
    let archived = fs::read(&archive).unwrap();
    assert!(
        current == before && archived == before,
        "expected {} bytes, log {} bytes, archive {} bytes",
        before.len(),
        current.len(),
        archived.len()
    );
}

#[test]
fn final_case_missing_root_prevents_a_cache_rule_from_running() {
    use mm_super::{DeleteCtx, Deletes, RealDeletes};
    use mm_tests_jobs::holds::{cache_rule, marker_cache};

    let td = TempData::new("r6-missing-cache-root");
    let (cache, candidates) = marker_cache(&td.root, "fixture-cache", None);
    let ctx = DeleteCtx {
        cfg: [("rules".into(), json!([cache_rule("S5", &cache)]))]
            .into_iter()
            .collect(),
        extra: vec![("user_tmp".into(), s(&td.root))],
    };
    let settings = base_settings(&[]);
    let deletes = RealDeletes::default();
    let at = now();
    let run = |enabled| {
        deletes.pass(
            &settings,
            &ctx,
            enabled,
            at,
            &Default::default(),
            "fixture",
            false,
        )
    };
    let preview = run(false).unwrap();
    assert!(
        preview
            .lines
            .iter()
            .any(|line| line.contains(" WOULD-DELETE rule=S5 ") && line.contains("entries=2")),
        "{:?}",
        preview.lines
    );
    assert!(candidates.iter().all(|p| p.is_file()));

    std::fs::rename(&td.data, td.root.join("saved-data")).unwrap();
    let result = run(true);
    let retained = candidates.iter().filter(|p| p.is_file()).count();
    assert!(
        result.is_err() && retained == candidates.len(),
        "pass={result:?}, kept {retained}/{} eligible files",
        candidates.len()
    );
}

#[test]
fn final_case_missing_rule_id_does_not_mask_a_root_refusal() {
    let td = TempData::new("r6-refusal-missing-id");
    let log = td.root.join("separate-audit.log");
    let before = b"earlier audit record\n";
    write(&log, before);
    std::fs::rename(&td.data, td.root.join("saved-data")).unwrap();
    let rule = json!({"type":"own_files","files":["rotation"]});
    let (result, lines) = explicit_log_pass(Some(&td.data), rule, &log);
    let error = result.err();
    let audit = std::fs::read(&log).unwrap();
    assert!(
        error
            .as_ref()
            .is_some_and(|err| err.class == "DataFolderRefused")
            && audit == before
            && !td.data.join("deletes.log").exists(),
        "error={error:?}, audit grew from {} to {} bytes, result={lines:?}",
        before.len(),
        audit.len()
    );
}
