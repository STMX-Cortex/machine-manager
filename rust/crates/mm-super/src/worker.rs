// SPDX-License-Identifier: Apache-2.0
//! `mmsuper.Worker`: one slow job at a time in a thread; its result is picked up by the loop. A failed job (an error
//! or a panic) is reported in `error`, never fatal.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use mm_base::py;

/// The longest error text kept (Python `repr(e)[:300]`).
pub const ERROR_MAX: i64 = 300;

#[derive(Debug)]
struct Slot<R> {
    result: Option<R>,
    error: Option<String>,
}

/// One slow job at a time in a thread.
#[derive(Debug)]
pub struct Worker<R> {
    slot: Arc<Mutex<Slot<R>>>,
    thread: Option<JoinHandle<()>>,
    /// The time of the last kick.
    pub started: Option<f64>,
}

impl<R> Default for Worker<R> {
    fn default() -> Self {
        Self {
            slot: Arc::new(Mutex::new(Slot {
                result: None,
                error: None,
            })),
            thread: None,
            started: None,
        }
    }
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The text of a caught panic.
pub fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        format!("panic: {s}")
    } else if let Some(s) = p.downcast_ref::<String>() {
        format!("panic: {s}")
    } else {
        "panic".to_string()
    }
}

impl<R: Send + 'static> Worker<R> {
    pub fn new() -> Self {
        Self::default()
    }

    /// The job's thread is running.
    pub fn busy(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Start `job` in a thread; false when one is still running (or no thread could start: then `error` says why).
    /// A job's `Err(text)` and a panic set `error` (cut to 300 characters); a good result clears it.
    pub fn kick<F>(&mut self, now: f64, job: F) -> bool
    where
        F: FnOnce() -> Result<R, String> + Send + 'static,
    {
        if self.busy() {
            return false;
        }
        self.started = Some(now);
        let slot = Arc::clone(&self.slot);
        let spawned = std::thread::Builder::new()
            .name("mm-worker".into())
            .spawn(move || {
                let got = catch_unwind(AssertUnwindSafe(job));
                let mut s = locked(&slot);
                match got {
                    Ok(Ok(r)) => {
                        s.result = Some(r);
                        s.error = None;
                    }
                    Ok(Err(e)) => s.error = Some(py::slice(&e, None, Some(ERROR_MAX)).to_string()),
                    Err(p) => {
                        let t = panic_text(p.as_ref());
                        s.error = Some(py::slice(&t, None, Some(ERROR_MAX)).to_string());
                    }
                }
            });
        match spawned {
            Ok(h) => {
                self.thread = Some(h);
                true
            }
            Err(e) => {
                locked(&self.slot).error = Some(format!("thread start failed: {e}"));
                false
            }
        }
    }

    /// The result, once (Python `take`).
    pub fn take(&self) -> Option<R> {
        locked(&self.slot).result.take()
    }

    /// The last job's error text, or None.
    pub fn error(&self) -> Option<String> {
        locked(&self.slot).error.clone()
    }

    /// Wait for the running job (tests).
    pub fn join(&mut self) {
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_error_and_panic() {
        let mut w: Worker<i64> = Worker::new();
        assert!(w.kick(1.0, || Ok(5)));
        w.join();
        assert_eq!(w.error(), None);
        assert_eq!(w.take(), Some(5));
        assert_eq!(w.take(), None);
        assert!(w.kick(2.0, || Err("x".repeat(400))));
        w.join();
        assert_eq!(w.error().map(|e| e.len()), Some(300));
        #[allow(clippy::panic)]
        let ok = w.kick(3.0, || panic!("planted"));
        assert!(ok);
        w.join();
        assert_eq!(w.error().as_deref(), Some("panic: planted"));
        assert!(w.kick(4.0, || Ok(1)));
        w.join();
        assert_eq!(w.error(), None);
        assert_eq!(w.started, Some(4.0));
    }

    #[test]
    fn one_job_at_a_time() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let mut w: Worker<i64> = Worker::new();
        assert!(w.kick(1.0, move || {
            let _ = rx.recv();
            Ok(1)
        }));
        assert!(w.busy());
        assert!(!w.kick(2.0, || Ok(2)));
        let _ = tx.send(());
        w.join();
        assert!(!w.busy());
        assert_eq!(w.take(), Some(1));
    }
}
