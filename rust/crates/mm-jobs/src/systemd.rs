// SPDX-License-Identifier: Apache-2.0
//! `core/mmsystemd.py`: per-user systemd units and bounded control commands. Nothing is touched until a function
//! runs. MM_SYSTEMCTL is the fixture command; a real install uses `systemctl --user` and never sudo.
//! Also `mminstall.launchctl` (the macOS service command, MM_LAUNCHCTL in tests), which the CLI and the supervisor
//! share.

use std::path::{Path, PathBuf};

use mm_base::MmError;
use mm_base::paths;

use crate::outside::Outside;

/// The time limit of every systemctl and launchctl call (seconds).
pub const CONTROL_TIMEOUT_S: f64 = 30.0;

/// Unit files as (file name, content), in order.
pub type OrderedUnits = Vec<(String, String)>;

/// `mmsystemd.directory()`: `$XDG_CONFIG_HOME/systemd/user` (an absolute XDG_CONFIG_HOME only), else
/// `~/.config/systemd/user`.
pub fn directory() -> PathBuf {
    let config = paths::env_var("XDG_CONFIG_HOME").unwrap_or_default();
    let base = if config.starts_with('/') {
        config
    } else {
        paths::expanduser("~/.config")
    };
    PathBuf::from(paths::join(&paths::join(&base, "systemd"), "user"))
}

/// `mmsystemd.valid_label(label)`: `[A-Za-z0-9][A-Za-z0-9_.-]{0,179}`, else E_PROFILE.
pub fn valid_label(label: &str) -> Result<&str, MmError> {
    let mut chars = label.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
    let rest: Vec<char> = chars.collect();
    let rest_ok = rest.len() <= 179
        && rest
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if first_ok && rest_ok {
        Ok(label)
    } else {
        Err(MmError::new(
            "E_PROFILE",
            "invalid systemd service label",
            "use letters, digits, dots, - and _",
        ))
    }
}

/// The systemctl program: MM_SYSTEMCTL, else `systemctl` (found on PATH).
pub fn systemctl() -> String {
    paths::env_var("MM_SYSTEMCTL").unwrap_or_else(|| "systemctl".into())
}

/// `mmsystemd.control(*args)`: `systemctl --user <args>` with a 30 s limit: (rc, stdout).
pub fn control(out: &dyn Outside, args: &[&str]) -> (Option<i32>, String) {
    let mut argv = vec![systemctl(), "--user".to_string()];
    argv.extend(args.iter().map(|a| (*a).to_string()));
    out.run(&argv, CONTROL_TIMEOUT_S, &[])
}

/// `mmsystemd.quoted(value, exec_word)`: a double-quoted systemd word (`\`, `"`, line ends and `%` escaped; `$`
/// too in an Exec line).
pub fn quoted(value: &str, exec_word: bool) -> String {
    let mut v = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    v = v.replace('%', "%%");
    if exec_word {
        v = v.replace('$', "$$");
    }
    format!("\"{v}\"")
}

/// `mmsystemd.command(argv)`: each word quoted for an Exec line.
pub fn command(argv: &[String]) -> String {
    argv.iter()
        .map(|a| quoted(a, true))
        .collect::<Vec<_>>()
        .join(" ")
}

/// `mmsystemd.units(sup, wd, argv, env, interval, timeout)`: the three unit files (name, content), in the
/// Python's order: the supervisor service, the watchdog service, the watchdog timer. `env` keeps its order.
pub fn units(
    sup: &str,
    wd: &str,
    argv: &[String],
    env: &[(String, String)],
    interval: i64,
    timeout: i64,
) -> Result<OrderedUnits, MmError> {
    valid_label(sup)?;
    valid_label(wd)?;
    let environment = env
        .iter()
        .map(|(k, v)| format!("Environment={}", quoted(&format!("{k}={v}"), false)))
        .collect::<Vec<_>>()
        .join("\n");
    let common = format!("{environment}\nTimeoutStopSec={timeout}s\n");
    let with = |extra: &str| {
        let mut a = argv.to_vec();
        a.push(extra.to_string());
        a
    };
    let mut run = argv.to_vec();
    run.push("run".into());
    run.push("--allow-live-slots".into());
    let supervisor = format!(
        "[Unit]\nDescription=machine-manager supervisor\nStartLimitIntervalSec=0\n[Service]\nType=simple\n{common}\
         ExecStart={}\nExecStopPost={}\nRestart=always\nRestartSec=10s\nKillMode=control-group\n[Install]\n\
         WantedBy=default.target\n",
        command(&run),
        command(&with("recover-paused")),
    );
    let watchdog = format!(
        "[Unit]\nDescription=machine-manager watchdog\n[Service]\nType=oneshot\n{common}ExecStart={}\n\
         SuccessExitStatus=1\n",
        command(&with("watchdog")),
    );
    let timer = format!(
        "[Unit]\nDescription=machine-manager watchdog timer\n[Timer]\nOnActiveSec=1s\nOnUnitActiveSec={interval}s\n\
         AccuracySec=1s\nUnit={wd}.service\n[Install]\nWantedBy=timers.target\n"
    );
    Ok(vec![
        (format!("{sup}.service"), supervisor),
        (format!("{wd}.service"), watchdog),
        (format!("{wd}.timer"), timer),
    ])
}

/// `mmsystemd.unit(label)`: `<label>.timer` when that unit file exists in [`directory`], else `<label>.service`.
pub fn unit(label: &str) -> Result<String, MmError> {
    valid_label(label)?;
    let timer = directory().join(format!("{label}.timer"));
    Ok(if is_file(&timer) {
        format!("{label}.timer")
    } else {
        format!("{label}.service")
    })
}

fn is_file(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file())
}

/// `mmsystemd.loaded(label)`: `is-active --quiet` answers 0.
pub fn loaded(out: &dyn Outside, label: &str) -> Result<bool, MmError> {
    let u = unit(label)?;
    Ok(control(out, &["is-active", "--quiet", &u]).0 == Some(0))
}

/// `mmsystemd.start(label)`: `enable --now <unit>`; its rc.
pub fn start(out: &dyn Outside, label: &str) -> Result<Option<i32>, MmError> {
    let u = unit(label)?;
    Ok(control(out, &["enable", "--now", &u]).0)
}

/// `mmsystemd.stop(label)`: `disable --now <unit>`; for a timer also `stop <label>.service`. The first failing rc.
pub fn stop(out: &dyn Outside, label: &str) -> Result<Option<i32>, MmError> {
    let target = unit(label)?;
    let rc = control(out, &["disable", "--now", &target]).0;
    if target.ends_with(".timer") {
        let other = control(out, &["stop", &format!("{label}.service")]).0;
        // Python `rc if rc else other`: a failing rc (not 0, and None counts as false) wins
        return Ok(if rc.is_some_and(|r| r != 0) {
            rc
        } else {
            other
        });
    }
    Ok(rc)
}

/// `mmsystemd.restart(label)`: `restart <label>.service` (a watchdog's timer keeps running; its check runs now).
pub fn restart(out: &dyn Outside, label: &str) -> Option<i32> {
    control(out, &["restart", &format!("{label}.service")]).0
}

/// `mminstall.launchctl(args)`: (rc, output) of launchctl (MM_LAUNCHCTL, else /bin/launchctl) with a 30 s limit;
/// (None, "") without running anything where the platform has no launchd.
pub fn launchctl(out: &dyn Outside, args: &[&str]) -> (Option<i32>, String) {
    if out.service() != "launchd" {
        return (None, String::new());
    }
    let exe = paths::env_var("MM_LAUNCHCTL").unwrap_or_else(|| "/bin/launchctl".into());
    let mut argv = vec![exe];
    argv.extend(args.iter().map(|a| (*a).to_string()));
    out.run(&argv, CONTROL_TIMEOUT_S, &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(quoted("a\"b\\c%d$e\nf", false), "\"a\\\"b\\\\c%%d$e\\nf\"");
        assert_eq!(quoted("$x", true), "\"$$x\"");
        assert_eq!(command(&["/a b".into(), "x%".into()]), "\"/a b\" \"x%%\"");
    }

    #[test]
    fn labels() {
        assert!(valid_label("com.example.mm-watchdog").is_ok());
        assert!(valid_label("").is_err());
        assert!(valid_label("-x").is_err());
        assert!(valid_label("a/b").is_err());
        assert!(valid_label(&"a".repeat(180)).is_ok());
        assert!(valid_label(&"a".repeat(181)).is_err());
        assert_eq!(
            valid_label("a b").unwrap_err().to_string(),
            "E_PROFILE invalid systemd service label; fix: use letters, digits, dots, - and _"
        );
    }
}
