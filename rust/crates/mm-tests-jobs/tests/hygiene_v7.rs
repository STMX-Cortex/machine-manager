// SPDX-License-Identifier: Apache-2.0
//! Worktree and cache hygiene, Version 7 (contract H1 section 13; H2 section 14.3), from tests/test_hygiene_v7.py:
//! V7-T3 and V7-T4. (V7-T1 and V7-T2 are changes to the V5-T2 and V5-T3 cases in hygiene_v5.rs.)
//!
//! The fixtures are those of hygiene_reclaim.rs, hygiene_v2.rs and hygiene_v5.rs. The last-check change of V7-T3 is
//! made in the contract's `queue_read` seam (QueueCall::LastCheck); never by timing.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::hygiene::*;
use mm_tests_jobs::{lexists, read, s, write};
use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

// ------------------------------------------------------------------------------------------------ V7-T3 (N32)

/// `V7T3LastCheckChanged.go(paths_named)`: the queue_read seam before the last check's queue read moves the tree
/// out and makes a new, empty folder at the same path. KEEP changed, exit 3, no git action; the moved tree and the
/// new folder are intact.
fn last_check_changed(name: &str, paths_named: bool) {
    let b = Hyg::new(name);
    let tree = b.tree("old-a");
    let moved = b.base.join("moved-old-a");
    let calls = Mutex::new(Vec::new());
    let made = Mutex::new(Vec::new());
    let seam = |c: QueueCall, _q: &str| {
        let last = c == QueueCall::LastCheck;
        calls.lock().unwrap().push(last);
        if last && !lexists(&moved) {
            rename(&tree, &moved);
            fs::create_dir(&tree).unwrap(); // a new identity at the same path (the old inode lives on in `moved`)
            made.lock().unwrap().push(ident(&tree));
        }
    };
    let r = b.run_h(Go {
        apply: true,
        paths: if paths_named {
            paths(&[&tree])
        } else {
            Vec::new()
        },
        seams: Seams {
            queue_read: Some(&seam),
            ..Default::default()
        },
        ..Default::default()
    });
    let calls = calls.lock().unwrap().clone();
    let made = made.lock().unwrap().clone();
    let first = calls.iter().position(|x| *x);
    assert!(
        first.is_some(),
        "the queue was read in the last check: {calls:?}"
    );
    assert!(
        calls[..first.unwrap()].contains(&false),
        "the scan or the re-check read the queue first: {calls:?}"
    );
    assert_eq!(
        made.len(),
        1,
        "the seam replaced the tree once, in the last check"
    );
    assert_eq!(
        exit_of(&r),
        3,
        "changed is a refusal for the exit code: {r}"
    );
    b.assert_keep(&r, &tree, "changed");
    assert!(!any_verb(&r, "RECLAIMED"), "{r}");
    // the moved folder is intact: its file and its link to the repository
    assert_eq!(read(&moved.join("f")), "one\n");
    assert!(
        moved.join(".git").is_file(),
        "the moved tree keeps its .git file"
    );
    // the new folder is untouched
    assert!(tree.is_dir() && !tree.is_symlink(), "the new folder stays");
    assert_eq!(
        ident(&tree),
        made[0],
        "the new folder is the one the seam made"
    );
    assert_eq!(
        fs::read_dir(&tree).unwrap().count(),
        0,
        "the new folder is still empty"
    );
    // no git action ran
    assert!(b.listed().contains(&s(&tree)), "git still lists the tree");
    assert!(b.branch_exists("old-a"));
}

// from tests/test_hygiene_v7.py: V7T3LastCheckChanged.test_named_tree_replaced_in_the_last_check
#[test]
fn v7t3_named_tree_replaced_in_the_last_check() {
    last_check_changed("v7t3-named", true);
}

// from tests/test_hygiene_v7.py: V7T3LastCheckChanged.test_tree_replaced_in_the_last_check_without_path
#[test]
fn v7t3_tree_replaced_in_the_last_check_without_path() {
    last_check_changed("v7t3-all", false);
}

// ------------------------------------------------------------------------------------------------ V7-T4 (V7-1)

const HOME: &str = "relative-home";

/// V7T4UnusableRepoOrRoots.setUp (a SupervisorPass): base/cwd holds a folder "relative-home".
struct Unusable {
    b: Hyg,
    cwd: PathBuf,
    rel: PathBuf,
}

fn unusable(name: &str) -> Unusable {
    let b = Hyg::new(name);
    let cwd = b.base.join("cwd");
    let rel = cwd.join(HOME);
    fs::create_dir_all(&rel).unwrap();
    Unusable { b, cwd, rel }
}

impl Unusable {
    fn home(&self, home: &str) -> HomeGuard {
        home_in(home, Some(&self.cwd))
    }

    /// `make_repo(path)`: a repository like the base fixture's at path; it becomes `b.repo`.
    fn make_repo(&mut self, path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        self.b
            .git_in(&self.b.base, &["init", "-q", "-b", "main", &s(path)]);
        self.b.repo = path.to_path_buf();
        write(&path.join(".gitignore"), format!("{MARKER}\n"));
        write(&path.join("f"), "one\n");
        self.b.git(&["add", ".gitignore", "f"]);
        self.b.git(&["commit", "-q", "-m", "fixture"]);
    }

    /// `unmerged_superseded(name, path)`: superseded, one commit of its own, clean.
    fn unmerged_superseded(&self, name: &str, path: &Path) -> PathBuf {
        let tree = self.b.superseded(name, Some(path));
        self.b.commit_in(&tree, "side.txt");
        assert_eq!(
            self.b.git_in(&tree, &["status", "--porcelain"]),
            "",
            "the fixture tree is clean"
        );
        tree
    }

    fn scan(&self, prof: &Map<String, Value>) -> Value {
        Value::Object(mm_tests_jobs::api::hygiene::scan(
            prof,
            &self.b.settings(&[]),
            self.b.t_now(),
        ))
    }

    /// `check(tree)`.
    fn check(&self, tree: &Path) {
        let b = &self.b;
        let t = s(tree);
        let prof = b.profile(); // loaded once with the test's absolute HOME
        let before = tree_state(tree);
        b.supervise_settings(&[]);

        // 1. scan with the relative HOME: under `unknown`, not stale or large
        let part = {
            let _g = self.home(HOME);
            self.scan(&prof)
        };
        assert!(
            part["unknown"].as_array().is_some_and(|a| !a.is_empty()),
            "the unusable entry counts under unknown: {part}"
        );
        assert!(!Hyg::part_paths(&part, "stale").contains(&t), "{part}");
        assert!(!Hyg::part_paths(&part, "large").contains(&t), "{part}");
        assert!(
            Hyg::part_paths(&part, "stale").is_empty(),
            "nothing is stale from a rule whose entry is unusable: {part}"
        );

        // 2. the supervisor's cleanup-list pass with the relative HOME
        {
            let _g = self.home(HOME);
            b.supervise_with(&prof);
        }
        let lp = b.list_part()["hygiene"].clone();
        assert!(
            lp["unknown"].as_array().is_some_and(|a| !a.is_empty()),
            "deletes-last.json carries the unknown entry: {lp}"
        );
        assert!(Hyg::part_paths(&lp, "stale").is_empty(), "{lp}");
        let items = b.cleanup_items();
        let mine: Vec<&Value> = items.iter().filter(|i| i["rule"] == "W1").collect();
        let has_cmd = |i: &Value| {
            i.get("command")
                .is_some_and(|c| !c.is_null() && *c != json!(""))
        };
        assert!(
            !mine.is_empty(),
            "the cleanup list has a KEEP item for the unusable entry: {items:?}"
        );
        assert!(
            !mine.iter().any(|i| has_cmd(i)),
            "no cleanup-list command: {mine:?}"
        );
        assert!(
            !items.iter().any(|i| i["path"] == t && has_cmd(i)),
            "{items:?}"
        );
        for i in &mine {
            assert_eq!(i["verb"], "KEEP", "{i}");
        }
        assert!(
            mine.iter().any(|i| dumps(i).contains("protected")),
            "a KEEP protected item: {mine:?}"
        );
        assert!(
            !b.alert_names().contains("STALE_WORKTREES"),
            "an unusable entry raises no alert by itself"
        );

        // 3. mm reclaim with the relative HOME offers nothing and removes nothing
        let (dry, r) = {
            let _g = self.home(HOME);
            (
                b.run_h(Go {
                    profile: Some(prof.clone()),
                    ..Default::default()
                }),
                b.run_h(Go {
                    apply: true,
                    profile: Some(prof.clone()),
                    ..Default::default()
                }),
            )
        };
        for rec in [&dry, &r] {
            assert!(
                with_verbs(rec, &["WOULD-RECLAIM", "RECLAIMED"]).is_empty(),
                "{rec}"
            );
        }
        b.assert_untouched(tree);
        assert_eq!(tree_state(tree), before, "nothing in the tree changed");

        // 4. the control: HOME = the absolute folder of that name finds the tree STALE
        let part = {
            let _g = self.home(&s(&self.rel));
            self.scan(&prof)
        };
        assert!(
            Hyg::part_paths(&part, "stale").contains(&t),
            "the fixture is meaningful: a relative use would find the tree: {part}"
        );
        b.advance(3601.0); // the cleanup list is due again (deletes.cleanup_list_hours = 1)
        {
            let _g = self.home(&s(&self.rel));
            b.supervise_with(&prof);
        }
        let cmds: Vec<Value> = b
            .cleanup_items()
            .into_iter()
            .filter(|i| i["path"] == t)
            .map(|i| i["command"].clone())
            .collect();
        assert!(cmds.contains(&json!(reclaim_command(tree))), "{cmds:?}");
        assert!(b.alert_names().contains("STALE_WORKTREES"));
        b.assert_untouched(tree);
    }
}

// from tests/test_hygiene_v7.py: V7T4UnusableRepoOrRoots.test_unusable_repo
#[test]
fn v7t4_unusable_repo() {
    // repo = "~/repo"; the repository really lies at <cwd>/relative-home/repo; roots stay absolute
    let mut u = unusable("v7t4-repo");
    let repo = u.rel.join("repo");
    u.make_repo(&repo);
    let tree = u.unmerged_superseded("old-a", &u.b.trees.join("old-a"));
    u.b.rules = vec![u.b.rule(&[
        ("superseded_marker", json!(MARKER)),
        ("repo", json!("~/repo")),
    ])];
    u.check(&tree);
}

// from tests/test_hygiene_v7.py: V7T4UnusableRepoOrRoots.test_unusable_roots_entry
#[test]
fn v7t4_unusable_roots_entry() {
    // roots = ["~/trees"]; the repository is absolute; the tree really lies at <cwd>/relative-home/trees/old-a
    let mut u = unusable("v7t4-roots");
    let tree = u.unmerged_superseded("old-a", &u.rel.join("trees").join("old-a"));
    u.b.rules = vec![u.b.rule(&[
        ("superseded_marker", json!(MARKER)),
        ("roots", json!(["~/trees"])),
    ])];
    u.check(&tree);
}
