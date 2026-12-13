// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_sandbox_holds_c22a.py (C-22a): a cut never opens a gate. The direct-call classes: the
//! launch gate at `gate_decision`, `live_named` (the guard that makes deletes and trims wait), the delete guard,
//! the kind patterns (which only sort, and use the cut line), and the profile's text_line_max. The classes that run
//! the hook itself (`mm hook --event PreToolUse`) are CLI tests: NOT-PORTED.md. Code: mm-adapters, mm-read,
//! mm-jobs, mm-base (profile).
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::api::{RunArgs, adapters, jobs, read};
use mm_tests_jobs::*;
use serde_json::{Value, json};
use std::fs;

/// C-22's default text_line_max (the test profile does not set it).
const DEFAULT_MAX: usize = 4096;
/// A launch by the test profile's launch_bash_regex.
const LAUNCH_TAIL: &str = "; claude -p hi";

/// A Bash command of exactly n characters that launches nothing.
fn plain(n: usize) -> String {
    format!("echo {}", "x".repeat(n - 5))
}

/// A Bash command of exactly n characters whose launch is its last text.
fn launch_at_end(n: usize) -> String {
    format!(
        "echo {}{LAUNCH_TAIL}",
        "x".repeat(n - 5 - LAUNCH_TAIL.len())
    )
}

fn proc_(comm: &str, pid: i64) -> Value {
    json!({"pid": pid, "ppid": 1, "rss_mb": 1.0, "cpu": 0.0, "comm": comm})
}

/// A process name of exactly n characters that ends with tail.
fn name_of(n: usize, tail: &str) -> String {
    format!("/opt/{}{tail}", "a".repeat(n - 5 - tail.chars().count()))
}

/// `LimitKept`: a TempData; the text_line_max in force is put back afterwards.
struct LimitKept {
    td: TempData,
    limit: usize,
}

impl LimitKept {
    fn new(name: &str) -> LimitKept {
        let td = TempData::new(name);
        LimitKept {
            td,
            limit: mm_base::text::text_line_max(),
        }
    }

    /// `write_profile(text_line_max, launch_pattern)`: a copy of the test profile with text_line_max set (a
    /// top-level key, after machine_id) and launch_bash_regex kept or removed; MM_PROFILE names it.
    fn write_profile(&self, text_line_max: Option<&str>, launch_pattern: bool) {
        let mut out = Vec::new();
        for line in read(&profile_file()).split('\n') {
            if !launch_pattern && line.starts_with("launch_bash_regex") {
                continue;
            }
            out.push(line.to_string());
            if line.starts_with("machine_id")
                && let Some(n) = text_line_max
            {
                out.push(format!("text_line_max = {n}"));
            }
        }
        let p = self.td.root.join("profile-c22a.toml");
        write(&p, out.join("\n"));
        self.td.use_profile(&p);
    }
}

impl Drop for LimitKept {
    fn drop(&mut self) {
        mm_base::text::set_text_line_max(self.limit);
    }
}

fn live_spec() -> Value {
    Value::Object(
        mm_base::profile::load_profile(None).unwrap()["live_tools"]
            .as_object()
            .unwrap()
            .clone(),
    )
}

// ------------------------------------------------------------------------------------- the launch gate, direct

/// `GateDecisionDirect`: fresh RED, launch_gate.enabled, the profile's delivery section.
struct Gate {
    _l: LimitKept,
    now: f64,
    s: mm_base::Settings,
    cfg: Value,
}

impl Gate {
    fn new(name: &str) -> Gate {
        let l = LimitKept::new(name);
        let t = now();
        write_json(
            &l.td.data.join("status.json"),
            &json!({"time": t, "state": "RED", "reasons": ["test"], "red_since": t - 10.0}),
        );
        let mut s = l.td.s();
        s.set("launch_gate.enabled", json!(true));
        let cfg = l.td.profile()["delivery"].clone();
        Gate {
            _l: l,
            now: t,
            s,
            cfg,
        }
    }

    fn refused(&self, cmd: &str, cfg: Option<&Value>) -> bool {
        adapters::gate_decision(
            &json!({"tool_name": "Bash", "tool_input": {"command": cmd}}),
            &self.s,
            self.now,
            cfg.unwrap_or(&self.cfg),
        )
        .is_some()
    }
}

// from tests/test_sandbox_holds_c22a.py: GateDecisionDirect.test_every_size_around_the_limit
#[test]
fn every_size_around_the_limit() {
    let g = Gate::new("c22a_gate_sizes");
    for n in [DEFAULT_MAX - 1, DEFAULT_MAX] {
        assert!(
            !g.refused(&plain(n), None),
            "a plain line of {n} characters passes"
        );
        assert!(
            g.refused(&launch_at_end(n), None),
            "a launch at the end of {n} characters is seen"
        );
    }
    let mark = mm_base::text::CUT_MARK.chars().count();
    for n in [
        DEFAULT_MAX + 1,
        DEFAULT_MAX + 2,
        DEFAULT_MAX + mark,
        2 * DEFAULT_MAX,
    ] {
        assert!(
            g.refused(&plain(n), None),
            "a line of {n} characters is too long to see whole"
        );
        assert!(g.refused(&launch_at_end(n), None));
    }
}

// from tests/test_sandbox_holds_c22a.py: GateDecisionDirect.test_no_pattern_no_bash_gate
#[test]
fn no_pattern_no_bash_gate() {
    let g = Gate::new("c22a_gate_no_pattern");
    let mut cfg = g.cfg.clone();
    cfg.as_object_mut().unwrap().remove("launch_bash_regex");
    assert!(!g.refused(&plain(DEFAULT_MAX + 1), Some(&cfg)));
    let mut empty = cfg.clone();
    empty["launch_bash_regex"] = json!("");
    assert!(
        !g.refused(&plain(DEFAULT_MAX + 1), Some(&empty)),
        "an empty pattern is no pattern"
    );
}

// ------------------------------------------------------------------------------------- live_tools.path_regexes

/// `LiveToolGuardFailsClosedOnACut`: the test profile's live_tools.
fn live_fixture(name: &str) -> (LimitKept, Value) {
    let l = LimitKept::new(name);
    let spec = live_spec();
    assert_eq!(
        spec["path_regexes"],
        json!(["/go-build[0-9]+/"]),
        "the fixture's pattern"
    );
    (l, spec)
}

fn live(comm: &str, spec: &Value) -> bool {
    !read::live_named(&[proc_(comm, 4242)], spec).is_empty()
}

fn with(spec: &Value, key: &str, v: Value) -> Value {
    let mut s = spec.clone();
    s[key] = v;
    s
}

// from tests/test_sandbox_holds_c22a.py: LiveToolGuardFailsClosedOnACut.test_the_fixture_reaches_each_rule
#[test]
fn the_fixture_reaches_each_rule() {
    let (_l, spec) = live_fixture("c22a_live_rules");
    assert!(
        live("/tmp/go-build123/b001/exe/tool", &spec),
        "a path_regexes match alone is live"
    );
    assert!(live("/opt/pkg.test", &spec), "a suffix alone is live");
    assert!(live("/usr/local/bin/go", &spec), "a name alone is live");
    assert!(
        !live("/usr/bin/tool", &spec),
        "a plain short name is not live"
    );
    let two = with(
        &spec,
        "path_regexes",
        json!(["/go-build[0-9]+/", "^never-matches$"]),
    );
    assert!(
        live("/tmp/go-build1/x", &two),
        "one matching pattern of several is enough"
    );
}

// from tests/test_sandbox_holds_c22a.py: LiveToolGuardFailsClosedOnACut.test_a_match_past_the_cut_counts_as_live
#[test]
fn a_match_past_the_cut_counts_as_live() {
    let (_l, spec) = live_fixture("c22a_live_past_cut");
    let comm = format!("/opt/{}/go-build7/b001/exe/tool", "a".repeat(DEFAULT_MAX));
    assert!(comm.find("go-build").unwrap() > DEFAULT_MAX);
    assert!(live(&comm, &spec));
}

// from tests/test_sandbox_holds_c22a.py: LiveToolGuardFailsClosedOnACut.test_any_name_over_the_limit_counts_as_live
#[test]
fn any_name_over_the_limit_counts_as_live() {
    let (_l, spec) = live_fixture("c22a_live_over");
    assert!(
        live(&name_of(DEFAULT_MAX + 1, "/tool"), &spec),
        "one character over text_line_max"
    );
    assert!(live(&name_of(3 * DEFAULT_MAX, "/tool"), &spec));
    let half = DEFAULT_MAX / 2 + 10;
    assert!(
        live(
            &format!("/opt/{}\u{2028}{}/tool", "a".repeat(half), "a".repeat(half)),
            &spec
        ),
        "a LINE SEPARATOR inside a name does not make it short (C-22b)"
    );
}

// from tests/test_sandbox_holds_c22a.py: LiveToolGuardFailsClosedOnACut.test_a_name_of_exactly_the_limit_is_checked_normally
#[test]
fn a_name_of_exactly_the_limit_is_checked_normally() {
    let (_l, spec) = live_fixture("c22a_live_exact");
    assert_eq!(name_of(DEFAULT_MAX, "/tool").chars().count(), DEFAULT_MAX);
    assert!(
        !live(&name_of(DEFAULT_MAX, "/tool"), &spec),
        "a plain name of exactly text_line_max is not live"
    );
    assert!(
        live(&name_of(DEFAULT_MAX, "/go-build9/b/tool"), &spec),
        "a match at its end is seen"
    );
    assert!(!live(&name_of(DEFAULT_MAX - 1, "/tool"), &spec));
}

// from tests/test_sandbox_holds_c22a.py: LiveToolGuardFailsClosedOnACut.test_no_path_regexes_names_and_suffixes_decide
#[test]
fn no_path_regexes_names_and_suffixes_decide() {
    let (_l, spec) = live_fixture("c22a_live_no_regexes");
    let spec = with(&spec, "path_regexes", json!([]));
    assert!(
        !live(&name_of(DEFAULT_MAX + 1, "/tool"), &spec),
        "no pattern: no cut rule"
    );
    assert!(
        live(&name_of(DEFAULT_MAX + 1, "/go"), &spec),
        "the name still decides"
    );
    assert!(
        live(&name_of(DEFAULT_MAX + 1, "/x.test"), &spec),
        "the suffix still decides"
    );
}

// from tests/test_sandbox_holds_c22a.py: LiveToolGuardFailsClosedOnACut.test_only_the_long_process_is_live
#[test]
fn only_the_long_process_is_live() {
    let (_l, spec) = live_fixture("c22a_live_only_long");
    let procs = [
        proc_("/usr/bin/tool", 1),
        proc_(&name_of(DEFAULT_MAX + 1, "/tool"), 2),
        proc_("/usr/bin/other", 3),
    ];
    let pids: Vec<i64> = read::live_named(&procs, &spec)
        .iter()
        .map(|p| p["pid"].as_i64().unwrap())
        .collect();
    assert_eq!(pids, [2]);
}

// ------------------------------------------------------------------------------------- the delete guard

/// `DeleteGuardWaitsForALongName.delete_pass(comm)`: one no_live_tools cache rule over an old entry, with `comm`
/// running (the Run's process seam), deletes off.
fn delete_pass(l: &LimitKept, comm: &str) -> Vec<String> {
    let t = l.td.root.join("t");
    let cache = t.join("cache");
    fs::create_dir_all(cache.join("0a")).unwrap();
    write(
        &cache.join("README"),
        "This directory holds cached Go build artifacts.\n",
    );
    let old = now() - 30.0 * 86400.0;
    write(&cache.join("0a").join("old-a"), "x".repeat(4096));
    for p in [
        cache.join("0a").join("old-a"),
        cache.join("0a"),
        cache.clone(),
    ] {
        set_time(&p, old);
    }
    let rule = json!({"id": "S5", "type": "cache_entries", "cache": s(&cache), "marker_file": "README",
                      "marker_text": "Go build", "age_minutes": 2880, "no_live_tools": true});
    let cfg =
        json!({"rules": [rule], "cleanup": [], "forbidden_parts": [".ssh"], "protected_roots": []});
    let st = base_settings(&[("deletes.lsof_timeout_s", json!(60))]);
    let ts = s(&t);
    let lv = live_spec();
    let c = comm.to_string();
    jobs::run_all(RunArgs {
        s: &st,
        cfg: &cfg,
        extra: &[("t", &ts)],
        data: &l.td.data,
        enabled: false,
        procs: Box::new(move || Some(vec![proc_(&c, 4242)])),
        live_spec: &lv,
        mid: "m1",
    })
    .lines
}

// from tests/test_sandbox_holds_c22a.py: DeleteGuardWaitsForALongName.test_a_long_name_keeps_the_folder
#[test]
fn a_long_name_keeps_the_folder() {
    let l = LimitKept::new("c22a_delete_long_name");
    let lines = delete_pass(&l, &name_of(DEFAULT_MAX + 1, "/tool"));
    assert_eq!(lines.len(), 1, "{lines:?}");
    let head: String = lines[0].chars().take(300).collect();
    assert_eq!(lines[0].split(' ').nth(2), Some("KEEP"), "{head}");
    assert!(lines[0].contains("live_tools"), "{head}");
}

// from tests/test_sandbox_holds_c22a.py: DeleteGuardWaitsForALongName.test_control_a_plain_name_lets_the_rule_go_on
#[test]
fn control_a_plain_name_lets_the_rule_go_on() {
    let l = LimitKept::new("c22a_delete_plain_name");
    let lines = delete_pass(&l, "/usr/bin/tool");
    assert!(!lines.is_empty(), "the rule ran");
    assert!(!lines.join("\n").contains("guard=live_tools"), "{lines:?}");
}

// ------------------------------------------------------------------------------------- patterns that only sort

// from tests/test_sandbox_holds_c22a.py: SortPatternsUseTheCutLine.test_kind_patterns_see_only_the_cut_start
#[test]
fn kind_patterns_see_only_the_cut_start() {
    let l = LimitKept::new("c22a_kind_patterns");
    let cfg = json!({"dir": s(&l.td.root), "kind_patterns": [["pytest", "py-suite"]]});
    assert_eq!(
        adapters::kind_of(&cfg, "pytest -q"),
        "py-suite",
        "the fixture reaches the pattern"
    );
    let long = "x".repeat(2 * DEFAULT_MAX);
    assert_eq!(
        adapters::kind_of(&cfg, &format!("pytest {long}")),
        "py-suite",
        "a match in the cut start counts"
    );
    assert_eq!(
        adapters::kind_of(&cfg, &format!("{long} pytest")),
        "other",
        "a match past the cut is not seen"
    );
    assert_eq!(
        adapters::kind_of(&cfg, &long),
        "other",
        "a long line is no match by itself"
    );
}

// ------------------------------------------------------------------------------------- text_line_max from a profile

// from tests/test_sandbox_holds_c22a.py: ProfileSetsTheLimit.test_a_small_limit_from_the_profile
// (the live_named half; the hook half is a CLI test)
#[test]
fn a_small_limit_from_the_profile() {
    let l = LimitKept::new("c22a_profile_small");
    l.write_profile(Some("300"), true);
    let spec = live_spec();
    assert!(
        live(&name_of(301, "/tool"), &spec),
        "301 characters: over the profile's 300"
    );
    assert!(
        !live(&name_of(300, "/tool"), &spec),
        "300 characters: at the profile's limit"
    );
}

// from tests/test_sandbox_holds_c22a.py: ProfileSetsTheLimit.test_a_large_limit_from_the_profile
// (the live_named half; the hook half is a CLI test)
#[test]
fn a_large_limit_from_the_profile() {
    let l = LimitKept::new("c22a_profile_large");
    l.write_profile(Some(&(1 << 20).to_string()), true);
    let spec = live_spec();
    assert!(
        !live(&name_of(3 * DEFAULT_MAX, "/tool"), &spec),
        "under the profile's limit"
    );
    assert!(
        live(&name_of(3 * DEFAULT_MAX, "/go-build1/x"), &spec),
        "a match far past the default limit is seen whole"
    );
}

// from tests/test_sandbox_holds_c22a.py: ProfileSetsTheLimit.test_the_range_ends_are_accepted
#[test]
fn the_range_ends_are_accepted() {
    let l = LimitKept::new("c22a_profile_range_ends");
    for n in [256usize, 1 << 20] {
        l.write_profile(Some(&n.to_string()), true);
        let spec = live_spec();
        assert!(live(&name_of(n + 1, "/tool"), &spec), "text_line_max={n}");
        assert!(!live(&name_of(n, "/tool"), &spec), "text_line_max={n}");
    }
}

// from tests/test_sandbox_holds_c22a.py: ProfileSetsTheLimit.test_a_value_outside_the_range_is_refused
#[test]
fn a_value_outside_the_range_is_refused() {
    let l = LimitKept::new("c22a_profile_out_of_range");
    for value in [
        "255", "1048577", "0", "-4096", "true", "\"4096\"", "4096.0", "[4096]",
    ] {
        l.write_profile(Some(value), true);
        let e = mm_base::profile::load_profile(None).expect_err(value);
        assert_eq!(e.code, "E_PROFILE", "text_line_max={value}: {e}");
        assert!(
            e.to_string().contains("text_line_max"),
            "text_line_max={value}: {e}"
        );
    }
}
