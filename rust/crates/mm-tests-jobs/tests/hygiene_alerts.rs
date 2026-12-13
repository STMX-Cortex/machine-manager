// SPDX-License-Identifier: Apache-2.0
//! Worktree and cache hygiene, the alerts and the unchanged base (contract H1 section 3, H2 section 14.3), from
//! tests/test_hygiene_alerts.py: T23 STALE_WORKTREES and CACHE_BLOAT raised by the supervisor's own tick from a
//! deletes-last.json fixture (a fixed clock, a calm sampler, no control step, no slow jobs), and none without the
//! profile keys; T27 without the new keys, the cleanup list and the deletion alerts are exactly today's. Version 2:
//! the `large` list and its alert words (V2-16), the `mm status` hygiene line (V2-11), the `mm cleanup` help line
//! (V2-14), and no `hygiene` list part at all without the keys (V2-T5).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::api::{alerts, jobs, sup, supervisor};
use mm_tests_jobs::hygiene::*;
use mm_tests_jobs::{TempData, base_settings, old, read_json, s, set_time, write};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const MM: &str = env!("CARGO_BIN_EXE_mm-r6-jobs-fixture");
/// 2026-12-10 10:00 (UTC): the fixture's clock.
const NOW: f64 = 1_796_896_800.0;
const STALE_RULE: &str = "\n[[deletes.cleanup]]\nid = \"W1\"\ntype = \"git_worktrees\"\nrepo = \"/opt/example/repo\"\nroots = [\"/opt/example/trees\"]\nmerged_into = \"main\"\n";
const CACHE_RULE: &str = "\n[[deletes.cleanup]]\nid = \"C1\"\ntype = \"caches\"\npaths = [\"/opt/example/cache/build\"]\nmax_gb = 20\n";
const CLEANUP_HELP: &str = "  mm cleanup                delete candidates for a person, with exact commands (nothing is deleted)";

fn hygiene_part() -> Value {
    json!({"stale": [["/opt/example/trees/old-a", 2.5, 30.0], ["/opt/example/trees/old-b", null, 50.0]],
           "large": [],
           "bloat": [["/opt/example/cache/build", 25.0, 20]],
           "unknown": ["/opt/example/trees/odd-c"]})
}

/// `deletes_last(hygiene)`: a deletes-last.json as today's supervisor writes it (rules part and list part), with an
/// optional hygiene part in the list part (section 3).
fn deletes_last(hygiene: Option<Value>) -> Value {
    let mut lst = json!({"time": NOW - 60.0, "link_skipped": ["/opt/example/trees-link"],
                         "errors": [["cleanup_list", "ValueError"]],
                         "cleanup": {"time": NOW - 60.0, "count": 1, "bytes": 3e9,
                                     "top": [{"rule": "R1", "path": "/opt/example/trees/done",
                                              "why": "merged into main and clean", "bytes": 3e9,
                                              "command": "git -C /opt/example/repo worktree remove /opt/example/trees/done"}]}});
    if let Some(h) = hygiene {
        lst["hygiene"] = h;
    }
    json!({"time": NOW - 60.0, "enabled": false, "would_bytes": 0, "freed_bytes": 0, "keep": 1, "lines": 1,
           "link_skipped": ["/opt/example/cache/link-a"], "errors": [["S5", "OSError"]], "list": lst})
}

/// SupervisorBase: the fixture queue (5 slots), banner off, the test profile (plus this test's rules).
struct SupBase {
    td: TempData,
}

impl SupBase {
    fn new(name: &str) -> SupBase {
        let td = TempData::new(name);
        mm_base::paths::set_env("MM_CODE", &s(&mm_tests_jobs::code_dir()));
        td.queue_dir(5);
        td.write_settings(&[("banner.enabled", json!(false))]);
        SupBase { td }
    }

    fn set_profile(&self, extra: &str) {
        self.td.profile_with(extra);
    }

    fn put_last(&self, doc: &Value) {
        fs::write(
            self.td.data.join("state").join("deletes-last.json"),
            serde_json::to_string(doc).unwrap(),
        )
        .unwrap();
    }

    /// `tick()`: one supervisor tick on the fixed clock, a calm sampler, 500 GB free disk, no control step.
    fn tick(&self) {
        let mut sup = supervisor::Supervisor::new(
            &self.td.profile(),
            supervisor::Opts {
                clock: Some(Box::new(|| NOW)),
                sampler: Some(calm()),
                disk_free_gb: Some(500.0),
                ..Default::default()
            },
        );
        sup.no_control();
        sup.tick();
    }

    /// `deletion_alerts()`: {key: [name, level, text, value, command]} of the active deletion alerts.
    fn deletion_alerts(&self) -> BTreeMap<String, Value> {
        let st: Value = fs::read_to_string(self.td.data.join("alerts-state.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        let mut out = BTreeMap::new();
        if let Some(act) = st["active"].as_object() {
            for (k, a) in act {
                if DELETE_NAMES.iter().any(|n| a["name"] == *n) {
                    out.insert(
                        k.clone(),
                        json!([a["name"], a["level"], a["text"], a["value"], a["command"]]),
                    );
                }
            }
        }
        out
    }

    fn mm(&self, args: &[&str]) -> (i32, String, String) {
        let o = std::process::Command::new(MM)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .envs(mm_base::paths::env_overrides())
            .env("MM_TEST_CHECK_READINGS", "empty")
            .current_dir(&self.td.root)
            .args(args)
            .output()
            .unwrap();
        (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    }
}

fn names_of(got: &BTreeMap<String, Value>) -> Vec<String> {
    got.values()
        .map(|v| v[0].as_str().unwrap_or("").to_string())
        .collect()
}

/// The 50 h of "oldest ... (50 h)" in any of the forms `50`, `50.0`, `50.00`.
fn fifty(h: &str) -> bool {
    num_is(h, 50.0)
}

/// `2\.5\d*`.
fn two_five(h: &str) -> bool {
    h.starts_with("2.5") && h[3..].chars().all(|c| c.is_ascii_digit())
}

// ------------------------------------------------------------------------------------------------ T23

// from tests/test_hygiene_alerts.py: T23Alerts.test_stale_and_bloat_alerts_from_the_list_part
#[test]
fn t23_stale_and_bloat_alerts_from_the_list_part() {
    let b = SupBase::new("t23-alerts");
    b.set_profile(&format!("{STALE_RULE}stale_hours = 24\n{CACHE_RULE}"));
    b.put_last(&deletes_last(Some(hygiene_part())));
    b.tick();
    let got = b.deletion_alerts();
    let stale = got
        .get("STALE_WORKTREES")
        .unwrap_or_else(|| panic!("{got:?}"));
    assert_eq!(
        (&stale[0], &stale[1], &stale[3], &stale[4]),
        (
            &json!("STALE_WORKTREES"),
            &json!("ATTENTION"),
            &json!(2),
            &json!("mm reclaim")
        )
    );
    let text = stale[2].as_str().unwrap();
    let hs = holes(
        text,
        &[
            "2 stale worktrees, ",
            " GB; oldest /opt/example/trees/old-b (",
            " h); run mm reclaim (dry run)",
        ],
    )
    .unwrap_or_else(|| panic!("{text}"));
    assert!(two_five(hs[0]) && fifty(hs[1]), "{text}");
    let key = format!("CACHE_BLOAT:{}", h12("/opt/example/cache/build"));
    let c = got.get(&key).unwrap_or_else(|| panic!("{key} in {got:?}"));
    assert_eq!(
        (&c[0], &c[1], &c[4]),
        (
            &json!("CACHE_BLOAT"),
            &json!("ATTENTION"),
            &json!("mm reclaim")
        )
    );
    assert_eq!(c[3].as_f64(), Some(25.0));
    let ctext = c[2].as_str().unwrap();
    let hs = holes(
        ctext,
        &[
            "cache /opt/example/cache/build holds ",
            " GB (limit ",
            " GB)",
        ],
    )
    .unwrap_or_else(|| panic!("{ctext}"));
    assert!(num_is(hs[0], 25.0) && num_is(hs[1], 20.0), "{ctext}");
    assert_eq!(
        names_of(&got)
            .iter()
            .filter(|n| *n == "CACHE_BLOAT")
            .count(),
        1,
        "{got:?}"
    );
    assert!(
        !got.values()
            .any(|v| v[2].as_str().unwrap_or("").contains("odd-c")),
        "an UNKNOWN path raises no alert"
    );
}

// from tests/test_hygiene_alerts.py: T23Alerts.test_only_unknown_paths_raise_nothing
#[test]
fn t23_only_unknown_paths_raise_nothing() {
    let b = SupBase::new("t23-unknown");
    b.set_profile(&format!("{STALE_RULE}stale_hours = 24\n{CACHE_RULE}"));
    b.put_last(&deletes_last(Some(json!({"stale": [], "bloat": [],
        "unknown": ["/opt/example/trees/odd-c", "/opt/example/cache/build"]}))));
    b.tick();
    let got = b.deletion_alerts();
    assert!(
        !names_of(&got)
            .iter()
            .any(|n| n == "STALE_WORKTREES" || n == "CACHE_BLOAT"),
        "{got:?}"
    );
}

// from tests/test_hygiene_alerts.py: T23Alerts.test_cache_rule_alone_raises_cache_bloat
#[test]
fn t23_cache_rule_alone_raises_cache_bloat() {
    let b = SupBase::new("t23-cache");
    b.set_profile(CACHE_RULE);
    b.put_last(&deletes_last(Some(hygiene_part())));
    b.tick();
    let key = format!("CACHE_BLOAT:{}", h12("/opt/example/cache/build"));
    assert!(
        b.deletion_alerts().contains_key(&key),
        "{:?}",
        b.deletion_alerts()
    );
}

// from tests/test_hygiene_alerts.py: T23Alerts.test_no_alert_without_the_profile_keys
#[test]
fn t23_no_alert_without_the_profile_keys() {
    // the same list part, read under a profile with no stale_hours and no caches rule: neither alert, and the other
    // deletion alerts are exactly those of the base (T27)
    let b = SupBase::new("t23-nokeys");
    b.set_profile(STALE_RULE);
    b.put_last(&deletes_last(Some(hygiene_part())));
    b.tick();
    let got = b.deletion_alerts();
    assert!(
        !names_of(&got)
            .iter()
            .any(|n| n == "STALE_WORKTREES" || n == "CACHE_BLOAT"),
        "{got:?}"
    );
    assert_eq!(got, t27_expected());
}

// ------------------------------------------------------------------------------------------------ V2-16

const BIG: (&str, f64, f64) = ("/opt/example/trees/big-d", 7.5, 2.0);

fn big() -> Value {
    json!([BIG.0, BIG.1, BIG.2])
}

// from tests/test_hygiene_alerts.py: V2T8LargeTrees.test_stale_and_large_text
#[test]
fn v2_16_stale_and_large_text() {
    let b = SupBase::new("v2-16-text");
    b.set_profile(&format!("{STALE_RULE}stale_hours = 24\nstale_gb = 5\n"));
    let mut part = hygiene_part();
    part["large"] = json!([big()]);
    b.put_last(&deletes_last(Some(part)));
    b.tick();
    let got = b.deletion_alerts();
    let stale = got
        .get("STALE_WORKTREES")
        .unwrap_or_else(|| panic!("{got:?}"));
    assert_eq!(
        (&stale[0], &stale[1], &stale[4]),
        (
            &json!("STALE_WORKTREES"),
            &json!("ATTENTION"),
            &json!("mm reclaim")
        )
    );
    let text = stale[2].as_str().unwrap();
    let hs = holes(
        text,
        &[
            "2 stale worktrees, ",
            " GB; 1 over stale_gb; oldest /opt/example/trees/old-b (",
            " h); run mm reclaim (dry run)",
        ],
    )
    .unwrap_or_else(|| panic!("{text}"));
    assert!(two_five(hs[0]) && fifty(hs[1]), "{text}");
    assert!(
        !text.contains("big-d"),
        "a large tree that is not STALE is not the oldest stale tree"
    );
}

// from tests/test_hygiene_alerts.py: V2T8LargeTrees.test_large_alone_raises_the_alert
#[test]
fn v2_16_large_alone_raises_the_alert() {
    let b = SupBase::new("v2-16-alone");
    b.set_profile(&format!("{STALE_RULE}stale_hours = 24\nstale_gb = 5\n"));
    b.put_last(&deletes_last(Some(
        json!({"stale": [], "large": [big()], "bloat": [], "unknown": []}),
    )));
    b.tick();
    let got = b.deletion_alerts();
    let stale = got
        .get("STALE_WORKTREES")
        .unwrap_or_else(|| panic!("V2-16: raised when large is non-empty: {got:?}"));
    let text = stale[2].as_str().unwrap();
    assert!(text.starts_with("0 stale worktrees, "), "{text}");
    assert!(text.contains("; 1 over stale_gb; "), "{text}");
    assert_eq!(stale[4], "mm reclaim");
}

// from tests/test_hygiene_alerts.py: V2T8LargeTrees.test_no_large_part_no_over_words
#[test]
fn v2_16_no_large_part_no_over_words() {
    let b = SupBase::new("v2-16-nolarge");
    b.set_profile(&format!("{STALE_RULE}stale_hours = 24\nstale_gb = 5\n"));
    b.put_last(&deletes_last(Some(hygiene_part())));
    b.tick();
    let got = b.deletion_alerts();
    assert!(
        !got["STALE_WORKTREES"][2]
            .as_str()
            .unwrap()
            .contains("over stale_gb"),
        "{got:?}"
    );
}

// ------------------------------------------------------------------------------------------------ V2-11

fn hygiene_lines(out: &str) -> Vec<String> {
    out.lines()
        .filter(|l| l.starts_with("hygiene"))
        .map(String::from)
        .collect()
}

/// `^hygiene stale_worktrees=2 stale_gb=2\.50* cache_bloat=1$` (from the fixture's hygiene part).
fn status_line_ok(line: &str) -> bool {
    holes(
        line,
        &["hygiene stale_worktrees=2 stale_gb=", " cache_bloat=1"],
    )
    .is_some_and(|hs| hs[0].starts_with("2.5") && hs[0][3..].chars().all(|c| c == '0'))
}

fn status(b: &SupBase) -> String {
    let (_, out, err) = b.mm(&["status"]);
    assert!(!err.contains("panicked"), "{err}");
    out
}

// from tests/test_hygiene_alerts.py: V2T5StatusLine.test_line_present_with_the_rules
#[test]
fn v2_11_status_line_present_with_the_rules() {
    let b = SupBase::new("v2-11-present");
    b.set_profile(&format!("{STALE_RULE}stale_hours = 24\n{CACHE_RULE}"));
    b.put_last(&deletes_last(Some(hygiene_part())));
    b.tick();
    let out = status(&b);
    let hl = hygiene_lines(&out);
    assert_eq!(hl.len(), 1, "{out}");
    assert!(status_line_ok(&hl[0]), "{}", hl[0]);
}

// from tests/test_hygiene_alerts.py: V2T5StatusLine.test_line_kept_when_every_other_status_line_is_shown
#[test]
fn v2_11_status_line_kept_when_every_other_status_line_is_shown() {
    // the fixture's status is old (E_STALE line). Case 1 adds a broken control file (broken= line), case 2 a RED
    // state with reasons (why= line): five lines before the hygiene line in both cases
    let b = SupBase::new("v2-11-kept");
    b.set_profile(&format!("{STALE_RULE}stale_hours = 24\n{CACHE_RULE}"));
    b.put_last(&deletes_last(Some(hygiene_part())));
    b.tick();
    let status_file = b.td.data.join("status.json");
    let rec = read_json(&status_file);
    let off = b.td.data.join("off.json");
    fs::write(&off, "[]\n").unwrap(); // not a JSON object: mm status shows a broken= line
    let out = status(&b);
    assert!(out.lines().any(|l| l.starts_with("broken=")), "{out}");
    assert!(out.lines().any(|l| l.starts_with("E_STALE ")), "{out}");
    assert!(
        hygiene_lines(&out).iter().any(|l| status_line_ok(l)),
        "{out}"
    );
    rename(&off, &b.td.root.join("off.json.moved")); // case 2 without the broken file
    let mut red = rec.clone();
    red["state"] = json!("RED");
    red["reasons"] = json!(["fixture reason"]);
    fs::write(&status_file, serde_json::to_string(&red).unwrap()).unwrap();
    let out = status(&b);
    assert!(out.lines().any(|l| l.starts_with("why=")), "{out}");
    assert!(out.lines().any(|l| l.starts_with("E_STALE ")), "{out}");
    assert!(
        hygiene_lines(&out).iter().any(|l| status_line_ok(l)),
        "{out}"
    );
}

// from tests/test_hygiene_alerts.py: V2T5StatusLine.test_no_line_without_the_rules
#[test]
fn v2_11_no_status_line_without_the_rules() {
    let b = SupBase::new("v2-11-absent");
    b.set_profile(STALE_RULE);
    b.put_last(&deletes_last(Some(hygiene_part())));
    b.tick();
    let out = status(&b);
    assert!(hygiene_lines(&out).is_empty(), "{out}");
    assert!(
        !out.lines()
            .any(|l| l.contains("stale_worktrees=") || l.contains("cache_bloat=")),
        "{out}"
    );
}

// from tests/test_hygiene_alerts.py: V2T8HelpLine.test_cleanup_help_line_is_the_base_text
#[test]
fn v2_14_cleanup_help_line_is_the_base_text() {
    let b = SupBase::new("v2-14-help");
    let (code, out, err) = b.mm(&["help"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.lines().any(|l| l == CLEANUP_HELP), "{out}");
}

// ------------------------------------------------------------------------------------------------ T27

/// T27SupervisorAlerts.EXPECTED: today's deletion alerts from the fixture (no hygiene key), as `hygiene-h2-base`'s
/// Rust supervisor gives them. One difference from the Python EXPECTED (H2R2-4): the Python supervisor of the live
/// tree takes CLEANUP_LIST from `mmreclaim`'s file (absent here, so no CLEANUP_LIST); `mmreclaim` is not in H2, and
/// the Rust supervisor still raises CLEANUP_LIST from the list part's `cleanup` (mm-super supervisor.rs), with the
/// test profile's recipient ("the agent").
fn t27_expected() -> BTreeMap<String, Value> {
    let mut m = BTreeMap::new();
    m.insert(
        "CLEANUP_LIST".into(),
        json!(["CLEANUP_LIST", "INFO",
               "1 delete candidates for the agent, 3.0 GB; largest: R1 /opt/example/trees/done (3.0 GB)",
               3.0, "mm cleanup"]),
    );
    for p in ["/opt/example/cache/link-a", "/opt/example/trees-link"] {
        m.insert(
            format!("LINK_SKIPPED:{}", h12(p)),
            json!(["LINK_SKIPPED", "ATTENTION",
                   format!("a configured delete or prune path goes through a link (or out of its folder); skipped: {p}"),
                   null, format!("ls -ld {p}")]),
        );
    }
    m.insert(
        "DELETES_FAILED:S5".into(),
        json!([
            "DELETES_FAILED",
            "ATTENTION",
            "deletes: S5 failed: OSError (the other rules and the cleanup list still run)",
            null,
            null
        ]),
    );
    m.insert(
        "DELETES_FAILED:cleanup_list".into(),
        json!(["DELETES_FAILED", "ATTENTION",
               "deletes: cleanup_list failed: ValueError (the delete rules ran; the list runs again after deletes.cleanup_list_hours)",
               null, null]),
    );
    m
}

// from tests/test_hygiene_alerts.py: T27SupervisorAlerts.test_old_shape_fixture_gives_todays_alerts
#[test]
fn t27_old_shape_fixture_gives_todays_alerts() {
    let b = SupBase::new("t27-old-shape");
    b.put_last(&deletes_last(None));
    b.tick();
    assert_eq!(b.deletion_alerts(), t27_expected());
}

// from tests/test_hygiene_alerts.py: T27SupervisorAlerts.test_old_profile_with_cleanup_rules_gives_todays_alerts
#[test]
fn t27_old_profile_with_cleanup_rules_gives_todays_alerts() {
    let b = SupBase::new("t27-old-profile");
    b.set_profile(STALE_RULE);
    b.put_last(&deletes_last(None));
    b.tick();
    assert_eq!(b.deletion_alerts(), t27_expected());
}

// from tests/test_hygiene_alerts.py: T27Evaluate.test_deletion_conditions_are_todays
#[test]
fn t27_deletion_conditions_are_todays() {
    let snap = json!({"disk_gb": 100, "cleanup": {"count": 1, "bytes": 3e9,
                      "top": [{"rule": "R1", "path": "/opt/example/trees/done", "bytes": 3e9}]},
                      "link_skipped": ["/opt/example/trees-link"],
                      "deletes_failed": [["cleanup_list", "ValueError"]]});
    let got: Vec<Value> = alerts::evaluate(&snap, &base_settings(&[]), NOW)
        .into_iter()
        .filter(|c| DELETE_NAMES.iter().any(|n| c["name"] == *n))
        .collect();
    let want = json!([
        {"key": "CLEANUP_LIST", "name": "CLEANUP_LIST", "level": "INFO",
         "text": "1 delete candidates for the recipient, 3.0 GB; largest: R1 /opt/example/trees/done (3.0 GB)",
         "value": 3.0, "band": 10, "worse": "up", "command": "mm cleanup", "investigate": null},
        {"key": format!("LINK_SKIPPED:{}", h12("/opt/example/trees-link")), "name": "LINK_SKIPPED",
         "level": "ATTENTION",
         "text": "a configured delete or prune path goes through a link (or out of its folder); skipped: /opt/example/trees-link",
         "value": null, "band": null, "worse": "up", "command": "ls -ld /opt/example/trees-link", "investigate": null},
        {"key": "DELETES_FAILED:cleanup_list", "name": "DELETES_FAILED", "level": "ATTENTION",
         "text": "deletes: cleanup_list failed: ValueError (the delete rules ran; the list runs again after deletes.cleanup_list_hours)",
         "value": null, "band": null, "worse": "up", "command": null, "investigate": null}
    ]);
    assert!(
        same(&Value::Array(got.clone()), &want),
        "{}\n{want}",
        Value::Array(got)
    );
}

// from tests/test_hygiene_alerts.py: T27CleanupList.test_items_are_todays
#[test]
fn t27_cleanup_list_items_are_todays() {
    let td = TempData::new("t27-list");
    let base = mm_tests_jobs::real(&td.root);
    let scratch = base.join("scratch");
    for (name, aged) in [("old-one", true), ("new-one", false)] {
        let p = scratch.join(name);
        write(&p.join("a.o"), x4096());
        if aged {
            set_time(&p.join("a.o"), old());
            set_time(&p, old());
        }
    }
    let listed = base.join("listed");
    fs::create_dir_all(&listed).unwrap();
    let cfg = json!({"cleanup": [
            {"id": "R3", "type": "stale_children", "root": s(&scratch), "age_minutes": 4320},
            {"id": "R4", "type": "paths", "paths": [s(&listed), s(&base.join("absent"))]}],
        "forbidden_parts": [".records", ".ssh"]});
    let root = s(&td.root);
    let items = jobs::cleanup_list(
        &cfg,
        &[("user_tmp", &root)],
        &td.data,
        mm_tests_jobs::now(),
        false,
    );
    let oldp = s(&scratch.join("old-one"));
    let lp = s(&listed);
    let want = json!([
        {"rule": "R3", "path": oldp, "why": "untouched 4320 min", "bytes": null,
         "command": jobs::shell_command(&["rm", "-rf", &oldp])},
        {"rule": "R4", "path": lp, "why": "listed path", "bytes": null,
         "command": jobs::shell_command(&["rm", "-rf", &lp])}
    ]);
    assert!(
        same(&Value::Array(items.clone()), &want),
        "{}\n{want}",
        Value::Array(items)
    );
}

/// T27WorktreeList.setUp: a repository (main, .gitignore cache/) with three worktrees under trees/, each with an
/// ignored cache/a.o; dirty-c holds an untracked file; the rule R1 keeps journal-*, inner caches as R2.
struct WtList {
    b: Hyg,
    done: PathBuf,
    kept: PathBuf,
    dirty: PathBuf,
    rule: Value,
}

fn wt_list(name: &str) -> WtList {
    let mut b = Hyg::profile_base(name);
    b.rules = vec![];
    b.git_in(&b.base, &["init", "-q", "-b", "main", &s(&b.repo)]);
    write(&b.repo.join(".gitignore"), "cache/\n");
    b.git(&["add", ".gitignore"]);
    b.git(&["commit", "-q", "-m", "fixture"]);
    let done = b.trees.join("done-a");
    let kept = b.trees.join("journal-b");
    let dirty = b.trees.join("dirty-c");
    for p in [&done, &kept, &dirty] {
        let n = p.file_name().unwrap().to_string_lossy().into_owned();
        b.git(&["worktree", "add", "-q", "-b", &n, &s(p)]);
        write(&p.join("cache").join("a.o"), x4096());
    }
    write(&dirty.join("new.txt"), "unique work\n");
    let rule = json!({"id": "R1", "type": "git_worktrees", "repo": s(&b.repo), "roots": [s(&b.trees)],
                      "merged_into": "main", "keep": ["journal-*"], "inner_caches": ["cache"], "inner_id": "R2"});
    WtList {
        b,
        done,
        kept,
        dirty,
        rule,
    }
}

impl WtList {
    fn cfg(&self) -> Value {
        json!({"cleanup": [self.rule], "forbidden_parts": [".records", ".ssh"]})
    }

    /// `expected(nbytes)`; the bytes of a candidate are checked apart (see `same_but_bytes`).
    fn expected(&self) -> Vec<Value> {
        let cache = |tree: &Path| {
            let c = s(&tree.join("cache"));
            json!({"rule": "R2", "path": c, "why": "a worktree's own cache (goes with its worktree)", "bytes": null,
                   "command": jobs::shell_command(&["rm", "-rf", &c])})
        };
        let repo = s(&self.b.repo);
        let done = s(&self.done);
        vec![
            cache(&self.dirty),
            json!({"rule": "R1", "path": done, "why": "merged into main and clean", "bytes": null,
                   "command": jobs::shell_command(&["git", "-C", &repo, "worktree", "remove", &done])}),
            cache(&self.done),
            json!({"rule": "R1", "path": s(&self.kept), "verb": "KEEP", "why": "kept by the profile (keep: journal-*)",
                   "bytes": null, "command": null}),
        ]
    }
}

/// Every field equal but "bytes"; a candidate (with a command) has int bytes >= 0 when `sized`, else null.
fn same_but_bytes(got: &[Value], want: &[Value], sized: bool) {
    assert_eq!(got.len(), want.len(), "{got:?}\n{want:?}");
    for (g, w) in got.iter().zip(want) {
        let mut g2: Map<String, Value> = g.as_object().unwrap().clone();
        let mut w2: Map<String, Value> = w.as_object().unwrap().clone();
        let gb = g2.remove("bytes");
        w2.remove("bytes");
        assert!(same(&Value::Object(g2), &Value::Object(w2)), "{g}\n{w}");
        let gb = gb.unwrap_or_else(|| panic!("no bytes key: {g}"));
        if sized && !w["command"].is_null() {
            assert!(is_int(&gb), "{g}");
        } else {
            assert!(gb.is_null(), "{g}");
        }
    }
}

// from tests/test_hygiene_alerts.py: T27WorktreeList.test_items_are_todays
#[test]
fn t27_worktree_list_items_are_todays() {
    let w = wt_list("t27-wt-items");
    let root = s(&w.b.base);
    let items = jobs::cleanup_list(
        &w.cfg(),
        &[("user_tmp", &root)],
        &w.b.td.data,
        mm_tests_jobs::now(),
        false,
    );
    same_but_bytes(&items, &w.expected(), false);
}

// from tests/test_hygiene_alerts.py: T27WorktreeList.test_list_part_and_file_are_todays (du_bytes is real here:
// NOT-PORTED.md, the bytes are compared with the items' own values)
#[test]
fn t27_worktree_list_part_and_file_are_todays() {
    let w = wt_list("t27-wt-part");
    let root = s(&w.b.base);
    let res = sup::deletes_job(
        &base_settings(&[]),
        NOW,
        false,
        &w.cfg(),
        &[("user_tmp", &root)],
        &w.b.td.data,
        true,
        &json!({}),
        "m1",
    );
    let lst = &res["list"];
    let file_items = read_json(&w.b.td.data.join("state").join("cleanup-list.json"))["items"]
        .as_array()
        .cloned()
        .unwrap();
    same_but_bytes(&file_items, &w.expected(), true);
    let mut cands: Vec<Value> = file_items
        .iter()
        .filter(|i| !i["command"].is_null())
        .cloned()
        .collect();
    // `top` is sorted by bytes, largest first (a stable sort, mm-super jobs.rs; mmsuper.deletes_job). The Python test
    // patches du_bytes to 4096 for every item, so its order stays the path order; here the bytes are real.
    cands.sort_by_key(|i| std::cmp::Reverse(i["bytes"].as_i64().unwrap()));
    let total: i64 = cands.iter().map(|i| i["bytes"].as_i64().unwrap()).sum();
    assert!(
        same(
            &lst["cleanup"],
            &json!({"time": NOW, "count": 3, "bytes": total, "top": cands})
        ),
        "{}",
        lst["cleanup"]
    );
    assert_eq!(
        (&lst["link_skipped"], &lst["errors"]),
        (&json!([]), &json!([]))
    );
    assert!(
        lst.get("hygiene").is_none(),
        "no hygiene part at all without the hygiene keys (V2-T5)"
    );
    let mut keys: Vec<&str> = lst
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["cleanup", "errors", "link_skipped", "time"], "{lst}");
    let last = read_json(&w.b.td.data.join("state").join("deletes-last.json"));
    assert!(last["list"].get("hygiene").is_none(), "{last}");
}
