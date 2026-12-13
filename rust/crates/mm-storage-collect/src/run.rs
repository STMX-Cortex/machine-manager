// SPDX-License-Identifier: Apache-2.0
//! `mmread.run_bounded(argv, timeout, max_bytes)` for the collectors: `mm_read::run_bounded` (C5), with the
//! storage reason of its error text.

/// The result of `run_bounded`: `(rc, stdout, error)` as in Python.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bounded {
    /// The exit code (0..=255; a signal is 1; a command that cannot start is 127), `None` on an error.
    pub rc: Option<i32>,
    /// The output (empty on an error).
    pub out: Vec<u8>,
    /// `read command timed out`, `read command exceeded N bytes`, `read command output unavailable` or
    /// `read command could not start`.
    pub error: Option<String>,
}

impl Bounded {
    /// The storage reason of a failed run, as every collector maps it: `timed out` -> `timeout`, `exceeded` ->
    /// `truncated`, any other error -> `read_failed`.
    pub fn reason(&self) -> Option<&'static str> {
        let e = self.error.as_deref()?;
        Some(if e.contains("timed out") {
            "timeout"
        } else if e.contains("exceeded") {
            "truncated"
        } else {
            "read_failed"
        })
    }
}

/// Run `argv` with at most `timeout_s` seconds and `max_bytes` bytes of stdout (`mm_read::run_bounded`).
pub fn run_bounded(argv: &[String], timeout_s: f64, max_bytes: usize) -> Bounded {
    let (rc, out, error) = mm_read::run_bounded(argv, timeout_s, max_bytes, None);
    Bounded { rc, out, error }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn sv(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn output_status_and_bounds() {
        let ok = run_bounded(&sv(&["/bin/sh", "-c", "printf hello; exit 3"]), 5.0, 100);
        assert_eq!(
            ok,
            Bounded {
                rc: Some(3),
                out: b"hello".to_vec(),
                error: None
            }
        );
        let big = run_bounded(&sv(&["/bin/sh", "-c", "printf 0123456789"]), 5.0, 4);
        assert_eq!(big.error.as_deref(), Some("read command exceeded 4 bytes"));
        assert_eq!(big.reason(), Some("truncated"));
        let missing = run_bounded(&sv(&["/nonexistent/command"]), 5.0, 100);
        assert_eq!((missing.rc, missing.error), (Some(127), None));
        let killed = run_bounded(&sv(&["/bin/sh", "-c", "kill -9 $$"]), 5.0, 100);
        assert_eq!(killed.rc, Some(1));
    }

    #[test]
    fn a_stuck_command_and_its_children_time_out() {
        let started = Instant::now();
        let slow = run_bounded(&sv(&["/bin/sh", "-c", "sleep 30 & sleep 30"]), 0.3, 100);
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_eq!(slow.error.as_deref(), Some("read command timed out"));
        assert_eq!(slow.reason(), Some("timeout"));
        assert!(slow.out.is_empty());
    }
}
