// SPDX-License-Identifier: Apache-2.0
//! `mmwatch`: the watchdog, one shot every schedule.watchdog_s (from launchd or a systemd timer).
//!
//! It checks the supervisor's status.json age, the memory guard's heartbeat and the queue sampler's age. A stale
//! supervisor gives an ACTION alert SELF_STALE and a restart through the platform's user service manager. After
//! `mm stop` (state/stopped.json) it restarts nothing and stays quiet. It writes no slots file and stops no process.
//! When the supervisor is stale over self.resume_paused_after_s (or stopped), it continues every process the pause
//! stopped; a state/paused.json that cannot be used names no pid: then it continues nothing and raises
//! WD:paused-file (PAUSED_FILE_BROKEN). Each run writes state/watchdog.stamp. With `restart` false it reports
//! problems and recovers recorded pauses without restarting the supervisor.

use mm_alerts::conditions::{CondExt, cond};
use mm_alerts::store::AlertStore;
use mm_base::{MmError, Settings, py};
use serde_json::{Map, Value};
use std::path::Path;

use crate::deps::{Deps, Obj};
use crate::files::{self, dpath, now_local};
use crate::pure::{f_of, opt_int};

/// The watchdog's own alert keys (its store clears only these).
pub const WATCH_SCOPE: [&str; 3] = ["SELF_STALE", "SELF_UNLOADED", "WD:"];

/// The service label: the profile's service.label_prefix (default com.example.machine-manager) + part.
pub fn label(profile: &Obj, part: &str) -> String {
    let prefix = match profile
        .get("service")
        .and_then(Value::as_object)
        .and_then(|s| s.get("label_prefix"))
    {
        Some(v) if py::truthy(v) => py::str_of(v),
        _ => mm_base::DEFAULT_LABEL_PREFIX.to_string(),
    };
    format!("{prefix}{part}")
}

/// How status.json reads: its age, missing, or unreadable (a control file: an error is never "missing").
#[derive(Debug, Clone, PartialEq)]
pub enum StatusAge {
    Age(f64),
    /// No file, or a record without a usable time (Python: `age = None`).
    Missing,
    /// The file is there but cannot be read or is not JSON. Python's read_json gives None here, so it counts as
    /// "no status.json": stale, and the watchdog restarts the supervisor (restarting mm is the recovery action).
    Unreadable(String),
}

/// The age of status.json at `now`.
pub fn status_age(file: &Path, now: f64) -> StatusAge {
    let bytes = match std::fs::read(file) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return StatusAge::Missing,
        Err(e) => return StatusAge::Unreadable(files::exc_name(&e).to_string()),
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return StatusAge::Unreadable("UnicodeDecodeError".into());
    };
    let v = match mm_base::pyjson::loads(&text) {
        Ok(v) => v,
        Err(e) => return StatusAge::Unreadable(e.code),
    };
    // float(st["time"]): a missing key, a wrong type or a bad text is "no age"
    let t = match v.as_object().and_then(|m| m.get("time")) {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => py::parse_float(s),
        Some(Value::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    };
    t.map_or(StatusAge::Missing, |t| StatusAge::Age(now - t))
}

fn log_line(line: &str) -> Result<(), MmError> {
    files::append(&dpath(&["state", "watchdog.log"])?, line)
}

/// `mmwatch.check(now, s, profile, restart)`: the problems found; raises and clears the watchdog's own alert keys.
pub fn check(
    now: f64,
    s: &Settings,
    profile: &Obj,
    restart: bool,
    deps: &Deps,
) -> Result<Vec<String>, MmError> {
    let mut problems = Vec::new();
    deps.recovery.stamp_watchdog(now)?; // the supervisor watches this stamp (WATCHDOG_STALE)
    let mid = mm_base::profile::machine_id(Some(profile));
    let mut store = AlertStore::new(s.clone(), &mm_base::paths::data_dir()?, mid)
        .with_clock(Box::new(move || now));
    store.begin();
    let stopped = dpath(&["state", "stopped.json"])?.exists();
    let st = status_age(&dpath(&["status.json"])?, now);
    let age = match &st {
        StatusAge::Age(a) => Some(*a),
        _ => None,
    };
    let limit = s.num("other.heartbeat_max_age_s")?;
    let resume_after = s.num("self.resume_paused_after_s")?;
    // a supervisor that died or hangs while it held a pause: continue every paused process
    let paused = deps.recovery.read_paused();
    let problem = crate::deps::paused_problem(&paused)?;
    let any = problem.is_some() || !paused?.is_empty();
    if (age.is_none_or(|a| a > resume_after) || stopped)
        && any
        && let Some(problem) = &problem
    {
        // fail closed: no pid can be known from it, so nothing is continued and the file is kept
        log_line(&format!(
            "{} paused record unusable ({problem}): nothing resumed, processes may still be stopped",
            now_local(now)?
        ))?;
        // only here (the supervisor is stale or stopped): no second alert while the supervisor raises its own;
        // finish() below clears it when the file is good or gone, or the supervisor is healthy again
        let (text, command) = mm_jobs::recover::paused_broken_alert(problem);
        store.raise_(
            &cond("WD:paused-file", "PAUSED_FILE_BROKEN", "ACTION", text).command(Some(command)),
        )?;
        problems.push(problem.clone());
    } else if (age.is_none_or(|a| a > resume_after) || stopped) && any {
        let why = format!(
            "watchdog: supervisor {}",
            if stopped { "stopped" } else { "stale" }
        );
        let got = deps.recovery.resume_paused(&why, Some(now), None)?;
        log_line(&format!(
            "{} resumed paused pids {}",
            now_local(now)?,
            crate::pure::pid_list(&got)
        ))?;
    }
    let refs = deps.recovery.start_ref(now)?;
    let grace = s.num("self.start_grace_s")?;
    let in_grace = refs.is_some_and(|r| now - r < grace);
    let stale = age.is_none_or(|a| a > limit);
    if !stopped && stale && in_grace {
        let since = refs.map_or(0.0, |r| now - r);
        log_line(&format!(
            "{} supervisor starting ({} s ago, grace {} s): no restart",
            now_local(now)?,
            py::fmt_f(since, 0),
            py::fmt_g(grace)
        ))?;
    }
    if !stopped && stale && !in_grace {
        let why = match &st {
            StatusAge::Age(a) => format!(
                "status.json {} s old (limit {} s)",
                py::fmt_f(*a, 0),
                py::fmt_g(limit)
            ),
            // Python: `age is None` for a missing file and for one read_json cannot read
            StatusAge::Missing | StatusAge::Unreadable(_) => "no status.json".to_string(),
        };
        let mut restarted = String::new();
        if restart && deps.host.service().is_some() {
            let l = label(profile, "");
            if deps.service.is_loaded(&l)? {
                let rc = deps.service.kickstart(&l);
                restarted = format!("; kickstart rc={}", opt_int(rc));
            } else {
                // kickstart needs a loaded service: load it again
                let rc = deps.service.bootstrap(&l)?;
                restarted = format!("; not loaded, bootstrap rc={}", opt_int(rc));
                store.raise_(
                    &cond(
                        "SELF_UNLOADED",
                        "SELF_UNLOADED",
                        "ACTION",
                        format!(
                            "the supervisor was not loaded; loaded it again (rc={})",
                            opt_int(rc)
                        ),
                    )
                    .command(Some("mm status".into())),
                )?;
            }
            log_line(&format!("{} {why}{restarted}", now_local(now)?))?;
        }
        store.raise_(
            &cond(
                "SELF_STALE",
                "SELF_STALE",
                "ACTION",
                format!("supervisor stale: {why}{restarted}; the launch gate is open"),
            )
            .command(Some("mm status".into())),
        )?;
        problems.push(why);
    }
    let mg: Map<String, Value> = profile
        .get("memory_guard")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(sf) = mg.get("state_file").filter(|v| py::truthy(v)) {
        let sw = files::read_json(Path::new(&mm_base::paths::expand(&py::str_of(sf), &[])))?;
        let key = mg
            .get("heartbeat_key")
            .map_or_else(|| "heartbeat_epoch".into(), py::str_of);
        let sw_age = match &sw {
            Some(Value::Object(m)) => Some(now - f_of(m.get(&key)).unwrap_or(0.0)),
            _ => None,
        };
        let max_age = f_of(mg.get("max_age_s")).unwrap_or(60.0);
        if sw_age.is_none_or(|a| a > max_age) {
            let why = format!(
                "memory guard heartbeat {}",
                sw_age.map_or_else(
                    || "missing".to_string(),
                    |a| format!("{} s old", py::fmt_f(a, 0))
                )
            );
            store.raise_(&cond(
                "WD:memory-guard",
                "GUARD_DOWN",
                "ACTION",
                format!("{why}: the memory guard may be down"),
            ))?;
            problems.push(why);
        }
    }
    if let Some(q) = deps.adapters.queue(profile)? {
        let ll_max = s.num("other.load_log_max_age_s")?;
        let la = std::fs::metadata(q.sample_log())
            .and_then(|m| m.modified())
            .ok()
            .map(|t| {
                now - t
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0.0, |d| d.as_secs_f64())
            });
        if la.is_none_or(|a| a > ll_max) {
            let why = format!(
                "queue sampler {}",
                la.map_or_else(
                    || "missing".to_string(),
                    |a| format!("{} s old", py::fmt_f(a, 0))
                )
            );
            store.raise_(&cond(
                "WD:queue-sampler",
                "SOURCE_STALE",
                "ATTENTION",
                format!("{why}: the load sampler may be down"),
            ))?;
            problems.push(why);
        }
    }
    store.finish(Some(&WATCH_SCOPE), &[])?;
    Ok(problems)
}
