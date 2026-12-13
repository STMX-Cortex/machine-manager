// SPDX-License-Identifier: Apache-2.0
//! Worktree and cache hygiene, Version 5 (contract H1 section 11; H2 section 14.3), from tests/test_hygiene_v5.py:
//! V5-T1 to V5-T4 (with the V7-T1 and V7-T2 changes to V5-T2 and V5-T3).
//!
//! The fixtures are those of hygiene_reclaim.rs, hygiene_v2.rs and hygiene_v3.rs. Changes during a run are made in
//! deterministic seams only: `after_entry` inside the clear helper's walk (V5-T1) and `queue_read` before the last
//! check's queue read (V5-T4); never by timing.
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
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

// ------------------------------------------------------------------------------------------------ V5-T1 (S15)

// from tests/test_hygiene_v5.py: V5T1LateSwapInsideTheWalk.test_depth_3_folder_becomes_a_link_to_an_outside_copy
#[test]
fn v5t1_late_depth_3_folder_becomes_a_link_to_an_outside_copy() {
    let (b, cache, child) = swap_fixture("v5t1-depth3");
    swap_in_walk(&b, &cache, &child, 3, false, SwapPoint::Late);
}

// from tests/test_hygiene_v5.py: V5T1LateSwapInsideTheWalk.test_depth_3_folder_moved_out_and_a_link_to_it_left
#[test]
fn v5t1_late_depth_3_folder_moved_out_and_a_link_to_it_left() {
    let (b, cache, child) = swap_fixture("v5t1-depth3-moved");
    swap_in_walk(&b, &cache, &child, 3, true, SwapPoint::Late);
}

// from tests/test_hygiene_v5.py: V5T1LateSwapInsideTheWalk.test_depth_2_folder_becomes_a_link
#[test]
fn v5t1_late_depth_2_folder_becomes_a_link() {
    let (b, cache, child) = swap_fixture("v5t1-depth2");
    swap_in_walk(&b, &cache, &child, 2, false, SwapPoint::Late);
}

// from tests/test_hygiene_v5.py: V5T1LateSwapInsideTheWalk.test_depth_4_folder_becomes_a_link
#[test]
fn v5t1_late_depth_4_folder_becomes_a_link() {
    let (b, cache, child) = swap_fixture("v5t1-depth4");
    swap_in_walk(&b, &cache, &child, 4, false, SwapPoint::Late);
}

// from tests/test_hygiene_v5.py: V5T1LateSwapInsideTheWalk.test_early_swap_point_kept_as_a_second_case
#[test]
fn v5t1_early_swap_point_kept_as_a_second_case() {
    let (b, cache, child) = swap_fixture("v5t1-early");
    swap_in_walk(&b, &cache, &child, 3, false, SwapPoint::Early);
}

// ------------------------------------------------------------------------------------------------ V5-T2 (S16)

const HOME: &str = "relative-home";

/// V5T2RelativeHome.setUp: base/cwd holds a folder "relative-home" with the matching files, so a relative use of a
/// `~` path WOULD find them.
struct RelHome {
    b: Hyg,
    cwd: PathBuf,
    rel: PathBuf,
}

fn rel_home(name: &str) -> RelHome {
    let b = Hyg::new(name);
    let cwd = b.base.join("cwd");
    let rel = cwd.join(HOME);
    fs::create_dir_all(&rel).unwrap();
    RelHome { b, cwd, rel }
}

impl RelHome {
    /// `home(home)`: HOME = home and the current folder = cwd until the guard is dropped.
    fn home(&self, home: &str) -> HomeGuard {
        home_in(home, Some(&self.cwd))
    }

    fn validation_refuses(&self) -> bool {
        let p = self.b.write_profile();
        let _g = self.home(HOME);
        match mm_base::profile::load_profile(Some(&p)) {
            Ok(_) => false,
            Err(e) if e.code == "E_PROFILE" => true,
            Err(e) => panic!("load_profile: {e:?}"),
        }
    }

    fn in_cwd(&self, p: &str) -> bool {
        let c = s(&self.cwd);
        !p.is_empty() && (!p.starts_with('/') || p == c || p.starts_with(&format!("{c}/")))
    }

    /// `bad_runs(runs, check)`: each run with the relative HOME shows the key's use-time refusal, never a whole-run
    /// `profile` refusal; nothing in the current folder is offered, removed or changed.
    fn bad_runs(
        &self,
        runs: &[(bool, Vec<String>)],
        check: impl Fn(&Value, bool, &[String]),
    ) -> Map<String, Value> {
        let prof = self.b.profile(); // validated with the test's absolute HOME
        assert!(
            !self.validation_refuses(),
            "V6-1: ~ paths pass validation (also with a relative HOME)"
        );
        let before = snapshot(&self.cwd, &[]);
        for (apply, ps) in runs {
            let r = {
                let _g = self.home(HOME);
                self.b.run_h(Go {
                    apply: *apply,
                    paths: ps.clone(),
                    profile: Some(prof.clone()),
                    ..Default::default()
                })
            };
            assert!(
                !starts_word(&reason_of(&r), "profile"),
                "V7-T1: no whole-run profile refusal: {r}"
            );
            assert!(!any_verb(&r, "RECLAIMED"), "{r}");
            assert!(
                !items(&r)
                    .iter()
                    .any(|i| i["verb"] != "KEEP" && self.in_cwd(i["path"].as_str().unwrap_or(""))),
                "{r}"
            );
            check(&r, *apply, ps);
        }
        assert_eq!(
            snapshot(&self.cwd, &[]),
            before,
            "nothing in the current folder changed"
        );
        prof
    }

    /// `control(prof)`: the same profile with HOME = the absolute folder of the same name.
    fn control(&self, prof: &Map<String, Value>) -> Value {
        let _g = self.home(&s(&self.rel));
        self.b.run_h(Go {
            profile: Some(prof.clone()),
            ..Default::default()
        })
    }
}

// from tests/test_hygiene_v5.py: V5T2RelativeHome.test_cache_path
#[test]
fn v5t2_cache_path() {
    let mut h = rel_home("v5t2-cache");
    let cache = h.rel.join("cache").join("build");
    write(&cache.join("old-dir").join("a.o"), x4096());
    write(&cache.join("old.bin"), x4096());
    h.b.rules = vec![h.b.cache_rule("C1", "~/cache/build", &[])];
    let check = |r: &Value, _: bool, _: &[String]| {
        let c1: Vec<Value> = items(r).into_iter().filter(|i| i["rule"] == "C1").collect();
        assert_eq!(
            c1.len(),
            1,
            "one item for the cache; its children are never offered: {c1:?}"
        );
        assert_eq!(
            (
                c1[0]["verb"].as_str().unwrap_or(""),
                reason_word(&c1[0]).as_str()
            ),
            ("KEEP", "protected"),
            "{}",
            c1[0]
        );
        assert!(
            c1[0]["reason"]
                .as_str()
                .unwrap_or("")
                .contains("unusable cache path"),
            "{}",
            c1[0]
        );
    };
    let prof = h.bad_runs(&[(false, vec![]), (true, vec![])], check);
    assert!(cache.join("old-dir").join("a.o").is_file());
    let r = h.control(&prof);
    assert_eq!(
        h.b.item(&r, &cache.join("old-dir"))["verb"],
        "WOULD-RECLAIM",
        "the fixture is meaningful: a relative use would offer this child"
    );
}

// from tests/test_hygiene_v5.py: V5T2RelativeHome.test_pins_file
#[test]
fn v5t2_pins_file() {
    // a readable pin set without the fresh tree makes it SUPERSEDED; a pins_file that does not expand is
    // PIN_SET_UNKNOWN: every tree of the rule pinned
    let mut h = rel_home("v5t2-pins");
    let tree = h.b.add_tree("fresh-a", true, None);
    write(
        &h.rel.join("pins.json"),
        json!([s(&h.b.trees.join("other"))]).to_string(),
    );
    h.b.rules = vec![h.b.rule(&[("pins_file", json!("~/pins.json"))])];
    let b = &h.b;
    let check = |r: &Value, apply: bool, ps: &[String]| {
        b.assert_keep(r, &tree, "pinned");
        if apply && !ps.is_empty() {
            assert_eq!(exit_of(r), 3, "{r}");
        }
    };
    let prof = h.bad_runs(
        &[(false, vec![]), (true, vec![]), (true, paths(&[&tree]))],
        check,
    );
    h.b.assert_untouched(&tree);
    assert_eq!(
        h.b.item(&h.control(&prof), &tree)["verb"],
        "WOULD-RECLAIM",
        "the fixture is meaningful: the relative pins file would supersede the tree"
    );
}

// from tests/test_hygiene_v5.py: V5T2RelativeHome.test_holds_files_entry
#[test]
fn v5t2_holds_files_entry() {
    let mut h = rel_home("v5t2-holds");
    let tree = h.b.tree("old-a");
    write(
        &h.rel.join("holds.json"),
        json!({"evidence_roots": [], "never_touch": []}).to_string(),
    );
    h.b.set_hygiene(&[
        ("holds_files", json!(["~/holds.json"])),
        ("holds_keys", json!(["evidence_roots", "never_touch"])),
    ]);
    let check = |r: &Value, _: bool, _: &[String]| {
        assert_eq!(
            exit_of(r),
            3,
            "holds_unreadable refuses the whole run, in a dry run too: {r}"
        );
        assert!(starts_word(&reason_of(r), "holds_unreadable"), "{r}");
        assert!(
            with_verbs(r, &["RECLAIMED", "WOULD-RECLAIM"]).is_empty(),
            "{r}"
        );
    };
    let prof = h.bad_runs(
        &[(false, vec![]), (true, vec![]), (true, paths(&[&tree]))],
        check,
    );
    h.b.assert_untouched(&tree);
    assert_eq!(
        h.b.item(&h.control(&prof), &tree)["verb"],
        "WOULD-RECLAIM",
        "the fixture is meaningful: the relative holds file would be read and pass"
    );
}

// from tests/test_hygiene_v5.py: V5T2RelativeHome.test_hold_command_program
#[test]
fn v5t2_hold_command_program() {
    let mut h = rel_home("v5t2-holdcmd");
    let tree = h.b.tree("old-a");
    let ran = h.b.base.join("relative-holdcheck-ran"); // outside the current folder
    mm_tests_jobs::script(
        &h.rel.join("bin").join("holdcheck"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> {}\nexit 0\n",
            quote(&s(&ran))
        ),
    );
    h.b.set_hygiene(&[
        ("hold_command", json!(["~/bin/holdcheck", "--op", "delete"])),
        ("hold_command_timeout_s", json!(10)),
    ]);
    let b = &h.b;
    let check = |r: &Value, apply: bool, ps: &[String]| {
        b.assert_keep(r, &tree, "held_command");
        if apply && !ps.is_empty() {
            assert_eq!(exit_of(r), 3, "{r}");
        }
    };
    let prof = h.bad_runs(
        &[(false, vec![]), (true, vec![]), (true, paths(&[&tree]))],
        check,
    );
    assert!(
        !lexists(&ran),
        "the program was not run relative to the current folder"
    );
    h.b.assert_untouched(&tree);
    assert_eq!(
        h.b.item(&h.control(&prof), &tree)["verb"],
        "WOULD-RECLAIM",
        "the fixture is meaningful: the relative program would run and pass"
    );
    assert!(lexists(&ran), "the control ran the program");
}

// ------------------------------------------------------------------------------------------------ V5-T3 (N26)

const BULK: usize = 1100;
const LIMIT: i64 = 1000; // the smallest allowed hygiene.walk_max_files (section 2)

/// SupervisorPass.setUp: the stale rule with the superseded marker.
fn sup_pass(name: &str) -> Hyg {
    let mut b = Hyg::new(name);
    b.rules = vec![b.rule(&[("superseded_marker", json!(MARKER))])];
    b
}

/// `bulk_tree(name)`: superseded, 1100 ignored files at its top level, one commit of its own (unmerged), clean.
fn bulk_tree(b: &Hyg, name: &str) -> PathBuf {
    let info = b.repo.join(".git").join("info");
    fs::create_dir_all(&info).unwrap();
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(info.join("exclude"))
        .unwrap();
    f.write_all(b"/bulk-*\n").unwrap();
    let tree = b.superseded(name, None);
    for n in 0..BULK {
        fs::write(tree.join(format!("bulk-{n:04}")), "x").unwrap();
    }
    b.commit_in(&tree, "side.txt");
    assert_eq!(
        b.git_in(&tree, &["status", "--porcelain"]),
        "",
        "the fixture tree is clean"
    );
    tree
}

/// `assert_part(part, tree, unknown)`.
fn assert_part(part: &Value, tree: &Path, unknown: bool) {
    let t = s(tree);
    let in_unknown = part["unknown"]
        .as_array()
        .is_some_and(|a| a.contains(&json!(t)));
    let stale = Hyg::part_paths(part, "stale");
    let large = Hyg::part_paths(part, "large");
    if unknown {
        assert!(in_unknown, "{part}");
        assert!(!stale.contains(&t) && !large.contains(&t), "{part}");
    } else {
        assert!(stale.contains(&t), "{part}");
        assert!(!in_unknown, "{part}");
    }
}

fn tree_items(b: &Hyg, tree: &Path) -> Vec<Value> {
    b.cleanup_items()
        .into_iter()
        .filter(|i| i["path"] == s(tree))
        .collect()
}

// from tests/test_hygiene_v5.py: V5T3UnfinishedWalkIsUnknown.test_superseded_tree_with_an_unfinished_walk
#[test]
fn v5t3_superseded_tree_with_an_unfinished_walk() {
    let b = sup_pass("v5t3-unknown");
    let tree = bulk_tree(&b, "old-big");
    let st = b.settings(&[("hygiene.walk_max_files", json!(LIMIT))]);
    assert_part(&b.scan(Some(st), Some(b.t_now())), &tree, true);
    b.supervise_settings(&[("hygiene.walk_max_files", json!(LIMIT))]);
    b.supervise();
    assert_part(&b.list_part()["hygiene"], &tree, true);
    let mine = tree_items(&b, &tree);
    assert_eq!(
        mine.len(),
        1,
        "V7-T2: the cleanup list has one item for the tree: {mine:?}"
    );
    assert!(
        !mine.iter().any(|i| i
            .get("command")
            .is_some_and(|c| !c.is_null() && *c != json!(""))),
        "no cleanup-list command: {mine:?}"
    );
    assert_eq!(mine[0]["verb"], "KEEP", "{}", mine[0]);
    assert!(
        dumps(&mine[0]).contains("walk_unknown"),
        "the KEEP item carries the reason: {}",
        mine[0]
    );
    assert!(
        !b.alert_names().contains("STALE_WORKTREES"),
        "an UNKNOWN tree raises no alert by itself"
    );
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_v5.py: V5T3UnfinishedWalkIsUnknown.test_control_with_a_walk_that_finishes
#[test]
fn v5t3_control_with_a_walk_that_finishes() {
    let b = sup_pass("v5t3-control");
    let tree = bulk_tree(&b, "old-big");
    assert_part(&b.scan(None, Some(b.t_now())), &tree, false);
    b.supervise_settings(&[]);
    b.supervise();
    assert_part(&b.list_part()["hygiene"], &tree, false);
    let cmds: Vec<Value> = tree_items(&b, &tree)
        .into_iter()
        .map(|i| i["command"].clone())
        .collect();
    assert!(cmds.contains(&json!(reclaim_command(&tree))), "{cmds:?}");
    assert!(b.alert_names().contains("STALE_WORKTREES"));
}

// ------------------------------------------------------------------------------------------------ V5-T4 (N28)

/// `V5T4LastCheckGone.go(paths_named)`: the queue_read seam before the last check's queue read moves the tree out
/// of its place; only the last check's own gone branch can see it gone. KEEP gone, exit 0, no git action.
fn last_check_gone(name: &str, paths_named: bool) {
    let b = Hyg::new(name);
    let tree = b.tree("old-a");
    let moved = b.base.join("moved-old-a");
    let calls = Mutex::new(Vec::new());
    let seam = |c: QueueCall, _q: &str| {
        let last = c == QueueCall::LastCheck;
        calls.lock().unwrap().push(last);
        if last && !lexists(&moved) {
            rename(&tree, &moved);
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
    let first = calls.iter().position(|x| *x);
    assert!(
        first.is_some(),
        "the queue was read in the last check: {calls:?}"
    );
    assert!(
        calls[..first.unwrap()].contains(&false),
        "the scan or the re-check read the queue first: {calls:?}"
    );
    assert!(moved.is_dir(), "the seam moved the tree in the last check");
    assert_eq!(
        exit_of(&r),
        0,
        "gone is not a refusal for the exit code: {r}"
    );
    b.assert_keep(&r, &tree, "gone");
    assert_eq!(read(&moved.join("f")), "one\n");
    assert!(b.listed().contains(&s(&tree)), "no git action ran");
    assert!(b.branch_exists("old-a"));
}

// from tests/test_hygiene_v5.py: V5T4LastCheckGone.test_named_tree_moved_away_in_the_last_check
#[test]
fn v5t4_named_tree_moved_away_in_the_last_check() {
    last_check_gone("v5t4-named", true);
}

// from tests/test_hygiene_v5.py: V5T4LastCheckGone.test_tree_moved_away_in_the_last_check_without_path
#[test]
fn v5t4_tree_moved_away_in_the_last_check_without_path() {
    last_check_gone("v5t4-all", false);
}
