// SPDX-License-Identifier: Apache-2.0
//! core/mminstall.py's install, stop, start, rollback and bin/mm's restart and recover-paused, over mm-jobs'
//! service control (launchctl through MM_LAUNCHCTL, or the systemd user units through MM_SYSTEMCTL).

use std::path::{Path, PathBuf};

use mm_alerts::{AlertStore, CondExt, cond};
use mm_base::settings::SettingsFile;
use mm_base::{MmError, paths, py, pyjson};
use mm_jobs::{Outside, SYSTEM, recover, service, systemd};
use serde_json::{Map, Value, json};

use crate::cli::{Args, err, kv, say, settings};
use crate::install::{
    EXIT_TIMEOUT_S, Ours, add_hooks, agents_dir, backup, copy2, hooks_text, job_err, labels,
    mm_argv, mm_exe, plist, rc_text, remove_hooks, same_settings, stamp_time,
};
use crate::setup::SETTINGS_HEAD;

/// The commands found: name -> absolute path or None, sorted by name.
pub type Found = Vec<(String, Option<String>)>;

/// The folders the service PATH always ends with.
pub const SYSTEM_PATH: [&str; 4] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"];

fn io_err(what: &str, p: &Path, e: &std::io::Error) -> MmError {
    MmError::new(
        "E_INSTALL",
        format!("cannot {what} {}: {}", p.to_string_lossy(), e.kind()),
        "check the folder, then retry",
    )
}

fn svc_of(profile: &Map<String, Value>) -> Map<String, Value> {
    profile
        .get("service")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn first_word(v: &Value) -> Option<String> {
    match v {
        Value::Array(a) => a.first().map(py::str_of),
        Value::String(s) => s.chars().next().map(String::from), // Python r[k][0] of a str: its first character
        _ => None,
    }
}

/// `external_commands(profile)`: the commands the service runs by name or path from the profile, sorted.
pub fn external_commands(profile: &Map<String, Value>) -> Result<Vec<String>, MmError> {
    let mut names: Vec<String> = Vec::new();
    let configs = mm_adapters::pool_configs(profile)?;
    if configs
        .iter()
        .any(|c| c.get("adapter").and_then(Value::as_str) == Some("github-gh"))
    {
        names.push("gh".into());
    }
    let mut argvs: Vec<Value> = Vec::new();
    for c in &configs {
        argvs.push(c.get("guard_argv").cloned().unwrap_or(Value::Null));
    }
    for c in &configs {
        argvs.push(c.get("read_argv").cloned().unwrap_or(Value::Null));
    }
    argvs.push(
        profile
            .get("trim")
            .and_then(Value::as_object)
            .and_then(|t| t.get("warm_argv"))
            .cloned()
            .unwrap_or(Value::Null),
    );
    for a in &argvs {
        if py::truthy(a)
            && let Some(w) = first_word(a)
        {
            names.push(w);
        }
    }
    let rules = profile
        .get("deletes")
        .and_then(Value::as_object)
        .and_then(|d| d.get("rules"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for r in rules.iter().filter_map(Value::as_object) {
        for k in ["argv", "command"] {
            if let Some(v) = r.get(k).filter(|v| py::truthy(v))
                && let Some(w) = first_word(v)
            {
                names.push(w);
            }
        }
    }
    names.retain(|n| !n.is_empty() && !n.contains('{'));
    names.sort();
    names.dedup();
    Ok(names)
}

fn executable(p: &Path) -> bool {
    rustix::fs::access(p, rustix::fs::Access::EXEC_OK).is_ok()
}

/// `shutil.which(name, path=search_path)`.
pub fn which(name: &str, search_path: &str) -> Option<String> {
    let ok = |p: &Path| p.exists() && executable(p) && !p.is_dir();
    if name.contains('/') {
        return ok(Path::new(name)).then(|| name.to_string());
    }
    for dir in search_path.split(':') {
        let cand = paths::join(dir, name);
        if ok(Path::new(&cand)) {
            return Some(cand);
        }
    }
    None
}

/// `resolve_commands(names, search_path)`: name -> absolute path or None. MM_GH replaces gh (tests).
pub fn resolve_commands(names: &[String], search_path: &str) -> Vec<(String, Option<String>)> {
    names
        .iter()
        .map(|n| {
            let p = match paths::env_var("MM_GH").filter(|g| n == "gh" && !g.is_empty()) {
                Some(g) => Some(g),
                None if n.starts_with('/') => executable(Path::new(n)).then(|| n.clone()),
                None => which(n, search_path),
            };
            (n.clone(), p)
        })
        .collect()
}

/// `service_path(profile)`: the service PATH (path_extra, the folder of each external command, the system
/// folders) and the commands found.
pub fn service_path(profile: &Map<String, Value>) -> Result<(String, Found), MmError> {
    let search = paths::env_var("PATH").unwrap_or_default();
    let mut found = resolve_commands(&external_commands(profile)?, &search);
    found.sort_by(|a, b| a.0.cmp(&b.0));
    let mut cands: Vec<String> = Vec::new();
    if let Some(Value::Array(extra)) = svc_of(profile).get("path_extra") {
        for x in extra {
            cands.push(paths::expand(&py::str_of(x), &[]));
        }
    }
    for (_, p) in &found {
        if let Some(p) = p {
            cands.push(match p.rfind('/') {
                Some(0) => "/".into(),
                Some(i) => p.get(..i).unwrap_or("").to_string(),
                None => String::new(),
            });
        }
    }
    let mut dirs: Vec<String> = Vec::new();
    for d in cands {
        if !d.is_empty() && !dirs.contains(&d) && !SYSTEM_PATH.contains(&d.as_str()) {
            dirs.push(d);
        }
    }
    dirs.extend(SYSTEM_PATH.iter().map(|s| (*s).to_string()));
    Ok((dirs.join(":"), found))
}

/// `timing_context(profile)`.
pub fn timing_context(profile: &Map<String, Value>) -> Result<mm_decide::TimingContext, MmError> {
    Ok(mm_decide::TimingContext {
        service: !SYSTEM.service().is_empty(),
        pool: !mm_adapters::pool_configs(profile)?.is_empty(),
    })
}

fn hooks_file(profile: &Map<String, Value>) -> String {
    let f = profile
        .get("delivery")
        .and_then(Value::as_object)
        .and_then(|d| d.get("settings_file"))
        .filter(|v| py::truthy(v))
        .map(py::str_of)
        .unwrap_or_default();
    paths::expand(&f, &[])
}

fn write_file(p: &Path, content: &str) -> Result<(), MmError> {
    let tmp = PathBuf::from(format!("{}.new", p.to_string_lossy()));
    std::fs::write(&tmp, content).map_err(|e| io_err("write", &tmp, &e))?;
    std::fs::rename(&tmp, p).map_err(|e| io_err("replace", p, &e))
}

fn write_atomic(p: &Path, text: &str) -> Result<(), MmError> {
    mm_base::fs::write_atomic(p, text).map_err(|e| io_err("write", p, &e))
}

/// `mminstall.install(profile, settings_src)`: the install record. MmError on a refusal.
/// `os.path.samefile(a, b)`: both exist and, after following links, have the same device and inode.
pub fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

pub fn install_rec(
    profile: &Map<String, Value>,
    settings_src: Option<&str>,
) -> Result<Map<String, Value>, MmError> {
    let out: &dyn Outside = &SYSTEM;
    let systemd_on = out.service() == "systemd";
    let (sup, wd) = labels(profile)?;
    if systemd_on {
        systemd::valid_label(&sup)?;
        systemd::valid_label(&wd)?;
        if systemd::control(out, &["show-environment"]).0 != Some(0) {
            return Err(MmError::new(
                "E_INSTALL",
                "systemd user manager unavailable",
                "log in with a user session; use mm run in the foreground meanwhile",
            ));
        }
    }
    let hooks = hooks_file(profile);
    if !hooks.is_empty()
        && Path::new(&hooks).exists()
        && !matches!(
            mm_base::fs::read_json(Path::new(&hooks)),
            Some(Value::Object(_))
        )
    {
        return Err(MmError::new(
            "E_HOOKS",
            format!("{hooks} is not a JSON object"),
            "correct the file, then retry",
        ));
    }
    // R5 B3: the prior record's binary, read before this install replaces the record
    let ours = Ours::from_record();
    let data = paths::data_dir()?;
    let state = data.join("state");
    std::fs::create_dir_all(&state).map_err(|e| io_err("make", &state, &e))?;
    let mut rec = Map::new();
    rec.insert("time".into(), json!(mm_base::time::now_local(None)));
    rec.insert(
        "profile".into(),
        profile.get("_file").cloned().unwrap_or(Value::Null),
    );
    rec.insert("data".into(), json!(data.to_string_lossy()));
    rec.insert("code".into(), json!(paths::code_dir().to_string_lossy()));
    rec.insert("backups".into(), json!([]));
    rec.insert("plists".into(), json!([]));
    rec.insert("hooks_file".into(), Value::Null);
    rec.insert("binary".into(), json!(mm_exe()?.to_string_lossy()));
    let mut warnings: Vec<String> = Vec::new();
    let mut backups: Vec<Value> = Vec::new();
    let sf = data.join("settings.toml");
    if let Some(src) = settings_src {
        let src_text =
            std::fs::read_to_string(src).map_err(|e| io_err("read", Path::new(src), &e))?;
        if sf.exists() && std::fs::read_to_string(&sf).ok().as_deref() != Some(src_text.as_str()) {
            return Err(MmError::new(
                "E_EXISTS",
                format!("{} differs from {src}", sf.to_string_lossy()),
                "merge by hand or remove it, then retry",
            ));
        }
        // shutil.copy refuses the same file (SameFileError) before it opens the target; fs::copy would truncate it
        if same_file(Path::new(src), &sf) {
            return Err(MmError::new(
                "E_SAME_FILE",
                format!("{src} and {} are the same file", sf.to_string_lossy()),
                "leave out --settings: that settings file is already in place",
            ));
        }
        std::fs::copy(src, &sf).map_err(|e| io_err("copy to", &sf, &e))?;
    } else if !sf.exists() {
        std::fs::write(&sf, SETTINGS_HEAD).map_err(|e| io_err("write", &sf, &e))?;
    }
    let mut st = SettingsFile::new(None, None)?;
    let loaded = st.load(true).cloned();
    let s = match loaded {
        Some(s) if st.problem.is_none() => s,
        _ => {
            return Err(MmError::new(
                "E_SETTINGS",
                format!(
                    "settings invalid: {}",
                    st.problem.as_deref().unwrap_or("None")
                ),
                "mm check",
            ));
        }
    };
    if !s.bool("mode.observe")? {
        return Err(MmError::new(
            "E_SETTINGS",
            "mode.observe is false",
            "install in observe mode first (mode.observe = true)",
        ));
    }
    let (path_, found) = service_path(profile)?;
    let mut cm = Map::new();
    for (n, p) in &found {
        cm.insert(n.clone(), p.clone().map_or(Value::Null, Value::String));
        if p.is_none() {
            warnings.push(format!(
                "W_COMMAND {n} not found on PATH; fix: install it, or add its folder to service.path_extra"
            ));
        }
    }
    rec.insert("commands".into(), Value::Object(cm));
    warnings.extend(mm_decide::timing_warnings(&timing_context(profile)?, &s)?);
    let profile_file = profile.get("_file").map(py::str_of).unwrap_or_default();
    let data_s = data.to_string_lossy().into_owned();
    let mut env: Vec<(String, String)> = vec![
        ("MM_PROFILE".into(), profile_file),
        ("MM_DATA".into(), data_s),
        ("PATH".into(), path_),
        // R5 S1: the resolved code folder; the Rust binary need not sit in <code>/bin/
        (
            "MM_CODE".into(),
            paths::code_dir().to_string_lossy().into_owned(),
        ),
    ];
    if systemd_on {
        env.push((
            "MM_BASE".into(),
            paths::base_dir().to_string_lossy().into_owned(),
        ));
        let d = systemd::directory();
        let xdg = d
            .parent()
            .and_then(Path::parent)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        env.push(("XDG_CONFIG_HOME".into(), xdg));
    }
    let env_map: Map<String, Value> = env.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    let dir = agents_dir();
    std::fs::create_dir_all(&dir).map_err(|e| io_err("make", &dir, &e))?;
    let watchdog_s = s.int("schedule.watchdog_s")?;
    let files: Vec<(String, String)> = if systemd_on {
        systemd::units(&sup, &wd, &mm_argv(&[])?, &env, watchdog_s, EXIT_TIMEOUT_S)?
    } else {
        vec![
            (
                format!("{sup}.plist"),
                plist(
                    &sup,
                    &["run", "--allow-live-slots"],
                    &env_map,
                    true,
                    watchdog_s,
                )?,
            ),
            (
                format!("{wd}.plist"),
                plist(&wd, &["watchdog"], &env_map, false, watchdog_s)?,
            ),
        ]
    };
    if systemd_on {
        for label in [&wd, &sup] {
            service::unload(out, label)?;
        }
    }
    let mut written: Vec<Value> = Vec::new();
    for (name, content) in &files {
        let f = dir.join(name);
        if let Some(b) = backup(&f)? {
            backups.push(json!([f.to_string_lossy(), b.to_string_lossy()]));
        }
        write_file(&f, content)?;
        written.push(json!(f.to_string_lossy()));
    }
    rec.insert("backups".into(), Value::Array(backups.clone()));
    rec.insert("plists".into(), Value::Array(written.clone()));
    rec.insert("warnings".into(), json!(warnings));
    rec.insert("service".into(), json!(out.service()));
    if systemd_on {
        rec.insert("units".into(), Value::Array(written));
        if systemd::control(out, &["daemon-reload"]).0 != Some(0) {
            return Err(MmError::new(
                "E_INSTALL",
                "systemd daemon-reload failed",
                "check systemctl --user status, then mm install again",
            ));
        }
    }
    if !hooks.is_empty() {
        let hp = PathBuf::from(&hooks);
        let doc = if hp.exists() {
            mm_base::fs::read_json(&hp)
        } else {
            Some(json!({}))
        };
        let Some(Value::Object(mut doc)) = doc else {
            return Err(MmError::new(
                "E_HOOKS",
                format!("{hooks} is not a JSON object"),
                "correct the file, then retry",
            ));
        };
        if let Some(b) = backup(&hp)? {
            backups.push(json!([hooks, b.to_string_lossy()]));
            rec.insert("backups".into(), Value::Array(backups.clone()));
        }
        add_hooks(&mut doc, &env_map, &ours)?;
        write_atomic(&hp, &hooks_text(&doc))?;
        rec.insert("hooks_file".into(), json!(hooks));
    }
    let _ = std::fs::remove_file(state.join("stopped.json"));
    recover::note_loaded(mm_base::time::now()).map_err(job_err)?;
    let mut boot = Vec::new();
    let mut bad = Vec::new();
    for label in [&sup, &wd] {
        if !systemd_on {
            service::unload(out, label)?;
        }
        let rc = service::bootstrap(out, label)?;
        if rc != Some(0) {
            bad.push(format!("{label}=rc{}", rc_text(rc)));
        }
        boot.push(json!([label, rc]));
    }
    rec.insert("bootstrap".into(), Value::Array(boot));
    let opts = pyjson::DumpOpts {
        indent: Some(1),
        ..pyjson::DumpOpts::default()
    };
    write_atomic(
        &paths::base_dir().join("install.json"),
        &pyjson::dumps(&Value::Object(rec.clone()), &opts),
    )?;
    if !bad.is_empty() {
        return Err(MmError::new(
            "E_INSTALL",
            format!("load failed: {}", bad.join(" ")),
            "mm start, then mm status; mm rollback undoes the install",
        ));
    }
    Ok(rec)
}

/// `mm install [--settings FILE]`.
pub fn install(args: &mut Args, profile: &Map<String, Value>) -> Result<i32, MmError> {
    let src = args.opt("--settings")?;
    let rec = install_rec(profile, src.as_deref())?;
    let n = rec
        .get("plists")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let hooks = rec
        .get("hooks_file")
        .filter(|v| py::truthy(v))
        .cloned()
        .unwrap_or(json!("none"));
    let mut fields = vec![
        ("installed", json!("yes")),
        ("data", rec.get("data").cloned().unwrap_or(Value::Null)),
        ("hooks", hooks),
        ("binary", rec.get("binary").cloned().unwrap_or(Value::Null)),
    ];
    let units = rec.get("service").and_then(Value::as_str) == Some("systemd");
    fields.push((if units { "units" } else { "plists" }, json!(n)));
    say(&kv(&fields));
    for w in rec
        .get("warnings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        say(&py::str_of(w));
    }
    Ok(0)
}

/// `mminstall.stop(profile, reason, alert)`: watchdog first, then the supervisor; a stopped marker; one alert.
pub fn stop_services(
    profile: &Map<String, Value>,
    reason: &str,
    alert: bool,
) -> Result<Vec<(String, Option<i32>)>, MmError> {
    let out: &dyn Outside = &SYSTEM;
    let (sup, wd) = labels(profile)?;
    let state = paths::path(&["state"])?;
    std::fs::create_dir_all(&state).map_err(|e| io_err("make", &state, &e))?;
    write_atomic(
        &state.join("stopped.json"),
        &pyjson::dumps_default(&json!({"time": mm_base::time::now(), "reason": reason})),
    )?;
    let mut res = Vec::new();
    for label in [wd, sup] {
        let rc = service::unload(out, &label)?;
        res.push((label, rc));
    }
    recover::resume_paused(out, &format!("stop: {reason}"), None, None).map_err(job_err)?;
    let mut st = SettingsFile::new(None, None)?;
    if let Some(s) = st.load(true).cloned()
        && alert
    {
        let mut a = AlertStore::new(
            s,
            &paths::data_dir()?,
            mm_base::profile::machine_id(Some(profile)),
        );
        a.begin();
        a.raise_(
            &cond(
                "STOPPED",
                "STOPPED",
                "ATTENTION",
                format!("machine-manager stopped: {reason}; nothing watches the machine"),
            )
            .command(Some("mm start".into())),
        )?;
    }
    Ok(res)
}

/// `mminstall.start(profile)`.
pub fn start_services(profile: &Map<String, Value>) -> Result<Vec<(String, Option<i32>)>, MmError> {
    let out: &dyn Outside = &SYSTEM;
    let (sup, wd) = labels(profile)?;
    let state = paths::path(&["state"])?;
    let _ = std::fs::remove_file(state.join("stopped.json"));
    std::fs::create_dir_all(&state).map_err(|e| io_err("make", &state, &e))?;
    recover::note_loaded(mm_base::time::now()).map_err(job_err)?;
    let mut res = Vec::new();
    for label in [sup, wd] {
        let rc = service::bootstrap(out, &label)?;
        res.push((label, rc));
    }
    let mut st = SettingsFile::new(None, None)?;
    if let Some(s) = st.load(true).cloned() {
        AlertStore::new(
            s,
            &paths::data_dir()?,
            mm_base::profile::machine_id(Some(profile)),
        )
        .clear("STOPPED")?;
    }
    Ok(res)
}

fn rc_line(res: &[(String, Option<i32>)]) -> (String, i32) {
    let line = res
        .iter()
        .map(|(l, rc)| format!("{l}=rc{}", rc_text(*rc)))
        .collect::<Vec<_>>()
        .join(" ");
    (
        line,
        if res.iter().any(|(_, rc)| *rc != Some(0)) {
            1
        } else {
            0
        },
    )
}

/// `mm stop [--reason TEXT]`.
pub fn stop(args: &mut Args, profile: &Map<String, Value>) -> Result<i32, MmError> {
    let reason = args.opt_or("--reason", "mm stop")?;
    let (line, rc) = rc_line(&stop_services(profile, &reason, true)?);
    say(&line);
    Ok(rc)
}

/// `mm start`.
pub fn start(profile: &Map<String, Value>) -> Result<i32, MmError> {
    let (line, rc) = rc_line(&start_services(profile)?);
    say(&line);
    Ok(rc)
}

fn opt_path(p: &Option<PathBuf>) -> String {
    p.as_ref()
        .map_or_else(|| "None".to_string(), |b| b.to_string_lossy().into_owned())
}

/// `mminstall.rollback(profile)`: the lines to print.
pub fn rollback_lines(profile: &Map<String, Value>) -> Result<Vec<String>, MmError> {
    let out: &dyn Outside = &SYSTEM;
    let systemd_on = out.service() == "systemd";
    let (sup, wd) = labels(profile)?;
    let mut lines = Vec::new();
    let mut stopped: Vec<(String, Option<i32>)> = Vec::new();
    if systemd_on {
        for label in [&wd, &sup] {
            stopped.push((label.clone(), service::unload(out, label)?));
        }
    }
    let dir = agents_dir();
    for label in [&wd, &sup] {
        let rc = match stopped.iter().find(|(l, _)| l == label) {
            Some((_, rc)) => *rc,
            None => service::unload(out, label)?,
        };
        let suffixes: &[&str] = if systemd_on && label == &wd {
            &[".timer", ".service"]
        } else if systemd_on {
            &[".service"]
        } else {
            &[".plist"]
        };
        for suffix in suffixes {
            let f = dir.join(format!("{label}{suffix}"));
            if f.exists() {
                let b = backup(&f)?;
                std::fs::remove_file(&f).map_err(|e| io_err("remove", &f, &e))?;
                lines.push(format!(
                    "removed={} backup={} bootout_rc={}",
                    f.to_string_lossy(),
                    opt_path(&b),
                    rc_text(rc)
                ));
            }
        }
    }
    if systemd_on {
        let _ = systemd::control(out, &["daemon-reload"]);
    }
    let resumed = recover::resume_paused(out, "rollback", None, None).map_err(job_err)?;
    if !resumed.is_empty() {
        lines.push(format!(
            "resumed={}",
            resumed
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    if let Some(problem) = recover::paused_problem(&recover::read_paused()) {
        // no pid can be known from it: nothing continued from it; the owner checks by hand
        lines.push(format!(
            "paused_broken={} nothing continued from it; inspect it, kill -CONT the pids, remove it",
            crate::cli::jq(&mm_base::text::clean(problem, ""))
        ));
    }
    let hf = hooks_file(profile);
    let rec = paths::base_dir().join("install.json");
    if !hf.is_empty() && Path::new(&hf).exists() {
        let hp = PathBuf::from(&hf);
        if let Some(Value::Object(mut doc)) = mm_base::fs::read_json(&hp) {
            let b = backup(&hp)?;
            remove_hooks(&mut doc, &Ours::from_record());
            let recs = match mm_base::fs::read_json(&rec) {
                Some(Value::Object(m)) => m,
                _ => Map::new(),
            };
            let first: Option<String> = recs
                .get("backups")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_array)
                .find(|x| x.first().and_then(Value::as_str) == Some(hf.as_str()))
                .and_then(|x| x.get(1))
                .map(py::str_of);
            let same = first.as_ref().is_some_and(|f| {
                let old = mm_base::fs::read_json(Path::new(f)).unwrap_or(Value::Null);
                same_settings(&old, &Value::Object(doc.clone()))
            });
            match first.filter(|_| same) {
                Some(f) => {
                    copy2(Path::new(&f), &hp)?;
                    lines.push(format!(
                        "hooks_removed={hf} backup={} restored={f}",
                        opt_path(&b)
                    ));
                }
                None => {
                    write_atomic(&hp, &hooks_text(&doc))?;
                    lines.push(format!("hooks_removed={hf} backup={}", opt_path(&b)));
                }
            }
        }
    }
    if rec.exists() {
        let to = PathBuf::from(format!(
            "{}.rolled-back-{}",
            rec.to_string_lossy(),
            stamp_time()
        ));
        std::fs::rename(&rec, &to).map_err(|e| io_err("move", &rec, &e))?;
    }
    if let Some(Value::Array(notes)) = svc_of(profile).get("rollback_notes") {
        for n in notes {
            lines.push(format!("restart_by_hand={}", py::str_of(n)));
        }
    }
    Ok(lines)
}

/// `mm rollback`.
pub fn rollback(profile: &Map<String, Value>) -> Result<i32, MmError> {
    for line in rollback_lines(profile)? {
        say(&line);
    }
    Ok(0)
}

/// `mm restart [--clear-safe]`: stop, start, and wait for a fresh heartbeat (a new supervisor pid in status.json).
pub fn restart(args: &mut Args, profile: &Map<String, Value>) -> Result<i32, MmError> {
    let s = settings(true)?;
    let cleared = if args.flag("--clear-safe") {
        recover::clear_safe("mm restart --clear-safe").map_err(job_err)?
    } else {
        None
    };
    // R5 B7: a status.json the port rejects stops the restart (exit 2), never "no heartbeat yet"
    let status = || crate::cli::read_data_json_checked(&["status.json"]);
    let hb_of = |st: &Value| {
        st.get("heartbeat")
            .filter(|v| py::truthy(v))
            .cloned()
            .unwrap_or(json!({}))
    };
    let old_pid = status()?
        .as_ref()
        .map(hb_of)
        .and_then(|h| h.get("pid").cloned());
    let t = mm_base::time::now();
    stop_services(profile, "mm restart", false)?;
    let bad: Vec<String> = start_services(profile)?
        .into_iter()
        .filter(|(_, rc)| *rc != Some(0))
        .map(|(l, rc)| format!("{l}=rc{}", rc_text(rc)))
        .collect();
    if !bad.is_empty() {
        return Ok(err(
            "E_RESTART",
            &format!("load failed: {}", bad.join(" ")),
            "mm start; mm status",
        ));
    }
    let bad_read: std::cell::RefCell<Option<MmError>> = std::cell::RefCell::new(None);
    let fresh = || -> Option<i64> {
        let st = match status() {
            Ok(Some(st @ Value::Object(_))) => st,
            Ok(_) => return None,
            Err(e) => {
                *bad_read.borrow_mut() = Some(e);
                return Some(0);
            }
        };
        let hb = hb_of(&st);
        let pid = hb.get("pid").cloned().filter(py::truthy)?;
        let time_ok = st
            .get("time")
            .map_or(Some(0.0), crate::cli::value_float)
            .is_some_and(|x| x > t);
        let tick_ok = match hb.get("tick").filter(|v| py::truthy(v)) {
            None => false,
            Some(v) => crate::cli::value_float(v).is_some_and(|x| x.trunc() >= 1.0),
        };
        if !(time_ok && tick_ok) || old_pid.as_ref().is_some_and(|o| mm_decide::py_eq(o, &pid)) {
            return None;
        }
        pid.as_i64()
    };
    let wait = s.num("self.restart_wait_s")?;
    let got = recover::sleep_until(fresh, wait, 0.25);
    if let Some(e) = bad_read.into_inner() {
        return Err(e);
    }
    let Some(pid) = got else {
        return Ok(err(
            "E_RESTART",
            &format!("no fresh heartbeat in {} s", py::fmt_g(wait)),
            "mm status; mm explain SELF_STALE",
        ));
    };
    say(&format!(
        "restart=ok pid={pid}{}",
        if cleared.is_some() {
            " safe=cleared"
        } else {
            ""
        }
    ));
    Ok(0)
}

/// `mm recover-paused`: continue every process the pause stopped (the service's stop hook).
pub fn recover_paused() -> Result<i32, MmError> {
    let pids = recover::resume_paused(&SYSTEM, "service stopped", None, None).map_err(job_err)?;
    // broken: no pid known, maybe still paused (exit 1)
    let rec = recover::read_paused();
    let problem = recover::paused_problem(&rec).map(str::to_string);
    let mut words = vec![(
        "resumed",
        json!(
            pids.iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(",")
        ),
    )];
    if let Some(p) = &problem {
        words.push(("broken", json!(p)));
    }
    say(&kv(&words));
    if problem.is_some() {
        return Ok(1);
    }
    Ok(if rec.map_err(job_err)?.is_empty() {
        0
    } else {
        1
    })
}
