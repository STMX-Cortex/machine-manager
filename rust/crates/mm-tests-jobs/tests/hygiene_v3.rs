// SPDX-License-Identifier: Apache-2.0
//! Worktree and cache hygiene, Version 3 (contract H1 section 9; H2 section 14.3), from tests/test_hygiene_v3.py:
//! V3-T1 to V3-T6.
//!
//! The fixtures are those of hygiene_reclaim.rs and hygiene_v2.rs (real git repositories and worktrees, a temporary
//! HOME and data folder, the test's own profile, a fake queue folder, real flocks held by this process). The run's
//! clock is 30 days ahead of the files. Changes during a run are made in the contract's seams: `before_action`, a
//! hold_command that acts on its second call, or `after_entry` inside the clear helper's walk; never by timing.
//! The direct cases of mmdelete.clear_entry_at (V3T3ClearEntryAt) are in NOT-PORTED.md.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::hygiene::*;
use mm_tests_jobs::{read, s, write};
use serde_json::{Map, Value, json};
use std::fs;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

const MM: &str = env!("CARGO_BIN_EXE_mm-r6-jobs-fixture");

/// The base help text (bin/mm of hygiene-base). V3-3: it stays exactly as it is, plus one `mm reclaim` line under
/// Owner.
const BASE_HELP: &str = r#"mm - machine-manager. Global: --profile FILE|NAME, --data DIR, --json.
Agents:
  mm status                 state, slots, memory, disk, alerts (at most 5 lines)
  mm alerts                 active alerts, one line each
  mm explain ID             one alert in full: text, command, evidence folder
  mm ack ID                 silence an alert until it gets worse
  mm place --kind K [--shards N] [--wide] [--agents N]
                            where a job should run: MACHINE, POOL or WAIT
  mm wait [--min-level attention|action]   block until an unseen alert (run it under a monitor)
  mm resources              one line per resource: machine, pools, runners, services (files only)
  mm collect                collect remote machine statuses into the local fleet cache
  mm metrics                Prometheus metrics from cached snapshots (files only)
  mm serve [--bind 127.0.0.1|::1] [--port 9877]   loopback /metrics and /status.json hosting
  mm storage [io|record] [--include PATH] [--exclude PATH] [--interval SEC]   see STORAGE.md
  mm tailscale --peer PEER --user USER [--port N] [--dry-run]   SSH tunnel; TAILSCALE.md
  mm settings show [KEY|SECTION]   the settings in force, each with its default (read-only)
  mm notify send --key-file F --level quiet|normal|ring --title T [--text T] [--tag T]   NOTIFY.md
Owner:
  mm off [--reason TEXT] | mm on      every automatic action off or on; on also ends safe mode
  mm slots pin N --minutes M [--reason TEXT] | mm slots unpin
  mm cleanup                delete candidates for a person, with exact commands (nothing is deleted)
  mm event timing-failure [--note TEXT] | mm watch RUN_ID [--note TEXT]   an alert when a run ends
  mm snapshot ID            an evidence bundle for an alert now
  mm drill memory           a controlled memory load test (refuses unless the queue is empty)
  mm notify grant NAME [--max-level L] [--per-hour N] | revoke NAME | grants | test | status | run
Setup:
  mm init --profile NAME [--dir DIR] | mm check [--online] | mm install [--settings FILE]
  mm stop | mm start | mm restart [--clear-safe] | mm rollback | mm selftest
Internal (launchd and hooks): mm run [--dry-run] | mm watchdog | mm hook --event EVENT
Exit: 0 ok, 1 none or problems, 2 error, 3 stale, 10 POOL, 20 WAIT."#;
const SNAPSHOT_HELP: &str = "  mm snapshot ID            an evidence bundle for an alert now";
const RECLAIM_HELP_START: &str = "  mm reclaim [--apply] [--path P]...";
const UNUSABLE: &str = "unusable protect entry";

/// A before_action that only counts its calls.
#[derive(Debug, Default)]
struct Count(Mutex<usize>);

impl Count {
    fn call(&self, _: &Map<String, Value>) {
        *self.0.lock().unwrap() += 1;
    }
    fn n(&self) -> usize {
        *self.0.lock().unwrap()
    }
}

/// The verbs of a receipt's items.
fn verbs(r: &Value) -> Vec<String> {
    items(r)
        .iter()
        .map(|i| i["verb"].as_str().unwrap_or("").to_string())
        .collect()
}

/// Append a line to the repository's .git/info/exclude (shared by every worktree of the repository).
fn exclude(b: &Hyg, line: &str) {
    let info = b.repo.join(".git").join("info");
    fs::create_dir_all(&info).unwrap();
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(info.join("exclude"))
        .unwrap();
    f.write_all(line.as_bytes()).unwrap();
}

/// `n` one-byte files named `<prefix>NNNN` in `dir`.
fn bulk(dir: &Path, prefix: &str, n: usize) {
    fs::create_dir_all(dir).unwrap();
    for k in 0..n {
        fs::write(dir.join(format!("{prefix}{k:04}")), "x").unwrap();
    }
}

// ------------------------------------------------------------------------------------------------ V3-T1 (B3)

const BULK: usize = 1100;
const LIMIT: i64 = 1000; // the smallest allowed hygiene.walk_max_files (section 2)

/// V3T1WalkUnknown.setUp: the stale rule with the marker; the bulk files ignored through info/exclude.
fn v3t1(name: &str) -> Hyg {
    let mut b = Hyg::new(name);
    b.rules = vec![b.rule(&[("superseded_marker", json!(MARKER))])];
    exclude(&b, "/bulk-*\n");
    b
}

/// `superseded_bulk_tree(name, protected_inside)`: fresh by age, STALE (immediate) only by the marker; 1100 ignored
/// files at its top level; with protected_inside a protect-glob match and a forbidden part three levels down.
fn superseded_bulk_tree(b: &mut Hyg, name: &str, protected_inside: bool) -> PathBuf {
    let tree = b.add_tree(name, true, None);
    write(&tree.join(MARKER), "replaced by a newer tree\n");
    bulk(&tree, "bulk-", BULK);
    if protected_inside {
        let deep = tree.join("ignored").join("zz-deep");
        write(&deep.join("keep-me"), "matched by a protect glob\n");
        write(&deep.join(".ssh").join("id_example"), "a forbidden part\n");
        b.set_hygiene(&[("protect", json!(["/*/ignored/zz-deep/keep-me"]))]);
    }
    set_age(&tree, b.now - 60.0);
    assert_eq!(
        b.git_in(&tree, &["status", "--porcelain"]),
        "",
        "the fixture tree is clean"
    );
    tree
}

fn limited(b: &Hyg) -> mm_base::settings::Settings {
    b.settings(&[("hygiene.walk_max_files", json!(LIMIT))])
}

/// `check_unfinished(tree, words)`.
fn check_unfinished(b: &Hyg, tree: &Path, words: &[&str]) {
    let before = tree_state(tree);
    let dry = b.run_h(Go {
        settings: Some(limited(b)),
        ..Default::default()
    });
    assert_eq!(exit_of(&dry), 0, "{dry}");
    assert!(words.contains(&b.keep_word(&dry, tree).as_str()), "{dry}");
    assert!(!any_verb(&dry, "WOULD-RECLAIM"), "{dry}");
    let seam = Count::default();
    let call = |i: &Map<String, Value>| seam.call(i);
    let r = b.run_h(Go {
        apply: true,
        paths: paths(&[tree]),
        settings: Some(limited(b)),
        seams: Seams {
            before_action: Some(&call),
            ..Default::default()
        },
        ..Default::default()
    });
    assert_eq!(
        exit_of(&r),
        3,
        "a refused item named by --path exits 3: {r}"
    );
    assert!(words.contains(&b.keep_word(&r, tree).as_str()), "{r}");
    assert_eq!(
        seam.n(),
        0,
        "the tree is not eligible: no before_action call"
    );
    let r = b.run_h(Go {
        apply: true,
        settings: Some(limited(b)),
        ..Default::default()
    });
    assert_eq!(
        exit_of(&r),
        0,
        "a KEEP item not named by --path does not change the exit code: {r}"
    );
    assert!(!any_verb(&r, "RECLAIMED"), "{r}");
    b.assert_untouched(tree);
    assert_eq!(
        tree_state(tree),
        before,
        "nothing in the tree was removed or changed"
    );
}

// from tests/test_hygiene_v3.py: V3T1WalkUnknown.test_superseded_tree_with_protected_entries_and_an_unfinished_walk
#[test]
fn v3t1_superseded_tree_with_protected_entries_and_an_unfinished_walk() {
    let mut b = v3t1("v3t1-protected");
    let tree = superseded_bulk_tree(&mut b, "old-big", true);
    assert_eq!(
        b.keep_word(&b.dry(), &tree),
        "protected",
        "with a walk that finishes the glob refuses"
    );
    // walk_unknown is the contract's word; a walker that meets the protected entry before its limit may refuse with
    // `protected` instead (also fail closed); the plain tree below is strict
    check_unfinished(&b, &tree, &["walk_unknown", "protected"]);
}

// from tests/test_hygiene_v3.py: V3T1WalkUnknown.test_superseded_tree_with_an_unfinished_walk_and_nothing_protected
#[test]
fn v3t1_superseded_tree_with_an_unfinished_walk_and_nothing_protected() {
    let mut b = v3t1("v3t1-plain");
    let tree = superseded_bulk_tree(&mut b, "old-plain", false);
    assert_eq!(
        b.item(&b.dry(), &tree)["verb"],
        "WOULD-RECLAIM",
        "with a walk that finishes the superseded tree is eligible (the fixture is meaningful)"
    );
    check_unfinished(&b, &tree, &["walk_unknown"]);
}

// from tests/test_hygiene_v3.py: V3T1WalkUnknown.test_reason_text_names_the_unchecked_guards
#[test]
fn v3t1_reason_text_names_the_unchecked_guards() {
    let mut b = v3t1("v3t1-reason");
    let tree = superseded_bulk_tree(&mut b, "old-plain", false);
    let it = b.item(
        &b.run_h(Go {
            settings: Some(limited(&b)),
            ..Default::default()
        }),
        &tree,
    );
    let reason = it["reason"].as_str().unwrap_or("");
    assert!(
        reason == "walk_unknown" || reason.starts_with("walk_unknown:"),
        "{it}"
    );
}

// from tests/test_hygiene_v3.py: V3T1WalkUnknown.test_cache_child_with_an_unfinished_walk_is_never_offered
#[test]
fn v3t1_cache_child_with_an_unfinished_walk_is_never_offered() {
    let mut b = v3t1("v3t1-cache");
    let cache = b.base.join("cache").join("build");
    let many = cache.join("many");
    bulk(&many, "f", BULK);
    b.rules = vec![b.cache_rule("C1", &s(&cache), &[])];
    let before = snapshot(&cache, &[]);
    for apply in [false, true] {
        let r = b.run_h(Go {
            apply,
            settings: Some(limited(&b)),
            ..Default::default()
        });
        assert!(
            !any_verb(&r, "WOULD-RECLAIM") && !any_verb(&r, "RECLAIMED"),
            "apply={apply}: {r}"
        );
        for i in items(&r).iter().filter(|i| i["path"] == s(&many)) {
            assert_eq!(
                (i["verb"].as_str().unwrap_or(""), reason_word(i).as_str()),
                ("KEEP", "walk_unknown"),
                "apply={apply}: {i}"
            );
        }
        assert_eq!(snapshot(&cache, &[]), before, "apply={apply}");
    }
}

// ------------------------------------------------------------------------------------------------ V3-T2 (S13)

const BAD_PLACE: [&str; 3] = ["{nope}/x", "{datta}/x", "~nosuchuser-example/x"];

// from tests/test_hygiene_v3.py: V3T2ProfileErrors.test_unknown_placeholder_or_tilde_user_in_protect
#[test]
fn v3t2_unknown_placeholder_or_tilde_user_in_protect() {
    let mut b = Hyg::profile_base("v3t2-protect");
    for bad in BAD_PLACE {
        for value in [json!([bad]), json!(["/opt/example/archive", bad])] {
            bad_key(&mut b, MM, "hygiene", "protect", value);
        }
    }
}

// from tests/test_hygiene_v3.py: V3T2ProfileErrors.test_unknown_placeholder_or_tilde_user_in_pins
#[test]
fn v3t2_unknown_placeholder_or_tilde_user_in_pins() {
    let mut b = Hyg::profile_base("v3t2-pins");
    for bad in BAD_PLACE {
        for value in [json!([bad]), json!(["/opt/example/pinned", bad])] {
            bad_key(&mut b, MM, "rule", "pins", value);
        }
    }
}

// from tests/test_hygiene_v3.py: V3T2ProfileErrors.test_known_placeholders_and_home_are_accepted
#[test]
fn v3t2_known_placeholders_and_home_are_accepted() {
    let mut b = Hyg::profile_base("v3t2-known");
    valid(&mut b);
    b.hygiene.insert(
        "protect".into(),
        json!([
            "/opt/example/archive",
            "~",
            "~/kits/*",
            "{data}/x",
            "{claude_tmp}/x",
            "{code}/x",
            "{user_tmp}/x/*"
        ]),
    );
    b.rules[0]["pins"] = json!(["~/pinned", "{data}/pinned", "/opt/example/pinned"]);
    let (path, errors) = b.check_errors(MM);
    assert_eq!(errors, Vec::<String>::new());
    mm_base::profile::load_profile(Some(&path)).unwrap();
}

/// V3T2UseTime.setUp: trees old-a and old-b, the cache C1 with old-dir/a.o.
struct UseTime {
    b: Hyg,
    a: PathBuf,
    bb: PathBuf,
    child: PathBuf,
}

const BAD_USE: [&str; 3] = ["{nope}/kits/*", "relative/x", "~nosuchuser-example/x"]; // each fails validation
const RUNS: [(bool, bool); 4] = [(false, false), (false, true), (true, false), (true, true)]; // (apply, --path old-a)

fn use_time(name: &str) -> UseTime {
    let mut b = Hyg::new(name);
    let a = b.tree("old-a");
    let bb = b.tree("old-b");
    let cache = b.base.join("cache").join("build");
    write(&cache.join("old-dir").join("a.o"), x4096());
    let c1 = b.cache_rule("C1", &s(&cache), &[]);
    b.rules.push(c1);
    UseTime {
        b,
        a,
        bb,
        child: cache.join("old-dir"),
    }
}

impl UseTime {
    fn assert_nothing_removed(&self) {
        self.b.assert_untouched(&self.a);
        self.b.assert_untouched(&self.bb);
        assert!(self.child.join("a.o").is_file());
    }

    /// `all_refused(prof, home)`: every item KEEP protected "unusable protect entry ...".
    fn all_refused(&self, prof: &Map<String, Value>, home: &str) {
        {
            let _g = home_in(home, None);
            let dry = self.b.run_h(Go {
                profile: Some(prof.clone()),
                ..Default::default()
            });
            for p in [&self.a, &self.bb, &self.child] {
                let it = self.b.assert_keep(&dry, p, "protected");
                assert!(
                    it["reason"].as_str().unwrap_or("").contains(UNUSABLE),
                    "{it}"
                );
            }
            let r = self.b.run_h(Go {
                apply: true,
                paths: paths(&[&self.a]),
                profile: Some(prof.clone()),
                ..Default::default()
            });
            assert_eq!(exit_of(&r), 3, "{r}");
            assert!(
                self.b.item(&r, &self.a)["reason"]
                    .as_str()
                    .unwrap_or("")
                    .contains(UNUSABLE),
                "{r}"
            );
            let r = self.b.run_h(Go {
                apply: true,
                profile: Some(prof.clone()),
                ..Default::default()
            });
            assert!(!any_verb(&r, "RECLAIMED"), "{r}");
        }
        self.assert_nothing_removed();
    }

    /// `whole_run_refused(prof)`: V4-1, the run's own validation refuses the whole run, in a dry run too.
    fn whole_run_refused(&self, prof: &Map<String, Value>, what: &str) {
        for (apply, named) in RUNS {
            let seam = Count::default();
            let call = |i: &Map<String, Value>| seam.call(i);
            let r = self.b.run_h(Go {
                apply,
                paths: if named { paths(&[&self.a]) } else { Vec::new() },
                profile: Some(prof.clone()),
                seams: Seams {
                    before_action: Some(&call),
                    ..Default::default()
                },
                ..Default::default()
            });
            let at = format!("{what} apply={apply} path={named}");
            assert_eq!(
                exit_of(&r),
                3,
                "{at}: a profile refusal of the whole run exits 3: {r}"
            );
            assert!(starts_word(&reason_of(&r), "profile"), "{at}: {r}");
            assert_eq!(r["items"], json!([]), "{at}: no item is listed or acted on");
            assert_eq!(seam.n(), 0, "{at}: no item reached the action");
            self.assert_nothing_removed();
        }
    }
}

// from tests/test_hygiene_v3.py: V3T2UseTime.test_bad_protect_entry_put_in_after_validation_refuses_the_whole_run
#[test]
fn v3t2_bad_protect_entry_put_in_after_validation_refuses_the_whole_run() {
    let mut u = use_time("v3t2-use-protect");
    for bad in BAD_USE {
        u.b.set_hygiene(&[("protect", json!(["/opt/example/archive"]))]);
        let mut prof = u.b.profile();
        prof["hygiene"]["protect"]
            .as_array_mut()
            .unwrap()
            .push(json!(bad));
        u.whole_run_refused(&prof, bad);
    }
}

// from tests/test_hygiene_v3.py: V3T2UseTime.test_home_protect_entry_with_a_relative_home_refuses_every_item
#[test]
fn v3t2_home_protect_entry_with_a_relative_home_refuses_every_item() {
    let mut u = use_time("v3t2-use-home");
    u.b.set_hygiene(&[("protect", json!(["/opt/example/archive", "~/kits/*"]))]);
    let prof = u.b.profile();
    u.all_refused(&prof, "relative-home");
}

// from tests/test_hygiene_v3.py: V3T2UseTime.test_bad_pins_entry_put_in_after_validation_refuses_the_whole_run
#[test]
fn v3t2_bad_pins_entry_put_in_after_validation_refuses_the_whole_run() {
    // a readable pins_file lists another path, so old-b is SUPERSEDED (eligible at once); `pins` holds old-a
    let mut u = use_time("v3t2-use-pins");
    let pins = put(
        &u.b.base.join("pins.json"),
        &json!([s(&u.b.trees.join("other"))]).to_string(),
    );
    u.b.rules = vec![u.b.rule(&[("pins_file", json!(s(&pins))), ("pins", json!([s(&u.a)]))])];
    let r = u.b.run_h(Go {
        profile: Some(u.b.profile()),
        ..Default::default()
    });
    assert_eq!(u.b.keep_word(&r, &u.a), "pinned");
    assert_eq!(
        u.b.item(&r, &u.bb)["verb"],
        "WOULD-RECLAIM",
        "the fixture is meaningful"
    );
    for bad in BAD_USE {
        let mut prof = u.b.profile();
        let rules = prof["deletes"]["cleanup"].as_array_mut().unwrap();
        let w1 = rules.iter_mut().find(|x| x["id"] == "W1").unwrap();
        w1["pins"].as_array_mut().unwrap().push(json!(bad));
        u.whole_run_refused(&prof, bad);
    }
}

// from tests/test_hygiene_v3.py: V3T2UseTime.test_home_pins_entry_with_a_relative_home_makes_the_pin_set_unknown
#[test]
fn v3t2_home_pins_entry_with_a_relative_home_makes_the_pin_set_unknown() {
    let mut u = use_time("v3t2-use-homepins");
    let pins = put(
        &u.b.base.join("pins.json"),
        &json!([s(&u.b.trees.join("other"))]).to_string(),
    );
    u.b.rules = vec![u.b.rule(&[
        ("pins_file", json!(s(&pins))),
        ("pins", json!([s(&u.a), "~/pinned"])),
    ])];
    let prof = u.b.profile();
    let r = {
        let _g = home_in("relative-home", None);
        u.b.run_h(Go {
            apply: true,
            paths: paths(&[&u.bb]),
            profile: Some(prof),
            ..Default::default()
        })
    };
    assert_eq!(exit_of(&r), 3, "{r}");
    assert_eq!(u.b.keep_word(&r, &u.a), "pinned");
    assert_eq!(u.b.keep_word(&r, &u.bb), "pinned");
    u.b.assert_untouched(&u.bb);
}

// ------------------------------------------------------------------------------------------------ V3-T3 (S14)

// from tests/test_hygiene_v3.py: V3T3SwapInsideTheWalk.test_depth_3_folder_becomes_a_link_to_an_outside_copy
#[test]
fn v3t3_depth_3_folder_becomes_a_link_to_an_outside_copy() {
    let (b, cache, child) = swap_fixture("v3t3-depth3");
    swap_in_walk(&b, &cache, &child, 3, false, SwapPoint::Early);
}

// from tests/test_hygiene_v3.py: V3T3SwapInsideTheWalk.test_depth_3_folder_moved_out_and_a_link_to_it_left
#[test]
fn v3t3_depth_3_folder_moved_out_and_a_link_to_it_left() {
    let (b, cache, child) = swap_fixture("v3t3-depth3-moved");
    swap_in_walk(&b, &cache, &child, 3, true, SwapPoint::Early);
}

// from tests/test_hygiene_v3.py: V3T3SwapInsideTheWalk.test_depth_2_folder_becomes_a_link
#[test]
fn v3t3_depth_2_folder_becomes_a_link() {
    let (b, cache, child) = swap_fixture("v3t3-depth2");
    swap_in_walk(&b, &cache, &child, 2, false, SwapPoint::Early);
}

// from tests/test_hygiene_v3.py: V3T3SwapInsideTheWalk.test_depth_4_folder_becomes_a_link
#[test]
fn v3t3_depth_4_folder_becomes_a_link() {
    let (b, cache, child) = swap_fixture("v3t3-depth4");
    swap_in_walk(&b, &cache, &child, 4, false, SwapPoint::Early);
}

// ------------------------------------------------------------------------------------------------ V3-T4 (N17)

/// `counting_hold(name, second)`: a hold_command that counts its calls and runs `second` on its second call (the
/// first is the scan's, the second the re-check's).
fn counting_hold(b: &mut Hyg, name: &str, second: &str) -> PathBuf {
    let count = b.base.join(format!("hold-count-{name}"));
    let c = quote(&s(&count));
    let body = format!(
        "n=$(cat {c} 2>/dev/null || echo 0)\nn=$((n + 1))\necho \"$n\" > {c}\nif [ \"$n\" -eq 2 ]; then\n{second}\nfi\nexit 0\n"
    );
    let cmd = b.script(&format!("holdcheck-{name}"), &body);
    b.set_hygiene(&[
        ("hold_command", json!([s(&cmd)])),
        ("hold_command_timeout_s", json!(10)),
    ]);
    count
}

fn mkfifo(p: &Path) {
    let ok = Command::new("/usr/bin/mkfifo")
        .arg(p)
        .status()
        .unwrap()
        .success();
    assert!(ok, "mkfifo {}", p.display());
}

fn nonblock() -> i32 {
    rustix::fs::OFlags::NONBLOCK.bits() as i32
}

/// The test's `release` cleanup: unblocks the taker thread if the second call never came, then waits for it (5 s).
struct Release {
    req: PathBuf,
    ack: PathBuf,
    done: mpsc::Receiver<()>,
}

impl Drop for Release {
    fn drop(&mut self) {
        // a reader still waiting in open(req): an empty read, and the thread returns
        drop(
            fs::OpenOptions::new()
                .write(true)
                .custom_flags(nonblock())
                .open(&self.req),
        );
        // a writer still waiting in open(ack): a reader appears, its short write fits the pipe
        let fd = fs::OpenOptions::new()
            .read(true)
            .custom_flags(nonblock())
            .open(&self.ack)
            .ok();
        let _ = self.done.recv_timeout(Duration::from_secs(5));
        drop(fd);
    }
}

// from tests/test_hygiene_v3.py: V3T4LastCheck.test_slot_taken_by_the_second_hold_command_call
#[test]
fn v3t4_slot_taken_by_the_second_hold_command_call() {
    let mut b = Hyg::new("v3t4-slot");
    let tree = b.tree("old-a");
    let req = b.base.join("want-slot");
    let ack = b.base.join("slot-taken");
    mkfifo(&req);
    mkfifo(&ack);
    let second = format!(
        "echo want > {}\nread x < {}",
        quote(&s(&req)),
        quote(&s(&ack))
    );
    let count = counting_hold(&mut b, "slot", &second);
    let took = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    {
        // takes .slot.1 (a real flock of this process) while the hold command waits; then lets it end
        let (req, ack, took) = (req.clone(), ack.clone(), Arc::clone(&took));
        let slot = b.q.join(".slot.1");
        let keeper = b.lock_keeper();
        std::thread::spawn(move || {
            let mut text = String::new();
            let got = fs::File::open(&req)
                .and_then(|mut f| f.read_to_string(&mut text))
                .is_ok();
            if got && text == "want\n" {
                let f = flock_file(&slot, "S 4242 fixture-job\n");
                keeper.lock().unwrap().push(f);
                took.store(true, Ordering::SeqCst);
                if let Ok(mut f) = fs::OpenOptions::new().write(true).open(&ack) {
                    let _ = f.write_all(b"ok\n");
                }
            }
            let _ = tx.send(());
        });
    }
    let _release = Release { req, ack, done: rx };
    let r = b.apply(&[&tree]);
    assert!(
        took.load(Ordering::SeqCst),
        "the slot was taken in the hold command's second call"
    );
    assert!(read(&count).trim().parse::<i64>().unwrap() >= 2);
    assert!([3, 4].contains(&exit_of(&r)), "{r}");
    b.assert_keep(&r, &tree, "queue_busy");
    assert!(!any_verb(&r, "RECLAIMED"), "{r}");
    b.assert_untouched(&tree);
}

// from tests/test_hygiene_v3.py: V3T4LastCheck.test_folder_moved_away_by_the_second_hold_command_call_is_gone
#[test]
fn v3t4_folder_moved_away_by_the_second_hold_command_call_is_gone() {
    let mut b = Hyg::new("v3t4-gone");
    let tree = b.tree("old-a");
    let moved = b.base.join("moved-old-a");
    let second = format!("/bin/mv {} {}", quote(&s(&tree)), quote(&s(&moved)));
    let count = counting_hold(&mut b, "gone", &second);
    let r = b.apply(&[&tree]);
    assert!(read(&count).trim().parse::<i64>().unwrap() >= 2);
    assert!(
        moved.is_dir(),
        "the hold command moved the folder in the re-check"
    );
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

// ------------------------------------------------------------------------------------------------ V3-T5 (N25)

/// SupervisorPass.setUp: the stale rule with the superseded marker.
fn sup_pass(name: &str) -> Hyg {
    let mut b = Hyg::new(name);
    b.rules = vec![b.rule(&[("superseded_marker", json!(MARKER))])];
    b
}

/// `assert_no_run(tree)`.
fn assert_no_run(b: &Hyg, tree: &Path) {
    b.supervise();
    assert!(b.receipt().is_none(), "no scheduled run: no receipt");
    assert!(
        !b.log_records()
            .iter()
            .any(|x| x.verb == "RECLAIMED" || x.verb == "WOULD-RECLAIM"),
        "{:?}",
        b.log_records()
    );
    b.assert_untouched(tree);
}

// from tests/test_hygiene_v3.py: V3T5ObserveMode.test_observe_mode
#[test]
fn v3t5_observe_mode() {
    let b = sup_pass("v3t5-observe");
    let tree = b.superseded("old-a", None);
    b.supervise_settings(&[
        ("mode.observe", json!(true)),
        ("hygiene.apply_enabled", json!(true)),
        ("hygiene.scheduled", json!(true)),
    ]);
    assert_no_run(&b, &tree);
}

// from tests/test_hygiene_v3.py: V3T5ObserveMode.test_off_switch
#[test]
fn v3t5_off_switch() {
    let b = sup_pass("v3t5-off");
    let tree = b.superseded("old-a", None);
    b.supervise_settings(&[
        ("hygiene.apply_enabled", json!(true)),
        ("hygiene.scheduled", json!(true)),
    ]);
    b.write_profile();
    let (code, out, err) = b.mm(MM, &["off", "--reason", "fixture"]);
    assert_eq!(code, 0, "{out}{err}");
    assert_no_run(&b, &tree);
}

// ------------------------------------------------------------------------------------------------ V3-T6

// from tests/test_hygiene_v3.py: V3T6HelpLines.test_help_is_the_base_text_plus_one_reclaim_line_under_owner
#[test]
fn v3t6_help_is_the_base_text_plus_one_reclaim_line_under_owner() {
    let b = Hyg::profile_base("v3t6-help");
    let (code, out, err) = b.mm(MM, &["help"]);
    assert_eq!(code, 0, "{out}{err}");
    let lines: Vec<&str> = out.trim_end_matches('\n').lines().collect();
    assert!(
        lines.contains(&SNAPSHOT_HELP),
        "V3-3: the snapshot line is the base text"
    );
    let reclaim: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i].trim_start().starts_with("mm reclaim"))
        .collect();
    assert_eq!(
        reclaim.len(),
        1,
        "one line of its own for mm reclaim: {lines:?}"
    );
    let k = reclaim[0];
    assert!(lines[k].starts_with(RECLAIM_HELP_START), "{}", lines[k]);
    let owner = lines.iter().position(|l| *l == "Owner:").unwrap();
    let setup = lines.iter().position(|l| *l == "Setup:").unwrap();
    assert!(owner < k && k < setup, "{lines:?}");
    let mut rest = lines.clone();
    rest.remove(k);
    assert_eq!(
        rest,
        BASE_HELP.lines().collect::<Vec<_>>(),
        "every other help line is the base text"
    );
}

/// V3T6CachePath.setUp: an empty cache folder, the rule C1.
fn v3t6_cache(name: &str) -> (Hyg, PathBuf) {
    let mut b = Hyg::new(name);
    let cache = b.base.join("cache").join("build");
    fs::create_dir_all(&cache).unwrap();
    b.rules = vec![b.cache_rule("C1", &s(&cache), &[])];
    (b, cache)
}

// from tests/test_hygiene_v3.py: V3T6CachePath.test_empty_cache_named_by_path_exits_0
#[test]
fn v3t6_empty_cache_named_by_path_exits_0() {
    let (b, cache) = v3t6_cache("v3t6-empty");
    for apply in [false, true] {
        let r = b.run_h(Go {
            apply,
            paths: paths(&[&cache]),
            ..Default::default()
        });
        assert_eq!(exit_of(&r), 0, "apply={apply}: {r}");
        assert!(r["reason"].is_null(), "{r}");
        assert!(verbs(&r).iter().all(|v| v == "KEEP"), "{r}");
    }
    assert!(cache.is_dir());
    b.write_profile();
    let (code, out, err) = b.mm(MM, &["reclaim", "--path", &s(&cache)]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.lines().any(|l| l.starts_with("reclaim=none")), "{out}");
}

// from tests/test_hygiene_v3.py: V3T6CachePath.test_repeat_after_a_clear_exits_0
#[test]
fn v3t6_repeat_after_a_clear_exits_0() {
    let (b, cache) = v3t6_cache("v3t6-repeat");
    write(&cache.join("old-dir").join("a.o"), x4096());
    let r = b.apply(&[&cache]);
    assert_eq!(exit_of(&r), 0, "{r}");
    assert_eq!(fs::read_dir(&cache).unwrap().count(), 0);
    let r = b.apply(&[&cache]);
    assert_eq!(
        exit_of(&r),
        0,
        "the cleanup list's command run again after a clear: not not_a_candidate: {r}"
    );
}

// from tests/test_hygiene_v3.py: V3T6CachePath.test_cache_path_that_is_a_link_is_kept_link
#[test]
fn v3t6_cache_path_that_is_a_link_is_kept_link() {
    let (mut b, _) = v3t6_cache("v3t6-link");
    let real = b.base.join("cache").join("real-build");
    write(&real.join("old-dir").join("a.o"), x4096());
    let link = b.base.join("cache").join("link-build");
    symlink(&real, &link);
    b.rules = vec![b.cache_rule("C1", &s(&link), &[])];
    let before = snapshot(&real, &[]);
    let r = b.apply(&[&link]);
    assert_eq!(exit_of(&r), 3, "{r}");
    assert!(!starts_word(&reason_of(&r), "not_a_candidate"), "{r}");
    assert!(
        items(&r)
            .iter()
            .any(|i| i["verb"] == "KEEP" && reason_word(i) == "link"),
        "{r}"
    );
    assert!(!any_verb(&r, "RECLAIMED"), "{r}");
    assert!(link.is_symlink());
    assert_eq!(snapshot(&real, &[]), before);
}

// from tests/test_hygiene_v3.py: V3T6DataCache.test_cache_under_the_data_folder
#[test]
fn v3t6_cache_under_the_data_folder() {
    let mut b = Hyg::profile_base("v3t6-datacache");
    let state = s(&b.td.data.join("state"));
    let cases = [
        json!(["{data}/state"]),
        json!(["{data}/cache/build"]),
        json!(["/opt/example/cache/build", "{data}/state"]),
        json!([state]),
    ];
    for value in cases {
        bad_key(&mut b, MM, "cache", "paths", value);
    }
}

const OLD_RECEIPT: &str =
    "{\"schema\": \"mm.reclaim-receipt.v1\", \"note\": \"the old receipt of an earlier run\"}\n";

/// The state/reclaim.lock of this data folder, held (an exclusive flock of this process) while the file lives.
fn hold_reclaim_lock(b: &Hyg) -> fs::File {
    let state = b.td.data.join("state");
    fs::create_dir_all(&state).unwrap();
    flock_file(&state.join("reclaim.lock"), "")
}

/// V3T6ReclaimLock.setUp: (fixture, tree, the held lock).
fn v3t6_lock(name: &str) -> (Hyg, PathBuf, fs::File) {
    let b = Hyg::new(name);
    let tree = b.tree("old-a");
    let lock = hold_reclaim_lock(&b);
    write(&b.receipt_file, OLD_RECEIPT);
    (b, tree, lock)
}

fn assert_nothing_done(b: &Hyg, tree: &Path) {
    b.assert_untouched(tree);
    assert_eq!(
        read(&b.receipt_file),
        OLD_RECEIPT,
        "the old receipt is kept"
    );
}

// from tests/test_hygiene_v3.py: V3T6ReclaimLock.test_apply_and_dry_run
#[test]
fn v3t6_reclaim_lock_apply_and_dry_run() {
    let (b, tree, _lock) = v3t6_lock("v3t6-lock");
    for apply in [true, false] {
        let r = b.run_h(Go {
            apply,
            ..Default::default()
        });
        assert_eq!(exit_of(&r), 4, "apply={apply}: {r}");
        assert!(starts_word(&reason_of(&r), "reclaim_running"), "{r}");
        assert!(
            with_verbs(&r, &["RECLAIMED", "WOULD-RECLAIM"]).is_empty(),
            "{r}"
        );
        assert_nothing_done(&b, &tree);
    }
    let r = b.apply(&[&tree]);
    assert_eq!(exit_of(&r), 4, "{r}");
    assert_nothing_done(&b, &tree);
}

// from tests/test_hygiene_v3.py: V3T6ReclaimLock.test_cli
#[test]
fn v3t6_reclaim_lock_cli() {
    let (b, tree, _lock) = v3t6_lock("v3t6-lock-cli");
    b.write_profile();
    b.mm_settings(&[("hygiene.apply_enabled", json!(true))]);
    let (code, out, err) = b.mm(MM, &["reclaim", "--apply"]);
    assert_eq!(code, 4, "{out}{err}");
    assert!(out.contains("reclaim_running"), "{out}");
    assert!(!format!("{out}{err}").contains("panicked"), "{out}{err}");
    assert_nothing_done(&b, &tree);
}

// from tests/test_hygiene_v3.py: V3T6ScheduledLock.test_scheduled_run_with_the_lock_held_does_nothing
#[test]
fn v3t6_scheduled_run_with_the_lock_held_does_nothing() {
    let b = sup_pass("v3t6-sched-lock");
    let tree = b.superseded("old-a", None);
    let _lock = hold_reclaim_lock(&b);
    write(&b.receipt_file, OLD_RECEIPT);
    b.supervise_settings(&[
        ("hygiene.apply_enabled", json!(true)),
        ("hygiene.scheduled", json!(true)),
    ]);
    b.supervise();
    assert_eq!(
        read(&b.receipt_file),
        OLD_RECEIPT,
        "the old receipt is kept"
    );
    assert!(
        !b.log_records().iter().any(|x| x.verb == "RECLAIMED"),
        "{:?}",
        b.log_records()
    );
    b.assert_untouched(&tree);
}
