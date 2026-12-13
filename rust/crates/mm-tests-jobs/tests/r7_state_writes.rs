// SPDX-License-Identifier: Apache-2.0
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
#[path = "support/r7_permissions.rs"]
mod permissions;

use mm_base::{MmError, Settings, paths};
use mm_super::{DeleteCtx, DeletePass, Deletes, Obj, RealDeletes};
use mm_tests_jobs::{TempData, base_settings, fifo_unblocker, mkfifo, run_within, s};
use permissions::{Link, ReadOnly, probe_create};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::Duration;

enum Pass {
    Real,
    Fake,
    Rebind(PathBuf),
    RealLoseConfig,
    FakeLoseConfig,
    ChangeData(PathBuf),
}

impl Deletes for Pass {
    fn pass(
        &self,
        settings: &Settings,
        ctx: &DeleteCtx,
        enabled: bool,
        now: f64,
        live: &Obj,
        mid: &str,
        due: bool,
    ) -> Result<DeletePass, MmError> {
        if matches!(self, Self::Fake) {
            return Ok(DeletePass::default());
        }
        let result = if matches!(self, Self::FakeLoseConfig) {
            DeletePass {
                data: Some(
                    mm_jobs::delete::verify_data_folder()
                        .map_err(mm_super::deps::job_err)?
                        .into(),
                ),
                list: Some(Ok(Vec::new())),
                would: json!(0),
                freed: json!(0),
                ..Default::default()
            }
        } else {
            RealDeletes::default().pass(settings, ctx, enabled, now, live, mid, due)?
        };
        if matches!(self, Self::RealLoseConfig | Self::FakeLoseConfig) {
            // The path helpers treat empty overrides as unset, including for install.json fallback.
            paths::set_env("MM_DATA", "");
            paths::set_env("MM_PROFILE", "");
        }
        if let Self::ChangeData(other) = self {
            paths::set_env("MM_DATA", &s(other));
            paths::set_env("MM_PROFILE", "");
        }
        if let Self::Rebind(data) = self {
            fs::rename(data, data.with_file_name("data.moved")).unwrap();
            fs::create_dir(data).unwrap();
            // Inert stand-in for a replacement namespace: a by-path state write
            // cannot create a file under this component, even if the check regresses.
            fs::write(data.join("state"), b"inert").unwrap();
        }
        Ok(result)
    }

    fn pass_hygiene(
        &self,
        settings: &Settings,
        ctx: &DeleteCtx,
        enabled: bool,
        now: f64,
        live: &Obj,
        mid: &str,
        due: bool,
        _hygiene: Option<&mm_super::deps::HygieneJob>,
    ) -> Result<DeletePass, MmError> {
        self.pass(settings, ctx, enabled, now, live, mid, due)
    }

    fn cachetrim_argv(&self) -> Result<Vec<String>, MmError> {
        Ok(Vec::new())
    }
}

fn job(td: &TempData, pass: Pass, due: bool, fifo: Option<PathBuf>) -> Result<Value, MmError> {
    job_at(td, pass, due, 1.0, fifo)
}

fn job_at(
    td: &TempData,
    pass: Pass,
    due: bool,
    now: f64,
    fifo: Option<PathBuf>,
) -> Result<Value, MmError> {
    let ctx = DeleteCtx {
        extra: vec![("user_tmp".into(), s(&td.root))],
        ..Default::default()
    };
    run_within(
        move || {
            mm_super::jobs::deletes_job(
                &pass,
                &base_settings(&[]),
                now,
                false,
                &ctx,
                due,
                &Obj::new(),
                "fixture",
            )
        },
        Duration::from_secs(5),
        fifo.map(fifo_unblocker),
    )
}

fn state_bytes(state: &Path) {
    const CLEANUP: &str = "{\n \"time\": 1.0,\n \"items\": [],\n \"machine_id\": \"fixture\",\n \"schema_version\": 1\n}";
    const LAST: &str = concat!(
        r#"{"enabled": false, "errors": [], "freed_bytes": 0, "keep": 0, "lines": 0, "link_skipped": [], "#,
        r#""list": {"cleanup": {"bytes": 0, "count": 0, "time": 1.0, "top": []}, "errors": [], "#,
        r#""link_skipped": [], "time": 1.0}, "time": 1.0, "would_bytes": 0}"#
    );
    assert_eq!(
        fs::read(state.join("cleanup-list.json")).unwrap(),
        CLEANUP.as_bytes()
    );
    assert_eq!(
        fs::read(state.join("deletes-last.json")).unwrap(),
        LAST.as_bytes()
    );
    assert_eq!(fs::read_dir(state).unwrap().count(), 2);
}

#[test]
#[ignore = "R7 candidate only"]
fn a1_state_follows_verified_directory_after_pass() {
    let td = TempData::new("r7-a1");
    job(&td, Pass::Rebind(td.data.clone()), true, None).unwrap();
    state_bytes(&td.root.join("data.moved/state"));
    assert_eq!(fs::read(td.data.join("state")).unwrap(), b"inert");
    assert_eq!(fs::read_dir(&td.data).unwrap().count(), 1);
}

// TempData holds the environment lock. Restore its overrides before checking the job's result.
struct SavedConfig {
    data: String,
    profile: String,
}

impl Drop for SavedConfig {
    fn drop(&mut self) {
        paths::set_env("MM_DATA", &self.data);
        paths::set_env("MM_PROFILE", &self.profile);
    }
}

fn config_change_job(td: &TempData, pass: Pass) -> Result<Value, MmError> {
    let _restore = SavedConfig {
        data: paths::env_var("MM_DATA").unwrap(),
        profile: paths::env_var("MM_PROFILE").unwrap(),
    };
    assert_eq!(
        fs::symlink_metadata(td.root.join("base/install.json"))
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::NotFound
    );
    job(td, pass, true, None)
}

#[test]
fn a1_r2_real_pass_survives_configuration_loss() {
    let td = TempData::new("r7-a1-real");
    let result = config_change_job(&td, Pass::RealLoseConfig);
    if result.is_ok() {
        state_bytes(&td.data.join("state"));
    }
    assert!(result.is_ok(), "{result:?}");
}

#[test]
fn a1_r2_verified_fake_survives_configuration_loss() {
    let td = TempData::new("r7-a1-fake");
    let result = config_change_job(&td, Pass::FakeLoseConfig);
    if result.is_ok() {
        state_bytes(&td.data.join("state"));
    }
    assert!(result.is_ok(), "{result:?}");
}

#[test]
fn a1_r2_state_error_names_verified_data() {
    let td = TempData::new("r7-a1-label");
    let state = td.data.join("state");
    fs::remove_dir(&state).unwrap();
    fs::write(&state, b"existing").unwrap();
    let other = td.root.join("other");
    fs::create_dir(&other).unwrap();
    let err = config_change_job(&td, Pass::ChangeData(other.clone())).unwrap_err();
    assert_eq!(err.code, "E_IO");
    assert_eq!(fs::read(&state).unwrap(), b"existing");
    assert_eq!(fs::read_dir(other).unwrap().count(), 0);
    let label = format!(": {}: ", state.join("cleanup-list.json").display());
    assert!(err.what.contains(&label), "{err}");
}

fn linked_state(pass: Pass, first: &str, test: &str) {
    let td = TempData::new("r7-state-link");
    let state = td.data.join("state");
    let outside = td.root.join("outside");
    fs::create_dir(&outside).unwrap();
    let _protected = ReadOnly::new(&outside);
    fs::remove_dir(&state).unwrap();
    let _link = Link::new(&outside, &state);
    probe_create(test, &outside.join(first));
    let result = job(&td, pass, true, None);
    let err = result.unwrap_err();
    assert_eq!(err.code, "E_IO");
    let label = format!(": {}: ", state.join(first).display());
    assert!(err.what.contains(&label), "{err}");
    assert!(!err.what.contains("PermissionError"), "{err}");
    assert_eq!(fs::read_link(&state).unwrap(), outside);
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
#[ignore = "R7 candidate only"]
fn a2_real_pass_refuses_linked_state() {
    linked_state(
        Pass::Real,
        "cleanup-list.json",
        "a2_real_pass_refuses_linked_state",
    );
}

#[test]
#[ignore = "R7 candidate only"]
fn a3_default_pass_refuses_linked_state() {
    linked_state(
        Pass::Fake,
        "deletes-last.json",
        "a3_default_pass_refuses_linked_state",
    );
}

#[test]
#[ignore = "R7 candidate only"]
fn a4_previous_link_is_no_previous_record() {
    let td = TempData::new("r7-a4");
    let outside = td.root.join("outside.json");
    let marker = br#"{"list":{"marker":"outside"}}"#;
    fs::write(&outside, marker).unwrap();
    let last = td.path(&["state", "deletes-last.json"]);
    symlink(&outside, &last).unwrap();
    let result = job(&td, Pass::Real, false, None);
    let kind = fs::symlink_metadata(&last).unwrap().file_type();
    if kind.is_symlink() {
        fs::remove_file(&last).unwrap();
    }
    assert!(kind.is_file());
    assert_eq!(result.unwrap()["list"], json!({}));
    let disk: Value = serde_json::from_slice(&fs::read(last).unwrap()).unwrap();
    assert_eq!(disk["list"], json!({}));
    assert_eq!(fs::read(outside).unwrap(), marker);
}

#[test]
fn a4_r2_truncated_nan_record_is_replaced() {
    let td = TempData::new("r7-a4-truncated");
    let last = td.path(&["state", "deletes-last.json"]);
    fs::write(&last, br#"{"list":{"marker":NaN"#).unwrap();
    let result = job(&td, Pass::Real, false, None);
    if let Ok(record) = &result {
        let disk: Value = serde_json::from_slice(&fs::read(&last).unwrap()).unwrap();
        assert_eq!(disk["list"], json!({}));
        assert_eq!(&disk, record);
    }
    assert!(result.is_ok(), "{result:?}");
}

#[test]
fn a4_r2_complete_nan_record_keeps_number_error() {
    let td = TempData::new("r7-a4-complete");
    let last = td.path(&["state", "deletes-last.json"]);
    let original = br#"{"list": {"marker": NaN}}"#;
    fs::write(&last, original).unwrap();
    let err = job(&td, Pass::Real, false, None).unwrap_err();
    assert_eq!(fs::read(&last).unwrap(), original);
    assert_eq!(
        err,
        MmError::new(
            "E_JSON_NUMBER",
            format!(
                "{}: Unsupported JSON number NaN: line 1 column 21 (char 20)",
                last.display()
            ),
            "use a finite number in the float range"
        )
    );
}

fn deep_previous(marker: &str) -> String {
    let opens = "[".repeat(901);
    let closes = "]".repeat(901);
    format!(r#"{{"list":{{"marker":{marker}}},"tail":{opens}0{closes}}}"#)
}

fn run_previous(td: &TempData, last: &Path, original: &str) -> (Result<Value, MmError>, Vec<u8>) {
    fs::write(last, original.as_bytes()).unwrap();
    let result = job(td, Pass::Fake, false, None);
    (result, fs::read(last).unwrap())
}

fn nan_error(last: &Path, position: &str) -> MmError {
    MmError::new(
        "E_JSON_NUMBER",
        format!(
            "{}: Unsupported JSON number NaN: {position}",
            last.display()
        ),
        "use a finite number in the float range",
    )
}

#[test]
fn a4_r2b_deferred_nan_before_depth_limit_keeps_record() {
    let td = TempData::new("r7-a4-r2b-deep-nan");
    let last = td.path(&["state", "deletes-last.json"]);
    let original = deep_previous("NaN");
    let expected = nan_error(&last, "line 1 column 19 (char 18)");
    let (result, disk) = run_previous(&td, &last, &original);
    let unchanged = disk == original.as_bytes();
    assert_eq!((result, unchanged), (Err(expected), true));
}

#[test]
fn a4_r2b_depth_limit_without_restriction_keeps_record() {
    let td = TempData::new("r7-a4-r2b-deep");
    let last = td.path(&["state", "deletes-last.json"]);
    let original = deep_previous("1");
    // The root and 899 open arrays fill the stack. The next '[' is at char 28 + 899.
    let expected = MmError::new(
        "E_JSON",
        format!(
            "{}: maximum recursion depth exceeded: line 1 column 928 (char 927)",
            last.display()
        ),
        "write valid JSON",
    );
    let (result, disk) = run_previous(&td, &last, &original);
    let unchanged = disk == original.as_bytes();
    assert_eq!((result, unchanged), (Err(expected), true));
}

fn assert_fresh_previous(td: &TempData, original: &str) {
    let last = td.path(&["state", "deletes-last.json"]);
    let (result, disk) = run_previous(td, &last, original);
    let record = result.unwrap();
    assert_eq!(record["list"], json!({}));
    assert_eq!(serde_json::from_slice::<Value>(&disk).unwrap(), record);
}

#[test]
fn a4_r2b_syntax_error_after_nan_before_limit_replaces_record() {
    let td = TempData::new("r7-a4-r2b-syntax");
    assert_fresh_previous(&td, r#"{"list":{"marker":NaN},"tail":[[[x"#);
}

const REPEATED_NANS: &str = r#"{"list":{"marker":[NaN,NaN,NaN,NaN]}}"#;

#[test]
fn a4_r2b_repeated_nans_keep_first_position_and_record() {
    let td = TempData::new("r7-a4-r2b-nans");
    let last = td.path(&["state", "deletes-last.json"]);
    let expected = nan_error(&last, "line 1 column 20 (char 19)");
    let (result, disk) = run_previous(&td, &last, REPEATED_NANS);
    assert_eq!(disk, REPEATED_NANS.as_bytes());
    assert_eq!(result, Err(expected));
}

#[test]
fn a4_r2b_truncated_repeated_nans_replace_record() {
    let td = TempData::new("r7-a4-r2b-nans-truncated");
    assert_fresh_previous(&td, REPEATED_NANS.strip_suffix('}').unwrap());
}

#[test]
fn a5_missing_state_created_with_base_bytes() {
    let td = TempData::new("r7-a5");
    let state = td.data.join("state");
    fs::remove_dir(&state).unwrap();
    job(&td, Pass::Real, true, None).unwrap();
    state_bytes(&state);
}

#[test]
fn a6_state_file_survives_error() {
    let td = TempData::new("r7-a6");
    let state = td.data.join("state");
    fs::remove_dir(&state).unwrap();
    fs::write(&state, b"existing").unwrap();
    let err = job(&td, Pass::Real, true, None).unwrap_err();
    assert_eq!(err.code, "E_IO");
    assert_eq!(fs::read(&state).unwrap(), b"existing");
    assert_eq!(
        err.what,
        format!(
            "FileExistsError: {}: File exists (os error 17)",
            state.join("cleanup-list.json").display()
        )
    );
}

fn nan_time_error() -> MmError {
    MmError::new(
        "E_JSON_NUMBER",
        "nan is not a supported JSON number",
        "use a finite number in the float range",
    )
}

#[test]
fn a6_r2_nan_time_leaves_state_missing() {
    let td = TempData::new("r7-a6-nan-missing");
    let state = td.data.join("state");
    fs::remove_dir(&state).unwrap();
    let err = job_at(&td, Pass::Fake, false, f64::NAN, None).unwrap_err();
    assert_eq!(err, nan_time_error());
    assert_eq!(
        fs::symlink_metadata(state).err().map(|e| e.kind()),
        Some(std::io::ErrorKind::NotFound)
    );
}

#[test]
fn a6_r2_nan_time_precedes_state_file_error() {
    let td = TempData::new("r7-a6-nan-file");
    let state = td.data.join("state");
    fs::remove_dir(&state).unwrap();
    fs::write(&state, b"existing").unwrap();
    let err = job_at(&td, Pass::Fake, false, f64::NAN, None).unwrap_err();
    assert_eq!(fs::read(state).unwrap(), b"existing");
    assert_eq!(err, nan_time_error());
}

#[test]
#[ignore = "R7 candidate only"]
fn a7_previous_fifo_is_no_previous_record() {
    let td = TempData::new("r7-a7");
    let last = td.path(&["state", "deletes-last.json"]);
    mkfifo(&last);
    let result = job(&td, Pass::Real, false, Some(last.clone())).unwrap();
    assert_eq!(result["list"], json!({}));
    assert!(fs::symlink_metadata(&last).unwrap().is_file());
    let disk: Value = serde_json::from_slice(&fs::read(last).unwrap()).unwrap();
    assert_eq!(disk["list"], json!({}));
}
