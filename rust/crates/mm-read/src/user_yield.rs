// SPDX-License-Identifier: Apache-2.0
//! Probes for `[user_yield]` (contract 1.3, 1.9 and 5.2): Linux DRM monitors and their screen sleep (`dpms`), Linux
//! loginctl sessions (with the lock hint), macOS ioreg console/HID idle, the `yield_procs` process match and the
//! `manual_flags` file check.
//!
//! Commands are resolved ONLY from fixed absolute paths (no `PATH` lookup; R2-1 B1). Every external dependency
//! (DRM root path, [`crate::Runner`], current username) is a seam so tests can drive all paths deterministically
//! without real hardware.
//!
//! Error texts are returned as they are: the supervisor masks them once, where it builds the status reasons, the
//! decision log and the USER_YIELD alert.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::Runner;
use crate::parse::Proc;

/// Default Linux DRM sysfs directory.
pub const DRM_ROOT: &str = "/sys/class/drm";
/// Maximum bytes read from a single DRM `status` file (contract 1.3), and from a single `dpms` file (contract 5.2).
pub const DRM_STATUS_MAX_BYTES: usize = 64;
/// Bytes of a Linux process name (`comm`) the kernel keeps; longer names are cut to this (contract 5.2).
pub const LINUX_COMM_BYTES: usize = 15;
/// Maximum stdout bytes captured from a single `loginctl` invocation (contract 1.3).
pub const LOGINCTL_MAX_BYTES: usize = 64 * 1024;
/// Maximum number of sessions queried per tick from `loginctl list-sessions` (R2-10 N6).
pub const MAX_SESSIONS: usize = 64;
/// Maximum stdout bytes captured from a single `ioreg` invocation (matches storage collector).
pub const IOREG_MAX_BYTES: usize = 2 << 20;
/// Maximum container depth for `ioreg` plist parsing.
pub const IOREG_DEPTH_MAX: usize = 32;
/// Maximum node count for `ioreg` plist parsing.
pub const IOREG_NODES_MAX: usize = 16384;

/// Fixed absolute candidate paths for Linux `loginctl` (R2-1 B1; no `PATH` lookup).
pub const LOGINCTL_PATHS: &[&str] = &[
    "/usr/bin/loginctl",
    "/bin/loginctl",
    "/run/current-system/sw/bin/loginctl",
];

/// Fixed absolute candidate path for macOS `ioreg` (R2-1 B1; no `PATH` lookup).
pub const IOREG_PATHS: &[&str] = &["/usr/sbin/ioreg"];

/// Real [`Runner`] backed by [`crate::run_bounded`] (`mm-sys` `spawn_new_session`, bounded output, no shell).
/// Requires `argv[0]` to be an existing regular executable at an absolute path; preserves the runner's error text
/// (e.g. `"read command timed out"`, `"read command exceeded N bytes"`, `"read command could not start"`) when
/// returning `rc = None` (R2-9 N4).
#[derive(Debug, Clone, Copy)]
pub struct BoundedRunner {
    pub max_bytes: usize,
}

impl BoundedRunner {
    pub const fn new(max_bytes: usize) -> Self {
        Self { max_bytes }
    }
}

impl Runner for BoundedRunner {
    fn run(&self, argv: &[String], timeout: f64) -> (Option<i32>, String) {
        let Some(prog) = argv.first() else {
            return (None, "could not start".to_string());
        };
        let path = Path::new(prog);
        if !path.is_absolute() || !is_executable_file(path) {
            return (None, "could not start".to_string());
        }
        let (rc, out, error) = crate::run::run_bounded(argv, timeout, self.max_bytes, None);
        if let Some(err) = error {
            return (None, err);
        }
        match String::from_utf8(out) {
            Ok(s) => (rc, s),
            Err(_) => (None, "invalid utf-8".to_string()),
        }
    }
}

/// Return the first candidate that is an existing regular file with an execute bit (no `PATH` lookup; R2-1 B1).
pub fn first_fixed_program(candidates: &[&str]) -> Option<PathBuf> {
    candidates
        .iter()
        .map(Path::new)
        .find(|p| p.is_absolute() && is_executable_file(p))
        .map(Path::to_path_buf)
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(meta) => meta.is_file() && (meta.permissions().mode() & 0o111 != 0),
        Err(_) => false,
    }
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

/// Parsed fields of `loginctl show-session <id> -p Type -p State -p Class -p Name -p LockedHint -p Remote`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionInfo {
    pub session_type: String,
    pub state: String,
    pub class: String,
    pub name: String,
    /// `LockedHint=yes` (any case): the session is locked and is not a person (contract 5.2). A missing
    /// `LockedHint` key (older systemd) is `false`.
    pub locked: bool,
    /// `Remote=yes` (any case): logind marks the session remote (contract 7.2). Only `wayland`/`x11` sessions can be
    /// persons, so an SSH (`tty`) session never counts. A missing `Remote` key or any other text is `false` (never an
    /// error).
    pub remote: bool,
}

/// The persons a Linux `loginctl` probe found (contract 7.2).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinuxPersons {
    /// Every counted person name, sorted and without repeats.
    pub persons: Vec<String>,
    /// The names of the persons whose session is remote (`Remote=yes`): a subset of `persons`, sorted and without
    /// repeats.
    pub remote_persons: Vec<String>,
}

/// Connected Linux DRM monitors and the ones among them whose screen sleeps (contract 5.2).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DrmMonitors {
    /// Every connected `card*-*` connector (awake and asleep), sorted.
    pub connected: Vec<String>,
    /// The connected connectors whose sibling `dpms` text is not `on` (a subset of `connected`), sorted.
    pub asleep: Vec<String>,
}

impl DrmMonitors {
    /// The connected monitors that are awake (`connected` minus `asleep`).
    pub fn awake(&self) -> Vec<String> {
        self.connected
            .iter()
            .filter(|m| !self.asleep.contains(m))
            .cloned()
            .collect()
    }
}

/// Parsed macOS console session state from `ioreg -n Root -d 1 -a`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MacConsoleInfo {
    pub console_user: bool,
    pub locked: bool,
}

/// Combined macOS console and HID idle probe result from `ioreg`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MacIdleProbe {
    pub idle_s: f64,
    pub console_user: bool,
    pub locked: bool,
}

/// Check if a directory entry name matches `/sys/class/drm/card*-*`.
fn is_drm_connector_name(name: &str) -> bool {
    name.strip_prefix("card")
        .is_some_and(|rest| rest.contains('-'))
}

/// Read a small sysfs text file with the [`DRM_STATUS_MAX_BYTES`] bound: `None` when it cannot be opened or read, or
/// when it holds more than the bound (an oversized file is never matched).
fn read_small_text(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    let limit = u64::try_from(DRM_STATUS_MAX_BYTES.saturating_add(1)).unwrap_or(65);
    file.take(limit).read_to_end(&mut buf).ok()?;
    if buf.len() > DRM_STATUS_MAX_BYTES {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Read connected Linux DRM monitors under `drm_root` (contract 1.3).
/// Missing `drm_root` returns an empty list (not a failure); unreadable or oversized (> 64 bytes) single files are skipped.
pub fn read_drm_monitors(drm_root: &Path) -> Vec<String> {
    read_drm_monitor_states(drm_root).connected
}

/// Read connected Linux DRM monitors under `drm_root` and their screen sleep (contract 1.3 and 5.2).
/// For each connected `card*-*`, the sibling `dpms` file is read with the same 64-byte bound: a missing, unreadable
/// or oversized `dpms` = awake; trimmed text `on` (any case) = awake; any other text = asleep. A missing `drm_root`
/// gives empty lists (not a failure).
pub fn read_drm_monitor_states(drm_root: &Path) -> DrmMonitors {
    let Ok(entries) = std::fs::read_dir(drm_root) else {
        return DrmMonitors::default();
    };
    let mut out = DrmMonitors::default();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !is_drm_connector_name(name_str) {
            continue;
        }
        let Some(status) = read_small_text(&entry.path().join("status")) else {
            continue;
        };
        if !status.trim().eq_ignore_ascii_case("connected") {
            continue;
        }
        out.connected.push(name_str.to_string());
        if let Some(dpms) = read_small_text(&entry.path().join("dpms"))
            && !dpms.trim().eq_ignore_ascii_case("on")
        {
            out.asleep.push(name_str.to_string());
        }
    }
    out.connected.sort();
    out.asleep.sort();
    out
}

/// Parse session IDs from `loginctl list-sessions --no-legend`.
pub fn parse_loginctl_sessions(list_out: &str) -> Vec<String> {
    list_out
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(str::to_string)
        .collect()
}

/// Parse `loginctl show-session` output, requiring all four keys (`Type`, `State`, `Class`, `Name`) to be present
/// (R2-4 S3). An empty value (e.g. `Name=`) is allowed and counts as "not a person". `LockedHint` is optional
/// (contract 5.2): `yes` in any case = locked; missing or any other text = not locked. `Remote` is optional too
/// (contract 7.2): `yes` in any case = remote; missing or any other text = local.
pub fn parse_loginctl_show_checked(show_out: &str) -> Result<SessionInfo, String> {
    let mut info = SessionInfo::default();
    let (mut has_type, mut has_state, mut has_class, mut has_name) = (false, false, false, false);
    for line in show_out.lines() {
        let line = line.trim_end_matches('\r');
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "Type" => {
                has_type = true;
                info.session_type = v.to_string();
            }
            "State" => {
                has_state = true;
                info.state = v.to_string();
            }
            "Class" => {
                has_class = true;
                info.class = v.to_string();
            }
            "Name" => {
                has_name = true;
                info.name = v.to_string();
            }
            "LockedHint" => {
                info.locked = v.eq_ignore_ascii_case("yes");
            }
            "Remote" => {
                info.remote = v.eq_ignore_ascii_case("yes");
            }
            _ => {}
        }
    }
    for (present, key) in [
        (has_type, "Type"),
        (has_state, "State"),
        (has_class, "Class"),
        (has_name, "Name"),
    ] {
        if !present {
            return Err(format!("loginctl show-session missing {key}"));
        }
    }
    Ok(info)
}

/// True when a Linux `loginctl` session counts as an active person, comparing `self_user` by raw bytes (R2-12 N8).
/// A non-UTF-8 OS username never matches a valid UTF-8 `loginctl` `Name` text because raw bytes are compared directly.
/// A locked session (`LockedHint=yes`) is never a person (contract 5.2).
pub fn is_active_person_bytes(
    info: &SessionInfo,
    ignore_users: &[&str],
    self_user: Option<&[u8]>,
) -> bool {
    let interactive = info.session_type == "wayland" || info.session_type == "x11";
    interactive
        && info.state == "active"
        && info.class == "user"
        && !info.locked
        && !info.name.is_empty()
        && !ignore_users.iter().any(|u| *u == info.name)
        && self_user
            .filter(|b| !b.is_empty())
            .is_none_or(|b| info.name.as_bytes() != b)
}

fn check_runner_out(
    rc: Option<i32>,
    out: String,
    max_bytes: usize,
    prog_name: &str,
) -> Result<String, String> {
    match rc {
        Some(0) => {}
        Some(127) => {
            return Err(format!("{prog_name} could not start (exit 127)"));
        }
        Some(code) => return Err(format!("{prog_name} exit {code}")),
        None => {
            let detail = out.trim();
            let msg = if detail.is_empty() {
                format!("{prog_name} timed out or could not start")
            } else {
                format!("{prog_name}: {detail}")
            };
            return Err(msg);
        }
    }
    if out.len() > max_bytes {
        return Err(format!("{prog_name} exceeded {max_bytes} bytes"));
    }
    Ok(out)
}

fn overall_deadline(timeout_s: f64) -> Duration {
    Duration::try_from_secs_f64((timeout_s * 3.0).max(0.0)).unwrap_or(Duration::ZERO)
}

/// Probe active Linux interactive sessions via `loginctl` at [`LOGINCTL_PATHS`] (contract 1.3 & 1.9), with the raw
/// `self_user` bytes (R2-12: the only person path; there is no `&str` variant). A non-UTF-8 OS username
/// never matches a UTF-8 `loginctl` `Name` text. Uses at most [`MAX_SESSIONS`] sessions and an overall deadline of
/// `3 * timeout_s`. The person names only: [`probe_linux_persons`] also gives the remote ones.
pub fn probe_linux_sessions_bytes(
    runner: &dyn Runner,
    ignore_users: &str,
    self_user: Option<&[u8]>,
    timeout_s: f64,
) -> Result<Vec<String>, String> {
    probe_linux_persons(runner, ignore_users, self_user, timeout_s).map(|p| p.persons)
}

/// [`probe_linux_sessions_bytes`] with an explicit candidate path list (R2-1 B1, R2-12 N8).
/// Returns `Err` (UNKNOWN) if no candidate is an existing regular executable file.
pub fn probe_linux_sessions_bytes_with_paths(
    runner: &dyn Runner,
    ignore_users: &str,
    self_user: Option<&[u8]>,
    timeout_s: f64,
    candidates: &[&str],
) -> Result<Vec<String>, String> {
    probe_linux_persons_with_paths(runner, ignore_users, self_user, timeout_s, candidates)
        .map(|p| p.persons)
}

/// The Linux persons, and among them the ones in a remote session (contract 7.2), via `loginctl` at
/// [`LOGINCTL_PATHS`]. The same rules and limits as [`probe_linux_sessions_bytes`].
pub fn probe_linux_persons(
    runner: &dyn Runner,
    ignore_users: &str,
    self_user: Option<&[u8]>,
    timeout_s: f64,
) -> Result<LinuxPersons, String> {
    probe_linux_persons_with_paths(runner, ignore_users, self_user, timeout_s, LOGINCTL_PATHS)
}

/// [`probe_linux_persons`] with an explicit candidate path list. Returns `Err` (UNKNOWN) if no candidate is an
/// existing regular executable file.
pub fn probe_linux_persons_with_paths(
    runner: &dyn Runner,
    ignore_users: &str,
    self_user: Option<&[u8]>,
    timeout_s: f64,
    candidates: &[&str],
) -> Result<LinuxPersons, String> {
    let Some(prog_path) = first_fixed_program(candidates) else {
        return Err("loginctl not found".to_string());
    };
    let prog = prog_path.to_string_lossy().into_owned();
    let started = Instant::now();
    let overall = overall_deadline(timeout_s);

    let list_argv = vec![
        prog.clone(),
        "list-sessions".to_string(),
        "--no-legend".to_string(),
    ];
    let (rc, list_out) = runner.run(&list_argv, timeout_s);
    let list_text = check_runner_out(rc, list_out, LOGINCTL_MAX_BYTES, "loginctl")?;
    let ids = parse_loginctl_sessions(&list_text);
    if ids.len() > MAX_SESSIONS {
        return Err(format!(
            "loginctl returned {} sessions (limit {MAX_SESSIONS})",
            ids.len()
        ));
    }

    let ignore: Vec<&str> = ignore_users
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    let mut persons = Vec::new();
    let mut remote_persons = Vec::new();
    for id in ids {
        let elapsed = started.elapsed();
        if elapsed >= overall {
            return Err("loginctl timed out (overall probe deadline)".to_string());
        }
        let rem = overall.saturating_sub(elapsed).as_secs_f64().min(timeout_s);
        let show_argv = vec![
            prog.clone(),
            "show-session".to_string(),
            id,
            "-p".to_string(),
            "Type".to_string(),
            "-p".to_string(),
            "State".to_string(),
            "-p".to_string(),
            "Class".to_string(),
            "-p".to_string(),
            "Name".to_string(),
            "-p".to_string(),
            "LockedHint".to_string(),
            "-p".to_string(),
            "Remote".to_string(),
        ];
        let (rc, show_out) = runner.run(&show_argv, rem);
        let show_text = check_runner_out(rc, show_out, LOGINCTL_MAX_BYTES, "loginctl")?;
        let info = parse_loginctl_show_checked(&show_text)?;
        if is_active_person_bytes(&info, &ignore, self_user) {
            if info.remote {
                remote_persons.push(info.name.clone());
            }
            persons.push(info.name);
        }
    }
    persons.sort();
    persons.dedup();
    remote_persons.sort();
    remote_persons.dedup();
    Ok(LinuxPersons {
        persons,
        remote_persons,
    })
}

/// Depth-first search for the first occurrence of `key` in a parsed plist JSON tree.
fn find_first_key<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => {
            if let Some(found) = m.get(key) {
                return Some(found);
            }
            for child in m.values() {
                if let Some(found) = find_first_key(child, key) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(a) => {
            for item in a {
                if let Some(found) = find_first_key(item, key) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

/// Parse the first `HIDIdleTime` from `ioreg -c IOHIDSystem -d 4 -a` XML plist bytes, returning idle seconds.
pub fn parse_mac_hid_idle_plist(raw: &[u8]) -> Result<f64, String> {
    let doc =
        crate::plist::parse_plist_with(raw, IOREG_DEPTH_MAX, IOREG_MAX_BYTES, IOREG_NODES_MAX)
            .map_err(|e| format!("plist parse error: {e}"))?;
    let Some(val) = find_first_key(&doc, "HIDIdleTime") else {
        return Err("HIDIdleTime not found".to_string());
    };
    let Some(n) = val.as_number() else {
        return Err("HIDIdleTime is not an integer".to_string());
    };
    if !mm_base::pyjson::is_int(n) {
        return Err("HIDIdleTime is not an integer".to_string());
    }
    let ns = n
        .as_u64()
        .ok_or_else(|| "HIDIdleTime out of range".to_string())?;
    #[allow(clippy::cast_precision_loss)]
    Ok((ns as f64) / 1_000_000_000.0)
}

/// Parse `IOConsoleUsers` from `ioreg -n Root -d 1 -a` XML plist bytes.
pub fn parse_mac_console_plist(raw: &[u8]) -> Result<MacConsoleInfo, String> {
    let doc =
        crate::plist::parse_plist_with(raw, IOREG_DEPTH_MAX, IOREG_MAX_BYTES, IOREG_NODES_MAX)
            .map_err(|e| format!("plist parse error: {e}"))?;
    let Some(users_val) = find_first_key(&doc, "IOConsoleUsers") else {
        return Ok(MacConsoleInfo {
            console_user: false,
            locked: false,
        });
    };
    let Some(users) = users_val.as_array() else {
        return Err("IOConsoleUsers is not an array".to_string());
    };
    for entry in users {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        if obj.get("kCGSSessionOnConsoleKey") == Some(&Value::Bool(true)) {
            let locked = obj.get("CGSSessionScreenIsLocked") == Some(&Value::Bool(true));
            return Ok(MacConsoleInfo {
                console_user: true,
                locked,
            });
        }
    }
    Ok(MacConsoleInfo {
        console_user: false,
        locked: false,
    })
}

/// Probe macOS console session and HID idle time via [`IOREG_PATHS`] (contract 1.3 & 1.9; no `PATH` lookup).
pub fn probe_mac_idle(runner: &dyn Runner, timeout_s: f64) -> Result<MacIdleProbe, String> {
    probe_mac_idle_with_paths(runner, timeout_s, IOREG_PATHS)
}

/// [`probe_mac_idle`] with an explicit candidate path list (R2-1 B1).
/// Returns `Err` (UNKNOWN) if no candidate is an existing regular executable file.
pub fn probe_mac_idle_with_paths(
    runner: &dyn Runner,
    timeout_s: f64,
    candidates: &[&str],
) -> Result<MacIdleProbe, String> {
    let Some(prog_path) = first_fixed_program(candidates) else {
        return Err("ioreg not found".to_string());
    };
    let prog = prog_path.to_string_lossy().into_owned();
    let started = Instant::now();
    let overall = overall_deadline(timeout_s);

    let hid_argv = vec![
        prog.clone(),
        "-c".to_string(),
        "IOHIDSystem".to_string(),
        "-d".to_string(),
        "4".to_string(),
        "-a".to_string(),
    ];
    let (rc, hid_out) = runner.run(&hid_argv, timeout_s);
    let hid_text = check_runner_out(rc, hid_out, IOREG_MAX_BYTES, "ioreg")?;
    let idle_s = parse_mac_hid_idle_plist(hid_text.as_bytes())?;

    let elapsed = started.elapsed();
    if elapsed >= overall {
        return Err("ioreg timed out (overall probe deadline)".to_string());
    }
    let rem = overall.saturating_sub(elapsed).as_secs_f64().min(timeout_s);

    let root_argv = vec![
        prog,
        "-n".to_string(),
        "Root".to_string(),
        "-d".to_string(),
        "1".to_string(),
        "-a".to_string(),
    ];
    let (rc, root_out) = runner.run(&root_argv, rem);
    let root_text = check_runner_out(rc, root_out, IOREG_MAX_BYTES, "ioreg")?;
    let console = parse_mac_console_plist(root_text.as_bytes())?;

    Ok(MacIdleProbe {
        idle_s,
        console_user: console.console_user,
        locked: console.locked,
    })
}

/// Split a comma list setting into its trimmed, non-empty items (`user_yield.yield_procs`).
pub fn split_name_list(list: &str) -> Vec<String> {
    list.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// The first `n` bytes of `s` (all of it when shorter).
fn first_bytes(s: &str, n: usize) -> &[u8] {
    let b = s.as_bytes();
    b.get(..n).unwrap_or(b)
}

/// The last path part of a process name (`/usr/bin/tool` -> `tool`; a name without `/` stays as it is).
fn comm_base(comm: &str) -> &str {
    comm.rsplit('/').next().unwrap_or(comm)
}

/// True when one `yield_procs` name matches one process name (contract 5.2): exact match; with `linux` true, the first
/// [`LINUX_COMM_BYTES`] bytes of both are compared, because the kernel cuts `comm` to 15 bytes.
fn proc_name_matches(want: &str, have: &str, linux: bool) -> bool {
    if have.is_empty() {
        return false;
    }
    if linux {
        first_bytes(want, LINUX_COMM_BYTES) == first_bytes(have, LINUX_COMM_BYTES)
    } else {
        want == have
    }
}

/// The `yield_procs` names that match a running process in `procs` (contract 5.2), sorted and without repeats.
/// Each process is matched by its `comm`, the last part of `comm` (macOS `ps` and the Linux executable path give a
/// full path) and, on Linux, its `name_alias` (the `ps` name when `comm` holds the executable path). `linux` turns on
/// the 15-byte comparison. No process is started: the list is the one the supervisor already read this tick.
pub fn match_yield_procs(procs: &[Proc], names: &[String], linux: bool) -> Vec<String> {
    let pairs: Vec<(&str, Option<&str>)> = procs
        .iter()
        .map(|p| (p.comm.as_str(), p.name_alias.as_deref()))
        .collect();
    match_yield_proc_names(&pairs, names, linux)
}

/// [`match_yield_procs`] on `(comm, name_alias)` pairs (the supervisor keeps its process rows as JSON records).
pub fn match_yield_proc_names(
    procs: &[(&str, Option<&str>)],
    names: &[String],
    linux: bool,
) -> Vec<String> {
    let mut hits: Vec<String> = names
        .iter()
        .filter(|want| {
            procs.iter().any(|(comm, alias)| {
                proc_name_matches(want, comm, linux)
                    || proc_name_matches(want, comm_base(comm), linux)
                    || alias.is_some_and(|a| proc_name_matches(want, a, linux))
            })
        })
        .cloned()
        .collect();
    hits.sort();
    hits.dedup();
    hits
}

/// Check the `manual_flags` paths (contract 5.2): a path counts when `symlink_metadata` succeeds (any file type, a
/// dangling symlink too). Returns the present paths in the given order (without repeats); a not-found path is
/// skipped; any other error is `Err` (probe failed `manual_flags`, UNKNOWN). Nothing is created or changed.
pub fn check_manual_flags(paths: &[String]) -> Result<Vec<String>, String> {
    let mut hits: Vec<String> = Vec::new();
    for p in paths {
        match std::fs::symlink_metadata(p) {
            Ok(_) => {
                if !hits.contains(p) {
                    hits.push(p.clone());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{p}: {e}")),
        }
    }
    Ok(hits)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mm-uy-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn connector(root: &Path, name: &str, status: &str, dpms: Option<&str>) {
        let c = root.join(name);
        std::fs::create_dir_all(&c).unwrap();
        std::fs::write(c.join("status"), status).unwrap();
        if let Some(d) = dpms {
            std::fs::write(c.join("dpms"), d).unwrap();
        }
    }

    #[test]
    fn locked_hint_is_optional_and_case_insensitive() {
        let base = "Type=wayland\nState=active\nClass=user\nName=user1\n";
        let four = parse_loginctl_show_checked(base).unwrap();
        assert!(!four.locked);
        assert!(is_active_person_bytes(&four, &[], None));
        let locked = parse_loginctl_show_checked(&format!("{base}LockedHint=YES\n")).unwrap();
        assert!(locked.locked);
        assert!(!is_active_person_bytes(&locked, &[], None));
        let open = parse_loginctl_show_checked(&format!("{base}LockedHint=no\n")).unwrap();
        assert!(is_active_person_bytes(&open, &[], None));
        assert!(
            parse_loginctl_show_checked("Type=x11\nState=active\nName=a\nLockedHint=no\n").is_err()
        );
    }

    #[test]
    fn dpms_decides_awake_and_asleep() {
        let root = tmp("dpms");
        connector(&root, "card0-HDMI-A-1", "connected\n", Some("On\n"));
        connector(&root, "card0-DP-1", "connected\n", Some("Off\n"));
        connector(&root, "card0-DP-2", "connected\n", None);
        connector(&root, "card0-DP-3", "disconnected\n", Some("Off\n"));
        connector(&root, "card1-eDP-1", "connected\n", Some(&"x".repeat(100)));
        let m = read_drm_monitor_states(&root);
        assert_eq!(
            m.connected,
            ["card0-DP-1", "card0-DP-2", "card0-HDMI-A-1", "card1-eDP-1"]
        );
        assert_eq!(m.asleep, ["card0-DP-1"]);
        assert_eq!(m.awake(), ["card0-DP-2", "card0-HDMI-A-1", "card1-eDP-1"]);
        assert_eq!(read_drm_monitors(&root), m.connected);
        assert_eq!(
            read_drm_monitor_states(&root.join("missing")),
            DrmMonitors::default()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn process_names_match_exactly_or_by_15_bytes_on_linux() {
        let names = split_name_list(" game-launcher , game-launcher-long-name,,steam ");
        assert_eq!(names, ["game-launcher", "game-launcher-long-name", "steam"]);
        let procs = [
            ("/usr/bin/game-launcher", None),
            ("game-launcher-l", None),
            ("/opt/x/steam-runtime", Some("steam-runtime")),
        ];
        assert_eq!(
            match_yield_proc_names(&procs, &names, true),
            ["game-launcher", "game-launcher-long-name"]
        );
        assert_eq!(
            match_yield_proc_names(&procs, &names, false),
            ["game-launcher"]
        );
        assert!(match_yield_proc_names(&[], &names, true).is_empty());
        // a script run by an interpreter matches only through its alias (the ps name)
        let lutris = split_name_list("lutris");
        let script = [("/usr/bin/python3", Some("lutris"))];
        assert_eq!(match_yield_proc_names(&script, &lutris, true), ["lutris"]);
        assert_eq!(match_yield_proc_names(&script, &lutris, false), ["lutris"]);
        assert!(match_yield_proc_names(&procs, &[], true).is_empty());
    }

    #[test]
    fn manual_flags_count_any_present_path() {
        let root = tmp("flags");
        let file = root.join("paused.manual");
        std::fs::write(&file, "").unwrap();
        let link = root.join("dangling");
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("nowhere"), &link).unwrap();
        let paths: Vec<String> = [&file, &root, &link, &root.join("absent")]
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let hits = check_manual_flags(&paths).unwrap();
        let want: Vec<String> = paths.iter().take(3).cloned().collect();
        #[cfg(unix)]
        assert_eq!(hits, want);
        let _ = std::fs::remove_dir_all(&root);
    }
}
