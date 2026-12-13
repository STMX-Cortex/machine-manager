// SPDX-License-Identifier: Apache-2.0
//! Worktree and cache hygiene, `mm reclaim` (contract H1 sections 1, 2 and 4; H2 section 14.3), from
//! tests/test_hygiene_reclaim.py: T3 to T22, T24 to T26 and the section 2 settings.
//!
//! Each test makes a real git repository with real worktrees, a temporary HOME and data folder, its own profile file
//! and a fake queue folder (`mm_tests_jobs::hygiene::Hyg`); locks are real flocks held by this process, and processes
//! that hold a tree are children this test starts and ends itself. Every refusal test also shows that nothing was
//! removed: the tree still exists and `git worktree list` still lists it. Expected values come from the contract:
//! reason words, verbs, exit codes, receipt keys; free texts are matched only on the parts the contract fixes.
//!
//! Age is max(st_mtime, st_ctime) per entry (V2-7), and a ctime cannot be set back: the run gets a clock 30 days
//! ahead (`Hyg::now`); a FRESH tree gets its times set to that clock. The `mm` program runs on the real clock, so its
//! cases make a tree STALE with the superseded marker.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::hygiene::*;
use mm_tests_jobs::{base_settings, read, s, write};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Instant;

const MM: &str = env!("CARGO_BIN_EXE_mm-r6-jobs-fixture");

// ------------------------------------------------------------------------------------------------ T3, T4

// from tests/test_hygiene_reclaim.py: T3DryRun.test_dry_run_lists_a_clean_stale_tree_and_changes_nothing
#[test]
fn t3_dry_run_lists_a_clean_stale_tree_and_changes_nothing() {
    let b = Hyg::new("t3-dry");
    let tree = b.tree("old-a");
    let before = (tree_state(&tree), b.listed(), b.git(&["branch", "--list"]));
    let r = b.dry();
    assert_eq!(exit_of(&r), 0, "{r}");
    let it = b.item(&r, &tree);
    assert_eq!(
        (&it["kind"], &it["rule"], &it["verb"]),
        (&json!("worktree"), &json!("W1"), &json!("WOULD-RECLAIM"))
    );
    assert_eq!(r["freed_bytes"], json!(0));
    assert_eq!(
        (tree_state(&tree), b.listed(), b.git(&["branch", "--list"])),
        before
    );
    let want = format!(" WOULD-RECLAIM rule=W1 path={} ", s(&tree));
    assert!(read(&b.log).contains(&want), "{}", read(&b.log));
}

// from tests/test_hygiene_reclaim.py: T4Apply.test_apply_removes_the_tree_through_git_and_keeps_its_branch
#[test]
fn t4_apply_removes_the_tree_through_git_and_keeps_its_branch() {
    let b = Hyg::new("t4-apply");
    let tree = b.tree("old-a");
    let keep = b.add_tree("fresh-b", true, None);
    let r = b.run_h(Go {
        apply: true,
        ..Default::default()
    });
    assert_eq!(exit_of(&r), 0, "{r}");
    let it = b.item(&r, &tree);
    assert_eq!(
        (&it["kind"], &it["verb"]),
        (&json!("worktree"), &json!("RECLAIMED"))
    );
    assert!(is_int(&it["bytes"]), "{it}");
    assert!(it["bytes"].as_i64().unwrap() > 0, "{it}");
    assert!(
        !b.listed().contains(&s(&tree)),
        "git worktree list no longer shows it"
    );
    assert!(!mm_tests_jobs::lexists(&tree));
    assert!(b.branch_exists("old-a"), "the branch is never deleted");
    assert_eq!(b.assert_keep(&r, &keep, "fresh")["kind"], "worktree");
    b.assert_untouched(&keep);
    assert!(b.repo.join("f").is_file());
}

// from tests/test_hygiene_reclaim.py: T4Apply.test_apply_with_path_removes_only_the_named_tree
#[test]
fn t4_apply_with_path_removes_only_the_named_tree() {
    let b = Hyg::new("t4-path");
    let (a, bb) = (b.tree("old-a"), b.tree("old-b"));
    let r = b.apply(&[&a]);
    assert_eq!(exit_of(&r), 0, "{r}");
    assert_eq!(b.item(&r, &a)["verb"], "RECLAIMED");
    assert!(!b.listed().contains(&s(&a)));
    b.assert_untouched(&bb);
}

// ------------------------------------------------------------------------------------------------ T5, T6: R1

// from tests/test_hygiene_reclaim.py: T5QueueBusy.test_held_slot_refuses_the_whole_apply_with_exit_4
#[test]
fn t5_held_slot_refuses_the_whole_apply_with_exit_4() {
    let b = Hyg::new("t5-slot");
    let tree = b.tree("old-a");
    b.hold_slot(".slot.1");
    let r = b.run_h(Go {
        apply: true,
        ..Default::default()
    });
    assert_eq!(exit_of(&r), 4, "{r}");
    assert!(dumps(&r).contains("queue_busy"), "{r}");
    assert!(!any_verb(&r, "RECLAIMED"));
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_reclaim.py: T5QueueBusy.test_held_slot_refuses_a_named_tree_with_exit_4
#[test]
fn t5_held_slot_refuses_a_named_tree_with_exit_4() {
    let b = Hyg::new("t5-named");
    let tree = b.tree("old-a");
    b.hold_slot(".slot.2");
    assert_eq!(exit_of(&b.apply(&[&tree])), 4);
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_reclaim.py: T5QueueBusy.test_dry_run_with_a_held_slot_shows_keep_queue_busy
#[test]
fn t5_dry_run_with_a_held_slot_shows_keep_queue_busy() {
    let b = Hyg::new("t5-dry");
    let tree = b.tree("old-a");
    b.hold_slot(".slot.1");
    let r = b.dry();
    assert_eq!(exit_of(&r), 0, "{r}");
    b.assert_keep(&r, &tree, "queue_busy");
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_reclaim.py: T5QueueBusy.test_unreadable_queue_counts_as_busy
#[test]
fn t5_unreadable_queue_counts_as_busy() {
    let b = Hyg::new("t5-unreadable");
    let tree = b.tree("old-a");
    fs::set_permissions(&b.q, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&b.q).is_ok() {
        fs::set_permissions(&b.q, fs::Permissions::from_mode(0o700)).unwrap();
        eprintln!(
            "skipped: this user reads a folder of mode 000 (root): no unreadable queue can be made"
        );
        return;
    }
    let r = b.run_h(Go {
        apply: true,
        ..Default::default()
    });
    fs::set_permissions(&b.q, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(exit_of(&r), 4, "{r}");
    assert!(dumps(&r).contains("queue_busy"), "{r}");
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_reclaim.py: T6GateHeld.test_held_gate_lock_refuses_with_exit_4
#[test]
fn t6_held_gate_lock_refuses_with_exit_4() {
    let b = Hyg::new("t6-gate");
    let tree = b.tree("old-a");
    b.hold_lock(".gate.lock", "X 4242 fixture-gate\n");
    let r = b.run_h(Go {
        apply: true,
        ..Default::default()
    });
    assert_eq!(exit_of(&r), 4, "{r}");
    assert!(dumps(&r).contains("queue_busy"), "{r}");
    b.assert_untouched(&tree);
}

// ------------------------------------------------------------------------------------------------ T7, T8: R2

// from tests/test_hygiene_reclaim.py: T7T8InUse.test_child_with_its_cwd_in_the_tree_keeps_it (T7)
#[test]
fn t7_child_with_its_cwd_in_the_tree_keeps_it() {
    if let Some(why) = inuse_tool_missing() {
        eprintln!("skipped: {why}");
        return;
    }
    let b = Hyg::new("t7-cwd");
    let tree = b.tree("old-a");
    b.kids
        .lock()
        .unwrap()
        .spawn_in(&["/bin/sleep", "60"], Some(&tree));
    let r = b.apply(&[&tree]);
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "in_use");
    b.assert_untouched(&tree);
}

/// A child that holds `file` open (read only) on descriptor 3 until the test ends it; it prints "open" once the
/// file is open (the Python HOLD_OPEN child, as a shell).
fn hold_open(b: &Hyg, file: &Path) {
    let f = s(file);
    let (_, line) = b.kids.lock().unwrap().spawn_reading_line(&[
        "/bin/sh",
        "-c",
        "exec 3<\"$1\"; echo open; exec /bin/sleep 60",
        "sh",
        &f,
    ]);
    assert_eq!(line, "open\n");
}

// from tests/test_hygiene_reclaim.py: T7T8InUse.test_child_holding_an_open_file_in_the_tree_keeps_it (T8)
#[test]
fn t8_child_holding_an_open_file_in_the_tree_keeps_it() {
    if let Some(why) = inuse_tool_missing() {
        eprintln!("skipped: {why}");
        return;
    }
    let b = Hyg::new("t8-open");
    let tree = b.tree("old-a");
    hold_open(&b, &tree.join("f"));
    let r = b.apply(&[&tree]);
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "in_use");
    b.assert_untouched(&tree);
    assert_eq!(read(&tree.join("f")), "one\n");
}

// ------------------------------------------------------------------------------------------------ T9, T10: R5

// from tests/test_hygiene_reclaim.py: T9T10Dirty.test_modified_file_keeps_the_tree (T9)
#[test]
fn t9_modified_file_keeps_the_tree() {
    let b = Hyg::new("t9-dirty");
    let tree = b.tree("old-a");
    write(&tree.join("f"), "two\n");
    let r = b.apply(&[&tree]);
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "dirty");
    b.assert_untouched(&tree);
    assert_eq!(read(&tree.join("f")), "two\n");
}

// from tests/test_hygiene_reclaim.py: T9T10Dirty.test_untracked_file_keeps_the_tree (T10)
#[test]
fn t10_untracked_file_keeps_the_tree() {
    let b = Hyg::new("t10-untracked");
    let tree = b.tree("old-a");
    write(&tree.join("new.txt"), "unique work\n");
    let r = b.apply(&[&tree]);
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "dirty");
    b.assert_untouched(&tree);
    assert!(tree.join("new.txt").is_file());
}

// ------------------------------------------------------------------------------------------------ T11 to T13: R3

// from tests/test_hygiene_reclaim.py: T11Held.test_root_equal_under_and_above_keep_the_tree
#[test]
fn t11_root_equal_under_and_above_keep_the_tree() {
    let mut b = Hyg::new("t11-held");
    let tree = b.tree("old-a");
    let cases = [
        (
            "root equal to the tree",
            json!({"evidence_roots": [s(&tree)], "never_touch": []}),
        ),
        (
            "tree under the root",
            json!({"evidence_roots": [], "never_touch": [s(&b.trees)]}),
        ),
        (
            "tree above the root",
            json!({"evidence_roots": [s(&tree.join("sub").join("deeper"))], "never_touch": []}),
        ),
        (
            "root in an added* object",
            json!({"evidence_roots": [], "never_touch": [],
                   "added_by_review": {"paths": [s(&tree)], "note": "kept for a review"}}),
        ),
    ];
    for (name, doc) in cases {
        b.hygiene.clear();
        b.holds(&doc);
        let r = b.apply(&[&tree]);
        assert_eq!(exit_of(&r), 3, "{name}: {r}");
        b.assert_keep(&r, &tree, "held");
        b.assert_untouched(&tree);
    }
}

// from tests/test_hygiene_reclaim.py: T11Held.test_unrelated_root_holds_nothing
#[test]
fn t11_unrelated_root_holds_nothing() {
    let mut b = Hyg::new("t11-unrelated");
    let tree = b.tree("old-a");
    b.holds(
        &json!({"evidence_roots": [s(&b.base.join("elsewhere"))], "never_touch": [],
                    "notes": [format!("not a key that holds paths: {}", s(&tree))]}),
    );
    assert_eq!(b.item(&b.dry(), &tree)["verb"], "WOULD-RECLAIM");
}

// from tests/test_hygiene_reclaim.py: T12HoldsUnreadable.test_missing_or_broken_holds_file_refuses_the_whole_run
#[test]
fn t12_missing_or_broken_holds_file_refuses_the_whole_run() {
    let mut b = Hyg::new("t12-holds");
    let tree = b.tree("old-a");
    let holds = b.base.join("holds.json");
    let cases: [(&str, Option<&str>); 4] = [
        ("missing", None),
        ("broken JSON", Some("{not json")),
        ("named key not a list", Some(r#"{"evidence_roots": "x"}"#)),
        (
            "named key holds a number",
            Some(r#"{"evidence_roots": [7], "never_touch": []}"#),
        ),
    ];
    for (name, text) in cases {
        if let Some(t) = text {
            fs::write(&holds, t).unwrap();
        }
        b.set_hygiene(&[
            ("holds_files", json!([s(&holds)])),
            ("holds_keys", json!(["evidence_roots", "never_touch"])),
        ]);
        for (apply, named) in [(true, false), (true, true), (false, false), (false, true)] {
            let r = b.run_h(Go {
                apply,
                paths: if named { paths(&[&tree]) } else { vec![] },
                ..Default::default()
            });
            assert_eq!(
                exit_of(&r),
                3,
                "{name}: V2-12: a whole-run refusal exits 3, in a dry run too: {r}"
            );
            assert!(dumps(&r).contains("holds_unreadable"), "{name}: {r}");
            assert!(reason_of(&r).starts_with("holds_unreadable"), "{name}: {r}");
            assert!(
                with_verbs(&r, &["RECLAIMED", "WOULD-RECLAIM"]).is_empty(),
                "{name}: {r}"
            );
            b.assert_untouched(&tree);
        }
    }
}

// from tests/test_hygiene_reclaim.py: T13HoldCommand.test_hold_command_exit_1_keeps_the_tree_and_gets_the_path_last
#[test]
fn t13_hold_command_exit_1_keeps_the_tree_and_gets_the_path_last() {
    let mut b = Hyg::new("t13-exit1");
    let tree = b.tree("old-a");
    let args = b.base.join("hold-args.txt");
    let cmd = b.script(
        "holdcheck-no",
        &format!("printf '%s\\n' \"$@\" > {}\nexit 1\n", quote(&s(&args))),
    );
    b.set_hygiene(&[
        ("hold_command", json!([s(&cmd), "--op", "delete"])),
        ("hold_command_timeout_s", json!(10)),
    ]);
    let r = b.apply(&[&tree]);
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "held_command");
    b.assert_untouched(&tree);
    let got: Vec<String> = read(&args).lines().map(String::from).collect();
    assert_eq!(
        got,
        ["--op", "delete", &s(&tree)],
        "the path is the last argument"
    );
}

// from tests/test_hygiene_reclaim.py: T13HoldCommand.test_hold_command_timeout_keeps_the_tree
#[test]
fn t13_hold_command_timeout_keeps_the_tree() {
    let mut b = Hyg::new("t13-timeout");
    let tree = b.tree("old-a");
    let cmd = b.script("holdcheck-slow", "exec /bin/sleep 5\n");
    b.set_hygiene(&[
        ("hold_command", json!([s(&cmd), "--op", "delete"])),
        ("hold_command_timeout_s", json!(1)),
    ]);
    let t0 = Instant::now();
    let r = b.apply(&[&tree]);
    assert!(
        t0.elapsed().as_secs_f64() < 4.5,
        "the command was not ended at its timeout"
    );
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "held_command");
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_reclaim.py: T13HoldCommand.test_hold_command_that_cannot_start_keeps_the_tree
#[test]
fn t13_hold_command_that_cannot_start_keeps_the_tree() {
    let mut b = Hyg::new("t13-nostart");
    let tree = b.tree("old-a");
    let missing = b.base.join("bin").join("no-such-holdcheck");
    b.set_hygiene(&[
        ("hold_command", json!([s(&missing)])),
        ("hold_command_timeout_s", json!(10)),
    ]);
    let r = b.apply(&[&tree]);
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "held_command");
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_reclaim.py: T13HoldCommand.test_hold_command_exit_0_passes
#[test]
fn t13_hold_command_exit_0_passes() {
    let mut b = Hyg::new("t13-exit0");
    let tree = b.tree("old-a");
    let cmd = b.script("holdcheck-yes", "exit 0\n");
    b.set_hygiene(&[
        ("hold_command", json!([s(&cmd), "--op", "delete"])),
        ("hold_command_timeout_s", json!(10)),
    ]);
    assert_eq!(b.item(&b.dry(), &tree)["verb"], "WOULD-RECLAIM");
}

// ------------------------------------------------------------------------------------------------ T14: R4

// from tests/test_hygiene_reclaim.py: T14Protected.test_protect_path_glob_and_protected_roots_keep_the_tree
#[test]
fn t14_protect_path_glob_and_protected_roots_keep_the_tree() {
    let mut b = Hyg::new("t14-protect");
    let tree = b.tree("old-a");
    let cases: [(&str, Value, Option<Vec<String>>); 4] = [
        ("protect path equal", json!({"protect": [s(&tree)]}), None),
        (
            "protect path above",
            json!({"protect": [s(&b.trees)]}),
            None,
        ),
        (
            "protect glob",
            json!({"protect": ["/opt/example/archive", "/*/trees/old-*"]}),
            None,
        ),
        (
            "deletes.protected_roots",
            json!({}),
            Some(vec!["{data}/repo".into(), s(&b.trees)]),
        ),
    ];
    for (name, hyg, roots) in cases {
        b.hygiene = hyg.as_object().unwrap().clone();
        b.protected_roots = roots.unwrap_or_else(|| vec!["{data}/repo".into()]);
        let r = b.apply(&[&tree]);
        assert_eq!(exit_of(&r), 3, "{name}: {r}");
        b.assert_keep(&r, &tree, "protected");
        b.assert_untouched(&tree);
    }
}

// from tests/test_hygiene_reclaim.py: T14Protected.test_forbidden_part_in_the_path_keeps_the_tree
#[test]
fn t14_forbidden_part_in_the_path_keeps_the_tree() {
    // deletes.forbidden_parts (".records" in the test profile): a root under such a part is never reclaimed
    let mut b = Hyg::new("t14-forbidden");
    let root = b.base.join(".records").join("trees");
    fs::create_dir_all(&root).unwrap();
    let tree = root.join("old-a");
    b.git(&["worktree", "add", "-q", "-b", "old-a", &s(&tree)]);
    b.rules = vec![b.rule(&[("roots", json!([s(&root)]))])];
    let r = b.run_h(Go {
        apply: true,
        ..Default::default()
    });
    assert!(!any_verb(&r, "RECLAIMED"), "{r}");
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_reclaim.py: T14Protected.test_unmatched_glob_protects_nothing
#[test]
fn t14_unmatched_glob_protects_nothing() {
    let mut b = Hyg::new("t14-unmatched");
    let tree = b.tree("old-a");
    b.set_hygiene(&[("protect", json!(["/*/kits/*", "/opt/example/archive"]))]);
    assert_eq!(b.item(&b.dry(), &tree)["verb"], "WOULD-RECLAIM");
}

// ------------------------------------------------------------------------------------------------ T15, T16

// from tests/test_hygiene_reclaim.py: T15Locked.test_locked_worktree_is_kept
#[test]
fn t15_locked_worktree_is_kept() {
    let b = Hyg::new("t15-locked");
    let tree = b.tree("old-a");
    b.git(&["worktree", "lock", "--reason", "fixture", &s(&tree)]);
    let r = b.apply(&[&tree]);
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "locked");
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_reclaim.py: T16Link.test_git_file_that_is_a_link_keeps_the_tree
#[test]
fn t16_git_file_that_is_a_link_keeps_the_tree() {
    let b = Hyg::new("t16-gitlink");
    let tree = b.tree("old-a");
    let g = tree.join(".git");
    let copy = b.base.join("gitfile-copy");
    fs::write(&copy, fs::read(&g).unwrap()).unwrap();
    rename(&g, &b.base.join("gitfile-original")); // the .git file moves out; a link takes its place
    symlink(&copy, &g);
    let r = b.run_h(Go {
        apply: true,
        ..Default::default()
    });
    assert_eq!(
        exit_of(&r),
        0,
        "a KEEP item not named by --path does not change the exit code: {r}"
    );
    b.assert_keep(&r, &tree, "link");
    b.assert_untouched(&tree);
    assert!(copy.is_file());
}

// from tests/test_hygiene_reclaim.py: T16Link.test_root_reached_through_a_link_is_not_entered
#[test]
fn t16_root_reached_through_a_link_is_not_entered() {
    let mut b = Hyg::new("t16-rootlink");
    let tree = b.tree("old-a");
    let link = b.base.join("trees-link");
    symlink(&b.trees, &link);
    b.rules = vec![b.rule(&[("roots", json!([s(&link)]))])];
    let r = b.run_h(Go {
        apply: true,
        ..Default::default()
    });
    assert!(
        items(&r)
            .iter()
            .any(|i| i["verb"] == "KEEP" && reason_word(i) == "link"),
        "{r}"
    );
    assert!(!any_verb(&r, "RECLAIMED"), "{r}");
    b.assert_untouched(&tree);
}

// ------------------------------------------------------------------------------------------------ T17, T18

fn superseded_rule(b: &mut Hyg) {
    b.rules = vec![b.rule(&[("superseded_marker", json!(MARKER))])];
}

// from tests/test_hygiene_reclaim.py: T17Superseded.test_marker_makes_a_fresh_tree_eligible_at_once
#[test]
fn t17_marker_makes_a_fresh_tree_eligible_at_once() {
    let mut b = Hyg::new("t17-marker");
    superseded_rule(&mut b);
    let tree = b.add_tree("new-a", true, None);
    write(&tree.join(MARKER), "replaced by a newer tree\n");
    assert_eq!(b.item(&b.dry(), &tree)["verb"], "WOULD-RECLAIM");
    let r = b.apply(&[&tree]);
    assert_eq!(exit_of(&r), 0, "{r}");
    assert_eq!(b.item(&r, &tree)["verb"], "RECLAIMED");
    assert!(!b.listed().contains(&s(&tree)));
    assert!(b.branch_exists("new-a"));
}

// from tests/test_hygiene_reclaim.py: T17Superseded.test_fresh_tree_without_marker_is_kept_fresh
#[test]
fn t17_fresh_tree_without_marker_is_kept_fresh() {
    let mut b = Hyg::new("t17-nomarker");
    superseded_rule(&mut b);
    let tree = b.add_tree("new-a", true, None);
    let r = b.apply(&[&tree]);
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "fresh");
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_reclaim.py: T17Superseded.test_marker_that_is_a_link_does_not_count
#[test]
fn t17_marker_that_is_a_link_does_not_count() {
    let mut b = Hyg::new("t17-markerlink");
    superseded_rule(&mut b);
    let tree = b.add_tree("new-a", true, None);
    let target = b.base.join("marker-target");
    write(&target, "x\n");
    symlink(&target, &tree.join(MARKER));
    let r = b.apply(&[&tree]);
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "fresh");
    b.assert_untouched(&tree);
}

fn pins_file(b: &Hyg, text: &str) -> String {
    let p = b.base.join("pins.json");
    fs::write(&p, text).unwrap();
    s(&p)
}

// from tests/test_hygiene_reclaim.py: T18Pins.test_tree_absent_from_a_readable_pin_set_is_eligible_at_once
#[test]
fn t18_tree_absent_from_a_readable_pin_set_is_eligible_at_once() {
    let mut b = Hyg::new("t18-absent");
    let tree = b.add_tree("new-a", true, None);
    let other = s(&b.trees.join("other-pinned"));
    for text in [
        json!([other]).to_string(),
        json!({"paths": [other]}).to_string(),
    ] {
        let p = pins_file(&b, &text);
        b.rules = vec![b.rule(&[("pins_file", json!(p))])];
        assert_eq!(b.item(&b.dry(), &tree)["verb"], "WOULD-RECLAIM", "{text}");
    }
    let r = b.apply(&[&tree]);
    assert_eq!(exit_of(&r), 0, "{r}");
    assert_eq!(b.item(&r, &tree)["verb"], "RECLAIMED");
    assert!(!b.listed().contains(&s(&tree)));
}

// from tests/test_hygiene_reclaim.py: T18Pins.test_listed_tree_and_tree_under_a_listed_path_are_pinned
#[test]
fn t18_listed_tree_and_tree_under_a_listed_path_are_pinned() {
    let mut b = Hyg::new("t18-pinned");
    let tree = b.tree("old-a");
    let cases = [
        ("pins_file list", json!([s(&tree)]).to_string(), Value::Null),
        (
            "pins_file paths",
            json!({"paths": [s(&b.trees)]}).to_string(),
            Value::Null,
        ),
        (
            "pins key",
            json!([s(&b.base.join("x"))]).to_string(),
            json!([s(&tree)]),
        ),
    ];
    for (name, text, pins) in cases {
        let p = pins_file(&b, &text);
        b.rules = vec![b.rule(&[("pins_file", json!(p)), ("pins", pins)])];
        let r = b.apply(&[&tree]);
        assert_eq!(exit_of(&r), 3, "{name}: {r}");
        b.assert_keep(&r, &tree, "pinned");
        b.assert_untouched(&tree);
    }
}

// from tests/test_hygiene_reclaim.py: T18Pins.test_unreadable_pin_set_pins_every_tree
#[test]
fn t18_unreadable_pin_set_pins_every_tree() {
    // PIN_SET_UNKNOWN fails closed: even a tree 30 days old is PINNED
    let mut b = Hyg::new("t18-unreadable");
    let tree = b.tree("old-a");
    let missing = s(&b.base.join("no-pins.json"));
    let cases: [(&str, Option<&str>); 5] = [
        ("missing", None),
        ("not JSON", Some("[not json")),
        ("wrong shape", Some(r#"{"paths": "x"}"#)),
        ("a number", Some("7")),
        ("list of numbers", Some("[1, 2]")),
    ];
    for (name, text) in cases {
        let p = match text {
            Some(t) => pins_file(&b, t),
            None => missing.clone(),
        };
        b.rules = vec![b.rule(&[("pins_file", json!(p))])];
        let r = b.apply(&[&tree]);
        assert_eq!(exit_of(&r), 3, "{name}: {r}");
        b.assert_keep(&r, &tree, "pinned");
        b.assert_untouched(&tree);
    }
}

// ------------------------------------------------------------------------------------------------ T19: R7

// from tests/test_hygiene_reclaim.py: T19Changed.test_folder_swapped_between_scan_and_recheck_is_kept
#[test]
fn t19_folder_swapped_between_scan_and_recheck_is_kept() {
    let b = Hyg::new("t19-swap");
    let tree = b.tree("old-a");
    let moved = b.base.join("moved-old-a");
    let calls = std::sync::Mutex::new(0usize);
    let swapped_in = std::sync::Mutex::new(None);
    // another folder with the same name and the same content (a clean copy, the same .git file, old times): only
    // its identity (st_dev, st_ino) differs, so only R7 can refuse it
    let swap = |_item: &serde_json::Map<String, Value>| {
        *calls.lock().unwrap() += 1;
        rename(&tree, &moved);
        copy_tree(&moved, &tree);
        *swapped_in.lock().unwrap() = Some(ident(&tree));
    };
    let r = b.run_h(Go {
        apply: true,
        paths: paths(&[&tree]),
        seams: Seams {
            before_action: Some(&swap),
            ..Default::default()
        },
        ..Default::default()
    });
    assert_eq!(
        *calls.lock().unwrap(),
        1,
        "before_action is called once per eligible item"
    );
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "changed");
    b.assert_untouched(&tree);
    assert_eq!(
        Some(ident(&tree)),
        *swapped_in.lock().unwrap(),
        "the swapped-in folder is still there"
    );
    assert_eq!(tree_state(&tree), tree_state(&moved));
    assert_eq!(read(&moved.join("f")), "one\n");
}

// from tests/test_hygiene_reclaim.py: T19Changed.test_folder_gone_before_the_recheck_is_kept_gone_without_a_refusal
#[test]
fn t19_folder_gone_before_the_recheck_is_kept_gone_without_a_refusal() {
    let b = Hyg::new("t19-gone");
    let tree = b.tree("old-a");
    let moved = b.base.join("moved-old-a");
    let gone = |_item: &serde_json::Map<String, Value>| rename(&tree, &moved);
    let r = b.run_h(Go {
        apply: true,
        paths: paths(&[&tree]),
        seams: Seams {
            before_action: Some(&gone),
            ..Default::default()
        },
        ..Default::default()
    });
    assert_eq!(
        exit_of(&r),
        0,
        "gone is not a refusal for the exit code: {r}"
    );
    b.assert_keep(&r, &tree, "gone");
    assert_eq!(read(&moved.join("f")), "one\n");
    assert!(b.listed().contains(&s(&tree)));
}

// from tests/test_hygiene_reclaim.py: T19Changed.test_no_before_action_call_without_an_eligible_item
#[test]
fn t19_no_before_action_call_without_an_eligible_item() {
    let b = Hyg::new("t19-nocall");
    let tree = b.add_tree("fresh-a", true, None);
    let calls = std::sync::Mutex::new(0usize);
    let count = |_item: &serde_json::Map<String, Value>| *calls.lock().unwrap() += 1;
    b.run_h(Go {
        apply: true,
        seams: Seams {
            before_action: Some(&count),
            ..Default::default()
        },
        ..Default::default()
    });
    assert_eq!(*calls.lock().unwrap(), 0);
    b.assert_untouched(&tree);
}

// ------------------------------------------------------------------------------------------------ T20, T21

// from tests/test_hygiene_reclaim.py: T20ApplyDisabled.test_apply_enabled_false_exits_3
#[test]
fn t20_apply_enabled_false_exits_3() {
    let b = Hyg::new("t20-disabled");
    let tree = b.tree("old-a");
    for st in [
        b.settings(&[("hygiene.apply_enabled", json!(false))]),
        base_settings(&[]),
    ] {
        let r = b.run_h(Go {
            apply: true,
            settings: Some(st),
            ..Default::default()
        });
        assert_eq!(exit_of(&r), 3, "{r}");
        assert!(dumps(&r).contains("apply_disabled"), "{r}");
        assert!(reason_of(&r).starts_with("apply_disabled"), "{r}");
        assert!(!any_verb(&r, "RECLAIMED"));
        b.assert_untouched(&tree);
    }
    let dry = b.run_h(Go {
        settings: Some(base_settings(&[])),
        ..Default::default()
    });
    assert_eq!(exit_of(&dry), 0, "the dry run needs no setting: {dry}");
}

// from tests/test_hygiene_reclaim.py: T20ApplyDisabled.test_cli_apply_with_default_settings_exits_3
#[test]
fn t20_cli_apply_with_default_settings_exits_3() {
    let b = Hyg::new("t20-cli");
    let tree = b.tree("old-a");
    b.write_profile();
    let (code, out, err) = b.mm(MM, &["reclaim", "--apply"]);
    assert_eq!(code, 3, "{out}{err}");
    assert!(out.contains("apply_disabled"), "{out}");
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_reclaim.py: T21NotACandidate.test_path_that_is_no_candidate_exits_3
#[test]
fn t21_path_that_is_no_candidate_exits_3() {
    let b = Hyg::new("t21-notcand");
    let tree = b.tree("old-a");
    let plain = b.base.join("plain-folder");
    fs::create_dir_all(&plain).unwrap();
    for p in [
        plain.clone(),
        b.base.join("no-such-folder"),
        tree.join("sub"),
        b.trees.clone(),
    ] {
        for apply in [true, false] {
            let r = b.run_h(Go {
                apply,
                paths: paths(&[&p]),
                ..Default::default()
            });
            assert_eq!(
                exit_of(&r),
                3,
                "{}: V2-12: exit 3 in a dry run too: {r}",
                p.display()
            );
            assert!(dumps(&r).contains("not_a_candidate"), "{r}");
            assert!(reason_of(&r).starts_with("not_a_candidate"), "{r}");
            assert!(!any_verb(&r, "RECLAIMED"));
            b.assert_untouched(&tree);
            assert!(plain.is_dir());
        }
    }
}

// from tests/test_hygiene_reclaim.py: T21NotACandidate.test_cli_path_that_is_no_candidate_exits_3
#[test]
fn t21_cli_path_that_is_no_candidate_exits_3() {
    let b = Hyg::new("t21-cli");
    let tree = b.tree("old-a");
    b.write_profile();
    b.mm_settings(&[("hygiene.apply_enabled", json!(true))]);
    let none = s(&b.base.join("no-such-folder"));
    let (code, out, err) = b.mm(MM, &["reclaim", "--apply", "--path", &none]);
    assert_eq!(code, 3, "{out}{err}");
    assert!(out.contains("not_a_candidate"), "{out}");
    b.assert_untouched(&tree);
}

// ------------------------------------------------------------------------------------------------ T22: caches

/// T22Cache.setUp: two caches (C1 offered, C2 protected), each with old children and one young child; C1 also holds
/// a link child to an outside folder. max_gb far under the size: bloated in every case.
struct T22 {
    b: Hyg,
    cache: std::path::PathBuf,
    locked_cache: std::path::PathBuf,
    outside: std::path::PathBuf,
}

fn fill(c: &Path) {
    for p in [
        c.join("old-dir").join("a.o"),
        c.join("old-dir").join("inner").join("b.o"),
        c.join("old-file.bin"),
    ] {
        write(&p, x4096());
    }
}

fn t22(name: &str) -> T22 {
    let mut b = Hyg::new(name);
    let cache = b.base.join("cache").join("build");
    let locked_cache = b.base.join("cache").join("kept");
    let outside = b.base.join("outside-target");
    write(&outside.join("precious"), "not part of the cache\n");
    fill(&cache);
    fill(&locked_cache);
    symlink(&outside, &cache.join("link-child"));
    for c in [&cache, &locked_cache] {
        let young = c.join("young-dir");
        write(&young.join("y.o"), "y".repeat(4096));
        set_age(&young, b.now - 60.0);
    }
    b.rules = vec![
        b.cache_rule("C1", &s(&cache), &[]),
        b.cache_rule("C2", &s(&locked_cache), &[("protected", json!(true))]),
    ];
    T22 {
        b,
        cache,
        locked_cache,
        outside,
    }
}

// from tests/test_hygiene_reclaim.py: T22Cache.test_old_children_go_young_child_cache_folder_and_protected_cache_stay
#[test]
fn t22_old_children_go_young_child_cache_folder_and_protected_cache_stay() {
    let t = t22("t22-cache");
    let b = &t.b;
    let before_locked = tree_state(&t.locked_cache);
    let dry = b.dry();
    assert_eq!(exit_of(&dry), 0, "{dry}");
    assert_eq!(
        mm_tests_jobs::names(&t.cache),
        ["link-child", "old-dir", "old-file.bin", "young-dir"]
    );
    assert!(
        items(&dry)
            .iter()
            .any(|i| i["kind"] == "cache" && i["verb"] == "WOULD-RECLAIM"),
        "{dry}"
    );
    let r = b.run_h(Go {
        apply: true,
        ..Default::default()
    });
    assert_eq!(exit_of(&r), 0, "{r}");
    let names = mm_tests_jobs::names(&t.cache);
    assert!(!names.contains(&"old-dir".to_string()), "{names:?}");
    assert!(!names.contains(&"old-file.bin".to_string()), "{names:?}");
    assert!(names.contains(&"young-dir".to_string()), "{names:?}");
    assert!(t.cache.join("young-dir").join("y.o").is_file());
    assert!(t.cache.is_dir(), "the cache folder itself stays");
    assert_eq!(
        read(&t.outside.join("precious")),
        "not part of the cache\n",
        "a link child is never followed"
    );
    assert_eq!(
        tree_state(&t.locked_cache),
        before_locked,
        "a protected cache is never touched"
    );
    let reclaimed = with_verbs(&r, &["RECLAIMED"]);
    assert!(!reclaimed.is_empty(), "{r}");
    let c = s(&t.cache);
    for i in &reclaimed {
        assert_eq!(
            (&i["kind"], &i["rule"]),
            (&json!("cache"), &json!("C1")),
            "{i}"
        );
        let p = i["path"].as_str().unwrap();
        assert!(p == c || p.starts_with(&format!("{c}/")), "{i}");
    }
    let freed = r["freed_bytes"].as_i64().unwrap();
    assert!(freed > 0, "{r}");
    assert_eq!(
        freed,
        reclaimed
            .iter()
            .map(|i| i["bytes"].as_i64().unwrap_or(0))
            .sum::<i64>()
    );
    let prot = b.items_under(&r, &t.locked_cache);
    assert!(!prot.is_empty(), "{r}");
    assert!(
        prot.iter()
            .all(|i| i["verb"] == "KEEP" && reason_word(i) == "protected" && i["kind"] == "cache"),
        "{prot:?}"
    );
}

// from tests/test_hygiene_reclaim.py: T22Cache.test_busy_queue_keeps_a_queue_dependent_cache
#[test]
fn t22_busy_queue_keeps_a_queue_dependent_cache() {
    let mut t = t22("t22-busy");
    t.b.rules.truncate(1);
    t.b.hold_slot(".slot.1");
    let r = t.b.run_h(Go {
        apply: true,
        ..Default::default()
    });
    assert_eq!(exit_of(&r), 4, "{r}");
    assert_eq!(
        mm_tests_jobs::names(&t.cache),
        ["link-child", "old-dir", "old-file.bin", "young-dir"]
    );
}

// from tests/test_hygiene_reclaim.py: T22Cache.test_queue_independent_cache_is_reclaimed_while_the_queue_is_busy
#[test]
fn t22_queue_independent_cache_is_reclaimed_while_the_queue_is_busy() {
    let mut t = t22("t22-independent");
    let c = s(&t.cache);
    t.b.rules = vec![t.b.cache_rule("C1", &c, &[("queue_independent", json!(true))])];
    t.b.hold_slot(".slot.1");
    let r = t.b.run_h(Go {
        apply: true,
        ..Default::default()
    });
    assert_eq!(exit_of(&r), 0, "{r}");
    let names = mm_tests_jobs::names(&t.cache);
    assert!(!names.contains(&"old-dir".to_string()), "{names:?}");
    assert!(names.contains(&"young-dir".to_string()), "{names:?}");
}

// ------------------------------------------------------------------------------------------------ T24: records

fn t24(name: &str) -> (Hyg, std::path::PathBuf, std::path::PathBuf) {
    let b = Hyg::new(name);
    let stale = b.tree("old-a");
    let dirty = b.tree("dirty-b");
    write(&dirty.join("new.txt"), "unique work\n");
    (b, stale, dirty)
}

/// `log_lines()`: every deletes.log line parses in today's format, machine test-machine, schema 1.
fn log_lines(b: &Hyg) -> Vec<mm_base::fs::DeleteLine> {
    read(&b.log)
        .lines()
        .map(|line| {
            let rec = mm_base::fs::parse_delete_line(line)
                .unwrap()
                .unwrap_or_else(|| panic!("a deletes.log line in today's format: {line}"));
            assert_eq!(
                (rec.machine_id.as_str(), rec.schema_version),
                ("test-machine", 1),
                "{line}"
            );
            rec
        })
        .collect()
}

fn check_receipt(b: &Hyg, r: &Value, mode: &str, code: i64, stale: &Path, dirty: &Path) {
    let mut keys: Vec<&str> = r.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut want = RECEIPT_KEYS.to_vec();
    want.sort_unstable();
    assert_eq!(keys, want);
    assert_eq!(
        (&r["schema"], &r["mode"], &r["exit"], &r["machine"]),
        (
            &json!(SCHEMA),
            &json!(mode),
            &json!(code),
            &json!("test-machine")
        )
    );
    assert!(
        is_float(&r["time"]),
        "V2-12: time in epoch seconds (float): {r}"
    );
    assert_eq!(
        r["time"].as_f64(),
        Some(b.now),
        "the receipt time is the run's time"
    );
    assert!(
        r["reason"].is_null(),
        "V2-12: reason is null when the whole run is not refused"
    );
    let mut got: Vec<String> = items(r)
        .iter()
        .map(|i| i["path"].as_str().unwrap().to_string())
        .collect();
    got.sort();
    let mut want_paths = vec![s(stale), s(dirty)];
    want_paths.sort();
    assert_eq!(got, want_paths);
    for i in items(r) {
        let mut ik: Vec<&str> = i.as_object().unwrap().keys().map(String::as_str).collect();
        ik.sort_unstable();
        let mut iw = ITEM_KEYS.to_vec();
        iw.sort_unstable();
        assert_eq!(ik, iw, "{i}");
        assert_eq!((&i["kind"], &i["rule"]), (&json!("worktree"), &json!("W1")));
        assert!(
            ["RECLAIMED", "WOULD-RECLAIM", "KEEP"]
                .iter()
                .any(|v| i["verb"] == *v),
            "{i}"
        );
        assert!(i["reason"].is_string(), "{i}");
        assert!(i["bytes"].is_null() || is_int(&i["bytes"]), "{i}");
    }
    let file = mm_tests_jobs::read_json(&b.receipt_file);
    assert!(
        same(&file, r),
        "the receipt file holds the returned object:\n{file}\n{r}"
    );
}

// from tests/test_hygiene_reclaim.py: T24Records.test_dry_run_receipt_and_lines
#[test]
fn t24_dry_run_receipt_and_lines() {
    let (b, stale, dirty) = t24("t24-dry");
    let r = b.dry();
    check_receipt(&b, &r, "dry-run", 0, &stale, &dirty);
    assert_eq!(r["freed_bytes"], json!(0));
    let (would, keep) = (b.item(&r, &stale), b.item(&r, &dirty));
    assert_eq!(would["verb"], "WOULD-RECLAIM");
    assert!(would["bytes"].as_i64().unwrap() > 0, "{would}");
    assert_eq!(
        (keep["verb"].as_str().unwrap(), reason_word(&keep).as_str()),
        ("KEEP", "dirty")
    );
    let recs = log_lines(&b);
    let mut ps: Vec<&str> = recs.iter().map(|x| x.path.as_str()).collect();
    ps.sort_unstable();
    let mut want = vec![s(&stale), s(&dirty)];
    want.sort();
    assert_eq!(ps, want, "one deletes.log line per item");
    let st = recs.iter().find(|x| x.path == s(&stale)).unwrap();
    assert_eq!(
        (st.verb.as_str(), st.rule.as_str()),
        ("WOULD-RECLAIM", "W1")
    );
    let dt = recs.iter().find(|x| x.path == s(&dirty)).unwrap();
    assert_eq!((dt.verb.as_str(), dt.rule.as_str()), ("KEEP", "W1"));
    assert!(
        dt.guard == "dirty" || dt.guard.starts_with("dirty:"),
        "{}",
        dt.guard
    );
}

// from tests/test_hygiene_reclaim.py: T24Records.test_apply_receipt_and_lines
#[test]
fn t24_apply_receipt_and_lines() {
    let (b, stale, dirty) = t24("t24-apply");
    let r = b.run_h(Go {
        apply: true,
        ..Default::default()
    });
    check_receipt(&b, &r, "apply", 0, &stale, &dirty);
    let done = b.item(&r, &stale);
    assert_eq!(done["verb"], "RECLAIMED");
    assert!(is_int(&done["bytes"]), "{done}");
    assert!(done["bytes"].as_i64().unwrap() > 0, "{done}");
    assert_eq!(r["freed_bytes"].as_i64(), done["bytes"].as_i64());
    assert_eq!(b.item(&r, &dirty)["verb"], "KEEP");
    let recs = log_lines(&b);
    let st = recs.iter().find(|x| x.path == s(&stale)).unwrap();
    assert_eq!(st.verb, "RECLAIMED");
    assert_eq!(
        st.bytes,
        done["bytes"].as_i64(),
        "RECLAIMED lines carry the bytes"
    );
    let dt = recs.iter().find(|x| x.path == s(&dirty)).unwrap();
    assert_eq!(dt.verb, "KEEP");
    assert!(
        dt.guard == "dirty" || dt.guard.starts_with("dirty:"),
        "{}",
        dt.guard
    );
}

// from tests/test_hygiene_reclaim.py: T24Records.test_cli_lines_and_json
#[test]
fn t24_cli_lines_and_json() {
    // the command runs on the real clock, so the stale tree is made STALE by the superseded marker (V2-7)
    let (mut b, stale, dirty) = t24("t24-cli");
    superseded_rule(&mut b);
    write(&stale.join(MARKER), "replaced\n");
    b.write_profile();
    let (code, out, err) = b.mm(MM, &["reclaim"]);
    assert_eq!(code, 0, "{out}{err}");
    let lines: Vec<&str> = out.lines().collect();
    let pre = format!("reclaim=WOULD-REMOVE kind=worktree path={} gb=", s(&stale));
    let would: Vec<&&str> = lines.iter().filter(|l| l.starts_with(&pre)).collect();
    assert_eq!(would.len(), 1, "{lines:?}");
    assert!(would[0].contains(" why="), "{}", would[0]);
    let kpre = format!("reclaim=KEEP kind=worktree path={} why=", s(&dirty));
    let keep: Vec<&&str> = lines.iter().filter(|l| l.starts_with(&kpre)).collect();
    assert_eq!(keep.len(), 1, "{lines:?}");
    assert!(keep[0].contains("dirty"), "{}", keep[0]);
    let (code, out, err) = b.mm(MM, &["reclaim", "--json"]);
    assert_eq!(code, 0, "{out}{err}");
    let printed: Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
    let file = mm_tests_jobs::read_json(&b.receipt_file);
    assert!(same(&printed, &file), "--json prints the receipt");
    assert_eq!(
        (&printed["schema"], &printed["mode"], &printed["exit"]),
        (&json!(SCHEMA), &json!("dry-run"), &json!(0))
    );
    b.assert_untouched(&stale);
    b.assert_untouched(&dirty);
}

// ------------------------------------------------------------------------------------------------ T25: profile

// from tests/test_hygiene_reclaim.py: T25ProfileErrors.test_a_valid_profile_with_every_new_key_has_no_error
#[test]
fn t25_a_valid_profile_with_every_new_key_has_no_error() {
    let mut b = Hyg::profile_base("t25-valid");
    valid(&mut b);
    let (path, errors) = b.check_errors(MM);
    assert_eq!(errors, Vec::<String>::new());
    let prof = mm_base::profile::load_profile(Some(&path)).unwrap();
    assert_eq!(
        prof["hygiene"]["holds_keys"],
        json!(["evidence_roots", "never_touch"])
    );
}

// from tests/test_hygiene_reclaim.py: T25ProfileErrors.test_each_bad_key_is_an_E_PROFILE_naming_the_key
#[test]
fn t25_each_bad_key_is_an_e_profile_naming_the_key() {
    let mut b = Hyg::profile_base("t25-bad");
    let home_parent = s(&b.td.root);
    let cases: Vec<(&str, &str, Value)> = vec![
        ("rule", "stale_hours", json!(0)),
        ("rule", "stale_hours", json!(-1)),
        ("rule", "stale_hours", json!("24")),
        ("rule", "stale_hours", json!(true)),
        ("rule", "stale_gb", json!(0)),
        ("rule", "stale_gb", json!("5")),
        ("rule", "superseded_marker", json!("a/b")),
        ("rule", "superseded_marker", json!(5)),
        ("rule", "pins_file", json!("relative/pins.json")),
        ("rule", "pins_file", json!(5)),
        ("rule", "pins", json!(["relative/path"])),
        ("rule", "pins", json!("/opt/example/pinned")),
        ("cache", "paths", json!(["relative/cache"])),
        ("cache", "paths", json!("/opt/example/cache")),
        ("cache", "max_gb", json!("20")),
        ("cache", "protected", json!("yes")),
        ("cache", "queue_independent", json!("no")),
        ("cache", "min_age_hours", json!("1")),
        ("cache", "unknown_cache_key", json!(1)),
        ("hygiene", "holds_files", json!(["relative/holds.json"])),
        ("hygiene", "holds_files", json!("/opt/example/holds.json")),
        ("hygiene", "holds_keys", json!("evidence_roots")),
        (
            "hygiene",
            "hold_command",
            json!("/opt/example/bin/holdcheck"),
        ),
        ("hygiene", "hold_command_timeout_s", json!("10")),
        ("hygiene", "protect", json!("/opt/example/archive")),
        ("hygiene", "unknown_hygiene_key", json!(1)),
        // V2-2: every protect entry, glob or not, starts with /, ~ or a {placeholder}
        ("hygiene", "protect", json!(["x/*"])),
        ("hygiene", "protect", json!(["kits/*"])),
        ("hygiene", "protect", json!(["/*/kits/*", "rel"])),
        ("hygiene", "protect", json!(["*/kits/*"])),
        // V2-21: a caches rule needs its id; a cache path equal to or above HOME, the data folder or / is refused
        ("cache", "id", Value::Null),
        ("cache", "paths", json!(["/"])),
        ("cache", "paths", json!(["~"])),
        ("cache", "paths", json!([home_parent])),
        ("cache", "paths", json!(["{data}"])),
        (
            "cache",
            "paths",
            json!(["/opt/example/cache/build", "{data}/.."]),
        ),
    ];
    for (where_, key, value) in cases {
        bad_key(&mut b, MM, where_, key, value);
    }
}

// from tests/test_hygiene_reclaim.py: T25ProfileErrors.test_a_profile_without_the_new_keys_still_loads_and_checks
#[test]
fn t25_a_profile_without_the_new_keys_still_loads_and_checks() {
    let mut b = Hyg::profile_base("t25-old");
    b.rules = vec![
        json!({"id": "W1", "type": "git_worktrees", "repo": s(&b.repo),
                          "roots": [s(&b.trees)], "merged_into": "main"}),
    ];
    let (path, errors) = b.check_errors(MM);
    assert_eq!(errors, Vec::<String>::new());
    let prof = mm_base::profile::load_profile(Some(&path)).unwrap();
    assert_eq!(prof["deletes"]["cleanup"][0]["id"], "W1");
}

// ------------------------------------------------------------------------------------------------ T26: usage

fn t26(name: &str) -> Hyg {
    let mut b = Hyg::profile_base(name);
    b.rules = vec![];
    b
}

// from tests/test_hygiene_reclaim.py: T26Usage.test_unknown_words_give_todays_usage_error
#[test]
fn t26_unknown_words_give_todays_usage_error() {
    let b = t26("t26-words");
    b.write_profile();
    // V2-17: --allow-dirty is removed, so it is an unknown word like any other
    let cases: [&[&str]; 5] = [
        &["--bogus"],
        &["stray"],
        &["--apply", "--force"],
        &["--allow-dirty"],
        &["--apply", "--allow-dirty"],
    ];
    for words in cases {
        let mut args = vec!["reclaim"];
        args.extend_from_slice(words);
        let (code, out, err) = b.mm(MM, &args);
        assert_eq!(code, 2, "{words:?}: {out}{err}");
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 1, "{lines:?}");
        let last = words.last().unwrap();
        let got = holes(lines[0], &["E_USAGE unknown words: ", "; fix: ", ""]);
        assert!(
            got.as_ref().is_some_and(|hs| hs[0].contains(last)),
            "{words:?}: {}",
            lines[0]
        );
    }
    assert!(!b.receipt_file.exists(), "a usage error writes no receipt");
}

// from tests/test_hygiene_reclaim.py: T26Usage.test_path_without_a_value_is_a_usage_error
#[test]
fn t26_path_without_a_value_is_a_usage_error() {
    let b = t26("t26-path");
    b.write_profile();
    let (code, out, err) = b.mm(MM, &["reclaim", "--path"]);
    assert_eq!(code, 2, "{out}{err}");
    assert!(
        out.starts_with("E_USAGE --path needs a value; fix: "),
        "{out}"
    );
}

// from tests/test_hygiene_reclaim.py: T26Usage.test_known_words_are_accepted
#[test]
fn t26_known_words_are_accepted() {
    let b = t26("t26-known");
    b.write_profile();
    let (code, out, err) = b.mm(MM, &["reclaim"]);
    assert_eq!(code, 0, "{out}{err}");
    let (code, out, err) = b.mm(MM, &["reclaim", "--json"]);
    assert_eq!(code, 0, "{out}{err}");
    let v: Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
    assert_eq!(v["schema"], SCHEMA);
}

// ------------------------------------------------------------------------------------------------ section 2

// from tests/test_hygiene_reclaim.py: HygieneSettings.test_defaults_and_ranges
#[test]
fn settings_defaults_and_ranges() {
    let b = Hyg::profile_base("settings");
    let d = mm_base::settings::defaults();
    let want = [
        ("hygiene.apply_enabled", json!(false)),
        ("hygiene.scheduled", json!(false)),
        ("hygiene.lsof_timeout_s", json!(20)),
        ("hygiene.walk_limit_s", json!(60)),
        ("hygiene.walk_max_files", json!(2000000)),
    ];
    for (k, v) in &want {
        let got = d.get(*k).cloned().unwrap_or(Value::Null);
        assert!(same(&got, v), "{k}: {got} != {v}");
    }
    let ranges: [(&str, [i64; 2], [i64; 2]); 3] = [
        ("hygiene.lsof_timeout_s", [1, 120], [0, 121]),
        ("hygiene.walk_limit_s", [1, 600], [0, 601]),
        ("hygiene.walk_max_files", [1000, 10000000], [999, 10000001]),
    ];
    for (key, good, bad) in ranges {
        for v in good {
            b.td.write_settings(&[(key, json!(v))]);
            let mut st = mm_base::settings::SettingsFile::new(None, None).unwrap();
            let got = st.load(true).and_then(|x| x.get(key).cloned());
            assert_eq!(got.and_then(|x| x.as_f64()), Some(v as f64), "{key} = {v}");
            assert!(st.problem.is_none(), "{key} = {v}: {:?}", st.problem);
        }
        for v in bad {
            b.td.write_settings(&[(key, json!(v))]);
            let mut st = mm_base::settings::SettingsFile::new(None, None).unwrap();
            st.load(true);
            assert!(
                st.problem.as_deref().unwrap_or("").contains(key),
                "{key} = {v}: {:?}",
                st.problem
            );
        }
    }
}
