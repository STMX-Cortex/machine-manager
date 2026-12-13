// SPDX-License-Identifier: Apache-2.0
//! The real wiring (deps.rs) on a temporary data folder: mm-jobs recovery and the cache-trim argv, the mm-adapters
//! queue's launcher interpreter, and deletes_job's result record. No process is signalled; no command runs.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
#![allow(clippy::arithmetic_side_effects)]

mod common;

use common::*;
use mm_base::Settings;
use mm_super::deps::{
    Adapters, DeleteCtx, DeletePass, RealAdapters, RealDeletes, RealRecovery, Recovery,
};
use mm_super::{Deletes, Deps};
use serde_json::json;

#[test]
fn the_cache_trim_is_this_program_with_the_hidden_verb() {
    let argv = RealDeletes::default().cachetrim_argv().unwrap();
    let exe = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
    assert_eq!(
        argv,
        vec![exe.to_string_lossy().into_owned(), "__cachetrim".into()]
    );
    assert_eq!(mm_super::deps::this_exe().unwrap(), argv[0]);
    let injected = RealDeletes {
        cachetrim: Some(vec!["/bin/echo".into()]),
        ..RealDeletes::default()
    };
    assert_eq!(
        injected.cachetrim_argv().unwrap(),
        vec!["/bin/echo".to_string()]
    );
    let _ = Deps::real();
}

#[test]
fn a_broken_pause_record_is_an_error_never_empty() {
    let d = TempData::new();
    let rec = RealRecovery;
    assert!(
        rec.read_paused().unwrap().is_empty(),
        "no record: nothing paused"
    );
    let f = mm_jobs::recover::paused_file().unwrap();
    std::fs::create_dir_all(f.parent().unwrap()).unwrap();
    std::fs::write(&f, "{bad").unwrap();
    assert!(rec.read_paused().is_err());
    std::fs::write(&f, r#"{"4100": "t"}"#).unwrap();
    assert_eq!(rec.read_paused().unwrap()["4100"], json!("t"));
    drop(d);
}

#[test]
fn the_queue_launcher_interpreter_is_a_full_path() {
    let d = TempData::new();
    mm_base::paths::set_env("MM_PYTHON", "sh");
    let qdir = d.file(&["queue"]).to_string_lossy().into_owned();
    let p = profile(
        json!({"queue": {"adapter": "fifo-gates", "dir": qdir, "launcher": "launcher.py"}}),
    );
    let q = RealAdapters::default().queue(&p).unwrap().unwrap();
    let l = q.launcher();
    mm_base::paths::set_env("MM_PYTHON", "");
    assert!(l[0].starts_with('/') && l[0].ends_with("/sh"), "{l:?}");
    assert_eq!(l[1], "-I");
    assert!(l[2].ends_with("launcher.py"), "{l:?}");
}

#[test]
fn a_failed_cleanup_list_is_reported_and_writes_no_list() {
    let d = TempData::new();
    let f = Fakes::new(None);
    f.deletes.st().next = Some(DeletePass {
        would: json!(5),
        freed: json!(0),
        lines: vec!["x KEEP rule=a".into(), "x WOULD rule=b".into()],
        link_skipped: vec![json!("/tmp/l")],
        errors: vec![json!(["r1", "OSError: no"])],
        list: Some(Err("PermissionError: denied".into())),
        data: None,
        ..DeletePass::default()
    });
    let res = mm_super::jobs::deletes_job(
        f.deps().deletes.as_ref(),
        &Settings::defaults(),
        1000.0,
        false,
        &DeleteCtx::default(),
        true,
        &mm_super::Obj::new(),
        "test-machine",
    )
    .unwrap();
    assert_eq!(res["keep"], json!(1));
    assert_eq!(res["lines"], json!(2));
    assert_eq!(res["would_bytes"], json!(5));
    assert_eq!(
        res["list"]["errors"],
        json!([["cleanup_list", "PermissionError: denied"]])
    );
    assert!(!d.file(&["state", "cleanup-list.json"]).exists());
    assert_eq!(d.json(&["state", "deletes-last.json"]), res);
    assert_eq!(f.deletes.st().passes, vec![(false, true)]);
}

#[test]
fn a_cleanup_list_writes_its_file_and_counts_only_commands() {
    let d = TempData::new();
    let f = Fakes::new(None);
    let item = |p: &str, b: i64, cmd: bool| {
        let mut m = mm_super::Obj::new();
        m.insert("path".into(), json!(p));
        m.insert("bytes".into(), json!(b));
        if cmd {
            m.insert("command".into(), json!("rm -rf x"));
        }
        m
    };
    f.deletes.st().next = Some(DeletePass {
        would: json!(0),
        freed: json!(0),
        list: Some(Ok(vec![
            item("/a", 10, true),
            item("/b", 30, true),
            item("/c", 99, false),
        ])),
        ..DeletePass::default()
    });
    let res = mm_super::jobs::deletes_job(
        f.deps().deletes.as_ref(),
        &Settings::defaults(),
        1000.0,
        true,
        &DeleteCtx::default(),
        true,
        &mm_super::Obj::new(),
        "test-machine",
    )
    .unwrap();
    let c = &res["list"]["cleanup"];
    assert_eq!(c["count"], json!(2));
    assert_eq!(c["bytes"], json!(40));
    assert_eq!(c["top"][0]["path"], json!("/b"));
    assert_eq!(
        d.json(&["state", "cleanup-list.json"])["items"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

/// R6 fix 6 items 1+2: a refused data root (here: missing) fails the pass, as Python's raise does: deletes_job is
/// an error (the supervisor shows it as DELETES_FAILED:deletes_job), writes no state, and creates neither the
/// data folder nor its state/ folder.
#[test]
fn a_refused_data_root_fails_the_pass_and_writes_no_state() {
    let d = TempData::new();
    let gone = d.root.join("gone");
    mm_base::paths::set_env("MM_DATA", gone.join("data").to_str().unwrap());
    let ctx = DeleteCtx {
        cfg: obj(json!({"rules": [{"id": "own", "type": "own_files"}]})),
        extra: Vec::new(),
    };
    let got = mm_super::jobs::deletes_job(
        &RealDeletes::default(),
        &Settings::defaults(),
        1000.0,
        true,
        &ctx,
        true,
        &mm_super::Obj::new(),
        "test-machine",
    );
    mm_base::paths::set_env("MM_DATA", d.data.to_str().unwrap());
    let e = got.unwrap_err();
    assert_eq!(e.code, mm_jobs::delete::ROOT_REFUSED, "{e:?}");
    assert!(e.what.contains("cannot be opened"), "{e:?}");
    assert!(!gone.exists(), "nothing makes the data folder or state/");
    assert!(!d.file(&["state", "deletes-last.json"]).exists());
}

/// R6 fix 6 item 3: when the cleanup list's KEEP line is the first line whose append fails, that failure is in
/// the pass's errors (collected after the list), so DELETES_FAILED names deletes.log.
#[test]
fn a_failed_append_of_the_cleanup_list_line_is_reported() {
    let d = TempData::new();
    std::os::unix::fs::symlink(d.root.join("outside.log"), d.file(&["deletes.log"])).unwrap();
    let del = RealDeletes::default();
    *del.cleanup_list_fault.lock().unwrap() = Some("boom".into());
    let ctx = DeleteCtx {
        cfg: obj(json!({"rules": []})),
        extra: Vec::new(),
    };
    let res = mm_super::jobs::deletes_job(
        &del,
        &Settings::defaults(),
        1000.0,
        false,
        &ctx,
        true,
        &mm_super::Obj::new(),
        "test-machine",
    )
    .unwrap();
    assert_eq!(
        res["list"]["errors"],
        json!([["cleanup_list", "RuntimeError: boom"]])
    );
    let errors = res["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0][0], json!("deletes.log"));
    assert!(
        errors[0][1].as_str().unwrap().starts_with("not written: "),
        "{errors:?}"
    );
    assert!(
        !d.root.join("outside.log").exists(),
        "the link is never followed"
    );
}

/// R6 fix 7 (A): the data folder is verified at the start of every pass, also with no rule at all: a missing root
/// fails the empty pass (Python writes state for it; this port does not), nothing makes the folder or state/.
#[test]
fn an_empty_pass_on_a_missing_data_folder_fails_and_writes_nothing() {
    let d = TempData::new();
    let gone = d.root.join("gone");
    mm_base::paths::set_env("MM_DATA", gone.join("data").to_str().unwrap());
    let ctx = DeleteCtx {
        cfg: obj(json!({"rules": []})),
        extra: Vec::new(),
    };
    let got = mm_super::jobs::deletes_job(
        &RealDeletes::default(),
        &Settings::defaults(),
        1000.0,
        true,
        &ctx,
        true,
        &mm_super::Obj::new(),
        "test-machine",
    );
    mm_base::paths::set_env("MM_DATA", d.data.to_str().unwrap());
    let e = got.unwrap_err();
    assert_eq!(e.code, mm_jobs::delete::ROOT_REFUSED, "{e:?}");
    assert!(!gone.exists(), "nothing makes the data folder or state/");
}

/// R6 fix 7 (D): when deletes-last.json cannot be written after the pass recorded a failed deletes.log append,
/// the job's error keeps both, so DELETES_FAILED:deletes_job shows both.
#[test]
fn a_failed_state_write_keeps_the_pass_errors() {
    let d = TempData::new();
    std::os::unix::fs::symlink(d.root.join("outside.log"), d.file(&["deletes.log"])).unwrap();
    std::fs::remove_dir_all(d.file(&["state"])).unwrap();
    std::fs::write(d.file(&["state"]), "not a folder").unwrap();
    let ctx = DeleteCtx {
        cfg: obj(json!({"rules": [{"id": "n", "type": "note", "note": "x"}]})),
        extra: Vec::new(),
    };
    let e = mm_super::jobs::deletes_job(
        &RealDeletes::default(),
        &Settings::defaults(),
        1000.0,
        false,
        &ctx,
        false,
        &mm_super::Obj::new(),
        "test-machine",
    )
    .unwrap_err();
    assert!(e.what.contains("deletes-last.json"), "{e:?}");
    assert!(
        e.what
            .contains("the pass's errors: [[\"deletes.log\", \"not written: "),
        "{e:?}"
    );
    std::fs::remove_file(d.file(&["state"])).unwrap();
    std::fs::create_dir_all(d.file(&["state"])).unwrap();
}
