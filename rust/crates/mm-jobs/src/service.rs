// SPDX-License-Identifier: Apache-2.0
//! `mminstall`'s service control: launchctl (macOS, `MM_LAUNCHCTL` in tests) or the systemd user units (Linux,
//! [`crate::systemd`]). install/stop/start/rollback (C11) and the supervisor (C7) call these; the same argv, the
//! same 30 s limit and the same return codes as the Python.

use std::path::PathBuf;
use std::time::Duration;

use mm_base::{DEFAULT_LABEL_PREFIX, MmError, paths, py};
use serde_json::{Map, Value};

use crate::error::JobError;
use crate::outside::Outside;
use crate::systemd;

/// The tries and the wait between them of [`bootstrap`] (`mminstall.bootstrap(label, tries=10, wait_s=1.0)`).
pub const BOOTSTRAP_TRIES: u32 = 10;
pub const BOOTSTRAP_WAIT_S: f64 = 1.0;

/// `mminstall.launchctl(args)`: (rc, output) of launchctl (MM_LAUNCHCTL, else /bin/launchctl), 30 s limit; (None, "")
/// without running anything where the platform has no launchd.
pub fn launchctl(out: &dyn Outside, args: &[&str]) -> (Option<i32>, String) {
    systemd::launchctl(out, args)
}

fn uid() -> u32 {
    rustix::process::getuid().as_raw()
}

/// `gui/<uid>/<label>`.
fn target(label: &str) -> String {
    format!("gui/{}/{label}", uid())
}

/// `mminstall.agents_dir()`: the systemd user folder, or ~/Library/LaunchAgents.
pub fn agents_dir(out: &dyn Outside) -> PathBuf {
    if out.service() == "systemd" {
        return systemd::directory();
    }
    PathBuf::from(paths::expanduser("~"))
        .join("Library")
        .join("LaunchAgents")
}

/// `mminstall.labels(profile)`: (supervisor, watchdog) labels: `service.label_prefix` (a false value: the default)
/// and `<prefix>-watchdog`. The Python raises KeyError without a `service` table, AttributeError when it is no
/// table, TypeError when the prefix is no string.
pub fn labels(profile: &Map<String, Value>) -> Result<(String, String), JobError> {
    let svc = profile
        .get("service")
        .ok_or_else(|| JobError::key("service"))?;
    let Value::Object(svc) = svc else {
        return Err(JobError::new(
            "AttributeError",
            format!("'{}' object has no attribute 'get'", py_type(svc)),
        ));
    };
    let p = match svc.get("label_prefix") {
        Some(v) if py::truthy(v) => match v {
            Value::String(s) => s.clone(),
            other => {
                return Err(JobError::type_error(format!(
                    "unsupported operand type(s) for +: '{}' and 'str'",
                    py_type(other)
                )));
            }
        },
        _ => DEFAULT_LABEL_PREFIX.to_string(),
    };
    let wd = format!("{p}-watchdog");
    Ok((p, wd))
}

fn py_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `mminstall.is_loaded(label)`: systemd `is-active`; launchctl `print gui/<uid>/<label>` answers 0 (113 = not loaded).
pub fn is_loaded(out: &dyn Outside, label: &str) -> Result<bool, MmError> {
    if out.service() == "systemd" {
        return systemd::loaded(out, label);
    }
    Ok(launchctl(out, &["print", &target(label)]).0 == Some(0))
}

/// `mminstall.unload(label)`. systemd: `stop`; when that fails and the unit is ours (a .service or .timer file) or
/// still active, E_STOP; a failure for a unit that is not ours counts as 0. launchd: `bootout gui/<uid>/<label>`.
pub fn unload(out: &dyn Outside, label: &str) -> Result<Option<i32>, MmError> {
    if out.service() == "systemd" {
        let rc = systemd::stop(out, label)?;
        let dir = agents_dir(out);
        let owned = [".service", ".timer"]
            .iter()
            .any(|s| crate::pathx::exists(dir.join(format!("{label}{s}"))));
        let failed = rc != Some(0);
        // Python `owned or mmsystemd.loaded(label)`: loaded runs only when the unit is not ours
        if failed && (owned || systemd::loaded(out, label)?) {
            return Err(MmError::new(
                "E_STOP",
                format!("systemd could not stop {label} (rc={})", rc_word(rc)),
                "check systemctl --user status; unit files were kept",
            ));
        }
        return Ok(if failed && !owned { Some(0) } else { rc });
    }
    Ok(launchctl(out, &["bootout", &target(label)]).0)
}

/// `%s` of an rc: the number or None.
fn rc_word(rc: Option<i32>) -> String {
    rc.map_or_else(|| "None".into(), |r| r.to_string())
}

/// `mminstall.kickstart(label)`: systemd `restart <label>.service`; launchctl `kickstart -k gui/<uid>/<label>`.
pub fn kickstart(out: &dyn Outside, label: &str) -> Option<i32> {
    if out.service() == "systemd" {
        return systemd::restart(out, label);
    }
    launchctl(out, &["kickstart", "-k", &target(label)]).0
}

/// `mminstall.bootstrap(label)` with the Python's 10 tries, 1 s apart.
pub fn bootstrap(out: &dyn Outside, label: &str) -> Result<Option<i32>, MmError> {
    bootstrap_with(
        out,
        label,
        BOOTSTRAP_TRIES,
        &mut |s| {
            std::thread::sleep(Duration::from_secs_f64(s));
        },
        BOOTSTRAP_WAIT_S,
    )
}

/// `mminstall.bootstrap(label, tries, wait_s)`: systemd `enable --now`; launchd `bootstrap gui/<uid> <plist>`, retried
/// after each failure (a bootout ends a service in the background), the wait also after the last try; at the end a
/// loaded service counts as done. The last rc (0 = loaded).
pub fn bootstrap_with(
    out: &dyn Outside,
    label: &str,
    tries: u32,
    sleep: &mut dyn FnMut(f64),
    wait_s: f64,
) -> Result<Option<i32>, MmError> {
    if out.service() == "systemd" {
        return systemd::start(out, label);
    }
    let f = agents_dir(out).join(format!("{label}.plist"));
    let f = f.to_string_lossy().into_owned();
    let domain = format!("gui/{}", uid());
    let mut rc = None;
    for _ in 0..tries {
        rc = launchctl(out, &["bootstrap", &domain, &f]).0;
        if rc == Some(0) {
            return Ok(Some(0));
        }
        sleep(wait_s);
    }
    Ok(if is_loaded(out, label)? { Some(0) } else { rc })
}
