// SPDX-License-Identifier: Apache-2.0
//! The setup verbs (core/mminstall.py and bin/mm): init, selftest; check, install, stop, start, rollback follow.

use std::path::{Path, PathBuf};

use mm_base::{MmError, paths, py};
use serde_json::json;

use crate::cli::{Args, kv, say};

/// `mminstall.MINIMAL_PROFILE` (after `.format(name=...)`: `{{36}}` is `{36}`).
pub const MINIMAL_PROFILE: &str = r#"# machine-manager profile. Only `name` is required; every other value has a documented default
# (README.md, "Profile"). The tool reads this file and never writes it.

name = "{name}"

# [names]                      # words used in alert texts
# owner = "the owner"
# recipient = "the recipient"

# [service]
# label_prefix = "com.example.machine-manager"   # LaunchAgent labels: <prefix> and <prefix>-watchdog

# [queue]                      # a slot queue to watch and control (adapter "fifo-gates")
# adapter = "fifo-gates"
# dir = "/path/to/queue"
# launcher = "run-queued.py"

# [delivery]                   # warnings into one Claude Code session (adapter "claude-code-hook")
# adapter = "claude-code-hook"
# recipient_file = "/path/to/state.md"
# recipient_regex = "Session: ([0-9a-f-]{36})"
# settings_file = "/path/to/.claude/settings.local.json"
"#;

/// `mminstall.SETTINGS_HEAD`.
pub const SETTINGS_HEAD: &str = "# machine-manager settings overrides for this data folder: only the keys you change.
# Defaults and units: settings.default.toml in the code. `mm check` validates; the tool never writes this file.

# [mode]
# observe = true
";

fn os_err(what: &str, p: &Path, e: &std::io::Error) -> MmError {
    MmError::new(
        "E_WRITE",
        format!("cannot {what} {}: {}", p.to_string_lossy(), e.kind()),
        "check that the folder is writable",
    )
}

/// `mminstall.init(name, folder)`: a minimal profile `<folder or ./>/<name>.toml` and an empty settings file in its
/// data folder. Never overwrites. Returns (profile file, data folder).
pub fn init_files(name: Option<&str>, folder: Option<&str>) -> Result<(String, PathBuf), MmError> {
    let ok = name.is_some_and(|n| {
        !n.is_empty() && n.chars().all(|c| py::is_alnum(c) || c == '-' || c == '_')
    });
    let Some(name) = name.filter(|_| ok) else {
        let shown = name.map_or_else(|| "None".to_string(), py::repr_str);
        return Err(MmError::new(
            "E_USAGE",
            format!("bad profile name {shown}"),
            "use letters, digits, - and _",
        ));
    };
    let cwd = std::env::current_dir()
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_else(|_| ".".to_string());
    let base = match folder {
        Some(f) if !f.is_empty() => f.to_string(),
        _ => cwd,
    };
    let f = paths::abspath(&paths::join(&base, &format!("{name}.toml")));
    let fp = PathBuf::from(&f);
    if std::fs::symlink_metadata(&fp).is_ok() && fp.exists() {
        return Err(MmError::new(
            "E_EXISTS",
            format!("profile exists: {f}"),
            "edit it, or choose another name",
        ));
    }
    if let Some(dir) = fp.parent() {
        std::fs::create_dir_all(dir).map_err(|e| os_err("make", dir, &e))?;
    }
    std::fs::write(&fp, MINIMAL_PROFILE.replace("{name}", name))
        .map_err(|e| os_err("write", &fp, &e))?;
    paths::set_env("MM_PROFILE", &f);
    let data = paths::data_dir()?;
    let state = data.join("state");
    std::fs::create_dir_all(&state).map_err(|e| os_err("make", &state, &e))?;
    let sf = data.join("settings.toml");
    if !sf.exists() {
        std::fs::write(&sf, SETTINGS_HEAD).map_err(|e| os_err("write", &sf, &e))?;
    }
    Ok((f, data))
}

/// `mm init --profile NAME [--dir DIR]` (also `--name NAME`).
pub fn init(args: &mut Args) -> Result<i32, MmError> {
    let name = match args.opt("--name")? {
        Some(n) if !n.is_empty() => Some(n),
        _ => paths::env_var("MM_PROFILE"),
    };
    let dir = args.opt("--dir")?;
    let (f, data) = init_files(name.as_deref(), dir.as_deref())?;
    say(&kv(&[
        ("profile", json!(f)),
        ("data", json!(data.to_string_lossy())),
    ]));
    say(&format!(
        "next=\"edit the profile, then mm check --profile {f}, then mm install --profile {f}\""
    ));
    Ok(0)
}

/// The time limit of `mm selftest` (Python: `subprocess.run(..., timeout=600)`).
pub const SELFTEST_TIMEOUT_S: f64 = 600.0;

/// The selftest run (R5 B12, coordinator decision): mm-read's runner, one deadline over the exit and stdout (a
/// descendant that holds stdout cannot stretch it); at the deadline it kills the command and drains for at most 5
/// s more, as Python's subprocess.run. Ok((success, stdout)); Err when it timed out or could not start.
pub fn selftest_run(argv: &[String], timeout_s: f64) -> Result<(bool, String), String> {
    match mm_read::run(argv, timeout_s, None) {
        (Some(rc), out) => Ok((rc == 0, out)),
        (None, _) => Err(format!(
            "timed out after {} s or could not start",
            py::fmt_g(timeout_s)
        )),
    }
}

/// `mm selftest`: the quick suite, `cargo test --locked -p mm-decide` on the checkout's `rust/Cargo.toml`
/// (MM_CODE names the checkout; the decision functions and their vectors), at most 600 s.
pub fn selftest() -> Result<i32, MmError> {
    selftest_with("cargo", SELFTEST_TIMEOUT_S)
}

/// `mm selftest` with another cargo and limit (tests).
pub fn selftest_with(cargo: &str, timeout_s: f64) -> Result<i32, MmError> {
    let manifest = paths::code_dir().join("rust").join("Cargo.toml");
    let argv = vec![
        cargo.to_string(),
        "test".to_string(),
        "--quiet".to_string(),
        "--locked".to_string(),
        "--manifest-path".to_string(),
        manifest.to_string_lossy().into_owned(),
        "-p".to_string(),
        "mm-decide".to_string(),
    ];
    let (ok, last) = match selftest_run(&argv, timeout_s) {
        Ok((ok, stdout)) => (
            ok,
            py::strip(&stdout, None)
                .lines()
                .last()
                .unwrap_or("no output")
                .to_string(),
        ),
        Err(why) => (false, why),
    };
    say(&format!(
        "selftest={} {last}",
        if ok { "ok" } else { "failed" }
    ));
    Ok(if ok { 0 } else { 1 })
}

/// `mm run` options (bin/mm `run_options`), as run_loop's keywords.
#[derive(Debug, Clone, PartialEq)]
pub struct RunOptions {
    pub dry_run: bool,
    pub ticks: i64,
    pub duration: f64,
    /// None: the loop waits schedule.tick_s, read before each wait.
    pub tick_seconds: Option<f64>,
    pub kernel: bool,
    pub allow_live_slots: bool,
}

/// `run_options(args)`: a --tick-seconds that is not a finite number above 0 is E_RANGE; any other word E_USAGE.
pub fn run_options(args: &mut Args) -> Result<RunOptions, MmError> {
    let dry_run = args.flag("--dry-run");
    let ticks = args.opt_int("--ticks", 0)?;
    let duration = args.opt_float("--duration", Some(0.0))?.unwrap_or(0.0);
    let tick_seconds = args.opt_float("--tick-seconds", None)?;
    let kernel = !args.flag("--no-kernel-stream");
    let allow_live_slots = args.flag("--allow-live-slots");
    if let Some(t) = tick_seconds
        && (!t.is_finite() || t <= 0.0)
    {
        return Err(MmError::new(
            "E_RANGE",
            format!(
                "--tick-seconds {} is not a finite number above 0",
                py::float_repr(t)
            ),
            "give a number of seconds above 0, or leave it out (schedule.tick_s)",
        ));
    }
    if !args.is_empty() {
        return Err(crate::cli::usage(
            format!("mm run does not take {}", args.quoted_words()),
            "mm help",
        ));
    }
    Ok(RunOptions {
        dry_run,
        ticks,
        duration,
        tick_seconds,
        kernel,
        allow_live_slots,
    })
}

/// `mm run`: mmsuper.run_loop with the options from the words (the real outside: mm_super::Deps::real).
pub fn run(
    args: &mut Args,
    profile: serde_json::Map<String, serde_json::Value>,
) -> Result<i32, MmError> {
    let o = run_options(args)?;
    // Python `ticks and n >= ticks`: a negative count stops after the first tick, as 1 does
    let ticks = if o.ticks < 0 {
        1
    } else {
        u64::try_from(o.ticks).unwrap_or(u64::MAX)
    };
    let sup = mm_super::Options {
        dry_run: o.dry_run,
        kernel: o.kernel,
        allow_live_slots: o.allow_live_slots,
        ..mm_super::Options::default()
    };
    let opts = mm_super::RunOptions {
        ticks,
        duration: o.duration,
        tick_seconds: o.tick_seconds,
        sup,
    };
    // SIGTERM: the planned stop (exit 0). SIGINT (Ctrl-C, R5 B4): the same stop flag, so the same cleanup runs
    // (children killed, kernel stream stopped, paused processes resumed), then exit 2 as Python's KeyboardInterrupt.
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let term = Arc::new(AtomicBool::new(false));
    let interrupted = Arc::new(AtomicBool::new(false));
    let sig_err =
        |e: std::io::Error| MmError::new("E_SIGNAL", format!("signal handler: {e}"), "report this");
    let ids = [
        signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&term))
            .map_err(sig_err)?,
        signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&term))
            .map_err(sig_err)?,
        signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&interrupted))
            .map_err(sig_err)?,
    ];
    let int_exit = Arc::clone(&interrupted);
    let exit: mm_super::ExitFn = Arc::new(move |code| {
        std::process::exit(if int_exit.load(Ordering::SeqCst) {
            2
        } else {
            code
        })
    });
    let r = mm_super::run_loop_with(profile, opts, mm_super::deps::Deps::real(), term, exit);
    for id in ids {
        signal_hook::low_level::unregister(id);
    }
    if interrupted.load(Ordering::SeqCst) {
        return Ok(2);
    }
    r
}

/// `mm watchdog [--no-restart]`: mmwatch.check at MM_NOW (tests) or now; `problems=N problem="..."`.
pub fn watchdog(
    args: &mut Args,
    profile: &serde_json::Map<String, serde_json::Value>,
) -> Result<i32, MmError> {
    let now = match mm_base::paths::env_var("MM_NOW") {
        Some(t) => py::parse_float(&t).ok_or_else(|| {
            MmError::new(
                "E_VALUE",
                format!("could not convert string to float: {}", py::repr_str(&t)),
                "unset MM_NOW (tests only)",
            )
        })?,
        None => mm_base::time::now(),
    };
    let s = crate::cli::settings(true)?;
    let restart = !args.flag("--no-restart");
    let probs = mm_super::watch::check(now, &s, profile, restart, &mm_super::deps::Deps::real())?;
    let mut line = crate::cli::kv(&[("problems", serde_json::json!(probs.len()))]);
    for p in &probs {
        line.push_str(" problem=");
        line.push_str(&crate::cli::jq(p));
    }
    crate::cli::say(&line);
    Ok(if probs.is_empty() { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Args {
        Args(v.iter().map(|s| (*s).to_string()).collect())
    }

    #[test]
    fn selftest_run_holds_one_deadline() {
        let sh = |c: &str| vec!["/bin/sh".to_string(), "-c".to_string(), c.to_string()];
        assert_eq!(
            selftest_run(&sh("echo a; echo b"), 10.0),
            Ok((true, "a\nb\n".to_string()))
        );
        assert_eq!(
            selftest_run(&sh("exit 3"), 10.0),
            Ok((false, String::new()))
        );
        // R5 B12: the direct child exits 0 at once; its background child keeps stdout open for 9 s
        let t0 = std::time::Instant::now();
        let r = selftest_run(&sh("sleep 9 & echo started; exit 0"), 1.0);
        assert_eq!(r, Err("timed out after 1 s or could not start".to_string()));
        assert!(t0.elapsed().as_secs_f64() < 7.5, "{:?}", t0.elapsed());
        // a child that hangs: the same deadline
        let t0 = std::time::Instant::now();
        assert!(selftest_run(&sh("sleep 30"), 0.5).is_err());
        assert!(t0.elapsed().as_secs_f64() < 7.0, "{:?}", t0.elapsed());
    }

    #[test]
    fn run_option_forms() {
        let got = run_options(&mut args(&[
            "--dry-run",
            "--ticks",
            "2",
            "--tick-seconds",
            "0.2",
            "--no-kernel-stream",
            "--duration",
            "5",
        ]))
        .unwrap();
        assert_eq!(
            got,
            RunOptions {
                dry_run: true,
                ticks: 2,
                duration: 5.0,
                tick_seconds: Some(0.2),
                kernel: false,
                allow_live_slots: false
            }
        );
        let got = run_options(&mut args(&["--allow-live-slots"])).unwrap();
        assert!(got.allow_live_slots && got.tick_seconds.is_none() && got.kernel);
        for bad in ["0", "-1", "nan", "inf", "-inf"] {
            let e = run_options(&mut args(&["--tick-seconds", bad])).unwrap_err();
            assert_eq!(e.code, "E_RANGE");
        }
        let e = run_options(&mut args(&["--tick-seconds", "0"])).unwrap_err();
        assert_eq!(e.what, "--tick-seconds 0.0 is not a finite number above 0");
        let e = run_options(&mut args(&["--ticks", "1", "extra"])).unwrap_err();
        assert_eq!(
            e.to_string(),
            "E_USAGE mm run does not take extra; fix: mm help"
        );
        assert_eq!(
            run_options(&mut args(&["--tick-seconds", "abc"]))
                .unwrap_err()
                .code,
            "E_USAGE"
        );
    }
}
