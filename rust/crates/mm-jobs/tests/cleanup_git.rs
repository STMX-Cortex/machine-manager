// SPDX-License-Identifier: Apache-2.0
//! The cleanup list's git rules (rule 46) on a temporary repository with worktrees, against
//! tests/data/git_cases.json (tests/gen/gen_git.py on the Python reference). git runs without any user config.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

mod common;

use std::process::Command;

use common::{Fake, Tmp, norm};
use mm_jobs::delete::{Ctx, cleanup_list};
use serde_json::Value;

const CASES: &str = include_str!("data/git_cases.json");

fn no_user_config() -> Vec<(String, String)> {
    [
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("XDG_CONFIG_HOME", "/nonexistent-c8"),
    ]
    .iter()
    .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
    .collect()
}

#[test]
fn git_cleanup_matches_python() {
    let c: Value = serde_json::from_str(CASES).unwrap();
    let t = Tmp::new("git");
    let ts = t.s();
    let git: Vec<String> = c["git"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().into())
        .collect();
    for st in c["steps"].as_array().unwrap() {
        let st: Vec<String> = st
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().replace("{t}", &ts))
            .collect();
        let p = |rel: &str| t.path.join(rel);
        match st[0].as_str() {
            "mkdir" => std::fs::create_dir_all(p(&st[1])).unwrap(),
            "write" => std::fs::write(p(&st[1]), &st[2]).unwrap(),
            "append" => {
                let mut old = std::fs::read_to_string(p(&st[1])).unwrap();
                old.push_str(&st[2]);
                std::fs::write(p(&st[1]), old).unwrap();
            }
            "link" => std::os::unix::fs::symlink(&st[2], p(&st[1])).unwrap(),
            "git" => {
                let ok = Command::new(&git[0])
                    .args(&git[1..])
                    .arg("-C")
                    .arg(p(&st[1]))
                    .args(&st[2..])
                    .envs(no_user_config())
                    .status()
                    .unwrap()
                    .success();
                assert!(ok, "{st:?}");
            }
            other => panic!("{other}"),
        }
    }
    let fake = Fake {
        env: no_user_config(),
        ..Fake::default()
    };
    let cfg = c["cfg"].as_object().unwrap().clone();
    let ctx = Ctx::new(
        &fake,
        cfg,
        &[("t".into(), ts.clone())],
        Some(&t.join("data")),
    )
    .unwrap();
    let items = cleanup_list(&fake, &ctx, mm_base::time::now(), false).unwrap();
    let got: Value =
        serde_json::from_str(&norm(&serde_json::to_string(&items).unwrap(), &t.path)).unwrap();
    assert_eq!(got, c["items"]);
}
