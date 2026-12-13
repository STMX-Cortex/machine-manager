// SPDX-License-Identifier: Apache-2.0
//! Worktree and cache hygiene, Version 2 (contract H1 section 8; H2 section 14.3), from tests/test_hygiene_v2.py:
//! V2-T1 to V2-T8.
//!
//! The fixtures are those of hygiene_reclaim.rs (real git repositories and worktrees, a temporary HOME and data
//! folder, the test's own profile, a fake queue folder, real flocks, children this test starts and ends). The run's
//! clock is 30 days ahead of the files, so a tree made by the test is STALE unless it is made fresh. Every refusal
//! test also shows that nothing was removed. Changes "between scan and action" are made in the contract's test seam
//! `before_action` (`Seams::before_action`), never by timing.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::api::hygiene::LsofOutside;
use mm_tests_jobs::hygiene::*;
use mm_tests_jobs::{lexists, now, old, read, s, write};
use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MM: &str = env!("CARGO_BIN_EXE_mm-r6-jobs-fixture");

/// `seam(fn)`: a before_action that runs `f(item)` once (at its first call) and counts every call.
struct Seam<F: Fn(&Map<String, Value>) + Sync> {
    calls: Mutex<Vec<Map<String, Value>>>,
    f: F,
}

impl<F: Fn(&Map<String, Value>) + Sync> Seam<F> {
    fn new(f: F) -> Seam<F> {
        Seam {
            calls: Mutex::new(Vec::new()),
            f,
        }
    }
    fn call(&self, item: &Map<String, Value>) {
        let first = {
            let mut c = self.calls.lock().unwrap();
            c.push(item.clone());
            c.len() == 1
        };
        if first {
            (self.f)(item);
        }
    }
    fn count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

/// `assert_eligible(tree)`: the scan passes this tree (a dry run lists it WOULD-RECLAIM).
fn assert_eligible(b: &Hyg, tree: &Path) {
    assert_eq!(b.item(&b.dry(), tree)["verb"], "WOULD-RECLAIM");
}

// ------------------------------------------------------------------------------------------------ V2-T1 (S9)

/// `V2T1Recheck.go(tree, change, word, exits)`: the change made in the seam; the item is KEEP word; nothing removed.
fn recheck(
    b: &Hyg,
    tree: &Path,
    change: impl Fn(&Map<String, Value>) + Sync,
    word: &str,
    exits: &[i64],
) -> Value {
    assert_eligible(b, tree);
    let seam = Seam::new(change);
    let call = |i: &Map<String, Value>| seam.call(i);
    let r = b.run_h(Go {
        apply: true,
        paths: paths(&[tree]),
        seams: Seams {
            before_action: Some(&call),
            ..Default::default()
        },
        ..Default::default()
    });
    assert_eq!(
        seam.count(),
        1,
        "before_action is called once for the eligible tree"
    );
    assert!(exits.contains(&exit_of(&r)), "{r}");
    b.assert_keep(&r, tree, word);
    b.assert_untouched(tree);
    assert!(!any_verb(&r, "RECLAIMED"), "{r}");
    r
}

// from tests/test_hygiene_v2.py: V2T1Recheck.test_r1_slot_taken
#[test]
fn v2t1_r1_slot_taken() {
    let b = Hyg::new("v2t1-slot");
    let tree = b.tree("old-a");
    recheck(
        &b,
        &tree,
        |_| {
            b.hold_slot(".slot.1");
        },
        "queue_busy",
        &[3, 4],
    );
}

// from tests/test_hygiene_v2.py: V2T1Recheck.test_r1_gate_lock_taken
#[test]
fn v2t1_r1_gate_lock_taken() {
    let b = Hyg::new("v2t1-gate");
    let tree = b.tree("old-a");
    recheck(
        &b,
        &tree,
        |_| {
            b.hold_lock(".gate.lock", "X 4242 fixture-gate\n");
        },
        "queue_busy",
        &[3, 4],
    );
}

// from tests/test_hygiene_v2.py: V2T1Recheck.test_r2_process_opens_a_file
#[test]
fn v2t1_r2_process_opens_a_file() {
    if let Some(why) = inuse_tool_missing() {
        eprintln!("skipped: {why}");
        return;
    }
    let b = Hyg::new("v2t1-open");
    let tree = b.tree("old-a");
    let f = s(&tree.join("f"));
    recheck(
        &b,
        &tree,
        |_| {
            let (_, line) = b.kids.lock().unwrap().spawn_reading_line(&[
                "/bin/sh",
                "-c",
                "exec 3<\"$1\"; echo open; exec /bin/sleep 60",
                "sh",
                &f,
            ]);
            assert_eq!(line, "open\n");
        },
        "in_use",
        &[3],
    );
}

// from tests/test_hygiene_v2.py: V2T1Recheck.test_r3_holds_root_added
#[test]
fn v2t1_r3_holds_root_added() {
    let mut b = Hyg::new("v2t1-root");
    let tree = b.tree("old-a");
    let holds = b.holds(&json!({"evidence_roots": [], "never_touch": []}));
    let doc = json!({"evidence_roots": [s(&tree)], "never_touch": []}).to_string();
    recheck(
        &b,
        &tree,
        |_| fs::write(&holds, &doc).unwrap(),
        "held",
        &[3],
    );
}

// from tests/test_hygiene_v2.py: V2T1Recheck.test_r3_added_object_appears
#[test]
fn v2t1_r3_added_object_appears() {
    let mut b = Hyg::new("v2t1-added");
    let tree = b.tree("old-a");
    let holds = b.holds(&json!({"evidence_roots": [], "never_touch": []}));
    let doc =
        json!({"evidence_roots": [], "never_touch": [], "added_late": {"paths": [s(&b.trees)]}})
            .to_string();
    recheck(
        &b,
        &tree,
        |_| fs::write(&holds, &doc).unwrap(),
        "held",
        &[3],
    );
}

// from tests/test_hygiene_v2.py: V2T1Recheck.test_r3_hold_command_starts_failing
#[test]
fn v2t1_r3_hold_command_starts_failing() {
    let mut b = Hyg::new("v2t1-holdcmd");
    let tree = b.tree("old-a");
    let flag = b.base.join("hold-flag");
    let cmd = b.script(
        "holdcheck-flag",
        &format!("if [ -e {} ]; then exit 1; fi\nexit 0\n", quote(&s(&flag))),
    );
    b.set_hygiene(&[
        ("hold_command", json!([s(&cmd), "--op", "delete"])),
        ("hold_command_timeout_s", json!(10)),
    ]);
    recheck(
        &b,
        &tree,
        |_| write(&flag, "now held\n"),
        "held_command",
        &[3],
    );
}

// from tests/test_hygiene_v2.py: V2T1Recheck.test_r5_modified_file
#[test]
fn v2t1_r5_modified_file() {
    let b = Hyg::new("v2t1-modified");
    let tree = b.tree("old-a");
    recheck(
        &b,
        &tree,
        |_| write(&tree.join("f"), "two\n"),
        "dirty",
        &[3],
    );
    assert_eq!(read(&tree.join("f")), "two\n");
}

// from tests/test_hygiene_v2.py: V2T1Recheck.test_r5_untracked_file
#[test]
fn v2t1_r5_untracked_file() {
    let b = Hyg::new("v2t1-untracked");
    let tree = b.tree("old-a");
    recheck(
        &b,
        &tree,
        |_| write(&tree.join("new.txt"), "unique work\n"),
        "dirty",
        &[3],
    );
    assert!(tree.join("new.txt").is_file());
}

// from tests/test_hygiene_v2.py: V2T1Recheck.test_identity_checked_again_after_the_slow_checks
#[test]
fn v2t1_identity_checked_again_after_the_slow_checks() {
    // V2-4: the hold_command of the re-check (its second call) swaps the folder for a copy. The identity test must
    // run again right before the action, after the slow checks: KEEP changed.
    let mut b = Hyg::new("v2t1-identity");
    let tree = b.tree("old-a");
    let moved = b.base.join("moved-old-a");
    let count = b.base.join("hold-count");
    let (c, m, t) = (quote(&s(&count)), quote(&s(&moved)), quote(&s(&tree)));
    let body = format!(
        "n=$(cat {c} 2>/dev/null || echo 0)\nn=$((n + 1))\necho \"$n\" > {c}\n\
         if [ \"$n\" -ge 2 ] && [ ! -e {m} ]; then /bin/mv {t} {m} && /bin/cp -Rp {m} {t}; fi\nexit 0\n"
    );
    let cmd = b.script("holdcheck-swap", &body);
    b.set_hygiene(&[
        ("hold_command", json!([s(&cmd)])),
        ("hold_command_timeout_s", json!(10)),
    ]);
    let r = b.apply(&[&tree]);
    assert!(moved.is_dir(), "the hold command ran in the re-check");
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "changed");
    assert!(tree.is_dir(), "the swapped-in copy is not removed");
    assert_eq!(read(&moved.join("f")), "one\n");
}

// ------------------------------------------------------------------------------------------------ V2-T2 (B1)

const LEVELS: [&str; 4] = ["old-dir", "a", "b", "c"]; // depth 1 (the child itself) to 4 under the cache

/// V2T2CacheLinkSwap.setUp: cache/build/old-dir/a/b/c, one 4 KiB file per level and f.o at the bottom.
fn link_swap_fixture(name: &str) -> (Hyg, PathBuf, PathBuf) {
    let mut b = Hyg::new(name);
    let cache = b.base.join("cache").join("build");
    let mut p = cache.clone();
    for level in LEVELS {
        p = p.join(level);
        write(&p.join(format!("{level}.o")), x4096());
    }
    write(
        &cache
            .join("old-dir")
            .join("a")
            .join("b")
            .join("c")
            .join("f.o"),
        x4096(),
    );
    let child = cache.join("old-dir");
    b.rules = vec![b.cache_rule("C1", &s(&cache), &[])];
    (b, cache, child)
}

/// `swap_at(depth)`: in the seam, the folder at that depth becomes a link to an outside copy. Nothing outside the
/// cache changes, the link stays, the cache folder stays, the child is KEEP (changed, link or partial), exit 3.
fn swap_at(name: &str, depth: usize) {
    let (b, cache, child) = link_swap_fixture(name);
    let mut target = cache.clone();
    for level in &LEVELS[..depth] {
        target = target.join(level);
    }
    let victim = b.base.join(format!("victim-{depth}"));
    copy_tree(&target, &victim); // an outside folder with the same layout and files
    let outside = Mutex::new(None);
    let skip = [cache.as_path(), b.td.data.as_path()];
    let seam = Seam::new(|_| {
        rename(&target, &b.base.join(format!("moved-{depth}")));
        symlink(&victim, &target);
        *outside.lock().unwrap() = Some(snapshot(&b.base, &skip));
    });
    let call = |i: &Map<String, Value>| seam.call(i);
    let r = b.run_h(Go {
        apply: true,
        seams: Seams {
            before_action: Some(&call),
            ..Default::default()
        },
        ..Default::default()
    });
    assert_eq!(seam.count(), 1, "one eligible cache child");
    assert_eq!(
        Some(snapshot(&b.base, &skip)),
        *outside.lock().unwrap(),
        "nothing outside the cache was removed or changed"
    );
    assert!(target.is_symlink(), "the link is not removed");
    assert_eq!(fs::read_link(&target).unwrap(), victim);
    assert!(cache.is_dir(), "the cache folder stays");
    let mut mine = b.items_under(&r, &child);
    if mine.is_empty() {
        mine = b.items_under(&r, &cache);
    }
    assert!(!mine.is_empty(), "{r}");
    assert!(
        !mine
            .iter()
            .any(|i| i["verb"] == "RECLAIMED" && i["path"] == s(&child)),
        "{mine:?}"
    );
    assert!(
        mine.iter().any(|i| i["verb"] == "KEEP"
            && ["changed", "link", "partial"].contains(&reason_word(i).as_str())),
        "{mine:?}"
    );
    assert_eq!(
        exit_of(&r),
        3,
        "an eligible item that fails its re-check exits 3: {r}"
    );
}

// from tests/test_hygiene_v2.py: V2T2CacheLinkSwap.test_swap_the_child_itself
#[test]
fn v2t2_swap_the_child_itself() {
    swap_at("v2t2-depth1", 1);
}

// from tests/test_hygiene_v2.py: V2T2CacheLinkSwap.test_swap_a_depth_2_folder
#[test]
fn v2t2_swap_a_depth_2_folder() {
    swap_at("v2t2-depth2", 2);
}

// from tests/test_hygiene_v2.py: V2T2CacheLinkSwap.test_swap_a_depth_3_folder
#[test]
fn v2t2_swap_a_depth_3_folder() {
    swap_at("v2t2-depth3", 3);
}

// from tests/test_hygiene_v2.py: V2T2CacheLinkSwap.test_swap_a_depth_4_folder
#[test]
fn v2t2_swap_a_depth_4_folder() {
    swap_at("v2t2-depth4", 4);
}

// ------------------------------------------------------------------------------------------------ V2-T3 (B2, S3)

/// `keeps(tree, protect)`: KEEP protected, exit 3, nothing removed.
fn keeps(b: &mut Hyg, tree: &Path, protect: Value) {
    b.set_hygiene(&[("protect", protect)]);
    let r = b.apply(&[tree]);
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, tree, "protected");
    b.assert_untouched(tree);
}

// from tests/test_hygiene_v2.py: V2T3ProtectGlobs.test_home_glob_protects
#[test]
fn v2t3_home_glob_protects() {
    let mut b = Hyg::new("v2t3-home");
    let home = mm_tests_jobs::real(Path::new(&mm_base::paths::env_var("HOME").unwrap()));
    mm_base::paths::set_env("HOME", &s(&home)); // TempData sets it again for the next test
    let kits = home.join("kits");
    fs::create_dir_all(&kits).unwrap();
    b.rules = vec![b.rule(&[("roots", json!([s(&kits)]))])];
    let tree = b.add_tree("old-a", false, Some(&kits.join("old-a")));
    keeps(&mut b, &tree, json!(["~/kits/*"]));
}

// from tests/test_hygiene_v2.py: V2T3ProtectGlobs.test_placeholder_glob_protects
#[test]
fn v2t3_placeholder_glob_protects() {
    // {data} expands to the data folder; a tree root under it is protected by a {data} glob
    let mut b = Hyg::new("v2t3-placeholder");
    let data = mm_tests_jobs::real(&b.td.data);
    mm_base::paths::set_env("MM_DATA", &s(&data)); // globs match the real path; TempData sets it again
    let roots = data.join("trees");
    fs::create_dir_all(&roots).unwrap();
    b.rules = vec![b.rule(&[("roots", json!([s(&roots)]))])];
    let tree = b.add_tree("old-a", false, Some(&roots.join("old-a")));
    keeps(&mut b, &tree, json!(["{data}/tree?/*"]));
}

// from tests/test_hygiene_v2.py: V2T3ProtectGlobs.test_relative_glob_is_a_profile_error
#[test]
fn v2t3_relative_glob_is_a_profile_error() {
    let mut b = Hyg::new("v2t3-relative");
    for protect in [json!(["x/*"]), json!(["kits/*"])] {
        b.set_hygiene(&[("protect", protect.clone())]);
        let p = b.write_profile();
        let e = mm_base::profile::load_profile(Some(&p))
            .err()
            .unwrap_or_else(|| panic!("load_profile accepts protect = {protect}"));
        assert_eq!(e.code, "E_PROFILE", "{e:?}");
        assert!(format!("{e:?}").contains("protect"), "{e:?}");
    }
}

// from tests/test_hygiene_v2.py: V2T3ProtectGlobs.test_glob_protects_a_path_under_a_match
#[test]
fn v2t3_glob_protects_a_path_under_a_match() {
    let mut b = Hyg::new("v2t3-under");
    let tree = b.tree("old-a");
    keeps(&mut b, &tree, json!(["/*/tre?s"]));
}

// from tests/test_hygiene_v2.py: V2T3ProtectGlobs.test_glob_protects_a_path_above_a_match
#[test]
fn v2t3_glob_protects_a_path_above_a_match() {
    let mut b = Hyg::new("v2t3-above");
    let tree = b.tree("old-a");
    keeps(&mut b, &tree, json!(["/*/old-a/f"])); // a tracked file in the tree matches
}

// from tests/test_hygiene_v2.py: V2T3ProtectGlobs.test_glob_above_a_match_in_a_cache_child
#[test]
fn v2t3_glob_above_a_match_in_a_cache_child() {
    let mut b = Hyg::new("v2t3-cache");
    let cache = b.base.join("cache").join("build");
    write(
        &cache.join("old-dir").join("inner").join("keep-me.o"),
        x4096(),
    );
    write(&cache.join("old-dir").join("a.o"), x4096());
    b.rules = vec![b.cache_rule("C1", &s(&cache), &[])];
    b.set_hygiene(&[("protect", json!(["/*/inner/keep-me.o"]))]);
    let before = tree_state(&cache.join("old-dir"));
    let r = b.run_h(Go {
        apply: true,
        ..Default::default()
    });
    assert_eq!(tree_state(&cache.join("old-dir")), before);
    let hits: Vec<Value> = items(&r)
        .into_iter()
        .filter(|i| i["path"] == s(&cache.join("old-dir")) || i["path"] == s(&cache))
        .collect();
    assert!(
        hits.iter()
            .any(|i| i["verb"] == "KEEP" && reason_word(i) == "protected"),
        "{r}"
    );
}

// from tests/test_hygiene_v2.py: V2T3ProtectGlobs.test_unmatched_globs_protect_nothing
#[test]
fn v2t3_unmatched_globs_protect_nothing() {
    let mut b = Hyg::new("v2t3-unmatched");
    let tree = b.tree("old-a");
    b.set_hygiene(&[(
        "protect",
        json!(["/*/kits/*", "~/kits/*", "/*/old-a/nothing-here"]),
    )]);
    assert_eq!(b.item(&b.dry(), &tree)["verb"], "WOULD-RECLAIM");
}

// ------------------------------------------------------------------------------------------------ supervisor passes

/// SupervisorPass.setUp: the real clock (+60 s) and the stale rule with the superseded marker.
fn sup_pass(name: &str) -> Hyg {
    let mut b = Hyg::new(name);
    b.rules = vec![b.rule(&[("superseded_marker", json!(MARKER))])];
    b
}

// from tests/test_hygiene_v2.py: V2T4Scheduled.test_scheduled_and_apply_enabled_reclaim_in_the_deletes_pass
#[test]
fn v2t4_scheduled_and_apply_enabled_reclaim_in_the_deletes_pass() {
    let b = sup_pass("v2t4-scheduled");
    let tree = b.superseded("old-a", None);
    b.supervise_settings(&[
        ("hygiene.apply_enabled", json!(true)),
        ("hygiene.scheduled", json!(true)),
    ]);
    b.supervise();
    let r = b
        .receipt()
        .expect("the scheduled run writes state/reclaim-last.json");
    assert_eq!(
        (&r["schema"], &r["mode"]),
        (&json!(SCHEMA), &json!("apply"))
    );
    assert_eq!(b.item(&r, &tree)["verb"], "RECLAIMED");
    assert!(!b.listed().contains(&s(&tree)));
    assert!(!lexists(&tree));
    assert!(b.branch_exists("old-a"));
    let recs: Vec<_> = b
        .log_records()
        .into_iter()
        .filter(|x| x.path == s(&tree) && x.verb == "RECLAIMED")
        .collect();
    assert_eq!(recs.len(), 1, "{:?}", b.log_records());
}

/// `no_run(**settings)`: no receipt, no RECLAIMED or WOULD-RECLAIM line, the tree untouched, the list did run.
fn no_run(name: &str, settings: &[(&str, Value)]) {
    let b = sup_pass(name);
    let tree = b.superseded("old-a", None);
    b.supervise_settings(settings);
    b.supervise();
    assert!(b.receipt().is_none(), "no scheduled run: no receipt");
    assert!(
        !b.log_records()
            .iter()
            .any(|x| x.verb == "RECLAIMED" || x.verb == "WOULD-RECLAIM"),
        "{:?}",
        b.log_records()
    );
    b.assert_untouched(&tree);
    assert!(
        b.list_part().get("hygiene").is_some(),
        "the cleanup list did run: {}",
        b.list_part()
    );
}

// from tests/test_hygiene_v2.py: V2T4Scheduled.test_scheduled_without_apply_enabled_does_not_run
#[test]
fn v2t4_scheduled_without_apply_enabled_does_not_run() {
    no_run(
        "v2t4-noapply",
        &[
            ("hygiene.apply_enabled", json!(false)),
            ("hygiene.scheduled", json!(true)),
        ],
    );
}

// from tests/test_hygiene_v2.py: V2T4Scheduled.test_apply_enabled_without_scheduled_does_not_run
#[test]
fn v2t4_apply_enabled_without_scheduled_does_not_run() {
    no_run(
        "v2t4-nosched",
        &[
            ("hygiene.apply_enabled", json!(true)),
            ("hygiene.scheduled", json!(false)),
        ],
    );
}

// from tests/test_hygiene_v2.py: V2T4Scheduled.test_refused_scheduled_run_raises_no_new_alert
#[test]
fn v2t4_refused_scheduled_run_raises_no_new_alert() {
    // the holds file is missing: the whole run is refused (exit 3). A first pass without the scheduled run gives the
    // alerts of the fixture (STALE_WORKTREES among them); the refused scheduled pass an hour later adds none
    let mut b = sup_pass("v2t4-refused");
    let tree = b.superseded("old-a", None);
    b.set_hygiene(&[
        (
            "holds_files",
            json!([s(&b.base.join("no-such-holds.json"))]),
        ),
        ("holds_keys", json!(["evidence_roots"])),
    ]);
    b.supervise_settings(&[
        ("hygiene.apply_enabled", json!(true)),
        ("hygiene.scheduled", json!(false)),
    ]);
    b.supervise();
    let before = b.alert_names();
    assert!(before.contains("STALE_WORKTREES"), "{before:?}");
    assert!(b.receipt().is_none());
    b.advance(3601.0); // the cleanup list is due again (deletes.cleanup_list_hours = 1)
    b.supervise_settings(&[
        ("hygiene.apply_enabled", json!(true)),
        ("hygiene.scheduled", json!(true)),
    ]);
    b.supervise();
    let r = b
        .receipt()
        .expect("the refused scheduled run writes its receipt");
    assert_eq!((&r["mode"], &r["exit"]), (&json!("apply"), &json!(3)));
    b.assert_untouched(&tree);
    let after = b.alert_names();
    // only the alerts the deletes pass and reclaim can raise: an hour of fixture time may add unrelated ones
    let mine = [
        "STALE_WORKTREES",
        "CACHE_BLOAT",
        "CLEANUP_LIST",
        "DELETES_FAILED",
        "LINK_SKIPPED",
    ];
    let new: Vec<&String> = after
        .difference(&before)
        .filter(|a| mine.contains(&a.as_str()) || a.contains("RECLAIM"))
        .collect();
    assert!(
        new.is_empty(),
        "a refused scheduled run raises no new alert: {new:?}"
    );
    assert!(after.contains("STALE_WORKTREES"), "the stale alert stays");
}

// from tests/test_hygiene_v2.py: V2T4Scheduled.test_busy_queue_scheduled_run_exits_4_and_removes_nothing
#[test]
fn v2t4_busy_queue_scheduled_run_exits_4_and_removes_nothing() {
    let b = sup_pass("v2t4-busy");
    let tree = b.superseded("old-a", None);
    b.hold_slot(".slot.1");
    b.supervise_settings(&[
        ("hygiene.apply_enabled", json!(true)),
        ("hygiene.scheduled", json!(true)),
    ]);
    b.supervise();
    let r = b.receipt().expect("a receipt");
    assert_eq!((&r["mode"], &r["exit"]), (&json!("apply"), &json!(4)));
    b.assert_untouched(&tree);
    assert!(b.alert_names().contains("STALE_WORKTREES"));
}

// ------------------------------------------------------------------------------------------------ V2-T5 (S11)

// from tests/test_hygiene_v2.py: V2T5CleanupList.test_items_and_cleanup_count
#[test]
fn v2t5_items_and_cleanup_count() {
    let mut b = sup_pass("v2t5-items");
    let side = b.superseded("side-a", Some(&b.trees.join("side a"))); // a space: the command is quoted
    b.commit_in(&side, "side.txt"); // unmerged: today's rule does not list it
    let done = b.superseded("done-b", None); // merged and clean: today's rule lists it
    let cache = b.base.join("cache").join("kept");
    write(&cache.join("old-dir").join("a.o"), x4096());
    let c2 = b.cache_rule("C2", &s(&cache), &[("protected", json!(true))]);
    b.rules.push(c2);
    b.supervise_settings(&[]);
    b.supervise();
    let items = b.cleanup_items();

    let side_items: Vec<&Value> = items.iter().filter(|i| i["path"] == s(&side)).collect();
    assert_eq!(side_items.len(), 1, "{items:?}");
    let it = side_items[0];
    assert_eq!(it["command"], reclaim_command(&side));
    assert_eq!(
        mm_tests_jobs::shlex_split(it["command"].as_str().unwrap()),
        ["mm", "reclaim", "--apply", "--path", &s(&side)]
    );
    assert_eq!(
        (&it["kind"], &it["state"], &it["immediate"]),
        (&json!("worktree"), &json!("STALE"), &json!(true))
    );
    assert!(it.get("newest_age_h").is_some(), "{it}");
    assert!(
        it["newest_age_h"].is_null() || it["newest_age_h"].is_number(),
        "{it}"
    );
    assert_eq!(it["rule"], "W1");

    let done_cmds: Vec<&Value> = items
        .iter()
        .filter(|i| i["path"] == s(&done))
        .map(|i| &i["command"])
        .collect();
    let old_cmd = mm_tests_jobs::api::jobs::shell_command(&[
        "git",
        "-C",
        &s(&b.repo),
        "worktree",
        "remove",
        &s(&done),
    ]);
    assert!(
        done_cmds.iter().any(|c| **c == old_cmd),
        "a merged and clean tree keeps its old command: {done_cmds:?}"
    );
    assert!(
        !done_cmds
            .iter()
            .any(|c| c.as_str().is_some_and(|x| x.starts_with("mm reclaim"))),
        "{done_cmds:?}"
    );

    let prot: Vec<&Value> = items.iter().filter(|i| i["path"] == s(&cache)).collect();
    assert_eq!(prot.len(), 1, "{items:?}");
    assert_eq!(
        (
            &prot[0]["verb"],
            &prot[0]["kind"],
            prot[0].get("command").unwrap_or(&Value::Null)
        ),
        (&json!("KEEP"), &json!("cache"), &Value::Null)
    );

    let lp = b.list_part();
    let cleanup = &lp["cleanup"];
    assert_eq!(
        cleanup["count"],
        json!(1),
        "V2-15: only today's item counts: {cleanup}"
    );
    let top: Vec<&Value> = cleanup["top"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| &i["path"])
        .collect();
    assert_eq!(top, [&json!(s(&done))]);
    let sum: i64 = cleanup["top"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["bytes"].as_i64().unwrap_or(0))
        .sum();
    assert_eq!(cleanup["bytes"].as_f64(), Some(sum as f64));
    assert_eq!(
        Hyg::part_paths(&lp["hygiene"], "stale")
            .iter()
            .filter(|p| **p == s(&side))
            .count(),
        1,
        "{lp}"
    );
}

// ------------------------------------------------------------------------------------------------ V2-T6 (S12)

// from tests/test_hygiene_v2.py: V2T6Unmerged.test_unmerged_tree_is_kept
#[test]
fn v2t6_unmerged_tree_is_kept() {
    let b = Hyg::new("v2t6-unmerged");
    let tree = b.tree("side-a");
    b.commit_in(&tree, "side.txt");
    let r = b.apply(&[&tree]);
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "unmerged");
    b.assert_untouched(&tree);
    assert!(tree.join("side.txt").is_file());
}

// from tests/test_hygiene_v2.py: V2T6Unmerged.test_upstream_that_holds_head_makes_it_eligible
#[test]
fn v2t6_upstream_that_holds_head_makes_it_eligible() {
    let b = Hyg::new("v2t6-upstream");
    let tree = b.tree("side-a");
    b.commit_in(&tree, "side.txt");
    b.git(&["branch", "keep-up", "side-a"]);
    b.git(&["branch", "--set-upstream-to=keep-up", "side-a"]);
    assert_eq!(b.item(&b.dry(), &tree)["verb"], "WOULD-RECLAIM");
}

// from tests/test_hygiene_v2.py: V2T6Unmerged.test_rule_without_merged_into_has_no_unmerged_refusal
#[test]
fn v2t6_rule_without_merged_into_has_no_unmerged_refusal() {
    let mut b = Hyg::new("v2t6-nomerged");
    let tree = b.tree("side-a");
    b.commit_in(&tree, "side.txt");
    b.rules = vec![b.rule(&[("merged_into", Value::Null)])];
    assert_eq!(b.item(&b.dry(), &tree)["verb"], "WOULD-RECLAIM");
}

// from tests/test_hygiene_v2.py: V2T6Large.test_large_fresh_tree
#[test]
fn v2t6_large_fresh_tree() {
    // V2-16: a tree at or over stale_gb that is not STALE goes into `large`, never into `stale`, and is not eligible
    let mut b = Hyg::new("v2t6-large");
    b.rules = vec![b.rule(&[("stale_gb", json!(0.000001))])];
    let big = b.add_tree("big-a", true, None);
    let oldt = b.tree("old-b");
    let part = b.scan(None, None);
    for k in ["stale", "large", "bloat", "unknown"] {
        assert!(part.get(k).is_some(), "{part}");
    }
    let stale = Hyg::part_paths(&part, "stale");
    let large = Hyg::part_paths(&part, "large");
    assert!(
        large.contains(&s(&big)) && !stale.contains(&s(&big)),
        "{part}"
    );
    assert!(
        stale.contains(&s(&oldt)) && !large.contains(&s(&oldt)),
        "{part}"
    );
    let r = b.apply(&[&big]);
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &big, "fresh");
    b.assert_untouched(&big);
}

/// V2T6Caches.setUp: the cache C1 and an outside folder.
fn v2t6_caches(name: &str) -> (Hyg, PathBuf, PathBuf) {
    let mut b = Hyg::new(name);
    let cache = b.base.join("cache").join("build");
    let outside = b.base.join("outside-target");
    write(&outside.join("precious"), "not part of the cache\n");
    b.rules = vec![b.cache_rule("C1", &s(&cache), &[])];
    (b, cache, outside)
}

// from tests/test_hygiene_v2.py: V2T6Caches.test_child_holding_a_link_deeper_is_kept
#[test]
fn v2t6_child_holding_a_link_deeper_is_kept() {
    let (b, cache, outside) = v2t6_caches("v2t6-deeplink");
    write(&cache.join("old-dir").join("a").join("a.o"), x4096());
    let link = cache.join("old-dir").join("a").join("to-outside");
    symlink(&outside, &link);
    write(&cache.join("old-file.bin"), x4096());
    let before = tree_state(&outside);
    let r = b.run_h(Go {
        apply: true,
        ..Default::default()
    });
    assert_eq!(tree_state(&outside), before);
    assert!(link.is_symlink(), "a link inside a child is not removed");
    assert!(
        !lexists(&cache.join("old-file.bin")),
        "the other child goes"
    );
    let child: Vec<Value> = items(&r)
        .into_iter()
        .filter(|i| i["path"] == s(&cache.join("old-dir")))
        .collect();
    assert!(
        !child.is_empty() && child.iter().all(|i| i["verb"] == "KEEP"),
        "{r}"
    );
    assert!(child.iter().any(|i| reason_word(i) == "link"), "{child:?}");
}

// from tests/test_hygiene_v2.py: V2T6Caches.test_cache_walk_unknown
#[test]
fn v2t6_cache_walk_unknown() {
    let (b, cache, _) = v2t6_caches("v2t6-walkunknown");
    let many = cache.join("many");
    fs::create_dir_all(&many).unwrap();
    for n in 0..1100 {
        fs::write(many.join(format!("f{n:04}")), "x").unwrap();
    }
    let st = || b.settings(&[("hygiene.walk_max_files", json!(1000))]);
    let part = b.scan(Some(st()), None);
    assert!(
        part["unknown"]
            .as_array()
            .unwrap()
            .contains(&json!(s(&cache))),
        "{part}"
    );
    assert!(
        !Hyg::part_paths(&part, "bloat").contains(&s(&cache)),
        "{part}"
    );
    let r = b.run_h(Go {
        settings: Some(st()),
        ..Default::default()
    });
    assert_eq!(exit_of(&r), 0, "{r}");
    assert!(
        !b.items_under(&r, &cache)
            .iter()
            .any(|i| i["verb"] == "WOULD-RECLAIM"),
        "{r}"
    );
    assert_eq!(fs::read_dir(&many).unwrap().count(), 1100);
}

// from tests/test_hygiene_v2.py: V2T6Caches.test_named_cache_with_a_young_child_exits_0
#[test]
fn v2t6_named_cache_with_a_young_child_exits_0() {
    // V2-13: a child that is only KEEP fresh does not make `--path <cache>` exit 3
    let (b, cache, _) = v2t6_caches("v2t6-young");
    write(&cache.join("old-dir").join("a.o"), x4096());
    let young = cache.join("young-dir");
    write(&young.join("y.o"), x4096());
    set_age(&young, b.now - 60.0);
    let r = b.apply(&[&cache]);
    assert_eq!(exit_of(&r), 0, "{r}");
    assert!(!lexists(&cache.join("old-dir")));
    assert!(young.join("y.o").is_file());
    let yi = b.items_under(&r, &young);
    assert!(
        yi.is_empty()
            || yi
                .iter()
                .any(|i| i["verb"] == "KEEP" && reason_word(i) == "fresh"),
        "{r}"
    );
}

// from tests/test_hygiene_v2.py: V2T6RecheckExit.test_eligible_item_failing_its_recheck_exits_3_without_path
#[test]
fn v2t6_eligible_item_failing_its_recheck_exits_3_without_path() {
    let b = Hyg::new("v2t6-recheck-exit");
    let tree = b.tree("old-a");
    let other = b.add_tree("fresh-b", true, None); // KEEP fresh at the scan: does not change the exit code alone
    let seam = Seam::new(|_| write(&tree.join("new.txt"), "unique work\n"));
    let call = |i: &Map<String, Value>| seam.call(i);
    let r = b.run_h(Go {
        apply: true,
        seams: Seams {
            before_action: Some(&call),
            ..Default::default()
        },
        ..Default::default()
    });
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "dirty");
    b.assert_untouched(&tree);
    b.assert_untouched(&other);
}

// ------------------------------------------------------------------------------------------------ V2-T7

/// A fake lsof (base/bin/lsof) on the in-process run's outside world.
fn fake_lsof(b: &Hyg, body: &str) -> LsofOutside {
    LsofOutside {
        lsof: s(&b.script("lsof", body)),
    }
}

// from tests/test_hygiene_v2.py: V2T7Lsof.test_exit_1_with_errors_is_in_use_unknown
#[test]
fn v2t7_lsof_exit_1_with_errors_is_in_use_unknown() {
    if !cfg!(target_os = "macos") {
        eprintln!("skipped: S1 is the macOS lsof path (Linux reads /proc)");
        return;
    }
    let b = Hyg::new("v2t7-lsof-err");
    let tree = b.tree("old-a");
    let fake = fake_lsof(
        &b,
        "echo \"lsof: WARNING: can't stat() fixture folder\" >&2\nexit 1\n",
    );
    let r = b.run_h(Go {
        apply: true,
        paths: paths(&[&tree]),
        out: Some(&fake),
        ..Default::default()
    });
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "in_use_unknown");
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_v2.py: V2T7Lsof.test_exit_1_without_errors_is_nothing_open
#[test]
fn v2t7_lsof_exit_1_without_errors_is_nothing_open() {
    if !cfg!(target_os = "macos") {
        eprintln!("skipped: S1 is the macOS lsof path (Linux reads /proc)");
        return;
    }
    let b = Hyg::new("v2t7-lsof-quiet");
    let tree = b.tree("old-a");
    let fake = fake_lsof(&b, "exit 1\n");
    let r = b.run_h(Go {
        out: Some(&fake),
        ..Default::default()
    });
    assert_eq!(b.item(&r, &tree)["verb"], "WOULD-RECLAIM");
}

// from tests/test_hygiene_v2.py: V2T7Pins.test_pin_inside_a_tree_pins_it
#[test]
fn v2t7_pin_inside_a_tree_pins_it() {
    // S4: the pin set lists a folder inside the tree; without V2-5 the tree would be SUPERSEDED (immediate)
    let mut b = Hyg::new("v2t7-pin-inside");
    let tree = b.add_tree("job-17", true, None);
    let pins = put(
        &b.base.join("pins.json"),
        &json!([s(&tree.join("build"))]).to_string(),
    );
    b.rules = vec![b.rule(&[("pins_file", json!(s(&pins)))])];
    b.assert_keep(&b.dry(), &tree, "pinned");
    let r = b.apply(&[&tree]);
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "pinned");
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_v2.py: V2T7Pins.test_pins_key_inside_a_tree_pins_it
#[test]
fn v2t7_pins_key_inside_a_tree_pins_it() {
    let mut b = Hyg::new("v2t7-pins-key");
    let tree = b.tree("job-17");
    b.rules = vec![b.rule(&[("pins", json!([s(&tree.join("build").join("out"))]))])];
    let r = b.apply(&[&tree]);
    b.assert_keep(&r, &tree, "pinned");
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_v2.py: V2T7Pins.test_pin_path_with_nul_is_an_unknown_pin_set
#[test]
fn v2t7_pin_path_with_nul_is_an_unknown_pin_set() {
    let mut b = Hyg::new("v2t7-pin-nul");
    let tree = b.tree("old-a");
    let pins = put(
        &b.base.join("pins.json"),
        &json!(["/opt/example/a\u{0}b"]).to_string(),
    );
    b.rules = vec![b.rule(&[("pins_file", json!(s(&pins)))])];
    let r = b.apply(&[&tree]);
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "pinned");
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_v2.py: V2T7Holds.test_bad_added_shapes_refuse_the_whole_run
#[test]
fn v2t7_bad_added_shapes_refuse_the_whole_run() {
    // S5: an added* value that is not an object with a list `paths` of absolute paths (or a list of such)
    let mut b = Hyg::new("v2t7-added");
    let tree = b.tree("old-a");
    let t = s(&tree);
    let bad = [
        ("a string", json!("/opt/example/x")),
        ("a number", json!(7)),
        ("null", Value::Null),
        ("no paths key", json!({"path": [t]})),
        ("paths not a list", json!({"paths": t})),
        ("relative path", json!({"paths": ["relative/x"]})),
        ("path not a string", json!({"paths": [7]})),
        ("list with a non-object", json!([{"paths": [t]}, "x"])),
        ("list of strings", json!([t])),
    ];
    for (name, value) in bad {
        b.hygiene.clear();
        b.holds(&json!({"evidence_roots": [], "never_touch": [], "added_2026_12": value}));
        for apply in [true, false] {
            let r = b.run_h(Go {
                apply,
                paths: paths(&[&tree]),
                ..Default::default()
            });
            assert_eq!(exit_of(&r), 3, "{name}: {r}");
            assert!(reason_of(&r).starts_with("holds_unreadable"), "{name}: {r}");
            assert!(
                with_verbs(&r, &["RECLAIMED", "WOULD-RECLAIM"]).is_empty(),
                "{name}: {r}"
            );
            b.assert_untouched(&tree);
        }
    }
}

// from tests/test_hygiene_v2.py: V2T7Holds.test_list_of_added_objects_holds
#[test]
fn v2t7_list_of_added_objects_holds() {
    let mut b = Hyg::new("v2t7-added-list");
    let tree = b.tree("old-a");
    b.holds(&json!({"evidence_roots": [], "never_touch": [],
                    "added_a": [{"paths": ["/opt/example/other"]}, {"paths": [s(&tree)], "note": "kept"}]}));
    let r = b.apply(&[&tree]);
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "held");
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_v2.py: V2T7Holds.test_nul_path_in_holds_exits_3_with_a_receipt
#[test]
fn v2t7_nul_path_in_holds_exits_3_with_a_receipt() {
    // S7: a NUL in a held path is not an absolute path: holds_unreadable; the receipt is written; the command prints
    // no panic
    let mut b = Hyg::new("v2t7-holds-nul");
    let tree = b.tree("old-a");
    for key in ["evidence_roots", "added_x"] {
        let mut doc = json!({"evidence_roots": [], "never_touch": []});
        doc[key] = if key == "evidence_roots" {
            json!(["/opt/example/a\u{0}b"])
        } else {
            json!({"paths": ["/opt/x\u{0}y"]})
        };
        b.hygiene.clear();
        b.holds(&doc);
        write(&b.receipt_file, "{\"exit\": \"not written by this run\"}\n");
        let r = b.apply(&[&tree]);
        assert_eq!(exit_of(&r), 3, "{key}: {r}");
        assert!(reason_of(&r).starts_with("holds_unreadable"), "{key}: {r}");
        assert_eq!(
            mm_tests_jobs::read_json(&b.receipt_file)["exit"],
            json!(3),
            "{key}"
        );
        b.assert_untouched(&tree);
    }
    b.write_profile();
    b.mm_settings(&[("hygiene.apply_enabled", json!(true))]);
    for words in [&[][..], &["--apply"][..]] {
        let mut args = vec!["reclaim"];
        args.extend_from_slice(words);
        let (code, out, err) = b.mm(MM, &args);
        assert_eq!(code, 3, "{out}{err}");
        assert!(
            !err.contains("panicked") && !out.contains("panicked"),
            "{out}{err}"
        );
        assert!(out.contains("holds_unreadable"), "{out}");
    }
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_v2.py: V2T7Ctime.test_old_mtimes_with_a_new_ctime_are_fresh
#[test]
fn v2t7_old_mtimes_with_a_new_ctime_are_fresh() {
    // S6: the tree gets 30-day-old mtimes; its ctime is new, so on the real clock it is FRESH
    let b = Hyg::new("v2t7-ctime");
    let tree = b.tree("copied-a");
    set_age(&tree, old());
    let t = now();
    let part = b.scan(None, Some(t));
    assert!(
        !Hyg::part_paths(&part, "stale").contains(&s(&tree)),
        "{part}"
    );
    let r = b.run_h(Go {
        apply: true,
        paths: paths(&[&tree]),
        now: Some(t),
        ..Default::default()
    });
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "fresh");
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_v2.py: V2T7ProtectedInside.test_protected_root_under_the_tree
#[test]
fn v2t7_protected_root_under_the_tree() {
    let mut b = Hyg::new("v2t7-root-under");
    let tree = b.tree("old-a");
    b.protected_roots = vec!["{data}/repo".into(), s(&tree.join("sub"))];
    let r = b.apply(&[&tree]);
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "protected");
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_v2.py: V2T7ProtectedInside.test_forbidden_part_deeper_in_the_tree
#[test]
fn v2t7_forbidden_part_deeper_in_the_tree() {
    let b = Hyg::new("v2t7-forbidden-deep");
    let tree = b.tree("old-a");
    let note = tree.join("deep").join(".records").join("note.txt");
    write(&note, "a record\n"); // ignored by git: the tree is clean
    let r = b.apply(&[&tree]);
    assert_eq!(exit_of(&r), 3, "{r}");
    b.assert_keep(&r, &tree, "protected");
    b.assert_untouched(&tree);
    assert!(note.is_file());
}

// from tests/test_hygiene_v2.py: V2T7ProtectedInside.test_protected_root_and_forbidden_part_in_cache_children
#[test]
fn v2t7_protected_root_and_forbidden_part_in_cache_children() {
    let mut b = Hyg::new("v2t7-cache-inside");
    let cache = b.base.join("cache").join("build");
    write(&cache.join("has-root").join("inner").join("a.o"), x4096());
    write(
        &cache.join("has-part").join("x").join(".ssh").join("k"),
        x4096(),
    );
    write(&cache.join("plain").join("a.o"), x4096());
    b.rules = vec![b.cache_rule("C1", &s(&cache), &[])];
    b.protected_roots = vec![
        "{data}/repo".into(),
        s(&cache.join("has-root").join("inner")),
    ];
    let before: Vec<_> = ["has-root", "has-part"]
        .iter()
        .map(|n| tree_state(&cache.join(n)))
        .collect();
    let r = b.run_h(Go {
        apply: true,
        ..Default::default()
    });
    for (k, n) in ["has-root", "has-part"].iter().enumerate() {
        assert_eq!(tree_state(&cache.join(n)), before[k], "{n}");
        b.assert_keep(&r, &cache.join(n), "protected");
    }
    assert!(!lexists(&cache.join("plain")));
}

// ------------------------------------------------------------------------------------------------ V2-T8

// from tests/test_hygiene_v2.py: V2T8CleanupListStub.test_stub_without_the_hygiene_keyword (the stub half is
// Python-only: NOT-PORTED.md; here: with no stale and no caches rule, the deletes pass of the supervisor writes no
// hygiene part and no list error)
#[test]
fn v2t8_no_hygiene_rule_no_hygiene_part() {
    let mut b = Hyg::new("v2t8-norule");
    b.rules = vec![b.rule(&[("stale_hours", Value::Null)])];
    b.supervise_settings(&[]);
    b.supervise();
    let last = mm_tests_jobs::read_json(&b.td.data.join("state").join("deletes-last.json"));
    assert_eq!(last["list"]["errors"], json!([]), "{last}");
    assert!(last["list"].get("hygiene").is_none(), "{last}");
    assert_eq!(b.cleanup_items(), Vec::<Value>::new());
}

// from tests/test_hygiene_v2.py: V2T8Receipt.test_cli_dry_run_not_a_candidate_exits_3
#[test]
fn v2t8_cli_dry_run_not_a_candidate_exits_3() {
    // V2-12 on the command: a dry run with --path that names no candidate exits 3
    let b = Hyg::new("v2t8-cli-notcand");
    let tree = b.tree("old-a");
    b.write_profile();
    let none = s(&b.base.join("no-such-folder"));
    let (code, out, err) = b.mm(MM, &["reclaim", "--path", &none]);
    assert_eq!(code, 3, "{out}{err}");
    assert!(out.contains("not_a_candidate"), "{out}");
    let (_, out, _) = b.mm(MM, &["reclaim", "--json", "--path", &none]);
    let got: Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
    assert_eq!(got["exit"], json!(3));
    assert!(reason_of(&got).starts_with("not_a_candidate"), "{got}");
    assert!(is_float(&got["time"]), "{got}");
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_v2.py: V2T8Bytes.test_dry_run_and_apply_report_the_same_allocated_bytes
#[test]
fn v2t8_dry_run_and_apply_report_the_same_allocated_bytes() {
    // V2-19: the same measure (allocated blocks) in a dry run and in the apply
    let mut b = Hyg::new("v2t8-bytes");
    let tree = b.tree("old-a");
    write(&tree.join("ignored").join("blob.bin"), "z".repeat(100_000)); // ignored by git: removed with the tree
    let cache = b.base.join("cache").join("build");
    let child = cache.join("old-dir");
    write(&child.join("a.o"), "y".repeat(50_000));
    write(&child.join("inner").join("b.o"), "yyy");
    let c1 = b.cache_rule("C1", &s(&cache), &[]);
    b.rules.push(c1);
    let dry = b.dry();
    let want: Vec<i64> = [&tree, &child]
        .iter()
        .map(|p| {
            b.item(&dry, p)["bytes"]
                .as_i64()
                .unwrap_or_else(|| panic!("{dry}"))
        })
        .collect();
    let r = b.run_h(Go {
        apply: true,
        ..Default::default()
    });
    for (k, p) in [&tree, &child].iter().enumerate() {
        let it = b.item(&r, p);
        assert_eq!(it["verb"], "RECLAIMED", "{it}");
        assert_eq!(it["bytes"].as_i64(), Some(want[k]), "{it}");
        assert_eq!(
            want[k] % 512,
            0,
            "allocated blocks are counted in 512-byte units"
        );
        assert!(want[k] >= 50_000, "{it}");
    }
    assert_eq!(r["freed_bytes"].as_i64(), Some(want.iter().sum::<i64>()));
}
