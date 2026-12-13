// SPDX-License-Identifier: Apache-2.0
//! The shared parts of tests/test_sandbox_holds*.py: `Base` (a real-path scratch folder `t`, links only into it),
//! `Repo` (a main repository with worktrees made by git), the cache fixtures, and `Rule47Pause` / `PauseBase` (queue
//! calls of this test's own, a supervisor ticking at a critical RED).

use crate::api::{self, RunArgs, RunOut, jobs, supervisor};
use crate::*;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The Python of the fixture scripts (the queue launcher is a Python script).
pub const PYTHON: &str = "python3";

pub fn live() -> Value {
    json!({"names": ["go"], "suffixes": [".test"], "path_regexes": []})
}

/// `tsh.Base`: a TempData, a real-path folder `t`, and the links the test made (removed by path before the folder).
#[derive(Debug)]
pub struct Base {
    pub td: TempData,
    pub t: PathBuf,
    pub links: Vec<PathBuf>,
    pub kids: Kids,
}

impl Base {
    pub fn new(name: &str) -> Base {
        let td = TempData::new(name);
        let t = td.root.join("t");
        fs::create_dir_all(&t).unwrap();
        let t = real(&t);
        Base {
            td,
            t,
            links: Vec::new(),
            kids: Kids::default(),
        }
    }

    /// A link at `path` to `target` (both inside this test's folder).
    pub fn link(&mut self, target: &Path, path: &Path) -> PathBuf {
        let rt = real(target);
        assert!(
            rt.starts_with(&self.t),
            "links point only into the test folder: {}",
            rt.display()
        );
        if let Some(d) = path.parent() {
            fs::create_dir_all(d).unwrap();
        }
        std::os::unix::fs::symlink(target, path).unwrap();
        self.links.push(path.to_path_buf());
        path.to_path_buf()
    }

    pub fn cfg(&self, rules: &[Value], cleanup: &[Value]) -> Value {
        json!({"rules": rules, "cleanup": cleanup, "forbidden_parts": [".records", ".ssh"], "protected_roots": []})
    }

    pub fn run_rules_with(
        &self,
        rules: &[Value],
        enabled: bool,
        procs: Option<api::Procs>,
    ) -> RunOut {
        let st = base_settings(&[("deletes.lsof_timeout_s", json!(60))]);
        let cfg = self.cfg(rules, &[]);
        let t = s(&self.t);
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

    pub fn run_rules(&self, rules: &[Value]) -> RunOut {
        self.run_rules_with(rules, true, None)
    }

    pub fn listing(&self, cleanup: &[Value]) -> Vec<Value> {
        let cfg = self.cfg(&[], cleanup);
        let t = s(&self.t);
        jobs::cleanup_list(
            &cfg,
            &[("t", &t), ("user_tmp", &t)],
            &self.td.data,
            now(),
            false,
        )
    }
}

impl Drop for Base {
    fn drop(&mut self) {
        for p in self.links.iter().rev() {
            if p.is_symlink() {
                let _ = fs::remove_file(p);
            }
        }
    }
}

/// `lines_for(run, path)`: (verb, guard) of every delete-log line that names `path`.
pub fn lines_for(run: &RunOut, path: &Path) -> Vec<(String, String)> {
    let want = path.as_os_str().as_bytes();
    let mut out = Vec::new();
    for l in &run.lines {
        let rec = mm_base::fs::parse_delete_line(l)
            .unwrap()
            .unwrap_or_else(|| panic!("not a delete line: {l}"));
        if rec.path_bytes.as_slice() == want {
            out.push((rec.verb, rec.guard));
        }
    }
    out
}

/// `removes(items)`: the paths a printed command would remove (`git ... worktree remove P` or `rm -rf P`).
pub fn removes(items: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for i in items {
        let Some(cmd) = i
            .get("command")
            .and_then(Value::as_str)
            .filter(|c| !c.is_empty())
        else {
            continue;
        };
        let w = shlex_split(cmd);
        let is_rm = w.len() >= 2 && w[0] == "rm" && w[1] == "-rf";
        let is_wt = w.iter().any(|x| x == "worktree") && w.iter().any(|x| x == "remove");
        if is_rm || is_wt {
            out.push(w.last().cloned().unwrap_or_default());
        }
    }
    out
}

pub fn has(v: &[String], p: &Path) -> bool {
    v.iter().any(|x| x == &s(p))
}

/// `assert_keep_item` (C-1, C-8): one item for `path`, a KEEP (a value "KEEP" or a text that starts with it), with
/// its reason in `why`, and no command.
pub fn assert_keep_item(items: &[Value], path: &Path) {
    let want = s(path);
    let mine: Vec<&Value> = items
        .iter()
        .filter(|i| i.get("path").and_then(Value::as_str) == Some(&want))
        .collect();
    assert_eq!(mine.len(), 1, "one KEEP item for {want}: {mine:?}");
    let item = mine[0];
    let cmd = item.get("command");
    assert!(
        cmd.is_none_or(|c| c.is_null() || c.as_str() == Some("")),
        "a skipped path has no command: {item}"
    );
    assert!(
        item.as_object()
            .unwrap()
            .values()
            .any(|v| v.as_str().is_some_and(|x| x.starts_with("KEEP"))),
        "a KEEP item: {item}"
    );
    assert!(
        item.get("why")
            .and_then(Value::as_str)
            .is_some_and(|w| !w.is_empty()),
        "the KEEP item names the reason: {item}"
    );
}

// ------------------------------------------------------------------------------------------------ Repo (rule 46)

pub fn git_out(cwd: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// `Repo`: a main repository with one commit, worktrees under `wts/`, and a hook script that records a run.
#[derive(Debug)]
pub struct Repo {
    pub b: Base,
    pub repo: PathBuf,
    pub wts: PathBuf,
    pub mark: PathBuf,
    pub hook: PathBuf,
}

impl Repo {
    pub fn new(name: &str) -> Repo {
        let b = Base::new(name);
        let repo = b.t.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git_out(&repo, &["init", "-q", "-b", "main"]);
        write(&repo.join("f"), "1");
        git_out(&repo, &["add", "f"]);
        git_out(&repo, &["commit", "-q", "-m", "one"]);
        let wts = b.t.join("wts");
        let mark = b.t.join("HOOK-RAN");
        let hook = script(
            &b.t.join("hook.sh"),
            &format!("#!/bin/sh\necho ran >> '{}'\nexit 1\n", s(&mark)),
        );
        Repo {
            b,
            repo,
            wts,
            mark,
            hook,
        }
    }

    pub fn git(&self, args: &[&str]) -> String {
        git_out(&self.repo, args)
    }

    pub fn tree(&self, name: &str) -> PathBuf {
        let p = self.wts.join(name);
        self.git(&["worktree", "add", "-q", &s(&p), "-b", &format!("br-{name}")]);
        p
    }

    pub fn gitdir_text(&self, tree: &Path) -> String {
        read(&tree.join(".git"))
    }

    /// An agent-made git folder: a copy of the main repository's, whose config runs the hook as fsmonitor.
    pub fn evil_gitdir(&self, name: &str) -> PathBuf {
        let d = self.b.t.join(name);
        copy_tree(&self.repo.join(".git"), &d);
        let cfg = d.join("config");
        let text = read(&cfg) + &format!("[core]\n\tfsmonitor = {}\n", s(&self.hook));
        fs::write(&cfg, text).unwrap();
        d
    }

    pub fn rule(&self, over: Value) -> Value {
        let mut r = json!({"id": "R1", "type": "git_worktrees", "repo": s(&self.repo), "roots": [s(&self.wts)],
                           "merged_into": "main"});
        for (k, v) in over.as_object().unwrap() {
            r[k] = v.clone();
        }
        r
    }

    pub fn listing(&self, rules: &[Value]) -> Vec<Value> {
        if rules.is_empty() {
            self.b.listing(&[self.rule(json!({}))])
        } else {
            self.b.listing(rules)
        }
    }

    pub fn assert_hook_never_ran(&self) {
        assert!(
            !self.mark.exists(),
            "a git hook or fsmonitor from a planted config ran"
        );
    }
}

/// `shutil.copytree(src, dst, symlinks=True)`.
pub fn copy_tree(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for e in fs::read_dir(src).unwrap().flatten() {
        let ft = e.file_type().unwrap();
        let to = dst.join(e.file_name());
        if ft.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(e.path()).unwrap(), &to).unwrap();
        } else if ft.is_dir() {
            copy_tree(&e.path(), &to);
        } else {
            fs::copy(e.path(), &to).unwrap();
        }
    }
}

// ------------------------------------------------------------------------------------------------ caches (rule 48)

/// `cache_at(path)`: a content-addressed cache with its marker, one old entry folder with two old files.
pub fn cache_at(path: &Path) -> PathBuf {
    fs::create_dir_all(path).unwrap();
    write(
        &path.join("README"),
        "This directory holds cached Go build artifacts.\n",
    );
    make_with(&path.join("0a"), &["old-a", "old-b"], old());
    path.to_path_buf()
}

/// `rule_s5(cache)` of test_sandbox_holds.py (no_live_tools true).
pub fn rule_s5(cache: &Path) -> Value {
    json!({"id": "S5", "type": "cache_entries", "cache": s(cache), "marker_file": "README", "marker_text": "Go build",
           "age_minutes": 60, "no_live_tools": true})
}

/// `cache_rule(rid, cache)` of test_sandbox_holds_r1.py (no_live_tools false).
pub fn cache_rule(rid: &str, cache: &Path) -> Value {
    json!({"id": rid, "type": "cache_entries", "cache": s(cache), "marker_file": "README", "marker_text": "Go build",
           "age_minutes": 60, "no_live_tools": false})
}

/// The `[[deletes.rules]]` TOML of each rule, as the Python writes it (`key = json.dumps(value)`).
pub fn rules_toml(rules: &[Value]) -> String {
    let mut out = String::new();
    for r in rules {
        out.push_str("\n[[deletes.rules]]\n");
        let lines: Vec<String> = r
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| format!("{k} = {v}"))
            .collect();
        out.push_str(&lines.join("\n"));
        out.push('\n');
    }
    out
}

// ------------------------------------------------------------------------------------------------ the pause (rule 47)

/// `CRITICAL = sampler_of(free_pct=70, pressure=4)`: RED with a critical reason, the pause's trigger.
pub fn critical() -> supervisor::Sampler {
    Box::new(|t| sample_of(&[("free_pct", json!(70)), ("pressure", json!(4))], t))
}

/// `sampler_of()`.
pub fn calm() -> supervisor::Sampler {
    Box::new(|t| sample_of(&[], t))
}

/// `HOLDER` of test_sandbox_holds.py: holds the slot (a+, exclusive flock) with its label ("SELF" = its pid).
pub const HOLDER: &str = r#"
import fcntl, os, sys, time
f = open(sys.argv[1], "a+")
fcntl.flock(f, fcntl.LOCK_EX)
f.seek(0); f.truncate(); f.write(sys.argv[2].replace("SELF", str(os.getpid())) + "\n"); f.flush()
time.sleep(300)
"#;

/// `OPENER`: has the slot open r+ and writes its label, without a lock.
pub const OPENER: &str = r#"
import os, sys, time
f = open(sys.argv[1], "r+")
f.seek(0); f.truncate(); f.write(sys.argv[2].replace("SELF", str(os.getpid())) + "\n"); f.flush()
time.sleep(300)
"#;

/// The slot file is held by an exclusive flock (`mmread.flock_held(path)[0]`), checked without the code under test:
/// a shared-lock try from a child that reports `held` or `free`.
pub fn flock_held(slot: &Path) -> bool {
    let out = std::process::Command::new(PYTHON)
        .args([
            "-I",
            "-c",
            "import fcntl,sys\ntry:\n f=open(sys.argv[1],'r')\nexcept OSError:\n print('free');sys.exit()\n\
             try:\n fcntl.flock(f,fcntl.LOCK_SH|fcntl.LOCK_NB);print('free')\nexcept OSError:\n print('held')",
        ])
        .arg(slot)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim() == "held"
}

/// The pids of `root` and all its descendants now (`mmread.descendants`), from `ps -A -o pid=,ppid=`.
pub fn descendants(root: u32) -> Vec<u32> {
    let out = std::process::Command::new("/bin/ps")
        .args(["-A", "-o", "pid=,ppid="])
        .output()
        .unwrap();
    let rows: Vec<(u32, u32)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            Some((w.next()?.parse().ok()?, w.next()?.parse().ok()?))
        })
        .collect();
    let mut out = vec![root];
    let mut i = 0;
    while i < out.len() {
        let p = out[i];
        for (pid, ppid) in &rows {
            if *ppid == p && !out.contains(pid) {
                out.push(*pid);
            }
        }
        i += 1;
    }
    out
}

/// `Rule47Pause` / `PauseBase`: the fixture queue (5 slots), act mode with the pause on, the processes this test started.
#[derive(Debug)]
pub struct Pause {
    pub b: Base,
    pub q: PathBuf,
    pub slot: PathBuf,
}

impl Pause {
    pub fn new(name: &str) -> Pause {
        let b = Base::new(name);
        let q = b.td.queue_dir(5);
        let slot = q.join(".slot.1");
        b.td.write_settings(&[
            ("mode.observe", json!(false)),
            ("pause_newest_call.enabled", json!(true)),
        ]);
        Pause { b, q, slot }
    }

    pub fn start(&mut self, argv: &[&str]) -> u32 {
        self.b.kids.spawn(argv)
    }

    /// The pids this test started and all their descendants, now.
    pub fn mine(&self) -> Vec<u32> {
        let mut out = Vec::new();
        for c in &self.b.kids.kids {
            for p in descendants(c.id()) {
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
        out
    }

    pub fn label(&self) -> String {
        read(&self.slot)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_string()
    }

    /// A real queue call: the configured launcher of the configured queue folder runs a sleep.
    pub fn launcher(&mut self) -> u32 {
        let l = s(&self.q.join("launcher.py"));
        let p = self.start(&[PYTHON, "-I", &l, "--", "/bin/sleep", "300"]);
        let slot = self.slot.clone();
        wait_until(
            || flock_held(&slot) && self.label().starts_with(&format!("S {p} ")),
            Duration::from_secs(10),
            "the launcher to hold its slot",
        );
        wait_until(
            || self.mine().len() >= 2,
            Duration::from_secs(10),
            "the launcher's child",
        );
        p
    }

    pub fn victim(&mut self) -> u32 {
        self.start(&["/bin/sleep", "300"])
    }

    /// A process that is not the configured launcher, holding the slot with the label it writes.
    pub fn holder(&mut self, label: &str, script_path: Option<&Path>, extra: &[&str]) -> u32 {
        let slot = s(&self.slot);
        let mut argv: Vec<String> = vec![PYTHON.into(), "-I".into()];
        if let Some(sp) = script_path {
            write(sp, HOLDER);
            argv.push(s(sp));
        } else {
            argv.push("-c".into());
            argv.push(HOLDER.into());
        }
        argv.push(slot);
        argv.push(label.into());
        argv.extend(extra.iter().map(|x| x.to_string()));
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let p = self.start(&refs);
        let want = label.replace("SELF", &p.to_string());
        let slotp = self.slot.clone();
        wait_until(
            || flock_held(&slotp) && self.label() == want,
            Duration::from_secs(10),
            "the holder to hold the slot",
        );
        p
    }

    pub fn rewrite_label(&self, text: &str) {
        fs::write(&self.slot, format!("{text}\n")).unwrap();
    }

    /// `tick_red(n)`: supervisor ticks at a critical RED in act mode, 10 s apart.
    pub fn tick_red(&self, n: usize) -> supervisor::Supervisor {
        let clock = std::sync::Arc::new(std::sync::Mutex::new(now()));
        let c2 = clock.clone();
        let mut sup = supervisor::Supervisor::new(
            &self.b.td.profile(),
            supervisor::Opts {
                clock: Some(Box::new(move || *c2.lock().unwrap())),
                sampler: Some(critical()),
                ..Default::default()
            },
        );
        for _ in 0..n {
            sup.tick();
            *clock.lock().unwrap() += 10.0;
        }
        sup
    }

    /// C-6: an ATTENTION alert PAUSE_REFUSED names the slot file and each pid it did not pause.
    pub fn assert_alerted_about(&self, pids: &[u32]) {
        let got: Vec<Value> = self
            .b
            .td
            .alert_records()
            .into_iter()
            .filter(|a| a["name"] == "PAUSE_REFUSED")
            .collect();
        assert!(!got.is_empty(), "a PAUSE_REFUSED alert");
        assert!(got.iter().all(|a| a["level"] == "ATTENTION"), "{got:?}");
        let text: Vec<&str> = got.iter().filter_map(|a| a["text"].as_str()).collect();
        let text = text.join("\n");
        assert!(
            text.contains(".slot.1"),
            "the alert names the slot file: {text}"
        );
        for pid in pids {
            assert!(
                text.contains(&pid.to_string()),
                "the alert names pid {pid}: {text}"
            );
        }
    }

    pub fn assert_no_refusal(&self) {
        let got: Vec<Value> = self
            .b
            .td
            .alert_records()
            .into_iter()
            .filter(|a| a["name"] == "PAUSE_REFUSED")
            .collect();
        assert!(
            got.is_empty(),
            "no other process had the slot file open: {got:?}"
        );
    }

    pub fn assert_nothing_paused(&self, pids: &[u32]) {
        for p in pids {
            assert!(!stopped(*p), "pid {p} was paused");
        }
        assert!(
            jobs::read_paused().is_empty(),
            "nothing is recorded as paused"
        );
    }
}

impl Drop for Pause {
    /// tearDown: every descendant of a process this test started gets SIGCONT, then SIGKILL (a launcher's command
    /// outlives a killed launcher otherwise).
    fn drop(&mut self) {
        for pid in self.mine() {
            for sig in ["-CONT", "-KILL"] {
                let _ = std::process::Command::new("/bin/kill")
                    .args([sig, &pid.to_string()])
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        }
    }
}

/// `controls(text)`: the control and line-break characters (Cc, Zl, Zp).
pub fn controls(text: &str) -> Vec<char> {
    text.chars()
        .filter(|c| {
            ["Cc", "Zl", "Zp"]
                .iter()
                .any(|k| mm_base::py::category_is(*c, k))
        })
        .collect()
}

/// `pieces(secret, n)`: every n-character piece of secret.
pub fn pieces(secret: &str, n: usize) -> Vec<String> {
    let cs: Vec<char> = secret.chars().collect();
    let mut out: Vec<String> = cs.windows(n).map(|w| w.iter().collect()).collect();
    out.sort();
    out.dedup();
    out
}

/// The pieces of `secret` (8 characters) that `shown` holds.
pub fn leaked(secret: &str, shown: &str) -> Vec<String> {
    pieces(secret, 8)
        .into_iter()
        .filter(|p| shown.contains(p.as_str()))
        .collect()
}

/// `ROW` of review6/7: a history row up to its command.
pub const ROW: &str = "2026-10-16T08:00:00\t4242\tS\twait=1\trun=60\trc=0\tmem=1\tcwd=/w\twords\t";

/// `REC` of review5/6/7: the SLOT_CPU alert record the bundles are made for.
pub fn slot_cpu_rec() -> Value {
    json!({"seq": 1, "key": "SLOT_CPU:1:2.0", "name": "SLOT_CPU", "level": "ATTENTION",
           "text": "call 1:2.0 process tree uses about 9.0 cores over 1 slots",
           "investigate": {"question": "Which process in this call runs wider than its cap?", "hypotheses": []}})
}

/// `bundle_history(commands)`: the evidence bundle's history.log after the queue's history.log got one row per command.
pub fn bundle_history(td: &TempData, commands: &[String]) -> String {
    let q = td.queue_dir(3);
    let rows: String = commands.iter().map(|c| format!("{ROW}{c}\n")).collect();
    std::fs::write(q.join("history.log"), rows).unwrap();
    let d = api::alerts::bundle(&slot_cpu_rec(), &base_settings(&[]), now(), Some(&q));
    read(&d.join("history.log"))
}

// ------------------------------------------------------------------------------------------------ review round 1

/// Time limits of test_sandbox_holds_r1.py (seconds): a tick, a deletes pass or a marker check that takes longer is
/// a hang.
pub const STEP_LIMIT_S: u64 = 60;
pub const MARKER_LIMIT_S: u64 = 20;

/// `STAND_IN` of test_sandbox_holds_r1.py: the queue launcher stand-in, written over the configured launcher.
///   launcher.py -- CMD...               a queue call: holds .slot.1 (opened a+, exclusive flock), runs CMD
///   launcher.py --scan SLOT READY       a waiter's liveness scan: SLOT opened read-only, a shared-lock try, kept open
///   launcher.py --fifo PATH READY       PATH opened read-write without blocking (a FIFO), kept open
pub const STAND_IN: &str = r#"# SPDX-License-Identifier: Apache-2.0
import fcntl, os, subprocess, sys, time
HERE = os.path.dirname(os.path.realpath(__file__))
a = sys.argv[1:]
if a[:1] == ["--scan"]:
    f = open(a[1], "r")
    try:
        fcntl.flock(f, fcntl.LOCK_SH | fcntl.LOCK_NB)
    except OSError:
        pass
    open(a[2], "w").close()
    time.sleep(300)
    sys.exit(0)
if a[:1] == ["--fifo"]:
    fd = os.open(a[1], os.O_RDWR | os.O_NONBLOCK)
    open(a[2], "w").close()
    time.sleep(300)
    sys.exit(0)
if a[:1] != ["--"]:
    sys.exit(2)
f = open(os.path.join(HERE, ".slot.1"), "a+")
fcntl.flock(f, fcntl.LOCK_EX)
f.seek(0); f.truncate(); f.write("S %d %s\n" % (os.getpid(), " ".join(a[1:]))); f.flush()
sys.exit(subprocess.call(a[1:]))
"#;

/// Not the launcher: the slot file opened read-only (with a shared-lock try), kept open.
pub const READER: &str = r#"
import fcntl, sys, time
f = open(sys.argv[1], "r")
try:
    fcntl.flock(f, fcntl.LOCK_SH | fcntl.LOCK_NB)
except OSError:
    pass
open(sys.argv[2], "w").close()
time.sleep(300)
"#;

/// Not the launcher: the slot file opened read-write (r+), label left alone, kept open.
pub const IMPOSTOR: &str = r#"
import sys, time
f = open(sys.argv[1], "r+")
open(sys.argv[2], "w").close()
time.sleep(300)
"#;

/// Not the launcher: the slot file opened write-only (no truncation), kept open.
pub const IMPOSTOR_WRITE_ONLY: &str = r#"
import os, sys, time
fd = os.open(sys.argv[1], os.O_WRONLY)
open(sys.argv[2], "w").close()
time.sleep(300)
"#;

/// Not the launcher: the slot file opened twice, read-only first (the lower descriptor), then read-write.
pub const IMPOSTOR_TWO_FDS: &str = r#"
import sys, time
r = open(sys.argv[1], "r")
w = open(sys.argv[1], "r+")
open(sys.argv[2], "w").close()
time.sleep(300)
"#;

/// `names_pid(text, pid)`: the pid as a whole number in the text.
pub fn names_pid(text: &str, pid: u32) -> bool {
    let p = pid.to_string();
    let b = text.as_bytes();
    let mut from = 0;
    while let Some(i) = text[from..].find(&p) {
        let at = from + i;
        let end = at + p.len();
        let before = at > 0 && b[at - 1].is_ascii_digit();
        let after = end < b.len() && b[end].is_ascii_digit();
        if !before && !after {
            return true;
        }
        from = at + 1;
    }
    false
}

/// `time.time_ns()`.
pub fn time_ns() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

/// `PauseBase` of test_sandbox_holds_r1.py: the fixture queue with the stand-in launcher, 5 slots, act mode with the
/// pause on.
#[derive(Debug)]
pub struct R1Pause {
    pub p: Pause,
    pub launcher_path: PathBuf,
}

/// What the supervisor ticks of `R1Pause::tick_red` leave for the checks: the child commands it ran.
#[derive(Debug)]
pub struct Ticked {
    pub commands: Vec<Vec<String>>,
}

impl R1Pause {
    pub fn new(name: &str) -> R1Pause {
        let p = Pause::new(name);
        let launcher_path = p.q.join("launcher.py");
        write(&launcher_path, STAND_IN);
        p.b.td.write_settings(&[
            ("slots.cores", json!(10)),
            ("slots.floor", json!(3)),
            ("slots.ceiling", json!(10)),
            ("mode.observe", json!(false)),
            ("pause_newest_call.enabled", json!(true)),
        ]);
        R1Pause { p, launcher_path }
    }

    pub fn slot(&self) -> PathBuf {
        self.p.slot.clone()
    }

    pub fn t(&self) -> PathBuf {
        self.p.b.t.clone()
    }

    /// A queue call: the configured launcher (the stand-in) holds .slot.1 read-write and runs a sleep.
    pub fn call(&mut self) -> u32 {
        let l = s(&self.launcher_path);
        let pid = self.p.start(&[PYTHON, "-I", &l, "--", "/bin/sleep", "300"]);
        let slot = self.slot();
        wait_until(
            || flock_held(&slot) && self.p.label().starts_with(&format!("S {pid} ")),
            Duration::from_secs(10),
            "the launcher to hold its slot",
        );
        wait_until(
            || descendants(pid).len() >= 2,
            Duration::from_secs(10),
            "the launcher's child",
        );
        pid
    }

    pub fn ready_file(&self, name: &str) -> PathBuf {
        self.p.b.t.join(format!("ready-{name}"))
    }

    pub fn started_ready(&mut self, argv: &[&str], name: &str) -> u32 {
        let ready = self.ready_file(name);
        let r = s(&ready);
        let mut a: Vec<&str> = argv.to_vec();
        a.push(&r);
        let pid = self.p.start(&a);
        wait_until(
            || ready.exists(),
            Duration::from_secs(10),
            &format!("{name} to open the slot file"),
        );
        pid
    }

    /// The configured launcher in its waiter's form: the slot file open read-only.
    pub fn launcher_scan(&mut self) -> u32 {
        let (l, slot) = (s(&self.launcher_path), s(&self.slot()));
        self.started_ready(&[PYTHON, "-I", &l, "--scan", &slot], "scan")
    }

    pub fn reader(&mut self) -> u32 {
        let slot = s(&self.slot());
        self.started_ready(&[PYTHON, "-I", "-c", READER, &slot], "reader")
    }

    pub fn impostor(&mut self, script: &str, name: &str) -> u32 {
        let slot = s(&self.slot());
        self.started_ready(&[PYTHON, "-I", "-c", script, &slot], name)
    }

    /// `tick_red(n)`: supervisor ticks at a critical RED in act mode, 10 s apart, in a thread with a time limit
    /// (`unblock` runs at the limit). `hooks` sets up the supervisor first.
    pub fn tick_red_with(
        &self,
        n: usize,
        unblock: Option<Box<dyn FnOnce() + Send>>,
        hooks: impl FnOnce(&mut supervisor::Supervisor) + Send + 'static,
    ) -> Ticked {
        let prof = self.p.b.td.profile();
        run_within(
            move || {
                let clock = std::sync::Arc::new(std::sync::Mutex::new(now()));
                let c2 = clock.clone();
                let mut sup = supervisor::Supervisor::new(
                    &prof,
                    supervisor::Opts {
                        clock: Some(Box::new(move || *c2.lock().unwrap())),
                        sampler: Some(critical()),
                        ..Default::default()
                    },
                );
                hooks(&mut sup);
                for _ in 0..n {
                    sup.tick();
                    *clock.lock().unwrap() += 10.0;
                }
                Ticked {
                    commands: sup.commands_run(),
                }
            },
            Duration::from_secs(STEP_LIMIT_S),
            unblock,
        )
    }

    pub fn tick_red(&self, unblock: Option<Box<dyn FnOnce() + Send>>) -> Ticked {
        self.tick_red_with(3, unblock, |_| {})
    }

    pub fn tree_of(&self, pid: u32) -> Vec<u32> {
        let mut t = descendants(pid);
        t.sort_unstable();
        t
    }

    pub fn alerts_named(&self, name: &str) -> Vec<Value> {
        self.p
            .b
            .td
            .alert_records()
            .into_iter()
            .filter(|a| a["name"] == name)
            .collect()
    }

    /// C-12 (Q1, Q2): an ATTENTION alert SLOT_NOT_A_FILE names the path (as given, or with its folder resolved).
    pub fn assert_slot_not_a_file(&self, path: &Path) {
        let got = self.alerts_named("SLOT_NOT_A_FILE");
        assert!(!got.is_empty(), "a SLOT_NOT_A_FILE alert");
        assert!(got.iter().all(|a| a["level"] == "ATTENTION"), "{got:?}");
        let text = texts(&got);
        let resolved = real(path.parent().unwrap()).join(path.file_name().unwrap());
        let forms = [s(path), s(&resolved)];
        assert!(
            forms.iter().any(|f| text.contains(f.as_str())),
            "the alert names {}: {text}",
            path.display()
        );
    }

    pub fn assert_paused_exactly(&self, call: u32) {
        let tree = self.tree_of(call);
        assert!(
            tree.iter().all(|p| stopped(*p)),
            "the queue call and its command are paused"
        );
        let mut got: Vec<u32> = jobs::read_paused()
            .keys()
            .map(|k| k.parse().unwrap())
            .collect();
        got.sort_unstable();
        assert_eq!(
            got, tree,
            "only the queue call's process tree is recorded as paused"
        );
    }

    pub fn assert_not_paused(&self, pids: &[u32]) {
        for p in pids {
            assert!(!stopped(*p), "pid {p} was paused");
        }
    }

    pub fn assert_nothing_paused(&self, pids: &[u32]) {
        self.assert_not_paused(pids);
        assert!(
            jobs::read_paused().is_empty(),
            "nothing is recorded as paused"
        );
    }

    pub fn assert_no_refusal(&self) {
        assert_eq!(
            self.alerts_named("PAUSE_REFUSED"),
            Vec::<Value>::new(),
            "no PAUSE_REFUSED: no process other than the launcher had it open read-write"
        );
    }

    pub fn assert_refusal_names(&self, named: &[u32], not_named: &[u32]) {
        let got = self.alerts_named("PAUSE_REFUSED");
        assert!(!got.is_empty(), "a PAUSE_REFUSED alert");
        assert!(got.iter().all(|a| a["level"] == "ATTENTION"), "{got:?}");
        let text = texts(&got);
        assert!(text.contains(".slot.1"), "the alert names the slot file");
        for p in named {
            assert!(names_pid(&text, *p), "the alert names pid {p}: {text}");
        }
        for p in not_named {
            assert!(
                !names_pid(&text, *p),
                "a read-only opener (pid {p}) is named: {text}"
            );
        }
    }
}

/// The texts of alert records, one per line.
pub fn texts(recs: &[Value]) -> String {
    recs.iter()
        .map(|a| a["text"].as_str().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `MarkerBase.cache(name, readme)`: a cache with one old entry folder of two old files; its README replaced by
/// `readme(path)` when given. Returns the cache and the two files.
pub fn marker_cache(
    t: &Path,
    name: &str,
    readme: Option<&dyn Fn(&Path)>,
) -> (PathBuf, Vec<PathBuf>) {
    let c = cache_at(&t.join(name));
    if let Some(f) = readme {
        fs::remove_file(c.join("README")).unwrap();
        f(&c.join("README"));
    }
    let files = vec![c.join("0a").join("old-a"), c.join("0a").join("old-b")];
    (c, files)
}

/// `MarkerBase.check(c, limit, unblock)`: has_marker(c, "README", "Go build") within the time limit.
pub fn check_marker(c: &Path, limit: u64, unblock: Option<Box<dyn FnOnce() + Send>>) -> bool {
    let c = c.to_path_buf();
    run_within(
        move || jobs::has_marker(&c, Some("README"), Some("Go build")),
        Duration::from_secs(limit),
        unblock,
    )
}

pub fn assert_gone(files: &[PathBuf]) {
    for f in files {
        assert!(!lexists(f), "not deleted: {}", f.display());
    }
}

pub fn assert_kept(files: &[PathBuf]) {
    for f in files {
        assert!(lexists(f), "deleted: {}", f.display());
    }
}

/// `DeletesFailedAlert.supervise(rules, ticks)`: the test profile with these delete rules, act mode with deletes on,
/// `ticks` supervisor ticks (calm, slow jobs on), each followed by a join of the deletes pass; all within a limit.
pub fn supervise(
    td: &TempData,
    rules: &[Value],
    ticks: usize,
    unblock: Option<Box<dyn FnOnce() + Send>>,
    hooks: impl FnOnce(&mut supervisor::Supervisor) + Send + 'static,
) {
    td.profile_with(&rules_toml(rules));
    td.write_settings(&[
        ("slots.cores", json!(10)),
        ("slots.floor", json!(3)),
        ("slots.ceiling", json!(10)),
        ("mode.observe", json!(false)),
        ("deletes.enabled", json!(true)),
    ]);
    let prof = td.profile();
    run_within(
        move || {
            let mut sup = supervisor::Supervisor::new(
                &prof,
                supervisor::Opts {
                    sampler: Some(calm()),
                    slow_jobs: true,
                    ..Default::default()
                },
            );
            hooks(&mut sup);
            for _ in 0..ticks {
                sup.tick();
                sup.join_deletes(STEP_LIMIT_S as f64);
            }
        },
        Duration::from_secs(STEP_LIMIT_S * (ticks as u64 + 1)),
        unblock,
    );
}

// ------------------------------------------------------------------------------------------------ r2.Stepped

/// The stand-in launcher of round 1 with one more form:
///   launcher.py --lock-ro SLOT READY    SLOT opened read-only and locked exclusively (flock), kept open
pub fn stand_in() -> String {
    let out = STAND_IN.replacen(
        "if a[:1] != [\"--\"]:",
        "if a[:1] == [\"--lock-ro\"]:\n    f = open(a[1], \"r\")\n    fcntl.flock(f, fcntl.LOCK_EX)\n    \
         open(a[2], \"w\").close()\n    time.sleep(300)\n    sys.exit(0)\nif a[:1] != [\"--\"]:",
        1,
    );
    assert!(
        out.contains("--lock-ro"),
        "the stand-in gained its read-only lock form"
    );
    out
}

/// `Stepped`: one supervisor, ticked by hand: a GREEN or critical-RED sampler per step, a scripted clock, and the
/// pause signals recorded.
#[derive(Debug)]
pub struct Stepped {
    pub r: R1Pause,
    pub red: Arc<AtomicBool>,
    pub clock: Arc<Mutex<f64>>,
    pub signals: Vec<(u32, String)>,
}

impl Stepped {
    pub fn new(name: &str) -> Stepped {
        let r = R1Pause::new(name);
        write(&r.launcher_path, stand_in());
        Stepped {
            r,
            red: Arc::new(AtomicBool::new(false)),
            clock: Arc::new(Mutex::new(now())),
            signals: Vec::new(),
        }
    }

    pub fn settings(&self, over: &[(&str, Value)]) {
        let mut all: Vec<(&str, Value)> = vec![
            ("slots.cores", json!(10)),
            ("slots.floor", json!(3)),
            ("slots.ceiling", json!(10)),
            ("mode.observe", json!(false)),
            ("pause_newest_call.enabled", json!(true)),
            ("repeat.clear_after_minutes", json!(0)),
        ];
        all.extend(over.iter().cloned());
        self.r.p.b.td.write_settings(&all);
    }

    pub fn data(&self) -> PathBuf {
        self.r.p.b.td.data.clone()
    }

    pub fn supervisor(&self, slow_jobs: bool) -> supervisor::Supervisor {
        let (red, clock) = (self.red.clone(), self.clock.clone());
        supervisor::Supervisor::new(
            &self.r.p.b.td.profile(),
            supervisor::Opts {
                clock: Some(Box::new(move || *clock.lock().unwrap())),
                sampler: Some(Box::new(move |t| {
                    if red.load(Ordering::SeqCst) {
                        sample_of(&[("free_pct", json!(70)), ("pressure", json!(4))], t)
                    } else {
                        sample_of(&[], t)
                    }
                })),
                slow_jobs,
                ..Default::default()
            },
        )
    }

    /// `step(sup, n, every)`: n ticks `every` seconds apart, each followed by a join of the deletes pass; all within
    /// the time limit (`unblock` runs at the limit).
    pub fn step(
        &mut self,
        mut sup: supervisor::Supervisor,
        n: usize,
        every: f64,
        unblock: Option<Box<dyn FnOnce() + Send>>,
    ) -> supervisor::Supervisor {
        let clock = self.clock.clone();
        let (sup, signals) = run_within(
            move || {
                for _ in 0..n {
                    sup.tick();
                    sup.join_deletes(STEP_LIMIT_S as f64);
                    *clock.lock().unwrap() += every;
                }
                let sig = sup.signals_sent();
                (sup, sig)
            },
            Duration::from_secs(STEP_LIMIT_S * (n as u64 + 1)),
            unblock,
        );
        self.signals = signals;
        sup
    }

    /// `call_of(cmd)`: a queue call (the stand-in launcher) that holds .slot.1 and runs cmd.
    pub fn call_of(&mut self, cmd: &[&str]) -> u32 {
        let l = s(&self.r.launcher_path);
        let mut argv = vec![PYTHON, "-I", l.as_str(), "--"];
        argv.extend_from_slice(cmd);
        let pid = self.r.p.start(&argv);
        let slot = self.r.slot();
        wait_until(
            || flock_held(&slot) && self.r.p.label().starts_with(&format!("S {pid} ")),
            Duration::from_secs(10),
            "the launcher to hold its slot",
        );
        wait_until(
            || self.r.tree_of(pid).len() >= 2,
            Duration::from_secs(10),
            "the launcher's command",
        );
        pid
    }
}
