// SPDX-License-Identifier: Apache-2.0
//! Run vectors through a dispatcher and count, per function, pass, fail and not yet ported.
//!
//! A dispatcher answers `None` (no crate claims the function: not yet ported), `Some(Ok(value))` (compared with the
//! expected value, [`crate::compare::py_eq`]) or `Some(Err(text))` (an error: a failure). A panic is caught and is a
//! failure of that vector. Strict-type differences of a passing vector are warnings.

use crate::compare::{cut_json, py_eq, strict_diffs};
use crate::vectors::Vector;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::panic::{self, AssertUnwindSafe};

/// The answer of a dispatcher for one vector.
pub type Answer = Option<Result<Value, String>>;

/// How one vector went.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Python `==` holds; the strict-type differences, if any.
    Pass(Vec<String>),
    /// A wrong answer, an error or a panic: the reason.
    Fail(String),
    /// No crate claims the function.
    NotPorted,
}

/// Counts for one function.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Vectors that pass.
    pub pass: usize,
    /// Vectors that fail.
    pub fail: usize,
    /// Vectors of a function no crate claims.
    pub not_ported: usize,
    /// Strict-type differences of passing vectors (warnings).
    pub strict: usize,
}

impl Counts {
    fn add(&mut self, other: &Counts) {
        self.pass = self.pass.saturating_add(other.pass);
        self.fail = self.fail.saturating_add(other.fail);
        self.not_ported = self.not_ported.saturating_add(other.not_ported);
        self.strict = self.strict.saturating_add(other.strict);
    }

    /// Every vector counted (pass, fail and not yet ported).
    pub fn vectors(&self) -> usize {
        self.pass
            .saturating_add(self.fail)
            .saturating_add(self.not_ported)
    }
}

/// The result of a run.
#[derive(Debug, Clone, Default)]
pub struct Report {
    /// Counts per function, in name order.
    pub functions: BTreeMap<String, Counts>,
    /// One line per failed vector: `function/case: why`.
    pub failures: Vec<String>,
    /// One line per strict-type difference: `function/case: $.path: expected float 1.0, got int 1`.
    pub warnings: Vec<String>,
}

impl Report {
    /// The sums over all functions.
    pub fn total(&self) -> Counts {
        let mut t = Counts::default();
        for c in self.functions.values() {
            t.add(c);
        }
        t
    }

    /// The run fails on a failed vector; in strict mode also on a function no crate claims.
    pub fn failed(&self, strict: bool) -> bool {
        let t = self.total();
        t.fail > 0 || (strict && t.not_ported > 0)
    }

    /// The table: one row per function, then the totals, then the failures and the warnings.
    pub fn table(&self) -> String {
        let width = self
            .functions
            .keys()
            .map(|k| k.chars().count())
            .max()
            .unwrap_or(8)
            .max(8);
        let mut out = String::new();
        let row = |out: &mut String, name: &str, c: &Counts| {
            let _ = writeln!(
                out,
                "{name:<width$}  {:>5}  {:>5}  {:>11}  {:>6}",
                c.pass, c.fail, c.not_ported, c.strict
            );
        };
        let _ = writeln!(
            out,
            "{:<width$}  {:>5}  {:>5}  {:>11}  {:>6}",
            "function", "pass", "fail", "not ported", "strict"
        );
        for (name, c) in &self.functions {
            row(&mut out, name, c);
        }
        row(&mut out, "TOTAL", &self.total());
        for f in &self.failures {
            let _ = writeln!(out, "FAIL {f}");
        }
        for w in &self.warnings {
            let _ = writeln!(out, "STRICT {w}");
        }
        let t = self.total();
        let _ = writeln!(
            out,
            "vectors={} functions={} pass={} failed={} not_ported={} strict={}",
            t.vectors(),
            self.functions.len(),
            t.pass,
            t.fail,
            t.not_ported,
            t.strict
        );
        out
    }
}

/// The outcome of one answer.
pub fn judge(v: &Vector, answer: Answer) -> Outcome {
    match answer {
        None => Outcome::NotPorted,
        Some(Err(e)) => Outcome::Fail(format!("error {e}")),
        Some(Ok(got)) if py_eq(&got, &v.expected) => Outcome::Pass(strict_diffs(&v.expected, &got)),
        Some(Ok(got)) => Outcome::Fail(format!(
            "expected {} got {}",
            cut_json(&v.expected, 300),
            cut_json(&got, 300)
        )),
    }
}

fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "a panic".to_string()
    }
}

/// Run one vector; a panic is a failure.
pub fn run_one(v: &Vector, call: &dyn Fn(&Vector) -> Answer) -> Outcome {
    match panic::catch_unwind(AssertUnwindSafe(|| call(v))) {
        Ok(answer) => judge(v, answer),
        Err(p) => Outcome::Fail(format!("panic {}", panic_text(p.as_ref()))),
    }
}

/// Run every vector.
pub fn run(vectors: &[Vector], call: &dyn Fn(&Vector) -> Answer) -> Report {
    let mut report = Report::default();
    for v in vectors {
        let outcome = run_one(v, call);
        let c = report.functions.entry(v.function.clone()).or_default();
        match outcome {
            Outcome::Pass(strict) => {
                c.pass = c.pass.saturating_add(1);
                c.strict = c.strict.saturating_add(strict.len());
                report
                    .warnings
                    .extend(strict.into_iter().map(|s| format!("{}: {s}", v.name())));
            }
            Outcome::Fail(why) => {
                c.fail = c.fail.saturating_add(1);
                report.failures.push(format!("{}: {why}", v.name()));
            }
            Outcome::NotPorted => c.not_ported = c.not_ported.saturating_add(1),
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Map, json};

    fn vector(function: &str, case: &str, expected: Value) -> Vector {
        Vector {
            function: function.into(),
            case: case.into(),
            input: json!({"x": 1}),
            expected,
            settings: Map::new(),
        }
    }

    fn quiet<T>(f: impl FnOnce() -> T) -> T {
        let hook = panic::take_hook();
        panic::set_hook(Box::new(|_| {}));
        let out = f();
        panic::set_hook(hook);
        out
    }

    #[test]
    fn counts_pass_fail_not_ported_and_strict() {
        let vs = vec![
            vector("a", "1.json", json!(1.0)),
            vector("a", "2.json", json!([1, 2])),
            vector("b", "1.json", json!("x")),
            vector("c", "1.json", json!(null)),
            vector("d", "1.json", json!(0)),
        ];
        let call = |v: &Vector| -> Answer {
            match (v.function.as_str(), v.case.as_str()) {
                ("a", "1.json") => Some(Ok(json!(1))),
                ("a", _) => Some(Ok(json!([1, 3]))),
                ("b", _) => Some(Err("E_X what; fix: how".into())),
                ("d", _) => panic!("boom"),
                _ => None,
            }
        };
        let r = quiet(|| run(&vs, &call));
        assert_eq!(
            r.functions["a"],
            Counts {
                pass: 1,
                fail: 1,
                not_ported: 0,
                strict: 1
            }
        );
        assert_eq!(r.functions["b"].fail, 1);
        assert_eq!(r.functions["c"].not_ported, 1);
        assert_eq!(r.functions["d"].fail, 1);
        assert_eq!(
            r.total(),
            Counts {
                pass: 1,
                fail: 3,
                not_ported: 1,
                strict: 1
            }
        );
        assert_eq!(
            r.failures,
            [
                "a/2.json: expected [1,2] got [1,3]",
                "b/1.json: error E_X what; fix: how",
                "d/1.json: panic boom",
            ]
        );
        assert_eq!(r.warnings, ["a/1.json: $: expected float 1.0, got int 1"]);
        assert!(r.failed(false));
        let table = r.table();
        assert!(table.contains("FAIL d/1.json: panic boom"), "{table}");
        assert!(
            table.ends_with("vectors=5 functions=4 pass=1 failed=3 not_ported=1 strict=1\n"),
            "{table}"
        );
    }

    #[test]
    fn not_ported_fails_only_in_strict_mode() {
        let vs = vec![
            vector("a", "1.json", json!(1)),
            vector("b", "1.json", json!(2)),
        ];
        let call = |v: &Vector| -> Answer { (v.function == "a").then(|| Ok(json!(1))) };
        let r = run(&vs, &call);
        assert!(!r.failed(false));
        assert!(r.failed(true));
        let all = |_: &Vector| -> Answer { Some(Ok(json!(1))) };
        let r = run(&vs[..1], &all);
        assert!(!r.failed(true));
        assert!(r.warnings.is_empty());
    }

    #[test]
    fn long_values_cut_like_the_python_runner() {
        let v = vector("a", "1.json", json!("y".repeat(400)));
        match judge(&v, Some(Ok(json!("z")))) {
            Outcome::Fail(why) => {
                assert_eq!(why, format!("expected \"{} got \"z\"", "y".repeat(299)))
            }
            other => panic!("{other:?}"),
        }
    }
}
