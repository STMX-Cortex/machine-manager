// SPDX-License-Identifier: Apache-2.0
//! The paths part of `core/mmcore.py` (code_dir, base_dir, install_record, profile_file, data_dir, path, expand)
//! and `mmplat.default_base`, with the posixpath functions they need (expanduser, abspath, normpath, realpath).
//!
//! The environment: Python's entry points set MM_DATA and MM_PROFILE in `os.environ` (`take_data_arg`). Setting
//! the process environment is `unsafe` in Rust 2024, so this crate keeps its own overrides: [`set_env`] and
//! [`env_var`]. A caller that starts a child process passes [`env_overrides`] to it (`Command::envs`), so the
//! child sees what a Python child would see.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde_json::{Map, Value};

use crate::{MmError, fs};

static ENV: RwLock<BTreeMap<String, String>> = RwLock::new(BTreeMap::new());

/// `os.environ[name] = value` for this process and the children that get [`env_overrides`].
pub fn set_env(name: &str, value: &str) {
    if let Ok(mut m) = ENV.write() {
        m.insert(name.to_string(), value.to_string());
    }
}

/// `os.environ.get(name)`: an override from [`set_env`] first, then the process environment.
pub fn env_var(name: &str) -> Option<String> {
    if let Some(v) = ENV.read().ok().and_then(|m| m.get(name).cloned()) {
        return Some(v);
    }
    std::env::var_os(name).map(|v| v.to_string_lossy().into_owned())
}

/// The overrides [`set_env`] made, for a child process's environment.
pub fn env_overrides() -> Vec<(String, String)> {
    ENV.read()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default()
}

/// `os.environ.get(name) or None`: an empty value counts as unset.
fn env_nonempty(name: &str) -> Option<String> {
    env_var(name).filter(|v| !v.is_empty())
}

/// `mmplat.choose()`: MM_PLATFORM when it is "darwin" or "linux", else "darwin" on macOS and "linux" elsewhere.
pub fn platform() -> &'static str {
    match env_var("MM_PLATFORM").as_deref() {
        Some("darwin") => "darwin",
        Some("linux") => "linux",
        _ if cfg!(target_os = "macos") => "darwin",
        _ => "linux",
    }
}

/// `mmplat.default_base`, pure: where installs live when MM_BASE is not set. macOS
/// `~/Library/Application Support/machine-manager`; Linux `$XDG_DATA_HOME/machine-manager` (an absolute
/// XDG_DATA_HOME only), else `~/.local/share/machine-manager`.
pub fn default_base(env: impl Fn(&str) -> Option<String>, platform: &str) -> String {
    if platform == "darwin" {
        return "~/Library/Application Support/machine-manager".to_string();
    }
    let xdg = env("XDG_DATA_HOME").unwrap_or_default();
    let root = if xdg.starts_with('/') {
        xdg.as_str()
    } else {
        "~/.local/share"
    };
    join(root, "machine-manager")
}

// ------------------------------------------------------------------------------------------------ posixpath

/// `os.path.join(a, b)`.
pub fn join(a: &str, b: &str) -> String {
    if b.starts_with('/') {
        b.to_string()
    } else if a.is_empty() || a.ends_with('/') {
        format!("{a}{b}")
    } else {
        format!("{a}/{b}")
    }
}

/// `os.path.expanduser(p)`: `~` is HOME (an empty HOME counts), else the current user's home from the password
/// database; `~user` is that account's home. An unknown account, or no home, leaves the text as it is.
pub fn expanduser(p: &str) -> String {
    if !p.starts_with('~') {
        return p.to_string();
    }
    let i = p
        .get(1..)
        .and_then(|r| r.find('/'))
        .map_or(p.len(), |k| k.saturating_add(1));
    let home = if i == 1 {
        match env_var("HOME") {
            Some(h) => Some(h),
            None => mm_sys::passwd_home(None),
        }
    } else {
        mm_sys::passwd_home(p.get(1..i))
    };
    let Some(home) = home else {
        return p.to_string();
    };
    let home = home.trim_end_matches('/');
    let out = format!("{home}{}", p.get(i..).unwrap_or(""));
    if out.is_empty() { "/".to_string() } else { out }
}

/// `os.path.normpath(p)`.
pub fn normpath(p: &str) -> String {
    if p.is_empty() {
        return ".".to_string();
    }
    let initial = if p.starts_with("//") && !p.starts_with("///") {
        2
    } else if p.starts_with('/') {
        1
    } else {
        0
    };
    let mut comps: Vec<&str> = Vec::new();
    for c in p.split('/') {
        if c.is_empty() || c == "." {
            continue;
        }
        if c != ".." || (initial == 0 && comps.is_empty()) || comps.last() == Some(&"..") {
            comps.push(c);
        } else if !comps.is_empty() {
            comps.pop();
        }
    }
    let out = format!("{}{}", "/".repeat(initial), comps.join("/"));
    if out.is_empty() { ".".to_string() } else { out }
}

/// `os.path.abspath(p)`.
pub fn abspath(p: &str) -> String {
    if p.starts_with('/') {
        return normpath(p);
    }
    let cwd = std::env::current_dir()
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "/".to_string());
    normpath(&join(&cwd, p))
}

/// `os.path.realpath(p)` (not strict), as Python 3.14's posixpath does it: component by component, each symlink
/// resolved before a following `..`; a missing part or an error keeps the name as written; a symlink loop keeps
/// the looping link's path.
pub fn realpath(p: &str) -> String {
    // the stack of unresolved parts; None marks a resolved symlink, whose path is the next entry
    let mut rest: Vec<Option<String>> = p.split('/').rev().map(|s| Some(s.to_string())).collect();
    let mut part_count = rest.len();
    let mut path = if p.starts_with('/') {
        "/".to_string()
    } else {
        std::env::current_dir()
            .map(|d| d.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "/".to_string())
    };
    // symlink path -> its fully resolved target (None while it is being resolved)
    let mut seen: BTreeMap<String, Option<String>> = BTreeMap::new();
    while part_count > 0 {
        let Some(entry) = rest.pop() else { break };
        let Some(name) = entry else {
            if let Some(Some(link)) = rest.pop() {
                seen.insert(link, Some(path.clone()));
            }
            continue;
        };
        part_count = part_count.saturating_sub(1);
        if name.is_empty() || name == "." {
            continue;
        }
        if name == ".." {
            path = match path.rfind('/') {
                Some(0) | None => "/".to_string(),
                Some(k) => path.get(..k).unwrap_or("/").to_string(),
            };
            continue;
        }
        let newpath = if path == "/" {
            format!("/{name}")
        } else {
            format!("{path}/{name}")
        };
        let Ok(meta) = std::fs::symlink_metadata(&newpath) else {
            path = newpath; // an error is ignored (not strict)
            continue;
        };
        if !meta.file_type().is_symlink() {
            path = newpath;
            continue;
        }
        if let Some(cached) = seen.get(&newpath) {
            path = match cached {
                Some(resolved) => resolved.clone(),
                None => newpath, // a symlink loop
            };
            continue;
        }
        let Ok(target) = std::fs::read_link(&newpath) else {
            path = newpath;
            continue;
        };
        let target = target.to_string_lossy().into_owned();
        if target.starts_with('/') {
            path = "/".to_string();
        }
        seen.insert(newpath.clone(), None);
        rest.push(Some(newpath));
        rest.push(None);
        let parts: Vec<&str> = target.split('/').collect();
        part_count = part_count.saturating_add(parts.len());
        rest.extend(parts.into_iter().rev().map(|s| Some(s.to_string())));
    }
    path
}

/// `os.path.splitext(os.path.basename(p))[0]`.
fn stem(p: &str) -> String {
    let base = p.rsplit('/').next().unwrap_or(p);
    // posixpath._splitext: the last dot, with a character other than a dot before it
    match base.rfind('.') {
        Some(i) if base.get(..i).is_some_and(|h| h.chars().any(|c| c != '.')) => {
            base.get(..i).unwrap_or(base).to_string()
        }
        _ => base.to_string(),
    }
}

fn to_path(s: String) -> PathBuf {
    PathBuf::from(s)
}

// ------------------------------------------------------------------------------------------------ mmcore

/// The code folder (Python `CODE`): env MM_CODE, else the folder above the executable's `bin/`.
pub fn code_dir() -> PathBuf {
    if let Some(c) = env_nonempty("MM_CODE") {
        return to_path(abspath(&expanduser(&c)));
    }
    std::env::current_exe()
        .ok()
        .and_then(|e| std::fs::canonicalize(e).ok())
        .and_then(|e| e.parent().and_then(Path::parent).map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Where installs live: MM_BASE, else [`default_base`] for this platform.
pub fn base_dir() -> PathBuf {
    let b = env_nonempty("MM_BASE").unwrap_or_else(|| default_base(env_var, platform()));
    to_path(abspath(&expanduser(&b)))
}

/// base_dir()/install.json, written by `mm install`: {profile, data, ...}; None when not installed (and None for a
/// record the port rejects: [`install_record_checked`] surfaces that).
pub fn install_record() -> Option<Map<String, Value>> {
    install_record_checked().ok().flatten()
}

/// install_record() with the port's JSON restrictions as an error (fs::read_json_checked).
pub fn install_record_checked() -> Result<Option<Map<String, Value>>, MmError> {
    match fs::read_json_checked(&base_dir().join("install.json"))? {
        Some(Value::Object(m)) => Ok(Some(m)),
        _ => Ok(None),
    }
}

fn record_str(rec: &Map<String, Value>, key: &str) -> Option<String> {
    rec.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The profile's path: MM_PROFILE (a path, or a name in the code's profiles/), else the installed one.
pub fn profile_file() -> Result<PathBuf, MmError> {
    if let Some(p) = env_nonempty("MM_PROFILE") {
        if p.contains('/') || p.ends_with(".toml") {
            return Ok(to_path(abspath(&expanduser(&p))));
        }
        return Ok(code_dir().join("profiles").join(format!("{p}.toml")));
    }
    if let Some(p) = install_record_checked()?.and_then(|r| record_str(&r, "profile")) {
        return Ok(PathBuf::from(p));
    }
    Err(MmError::new(
        "E_NO_PROFILE",
        "no profile chosen",
        "mm init --profile <name>, or --profile <file>, or mm install",
    ))
}

/// The live data folder: MM_DATA, else the installed one (when MM_PROFILE is not set), else
/// base_dir()/<profile name>.
pub fn data_dir() -> Result<PathBuf, MmError> {
    if let Some(d) = env_nonempty("MM_DATA") {
        return Ok(to_path(abspath(&expanduser(&d))));
    }
    if env_nonempty("MM_PROFILE").is_none()
        && let Some(d) = install_record_checked()?.and_then(|r| record_str(&r, "data"))
    {
        return Ok(PathBuf::from(d));
    }
    let prof = profile_file()?;
    Ok(base_dir().join(stem(&prof.to_string_lossy())))
}

/// The data folder; kept as a short name (Python `root`).
pub fn root() -> Result<PathBuf, MmError> {
    data_dir()
}

/// `os.path.join(data_dir(), *parts)`.
pub fn path(parts: &[&str]) -> Result<PathBuf, MmError> {
    let mut p = data_dir()?;
    for part in parts {
        p.push(part);
    }
    Ok(p)
}

/// `~` and `{name}` placeholders ({claude_tmp}, {data}, {code}, and the caller's own, which win).
pub fn expand(p: &str, extra: &[(&str, &str)]) -> String {
    let uid = rustix::process::getuid().as_raw();
    let mut vals: Vec<(String, String)> = vec![
        (
            "claude_tmp".to_string(),
            format!("/private/tmp/claude-{uid}"),
        ),
        (
            "code".to_string(),
            code_dir().to_string_lossy().into_owned(),
        ),
    ];
    if let Ok(d) = data_dir() {
        vals.push(("data".to_string(), d.to_string_lossy().into_owned()));
    }
    for (k, v) in extra {
        match vals.iter_mut().find(|(n, _)| n == k) {
            Some(slot) => slot.1 = (*v).to_string(),
            None => vals.push(((*k).to_string(), (*v).to_string())),
        }
    }
    let mut out = p.to_string();
    for (k, v) in &vals {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    expanduser(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix() {
        assert_eq!(normpath("/a//b/./c/../d/"), "/a/b/d");
        assert_eq!(normpath("//a"), "//a");
        assert_eq!(normpath("///a"), "/a");
        assert_eq!(normpath("../a/.."), "..");
        assert_eq!(normpath(""), ".");
        assert_eq!(join("a/", "b"), "a/b");
        assert_eq!(join("a", "/b"), "/b");
        assert_eq!(stem("/x/y/work.toml"), "work");
        assert_eq!(stem("/x/.hidden"), ".hidden");
        assert_eq!(stem("/x/a.b.toml"), "a.b");
        assert_eq!(
            expanduser("~no-such-account-mm-test/x"),
            "~no-such-account-mm-test/x"
        );
        let root = expanduser("~root/mm");
        assert!(root == "/var/root/mm" || root == "/root/mm", "{root}");
    }

    #[test]
    fn default_bases() {
        let none = |_: &str| None;
        assert_eq!(
            default_base(none, "darwin"),
            "~/Library/Application Support/machine-manager"
        );
        assert_eq!(
            default_base(none, "linux"),
            "~/.local/share/machine-manager"
        );
        let rel = |_: &str| Some("rel/x".to_string());
        assert_eq!(default_base(rel, "linux"), "~/.local/share/machine-manager");
        let abs = |_: &str| Some("/srv/data/".to_string());
        assert_eq!(default_base(abs, "linux"), "/srv/data/machine-manager");
    }
}
