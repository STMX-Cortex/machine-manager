// SPDX-License-Identifier: Apache-2.0
//! `mmread.run`, `mmread.run_bounded` and `mmread.kill_children`: commands with a time limit, known to a stop.

use std::path::Path;
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use mm_sys::SpawnError;

/// One running command that `kill_children` can reach.
#[derive(Debug)]
struct Live {
    child: Mutex<Child>,
    pid: u32,
    /// `p in _LIVE_GROUPS`: the command leads its own session and its group is still ours to kill.
    group: Mutex<bool>,
}

static LIVE: Mutex<Vec<Arc<Live>>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn register(live: &Arc<Live>) {
    lock(&LIVE).push(Arc::clone(live));
}

fn unregister(live: &Arc<Live>) {
    lock(&LIVE).retain(|p| !Arc::ptr_eq(p, live));
}

/// `_kill_owned_group`: SIGKILL to the command's own process group, once. The leader is not reaped before this
/// runs, so its pid (the group id) cannot name another group.
fn kill_owned_group(live: &Live) -> bool {
    let mut owned = lock(&live.group);
    if !*owned {
        return false;
    }
    if let Some(pid) = i32::try_from(live.pid)
        .ok()
        .filter(|p| *p > 0)
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
    *owned = false;
    true
}

/// `kill_children()`: end the owned command groups and the other running `run` commands (a supervisor stop).
/// Returns how many were live.
pub fn kill_children() -> usize {
    let live: Vec<Arc<Live>> = lock(&LIVE)
        .iter()
        .filter(|p| *lock(&p.group) || matches!(lock(&p.child).try_wait(), Ok(None)))
        .cloned()
        .collect();
    for p in &live {
        if !kill_owned_group(p) {
            // Child::kill does nothing for a child already reaped, as Popen.kill does.
            let _ = lock(&p.child).kill();
        }
    }
    live.len()
}

fn duration(seconds: f64) -> Duration {
    Duration::try_from_secs_f64(seconds).unwrap_or(Duration::ZERO)
}

fn after(d: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(d).unwrap_or(now)
}

/// A wait between polls: 1 ms, doubling to 20 ms; back to 1 ms after progress.
struct Pace(Duration);

impl Pace {
    fn new() -> Self {
        Pace(Duration::from_millis(1))
    }
    fn reset(&mut self) {
        self.0 = Duration::from_millis(1);
    }
    /// Sleep until the next poll, never past `deadline`. False when the deadline has come.
    fn wait(&mut self, deadline: Instant) -> bool {
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        std::thread::sleep(self.0.min(deadline.saturating_duration_since(now)));
        self.0 = self.0.saturating_mul(2).min(Duration::from_millis(20));
        true
    }
}

/// Wait for the child to end (reaping it) until `deadline`.
fn wait_reap(live: &Live, deadline: Instant) -> Option<ExitStatus> {
    let mut pace = Pace::new();
    loop {
        match lock(&live.child).try_wait() {
            Ok(Some(st)) => return Some(st),
            Ok(None) => {}
            Err(_) => return None,
        }
        if !pace.wait(deadline) {
            return None;
        }
    }
}

/// Python's `returncode`: the exit code, or minus the signal that ended the process.
fn returncode(st: ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    st.code()
        .or_else(|| st.signal().map(|s| s.saturating_neg()))
}

/// Python text mode (`text=True`): universal newlines, `\r\n` and `\r` become `\n`.
fn universal_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

/// The environment overlay every child gets (PORT.md, Environment): mm-base's overrides (`--data`,
/// `--profile`), then the caller's explicit `env`, which replaces the inherited environment and wins on a shared
/// name. Passing the overrides again in `env` changes nothing.
fn apply_env(cmd: &mut Command, env: Option<&[(String, String)]>) {
    if env.is_some() {
        cmd.env_clear();
    }
    cmd.envs(mm_base::paths::env_overrides());
    if let Some(env) = env {
        cmd.envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    }
}

/// One non-blocking read.
enum Got {
    Data(usize),
    End,
    Empty,
    Fail,
}

fn read_some<F: std::os::fd::AsFd>(out: &F, buf: &mut [u8]) -> Got {
    loop {
        match rustix::io::read(out, &mut *buf) {
            Ok(0) => return Got::End,
            Ok(n) => return Got::Data(n),
            Err(e) if e == rustix::io::Errno::INTR => continue,
            Err(e) if e == rustix::io::Errno::AGAIN || e == rustix::io::Errno::WOULDBLOCK => {
                return Got::Empty;
            }
            Err(_) => return Got::Fail,
        }
    }
}

/// `run(argv, timeout, env)`: (return code, stdout) of a command with a time limit; `(None, "")` when it cannot
/// run or times out. stderr goes to /dev/null; stdin is inherited. `env` replaces the whole environment; mm-base's
/// overrides always reach the child (see `apply_env`).
///
/// stdout is read without blocking in this thread (R2a S2): no reader thread or descriptor outlives the call.
/// As Python's `communicate`, it waits for both the end of stdout and the exit; on time out it kills the command
/// and drains for at most 5 more seconds.
///
/// stdout is decoded as strict UTF-8 like Python's text mode. Python raises UnicodeDecodeError out of `run` for
/// other bytes (a crash of the caller's step); here the result is `(None, "")`, the "could not run" answer.
pub fn run(
    argv: &[String],
    timeout: f64,
    env: Option<&[(String, String)]>,
) -> (Option<i32>, String) {
    run_with(argv, timeout, env, &[])
}

/// [`run`] with an environment overlay: Python's `run(argv, timeout, env=dict(os.environ, **overlay))`. The child
/// inherits this process's environment as it is (a name or value that is not UTF-8 stays as it is; R4 B6), then
/// mm-base's overrides, then `overlay`, which wins on a shared name.
pub fn run_overlay(
    argv: &[String],
    timeout: f64,
    overlay: &[(String, String)],
) -> (Option<i32>, String) {
    run_with(argv, timeout, None, overlay)
}

fn run_with(
    argv: &[String],
    timeout: f64,
    env: Option<&[(String, String)]>,
    overlay: &[(String, String)],
) -> (Option<i32>, String) {
    let Some((prog, args)) = argv.split_first() else {
        return (None, String::new());
    };
    let mut cmd = Command::new(prog);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::null());
    apply_env(&mut cmd, env);
    cmd.envs(overlay.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let Ok(mut child) = cmd.spawn() else {
        return (None, String::new());
    };
    let stdout = child.stdout.take();
    let pid = child.id();
    let live = Arc::new(Live {
        child: Mutex::new(child),
        pid,
        group: Mutex::new(false),
    });
    register(&live);
    let result = match stdout {
        Some(out) if rustix::io::ioctl_fionbio(&out, true).is_ok() => {
            run_registered(&live, &out, timeout)
        }
        _ => {
            let _ = lock(&live.child).kill();
            let _ = wait_reap(&live, after(Duration::from_secs(5)));
            (None, String::new())
        }
    };
    unregister(&live);
    result
}

fn run_registered(live: &Live, out: &ChildStdout, timeout: f64) -> (Option<i32>, String) {
    let deadline = after(duration(timeout));
    let mut data: Vec<u8> = Vec::new();
    let mut buf = vec![0u8; 65536];
    let mut pace = Pace::new();
    let mut ended = false;
    let finished = loop {
        if !ended {
            match read_some(out, &mut buf) {
                Got::Data(n) => {
                    data.extend_from_slice(buf.get(..n).unwrap_or(&[]));
                    pace.reset();
                    // the clock on every pass (R4 B3): a command that writes all the time still times out, and
                    // the output it can pile up is bounded by the time limit
                    if Instant::now() >= deadline {
                        break None;
                    }
                    continue;
                }
                Got::End => ended = true,
                Got::Empty => {}
                Got::Fail => break None,
            }
        }
        if ended {
            match lock(&live.child).try_wait() {
                Ok(Some(st)) => break Some(st),
                Ok(None) => {}
                Err(_) => break None,
            }
        }
        if !pace.wait(deadline) {
            break None;
        }
    };
    if let Some(st) = finished {
        return match String::from_utf8(data) {
            Ok(text) => (returncode(st), universal_newlines(&text)),
            Err(_) => (None, String::new()),
        };
    }
    // TimeoutExpired: kill, then communicate(timeout=5): drain to the end of stdout and reap, at most 5 s.
    let _ = lock(&live.child).kill();
    let grace = after(Duration::from_secs(5));
    let mut reaped = false;
    let mut pace = Pace::new();
    loop {
        if !ended {
            match read_some(out, &mut buf) {
                Got::Data(_) => {
                    pace.reset();
                    // a descendant that keeps writing ends the drain at the 5 s grace too (R4 B3)
                    if Instant::now() >= grace {
                        break;
                    }
                    continue;
                }
                Got::End | Got::Fail => ended = true,
                Got::Empty => {}
            }
        }
        if !reaped {
            reaped = !matches!(lock(&live.child).try_wait(), Ok(None));
        }
        if (ended && reaped) || !pace.wait(grace) {
            break;
        }
    }
    (None, String::new())
}

/// The result of [`run_capture`]: bytes as they came; the callers decode them and build Python's texts.
#[derive(Debug)]
pub enum Captured {
    /// The command ended and both output pipes reached their end within the deadline.
    Done {
        /// `Popen.returncode`: the exit status, or minus the signal that ended the command.
        rc: i32,
        /// stdout.
        stdout: Vec<u8>,
        /// stderr.
        stderr: Vec<u8>,
    },
    /// Popen's `OSError`: the command could not start (missing, not executable, a missing `cwd`), or a pipe
    /// failed while `communicate` ran (a write error other than a closed stdin, a read error).
    Spawn(std::io::Error),
    /// Python's `TimeoutExpired`: the deadline came first.
    Timeout,
}

/// `Popen(argv, stdin=PIPE if input is not None else None, stdout=PIPE, stderr=PIPE, cwd=cwd)` with
/// `communicate(input, timeout=timeout_s)`: C9's guard (`subprocess.run(..., capture_output=True, timeout=120,
/// cwd=...)`) and C12's fleet worker (`communicate(request, timeout)`) under Python rule R8.
///
/// - `input`: `None` inherits stdin. `Some(bytes)` writes them to the command's stdin, then closes it; a command
///   that closes its stdin early ends the writing (Python ignores BrokenPipeError there).
/// - The environment is inherited, with mm-base's overrides on top (`apply_env`, PORT.md Environment). No new
///   session. The command is in the stop registry, so [`kill_children`] ends it, as it ends [`run`]'s.
/// - ONE deadline covers writing the input, the exit and the end of BOTH output pipes: a descendant that keeps a
///   pipe open makes it [`Captured::Timeout`] at the deadline, as `communicate(timeout)` does.
/// - On the deadline (or a pipe failure) only the command itself is killed (SIGKILL) and reaped, then the pipes
///   are drained for at most 5 more seconds, as [`run`] does. The process group is never killed here:
///   `run_bounded`'s kill paths hold the only killpg (rule R8).
/// - All pipes are used without blocking in this thread; no thread or descriptor outlives the call.
pub fn run_capture(
    argv: &[String],
    timeout_s: f64,
    cwd: Option<&Path>,
    input: Option<&[u8]>,
) -> Captured {
    run_capture_env(argv, timeout_s, cwd, input, &[])
}

/// [`run_capture`] with an environment overlay: Python's `env=dict(os.environ, **env)`. The child inherits this
/// process's environment as it is (a name or value that is not UTF-8 stays as it is), mm-base's overrides go on
/// top (`apply_env`), then `env`, which wins on a shared name. The jobs' `command_per_dir` runs through here
/// (R4 B4), so its deadline covers the exit and the end of both pipes, as `subprocess.run(..., timeout=t)` does.
pub fn run_capture_env(
    argv: &[String],
    timeout_s: f64,
    cwd: Option<&Path>,
    input: Option<&[u8]>,
    env: &[(String, String)],
) -> Captured {
    use std::io::{Error, ErrorKind};
    use std::os::fd::AsFd;
    let deadline = after(duration(timeout_s));
    let Some((prog, args)) = argv.split_first() else {
        // Python: IndexError from Popen([]) (not an OSError); here a start failure.
        return Captured::Spawn(Error::new(ErrorKind::InvalidInput, "empty command"));
    };
    let mut cmd = Command::new(prog);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    if input.is_some() {
        cmd.stdin(Stdio::piped());
    }
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    apply_env(&mut cmd, None);
    cmd.envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return Captured::Spawn(e),
    };
    let (sin, out, err) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let pid = child.id();
    let live = Arc::new(Live {
        child: Mutex::new(child),
        pid,
        group: Mutex::new(false),
    });
    register(&live);
    let nonblocking = |fd: std::os::fd::BorrowedFd<'_>| rustix::io::ioctl_fionbio(fd, true);
    let result = match (&out, &err) {
        (Some(o), Some(e)) => {
            let ready = nonblocking(o.as_fd())
                .and_then(|()| nonblocking(e.as_fd()))
                .and_then(|()| sin.as_ref().map_or(Ok(()), |i| nonblocking(i.as_fd())));
            match ready {
                Ok(()) => capture_all(&live, sin, o, e, input.unwrap_or(&[]), deadline),
                Err(e) => Err(Some(Error::from(e))),
            }
        }
        _ => Err(Some(Error::other("no pipe to the command"))),
    };
    let result = match result {
        Ok(done) => done,
        Err(why) => {
            // TimeoutExpired: kill the command (not its group), then drain and reap for at most 5 s, as `run`.
            let _ = lock(&live.child).kill();
            if let (Some(o), Some(e)) = (&out, &err) {
                drain_and_reap(&live, o, e);
            } else {
                let _ = wait_reap(&live, after(Duration::from_secs(5)));
            }
            match why {
                None => Captured::Timeout,
                Some(e) => Captured::Spawn(e),
            }
        }
    };
    unregister(&live);
    drop((out, err));
    result
}

/// One non-blocking read of a pipe that has not ended: its bytes go to `data` (or are dropped). True when bytes
/// came; `Err` on a read failure.
fn pump(
    fd: std::os::fd::BorrowedFd<'_>,
    end: &mut bool,
    data: Option<&mut Vec<u8>>,
    buf: &mut [u8],
) -> Result<bool, ()> {
    if *end {
        return Ok(false);
    }
    match read_some(&fd, buf) {
        Got::Data(n) => {
            if let Some(data) = data {
                data.extend_from_slice(buf.get(..n).unwrap_or(&[]));
            }
            Ok(true)
        }
        Got::End => {
            *end = true;
            Ok(false)
        }
        Got::Empty => Ok(false),
        Got::Fail => Err(()),
    }
}

/// After the kill: read and drop both pipes to their end, and reap, for at most 5 seconds.
fn drain_and_reap(live: &Live, out: &std::process::ChildStdout, err: &std::process::ChildStderr) {
    use std::os::fd::AsFd;
    let grace = after(Duration::from_secs(5));
    let mut buf = vec![0u8; 65536];
    let (mut out_end, mut err_end, mut reaped) = (false, false, false);
    let mut pace = Pace::new();
    loop {
        let mut progress = false;
        for (fd, end) in [(out.as_fd(), &mut out_end), (err.as_fd(), &mut err_end)] {
            // A read failure here ends that pipe: nothing more is wanted from it.
            progress |= pump(fd, end, None, &mut buf).unwrap_or_else(|()| {
                *end = true;
                false
            });
        }
        if !reaped {
            reaped = !matches!(lock(&live.child).try_wait(), Ok(None));
        }
        if out_end && err_end && reaped {
            return;
        }
        if progress {
            pace.reset();
            if Instant::now() >= grace {
                return;
            }
        } else if !pace.wait(grace) {
            return;
        }
    }
}

/// Write `input` to `sin` (then close it), read both pipes to their end and wait for the exit, all before
/// `deadline`. `Err(None)`: the deadline came; `Err(Some(e))`: a pipe or the wait failed. The caller kills.
fn capture_all(
    live: &Live,
    mut sin: Option<std::process::ChildStdin>,
    out: &std::process::ChildStdout,
    err: &std::process::ChildStderr,
    input: &[u8],
    deadline: Instant,
) -> Result<Captured, Option<std::io::Error>> {
    use rustix::io::Errno;
    use std::io::Error;
    use std::os::fd::AsFd;
    let mut buf = vec![0u8; 65536];
    let (mut so, mut se): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
    let (mut out_end, mut err_end) = (false, false);
    let mut sent = 0usize;
    let mut pace = Pace::new();
    let status = loop {
        let mut progress = false;
        if let Some(pipe) = &sin {
            let rest = input.get(sent..).unwrap_or(&[]);
            if rest.is_empty() {
                sin = None; // all written: close stdin
            } else {
                match rustix::io::write(pipe, rest) {
                    Ok(n) => {
                        sent = sent.saturating_add(n);
                        progress = true;
                    }
                    Err(e) if e == Errno::INTR || e == Errno::AGAIN || e == Errno::WOULDBLOCK => {}
                    Err(e) if e == Errno::PIPE => sin = None, // the command closed its stdin
                    Err(e) => return Err(Some(Error::from(e))),
                }
            }
        }
        for (fd, end, data) in [
            (out.as_fd(), &mut out_end, &mut so),
            (err.as_fd(), &mut err_end, &mut se),
        ] {
            progress |= pump(fd, end, Some(data), &mut buf)
                .map_err(|()| Some(Error::other("command output could not be read")))?;
        }
        if out_end && err_end && sin.is_none() {
            match lock(&live.child).try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => {}
                Err(e) => return Err(Some(e)),
            }
        }
        if progress {
            pace.reset();
            if Instant::now() >= deadline {
                return Err(None);
            }
        } else if !pace.wait(deadline) {
            return Err(None);
        }
    };
    match returncode(status) {
        Some(rc) => Ok(Captured::Done {
            rc,
            stdout: so,
            stderr: se,
        }),
        None => Ok(Captured::Spawn(Error::other("no exit status"))),
    }
}

/// `run_bounded`'s result: (return code, stdout bytes, error text).
pub type Bounded = (Option<i32>, Vec<u8>, Option<String>);

fn bounded_err(text: &str) -> Bounded {
    (None, Vec::new(), Some(text.to_string()))
}

/// The child has ended (not reaped: `WNOWAIT`), so its status can be taken after the group is killed.
fn exited_unreaped(pid: u32) -> bool {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
    let Some(pid) = i32::try_from(pid)
        .ok()
        .filter(|p| *p > 0)
        .and_then(Pid::from_raw)
    else {
        return true;
    };
    let opts = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    match waitid(WaitId::Pid(pid), opts) {
        Ok(Some(_)) => true,
        Ok(None) => false,
        Err(_) => true, // nothing to wait for: the reap below tells
    }
}

/// `run_bounded(argv, timeout, max_bytes, cwd)`: a read-only command with bounded stdout and time, no shell, stdin
/// from /dev/null, stderr to /dev/null, in its own session; its whole process group is killed at the end. The
/// group joins the stop registry. Errors: "read command could not start", "read command timed out",
/// "read command exceeded N bytes", "read command output unavailable".
///
/// The Python runs the command under a small session-leader wrapper that reports the status: a target that
/// cannot be executed gives status 127, a command ended by a signal gives 1. Here the command leads its own
/// session, and its unreaped exit holds the group id until the group is killed. A failure of the launch itself
/// (descriptor limit, fork, the folder) is "could not start", as Python's failed Popen (R2a B3).
///
/// Reads never block and never take more than the remaining allowance plus one byte (R2a S1, as Python's
/// `os.read(fd, min(65536, max_bytes + 1 - size))`); no reader thread or descriptor outlives the call (S2).
pub fn run_bounded(argv: &[String], timeout: f64, max_bytes: usize, cwd: Option<&Path>) -> Bounded {
    let Some((prog, args)) = argv.split_first() else {
        // subprocess.call([]) fails inside the wrapper before it reports a status.
        return bounded_err("read command output unavailable");
    };
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    apply_env(&mut cmd, None);
    let mut child = match mm_sys::spawn_new_session(&mut cmd, cwd) {
        Ok(child) => child,
        Err(SpawnError::Exec(_)) => return (Some(127), Vec::new(), None), // the wrapper's `except OSError: rc=127`
        Err(SpawnError::Setup(_)) => return bounded_err("read command could not start"),
    };
    let stdout = child.stdout.take();
    let pid = child.id();
    let live = Arc::new(Live {
        child: Mutex::new(child),
        pid,
        group: Mutex::new(true),
    });
    register(&live);
    let result = match &stdout {
        Some(out) if rustix::io::ioctl_fionbio(out, true).is_ok() => {
            bounded_registered(&live, out, timeout, max_bytes)
        }
        _ => bounded_err("read command output unavailable"),
    };
    kill_owned_group(&live);
    let _ = wait_reap(&live, after(Duration::from_secs(1)));
    unregister(&live);
    drop(stdout);
    result
}

fn bounded_registered(live: &Live, out: &ChildStdout, timeout: f64, max_bytes: usize) -> Bounded {
    let deadline = after(duration(timeout));
    let mut chunks: Vec<u8> = Vec::new();
    let mut buf = vec![0u8; 65536];
    let mut pace = Pace::new();
    loop {
        let want = max_bytes
            .saturating_add(1)
            .saturating_sub(chunks.len())
            .clamp(1, buf.len());
        match read_some(out, buf.get_mut(..want).unwrap_or(&mut [])) {
            Got::Data(n) => {
                chunks.extend_from_slice(buf.get(..n).unwrap_or(&[]));
                if chunks.len() > max_bytes {
                    return bounded_err(&format!("read command exceeded {max_bytes} bytes"));
                }
                pace.reset();
                if Instant::now() >= deadline {
                    return bounded_err("read command timed out");
                }
            }
            Got::End => break,
            Got::Fail => return bounded_err("read command output unavailable"),
            Got::Empty => {
                if !pace.wait(deadline) {
                    return bounded_err("read command timed out");
                }
            }
        }
    }
    // The wrapper reports the status only after the command has ended; wait for that end within the deadline.
    let mut pace = Pace::new();
    while !exited_unreaped(live.pid) {
        if !pace.wait(deadline) {
            return bounded_err("read command timed out");
        }
    }
    // A stop that killed the group also killed the Python wrapper before it could report.
    if !kill_owned_group(live) {
        return bounded_err("read command output unavailable");
    }
    match wait_reap(live, after(Duration::from_secs(1))) {
        Some(st) => {
            let rc = st
                .code()
                .map_or(1, |c| if (0..=255).contains(&c) { c } else { 1 });
            (Some(rc), chunks, None)
        }
        None => bounded_err("read command output unavailable"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // kill_children reaches every registered command: these tests take turns.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn sv(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn run_returns_code_and_text() {
        let _turn = lock(&SERIAL);
        assert_eq!(
            run(
                &sv(&["/bin/sh", "-c", "printf 'a\\r\\nb\\rc'; exit 3"]),
                10.0,
                None
            ),
            (Some(3), "a\nb\nc".into())
        );
        assert_eq!(
            run(&sv(&["/nonexistent/cmd"]), 10.0, None),
            (None, String::new())
        );
        assert_eq!(run(&[], 10.0, None), (None, String::new()));
        assert_eq!(
            run(&sv(&["/bin/sh", "-c", "kill -9 $$"]), 10.0, None).0,
            Some(-9)
        );
        let env = [("MMX".to_string(), "1".to_string())];
        assert_eq!(
            run(
                &sv(&["/bin/sh", "-c", "printf \"$MMX$HOME\""]),
                10.0,
                Some(&env)
            )
            .1,
            "1"
        );
    }

    #[test]
    fn run_times_out_and_rejects_bad_utf8() {
        let _turn = lock(&SERIAL);
        let t = Instant::now();
        assert_eq!(
            run(&sv(&["/bin/sleep", "5"]), 0.2, None),
            (None, String::new())
        );
        assert!(t.elapsed() < Duration::from_secs(4));
        assert_eq!(
            run(&sv(&["/bin/sh", "-c", "printf '\\377'"]), 10.0, None),
            (None, String::new())
        );
    }

    #[test]
    fn capture_env_overlays_and_times_out_on_a_held_pipe() {
        // R4 B4: the overlay goes on top of the inherited environment; a descendant that holds the pipes after
        // the command's exit is a time out (Python's run(timeout) raises), never rc 0
        let _turn = lock(&SERIAL);
        let env = [("MM_R4_OVERLAY".to_string(), "x y".to_string())];
        match run_capture_env(
            &sv(&[
                "/bin/sh",
                "-c",
                "printf '%s:' \"$MM_R4_OVERLAY\"; printf '%s' \"$PATH\"",
            ]),
            10.0,
            None,
            None,
            &env,
        ) {
            Captured::Done { rc: 0, stdout, .. } => {
                let text = String::from_utf8(stdout).unwrap();
                assert!(text.starts_with("x y:") && text.len() > 4, "{text}");
            }
            other => panic!("{other:?}"),
        }
        let t = Instant::now();
        let got = run_capture_env(
            &sv(&["/bin/sh", "-c", "sleep 3 & printf done; exit 0"]),
            1.0,
            None,
            None,
            &[],
        );
        assert!(matches!(got, Captured::Timeout), "{got:?}");
        assert!(t.elapsed() < Duration::from_secs(8), "{:?}", t.elapsed());
    }

    #[test]
    fn run_overlay_keeps_the_inherited_environment() {
        // R4 B6: no std::env::vars copy (it panics on a name or value that is not UTF-8); the overlay goes on top
        let _turn = lock(&SERIAL);
        let (rc, out) = run_overlay(
            &sv(&[
                "/bin/sh",
                "-c",
                "printf '%s|%s' \"$MM_R4_X\" \"${PATH:+set}\"",
            ]),
            10.0,
            &[("MM_R4_X".to_string(), "v".to_string())],
        );
        assert_eq!((rc, out.as_str()), (Some(0), "v|set"));
    }

    #[test]
    fn run_times_out_while_the_command_writes_all_the_time() {
        // R4 B3: the deadline holds although every read gives data; the 5 s drain ends at its grace too, as the
        // `yes` processes outlive the killed shell and keep the pipe full
        let _turn = lock(&SERIAL);
        let t = Instant::now();
        assert_eq!(
            run(&sv(&["/bin/sh", "-c", "yes & yes & wait"]), 0.1, None),
            (None, String::new())
        );
        assert!(t.elapsed() < Duration::from_secs(9), "{:?}", t.elapsed());
    }

    #[test]
    fn bounded_reads_status_and_bytes() {
        let _turn = lock(&SERIAL);
        let (rc, out, err) = run_bounded(
            &sv(&["/bin/sh", "-c", "printf 'x\\377'; exit 4"]),
            10.0,
            100,
            None,
        );
        assert_eq!((rc, out, err), (Some(4), b"x\xff".to_vec(), None));
        assert_eq!(
            run_bounded(&sv(&["/nonexistent/cmd"]), 10.0, 100, None),
            (Some(127), Vec::new(), None)
        );
        assert_eq!(
            run_bounded(&sv(&["/bin/sh", "-c", "kill -9 $$"]), 10.0, 100, None).0,
            Some(1)
        );
        let dir = std::env::temp_dir();
        let (rc, out, _) = run_bounded(&sv(&["/bin/pwd"]), 10.0, 4096, Some(&dir));
        assert_eq!(rc, Some(0));
        assert!(!out.is_empty());
        assert_eq!(
            run_bounded(
                &sv(&["/bin/pwd"]),
                10.0,
                100,
                Some(Path::new("/nonexistent/dir"))
            ),
            bounded_err("read command could not start")
        );
    }

    #[test]
    fn bounded_limits_and_kills_the_group() {
        let _turn = lock(&SERIAL);
        assert_eq!(
            run_bounded(&sv(&["/bin/sh", "-c", "printf 0123456789"]), 10.0, 5, None),
            bounded_err("read command exceeded 5 bytes")
        );
        let t = Instant::now();
        // A background child keeps stdout open: only the time limit ends it, and the group kill reaps it.
        assert_eq!(
            run_bounded(
                &sv(&["/bin/sh", "-c", "sleep 30 & echo started"]),
                0.5,
                100,
                None
            ),
            bounded_err("read command timed out")
        );
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn bounded_setup_and_exec_failures_differ() {
        let _turn = lock(&SERIAL);
        // The target cannot be executed: the wrapper's 127.
        assert_eq!(
            run_bounded(&sv(&["/nonexistent/cmd"]), 10.0, 100, None),
            (Some(127), Vec::new(), None)
        );
        assert_eq!(
            run_bounded(&sv(&["/etc/hosts"]), 10.0, 100, None),
            (Some(127), Vec::new(), None)
        );
        // The launch cannot be set up: Python's failed Popen.
        let start = bounded_err("read command could not start");
        assert_eq!(
            run_bounded(
                &sv(&["/bin/pwd"]),
                10.0,
                100,
                Some(Path::new("/nonexistent/dir"))
            ),
            start
        );
        assert_eq!(
            run_bounded(&sv(&["/bin/pwd"]), 10.0, 100, Some(Path::new("/etc/hosts"))),
            start
        );
    }

    #[test]
    fn background_holder_of_stdout_ends_within_the_grace() {
        let _turn = lock(&SERIAL);
        let dir = std::env::temp_dir().join(format!("mm-c5-run-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pidfile = dir.join("bg.pid");
        let script = format!("sleep 3600 & echo $! > '{}'; exit 0", pidfile.display());
        let t = Instant::now();
        assert_eq!(
            run(&sv(&["/bin/sh", "-c", &script]), 0.1, None),
            (None, String::new())
        );
        let took = t.elapsed();
        let bg: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let _ = rustix::process::kill_process(
            rustix::process::Pid::from_raw(bg).unwrap(),
            rustix::process::Signal::KILL,
        );
        let _ = std::fs::remove_dir_all(&dir);
        assert!(took < Duration::from_secs(8), "{took:?}");
        assert!(lock(&LIVE).is_empty(), "nothing stays registered");
        // In its own session the whole group dies at the deadline.
        let t = Instant::now();
        assert_eq!(
            run_bounded(
                &sv(&["/bin/sh", "-c", "sleep 3600 & exit 0"]),
                0.3,
                100,
                None
            ),
            bounded_err("read command timed out")
        );
        assert!(t.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn bounded_reads_no_more_than_the_allowance() {
        let _turn = lock(&SERIAL);
        let t = Instant::now();
        assert_eq!(
            run_bounded(&sv(&["/usr/bin/yes"]), 10.0, 1000, None),
            bounded_err("read command exceeded 1000 bytes")
        );
        assert_eq!(
            run_bounded(&sv(&["/usr/bin/yes"]), 10.0, 0, None),
            bounded_err("read command exceeded 0 bytes")
        );
        assert!(t.elapsed() < Duration::from_secs(5));
        let (rc, out, err) = run_bounded(&sv(&["/bin/sh", "-c", "printf 12345"]), 10.0, 5, None);
        assert_eq!(
            (rc, out.len(), err),
            (Some(0), 5, None),
            "exactly the limit is fine"
        );
    }

    #[test]
    fn children_get_the_overrides() {
        let _turn = lock(&SERIAL);
        mm_base::paths::set_env("MM_C5_OVERLAY", "from-override");
        let show = sv(&["/bin/sh", "-c", "printf \"$MM_C5_OVERLAY\""]);
        assert_eq!(run(&show, 10.0, None).1, "from-override");
        let mine = [("MM_C5_OVERLAY".to_string(), "from-caller".to_string())];
        assert_eq!(
            run(&show, 10.0, Some(&mine)).1,
            "from-caller",
            "an explicit env wins"
        );
        let again = mm_base::paths::env_overrides();
        assert_eq!(
            run(&show, 10.0, Some(&again)).1,
            "from-override",
            "passing them again is harmless"
        );
        assert_eq!(run_bounded(&show, 10.0, 100, None).1, b"from-override");
    }

    #[test]
    fn kill_children_ends_a_running_command() {
        let _turn = lock(&SERIAL);
        let h = std::thread::spawn(|| run(&sv(&["/bin/sleep", "30"]), 60.0, None));
        let t = Instant::now();
        while lock(&LIVE).is_empty() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(kill_children() >= 1);
        let (rc, _) = h.join().unwrap();
        assert_eq!(rc, Some(-9));
    }

    fn done(c: Captured) -> (i32, String, String) {
        match c {
            Captured::Done { rc, stdout, stderr } => (
                rc,
                String::from_utf8_lossy(&stdout).into_owned(),
                String::from_utf8_lossy(&stderr).into_owned(),
            ),
            other => panic!("not Done: {other:?}"),
        }
    }

    /// Start `sh -c <script with BG>` where BG is a pid file; return the result, the time and whether the
    /// background holder was still alive (then kill it).
    fn with_holder(script: &str, timeout: f64, input: Option<&[u8]>) -> (Captured, Duration, bool) {
        let dir = std::env::temp_dir().join(format!("mm-c5-capture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pidfile = dir.join("bg.pid");
        let script = script.replace("BG", &format!("'{}'", pidfile.display()));
        let t = Instant::now();
        let c = run_capture(&sv(&["/bin/sh", "-c", &script]), timeout, None, input);
        let took = t.elapsed();
        let bg: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let bg = rustix::process::Pid::from_raw(bg).unwrap();
        let alive = rustix::process::test_kill_process(bg).is_ok();
        let _ = rustix::process::kill_process(bg, rustix::process::Signal::KILL);
        let _ = std::fs::remove_dir_all(&dir);
        (c, took, alive)
    }

    #[test]
    fn capture_reads_both_streams_and_the_code() {
        let _turn = lock(&SERIAL);
        let c = run_capture(
            &sv(&[
                "/bin/sh",
                "-c",
                "printf 'a\\r\\nb\\377'; printf 'oops\\n' >&2; exit 3",
            ]),
            10.0,
            None,
            None,
        );
        match c {
            Captured::Done { rc, stdout, stderr } => {
                assert_eq!(
                    (rc, stdout.as_slice(), stderr.as_slice()),
                    (3, &b"a\r\nb\xff"[..], &b"oops\n"[..])
                );
            }
            other => panic!("{other:?}"),
        }
        let big = run_capture(
            &sv(&[
                "/bin/sh",
                "-c",
                "head -c 300000 /dev/zero | tr '\\0' x; head -c 200000 /dev/zero | tr '\\0' y >&2",
            ]),
            20.0,
            None,
            None,
        );
        let (rc, out, err) = done(big);
        assert_eq!(
            (rc, out.len(), err.len()),
            (0, 300000, 200000),
            "both pipes drain together"
        );
        assert!(lock(&LIVE).is_empty(), "nothing stays registered");
    }

    #[test]
    fn capture_runs_in_cwd() {
        let _turn = lock(&SERIAL);
        let dir = std::env::temp_dir().canonicalize().unwrap();
        let (rc, out, _) = done(run_capture(&sv(&["/bin/pwd"]), 10.0, Some(&dir), None));
        assert_eq!((rc, out), (0, format!("{}\n", dir.display())));
        let missing = dir.join("mm-c5-no-such-folder");
        assert!(matches!(
            run_capture(&sv(&["/bin/pwd"]), 10.0, Some(&missing), None),
            Captured::Spawn(_)
        ));
    }

    #[test]
    fn capture_gets_the_overrides_only() {
        let _turn = lock(&SERIAL);
        mm_base::paths::set_env("MM_C5_OVERLAY", "from-override");
        let show = sv(&[
            "/bin/sh",
            "-c",
            "printf '%s %s' \"$MM_C5_OVERLAY\" \"${MM_C5_NEVER_SET-absent}\"",
        ]);
        assert_eq!(
            done(run_capture(&show, 10.0, None, None)).1,
            "from-override absent"
        );
    }

    #[test]
    fn capture_times_out_when_a_descendant_holds_a_pipe() {
        let _turn = lock(&SERIAL);
        for script in [
            "sleep 3600 & echo $! > BG; exit 0",
            "sleep 3600 >/dev/null & echo $! > BG; exit 0",
        ] {
            let (c, took, alive) = with_holder(script, 0.3, None);
            assert!(matches!(c, Captured::Timeout), "{script}: {c:?}");
            // The kill reaches the command; the drain then gives up after at most 5 s on the held pipe.
            assert!(took < Duration::from_secs(7), "{script}: {took:?}");
            assert!(alive, "{script}: only the command is killed, not its group");
        }
        let t = Instant::now();
        assert!(matches!(
            run_capture(&sv(&["/bin/sleep", "30"]), 0.2, None, None),
            Captured::Timeout
        ));
        assert!(
            t.elapsed() < Duration::from_secs(2),
            "a plain command ends at the kill"
        );
        assert!(lock(&LIVE).is_empty());
    }

    #[test]
    fn capture_start_failure_and_signal_exit() {
        let _turn = lock(&SERIAL);
        assert!(matches!(
            run_capture(&sv(&["/no/such/mm-c5-command"]), 10.0, None, None),
            Captured::Spawn(_)
        ));
        assert!(matches!(
            run_capture(&[], 10.0, None, None),
            Captured::Spawn(_)
        ));
        let (rc, out, _) = done(run_capture(
            &sv(&["/bin/sh", "-c", "printf x; kill -TERM $$"]),
            10.0,
            None,
            None,
        ));
        assert_eq!((rc, out.as_str()), (-15, "x"));
    }

    #[test]
    fn capture_writes_input_then_closes_stdin() {
        let _turn = lock(&SERIAL);
        // The request goes over stdin (C12's fetch worker); EOF follows the last byte.
        let c = run_capture(
            &sv(&["/bin/sh", "-c", "cat; printf done >&2"]),
            10.0,
            None,
            Some(b"{\"url\": \"x\"}\r\n\xff"),
        );
        match c {
            Captured::Done { rc, stdout, stderr } => assert_eq!(
                (rc, stdout.as_slice(), stderr.as_slice()),
                (0, &b"{\"url\": \"x\"}\r\n\xff"[..], &b"done"[..])
            ),
            other => panic!("{other:?}"),
        }
        // More input than a pipe holds, read only after a while: written under the deadline, never blocking.
        let big = vec![b'z'; 1 << 20];
        let (rc, out, _) = done(run_capture(
            &sv(&["/bin/sh", "-c", "sleep 0.2; wc -c | tr -d ' '"]),
            10.0,
            None,
            Some(&big),
        ));
        assert_eq!((rc, out.as_str()), (0, "1048576\n"));
        // A command that never reads its stdin and exits: the rest of the input is dropped (BrokenPipe).
        assert_eq!(
            done(run_capture(&sv(&["/usr/bin/true"]), 10.0, None, Some(&big))).0,
            0
        );
        // Empty input: stdin is closed at once.
        assert_eq!(
            done(run_capture(&sv(&["/bin/cat"]), 10.0, None, Some(b""))),
            (0, String::new(), String::new())
        );
    }

    #[test]
    fn capture_with_input_times_out_when_a_descendant_holds_stdout() {
        let _turn = lock(&SERIAL);
        let script = "read line; printf '%s' \"$line\"; sleep 3600 & echo $! > BG; exit 0";
        let (c, took, alive) = with_holder(script, 0.4, Some(b"request\n"));
        assert!(matches!(c, Captured::Timeout), "{c:?}");
        assert!(took < Duration::from_secs(7), "{took:?}");
        assert!(alive, "only the command is killed, not its group");
        // A command that never reads a large input and never exits: the deadline still holds.
        let t = Instant::now();
        let big = vec![b'z'; 1 << 20];
        assert!(matches!(
            run_capture(&sv(&["/bin/sleep", "30"]), 0.3, None, Some(&big)),
            Captured::Timeout
        ));
        assert!(t.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn kill_children_reaches_a_capture() {
        let _turn = lock(&SERIAL);
        let h = std::thread::spawn(|| run_capture(&sv(&["/bin/sleep", "30"]), 60.0, None, None));
        let t = Instant::now();
        while lock(&LIVE).is_empty() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(kill_children(), 1);
        assert_eq!(done(h.join().unwrap()).0, -9);
        assert!(t.elapsed() < Duration::from_secs(5));
    }
}
