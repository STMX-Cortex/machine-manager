// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_install.py: the direct case `test_backups_never_overwrite` (core/mminstall.py; the mm
//! crate's `install` module). `test_interpreter_problems` has no Rust equal (NOT-PORTED.md). The other 8 cases run
//! `mm install` / `mm rollback` (CLI: T1).
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use mm_tests_ext::data_test;
use serde_json::json;

/// The adapter: the only place that names the mminstall port (the mm crate, C11).
mod api {
    use std::path::{Path, PathBuf};

    /// `mminstall.backup(path)`: the new backup file (path exists in every caller).
    pub fn backup(path: &Path) -> PathBuf {
        match mm::install::backup(path) {
            Ok(Some(b)) => b,
            Ok(None) => panic!("backup returned None for an existing file"),
            Err(e) => panic!("mminstall.backup raised {}: {}", e.code, e.what),
        }
    }
}

/// `SetupBase.setUp`: the hooks file holds THEIRS (json.dump(THEIRS, f, indent=2)).
fn hooks_file(data: &Path) -> PathBuf {
    let theirs = json!({"permissions": {"allow": ["Bash(ls:*)"]},
        "hooks": {"SessionStart": [{"matcher": "*", "hooks": [{"type": "command", "command": "their-start-hook"}]}],
                  "PostToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "their-post-hook"}]}]}});
    let p = data.join("claude-settings.json");
    std::fs::write(&p, serde_json::to_string_pretty(&theirs).unwrap()).unwrap();
    p
}

data_test!(
    /// test_install.py Setup.test_backups_never_overwrite
    backups_never_overwrite,
    |t| {
        let hooks = hooks_file(&t.data);
        let names: Vec<PathBuf> = (0..3).map(|_| api::backup(&hooks)).collect();
        assert_eq!(names.iter().collect::<BTreeSet<_>>().len(), 3, "{names:?}");
        let original = std::fs::read_to_string(&hooks).unwrap();
        assert!(names.iter().all(|n| std::fs::read_to_string(n).unwrap() == original));
    }
);
