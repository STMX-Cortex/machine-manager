// SPDX-License-Identifier: Apache-2.0
use mm_tests_jobs::{TempData, fifo_unblocker, mkfifo, run_within};
use std::time::Duration;

#[test]
#[ignore = "R7 candidate only"]
fn b10_recovery_refuses_fifo_without_reader() {
    let td = TempData::new("r7-b10");
    let fifo = td.path(&["state", "recovery.log"]);
    mkfifo(&fifo);
    let err = run_within(
        || mm_jobs::recover::log("fixture", Some(1.0)),
        Duration::from_secs(5),
        Some(fifo_unblocker(fifo)),
    );
    assert!(err.is_err(), "{err:?}");
}
