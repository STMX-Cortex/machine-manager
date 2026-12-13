// SPDX-License-Identifier: Apache-2.0
//! `mmsuper.KernelStream`: a child `log stream` that reports the two memorystatus events; restarted when it ends (at
//! most once a minute). macOS only: where the platform has no `log` the supervisor starts no stream.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::deps::Obj;

/// The `log stream` predicate (mmsuper.KERNEL_PREDICATE).
pub const KERNEL_PREDICATE: &str = "sender == \"kernel\" AND eventMessage CONTAINS \"memorystatus\" AND \
     (eventMessage CONTAINS \"suspending\" OR eventMessage CONTAINS \"no paging space\")";

/// The fewest seconds between two starts of the child.
pub const RESTART_S: f64 = 60.0;

/// The argv of the stream for the platform's `log` command.
pub fn kernel_argv(log: &str) -> Vec<String> {
    [
        log,
        "stream",
        "--style",
        "ndjson",
        "--predicate",
        KERNEL_PREDICATE,
    ]
    .iter()
    .map(ToString::to_string)
    .collect()
}

/// The line parser (`mmread.parse_kernel_line`).
pub type Parser = Arc<dyn Fn(&str) -> Option<Obj> + Send + Sync>;
/// A clock (Python `time.time`).
pub type WallClock = Arc<dyn Fn() -> f64 + Send + Sync>;

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The running child, shared with [`KernelStop`] (the stop deadline ends it from another thread).
type Shared = Arc<Mutex<Option<Child>>>;

fn running(c: &mut Option<Child>) -> bool {
    c.as_mut()
        .is_some_and(|ch| matches!(ch.try_wait(), Ok(None)))
}

fn terminate(c: &mut Option<Child>) {
    if let Some(ch) = c.as_mut()
        && matches!(ch.try_wait(), Ok(None))
        && let Ok(pid) = i32::try_from(ch.id())
        && let Some(pid) = rustix::process::Pid::from_raw(pid)
    {
        // Python proc.terminate(): SIGTERM to our own child
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
        let _ = ch.try_wait();
    }
}

/// A handle that can end the stream's child from another thread.
#[derive(Clone)]
pub struct KernelStop(Shared);

impl std::fmt::Debug for KernelStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KernelStop")
    }
}

impl KernelStop {
    /// `KernelStream.stop()`.
    pub fn stop(&self) {
        terminate(&mut locked(&self.0));
    }
}

/// The kernel event stream.
pub struct KernelStream {
    pub argv: Vec<String>,
    child: Shared,
    tx: Sender<Obj>,
    rx: Receiver<Obj>,
    /// The time of the last start (0: never).
    pub started: f64,
    clock: WallClock,
    parse: Parser,
}

impl std::fmt::Debug for KernelStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KernelStream")
            .field("argv", &self.argv)
            .field("started", &self.started)
            .finish_non_exhaustive()
    }
}

/// Python text mode: universal newlines (a lone "\r" or "\r\n" ends a line, as "\n").
fn split_universal(line: &str) -> Vec<String> {
    if !line.contains('\r') {
        return vec![line.to_string()];
    }
    let t = line.replace("\r\n", "\n").replace('\r', "\n");
    t.split_inclusive('\n').map(ToString::to_string).collect()
}

impl KernelStream {
    /// A stream of `argv` (Python: `[KERNEL_LOG, "stream", ...]`), its lines parsed by `parse`.
    pub fn new(argv: Vec<String>, parse: Parser, clock: WallClock) -> Self {
        let (tx, rx) = channel();
        Self {
            argv,
            child: Arc::new(Mutex::new(None)),
            tx,
            rx,
            started: 0.0,
            clock,
            parse,
        }
    }

    /// A handle for [`KernelStop::stop`].
    pub fn stopper(&self) -> KernelStop {
        KernelStop(Arc::clone(&self.child))
    }

    /// The child runs, or it was started now; false when it is down and was started less than a minute ago, or it
    /// cannot start.
    pub fn ensure(&mut self) -> bool {
        let mut c = locked(&self.child);
        if running(&mut c) {
            return true;
        }
        let now = (self.clock)();
        if now - self.started < RESTART_S {
            return false;
        }
        self.started = now;
        let Some((prog, args)) = self.argv.split_first() else {
            *c = None;
            return false;
        };
        let spawned = Command::new(prog)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .envs(mm_base::paths::env_overrides())
            .spawn();
        let mut child = match spawned {
            Ok(ch) => ch,
            Err(_) => {
                *c = None;
                return false;
            }
        };
        let out = child.stdout.take();
        *c = Some(child);
        if let Some(out) = out {
            let tx = self.tx.clone();
            let parse = Arc::clone(&self.parse);
            let _ = std::thread::Builder::new()
                .name("mm-kernel-stream".into())
                .spawn(move || {
                    let mut r = BufReader::new(out);
                    let mut buf = Vec::new();
                    loop {
                        buf.clear();
                        match r.read_until(b'\n', &mut buf) {
                            Ok(0) | Err(_) => return,
                            Ok(_) => {}
                        }
                        let text = String::from_utf8_lossy(&buf);
                        for line in split_universal(&text) {
                            if let Some(ev) = parse(&line)
                                && tx.send(ev).is_err()
                            {
                                return;
                            }
                        }
                    }
                });
        }
        true
    }

    /// The child runs.
    pub fn alive(&self) -> bool {
        running(&mut locked(&self.child))
    }

    /// The events read since the last drain.
    pub fn drain(&self) -> Vec<Obj> {
        self.rx.try_iter().collect()
    }

    /// End the child (SIGTERM) when it runs.
    pub fn stop(&self) {
        terminate(&mut locked(&self.child));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::time::{Duration, Instant};

    fn parser() -> Parser {
        Arc::new(|line: &str| {
            line.starts_with("EV ").then(|| {
                let mut m = Obj::new();
                m.insert("line".into(), Value::String(line.to_string()));
                m
            })
        })
    }

    fn wait_for(mut cond: impl FnMut() -> bool) -> bool {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(10) {
            if cond() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn reads_events_and_restarts_at_most_once_a_minute() {
        let t = Arc::new(Mutex::new(1000.0_f64));
        let tc = Arc::clone(&t);
        let clock: WallClock = Arc::new(move || *locked(&tc));
        let argv: Vec<String> = [
            "/bin/sh",
            "-c",
            "printf 'EV one\\nnoise\\r\\nEV two\\rEV three\\n'",
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        let mut k = KernelStream::new(argv, parser(), clock);
        assert!(k.ensure());
        let mut got = Vec::new();
        assert!(wait_for(|| {
            got.extend(k.drain());
            got.len() >= 3
        }));
        let lines: Vec<Value> = got.iter().map(|e| e["line"].clone()).collect();
        assert_eq!(
            lines,
            vec![json!("EV one\n"), json!("EV two\n"), json!("EV three\n")]
        );
        assert!(wait_for(|| !k.alive()));
        assert!(
            !k.ensure(),
            "ended less than a minute after its start: no restart"
        );
        *locked(&t) += 60.0;
        assert!(k.ensure(), "restarted after a minute");
    }

    #[test]
    fn missing_program_and_stop() {
        let clock: WallClock = Arc::new(|| 5000.0);
        let mut k = KernelStream::new(
            vec!["/nonexistent/log".into()],
            parser(),
            Arc::clone(&clock),
        );
        assert!(!k.ensure());
        assert!(!k.alive());
        let mut s = KernelStream::new(vec!["/bin/sleep".into(), "30".into()], parser(), clock);
        assert!(s.ensure());
        assert!(s.alive());
        s.stopper().stop();
        assert!(wait_for(|| !s.alive()));
        s.stop();
    }

    #[test]
    fn argv_of_the_platform_log() {
        let a = kernel_argv("/usr/bin/log");
        assert_eq!(a.len(), 6);
        assert_eq!(a[5], KERNEL_PREDICATE);
        assert!(
            KERNEL_PREDICATE.starts_with(
                "sender == \"kernel\" AND eventMessage CONTAINS \"memorystatus\" AND ("
            )
        );
    }
}
