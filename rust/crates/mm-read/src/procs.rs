// SPDX-License-Identifier: Apache-2.0
//! `mmread`'s process readings: the ps list, live tool runs by name, descendants, lsof writers and folders.

use std::collections::BTreeSet;

use mm_base::text::{search, split_lines, too_long};
use mm_plat::{OsError, Plat};
use regex::Regex;

use crate::Runner;
use crate::parse::{Proc, parse_ps};

/// `os.path.basename`: the text after the last `/`.
pub fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The `spec` of `live_named`: exact basenames, basename endings, and patterns searched in the name.
/// The patterns come compiled: a pattern Python's `re.compile` refuses is the caller's error there.
#[derive(Debug, Clone, Default)]
pub struct LiveSpec {
    /// `names`.
    pub names: Vec<String>,
    /// `suffixes`.
    pub suffixes: Vec<String>,
    /// `path_regexes`.
    pub path_regexes: Vec<Regex>,
}

/// `live_named(procs, spec)`: processes that are live tool runs, by process NAME only, never by command text.
/// A name too long to see whole counts as a match of a pattern guard (C-22a), and a Linux name cut at 15
/// characters that could be a guarded name counts too, so a delete or trim guard fails closed.
pub fn live_named(procs: &[Proc], spec: &LiveSpec) -> Vec<Proc> {
    let names = &spec.names;
    let has_suffixes = !spec.suffixes.is_empty();
    let has_regs = !spec.path_regexes.is_empty();
    let ends = |s: &str| spec.suffixes.iter().any(|x| s.ends_with(x.as_str()));
    let mut out = Vec::new();
    for p in procs {
        let base = basename(&p.comm);
        if p.name_truncated == Some(true)
            && (names.iter().any(|n| n.starts_with(base)) || has_suffixes || has_regs)
        {
            out.push(p.clone());
            continue;
        }
        let live_re = has_regs
            && (too_long(&p.comm)
                || spec
                    .path_regexes
                    .iter()
                    .any(|r| search(r, &p.comm).is_some()));
        let alias = p.name_alias.as_deref().unwrap_or("");
        if p.alias_truncated == Some(true) && (has_suffixes || has_regs) {
            out.push(Proc {
                comm: alias.to_string(),
                ..p.clone()
            });
            continue;
        }
        let alias_match = !alias.is_empty()
            && (names.iter().any(|n| n == alias)
                || (has_suffixes && ends(alias))
                || (alias.chars().count() >= 15 && names.iter().any(|n| n.starts_with(alias))));
        if alias_match {
            out.push(Proc {
                comm: alias.to_string(),
                ..p.clone()
            }); // the name that matched the guard
        } else if names.iter().any(|n| n == base) || (has_suffixes && ends(base)) || live_re {
            out.push(p.clone());
        }
    }
    out
}

/// `descendants(procs, root_pid)`: root_pid and every process below it, in the Python's stack order.
pub fn descendants(procs: &[Proc], root_pid: i64) -> Vec<i64> {
    let mut kids: Vec<(i64, Vec<i64>)> = Vec::new();
    for p in procs {
        match kids.iter_mut().find(|(k, _)| *k == p.ppid) {
            Some((_, v)) => v.push(p.pid),
            None => kids.push((p.ppid, vec![p.pid])),
        }
    }
    let mut out = Vec::new();
    let mut todo = vec![root_pid];
    // A ppid cycle never ends in the Python; a bound of one visit per row (plus the root) ends it here.
    let bound = procs.len().saturating_add(1);
    while let Some(pid) = todo.pop() {
        if out.len() > bound {
            break;
        }
        out.push(pid);
        if let Some((_, v)) = kids.iter().find(|(k, _)| *k == pid) {
            todo.extend(v.iter().copied());
        }
    }
    out
}

/// `read_ps()`: the process list, or `None` when ps is missing, fails or times out (callers fail closed).
/// On Linux each row gets its birth identity and its executable's name; a row that changed under ps keeps
/// `start_time` None, so it cannot choose a replacement process for a pause.
pub fn read_ps(plat: &dyn Plat, runner: &dyn Runner) -> Option<Vec<Proc>> {
    let argv = plat.ps_argv()?;
    let (rc, out) = runner.run(&argv, 10.0);
    if rc != Some(0) {
        return None;
    }
    let mut procs = parse_ps(&out);
    if plat.service() == "systemd" {
        for p in &mut procs {
            p.start_time = Some(plat.proc_start(p.pid));
            match plat.proc_exe(p.pid) {
                Some(exe) if !exe.as_os_str().is_empty() => {
                    let alias = basename(&p.comm).to_string();
                    p.alias_truncated = Some(alias.chars().count() >= 15);
                    p.name_alias = Some(alias);
                    let exe = exe.to_string_lossy().into_owned();
                    p.comm = exe.strip_suffix(" (deleted)").unwrap_or(&exe).to_string();
                }
                _ => {
                    if basename(&p.comm).chars().count() >= 15 {
                        p.name_truncated = Some(true);
                    }
                }
            }
            let start = p.start_time.clone().flatten();
            if plat.proc_parent(p.pid) != Some(p.ppid) || plat.proc_start(p.pid) != start {
                p.start_time = Some(None);
            }
        }
    }
    Some(procs)
}

/// The pid of an lsof `p<digits>` record (Python `line[1:].isdigit()`, then `int`).
fn lsof_pid(rest: &str) -> Option<i64> {
    if mm_base::py::isdigit(rest) {
        mm_base::py::parse_int(rest)
    } else {
        None
    }
}

/// `file_writers(path, timeout)`: pids of every process that has the file open for writing (lsof access `u`
/// or `w`), sorted; `None` when lsof is missing, cannot run or times out.
pub fn file_writers(
    plat: &dyn Plat,
    runner: &dyn Runner,
    path: &str,
    timeout: f64,
) -> Option<Vec<i64>> {
    let lsof = plat.lsof()?;
    let argv = vec![
        lsof,
        "-F".into(),
        "pa".into(),
        "--".into(),
        path.to_string(),
    ];
    let (rc, out) = runner.run(&argv, timeout);
    if !matches!(rc, Some(0 | 1)) {
        return None; // 1: no process has it open
    }
    let (mut pids, mut pid) = (BTreeSet::new(), None);
    for line in split_lines(&out) {
        if let Some(rest) = line.strip_prefix('p')
            && mm_base::py::isdigit(rest)
        {
            // Python's int() raises for a digit that is not decimal; such a record names no pid here.
            pid = lsof_pid(rest);
        } else if let Some(rest) = line.strip_prefix('a')
            && (rest == "u" || rest == "w")
            && let Some(p) = pid
        {
            pids.insert(p);
        }
    }
    Some(pids.into_iter().collect())
}

/// `proc_cwd(pid, timeout)`: a process's working folder (lsof), or `None` when lsof cannot tell.
pub fn proc_cwd(plat: &dyn Plat, runner: &dyn Runner, pid: i64, timeout: f64) -> Option<String> {
    let lsof = plat.lsof()?;
    let argv = vec![
        lsof,
        "-a".into(),
        "-p".into(),
        pid.to_string(),
        "-d".into(),
        "cwd".into(),
        "-Fn".into(),
    ];
    let (rc, out) = runner.run(&argv, timeout);
    if rc != Some(0) {
        return None;
    }
    split_lines(&out).into_iter().find_map(|l| {
        l.strip_prefix('n')
            .filter(|r| r.starts_with('/'))
            .map(str::to_string)
    })
}

/// `pid_alive(pid)`: `os.kill(pid, 0)`; a missing process is false, a process of another user is true. Other
/// errors are the Python's `OSError`.
pub fn pid_alive(pid: i64) -> Result<bool, OsError> {
    use rustix::process::{
        Pid, test_kill_current_process_group, test_kill_process, test_kill_process_group,
    };
    let raw = i32::try_from(pid)
        .map_err(|_| OsError::msg("OverflowError", "signed integer is greater than maximum"))?;
    let r = match raw {
        0 => test_kill_current_process_group(),
        r if r > 0 => Pid::from_raw(r).map_or(Err(rustix::io::Errno::INVAL), test_kill_process),
        // kill(-1, 0) asks about every process this user may signal (never none for a running program).
        -1 => Ok(()),
        // kill(-n, 0) asks about process group n.
        r => Pid::from_raw(r.saturating_neg())
            .map_or(Err(rustix::io::Errno::INVAL), test_kill_process_group),
    };
    match r {
        Ok(()) => Ok(true),
        Err(e) if e == rustix::io::Errno::SRCH => Ok(false),
        Err(e) if e == rustix::io::Errno::PERM => Ok(true),
        Err(e) => Err(OsError::from_io(&e.into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(pid: i64, ppid: i64, comm: &str) -> Proc {
        Proc {
            pid,
            ppid,
            rss_mb: 1.0,
            cpu: 0.0,
            comm: comm.into(),
            start_time: None,
            name_alias: None,
            alias_truncated: None,
            name_truncated: None,
        }
    }

    /// A runner that answers every command with the same result and records the argv.
    struct Fake {
        rc: Option<i32>,
        out: String,
        seen: std::sync::Mutex<Vec<Vec<String>>>,
    }
    impl Runner for Fake {
        fn run(&self, argv: &[String], _timeout: f64) -> (Option<i32>, String) {
            self.seen.lock().unwrap().push(argv.to_vec());
            (self.rc, self.out.clone())
        }
    }
    fn fake(rc: Option<i32>, out: &str) -> Fake {
        Fake {
            rc,
            out: out.into(),
            seen: std::sync::Mutex::new(Vec::new()),
        }
    }

    #[test]
    fn live_named_by_name_suffix_and_pattern() {
        let procs = vec![
            proc(1, 0, "/usr/bin/cargo"),
            proc(2, 0, "/opt/x/rustc-wrapper"),
            proc(3, 0, "/bin/zsh"),
            proc(4, 0, "/opt/tools/my-builder"),
        ];
        let spec = LiveSpec {
            names: vec!["cargo".into()],
            suffixes: vec!["-wrapper".into()],
            path_regexes: vec![Regex::new("tools/").unwrap()],
        };
        let got: Vec<i64> = live_named(&procs, &spec).iter().map(|p| p.pid).collect();
        assert_eq!(got, [1, 2, 4]);
        let long = proc(5, 0, &"x".repeat(5000));
        assert_eq!(
            live_named(std::slice::from_ref(&long), &spec).len(),
            1,
            "too long to see whole: a pattern guard matches"
        );
        assert!(
            live_named(
                &[long],
                &LiveSpec {
                    names: vec!["cargo".into()],
                    ..Default::default()
                }
            )
            .is_empty()
        );
    }

    #[test]
    fn live_named_linux_aliases() {
        let names = LiveSpec {
            names: vec!["very-long-build-tool".into()],
            ..Default::default()
        };
        let mut t = proc(1, 0, "very-long-build");
        t.name_truncated = Some(true);
        assert_eq!(
            live_named(&[t], &names).len(),
            1,
            "a cut name that starts a guarded name"
        );
        let mut a = proc(2, 0, "/usr/bin/python3");
        a.name_alias = Some("very-long-build".into());
        a.alias_truncated = Some(true);
        let got = live_named(&[a.clone()], &names);
        assert_eq!(
            got.first().map(|p| p.comm.as_str()),
            Some("very-long-build"),
            "a 15-character alias prefix"
        );
        let with_suffix = LiveSpec {
            suffixes: vec!["-x".into()],
            ..Default::default()
        };
        assert_eq!(
            live_named(&[a], &with_suffix)
                .first()
                .map(|p| p.comm.as_str()),
            Some("very-long-build")
        );
        let mut s = proc(3, 0, "/usr/bin/sleep");
        s.name_alias = Some("sleep".into());
        s.alias_truncated = Some(false);
        assert!(live_named(&[s], &names).is_empty());
    }

    #[test]
    fn descendants_in_stack_order() {
        let procs = vec![
            proc(2, 1, "a"),
            proc(3, 1, "b"),
            proc(4, 2, "c"),
            proc(5, 9, "d"),
        ];
        assert_eq!(descendants(&procs, 1), [1, 3, 2, 4]);
        assert_eq!(descendants(&procs, 7), [7]);
        let cycle = vec![proc(1, 2, "a"), proc(2, 1, "b")];
        assert!(descendants(&cycle, 1).len() <= 4);
    }

    #[test]
    fn lsof_writers_and_cwd() {
        let plat = mm_plat::backend_for(mm_plat::Platform::Darwin);
        let r = fake(Some(0), "p123\nar\np345\nau\naw\np567\nfcwd\naw\nx\n");
        assert_eq!(file_writers(plat, &r, "/tmp/f", 5.0), Some(vec![345, 567]));
        assert_eq!(
            r.seen.lock().unwrap()[0],
            ["/usr/sbin/lsof", "-F", "pa", "--", "/tmp/f"]
        );
        assert_eq!(
            file_writers(plat, &fake(Some(1), ""), "/f", 5.0),
            Some(vec![])
        );
        assert_eq!(file_writers(plat, &fake(Some(2), ""), "/f", 5.0), None);
        assert_eq!(file_writers(plat, &fake(None, ""), "/f", 5.0), None);
        let r = fake(Some(0), "p9\nfcwd\nnrelative\nn/work/dir\n");
        assert_eq!(proc_cwd(plat, &r, 9, 5.0).as_deref(), Some("/work/dir"));
        assert_eq!(
            r.seen.lock().unwrap()[0],
            ["/usr/sbin/lsof", "-a", "-p", "9", "-d", "cwd", "-Fn"]
        );
        assert_eq!(proc_cwd(plat, &fake(Some(1), "n/x"), 9, 5.0), None);
    }

    #[test]
    fn read_ps_darwin_and_linux() {
        let darwin = mm_plat::backend_for(mm_plat::Platform::Darwin);
        let r = fake(Some(0), "  1 0 2048 0.5 /sbin/launchd\n");
        let got = read_ps(darwin, &r).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].start_time, None);
        assert_eq!(read_ps(darwin, &fake(Some(1), "")), None);

        let linux = mm_plat::Linux {
            ps: Some("/bin/ps".into()),
            ..mm_plat::Linux::with_root("/nonexistent-root".into())
        };
        let got = read_ps(&linux, &fake(Some(0), "123 1 1024 0.0 very-long-build\n")).unwrap();
        assert_eq!(got[0].start_time, Some(None));
        assert_eq!(got[0].name_truncated, Some(true));
        assert_eq!(
            read_ps(&mm_plat::Linux { ps: None, ..linux }, &fake(Some(0), "")),
            None
        );
    }

    #[test]
    fn pid_alive_answers() {
        assert_eq!(pid_alive(i64::from(std::process::id())), Ok(true));
        assert_eq!(
            pid_alive(1),
            Ok(true),
            "launchd/init: another user's process is alive"
        );
        assert_eq!(pid_alive(99_999_999).ok(), Some(false));
        assert!(pid_alive(1 << 40).is_err());
    }
}
