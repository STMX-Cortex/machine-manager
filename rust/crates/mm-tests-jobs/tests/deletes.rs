// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_deletes.py: each SAFE-AUTO rule type on a fixture tree, with real lsof and real live
//! processes (this test's own `sleep` children) where the guard depends on them (T14); forbidden and protected paths
//! survive with deletes on, and the cleanup list only lists (T15). Code under test: core/mmdelete.py (mm-jobs, C8),
//! bin/cachetrim.py (C8), mmsuper.Trim and mmsuper.deletes_job (mm-super, C7).
//! Every fixture lives in the test's own temporary folder. What is not ported 1:1 is in NOT-PORTED.md.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::api::{self, RunArgs, RunOut, jobs};
use mm_tests_jobs::*;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn live() -> Value {
    json!({"names": ["go", "test2json"], "suffixes": [".test"], "path_regexes": []})
}

fn folders_rule() -> Value {
    json!({"id": "S2", "type": "folders", "roots": ["{t}"], "patterns": ["go-build*"], "dirs_only": true,
           "age_minutes": 360, "no_live_tools": true})
}

fn with(rule: &Value, over: Value) -> Value {
    let mut r = rule.clone();
    for (k, v) in over.as_object().unwrap() {
        r[k] = v.clone();
    }
    r
}

struct Base {
    td: TempData,
    tmp: PathBuf,
    kids: Kids,
}

impl Base {
    fn new(name: &str) -> Base {
        let td = TempData::new(name);
        let tmp = td.root.join("t");
        fs::create_dir_all(&tmp).unwrap();
        Base {
            td,
            tmp,
            kids: Kids::default(),
        }
    }

    /// A live process whose program name is `name` (a link to /bin/sleep).
    fn named(&mut self, name: &str) -> u32 {
        let dir = self.td.root.join(format!("bin-{}", self.kids.kids.len()));
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join(name);
        std::os::unix::fs::symlink("/bin/sleep", &exe).unwrap();
        let pid = self.kids.spawn(&[&s(&exe), "60"]);
        std::thread::sleep(Duration::from_millis(300));
        pid
    }

    /// Real process facts for this test's children only.
    fn fixture_procs(&self) -> api::Procs {
        let pids: Vec<u32> = self.kids.kids.iter().map(|c| c.id()).collect();
        Box::new(move || {
            api::read::read_ps().map(|ps| {
                ps.into_iter()
                    .filter(|p| {
                        p["pid"]
                            .as_u64()
                            .is_some_and(|x| pids.contains(&(x as u32)))
                    })
                    .collect()
            })
        })
    }

    fn cfg(
        &self,
        rules: &[Value],
        cleanup: &[Value],
        forbidden: &[&str],
        protected: &[&Path],
    ) -> Value {
        json!({"rules": rules, "cleanup": cleanup, "forbidden_parts": forbidden,
               "protected_roots": protected.iter().map(|p| s(p)).collect::<Vec<_>>()})
    }

    fn run_full(
        &self,
        rules: &[Value],
        enabled: bool,
        procs: Option<api::Procs>,
        protected: &[&Path],
    ) -> RunOut {
        let st = base_settings(&[("deletes.lsof_timeout_s", json!(60))]);
        let cfg = self.cfg(rules, &[], &[".records", ".ssh"], protected);
        let t = s(&self.tmp);
        let lv = live();
        jobs::run_all(RunArgs {
            s: &st,
            cfg: &cfg,
            extra: &[("t", &t), ("user_tmp", &t)],
            data: &self.td.data,
            enabled,
            procs: procs.unwrap_or_else(|| Box::new(|| Some(vec![]))),
            live_spec: &lv,
            mid: "m1",
        })
    }

    fn run_rules(&self, rules: &[Value]) -> RunOut {
        self.run_full(rules, true, None, &[])
    }

    fn cleanup(&self, cleanup: &[Value]) -> Vec<Value> {
        let cfg = self.cfg(&[], cleanup, &[".records", ".ssh"], &[]);
        let t = s(&self.tmp);
        jobs::cleanup_list(
            &cfg,
            &[("t", &t), ("user_tmp", &t)],
            &self.td.data,
            now(),
            true,
        )
    }
}

/// {basename: (verb, guard)}; every line parses and matches the delete-line schema (the last line of a name wins, as a dict).
fn verbs(run: &RunOut) -> HashMap<OsString, (String, String)> {
    let mut out = HashMap::new();
    for l in &run.lines {
        let rec = mm_base::fs::parse_delete_line(l)
            .unwrap()
            .unwrap_or_else(|| panic!("not a delete line: {l}"));
        assert_eq!(
            api::alerts::schema_problems(&rec.to_value(), "delete-line"),
            Vec::<String>::new(),
            "{l}"
        );
        let base = Path::new(OsStr::from_bytes(&rec.path_bytes))
            .file_name()
            .map(OsStr::to_owned)
            .unwrap_or_default();
        out.insert(base, (rec.verb, rec.guard));
    }
    out
}

fn vg(v: &HashMap<OsString, (String, String)>, k: &str) -> (String, String) {
    v.get(OsStr::new(k))
        .cloned()
        .unwrap_or_else(|| panic!("no line for {k}: {v:?}"))
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

fn verb_of(line: &str) -> String {
    line.split(' ').nth(2).unwrap_or_default().to_string()
}

// ---------------------------------------------------------------------------------------------- T14Folders

// from tests/test_deletes.py: T14Folders.test_old_go_build_goes_young_and_marked_stay
#[test]
fn old_go_build_goes_young_and_marked_stay() {
    let b = Base::new("old_go_build_goes_young");
    let t = &b.tmp;
    make(&t.join("go-build111"));
    make_with(&t.join("go-build222"), &["a.o"], now() - 60.0);
    make_with(&t.join("go-build333"), &["a.o", ".keep"], old());
    make(&t.join("other-dir"));
    std::os::unix::fs::symlink(t.join("other-dir"), t.join("go-build-link")).unwrap();
    write(&t.join("go-build-file"), "x");
    age(&t.join("go-build-file"), old());
    let r = b.run_rules(&[folders_rule()]);
    let v = verbs(&r);
    assert_eq!(vg(&v, "go-build111").0, "DELETE");
    assert!(
        vg(&v, "go-build111")
            .1
            .contains("lsof=empty live_tools=none"),
        "{v:?}"
    );
    assert!(!t.join("go-build111").exists());
    assert!(
        !v.contains_key(OsStr::new("go-build222")),
        "a young item has no line of its own"
    );
    assert_eq!(
        vg(&v, "t"),
        pair("KEEP", "young: 1 entries changed within 360 min")
    );
    assert_eq!(vg(&v, "go-build333"), pair("KEEP", ".keep"));
    assert!(
        !v.contains_key(OsStr::new("go-build-link")),
        "dirs_only: a link is not a candidate"
    );
    assert!(!v.contains_key(OsStr::new("go-build-file")));
    for n in [
        "go-build222",
        "go-build333",
        "other-dir",
        "go-build-link",
        "go-build-file",
    ] {
        assert!(lexists(&t.join(n)), "{n}");
    }
    assert!(r.freed > 0);
    let line = r.lines.iter().find(|l| l.contains("go-build111")).unwrap();
    assert!(line.ends_with(" machine=m1 v=1"), "{line}");
    let after = line.split(" bytes=").nth(1).unwrap();
    let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
    assert!(
        !digits.is_empty() && after[digits.len()..].starts_with(' '),
        "{line}"
    );
}

// from tests/test_deletes.py: T14Folders.test_disabled_only_logs_would
#[test]
fn disabled_only_logs_would() {
    let b = Base::new("disabled_only_logs_would");
    make(&b.tmp.join("go-build111"));
    let r = b.run_full(&[folders_rule()], false, None, &[]);
    assert_eq!(vg(&verbs(&r), "go-build111").0, "WOULD-DELETE");
    assert!(b.tmp.join("go-build111").exists());
    assert!(r.would > 0);
}

// from tests/test_deletes.py: T14Folders.test_a_process_working_inside_keeps_it
#[test]
fn a_process_working_inside_keeps_it() {
    let mut b = Base::new("a_process_working_inside");
    let d = make(&b.tmp.join("go-build444"));
    let pid = b.kids.spawn_in(&["/bin/sleep", "60"], Some(&d));
    std::thread::sleep(Duration::from_millis(300));
    age(&d, old());
    let v = verbs(&b.run_rules(&[folders_rule()]));
    assert_eq!(vg(&v, "go-build444").0, "KEEP");
    assert!(
        vg(&v, "go-build444")
            .1
            .contains(&format!("lsof=pids {pid}")),
        "{v:?}"
    );
    assert!(d.exists());
}

// from tests/test_deletes.py: T14Folders.test_a_live_build_tool_keeps_it
#[test]
fn a_live_build_tool_keeps_it() {
    let mut b = Base::new("a_live_build_tool");
    make(&b.tmp.join("go-build555"));
    b.named("go");
    let procs = b.fixture_procs();
    let v = verbs(&b.run_full(&[folders_rule()], true, Some(procs), &[]));
    assert_eq!(vg(&v, "go-build555").0, "KEEP");
    assert!(vg(&v, "go-build555").1.contains("live_tools="), "{v:?}");
    assert!(vg(&v, "go-build555").1.contains(":go"), "{v:?}");
}

// from tests/test_deletes.py: T14Folders.test_a_held_unix_socket_keeps_it
// (the short socket folder is made in $TMPDIR, not /tmp: a socket path stays under 104 bytes)
#[test]
fn a_held_unix_socket_keeps_it() {
    let b = Base::new("a_held_unix_socket");
    let short = TempDir::short();
    let d = short.path.join("go-build666");
    fs::create_dir_all(&d).unwrap();
    let sock = d.join("s");
    assert!(s(&sock).len() < 104, "{}", sock.display());
    let _srv = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    age(&d, old());
    let rule = with(&folders_rule(), json!({"roots": [s(&short.path)]}));
    let v = verbs(&b.run_rules(&[rule]));
    let (verb, guard) = vg(&v, "go-build666");
    assert_eq!(verb, "KEEP", "{v:?}");
    let me = std::process::id();
    if cfg!(target_os = "macos") {
        assert!(
            guard.contains(&format!("unix socket of pid {me}")),
            "{guard}"
        );
    } else {
        // Linux lsof +D already names the socket's holder: the first lsof step keeps it
        let by_socket = guard.contains(&format!("unix socket of pid {me}"));
        let by_lsof = guard
            .strip_prefix("lsof=pids ")
            .is_some_and(|x| x.split(',').any(|p| p == me.to_string()));
        assert!(by_socket || by_lsof, "{guard}");
    }
    assert!(d.exists());
}

// from tests/test_deletes.py: T14Folders.test_forbidden_inside_and_protected_survive_with_deletes_on (T15)
#[test]
fn forbidden_inside_and_protected_survive_with_deletes_on() {
    let b = Base::new("forbidden_inside_and_protected");
    make(&b.tmp.join("go-build777").join(".records").join("x"));
    age(&b.tmp.join("go-build777"), old());
    let prot = b.td.root.join("prot");
    make(&prot.join("go-build888"));
    make(&prot.join(".ssh").join("go-build999"));
    let rules = [
        folders_rule(),
        with(&folders_rule(), json!({"id": "P", "roots": [s(&prot)]})),
        with(
            &folders_rule(),
            json!({"id": "Q", "roots": [s(&prot.join(".ssh"))]}),
        ),
    ];
    let v = verbs(&b.run_full(&rules, true, None, &[&prot]));
    assert_eq!(vg(&v, "go-build777").0, "KEEP");
    assert!(vg(&v, "go-build777").1.contains("protected"), "{v:?}");
    assert_eq!(
        vg(&v, "go-build888"),
        pair("KEEP", "forbidden path (protected)")
    );
    assert_eq!(
        vg(&v, "go-build999"),
        pair("KEEP", "forbidden path (protected)")
    );
    for p in [
        b.tmp.join("go-build777").join(".records").join("x"),
        prot.join("go-build888"),
        prot.join(".ssh").join("go-build999"),
    ] {
        assert!(p.exists(), "{}", p.display());
    }
}

// ---------------------------------------------------------------------------------------------- T14Other

// from tests/test_deletes.py: T14Other.test_own_files
#[test]
fn own_files() {
    let b = Base::new("own_files");
    let ev = b.td.data.join("evidence");
    make(&ev.join("01"));
    make_with(&ev.join("02"), &["a.o"], now());
    make(&ev.join("xx"));
    for n in ["metrics.csv.1", "metrics.csv"] {
        write(&b.td.data.join(n), "x");
        age(&b.td.data.join(n), old());
    }
    let r = b.run_rules(&[json!({"id": "S1", "type": "own_files", "files": ["metrics.csv.1"]})]);
    let v = verbs(&r);
    assert_eq!(vg(&v, "01").0, "DELETE");
    assert_eq!(vg(&v, "02").0, "KEEP");
    assert_eq!(vg(&v, "metrics.csv.1").0, "DELETE");
    assert!(!v.contains_key(OsStr::new("xx")));
    assert!(!v.contains_key(OsStr::new("metrics.csv")));
    assert!(b.td.data.join("metrics.csv").exists());
    assert!(ev.join("xx").exists());
}

/// `T14Other.cache`: a marked cache with one old entry of two old files and a young file, and a non-entry folder.
fn go_cache(tmp: &Path) -> PathBuf {
    let c = tmp.join("cache");
    fs::create_dir_all(&c).unwrap();
    write(
        &c.join("README"),
        "This directory holds cached Go build artifacts.\n",
    );
    make_with(&c.join("0a"), &["old-a", "old-b"], old());
    write(&c.join("0a").join("young"), "y");
    make_with(&c.join("zz"), &["not-an-entry"], old());
    c
}

fn s5(c: &Path) -> Value {
    json!({"id": "S5", "type": "cache_entries", "cache": s(c), "marker_file": "README", "marker_text": "Go build",
           "age_minutes": 2880, "no_live_tools": true})
}

// from tests/test_deletes.py: T14Other.test_cache_entries
#[test]
fn cache_entries() {
    let mut b = Base::new("cache_entries");
    let c = go_cache(&b.tmp);
    let rule = s5(&c);
    let r = b.run_rules(std::slice::from_ref(&rule));
    assert_eq!(names(&c.join("0a")), ["young"]);
    assert!(c.join("zz").join("not-an-entry").exists());
    assert!(r.lines[0].contains("entries=2"), "{:?}", r.lines);
    assert_eq!(verb_of(&r.lines[0]), "DELETE");
    make_with(&c.join("0b"), &["old-c"], old());
    b.named("go");
    let procs = b.fixture_procs();
    let r = b.run_full(std::slice::from_ref(&rule), true, Some(procs), &[]);
    assert_eq!(verb_of(&r.lines[0]), "KEEP");
    assert!(r.lines[0].contains("live_tools"), "{:?}", r.lines);
    assert!(c.join("0b").join("old-c").exists());
    let r = b.run_rules(&[with(&rule, json!({"marker_text": "something else"}))]);
    assert_eq!(
        r.lines,
        Vec::<String>::new(),
        "not the expected cache: nothing"
    );
}

// from tests/test_deletes.py: T14Other.test_app_folders
#[test]
fn app_folders() {
    let b = Base::new("app_folders");
    let base = b.tmp.join("App");
    make(&base.join("Derived").join("proj-1"));
    make_with(&base.join("Derived").join("proj-2"), &["a.o"], now());
    make_with(
        &base.join("iOS DeviceSupport").join("17.0"),
        &["a.o"],
        now() - 100.0 * DAY,
    );
    let rule = json!({"id": "S6", "type": "app_folders", "app": "AppX", "base": s(&base),
                      "while_closed": {"dir": "Derived", "age_minutes": 20160},
                      "any_time": {"dir_pattern": "* DeviceSupport", "age_minutes": 129600},
                      "command": ["/usr/bin/true"]});
    let app_open: api::Procs = Box::new(|| {
        Some(vec![
            json!({"pid": 9, "ppid": 1, "comm": "/Applications/AppX"}),
        ])
    });
    let v = verbs(&b.run_full(std::slice::from_ref(&rule), false, Some(app_open), &[]));
    assert_eq!(
        vg(&v, "Derived"),
        pair("KEEP", "AppX is running: left alone")
    );
    assert_eq!(vg(&v, "17.0").0, "WOULD-DELETE");
    let lines = b
        .run_full(std::slice::from_ref(&rule), false, None, &[])
        .lines;
    assert!(
        lines.iter().any(|l| l.contains(" WOULD-RUN rule=S6 ")),
        "{lines:?}"
    );
    let r = b.run_rules(std::slice::from_ref(&rule));
    let v = verbs(&r);
    assert_eq!(
        (vg(&v, "proj-1").0, vg(&v, "17.0").0),
        ("DELETE".into(), "DELETE".into())
    );
    assert_eq!(
        vg(&v, "Derived"),
        pair("KEEP", "young: 1 entries changed within 20160 min")
    );
    let quoted = format!(
        "path=\"{}\"",
        s(&base.join("iOS DeviceSupport").join("17.0"))
    );
    assert!(
        r.lines.join("\n").contains(&quoted),
        "a path with a space is quoted: {:?}",
        r.lines
    );
    let ran: Vec<&String> = r
        .lines
        .iter()
        .filter(|l| l.contains(" RAN rule=S6 "))
        .collect();
    assert_eq!(ran.len(), 1, "{:?}", r.lines);
    assert!(ran[0].contains("rc=0"), "{}", ran[0]);
}

// from tests/test_deletes.py: T14Other.test_command_per_dir
#[test]
fn command_per_dir() {
    let b = Base::new("command_per_dir");
    let d1 = make(&b.tmp.join("c1"));
    let d2 = make(&b.tmp.join("c2"));
    let tool = script(
        &b.td.root.join("prune.sh"),
        "#!/bin/sh\ncase \"$2\" in *c2) echo \"lock held by another process (timeout $LOCK_T s)\"; exit 2;; esac\n\
         echo \"removed 3 entries\"\n",
    );
    let rule = json!({"id": "S7", "type": "command_per_dir", "dirs": [s(&d1), s(&d2), s(&b.tmp.join("none"))],
                      "argv": [s(&tool), "--dir", "{dir}"], "env": {"LOCK_T": "10"}});
    let off = b
        .run_full(std::slice::from_ref(&rule), false, None, &[])
        .lines;
    assert_eq!(
        off.iter().map(|l| verb_of(l)).collect::<Vec<_>>(),
        ["WOULD-RUN", "WOULD-RUN"]
    );
    let lines = b.run_rules(std::slice::from_ref(&rule)).lines;
    assert!(lines[0].contains("RAN rule=S7"), "{lines:?}");
    assert!(lines[0].contains("removed 3 entries"), "{lines:?}");
    assert!(lines[1].contains("KEEP rule=S7"), "{lines:?}");
    assert!(
        lines[1].contains(
            "skipped, in use or failed (rc=2): lock held by another process (timeout 10 s)"
        ),
        "{lines:?}"
    );
}

fn git_in(cwd: &Path, args: &[&str]) {
    let out = std::process::Command::new("/usr/bin/git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .envs([
            ("GIT_AUTHOR_NAME", "t"),
            ("GIT_AUTHOR_EMAIL", "t@example.com"),
            ("GIT_COMMITTER_NAME", "t"),
            ("GIT_COMMITTER_EMAIL", "t@example.com"),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn git_repo(repo: &Path) {
    fs::create_dir_all(repo).unwrap();
    git_in(repo, &["init", "-q", "-b", "main"]);
    write(&repo.join("f"), "1");
    git_in(repo, &["add", "f"]);
    git_in(repo, &["commit", "-q", "-m", "one"]);
}

fn items_by(items: &[Value], key: impl Fn(&Value) -> String) -> HashMap<(String, String), &Value> {
    items
        .iter()
        .map(|i| {
            (
                (i["rule"].as_str().unwrap().to_string(), key(i)),
                &i["command"],
            )
        })
        .collect()
}

fn base_of(i: &Value) -> String {
    Path::new(i["path"].as_str().unwrap())
        .file_name()
        .map(|x| x.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn k(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

// from tests/test_deletes.py: T14Other.test_cleanup_list_lists_and_deletes_nothing
#[test]
fn cleanup_list_lists_and_deletes_nothing() {
    let b = Base::new("cleanup_list_lists");
    let repo = b.td.root.join("repo");
    git_repo(&repo);
    let wt = b.td.root.join("wts");
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            &s(&wt.join("done")),
            "-b",
            "scratch-1",
        ],
    );
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            &s(&wt.join("dirty")),
            "-b",
            "work-2",
        ],
    );
    write(&wt.join("dirty").join("new"), "unique");
    make(&b.tmp.join("old-scratch"));
    make_with(&b.tmp.join("new-scratch"), &["a.o"], now());
    let items = b.cleanup(&[
        json!({"id": "R1", "type": "git_worktrees", "repo": s(&repo), "roots": [s(&wt)], "merged_into": "main"}),
        json!({"id": "R2", "type": "git_branches", "repo": s(&repo), "patterns": ["scratch-*"]}),
        json!({"id": "R3", "type": "stale_children", "root": s(&b.tmp), "age_minutes": 4320}),
    ]);
    let got = items_by(&items, base_of);
    let done = s(&wt.join("done"));
    let r = s(&repo);
    assert_eq!(
        got[&k("R1", "done")],
        &json!(jobs::shell_command(&[
            "git", "-C", &r, "worktree", "remove", &done
        ]))
    );
    assert!(
        !got.contains_key(&k("R1", "dirty")),
        "unique uncommitted work is never listed"
    );
    assert_eq!(
        got[&k("R2", "scratch-1")],
        &json!(jobs::shell_command(&[
            "git",
            "-C",
            &r,
            "branch",
            "-D",
            "scratch-1"
        ]))
    );
    assert!(got.contains_key(&k("R3", "old-scratch")), "{items:?}");
    assert!(!got.contains_key(&k("R3", "new-scratch")));
    for p in [
        wt.join("done"),
        wt.join("dirty").join("new"),
        b.tmp.join("old-scratch"),
    ] {
        assert!(p.exists(), "{}", p.display());
    }
}

// from tests/test_deletes.py: T14Other.test_printed_commands_keep_each_path_one_word
#[test]
fn printed_commands_keep_each_path_one_word() {
    let b = Base::new("printed_commands_one_word");
    let odd = "a b;c $(touch PWNED)";
    let repo = b.td.root.join(format!("repo {odd}"));
    git_repo(&repo);
    let wt = b.td.root.join(format!("wts {odd}"));
    let done = wt.join(format!("done {odd}"));
    git_in(
        &repo,
        &["worktree", "add", "-q", &s(&done), "-b", "scratch-a;b$(c)"],
    );
    fs::create_dir_all(done.join("cache dir;x")).unwrap();
    let stale = make(&b.tmp.join(format!("old {odd}")));
    let listed = make(&b.tmp.join(format!("listed {odd}")));
    let items = b.cleanup(&[
        json!({"id": "R1", "type": "git_worktrees", "repo": s(&repo), "roots": [s(&wt)], "merged_into": "main",
               "inner_caches": ["cache dir;x"]}),
        json!({"id": "R2", "type": "git_branches", "repo": s(&repo), "patterns": ["scratch-*"]}),
        json!({"id": "R3", "type": "stale_children", "root": s(&b.tmp), "age_minutes": 4320,
               "patterns": ["old *"]}),
        json!({"id": "R4", "type": "paths", "paths": [s(&listed)]}),
    ]);
    let (r, d, inner) = (s(&repo), s(&done), s(&done.join("cache dir;x")));
    let want: Vec<((String, String), Vec<String>)> = vec![
        (
            k("R1", &d),
            vec![
                "git".into(),
                "-C".into(),
                r.clone(),
                "worktree".into(),
                "remove".into(),
                d.clone(),
            ],
        ),
        (
            k("R1", &inner),
            vec!["rm".into(), "-rf".into(), inner.clone()],
        ),
        (
            k("R2", "scratch-a;b$(c)"),
            vec![
                "git".into(),
                "-C".into(),
                r.clone(),
                "branch".into(),
                "-D".into(),
                "scratch-a;b$(c)".into(),
            ],
        ),
        (
            k("R3", &s(&stale)),
            vec!["rm".into(), "-rf".into(), s(&stale)],
        ),
        (
            k("R4", &s(&listed)),
            vec!["rm".into(), "-rf".into(), s(&listed)],
        ),
    ];
    let got = items_by(&items, |i| i["path"].as_str().unwrap().to_string());
    let mut gk: Vec<_> = got.keys().cloned().collect();
    gk.sort();
    let mut wk: Vec<_> = want.iter().map(|(k, _)| k.clone()).collect();
    wk.sort();
    assert_eq!(gk, wk);
    for (key, argv) in &want {
        let cmd = got[key].as_str().unwrap();
        assert_eq!(&shlex_split(cmd), argv, "{cmd}");
    }
    // The shell itself reads the same words (printf only: nothing runs and nothing is deleted).
    for (key, argv) in &want {
        let cmd = got[key].as_str().unwrap();
        let rest = cmd.split_once(' ').unwrap().1;
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("printf '%s\\n' {rest}"))
            .current_dir(&b.tmp)
            .output()
            .unwrap();
        let lines: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(String::from)
            .collect();
        assert_eq!(&lines, &argv[1..], "{cmd}");
    }
    assert!(!b.tmp.join("PWNED").exists());
    for p in [&done, &stale, &listed] {
        assert!(p.exists(), "{}", p.display());
    }
}

// from tests/test_deletes.py: T14Other.test_shell_command_quotes_each_word
#[test]
fn shell_command_quotes_each_word() {
    assert_eq!(
        jobs::shell_command(&["rm", "-rf", "/x/a b;c"]),
        "rm -rf '/x/a b;c'"
    );
    assert_eq!(
        jobs::shell_command(&["rm", "-rf", "/x/it's"]),
        "rm -rf '/x/it'\"'\"'s'"
    );
    assert_eq!(
        jobs::shell_command(&["git", "-C", "/plain/path", "branch", "-D", "b-1"]),
        "git -C /plain/path branch -D b-1"
    );
}

// ---------------------------------------------------------------------------------------------- T14Trim

struct Trim {
    b: Base,
    q: PathBuf,
    c: PathBuf,
    log: PathBuf,
    live_name: String,
}

impl Trim {
    fn new(name: &str) -> Trim {
        let b = Base::new(name);
        let q = b.td.queue_dir(3);
        let c = go_cache(&b.tmp);
        let log = b.td.data.join("deletes.log");
        // Only this test's process can block its fixture cache. Keep the name within Linux ps's 15-byte limit.
        let root = s(&b.td.root);
        let tail: String = root
            .chars()
            .rev()
            .take(8)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let live_name = format!("mmtrim-{tail}");
        Trim {
            b,
            q,
            c,
            log,
            live_name,
        }
    }

    fn live(&self) -> Value {
        json!({"names": [self.live_name], "suffixes": [], "path_regexes": []})
    }

    fn trim(&self) -> (i32, String) {
        let prof = self.b.td.profile();
        jobs::cachetrim_via_queue(
            std::path::Path::new(env!("CARGO_BIN_EXE_mm-t4-cachetrim")),
            &prof["queue"],
            &self.c,
            "360",
            "1",
            "0.2",
            &self.log,
            &self.live(),
            "m1",
            "README",
            "Go build",
        )
    }
}

// from tests/test_deletes.py: T14Trim.test_trim_through_the_queue
#[test]
fn trim_through_the_queue() {
    let mut t = Trim::new("trim_through_the_queue");
    t.b.named("go"); // unrelated builds must not affect this fixture's configured guard
    let (rc, out) = t.trim();
    assert_eq!(rc, 0, "{out}");
    assert_eq!(out.trim(), "trimmed entries=2 bytes=8192");
    assert_eq!(names(&t.c.join("0a")), ["young"]);
    let text = read(&t.log);
    let line = text.lines().last().unwrap();
    assert!(
        line.contains(&format!("DELETE rule=trim path={} bytes=8192", s(&t.c))),
        "{line}"
    );
    assert!(line.contains("entries=2"), "{line}");
    assert!(line.ends_with("machine=m1 v=1"), "{line}");
    assert!(
        read(&t.q.join("history.log")).contains("\tX\t"),
        "the trim ran as an exclusive queue call"
    );
}

// from tests/test_deletes.py: T14Trim.test_live_tool_refuses_the_trim
#[test]
fn live_tool_refuses_the_trim() {
    let mut t = Trim::new("live_tool_refuses_the_trim");
    let name = t.live_name.clone();
    t.b.named(&name);
    let (rc, out) = t.trim();
    assert_eq!(rc, 3, "{out}");
    assert!(out.starts_with("refused live_tools="), "{out}");
    assert!(out.contains(&format!(":{name}")), "{out}");
    assert_eq!(names(&t.c.join("0a")), ["old-a", "old-b", "young"]);
    assert!(read(&t.log).contains("KEEP rule=trim"));
}

// from tests/test_deletes.py: T14Trim.test_wrong_cache_refused
#[test]
fn wrong_cache_refused() {
    let t = Trim::new("wrong_cache_refused");
    fs::remove_file(t.c.join("README")).unwrap();
    let (rc, out) = t.trim();
    assert_eq!(rc, 2, "{out}");
    assert!(out.starts_with("E_NOT_CACHE"), "{out}");
}

// from tests/test_deletes.py: T14Trim.test_supervisor_trim_waits_for_a_drained_queue
#[test]
fn supervisor_trim_waits_for_a_drained_queue() {
    use api::sup::{Trim as SupTrim, TrimStep};
    let t = Trim::new("supervisor_trim_waits");
    let st = base_settings(&[("trim.drained_minutes", json!(2))]);
    let prof = t.b.td.profile();
    let mut trim_cfg = prof["trim"].clone();
    trim_cfg["cache"] = json!(s(&t.c));
    let mut tr = SupTrim::new(&prof["queue"], &trim_cfg, &t.live(), "m1");
    let t0 = now();
    let step = |tr: &mut SupTrim,
                at: f64,
                drained: bool,
                actions: bool,
                ev: &mut Vec<String>|
     -> TrimStep {
        // tr.step(now, s, deletes_on, drained, actions, events, log)
        tr.step(at, &st, true, drained, actions, ev, &t.log)
    };
    let mut ev = Vec::new();
    for i in 0..10 {
        // a waiting call: never drained, so no trim however long (the Python passes drained=False, actions=True)
        step(&mut tr, t0 + f64::from(i) * 60.0, false, true, &mut ev);
    }
    assert!(tr.state().get("running").is_none());
    let r = step(&mut tr, t0 + 3700.0, false, true, &mut ev);
    assert!(r.needed_min.unwrap_or(0.0) >= 60.0, "{r:?}");
    step(&mut tr, t0 + 3800.0, true, false, &mut ev);
    step(&mut tr, t0 + 3800.0 + 121.0, true, false, &mut ev);
    assert!(tr.state().get("running").is_none(), "actions off: no trim");
    assert!(read(&t.log).contains("WOULD-TRIM"));
    step(&mut tr, t0 + 3800.0 + 122.0, true, true, &mut ev);
    assert!(tr.state().get("running").is_some());
    let mut events = Vec::new();
    let mut phases = Vec::new();
    for _ in 0..200 {
        let ph = tr
            .state()
            .get("running")
            .map(|r| r["phase"].as_str().unwrap_or("").to_string());
        phases.push(ph);
        step(&mut tr, now(), true, true, &mut events);
        if tr.state().get("running").is_none() && tr.state().get("warm_rc").is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(events, ["trim"]);
    assert_eq!(tr.state()["event"][0], json!("TRIM_DONE"));
    assert!(
        phases.iter().any(|p| p.as_deref() == Some("warm")),
        "the warm-up ran after the trim"
    );
    assert_eq!(tr.state()["warm_rc"], json!(0));
    let hist = read(&t.q.join("history.log"));
    let modes: Vec<&str> = hist
        .lines()
        .map(|h| h.split('\t').nth(2).unwrap_or(""))
        .collect();
    assert_eq!(modes, ["X", "S"], "the trim exclusive, the warm-up shared");
    assert_eq!(names(&t.c.join("0a")), ["young"]);
}

// ---------------------------------------------------------------------------------------------- ObserveDeletesNothing

// from tests/test_deletes.py: ObserveDeletesNothing.test_supervisor_in_observe_mode_deletes_nothing
#[test]
fn supervisor_in_observe_mode_deletes_nothing() {
    let b = Base::new("observe_deletes_nothing");
    b.td.write_settings(&[
        ("deletes.enabled", json!(true)),
        ("mode.observe", json!(true)),
    ]);
    let st = b.td.s();
    let t = s(&b.tmp);
    let cfg = b.cfg(&[folders_rule()], &[], &[".records", ".ssh"], &[]);
    let extra = [("t", t.as_str()), ("user_tmp", t.as_str())];
    // deletes_job(s, now, enabled=False, ctx, with_list=True, live_spec, mid), as the Python test calls it
    let res = api::sup::deletes_job(
        &st,
        now(),
        false,
        &cfg,
        &extra,
        &b.td.data,
        true,
        &live(),
        "m1",
    );
    assert_eq!(
        (res["enabled"].clone(), res["freed_bytes"].clone()),
        (json!(false), json!(0))
    );
}

#[path = "support/r7_raw_line.rs"]
mod raw_line;

#[test]
fn d2_quoted_raw_path_maps_back() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let raw = b"fixture/na me\xff";
    let run = raw_line::one_line(Path::new(OsStr::from_bytes(raw)));
    let line = &run.lines[0];
    assert!(line.split_once(" path=").unwrap().1.starts_with('"'));
    let record = mm_base::fs::parse_delete_line(line).unwrap().unwrap();
    assert_eq!(record.path_bytes.as_slice(), raw);
    let keyed = verbs(&run);
    assert_eq!(keyed.len(), 1);
    let (key, value) = keyed.iter().next().unwrap();
    assert_eq!(value, &pair("KEEP", "fixture"));
    let basename: &OsStr = key.as_ref();
    assert_eq!(basename.as_bytes(), b"na me\xff");
}

#[test]
fn d2_bare_control_keeps_escape_text() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let path = Path::new(OsStr::from_bytes(b"fixture/name\xff"));
    let run = raw_line::one_line(path);
    let line = &run.lines[0];
    assert!(!line.split_once(" path=").unwrap().1.starts_with('"'));
    let record = mm_base::fs::parse_delete_line(line).unwrap().unwrap();
    assert_eq!(record.path_bytes.as_slice(), b"fixture/name\\udcff");
    let keyed = verbs(&run);
    assert_eq!(keyed.len(), 1);
    let basename: &OsStr = keyed.keys().next().unwrap().as_ref();
    assert_eq!(basename.as_bytes(), b"name\\udcff");
}
