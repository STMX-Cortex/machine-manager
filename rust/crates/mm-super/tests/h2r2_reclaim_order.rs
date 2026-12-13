// SPDX-License-Identifier: Apache-2.0
//! Contract H2R2-3: the scheduled reclaim (hygiene.scheduled) runs in `deletes_job` AFTER the cleanup-list pass and
//! its file state/cleanup-list.json, as Python's `mmsuper.deletes_job` calls `scheduled_reclaim` after
//! `write_atomic(state/cleanup-list.json)`: a failed write of that file stops the job before any reclaim. The pass
//! (here a fake) only says that the reclaim is due (`DeletePass.reclaim_due`). With hygiene.apply_enabled false (the
//! default) the reclaim is refused (exit 3, apply_disabled), so nothing is ever removed; its receipt shows it ran.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use common::*;
use mm_base::Settings;
use mm_super::deps::{DeleteCtx, DeletePass, HygieneJob};
use serde_json::{Value, json};

fn hygiene_profile(d: &TempData) -> HygieneJob {
    let cache = d.root.join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    let cache = std::fs::canonicalize(&cache).unwrap();
    HygieneJob {
        profile: profile(json!({"deletes": {"cleanup": [
            {"id": "C1", "type": "caches", "paths": [cache.to_string_lossy()], "max_gb": 20}
        ]}})),
        reclaim: true,
    }
}

fn run(f: &Fakes, h: &HygieneJob) -> Result<Value, mm_base::MmError> {
    mm_super::jobs::deletes_job_with(
        f.deps().deletes.as_ref(),
        &Settings::defaults(),
        1000.0,
        false,
        &DeleteCtx::default(),
        true,
        &mm_super::Obj::new(),
        "test-machine",
        Some(h),
    )
}

fn due_pass(due: bool) -> DeletePass {
    DeletePass {
        would: json!(0),
        freed: json!(0),
        list: Some(Ok(Vec::new())),
        hygiene: Some(mm_super::Obj::new()),
        reclaim_due: due,
        ..DeletePass::default()
    }
}

#[test]
fn the_scheduled_reclaim_runs_after_the_cleanup_list_file() {
    let d = TempData::new();
    let f = Fakes::new(None);
    let h = hygiene_profile(&d);
    f.deletes.st().next = Some(due_pass(true));
    let res = run(&f, &h).unwrap();
    assert!(d.file(&["state", "cleanup-list.json"]).is_file());
    let r = d.json(&["state", "reclaim-last.json"]);
    assert_eq!(r["schema"], json!("mm.reclaim-receipt.v1"));
    assert_eq!(r["mode"], json!("apply"));
    assert_eq!(
        (&r["exit"], &r["reason"]),
        (&json!(3), &json!("apply_disabled"))
    );
    // a refused run is no failure of the job: no DELETES_FAILED entry
    assert_eq!(res["list"]["errors"], json!([]));
    assert_eq!(d.json(&["state", "deletes-last.json"]), res);
}

#[test]
fn a_failed_cleanup_list_write_stops_the_job_before_the_reclaim() {
    let d = TempData::new();
    let f = Fakes::new(None);
    let h = hygiene_profile(&d);
    // state/cleanup-list.json is a folder: its atomic write fails
    std::fs::create_dir_all(d.file(&["state", "cleanup-list.json"]).join("x")).unwrap();
    f.deletes.st().next = Some(due_pass(true));
    assert!(run(&f, &h).is_err());
    assert!(
        !d.file(&["state", "reclaim-last.json"]).exists(),
        "no reclaim ran"
    );
}

#[test]
fn no_reclaim_when_the_pass_does_not_make_it_due() {
    let d = TempData::new();
    let f = Fakes::new(None);
    let h = hygiene_profile(&d);
    f.deletes.st().next = Some(due_pass(false));
    run(&f, &h).unwrap();
    assert!(d.file(&["state", "cleanup-list.json"]).is_file());
    assert!(!d.file(&["state", "reclaim-last.json"]).exists());
}
