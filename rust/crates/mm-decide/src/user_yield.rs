// SPDX-License-Identifier: Apache-2.0
//! Pure decisions for `[user_yield]`: state machine, slot cap, drain ETA, and controller state validation.

use serde_json::{Map, Value, json};

use crate::pyfmt::PyNum;
use crate::slots::stamp_ok;
use crate::{MmError, Settings};

/// States of `[user_yield]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YieldState {
    Off,
    IdleFull,
    MonitorDraining,
    MonitorReady,
    UserActive,
    Unknown,
}

impl YieldState {
    pub const fn as_str(self) -> &'static str {
        match self {
            YieldState::Off => "OFF",
            YieldState::IdleFull => "IDLE_FULL",
            YieldState::MonitorDraining => "MONITOR_DRAINING",
            YieldState::MonitorReady => "MONITOR_READY",
            YieldState::UserActive => "USER_ACTIVE",
            YieldState::Unknown => "UNKNOWN",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "OFF" => Some(YieldState::Off),
            "IDLE_FULL" => Some(YieldState::IdleFull),
            "MONITOR_DRAINING" => Some(YieldState::MonitorDraining),
            "MONITOR_READY" => Some(YieldState::MonitorReady),
            "USER_ACTIVE" => Some(YieldState::UserActive),
            "UNKNOWN" => Some(YieldState::Unknown),
            _ => None,
        }
    }

    /// True when this state applies a slot cap.
    pub const fn is_capped(self) -> bool {
        matches!(
            self,
            YieldState::MonitorDraining
                | YieldState::MonitorReady
                | YieldState::UserActive
                | YieldState::Unknown
        )
    }
}

/// macOS console and HID idle readings from `ioreg`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MacIdleFacts {
    pub idle_s: Option<f64>,
    pub console_user: bool,
    pub locked: bool,
}

/// Input to [`user_yield_decide`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UserYieldInput {
    pub enabled: bool,
    /// Platform name (`"linux"` or `"darwin"`).
    pub platform: String,
    /// Connected DRM monitor names (Linux). Names also in `monitors_asleep` count as asleep, so this list may hold
    /// every connected monitor or only the awake ones.
    pub monitors: Vec<String>,
    /// Connected DRM monitors whose screen sleeps (`dpms` not `on`; Linux, contract 5.2). When at least one monitor
    /// is connected and none is awake, Linux sessions are ignored for the tick (headless).
    pub monitors_asleep: Vec<String>,
    /// `yield_procs` names found in this tick's process list (contract 5.2); any = USER_ACTIVE.
    pub procs_hit: Vec<String>,
    /// `manual_flags` paths present this tick (contract 5.2); any = USER_ACTIVE.
    pub manual_hit: Vec<String>,
    /// Active interactive session user names (Linux).
    pub persons: Vec<String>,
    /// The names among `persons` whose session is remote (`Remote=yes`; Linux, contract 7.3). With
    /// `user_yield.headless_remote_only` true and no awake monitor, only these count.
    pub remote_persons: Vec<String>,
    /// macOS console and HID idle facts.
    pub mac_idle: Option<MacIdleFacts>,
    /// False when a probe failed (missing command, timeout, exit != 0, output too large, parse error).
    pub probe_ok: bool,
    /// Error text from the failed probe.
    pub probe_error: Option<String>,
    /// Currently busy slots in the queue.
    pub busy: i64,
    /// Effective slot ceiling (`slots.ceiling`).
    pub ceiling: i64,
    /// Previous `user_yield` state object from `controller.json`.
    pub prev: Option<Map<String, Value>>,
    /// Current epoch time (seconds).
    pub now: f64,
}

/// Output of [`user_yield_decide`].
#[derive(Debug, Clone, PartialEq)]
pub struct UserYieldDecision {
    pub state: YieldState,
    pub cap: Option<i64>,
    pub reasons: Vec<String>,
    pub drain_eta_s: Option<i64>,
    /// Updated `user_yield` object for `controller.json`.
    pub yield_state: Map<String, Value>,
}

impl UserYieldDecision {
    /// The `user_yield` JSON object for `status.json` and `mm resources`.
    pub fn status_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("state".into(), Value::String(self.state.as_str().into()));
        m.insert("cap".into(), self.cap.map_or(Value::Null, Value::from));
        m.insert(
            "reasons".into(),
            Value::Array(
                self.reasons
                    .iter()
                    .map(|r| Value::String(r.clone()))
                    .collect(),
            ),
        );
        m.insert(
            "drain_eta_s".into(),
            self.drain_eta_s.map_or(Value::Null, Value::from),
        );
        m.insert(
            "since".into(),
            self.yield_state
                .get("since")
                .cloned()
                .unwrap_or(Value::Null),
        );
        m.insert(
            LAST_ACTIVE_KEY.into(),
            self.yield_state
                .get(LAST_ACTIVE_KEY)
                .cloned()
                .unwrap_or(Value::Null),
        );
        Value::Object(m)
    }

    /// The slot controller `why` text when a cap is active: `user_yield <STATE>: <reasons>`.
    pub fn why(&self) -> Option<String> {
        self.cap.map(|_| {
            format!(
                "user_yield {}: {}",
                self.state.as_str(),
                self.reasons.join("; ")
            )
        })
    }

    /// Consecutive UNKNOWN ticks recorded in `yield_state`.
    pub fn unknown_ticks(&self) -> i64 {
        self.yield_state
            .get("unknown_ticks")
            .and_then(Value::as_i64)
            .unwrap_or(0)
    }
}

/// The key of the latest USER_ACTIVE or UNKNOWN tick (integer Unix seconds, or null) in the status object and in the
/// controller's `user_yield` object (contract 5.3).
pub const LAST_ACTIVE_KEY: &str = "last_active_epoch";

/// The `user_yield` object written to `status.json` when `user_yield.enabled` is false.
pub fn user_yield_off_status() -> Value {
    json!({
        "state": "OFF",
        "cap": null,
        "reasons": [],
        "drain_eta_s": null,
        "since": null,
        "last_active_epoch": null,
    })
}

/// A stored `last_active_epoch` is valid: an integer (not a float), at least 0, and not in the future beyond the
/// usual stamp margin.
fn last_active_ok(v: &Value, now: PyNum) -> bool {
    mm_base::pyjson::value_is_int(v) && v.as_i64().is_some_and(|n| n >= 0) && stamp_ok(v, now)
}

/// Whole Unix seconds of `now` (rounded down), or None for a time that is not finite or is negative.
fn epoch_secs(now: f64) -> Option<i64> {
    if now.is_finite() && now >= 0.0 {
        mm_base::py::round_int(now.floor())
    } else {
        None
    }
}

fn finite_f64(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => mm_base::pyjson::number_to_f64(n)
            .ok()
            .filter(|f| f.is_finite()),
        _ => None,
    }
}

fn opt_f64_value(v: Option<f64>) -> Value {
    v.and_then(|f| serde_json::Number::from_f64(f).map(Value::Number))
        .unwrap_or(Value::Null)
}

/// Pure decision function for `[user_yield]` (contract 1.4).
pub fn user_yield_decide(inp: &UserYieldInput, s: &Settings) -> Result<UserYieldDecision, MmError> {
    let prev = inp.prev.as_ref();
    let ceiling = inp.ceiling.max(1);
    let drain_pairs = s.int("user_yield.drain_pairs")?;
    let active_slots = s.int("user_yield.active_slots")?;
    let mac_yield_slots = s.int("user_yield.mac_yield_slots")?;
    let mac_idle_s = s.num("user_yield.mac_idle_s")?;
    let drain_eta_default_s = s.int("user_yield.drain_eta_default_s")?;
    let headless_remote_only = s.bool("user_yield.headless_remote_only")?;

    let is_darwin = inp.platform == "darwin";
    let user_active_cap = if is_darwin {
        ceiling.saturating_sub(mac_yield_slots).max(1).min(ceiling)
    } else if active_slots == 0 {
        ceiling.saturating_sub(drain_pairs).max(1).min(ceiling)
    } else {
        active_slots.max(1).min(ceiling)
    };

    let (state, cap, reasons) = if !inp.enabled {
        (YieldState::Off, None, Vec::new())
    } else if !inp.probe_ok {
        let reason = inp
            .probe_error
            .clone()
            .filter(|e| !e.is_empty())
            .unwrap_or_else(|| "probe failed".to_string());
        (YieldState::Unknown, Some(user_active_cap), vec![reason])
    } else {
        // contract 5.3 precedence: UNKNOWN (above) > manual / process / person (USER_ACTIVE) > monitor drain > IDLE
        let mut active_reasons: Vec<String> = Vec::new();
        active_reasons.extend(inp.manual_hit.iter().map(|p| format!("manual flag {p}")));
        active_reasons.extend(inp.procs_hit.iter().map(|n| format!("process {n}")));
        let awake: Vec<&String> = inp
            .monitors
            .iter()
            .filter(|m| !inp.monitors_asleep.contains(m))
            .collect();
        if is_darwin {
            let active = inp.mac_idle.as_ref().is_some_and(|m| {
                m.console_user && !m.locked && m.idle_s.is_some_and(|idle| idle < mac_idle_s)
            });
            if active {
                active_reasons.push("console active".to_string());
            }
        } else {
            // contract 7.3: with headless_remote_only and no awake monitor (none connected, or all asleep), only
            // remote sessions count.
            // contract 5.2 (otherwise): at least one connected monitor and none awake = all monitors asleep:
            // sessions do not count this tick (headless). No connected monitor at all: sessions count (remote
            // desktop).
            if headless_remote_only && awake.is_empty() {
                if !inp.remote_persons.is_empty() {
                    active_reasons.push(format!("{} remote session(s)", inp.remote_persons.len()));
                }
            } else {
                let all_asleep = awake.is_empty() && !inp.monitors_asleep.is_empty();
                if !all_asleep && !inp.persons.is_empty() {
                    active_reasons.push(format!("{} active session(s)", inp.persons.len()));
                }
            }
        }
        if !active_reasons.is_empty() {
            (
                YieldState::UserActive,
                Some(user_active_cap),
                active_reasons,
            )
        } else if !is_darwin && !awake.is_empty() && drain_pairs > 0 {
            let target = ceiling.saturating_sub(drain_pairs).max(1).min(ceiling);
            let reason = format!("{} monitor(s) connected", awake.len());
            if inp.busy > target {
                (YieldState::MonitorDraining, Some(target), vec![reason])
            } else {
                (YieldState::MonitorReady, Some(target), vec![reason])
            }
        } else {
            (YieldState::IdleFull, None, Vec::new())
        }
    };

    let prev_state = prev
        .and_then(|m| m.get("state"))
        .and_then(Value::as_str)
        .and_then(YieldState::parse);

    let since = if state == YieldState::Off {
        None
    } else if prev_state == Some(state) {
        finite_f64(prev.and_then(|m| m.get("since"))).or(Some(inp.now))
    } else {
        Some(inp.now)
    };

    let (drain_since, drain_eta_s) = if state == YieldState::MonitorDraining {
        let ds = if prev_state == Some(YieldState::MonitorDraining) {
            finite_f64(prev.and_then(|m| m.get("drain_since"))).unwrap_or(inp.now)
        } else {
            inp.now
        };
        #[allow(clippy::cast_possible_truncation)]
        let elapsed = (inp.now - ds).max(0.0).floor() as i64;
        let eta = drain_eta_default_s.saturating_sub(elapsed).max(0);
        (Some(ds), Some(eta))
    } else {
        (None, None)
    };

    let prev_restore = prev
        .and_then(|m| m.get("restore_to"))
        .and_then(Value::as_i64);
    let prev_last_ramp = finite_f64(prev.and_then(|m| m.get("last_ramp_at")));

    let (restore_to, last_ramp_at) = if state == YieldState::Off {
        (None, None)
    } else if cap.is_some() {
        (prev_restore, Some(inp.now))
    } else if let Some(rt) = prev_restore {
        let last_ramp = if prev_state.is_some_and(YieldState::is_capped) {
            Some(inp.now)
        } else {
            prev_last_ramp.or(Some(inp.now))
        };
        (Some(rt), last_ramp)
    } else {
        (None, None)
    };

    let prev_unknown = prev
        .and_then(|m| m.get("unknown_ticks"))
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0);
    let unknown_ticks = if state == YieldState::Unknown {
        prev_unknown.saturating_add(1)
    } else {
        0
    };

    // contract 5.3: the latest USER_ACTIVE or UNKNOWN tick; kept through the other states (and a restart, from
    // controller.json); null while the feature is off
    let prev_last_active = || {
        prev.and_then(|m| m.get(LAST_ACTIVE_KEY))
            .filter(|v| last_active_ok(v, PyNum::Float(inp.now)))
            .and_then(Value::as_i64)
    };
    let last_active = match state {
        YieldState::Off => None,
        YieldState::UserActive | YieldState::Unknown => {
            epoch_secs(inp.now).or_else(prev_last_active)
        }
        _ => prev_last_active(),
    };

    let mut yield_state = Map::new();
    yield_state.insert("state".into(), Value::String(state.as_str().into()));
    yield_state.insert("since".into(), opt_f64_value(since));
    yield_state.insert("drain_since".into(), opt_f64_value(drain_since));
    yield_state.insert(
        "restore_to".into(),
        restore_to.map_or(Value::Null, Value::from),
    );
    yield_state.insert("last_ramp_at".into(), opt_f64_value(last_ramp_at));
    yield_state.insert("unknown_ticks".into(), Value::from(unknown_ticks));
    yield_state.insert(
        LAST_ACTIVE_KEY.into(),
        last_active.map_or(Value::Null, Value::from),
    );
    // the last RED/AMBER step down (written by the slot controller) is kept while the feature is on, so the
    // ramp-up waits out that raise hold; the key is present only after such a step down
    if state != YieldState::Off
        && let Some(t) =
            finite_f64(prev.and_then(|m| m.get(crate::slots::USER_YIELD_DOWN_HOLD_KEY)))
    {
        yield_state.insert(
            crate::slots::USER_YIELD_DOWN_HOLD_KEY.into(),
            opt_f64_value(Some(t)),
        );
    }

    Ok(UserYieldDecision {
        state,
        cap,
        reasons,
        drain_eta_s,
        yield_state,
    })
}

/// Validate a persisted `user_yield` object inside `controller.json` for `slot_state_clean`.
pub fn user_yield_state_valid(v: &Value, now: PyNum) -> bool {
    let Some(m) = v.as_object() else {
        return false;
    };
    if let Some(st) = m.get("state") {
        let Some(s) = st.as_str() else {
            return false;
        };
        if YieldState::parse(s).is_none() {
            return false;
        }
    }
    for k in [
        "since",
        "drain_since",
        "last_ramp_at",
        crate::slots::USER_YIELD_DOWN_HOLD_KEY,
    ] {
        if let Some(val) = m.get(k)
            && !val.is_null()
            && !stamp_ok(val, now)
        {
            return false;
        }
    }
    if let Some(rt) = m.get("restore_to")
        && !rt.is_null()
    {
        if !mm_base::pyjson::value_is_int(rt) {
            return false;
        }
        let Some(n) = rt.as_i64() else {
            return false;
        };
        if !(1..=16).contains(&n) {
            return false;
        }
        // R2-3 (S2): when restore_to is non-null, last_ramp_at must be a valid stamp.
        let Some(lr) = m.get("last_ramp_at") else {
            return false;
        };
        if lr.is_null() || !stamp_ok(lr, now) {
            return false;
        }
    }
    // contract 5.3: an invalid stored last_active_epoch (string, float, negative, far future) makes the entry
    // invalid, so it is repaired (and named) like the other user_yield state; the value then starts again as null
    if let Some(la) = m.get(LAST_ACTIVE_KEY)
        && !la.is_null()
        && !last_active_ok(la, now)
    {
        return false;
    }
    if let Some(ut) = m.get("unknown_ticks")
        && !ut.is_null()
    {
        if !mm_base::pyjson::value_is_int(ut) {
            return false;
        }
        let Some(n) = ut.as_i64() else {
            return false;
        };
        if n < 0 {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inp(now: f64) -> UserYieldInput {
        UserYieldInput {
            enabled: true,
            platform: "linux".into(),
            probe_ok: true,
            busy: 0,
            ceiling: 8,
            now,
            ..UserYieldInput::default()
        }
    }

    fn decide(i: &UserYieldInput) -> UserYieldDecision {
        user_yield_decide(i, &Settings::defaults()).unwrap()
    }

    #[test]
    fn all_monitors_asleep_ignores_sessions_but_not_procs_or_flags() {
        let mut i = inp(1000.0);
        i.monitors = vec!["card0-DP-1".into()];
        i.monitors_asleep = vec!["card0-DP-1".into()];
        i.persons = vec!["user1".into()];
        assert_eq!(decide(&i).state, YieldState::IdleFull);
        i.procs_hit = vec!["steam".into()];
        let d = decide(&i);
        assert_eq!(d.state, YieldState::UserActive);
        assert_eq!(d.reasons, ["process steam"]);
        i.procs_hit.clear();
        i.manual_hit = vec!["/var/tmp/example/paused.manual".into()];
        assert_eq!(
            decide(&i).reasons,
            ["manual flag /var/tmp/example/paused.manual"]
        );
        // no monitor at all: the session counts (remote desktop)
        let mut j = inp(1000.0);
        j.persons = vec!["user1".into()];
        assert_eq!(decide(&j).state, YieldState::UserActive);
    }

    #[test]
    fn drain_counts_awake_monitors_only() {
        let mut i = inp(1000.0);
        i.monitors = vec!["a".into(), "b".into()];
        i.monitors_asleep = vec!["b".into()];
        let d = decide(&i);
        assert_eq!(d.state, YieldState::MonitorReady);
        assert_eq!(d.reasons, ["1 monitor(s) connected"]);
        // disjoint lists (awake only in `monitors`) give the same answer
        i.monitors = vec!["a".into()];
        assert_eq!(decide(&i).state, YieldState::MonitorReady);
    }

    #[test]
    fn unknown_wins_over_hits_and_last_active_is_kept() {
        let mut i = inp(1000.5);
        i.procs_hit = vec!["steam".into()];
        i.probe_ok = false;
        i.probe_error = Some("procs: process list not available".into());
        let d = decide(&i);
        assert_eq!(d.state, YieldState::Unknown);
        assert_eq!(d.status_value()[LAST_ACTIVE_KEY], json!(1000));
        let mut j = inp(2000.0);
        j.prev = Some(d.yield_state.clone());
        let d2 = decide(&j);
        assert_eq!(d2.state, YieldState::IdleFull);
        assert_eq!(d2.status_value()[LAST_ACTIVE_KEY], json!(1000));
        j.enabled = false;
        assert_eq!(decide(&j).status_value()[LAST_ACTIVE_KEY], Value::Null);
        assert_eq!(user_yield_off_status()[LAST_ACTIVE_KEY], Value::Null);
    }

    #[test]
    fn invalid_stored_last_active_makes_the_entry_invalid() {
        let now = PyNum::Float(1000.0);
        for bad in [
            json!("1"),
            json!(-1),
            json!(1.5),
            json!(1_000_000_000_000_i64),
        ] {
            assert!(
                !user_yield_state_valid(&json!({ LAST_ACTIVE_KEY: bad }), now),
                "{bad}"
            );
        }
        assert!(user_yield_state_valid(
            &json!({ LAST_ACTIVE_KEY: 900 }),
            now
        ));
        assert!(user_yield_state_valid(
            &json!({ LAST_ACTIVE_KEY: null }),
            now
        ));
    }
}
