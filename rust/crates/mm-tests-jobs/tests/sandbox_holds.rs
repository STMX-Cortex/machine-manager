// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_sandbox_holds.py: nothing an agent writes in its own worktree, cache or queue files may
//! make the tool run a program, signal a process or delete outside the place it was configured for.
//! Rule 46 (the cleanup list's git worktrees), rule 48 (links in deletes and prunes): mmdelete (mm-jobs, C8).
//! Rule 47 (the pause takes its pid from the slot file's opener): mmsuper (mm-super, C7).
//! The Python GitSpy (a patched subprocess.Popen) and the os.kill guard are Python mechanisms: NOT-PORTED.md.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::api::{jobs, supervisor};
use mm_tests_jobs::holds::*;
use mm_tests_jobs::*;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

// ------------------------------------------------------------------------------------------------ Rule46Worktrees

// from tests/test_sandbox_holds.py: Rule46Worktrees.test_a_clean_merged_tree_is_listed_and_every_git_call_carries_the_guards
// (the per-call half needs the Popen spy: here the guard list itself, which every git call of mmdelete.git carries)
#[test]
fn a_clean_merged_tree_is_listed_and_git_carries_the_guards() {
    let r = Repo::new("clean_merged_tree_listed");
    let good = r.tree("good");
    let items = r.listing(&[
        r.rule(json!({})),
        json!({"id": "R2", "type": "git_branches", "repo": s(&r.repo), "patterns": ["br-*"]}),
    ]);
    assert!(
        has(&removes(&items), &good),
        "a clean, merged, listed tree is still a candidate"
    );
    assert_eq!(
        jobs::git_guards(),
        [
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "attr.tree=4b825dc642cb6eb9a060e54bf8d69288fbee4904"
        ]
    );
}

// from tests/test_sandbox_holds.py: Rule46Worktrees.test_an_fsmonitor_in_the_repository_config_never_runs
#[test]
fn an_fsmonitor_in_the_repository_config_never_runs() {
    let r = Repo::new("fsmonitor_in_repo_config");
    let good = r.tree("good");
    r.git(&["config", "core.fsmonitor", &s(&r.hook)]);
    let items = r.listing(&[]);
    r.assert_hook_never_ran();
    assert!(
        has(&removes(&items), &good),
        "the tree itself is valid and stays a candidate"
    );
}

// from tests/test_sandbox_holds.py: Rule46Worktrees.test_an_fsmonitor_in_the_trees_own_worktree_config_never_runs
#[test]
fn an_fsmonitor_in_the_trees_own_worktree_config_never_runs() {
    let r = Repo::new("fsmonitor_in_worktree_config");
    let good = r.tree("good");
    r.git(&["config", "extensions.worktreeConfig", "true"]);
    git_out(
        &good,
        &["config", "--worktree", "core.fsmonitor", &s(&r.hook)],
    );
    r.listing(&[]);
    r.assert_hook_never_ran();
}

// from tests/test_sandbox_holds.py: Rule46Worktrees.test_a_git_file_rewritten_to_an_agent_made_gitdir_is_skipped
#[test]
fn a_git_file_rewritten_to_an_agent_made_gitdir_is_skipped() {
    let r = Repo::new("git_file_agent_gitdir");
    let good = r.tree("good");
    let evil = r.evil_gitdir("evil");
    fs::write(good.join(".git"), format!("gitdir: {}\n", s(&evil))).unwrap();
    let items = r.listing(&[]);
    r.assert_hook_never_ran();
    assert!(
        !has(&removes(&items), &good),
        "a tree with a foreign .git is never a candidate"
    );
    assert_keep_item(&items, &good);
}

// from tests/test_sandbox_holds.py: Rule46Worktrees.test_a_git_file_naming_another_listed_trees_gitdir_is_skipped
#[test]
fn a_git_file_naming_another_listed_trees_gitdir_is_skipped() {
    let r = Repo::new("git_file_other_gitdir");
    let (good, other) = (r.tree("good"), r.tree("other"));
    fs::write(good.join(".git"), r.gitdir_text(&other)).unwrap();
    let items = r.listing(&[]);
    assert!(
        !has(&removes(&items), &good),
        "the .git must read this tree's own listed gitdir"
    );
    assert!(has(&removes(&items), &other));
    assert_keep_item(&items, &good);
}

// from tests/test_sandbox_holds.py: Rule46Worktrees.test_a_git_file_with_text_after_the_gitdir_is_skipped
#[test]
fn a_git_file_with_text_after_the_gitdir_is_skipped() {
    let r = Repo::new("git_file_text_after");
    let good = r.tree("good");
    let text = r.gitdir_text(&good);
    fs::write(
        good.join(".git"),
        format!("{}\n[core]\n", text.trim_end_matches('\n')),
    )
    .unwrap();
    let items = r.listing(&[]);
    assert!(
        !has(&removes(&items), &good),
        "exactly the listed gitdir, nothing more"
    );
    assert_keep_item(&items, &good);
}

/// `os.path.relpath(target, start)` for two absolute paths.
fn relpath(target: &Path, start: &Path) -> String {
    let t: Vec<_> = target.components().collect();
    let b: Vec<_> = start.components().collect();
    let n = t.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut parts: Vec<String> = vec!["..".into(); b.len() - n];
    parts.extend(
        t[n..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned()),
    );
    parts.join("/")
}

// from tests/test_sandbox_holds.py: Rule46Worktrees.test_a_relative_gitdir_is_skipped
#[test]
fn a_relative_gitdir_is_skipped() {
    let r = Repo::new("relative_gitdir");
    let good = r.tree("good");
    let admin = r.gitdir_text(&good)["gitdir: ".len()..].trim().to_string();
    fs::write(
        good.join(".git"),
        format!("gitdir: {}\n", relpath(Path::new(&admin), &good)),
    )
    .unwrap();
    let items = r.listing(&[]);
    assert!(!has(&removes(&items), &good));
    assert_keep_item(&items, &good);
}

// from tests/test_sandbox_holds.py: Rule46Worktrees.test_a_git_link_and_a_git_folder_are_skipped
#[test]
fn a_git_link_and_a_git_folder_are_skipped() {
    let mut r = Repo::new("git_link_and_folder");
    let (linked, folder) = (r.tree("linked"), r.tree("folder"));
    let copy = r.b.t.join("gitfile-copy");
    fs::write(&copy, r.gitdir_text(&linked)).unwrap(); // the exact right text, but behind a link
    fs::remove_file(linked.join(".git")).unwrap();
    r.b.link(&copy, &linked.join(".git"));
    fs::remove_file(folder.join(".git")).unwrap();
    let evil = r.evil_gitdir("evil");
    copy_tree(&evil, &folder.join(".git"));
    let items = r.listing(&[]);
    r.assert_hook_never_ran();
    assert!(
        !has(&removes(&items), &linked),
        ".git is a link, not a regular file"
    );
    assert!(
        !has(&removes(&items), &folder),
        ".git is a folder, not a regular file"
    );
    assert_keep_item(&items, &linked);
    assert_keep_item(&items, &folder);
}

// from tests/test_sandbox_holds.py: Rule46Worktrees.test_a_folder_that_git_does_not_list_is_never_entered
#[test]
fn a_folder_that_git_does_not_list_is_never_entered() {
    let r = Repo::new("folder_git_does_not_list");
    r.tree("good");
    let fake = r.wts.join("fake");
    fs::create_dir_all(&fake).unwrap();
    write(&fake.join("f"), "1");
    let evil = r.evil_gitdir("evil");
    fs::write(fake.join(".git"), format!("gitdir: {}\n", s(&evil))).unwrap();
    let items = r.listing(&[]);
    r.assert_hook_never_ran();
    let f = s(&fake);
    let bad: Vec<&Value> = items
        .iter()
        .filter(|i| {
            let p = i["path"].as_str().unwrap_or("");
            i["command"].as_str().is_some_and(|c| !c.is_empty())
                && (p == f || p.starts_with(&format!("{f}/")))
        })
        .collect();
    assert!(
        bad.is_empty(),
        "a folder git does not list is never a candidate (C-2): {bad:?}"
    );
}

// from tests/test_sandbox_holds.py: Rule46Worktrees.test_a_listed_tree_outside_the_roots_is_not_a_candidate
#[test]
fn a_listed_tree_outside_the_roots_is_not_a_candidate() {
    let r = Repo::new("listed_tree_outside_roots");
    let good = r.tree("good");
    let away = r.b.t.join("away").join("tree");
    r.git(&["worktree", "add", "-q", &s(&away), "-b", "br-away"]);
    let items = r.listing(&[]);
    assert!(has(&removes(&items), &good));
    let a = s(&away);
    assert!(
        !items
            .iter()
            .any(|i| i["command"].as_str().is_some_and(|c| !c.is_empty())
                && i["path"].as_str().unwrap_or("").starts_with(&a))
    );
}

// from tests/test_sandbox_holds.py: Rule46Worktrees.test_a_listed_tree_whose_folder_is_gone_gives_no_item_and_no_crash
#[test]
fn a_listed_tree_whose_folder_is_gone_gives_no_item_and_no_crash() {
    let r = Repo::new("listed_tree_gone");
    let gone = r.tree("gone");
    let good = r.tree("good");
    fs::remove_dir_all(&gone).unwrap(); // made by git above; it holds no link
    let items = r.listing(&[]);
    assert!(!has(&removes(&items), &gone));
    assert!(has(&removes(&items), &good));
}

// ------------------------------------------------------------------------------------------------ Rule48CleanupCommands

// from tests/test_sandbox_holds.py: Rule48CleanupCommands.test_an_inner_cache_behind_a_link_is_not_listed
#[test]
fn an_inner_cache_behind_a_link_is_not_listed() {
    let mut r = Repo::new("inner_cache_behind_link");
    let good = r.tree("good");
    let t = r.b.t.clone();
    make(&t.join("outside").join("go"));
    make(&t.join("outside2").join("go"));
    r.b.link(&t.join("outside"), &good.join("c")); // a link above the cache
    fs::create_dir_all(good.join("d")).unwrap();
    r.b.link(&t.join("outside2").join("go"), &good.join("d").join("go")); // the cache itself a link
    make(&good.join("e").join("go"));
    let items =
        r.listing(&[r.rule(json!({"inner_caches": ["c/go", "d/go", "e/go"], "inner_id": "R5"}))]);
    let got = removes(&items);
    assert!(
        has(&got, &good.join("e").join("go")),
        "a real inner cache is still listed"
    );
    assert!(!has(&got, &good.join("c").join("go")));
    assert!(!has(&got, &good.join("d").join("go")));
    assert_keep_item(&items, &good.join("c").join("go"));
    assert_keep_item(&items, &good.join("d").join("go"));
}

// from tests/test_sandbox_holds.py: Rule48CleanupCommands.test_stale_children_skip_a_link_child_and_a_linked_root
#[test]
fn stale_children_skip_a_link_child_and_a_linked_root() {
    let mut r = Repo::new("stale_children_link");
    let t = r.b.t.clone();
    let scratch = t.join("scratch");
    let old_child = make(&scratch.join("old"));
    make(&t.join("outside"));
    let lnk = r.b.link(&t.join("outside"), &scratch.join("lnk"));
    set_time(&lnk, old());
    age(&scratch, old());
    make(&t.join("real-root").join("child"));
    let root_link = r.b.link(&t.join("real-root"), &t.join("root-link"));
    let items = r.listing(&[
        json!({"id": "R3", "type": "stale_children", "root": s(&scratch), "age_minutes": 60}),
        json!({"id": "R4", "type": "stale_children", "root": s(&root_link), "age_minutes": 60}),
    ]);
    let got = removes(&items);
    assert!(has(&got, &old_child), "a real stale child is still listed");
    assert!(!has(&got, &lnk), "a link child is not listed");
    let rl = format!("{}/", s(&root_link));
    assert!(
        !got.iter().any(|p| p.starts_with(&rl)),
        "nothing under a configured root that is a link"
    );
    assert_keep_item(&items, &lnk);
    assert_keep_item(&items, &root_link);
}

// from tests/test_sandbox_holds.py: Rule48CleanupCommands.test_a_paths_entry_that_is_a_link_is_not_listed
#[test]
fn a_paths_entry_that_is_a_link_is_not_listed() {
    let mut r = Repo::new("paths_entry_link");
    let t = r.b.t.clone();
    let realc = make(&t.join("real-cache"));
    make(&t.join("outside"));
    let lnk = r.b.link(&t.join("outside"), &t.join("link-cache"));
    make(&t.join("elsewhere").join("inner"));
    r.b.link(&t.join("elsewhere"), &t.join("linked-parent"));
    let below = t.join("linked-parent").join("inner");
    let items = r
        .listing(&[json!({"id": "R5", "type": "paths", "paths": [s(&realc), s(&lnk), s(&below)]})]);
    let got = removes(&items);
    assert!(has(&got, &realc));
    assert!(!has(&got, &lnk), "the listed path is a link");
    assert!(
        !has(&got, &below),
        "a component of the listed path is a link not owned by root"
    );
    assert_keep_item(&items, &lnk);
    assert_keep_item(&items, &below);
}

// from tests/test_sandbox_holds.py: Rule48CleanupCommands.test_a_path_through_a_root_owned_link_is_still_listed
#[test]
fn a_path_through_a_root_owned_link_is_still_listed() {
    let Some((_, folder, realf)) = root_link_folder() else {
        eprintln!("skipped: no root-owned link to a folder on this machine (C-7 needs one)");
        return;
    };
    let r = Repo::new("path_through_root_link");
    let items = r.listing(&[json!({"id": "R5", "type": "paths", "paths": [s(&folder)]})]);
    let got = removes(&items);
    assert!(has(&got, &folder) || has(&got, &realf), "{items:?}");
}

// ------------------------------------------------------------------------------------------------ Rule48Deletes

fn victim(b: &Base, name: &str) -> (std::path::PathBuf, Vec<std::path::PathBuf>) {
    let v = cache_at(&b.t.join(name));
    let files = vec![v.join("0a").join("old-a"), v.join("0a").join("old-b")];
    (v, files)
}

fn assert_all_exist(files: &[std::path::PathBuf]) {
    for f in files {
        assert!(f.exists(), "deleted through a link: {}", f.display());
    }
}

fn verbs_for(run: &mm_tests_jobs::api::RunOut, p: &Path) -> Vec<String> {
    lines_for(run, p).into_iter().map(|x| x.0).collect()
}

// from tests/test_sandbox_holds.py: Rule48Deletes.test_a_real_cache_is_still_trimmed
#[test]
fn a_real_cache_is_still_trimmed() {
    let b = Base::new("real_cache_trimmed");
    let (c, files) = victim(&b, "cache");
    let r = b.run_rules(&[rule_s5(&c)]);
    assert!(!files.iter().any(|f| f.exists()), "{:?}", r.lines);
}

// from tests/test_sandbox_holds.py: Rule48Deletes.test_a_cache_folder_that_is_a_link_is_left_alone
#[test]
fn a_cache_folder_that_is_a_link_is_left_alone() {
    let mut b = Base::new("cache_folder_link");
    let (v, files) = victim(&b, "victim");
    let c = b.link(&v, &b.t.join("agent-caches").join("go-build"));
    let r = b.run_rules(&[rule_s5(&c)]);
    assert_all_exist(&files);
    assert!(
        verbs_for(&r, &c).iter().any(|x| x == "KEEP"),
        "{:?}",
        r.lines
    );
}

// from tests/test_sandbox_holds.py: Rule48Deletes.test_a_cache_folder_below_a_linked_parent_is_left_alone
#[test]
fn a_cache_folder_below_a_linked_parent_is_left_alone() {
    let mut b = Base::new("cache_below_linked_parent");
    let (_, files) = victim(&b, "elsewhere/go-build");
    let t = b.t.clone();
    b.link(&t.join("elsewhere"), &t.join("agent-caches"));
    let c = t.join("agent-caches").join("go-build");
    let r = b.run_rules(&[rule_s5(&c)]);
    assert_all_exist(&files);
    assert!(
        verbs_for(&r, &c).iter().any(|x| x == "KEEP"),
        "{:?}",
        r.lines
    );
}

/// `swap_after_the_find(swap)`: a process reader that changes the tree on its second call (after the entry find,
/// before the delete). Returns the reader and a flag that says the swap ran.
fn swap_after_the_find(
    swap: impl FnOnce() + Send + 'static,
) -> (
    mm_tests_jobs::api::Procs,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let flag = std::sync::Arc::new(AtomicBool::new(false));
    let f2 = flag.clone();
    let mut calls = 0;
    let mut swap = Some(swap);
    let procs: mm_tests_jobs::api::Procs = Box::new(move || {
        calls += 1;
        if calls >= 2
            && let Some(sw) = swap.take()
        {
            sw();
            f2.store(true, Ordering::SeqCst);
        }
        Some(vec![])
    });
    (procs, flag)
}

fn symlink(target: &Path, path: &Path) {
    std::os::unix::fs::symlink(target, path).unwrap();
}

// from tests/test_sandbox_holds.py: Rule48Deletes.test_a_cache_swapped_for_a_link_after_the_find_is_left_alone
#[test]
fn a_cache_swapped_for_a_link_after_the_find_is_left_alone() {
    let mut b = Base::new("cache_swapped_for_link");
    let (c, _) = victim(&b, "cache");
    let (v, files) = victim(&b, "victim");
    b.links.push(c.clone()); // removed by path at the end, as Base.link records it
    let (c2, v2) = (c.clone(), v.clone());
    let (procs, swapped) = swap_after_the_find(move || {
        fs::rename(&c2, format!("{}-moved", s(&c2))).unwrap();
        symlink(&v2, &c2);
    });
    let r = b.run_rules_with(&[rule_s5(&c)], true, Some(procs));
    assert!(
        swapped.load(std::sync::atomic::Ordering::SeqCst),
        "the live-tool check runs after the find"
    );
    assert_all_exist(&files);
    assert!(
        !verbs_for(&r, &c).iter().any(|x| x == "DELETE"),
        "{:?}",
        r.lines
    );
}

// from tests/test_sandbox_holds.py: Rule48Deletes.test_an_entry_swapped_for_a_link_after_the_find_is_left_alone
#[test]
fn an_entry_swapped_for_a_link_after_the_find_is_left_alone() {
    let mut b = Base::new("entry_swapped_for_link");
    let (c, _) = victim(&b, "cache");
    let (v, files) = victim(&b, "victim");
    b.links.push(c.join("0a"));
    let (c2, v2) = (c.clone(), v.clone());
    let (procs, swapped) = swap_after_the_find(move || {
        fs::rename(c2.join("0a"), c2.join("0a-moved")).unwrap();
        symlink(&v2.join("0a"), &c2.join("0a"));
    });
    b.run_rules_with(&[rule_s5(&c)], true, Some(procs));
    assert!(
        swapped.load(std::sync::atomic::Ordering::SeqCst),
        "the live-tool check runs after the find"
    );
    assert_all_exist(&files);
}

// from tests/test_sandbox_holds.py: Rule48Deletes.test_an_entry_folder_that_is_a_link_is_skipped
#[test]
fn an_entry_folder_that_is_a_link_is_skipped() {
    let mut b = Base::new("entry_folder_link");
    let c = cache_at(&b.t.join("cache"));
    let (v, files) = victim(&b, "victim");
    b.link(&v.join("0a"), &c.join("0b"));
    b.run_rules(&[rule_s5(&c)]);
    assert_all_exist(&files);
}

// from tests/test_sandbox_holds.py: Rule48Deletes.test_command_per_dir_skips_a_linked_folder_and_a_folder_below_a_link
#[test]
fn command_per_dir_skips_a_linked_folder_and_a_folder_below_a_link() {
    let mut b = Base::new("command_per_dir_links");
    let t = b.t.clone();
    let realf = make(&t.join("uv-real"));
    let target = make(&t.join("victim-dir"));
    let lnk = b.link(&target, &t.join("agent-caches").join("uv-cache"));
    make(&t.join("elsewhere").join("uv2"));
    b.link(&t.join("elsewhere"), &t.join("linked-parent"));
    let below = t.join("linked-parent").join("uv2");
    let ran = t.join("ran.log");
    let tool = script(
        &t.join("prune.sh"),
        &format!(
            "#!/bin/sh\nprintf \"%s\\n\" \"$2\" >> '{}'\necho \"pruned\"\n",
            s(&ran)
        ),
    );
    let rule = json!({"id": "S7", "type": "command_per_dir", "dirs": [s(&realf), s(&lnk), s(&below)],
                      "argv": [s(&tool), "--dir", "{dir}"]});
    let r = b.run_rules(&[rule]);
    assert_eq!(
        read(&ran).lines().collect::<Vec<_>>(),
        [s(&realf)],
        "the prune ran only on the real folder"
    );
    assert!(
        verbs_for(&r, &realf).iter().any(|x| x == "RAN"),
        "{:?}",
        r.lines
    );
    for path in [&lnk, &below] {
        let keeps: Vec<String> = lines_for(&r, path)
            .into_iter()
            .filter(|(v, _)| v == "KEEP")
            .map(|x| x.1)
            .collect();
        assert!(
            !keeps.is_empty() && keeps.iter().all(|g| !g.is_empty()),
            "a KEEP line with its reason for {}: {:?}",
            path.display(),
            r.lines
        );
    }
}

// from tests/test_sandbox_holds.py: Rule48Deletes.test_command_per_dir_runs_through_a_root_owned_link
#[test]
fn command_per_dir_runs_through_a_root_owned_link() {
    let Some((_, folder, realf)) = root_link_folder() else {
        eprintln!("skipped: no root-owned link to a folder on this machine (C-7 needs one)");
        return;
    };
    let b = Base::new("command_per_dir_root_link");
    let ran = b.t.join("ran.log");
    let tool = script(
        &b.t.join("prune.sh"),
        &format!("#!/bin/sh\nprintf \"%s\\n\" \"$2\" >> '{}'\n", s(&ran)),
    );
    let r = b.run_rules(&[
        json!({"id": "S7", "type": "command_per_dir", "dirs": [s(&folder)],
                                 "argv": [s(&tool), "--dir", "{dir}"]}),
    ]);
    let lines: Vec<String> = read(&ran).lines().map(String::from).collect();
    assert!(
        lines == [s(&folder)] || lines == [s(&realf)],
        "{lines:?} {:?}",
        r.lines
    );
}

// from tests/test_sandbox_holds.py: Rule48Deletes.test_a_refused_link_raises_link_skipped
#[test]
fn a_refused_link_raises_link_skipped() {
    let mut b = Base::new("refused_link_link_skipped");
    let (v, files) = victim(&b, "victim");
    let c = b.link(&v, &b.t.join("agent-caches").join("go-build"));
    b.td.profile_with(&rules_toml(&[rule_s5(&c)]));
    b.td.write_settings(&[
        ("mode.observe", json!(false)),
        ("deletes.enabled", json!(true)),
    ]);
    let mut sup = supervisor::Supervisor::new(
        &b.td.profile(),
        supervisor::Opts {
            sampler: Some(calm()),
            slow_jobs: true,
            ..Default::default()
        },
    );
    for _ in 0..3 {
        sup.tick();
        sup.join_deletes(60.0);
    }
    assert_all_exist(&files);
    let got: Vec<Value> =
        b.td.alert_records()
            .into_iter()
            .filter(|a| a["name"] == "LINK_SKIPPED")
            .collect();
    assert!(!got.is_empty(), "a LINK_SKIPPED alert");
    assert!(got.iter().all(|a| a["level"] == "ATTENTION"), "{got:?}");
    let cs = s(&c);
    assert!(
        got.iter()
            .any(|a| a["text"].as_str().unwrap_or("").contains(&cs)),
        "the alert names {cs}: {got:?}"
    );
}

// ------------------------------------------------------------------------------------------------ Rule47Pause
// (the Python os.kill guard that refuses a signal to a process this test did not start: NOT-PORTED.md)

// from tests/test_sandbox_holds.py: Rule47Pause.test_the_real_launcher_holding_the_slot_is_paused
#[test]
fn the_real_launcher_holding_the_slot_is_paused() {
    let mut p = Pause::new("real_launcher_paused");
    let call = p.launcher();
    p.tick_red(3);
    let kids: Vec<u32> = p.mine().into_iter().filter(|x| *x != call).collect();
    assert!(stopped(call), "the launcher is paused");
    assert!(
        !kids.is_empty() && kids.iter().all(|k| stopped(*k)),
        "its command is paused"
    );
    p.assert_no_refusal();
}

// from tests/test_sandbox_holds.py: Rule47Pause.test_a_rewritten_label_never_redirects_the_pause
#[test]
fn a_rewritten_label_never_redirects_the_pause() {
    let mut p = Pause::new("rewritten_label");
    let call = p.launcher();
    let v = p.victim();
    p.rewrite_label(&format!("S {v} go test ./x"));
    p.tick_red(3);
    assert!(!stopped(v), "the pid in the label text is never paused");
    assert!(
        stopped(call),
        "the process that holds the slot file is paused"
    );
    p.assert_no_refusal();
}

// from tests/test_sandbox_holds.py: Rule47Pause.test_a_label_without_a_pid_still_pauses_the_holder
#[test]
fn a_label_without_a_pid_still_pauses_the_holder() {
    let mut p = Pause::new("label_without_pid");
    let call = p.launcher();
    p.rewrite_label("garbage without a pid");
    p.tick_red(3);
    assert!(
        stopped(call),
        "the holder comes from the open file, not from the label"
    );
}

// from tests/test_sandbox_holds.py: Rule47Pause.test_a_holder_naming_another_pid_pauses_nothing_and_alerts
#[test]
fn a_holder_naming_another_pid_pauses_nothing_and_alerts() {
    let mut p = Pause::new("holder_naming_another_pid");
    let v = p.victim();
    let h = p.holder(&format!("S {v} go test ./x"), None, &[]);
    p.tick_red(3);
    p.assert_nothing_paused(&[v, h]);
    p.assert_alerted_about(&[h]);
}

// from tests/test_sandbox_holds.py: Rule47Pause.test_a_launcher_of_the_same_name_in_another_folder_pauses_nothing
#[test]
fn a_launcher_of_the_same_name_in_another_folder_pauses_nothing() {
    let mut p = Pause::new("launcher_other_folder");
    let other = p.b.t.join("agent-tree");
    fs::create_dir_all(&other).unwrap();
    let h = p.holder("S SELF go test ./x", Some(&other.join("launcher.py")), &[]);
    p.tick_red(3);
    p.assert_nothing_paused(&[h]);
    p.assert_alerted_about(&[h]);
}

// from tests/test_sandbox_holds.py: Rule47Pause.test_a_holder_that_only_names_the_launcher_as_an_argument_pauses_nothing
#[test]
fn a_holder_that_only_names_the_launcher_as_an_argument_pauses_nothing() {
    let mut p = Pause::new("holder_names_launcher_arg");
    let script_path = p.b.t.join("holder.py");
    let l = s(&p.q.join("launcher.py"));
    let h = p.holder("S SELF go test ./x", Some(&script_path), &[&l]);
    p.tick_red(3);
    p.assert_nothing_paused(&[h]);
    p.assert_alerted_about(&[h]);
}

// from tests/test_sandbox_holds.py: Rule47Pause.test_an_extra_opener_that_rewrites_the_label_to_itself_is_never_paused
#[test]
fn an_extra_opener_that_rewrites_the_label_to_itself_is_never_paused() {
    let mut p = Pause::new("extra_opener");
    let call = p.launcher();
    let slot = s(&p.slot);
    let o = p.start(&[PYTHON, "-I", "-c", OPENER, &slot, "S SELF go test ./x"]);
    wait_until(
        || p.label() == format!("S {o} go test ./x"),
        std::time::Duration::from_secs(10),
        "the opener's label",
    );
    p.tick_red(3);
    assert!(
        !stopped(o),
        "a process that only has the slot file open is not the launcher"
    );
    assert!(
        stopped(call),
        "the launcher that holds the slot is still paused"
    );
    p.assert_alerted_about(&[o]);
}
