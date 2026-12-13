// SPDX-License-Identifier: Apache-2.0
use mm_tests_jobs::api::RunOut;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

pub fn one_line(path: &Path) -> RunOut {
    let logged = mm_base::fs::log_path_bytes(path.as_os_str().as_bytes());
    RunOut {
        lines: vec![format!(
            "2027-01-15 08:00:00 KEEP rule=S1 path={logged} guard=fixture machine=m1 v=1"
        )],
        ..Default::default()
    }
}
