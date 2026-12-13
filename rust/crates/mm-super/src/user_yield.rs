// SPDX-License-Identifier: Apache-2.0
//! Supervisor wiring helpers for `[user_yield]`: probe facts, banner formatting, and atomic symlink-safe banner writes.

use std::path::Path;

use mm_base::MmError;

use crate::files;

/// Combined `[user_yield]` probe readings cached per `schedule.ps_s` tick.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProbeFacts {
    /// Connected DRM monitors (Linux; awake and asleep).
    pub monitors: Vec<String>,
    /// The connected monitors whose screen sleeps (`dpms` not `on`; Linux, contract 5.2).
    pub monitors_asleep: Vec<String>,
    /// Active, unlocked interactive session users (Linux).
    pub persons: Vec<String>,
    /// The users among `persons` whose session is remote (`Remote=yes`; Linux, contract 7.3). Empty on macOS.
    pub remote_persons: Vec<String>,
    /// `yield_procs` names found in the process list (contract 5.2). The supervisor adds its own matches from the
    /// process list it already read; a test seam may set hits here too.
    pub procs_hit: Vec<String>,
    /// `manual_flags` paths present (contract 5.2). The supervisor adds the result of `Host::probe_manual_flags`;
    /// a test seam may set hits here too.
    pub manual_hit: Vec<String>,
    pub mac_idle_s: Option<f64>,
    pub mac_console_user: bool,
    pub mac_locked: bool,
    pub probe_ok: bool,
    pub failed_probe: Option<String>,
    pub error: Option<String>,
}

/// Parameters for formatting one `[user_yield]` banner line (contract 1.6).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BannerParams {
    pub state: String,
    pub drain_pairs: i64,
    pub busy: i64,
    pub ceiling: i64,
    pub cap: Option<i64>,
    pub drain_eta_s: Option<i64>,
    pub failed_probe: Option<String>,
}

/// Format the one-line banner text for a `[user_yield]` state (contract 1.6).
pub fn format_banner(p: &BannerParams) -> String {
    let cores = p.drain_pairs.saturating_mul(2);
    let cap = p.cap.unwrap_or(p.ceiling);
    match p.state.as_str() {
        "MONITOR_DRAINING" => format!(
            "DRAINING: freeing {cores} cores for the desktop. Busy {}/{}, cap {cap}. About {} s. You can log in now; running timed jobs may then end incomplete.",
            p.busy,
            p.ceiling,
            p.drain_eta_s.unwrap_or(0)
        ),
        "MONITOR_READY" => format!("READY: {cores} cores free. You can log in."),
        "USER_ACTIVE" => format!("USER_ACTIVE: cap {cap} of {} while you work.", p.ceiling),
        "IDLE_FULL" => format!("IDLE: full ceiling {}.", p.ceiling),
        "UNKNOWN" => format!(
            "UNKNOWN: probe failed ({}); cap {cap}.",
            p.failed_probe.as_deref().unwrap_or("probe")
        ),
        _ => String::new(),
    }
}

/// Write the `[user_yield]` banner line atomically inside `data_dir` with mode 0644 (contract 1.5).
/// Refuses invalid names (empty, `.`, `..`, `/`, `\`, NUL), symlinks (`O_NOFOLLOW`), and non-regular targets.
pub fn write_banner(data_dir: &Path, banner_file: &str, text: &str) -> Result<(), MmError> {
    files::write_banner(data_dir, banner_file, text)
}

/// Mark `facts` as a failed probe run (`failed_probe` and `error`), unless an earlier probe of this run already failed
/// (the first failure is the one named).
pub fn mark_failed(facts: &mut ProbeFacts, probe: &str, error: String) {
    if facts.probe_ok {
        facts.probe_ok = false;
        facts.failed_probe = Some(probe.to_string());
        facts.error = Some(error);
    }
}

/// Add `extra` names to `into`, keeping the order and dropping repeats.
pub fn merge_hits(into: &mut Vec<String>, extra: Vec<String>) {
    for h in extra {
        if !into.contains(&h) {
            into.push(h);
        }
    }
}

/// The user whose Linux sessions never count as a person (contract 6.2): `None` when `count_own_user` is true (the
/// username is not looked up, so every session name counts unless `ignore_users` lists it); else the raw OS username
/// bytes of the user mm runs as (`None` when that lookup fails, as before).
pub fn probe_self_user(count_own_user: bool) -> Option<Vec<u8>> {
    if count_own_user {
        None
    } else {
        mm_sys::current_username_bytes()
    }
}

/// Run the real platform probes for `[user_yield]`. Must only be called when `user_yield.enabled` is true.
/// Own-user filtering compares raw OS username bytes (a non-UTF-8 username never matches a UTF-8 `loginctl` Name);
/// with `count_own_user` true there is no own-user filter (see [`probe_self_user`]). macOS ignores `ignore_users` and
/// `count_own_user` (ioreg has no user filter). The error text is not masked here: the supervisor masks it once.
pub fn run_real_probe(
    platform: &str,
    timeout_s: f64,
    ignore_users: &str,
    count_own_user: bool,
) -> ProbeFacts {
    if platform == "darwin" {
        let runner = mm_read::BoundedRunner::new(mm_read::IOREG_MAX_BYTES);
        match mm_read::probe_mac_idle(&runner, timeout_s) {
            Ok(m) => ProbeFacts {
                mac_idle_s: Some(m.idle_s),
                mac_console_user: m.console_user,
                mac_locked: m.locked,
                probe_ok: true,
                ..ProbeFacts::default()
            },
            Err(e) => ProbeFacts {
                probe_ok: false,
                failed_probe: Some("ioreg".to_string()),
                error: Some(e),
                ..ProbeFacts::default()
            },
        }
    } else {
        let drm = mm_read::read_drm_monitor_states(Path::new(mm_read::DRM_ROOT));
        let runner = mm_read::BoundedRunner::new(mm_read::LOGINCTL_MAX_BYTES);
        let self_user = probe_self_user(count_own_user);
        match mm_read::probe_linux_persons(&runner, ignore_users, self_user.as_deref(), timeout_s) {
            Ok(found) => ProbeFacts {
                monitors: drm.connected,
                monitors_asleep: drm.asleep,
                persons: found.persons,
                remote_persons: found.remote_persons,
                probe_ok: true,
                ..ProbeFacts::default()
            },
            Err(e) => ProbeFacts {
                monitors: drm.connected,
                monitors_asleep: drm.asleep,
                probe_ok: false,
                failed_probe: Some("loginctl".to_string()),
                error: Some(e),
                ..ProbeFacts::default()
            },
        }
    }
}
