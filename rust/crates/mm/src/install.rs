// SPDX-License-Identifier: Apache-2.0
//! The service and hook parts of core/mminstall.py that need no other port crate: the labels, the LaunchAgent
//! plist (plistlib.dumps, byte for byte), the hook entries in delivery.settings_file, the backups, and launchctl
//! through the MM_LAUNCHCTL test hook. The LaunchAgents and hooks start the Rust `mm` binary ([`mm_argv`]).

use std::path::{Path, PathBuf};

use mm_base::pyjson::{self, DumpOpts};
use mm_base::{MmError, paths, py};
use mm_jobs::Outside as _;
use serde_json::{Map, Value, json};

/// `mminstall.HOOK_EVENTS`: (event, matcher).
pub const HOOK_EVENTS: [(&str, &str); 4] = [
    ("SessionStart", "*"),
    ("UserPromptSubmit", "*"),
    ("PostToolUse", "*"),
    ("PreToolUse", "Agent|Task|Workflow|Bash"),
];

/// launchd's wait from SIGTERM to its forced kill; over self.stop_deadline_s (at most 15).
pub const EXIT_TIMEOUT_S: i64 = 20;

/// The program the services, hooks and workers start: this executable (its real, absolute path). An error when it
/// cannot be found (R5 S2): a bare `mm` would be whatever PATH finds.
pub fn mm_exe() -> Result<PathBuf, MmError> {
    let fail = |what: String| {
        MmError::new(
            "E_EXE",
            format!("cannot find this program's own path: {what}"),
            "run mm again by its full path",
        )
    };
    let exe = std::env::current_exe().map_err(|e| fail(py::oserror_text(&e, None)))?;
    let real = std::fs::canonicalize(&exe)
        .map_err(|e| fail(py::oserror_text(&e, Some(&exe.to_string_lossy()))))?;
    if !real.is_absolute() {
        return Err(fail(real.to_string_lossy().into_owned()));
    }
    Ok(real)
}

/// `mminstall.mm_argv(*args)`: the Rust binary and the arguments (Python: `[python, -I, <code>/bin/mm, ...]`).
pub fn mm_argv(args: &[&str]) -> Result<Vec<String>, MmError> {
    let mut v = vec![mm_exe()?.to_string_lossy().into_owned()];
    v.extend(args.iter().map(|a| (*a).to_string()));
    Ok(v)
}

/// `labels(profile)`: the supervisor's and the watchdog's service labels.
pub fn labels(profile: &Map<String, Value>) -> Result<(String, String), MmError> {
    mm_jobs::service::labels(profile).map_err(job_err)
}

/// The platform's service manager: "launchd" or "systemd" (`mmread.plat.SERVICE`).
pub fn service() -> &'static str {
    mm_jobs::SYSTEM.service()
}

/// `agents_dir()`.
pub fn agents_dir() -> PathBuf {
    mm_jobs::service::agents_dir(&mm_jobs::SYSTEM)
}

// ------------------------------------------------------------------------------------------------ plist

fn plist_escape(t: &str) -> Result<String, MmError> {
    // plistlib._controlCharPat: C0 controls but tab, LF and CR
    if t.chars()
        .any(|c| c < ' ' && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Err(MmError::new(
            "E_INSTALL",
            "strings can't contain control characters; use bytes instead",
            "correct the profile path or the data folder",
        ));
    }
    Ok(t.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;"))
}

fn plist_value(v: &Value, depth: usize, out: &mut String) -> Result<(), MmError> {
    let tabs = "\t".repeat(depth);
    match v {
        Value::Bool(b) => {
            out.push_str(&format!("{tabs}<{}/>\n", if *b { "true" } else { "false" }))
        }
        Value::Number(n) if n.is_f64() => out.push_str(&format!(
            "{tabs}<real>{}</real>\n",
            py::float_repr(n.as_f64().unwrap_or(f64::NAN))
        )),
        Value::Number(n) => out.push_str(&format!(
            "{tabs}<integer>{}</integer>\n",
            py::number_text(n)
        )),
        Value::String(s) => out.push_str(&format!("{tabs}<string>{}</string>\n", plist_escape(s)?)),
        Value::Array(a) if a.is_empty() => out.push_str(&format!("{tabs}<array/>\n")),
        Value::Array(a) => {
            out.push_str(&format!("{tabs}<array>\n"));
            for x in a {
                plist_value(x, depth.saturating_add(1), out)?;
            }
            out.push_str(&format!("{tabs}</array>\n"));
        }
        Value::Object(m) if m.is_empty() => out.push_str(&format!("{tabs}<dict/>\n")),
        Value::Object(m) => {
            out.push_str(&format!("{tabs}<dict>\n"));
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let inner = "\t".repeat(depth.saturating_add(1));
            for k in keys {
                out.push_str(&format!("{inner}<key>{}</key>\n", plist_escape(k)?));
                if let Some(x) = m.get(k) {
                    plist_value(x, depth.saturating_add(1), out)?;
                }
            }
            out.push_str(&format!("{tabs}</dict>\n"));
        }
        Value::Null => {
            return Err(MmError::new(
                "E_INSTALL",
                "unsupported type: <class 'NoneType'>",
                "correct the profile",
            ));
        }
    }
    Ok(())
}

/// `plistlib.dumps(d)` (XML, sorted keys) of a JSON object.
pub fn plist_dumps(d: &Value) -> Result<String, MmError> {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n",
    );
    plist_value(d, 0, &mut out)?;
    out.push_str("</plist>\n");
    Ok(out)
}

/// `plist(label, args, env, keepalive, start_interval)`: one LaunchAgent. KeepAlive for the supervisor, or a run
/// every start_interval s (the watchdog, schedule.watchdog_s). `env` must hold MM_DATA.
pub fn plist(
    label: &str,
    args: &[&str],
    env: &Map<String, Value>,
    keepalive: bool,
    start_interval: i64,
) -> Result<String, MmError> {
    let data = env.get("MM_DATA").map(py::str_of).unwrap_or_default();
    let out = paths::join(&paths::join(&data, "state"), &format!("{label}.out"));
    let mut d = Map::new();
    d.insert("Label".into(), json!(label));
    d.insert("ProgramArguments".into(), json!(mm_argv(args)?));
    d.insert("EnvironmentVariables".into(), Value::Object(env.clone()));
    d.insert("RunAtLoad".into(), json!(true));
    d.insert("ExitTimeOut".into(), json!(EXIT_TIMEOUT_S));
    d.insert("ProcessType".into(), json!("Interactive"));
    d.insert("StandardOutPath".into(), json!(out));
    d.insert("StandardErrorPath".into(), json!(out));
    if keepalive {
        d.insert("KeepAlive".into(), json!(true));
        d.insert("ThrottleInterval".into(), json!(10));
    } else {
        d.insert("StartInterval".into(), json!(start_interval));
    }
    plist_dumps(&Value::Object(d))
}

// ------------------------------------------------------------------------------------------------ backups

/// `time.strftime("%Y%m%d-%H%M%S")` (local time, the test clock included).
pub fn stamp_time() -> String {
    mm_base::time::now_local(None)
        .replace(['-', ':'], "")
        .replacen(' ', "-", 1)
}

fn io_err(what: &str, p: &Path, e: &std::io::Error) -> MmError {
    MmError::new(
        "E_INSTALL",
        format!("cannot {what} {}: {}", p.to_string_lossy(), e.kind()),
        "check the folder, then retry",
    )
}

/// `shutil.copy2(src, dst)`: the bytes, the mode and the times.
pub fn copy2(src: &Path, dst: &Path) -> Result<(), MmError> {
    std::fs::copy(src, dst).map_err(|e| io_err("copy to", dst, &e))?;
    if let Ok(meta) = std::fs::metadata(src) {
        let mut times = std::fs::FileTimes::new();
        if let Ok(t) = meta.modified() {
            times = times.set_modified(t);
        }
        if let Ok(t) = meta.accessed() {
            times = times.set_accessed(t);
        }
        if let Ok(f) = std::fs::File::options().write(true).open(dst) {
            let _ = f.set_times(times);
        }
    }
    Ok(())
}

/// `backup(f)`: a copy beside f that never overwrites an earlier copy (two in the same second get -2, -3, ...).
/// None when f does not exist.
pub fn backup(f: &Path) -> Result<Option<PathBuf>, MmError> {
    if !f.exists() {
        return Ok(None);
    }
    let base = format!(
        "{}.bak-before-machine-manager-{}",
        f.to_string_lossy(),
        stamp_time()
    );
    let mut b = PathBuf::from(&base);
    let mut n: u64 = 1;
    while std::fs::symlink_metadata(&b).is_ok() {
        n = n.saturating_add(1);
        b = PathBuf::from(format!("{base}-{n}"));
    }
    copy2(f, &b)?;
    Ok(Some(b))
}

// ------------------------------------------------------------------------------------------------ hooks

/// `hook_command(event, env)`: the hook's shell command line. It carries MM_CODE when the environment has it (R5 S1):
/// the Rust binary need not sit in `<code>/bin/`.
pub fn hook_command(event: &str, env: &Map<String, Value>) -> Result<String, MmError> {
    let g = |k: &str| env.get(k).map(py::str_of).unwrap_or_default();
    let code = match env.get("MM_CODE") {
        Some(c) => format!("MM_CODE={} ", py::shlex_quote(&py::str_of(c))),
        None => String::new(),
    };
    Ok(format!(
        "MM_PROFILE={} MM_DATA={} {code}{} hook --event {event}",
        py::shlex_quote(&g("MM_PROFILE")),
        py::shlex_quote(&g("MM_DATA")),
        mm_argv(&[])?
            .iter()
            .map(|a| py::shlex_quote(a))
            .collect::<Vec<_>>()
            .join(" ")
    ))
}

/// The programs whose hook commands are ours (R5 B3): the binary the prior install record names, this binary, and
/// the Python `<code>/bin/mm` an earlier Python install wrote.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ours(pub Vec<String>);

impl Ours {
    /// From the prior install record (`install.json`, read before it is replaced) and this binary.
    pub fn new(prior: Option<&Map<String, Value>>) -> Ours {
        let mut v: Vec<String> = Vec::new();
        if let Some(Value::String(b)) = prior.and_then(|r| r.get("binary"))
            && !b.is_empty()
        {
            v.push(b.clone());
        }
        if let Ok(exe) = mm_exe() {
            v.push(exe.to_string_lossy().into_owned());
        }
        v.push(
            paths::code_dir()
                .join("bin")
                .join("mm")
                .to_string_lossy()
                .into_owned(),
        );
        v.dedup();
        Ours(v)
    }

    /// The prior install record at `<base>/install.json` (None when missing or unreadable, as Python's read_json).
    pub fn from_record() -> Ours {
        let rec = match mm_base::fs::read_json(&paths::base_dir().join("install.json")) {
            Some(Value::Object(m)) => Some(m),
            _ => None,
        };
        Ours::new(rec.as_ref())
    }
}

/// `is_ours(cmd)`: a hook command of ours: ` hook --event ` and one of the programs in `ours`.
pub fn is_ours(cmd: Option<&Value>, ours: &Ours) -> bool {
    let Some(Value::String(c)) = cmd else {
        return false;
    };
    c.contains(" hook --event ") && ours.0.iter().any(|p| c.contains(p.as_str()))
}

/// `remove_hooks(doc)`: our hook entries out; empty groups and events go, `hooks` goes when empty.
pub fn remove_hooks(doc: &mut Map<String, Value>, ours: &Ours) {
    let mut hooks = match doc.get("hooks") {
        Some(Value::Object(h)) => h.clone(),
        _ => Map::new(),
    };
    let events: Vec<String> = hooks.keys().cloned().collect();
    for event in events {
        let groups: Vec<Value> = match hooks.get(&event) {
            Some(Value::Array(a)) => a.clone(),
            _ => Vec::new(),
        };
        let mut kept = Vec::new();
        for group in groups {
            let Value::Object(g) = group else {
                continue;
            };
            let hs: Vec<Value> = match g.get("hooks") {
                Some(Value::Array(a)) => a
                    .iter()
                    .filter(|h| !is_ours(h.get("command"), ours))
                    .cloned()
                    .collect(),
                _ => Vec::new(),
            };
            if !hs.is_empty() {
                let mut ng = g.clone();
                ng.insert("hooks".into(), Value::Array(hs));
                kept.push(Value::Object(ng));
            } else if !g.get("hooks").is_some_and(py::truthy) {
                kept.push(Value::Object(g));
            }
        }
        if kept.is_empty() {
            hooks.remove(&event);
        } else {
            hooks.insert(event, Value::Array(kept));
        }
    }
    if doc.contains_key("hooks") {
        if hooks.is_empty() {
            doc.remove("hooks");
        } else {
            doc.insert("hooks".into(), Value::Object(hooks));
        }
    }
}

/// `add_hooks(doc, env)`: our entries beside the existing ones; idempotent.
pub fn add_hooks(
    doc: &mut Map<String, Value>,
    env: &Map<String, Value>,
    ours: &Ours,
) -> Result<(), MmError> {
    remove_hooks(doc, ours);
    let mut hooks = match doc.get("hooks") {
        Some(Value::Object(h)) => h.clone(),
        _ => Map::new(),
    };
    for (event, matcher) in HOOK_EVENTS {
        let entry = json!({"matcher": matcher, "hooks": [
            {"type": "command", "command": hook_command(event, env)?, "timeout": 2}]});
        match hooks.get_mut(event) {
            Some(Value::Array(a)) => a.push(entry),
            _ => {
                hooks.insert(event.to_string(), json!([entry]));
            }
        }
    }
    doc.insert("hooks".into(), Value::Object(hooks));
    Ok(())
}

/// `_same_settings(a, b)`: equal JSON, where an empty "hooks" object counts as no "hooks" key.
pub fn same_settings(a: &Value, b: &Value) -> bool {
    fn norm(d: &Value) -> Value {
        match d {
            Value::Object(m) => Value::Object(
                m.iter()
                    .filter(|(k, v)| !(k.as_str() == "hooks" && !py::truthy(v)))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
    mm_decide::py_eq(&norm(a), &norm(b))
}

/// `json.dumps(doc, indent=2) + "\n"`: the hooks file as install writes it.
pub fn hooks_text(doc: &Map<String, Value>) -> String {
    let opts = DumpOpts {
        indent: Some(2),
        ..DumpOpts::default()
    };
    format!("{}\n", pyjson::dumps(&Value::Object(doc.clone()), &opts))
}

// ------------------------------------------------------------------------------------------------ errors

/// An mm-jobs error as one line: an MMError keeps its own line; any other (Python: a traceback) is E_JOB.
pub fn job_err(e: mm_jobs::JobError) -> MmError {
    if e.class == "MMError" {
        let (code, rest) = e.msg.split_once(' ').unwrap_or((e.msg.as_str(), ""));
        let (what, fix) = rest.rsplit_once("; fix: ").unwrap_or((rest, "mm check"));
        return MmError::new(code, what, fix);
    }
    MmError::new(
        "E_JOB",
        format!("{}: {}", e.class, e.msg),
        "mm check; report it",
    )
}

/// `"%s" % rc` of an optional return code (None as Python prints it).
pub fn rc_text(rc: Option<i32>) -> String {
    rc.map_or_else(|| "None".to_string(), |r| r.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_matches_plistlib() {
        // python3 -I -c 'import plistlib; print(repr(plistlib.dumps(d).decode()))' for this d
        let d = json!({"Label": "com.example.mm",
            "ProgramArguments": ["/opt/mm/bin/mm", "run", "--allow-live-slots"],
            "EnvironmentVariables": {"MM_PROFILE": "/p/a&b<c>.toml", "PATH": "/usr/bin:/bin", "MM_DATA": "/d"},
            "RunAtLoad": true, "ExitTimeOut": 20, "KeepAlive": true, "Empty": [], "EmptyD": {}, "F": false,
            "Neg": -5, "Uni": "caf\u{e9} \"q\" 's\r\nx\ry\tz"});
        let want = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>Empty</key>\n\t<array/>\n\t<key>EmptyD</key>\n\t<dict/>\n\t<key>EnvironmentVariables</key>\n\t<dict>\n\t\t<key>MM_DATA</key>\n\t\t<string>/d</string>\n\t\t<key>MM_PROFILE</key>\n\t\t<string>/p/a&amp;b&lt;c&gt;.toml</string>\n\t\t<key>PATH</key>\n\t\t<string>/usr/bin:/bin</string>\n\t</dict>\n\t<key>ExitTimeOut</key>\n\t<integer>20</integer>\n\t<key>F</key>\n\t<false/>\n\t<key>KeepAlive</key>\n\t<true/>\n\t<key>Label</key>\n\t<string>com.example.mm</string>\n\t<key>Neg</key>\n\t<integer>-5</integer>\n\t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>/opt/mm/bin/mm</string>\n\t\t<string>run</string>\n\t\t<string>--allow-live-slots</string>\n\t</array>\n\t<key>RunAtLoad</key>\n\t<true/>\n\t<key>Uni</key>\n\t<string>caf\u{e9} \"q\" 's\nx\ny\tz</string>\n</dict>\n</plist>\n";
        assert_eq!(plist_dumps(&d).unwrap(), want);
        assert!(plist_dumps(&json!({"a": "x\u{1}"})).is_err());
    }

    #[test]
    fn hooks_add_and_remove() {
        let env: Map<String, Value> =
            serde_json::from_value(json!({"MM_PROFILE": "/p/t.toml", "MM_DATA": "/d d"})).unwrap();
        let mut doc: Map<String, Value> = serde_json::from_value(json!({"other": 1,
            "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "keep-me"}]}]}}))
        .unwrap();
        let before = Value::Object(doc.clone());
        let ours = Ours::new(None);
        add_hooks(&mut doc, &env, &ours).unwrap();
        add_hooks(&mut doc, &env, &ours).unwrap();
        let pre = doc["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 2, "idempotent: {pre:?}");
        assert_eq!(pre[1]["matcher"], json!("Agent|Task|Workflow|Bash"));
        let cmd = pre[1]["hooks"][0]["command"].as_str().unwrap();
        assert!(
            cmd.starts_with("MM_PROFILE=/p/t.toml MM_DATA='/d d' "),
            "{cmd}"
        );
        assert!(cmd.ends_with(" hook --event PreToolUse"), "{cmd}");
        assert_eq!(doc["hooks"].as_object().unwrap().len(), 4);
        remove_hooks(&mut doc, &ours);
        assert!(same_settings(&before, &Value::Object(doc.clone())));
        let mut only: Map<String, Value> = Map::new();
        add_hooks(&mut only, &env, &ours).unwrap();
        remove_hooks(&mut only, &ours);
        assert!(only.is_empty(), "{only:?}");
        assert!(hooks_text(&doc).starts_with("{\n  \"other\": 1,\n  \"hooks\": {\n"));
    }

    #[test]
    fn hooks_of_the_prior_binary_are_ours() {
        // R5 B3: binary A installed, binary B reinstalls: A's hooks go, unrelated ones stay
        let a_cmd = "MM_PROFILE=/p/t.toml MM_DATA=/d /opt/mm-a/mm hook --event Stop";
        let mut doc: Map<String, Value> = serde_json::from_value(json!({"hooks": {"Stop": [
            {"matcher": "*", "hooks": [{"type": "command", "command": a_cmd}]},
            {"matcher": "*", "hooks": [{"type": "command", "command": "/opt/other hook --event Stop"}]}]}}))
        .unwrap();
        let prior: Map<String, Value> =
            serde_json::from_value(json!({"binary": "/opt/mm-a/mm"})).unwrap();
        assert!(!is_ours(Some(&json!(a_cmd)), &Ours::new(None)));
        let ours = Ours::new(Some(&prior));
        assert!(is_ours(Some(&json!(a_cmd)), &ours));
        remove_hooks(&mut doc, &ours);
        let left = doc["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(
            left[0]["hooks"][0]["command"],
            json!("/opt/other hook --event Stop")
        );
    }

    #[test]
    fn hook_command_carries_mm_code() {
        let env: Map<String, Value> =
            serde_json::from_value(json!({"MM_PROFILE": "/p", "MM_DATA": "/d", "MM_CODE": "/c o"}))
                .unwrap();
        let cmd = hook_command("Stop", &env).unwrap();
        assert!(
            cmd.starts_with("MM_PROFILE=/p MM_DATA=/d MM_CODE='/c o' /"),
            "{cmd}"
        );
        assert!(mm_exe().unwrap().is_absolute());
    }

    #[test]
    fn labels_and_stamp() {
        let p: Map<String, Value> =
            serde_json::from_value(json!({"service": {"label_prefix": "com.x.y"}})).unwrap();
        assert_eq!(
            labels(&p).unwrap(),
            ("com.x.y".to_string(), "com.x.y-watchdog".to_string())
        );
        let d: Map<String, Value> = serde_json::from_value(json!({"service": {}})).unwrap();
        assert_eq!(labels(&d).unwrap().0, mm_base::DEFAULT_LABEL_PREFIX);
        let s = stamp_time();
        assert_eq!(s.len(), 15, "{s}");
        assert_eq!(s.as_bytes()[8], b'-');
    }
}
