// SPDX-License-Identifier: Apache-2.0
//! `mm drill memory [--step-mb N] [--limit-s S]` over mm_jobs::drill (macOS only: mm_plat::refusal).

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use mm_base::{MmError, paths, py};
use mm_jobs::drill::{self, Child, DrillHooks, DrillOpts, Holder};
use serde_json::{Map, Number, Value, json};

use crate::cli::{Args, emit, err, kv, kv_map, say, settings};
use crate::install::job_err;

/// `cmd_drill(args, as_json, profile)`.
pub fn cmd_drill(
    args: &mut Args,
    as_json: bool,
    profile: &Map<String, Value>,
) -> Result<i32, MmError> {
    if args.first() != Some("memory") {
        return Ok(err(
            "E_USAGE",
            "drill memory [--step-mb N] [--limit-s S]",
            "mm help",
        ));
    }
    let s = settings(true)?;
    let queue = mm_adapters::queue(profile)?;
    let step_mb = match args.opt_int_exact("--step-mb")? {
        None => 512,
        // a declared restriction: Python takes any int here
        Some(n) => n.as_i64().ok_or_else(|| {
            MmError::new(
                "E_RANGE",
                format!("--step-mb {} is beyond the 64-bit range", n.text()),
                "mm drill memory --step-mb 512",
            )
        })?,
    };
    let time_limit_s = match args.opt_float("--limit-s", None)? {
        None => Number::from(900),
        Some(f) => match mm_base::pyjson::float_value(f)? {
            Value::Number(n) => n,
            _ => Number::from(900),
        },
    };
    let opts = DrillOpts {
        step_mb,
        time_limit_s,
        ..DrillOpts::default()
    };
    // SIGTERM and Ctrl-C end the drill cleanly (Python: the SIGTERM handler and KeyboardInterrupt)
    let flag = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        let _ = signal_hook::flag::register(sig, Arc::clone(&flag));
    }
    let out: &dyn mm_jobs::Outside = &mm_jobs::SYSTEM;
    let qread = |now: f64| -> Result<Map<String, Value>, mm_jobs::JobError> {
        let Some(q) = &queue else {
            return Ok(Map::new());
        };
        match q.read(now) {
            Ok(r) => match r.to_value() {
                Value::Object(m) => Ok(m),
                _ => Ok(Map::new()),
            },
            Err(e) => Err(mm_jobs::JobError::os(&e, None)),
        }
    };
    let alerts_log = paths::path(&["alerts.jsonl"])?;
    let sleep_flag = Arc::clone(&flag);
    let hooks = DrillHooks {
        reader: Box::new(move |now| drill::live_reader(out, now)),
        child_factory: Box::new(|| {
            let argv = drill::child_argv()?;
            Ok(Box::new(Child::spawn(&argv)?) as Box<dyn Holder>)
        }),
        clock: Box::new(mm_base::time::now),
        sleep: Box::new(move |secs| drill::interruptible_sleep(&sleep_flag, secs)),
        pushed: Box::new(move || {
            Ok(mm_alerts::read_pushed(0, &alerts_log, 256 << 10)
                .into_iter()
                .map(Value::Object)
                .collect())
        }),
        probe: Box::new(|start| {
            let session = format!(
                "drill-probe-{}",
                py::fmt_d(start.trunc()).unwrap_or_default()
            );
            Ok(
                mm_adapters::hook::take_unseen(&session, 2, mm_base::time::now())?
                    .into_iter()
                    .map(Value::Object)
                    .collect(),
            )
        }),
        interrupted: &flag,
    };
    let q: Option<&drill::QueueRead<'_>> = if queue.is_some() { Some(&qread) } else { None };
    let rec = drill::run(profile, &s, q, &opts, out, hooks).map_err(job_err)?;
    if let Some(r) = rec.get("refused") {
        say(&py::str_of(r));
        return Ok(2);
    }
    let g = |k: &str| rec.get(k).cloned().unwrap_or(Value::Null);
    let steps = match rec.get("steps") {
        Some(Value::Array(a)) => a.len(),
        _ => 0,
    };
    let checks = match rec.get("checks") {
        Some(Value::Object(c)) => c.clone(),
        _ => Map::new(),
    };
    let lines = vec![
        kv(&[
            ("passed", g("passed")),
            ("stop", g("stop_reason")),
            ("steps", json!(steps)),
            ("file", g("file")),
        ]),
        kv_map(&checks, false),
    ];
    let passed = rec.get("passed").is_some_and(py::truthy);
    emit(as_json, &Value::Object(rec), &lines);
    Ok(if passed { 0 } else { 1 })
}
