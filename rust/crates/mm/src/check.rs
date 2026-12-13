// SPDX-License-Identifier: Apache-2.0
//! `mm check`: core/mminstall.py's check, command_problems, watchdog_interval_lines and notify_line.
//!
//! The Rust binary runs no interpreter, so the E_PYTHON/W_PYTHON lines (interpreter_problems) have no equal here.

use std::path::Path;

use mm_base::{MmError, Settings, paths, py, text};
use serde_json::{Map, Value, json};

use crate::cli::{Args, emit};
use crate::install::{EXIT_TIMEOUT_S, agents_dir, labels, rc_text};
use crate::services::{service_path, timing_context, which};

type Obj = Map<String, Value>;

/// `MM_TEST_CHECK_READINGS=empty` (tests only): check_readings gives no problems, as the Python stable-readings shim
/// `tests/fixtures/check-command.py` does.
const READINGS_HOOK: &str = "MM_TEST_CHECK_READINGS";

/// An installed plist as plistlib.load gives it.
enum Plist {
    Read(Value),
    /// Missing, unreadable or not a plist (Python: the except branch).
    Unread,
    /// A binary plist (`bplist00`): plistlib reads it, this port does not (R5 S3: an E_PLIST line, never a skip).
    Binary,
}

fn read_plist(p: &Path) -> Plist {
    let Ok(raw) = std::fs::read(p) else {
        return Plist::Unread;
    };
    if raw.starts_with(b"bplist00") {
        return Plist::Binary;
    }
    mm_storage_collect::darwin::plist(&raw, 64).map_or(Plist::Unread, Plist::Read)
}

/// The E_PLIST line for a binary plist (coordinator decision for R5 S3).
fn binary_line(p: &Path) -> String {
    format!(
        "E_PLIST cannot check a binary plist: {}; fix: run mm install again",
        p.to_string_lossy()
    )
}

/// Python `==` of a plist value and an int.
fn eq_int(v: Option<&Value>, n: i64) -> bool {
    match v {
        Some(Value::Number(x)) => mm_base::pyjson::number_to_f64(x).is_ok_and(|f| f == n as f64),
        Some(Value::Bool(b)) => i64::from(*b) == n,
        _ => false,
    }
}

/// `%d` of a setting.
fn setting_d(s: &Settings, key: &str) -> Result<String, MmError> {
    match s.get(key) {
        Some(Value::Number(n)) if mm_base::pyjson::is_int(n) => Ok(mm_base::pyjson::number_text(n)),
        _ => py::fmt_d(s.num(key)?).ok_or_else(|| {
            MmError::new(
                "E_SETTING",
                format!("setting {key} is not a number"),
                "correct settings.toml; mm check",
            )
        }),
    }
}

/// `command_problems(profile, online)`: E_COMMAND / E_GH / E_PLIST lines.
pub fn command_problems(profile: &Obj, online: bool) -> Result<Vec<String>, MmError> {
    let mut out = Vec::new();
    let (path_, found) = service_path(profile)?;
    let env = vec![
        ("PATH".to_string(), path_),
        ("HOME".to_string(), paths::expanduser("~")),
    ];
    for (n, p) in &found {
        if p.is_none() {
            out.push(format!(
                "E_COMMAND {n} not found on PATH; fix: install it, or add its folder to service.path_extra"
            ));
        }
    }
    let mm_gh = paths::env_var("MM_GH").is_some_and(|g| !g.is_empty());
    if let Some((_, Some(gh))) = found.iter().find(|(n, _)| n == "gh") {
        let (rc, _) = mm_read::run(&[gh.clone(), "--version".into()], 20.0, Some(&env));
        if rc != Some(0) {
            out.push(format!(
                "E_COMMAND gh does not run in the service environment (rc={}); fix: reinstall gh",
                rc_text(rc)
            ));
        } else if online {
            let argv: Vec<String> = [gh.as_str(), "api", "rate_limit", "--jq", ".rate.limit"]
                .iter()
                .map(|s| (*s).to_string())
                .collect();
            let (rc, o) = mm_read::run(&argv, 30.0, Some(&env));
            if rc != Some(0) || py::strip(&o, None).is_empty() {
                out.push(format!(
                    "E_GH gh cannot read GitHub in the service environment (rc={}); fix: gh auth login",
                    rc_text(rc)
                ));
            }
        }
    }
    let sup = agents_dir().join(format!("{}.plist", labels(profile)?.0));
    if crate::install::service() == "launchd" && sup.exists() {
        let pl = match read_plist(&sup) {
            Plist::Read(Value::Object(m)) => m,
            Plist::Binary => {
                out.push(binary_line(&sup));
                return Ok(out);
            }
            _ => Obj::new(),
        };
        let ppath = match pl.get("EnvironmentVariables") {
            Some(Value::Object(e)) => e.get("PATH").map(py::str_of).unwrap_or_default(),
            _ => String::new(),
        };
        if !pl.is_empty() && !eq_int(pl.get("ExitTimeOut"), EXIT_TIMEOUT_S) {
            let got = pl
                .get("ExitTimeOut")
                .map_or_else(|| "unset".to_string(), py::str_of);
            out.push(format!(
                "E_PLIST the installed supervisor has ExitTimeOut {got}, not {EXIT_TIMEOUT_S} (a stop can be killed \
                 mid-tick); fix: mm install again"
            ));
        }
        for (n, p) in &found {
            let by_name = !n.starts_with('/') && !(n == "gh" && mm_gh);
            let got = if by_name { which(n, &ppath) } else { p.clone() };
            if let Some(p) = p {
                let same = got
                    .as_deref()
                    .is_some_and(|g| paths::realpath(g) == paths::realpath(p));
                if !same {
                    out.push(format!(
                        "E_COMMAND {n} on the installed service PATH is {}, not {p}; fix: mm install again",
                        got.as_deref().unwrap_or("missing")
                    ));
                }
            }
        }
    }
    Ok(out)
}

/// `watchdog_interval_lines(profile, s)`: W_SCHEDULE when the installed watchdog's interval is not
/// schedule.watchdog_s.
pub fn watchdog_interval_lines(profile: &Obj, s: &Settings) -> Result<Vec<String>, MmError> {
    let want = s.get("schedule.watchdog_s").cloned().unwrap_or(Value::Null);
    let label = labels(profile)?.1;
    let service = crate::install::service();
    if service == "systemd" {
        let Ok(t) = std::fs::read_to_string(agents_dir().join(format!("{label}.timer"))) else {
            return Ok(Vec::new());
        };
        let got: Option<String> = t.lines().find_map(|l| {
            let d = l.strip_prefix("OnUnitActiveSec=")?.strip_suffix('s')?;
            (!d.is_empty() && d.chars().all(|c| c.is_ascii_digit())).then(|| d.to_string())
        });
        let got_n = got.as_deref().and_then(py::parse_int);
        if got_n.is_some_and(|g| mm_alerts::schema::py_eq(&json!(g), &want)) {
            return Ok(Vec::new());
        }
        let shown = got_n.map_or_else(|| "unset".to_string(), |g| g.to_string());
        return Ok(vec![format!(
            "W_SCHEDULE the installed watchdog's OnUnitActiveSec is {shown}, schedule.watchdog_s is {}; fix: mm install \
             again (with mode.observe = true)",
            setting_d(s, "schedule.watchdog_s")?
        )]);
    }
    if service != "launchd" {
        return Ok(Vec::new());
    }
    let wf = agents_dir().join(format!("{label}.plist"));
    let pl = match read_plist(&wf) {
        Plist::Read(v) => v,
        Plist::Binary => return Ok(vec![binary_line(&wf)]),
        Plist::Unread => return Ok(Vec::new()),
    };
    let got = pl.as_object().and_then(|m| m.get("StartInterval")).cloned();
    if let Some(g @ Value::Number(n)) = &got
        && mm_base::pyjson::is_int(n)
        && mm_alerts::schema::py_eq(g, &want)
    {
        return Ok(Vec::new());
    }
    let shown = match &got {
        None => "unset".to_string(),
        Some(v) => py::slice(&text::clean(&py::str_of(v), ""), None, Some(40)).to_string(),
    };
    Ok(vec![format!(
        "W_SCHEDULE the installed watchdog's StartInterval is {shown}, schedule.watchdog_s is {}; fix: mm install again \
         (with mode.observe = true)",
        setting_d(s, "schedule.watchdog_s")?
    )])
}

/// `mminstall.own_files_problems(profile)`: E_PROFILE lines for own_files rules whose slot_dir, slot_pattern or
/// `files` has the wrong type (`own_files_shape`), or whose names are not relative names inside the data folder
/// (`own_name_problem`); the delete pass refuses them on its own as well. A TOML date or time in these fields keeps
/// its type (`mm_base::settings::TOML_DATETIME_KEY`): it is not a name, shown as Python's repr, and never stops
/// the check.
pub fn own_files_problems(profile: &Obj) -> Vec<String> {
    use mm_jobs::delete::{own_files_shape, own_name_problem};
    let mut out = Vec::new();
    let rules = match profile.get("deletes") {
        Some(Value::Object(d)) => match d.get("rules") {
            Some(Value::Array(a)) => a.clone(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };
    for r in &rules {
        let Value::Object(r) = r else {
            continue;
        };
        if r.get("type").and_then(Value::as_str) != Some("own_files") {
            continue;
        }
        let id = mm_base::text::clean(
            &r.get("id").map_or_else(|| "None".to_string(), py::str_of),
            "",
        );
        let shape = own_files_shape(r);
        for (_, why) in &shape {
            out.push(format!(
                "E_PROFILE deletes rule {id}: {why}; fix: correct its type (README.md, Profile)"
            ));
        }
        let has = |k: &str| shape.iter().any(|(sk, _)| *sk == k);
        let mut names: Vec<(&str, Value)> = Vec::new();
        if let Some(v) = r.get("slot_dir")
            && !has("slot_dir")
        {
            names.push(("slot_dir", v.clone()));
        }
        if !has("files")
            && let Some(Value::Array(a)) = r.get("files")
        {
            names.extend(a.iter().map(|n| ("files", n.clone())));
        }
        for (key, n) in names {
            if let Some(bad) = own_name_problem(&n) {
                out.push(format!(
                    "E_PROFILE deletes rule {id}: {key} {} {bad}; fix: use a name relative to the data folder, \
                     inside it",
                    // json.dumps(n, default=repr): a TOML date or time as Python's repr
                    mm_base::pyjson::dumps_default(&mm_base::settings::with_datetime_repr(&n))
                ));
            }
        }
    }
    out
}

/// `mminstall.check(online=...)`: profile, adapter, settings and service checks, plus the readings cross-check.
pub fn check(prof: &Obj, online: bool) -> Result<Vec<String>, MmError> {
    let mut out: Vec<String> = Vec::new();
    if crate::install::service().is_empty() {
        out.push(format!(
            "W_PLATFORM {} runs in a reduced form: memory readings unknown, no service, LaunchAgent checks skipped; \
             fix: run mm run in the foreground (README.md, Platforms)",
            mm_read::plat().name()
        ));
    }
    let file = prof.get("_file").map(py::str_of).unwrap_or_default();
    let raw = mm_base::settings::load_toml(Path::new(&file))
        .map_err(|e| MmError::new("E_PROFILE", e.text(Path::new(&file)), "correct the profile"))?;
    let schema = mm_alerts::schema::load("profile")?;
    for p in mm_alerts::schema::validate(&Value::Object(raw), &schema)? {
        out.push(format!("E_PROFILE {p}; fix: correct {file}"));
    }
    if let Err(e) = mm_adapters::queue(prof) {
        out.push(e.to_string());
    }
    if let Err(e) = mm_adapters::pools(prof) {
        out.push(e.to_string());
    }
    if let Err(e) = mm_adapters::delivery(prof) {
        out.push(e.to_string());
    }
    if let Err(e) = mm_export::fleet::configs(prof) {
        out.push(e.to_string());
    }
    if let Err(e) = mm_notify::config(prof) {
        out.push(e.to_string()); // [notify]: no network, nothing sent (mm notify test sends)
    }
    out.extend(own_files_problems(prof));
    out.extend(command_problems(prof, online)?);
    if let Some(Value::Object(q)) = prof.get("queue")
        && let Some(d) = q.get("dir").filter(|d| py::truthy(d))
        && !Path::new(&paths::expand(&py::str_of(d), &[])).is_dir()
    {
        out.push(format!(
            "E_PROFILE queue.dir not found: {}; fix: correct the path",
            py::str_of(d)
        ));
    }
    let mut st = mm_adapters::settings(prof)?; // as the supervisor reads them (the real slot file)
    let s = st.load(true).cloned();
    match (s, &st.problem) {
        (Some(s), None) => {
            // timings that do not fit: warnings only, never a problem
            out.extend(mm_decide::timing_warnings(&timing_context(prof)?, &s)?);
            out.extend(watchdog_interval_lines(prof, &s)?);
        }
        (_, problem) => {
            let what = problem.clone().unwrap_or_else(|| "None".into());
            out.push(format!(
                "E_SETTINGS {what}; fix: correct {}",
                st.file.to_string_lossy()
            ));
        }
    }
    let empty = paths::env_var(READINGS_HOOK).as_deref() == Some("empty");
    if !empty {
        let t = mm_base::pyjson::float_value(mm_base::time::now())?;
        let (bad, _, _) = mm_read::check_readings(mm_read::plat(), &mm_read::SystemRunner, t);
        for b in bad {
            out.push(format!(
                "E_READINGS {b}; fix: the tool uses the command readings; report the macOS version"
            ));
        }
    }
    Ok(out)
}

/// `notify_line()`: notify=off or notify=ok service=S; None without a [notify] section, or when the profile or the
/// section is invalid (check lists those as problems).
pub fn notify_line() -> Option<String> {
    let prof = mm_base::profile::load_profile(None).ok()?;
    mm_notify::check_line(&prof).ok().flatten()
}

/// `cmd_check(args, as_json)`.
pub fn cmd_check(args: &mut Args, as_json: bool, profile: &Obj) -> Result<i32, MmError> {
    let lines = check(profile, args.flag("--online"))?;
    let (warns, probs): (Vec<String>, Vec<String>) =
        lines.into_iter().partition(|x| x.starts_with("W_"));
    let mut obj = Obj::new();
    obj.insert("problems".into(), json!(probs));
    obj.insert("warnings".into(), json!(warns));
    let mut extra = Vec::new();
    if let Some(note) = notify_line() {
        let first = note.split(' ').next().unwrap_or_default();
        let word = first.split_once('=').map(|(_, v)| v).unwrap_or_default();
        obj.insert("notify".into(), json!(word));
        extra.push(note);
    }
    let shown: Vec<String> = if probs.is_empty() {
        warns
            .iter()
            .chain(&extra)
            .cloned()
            .chain(["check=ok".to_string()])
            .collect()
    } else {
        probs.iter().chain(&warns).chain(&extra).cloned().collect()
    };
    emit(as_json, &Value::Object(obj), &shown);
    Ok(if probs.is_empty() { 0 } else { 1 })
}
