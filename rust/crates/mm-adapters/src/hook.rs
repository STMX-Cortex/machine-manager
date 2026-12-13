// SPDX-License-Identifier: Apache-2.0
//! The Claude Code hook process (`mm hook`, ad_deliver_claude.main and hook_process): unseen ATTENTION and ACTION
//! alerts as additional context, only in the recipient's main session; PreToolUse: the launch gate (in observe mode
//! a WOULD-DENY line only). It never blocks: stdin is read for at most 0.15 s and the process ends within 0.8 s.
//! Test overrides: MM_DATA, MM_PROFILE, MM_RECIPIENT_FILE, MM_NOW.

use crate::compat;
use crate::deliver_claude::{self, cursor_file, gate_decision, recipient, subagent_compaction};
use crate::pyval::{self, float, str_of};
use mm_alerts::display::{self, LINE_MAX, READ_PUSHED_MAX_BYTES, Record};
use mm_base::fs::{append_line, read_json, write_atomic};
use mm_base::{MmError, Settings, level_or_zero, paths, py, pyjson, text};
use rustix::fs::FlockOperation;
use serde_json::{Map, Value, json};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const EVENTS: [&str; 4] = [
    "SessionStart",
    "UserPromptSubmit",
    "PostToolUse",
    "PreToolUse",
];
pub const LIMIT: usize = 1 << 20;
pub const MAX_LINES: usize = 3;

/// `read_input()`: the hook's JSON input from stdin, read for at most 0.15 s; {} when it is not a dict.
pub fn read_input(mut input: impl Read + Send + 'static) -> Result<Map<String, Value>, MmError> {
    let deadline = Instant::now().checked_add(Duration::from_millis(150));
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut part = vec![0u8; 65536];
        loop {
            match input.read(&mut part) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(part.get(..n).unwrap_or(&[]).to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let mut data: Vec<u8> = Vec::new();
    while data.len() <= LIMIT {
        let left = deadline.map_or(Duration::ZERO, |d| {
            d.saturating_duration_since(Instant::now())
        });
        if left.is_zero() {
            break;
        }
        match rx.recv_timeout(left) {
            Ok(chunk) => data.extend(chunk),
            Err(_) => break,
        }
    }
    let body: &[u8] = if data.is_empty() { b"{}" } else { &data };
    // json.loads(bytes(data) or b"{}"): its error ends the hook (also the port's E_JSON_NUMBER, E_JSON_UNICODE)
    Ok(match compat::loads_bytes(body)? {
        Value::Object(m) => m,
        _ => Map::new(),
    })
}

/// `log_keys(data, event, match, s)`: the hook input's KEYS (never values).
pub fn log_keys(data: &Map<String, Value>, event: &str, matched: bool, s: Option<&Settings>) {
    let Some(s) = s else { return };
    if !s.get("hook.log_input_keys").is_some_and(py::truthy) {
        return;
    }
    let mut keys: Vec<&String> = data.keys().collect();
    keys.sort();
    let agent_type = data
        .get("agent_type")
        .filter(|v| v.is_string())
        .cloned()
        .unwrap_or(Value::Null);
    let rec = json!({"time": mm_base::time::now_local(None), "event": event, "keys": keys,
                     "has_agent_id": data.contains_key("agent_id"), "agent_type": agent_type,
                     "session_is_recipient": matched});
    if let Ok(p) = paths::path(&["state", "hook-inputs.log"]) {
        let _ = append_line(&p, &pyjson::dumps_default(&rec), 1 << 20);
    }
}

fn state_path(name: &str) -> Result<PathBuf, MmError> {
    paths::path(&["state", name])
}

fn io(e: &std::io::Error) -> MmError {
    MmError::new("E_IO", py::oserror_text(e, None), "check the data folder")
}

fn int_of(v: Option<&Value>) -> Result<i64, MmError> {
    match v {
        None => Ok(0),
        Some(Value::Bool(b)) => Ok(i64::from(*b)),
        Some(Value::Number(n)) if pyjson::is_int(n) => pyjson::number_to_i64(n).map_err(|_| {
            MmError::new(
                "E_CURSOR",
                "cursor seq out of range",
                "delete the cursor file",
            )
        }),
        Some(other) => Err(MmError::new(
            "E_CURSOR",
            format!("cursor seq is a {}", pyval::type_name(other)),
            "delete the cursor file",
        )),
    }
}

/// `take_unseen(session, min_level, now)`: unseen pushed alerts for this session; advances the cursor. First use:
/// the active alerts, then the cursor. A cursor another call holds: none now (the next call shows them).
pub fn take_unseen(session: &str, min_level: i64, now: f64) -> Result<Vec<Record>, MmError> {
    let cf = cursor_file(Some(session))?;
    if let Some(dir) = cf.parent() {
        std::fs::create_dir_all(dir).map_err(|e| io(&e))?;
    }
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(&cf)
        .map_err(|e| io(&e))?;
    match rustix::fs::flock(&f, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {}
        Err(rustix::io::Errno::WOULDBLOCK) => return Ok(Vec::new()),
        Err(e) => return Err(io(&e.into())),
    }
    let mut body = String::new();
    f.seek(SeekFrom::Start(0)).map_err(|e| io(&e))?;
    f.read_to_string(&mut body).map_err(|e| io(&e))?;
    let cur = pyjson::loads(if body.is_empty() { "null" } else { &body }).ok();
    let st = read_json(&paths::path(&["alerts-state.json"])?)
        .filter(py::truthy)
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let mut out: Vec<Record> = Vec::new();
    let seq: i64;
    match cur.as_ref().and_then(Value::as_object) {
        None => {
            let mut active: Vec<&Value> = match st.get("active").filter(|v| py::truthy(v)) {
                Some(Value::Object(m)) => m.values().collect(),
                _ => Vec::new(),
            };
            let lv =
                |a: &Value| level_or_zero(a.get("level").and_then(Value::as_str).unwrap_or(""));
            active.sort_by_key(|a| std::cmp::Reverse(lv(a)));
            for a in active {
                if lv(a) >= min_level {
                    let g = |k: &str| a.get(k).cloned().unwrap_or(Value::Null);
                    let level = a
                        .get("level")
                        .cloned()
                        .ok_or_else(|| MmError::new("E_ALERT", "'level'", "mm alerts"))?;
                    let mut r = Map::new();
                    r.insert("level".into(), level);
                    r.insert("name".into(), g("name"));
                    r.insert("text".into(), g("text"));
                    r.insert("command".into(), g("command"));
                    r.insert("key".into(), g("key"));
                    r.insert("why".into(), json!("active"));
                    out.push(r);
                }
            }
            seq = int_of(st.get("seq"))?;
        }
        Some(c) => {
            let after = int_of(c.get("seq"))?;
            let recs = display::read_pushed(
                after,
                &paths::path(&["alerts.jsonl"])?,
                READ_PUSHED_MAX_BYTES,
            );
            let mut top = after;
            for r in &recs {
                top = top.max(int_of(r.get("seq"))?);
            }
            seq = top;
            for r in recs {
                let lv = level_or_zero(r.get("level").and_then(Value::as_str).unwrap_or(""));
                if lv >= min_level || (r.get("why") == Some(&json!("cleared")) && min_level <= 2) {
                    out.push(r);
                }
            }
        }
    }
    f.set_len(0).map_err(|e| io(&e))?;
    f.write_all(pyjson::dumps_default(&json!({"seq": seq, "at": float(now)})).as_bytes())
        .map_err(|e| io(&e))?;
    Ok(out)
}

/// `status_age(now)`: seconds since the supervisor wrote status.json.
pub fn status_age(now: f64) -> Option<f64> {
    let st = read_json(&paths::path(&["status.json"]).ok()?)?;
    let t = deliver_claude::float_of_value(st.get("time")?)?;
    Some(now - t)
}

/// `stale_line(s, now)`: an ACTION line when status.json is missing or old (not when stopped on purpose).
pub fn stale_line(s: Option<&Settings>, now: f64) -> Result<Option<String>, MmError> {
    if state_path("stopped.json")?.exists() {
        return Ok(None);
    }
    let limit = match s {
        Some(s) => s.num("other.heartbeat_max_age_s")?,
        None => 90.0,
    };
    let age = status_age(now);
    if age.is_none_or(|a| a > limit) {
        let what = match age {
            None => "missing".to_string(),
            Some(a) => format!("{} s old", py::fmt_f(a, 0)),
        };
        let mut rec = Map::new();
        rec.insert("level".into(), json!("ACTION"));
        rec.insert("key".into(), json!("SELF_STALE"));
        rec.insert(
            "text".into(),
            json!(format!(
                "machine-manager status is {what}: alerts may be missing; the launch gate is open."
            )),
        );
        rec.insert("command".into(), json!("mm status"));
        return Ok(Some(display::alert_line(&rec, LINE_MAX)));
    }
    Ok(None)
}

fn safe_name(session: &str) -> String {
    session
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// `waiter_live(session)`.
pub fn waiter_live(session: &str) -> bool {
    let Ok(p) = state_path(&format!("waiter-{}.pid", safe_name(session))) else {
        return false;
    };
    let Ok(t) = std::fs::read_to_string(p) else {
        return false;
    };
    let Some(pid) = py::split_ws(&t).first().and_then(|w| py::parse_int(w)) else {
        return false;
    };
    mm_read::pid_alive(pid).unwrap_or(false)
}

/// `remind_due(session, s, now)`: true at most once per hook.remind_waiter_minutes.
pub fn remind_due(session: &str, s: Option<&Settings>, now: f64) -> Result<bool, MmError> {
    let f = state_path(&format!("remind-{}.json", safe_name(session)))?;
    let doc = read_json(&f).filter(py::truthy);
    let last = match doc.as_ref().and_then(|d| d.get("at")) {
        None => 0.0,
        Some(v) => pyval::num(v).ok_or_else(|| {
            MmError::new(
                "E_REMIND",
                "remind time is not a number",
                "delete the remind file",
            )
        })?,
    };
    let minutes = match s {
        Some(s) => s.num("hook.remind_waiter_minutes")?,
        None => 60.0,
    };
    if now - last >= minutes * 60.0 {
        let _ = write_atomic(&f, &pyjson::dumps_default(&json!({"at": float(now)})));
        return Ok(true);
    }
    Ok(false)
}

/// `format_alerts(recs)`: at most MAX_LINES alert lines (repeats collapsed, highest level first), then
/// `+N more: mm alerts`. An alert with evidence says so in its command (`mm explain KEY`).
pub fn format_alerts(recs: &[Record], max_lines: usize) -> Vec<String> {
    let recs = display::collapse(recs);
    let mut lines = Vec::new();
    for r in recs.iter().take(max_lines) {
        let needs_hint = r.get("investigate").is_some_and(py::truthy)
            && r.get("why") != Some(&json!("cleared"))
            && !r.get("command").is_some_and(py::truthy);
        if needs_hint {
            let mut r2 = r.clone();
            r2.insert("command".into(), json!(display::explain_hint(r)));
            lines.push(display::alert_line(&r2, LINE_MAX));
        } else {
            lines.push(display::alert_line(r, LINE_MAX));
        }
    }
    if recs.len() > max_lines {
        lines.push(format!(
            "+{} more: mm alerts",
            recs.len().saturating_sub(max_lines)
        ));
    }
    lines
}

/// What the hook prints (one JSON line), or nothing.
fn emit(out: &mut dyn Write, v: &Value) {
    let _ = writeln!(out, "{}", pyjson::dumps_default(v));
    let _ = out.flush();
}

/// `main()` with its input and output given (tests); argv: the words after `mm hook`.
pub fn main_with(
    argv: &[String],
    input: impl Read + Send + 'static,
    out: &mut dyn Write,
) -> Result<(), MmError> {
    let mut event = match argv {
        [flag, e] if flag == "--event" && EVENTS.contains(&e.as_str()) => e.clone(),
        _ => "PostToolUse".to_string(),
    };
    let data = read_input(input).unwrap_or_default();
    if let Some(Value::String(e)) = data.get("hook_event_name")
        && EVENTS.contains(&e.as_str())
    {
        event = e.clone();
    }
    let now = match paths::env_var("MM_NOW") {
        Some(t) => py::parse_float(&t)
            .ok_or_else(|| MmError::new("E_NOW", "MM_NOW is not a number", "unset it"))?,
        None => mm_base::time::now(),
    };
    let Ok(prof) = mm_base::profile::load_profile(None) else {
        return Ok(()); // not installed: nothing to show, nothing to gate
    };
    let mut sf = mm_base::settings::SettingsFile::new(None, None)?;
    let s = sf.load(true).cloned();
    let s = s.as_ref();
    let cfg = prof
        .get("delivery")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let names = prof
        .get("names")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let r1 = recipient(&cfg);
    let session = data
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let matched = session.is_some() && session == r1;
    log_keys(&data, &event, matched, s);
    if data.get("agent_id").is_some_and(py::truthy) || subagent_compaction(&data, &event, s) {
        return Ok(()); // a subagent's call: never shown, never gated
    }
    if r1.is_some() && !matched {
        return Ok(());
    }
    if event == "PreToolUse" {
        let reason = gate_decision(&data, s, now, &cfg);
        if let Some(reason) = reason {
            if s.is_some_and(|s| s.get("mode.observe").is_some_and(py::truthy)) {
                if let Ok(p) = state_path("gate.log") {
                    let tool = data
                        .get("tool_name")
                        .map_or_else(|| "None".to_string(), str_of);
                    let line = text::mask(&format!(
                        "{} WOULD-DENY {tool}: {}",
                        mm_base::time::now_local(Some(now)),
                        py::slice(&reason, None, Some(200))
                    ));
                    let _ = append_line(&p, &line, 1 << 20);
                }
            } else {
                emit(
                    out,
                    &json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny",
                                                   "permissionDecisionReason": reason}}),
                );
            }
        }
        return Ok(());
    }
    let mut lines: Vec<String> = Vec::new();
    if let Some(sl) = stale_line(s, now)? {
        lines.push(sl);
    }
    let min_level = if r1.is_some() { 2 } else { 3 };
    if let Some(session) = session.as_deref() {
        let recs = take_unseen(session, min_level, now)?;
        lines.extend(format_alerts(&recs, MAX_LINES));
        if r1.is_none() && !recs.is_empty() {
            let who = names
                .get("recipient")
                .map_or_else(|| "the recipient".to_string(), str_of);
            let file = cfg
                .get("recipient_file")
                .map_or_else(|| "None".to_string(), str_of);
            lines.insert(
                0,
                format!(
                    "E_RECIPIENT {who}'s session id is unreadable in {file}; fix: correct the file; ACTION alerts go to \
                     this session meanwhile"
                ),
            );
        }
        if !recs.is_empty() && r1.is_some() && !waiter_live(session) && remind_due(session, s, now)?
        {
            lines.push(
                "INFO WAITER no idle waiter is live | do: mm wait (under Monitor)".to_string(),
            );
        }
    }
    if !lines.is_empty() {
        emit(
            out,
            &json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": lines.join("\n")}}),
        );
    }
    Ok(())
}

/// `hook_process()`: the hook's whole life: never an error, never a block (exit status 0 always). The process
/// ends within 0.8 s (a timer thread exits it, as Python's SIGALRM handler does).
pub fn hook_process(argv: &[String]) -> i32 {
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(800));
        std::process::exit(0);
    });
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = main_with(argv, std::io::stdin(), &mut lock);
    }));
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alert_lines_are_capped() {
        let rec = |k: &str, l: &str| -> Record {
            json!({"key": k, "level": l, "text": "t", "seq": 1})
                .as_object()
                .cloned()
                .unwrap_or_default()
        };
        let recs = vec![
            rec("A", "ATTENTION"),
            rec("B", "ACTION"),
            rec("C", "ATTENTION"),
            rec("D", "ATTENTION"),
        ];
        let lines = format_alerts(&recs, MAX_LINES);
        assert_eq!(lines.len(), 4);
        assert_eq!(lines.last().map(String::as_str), Some("+1 more: mm alerts"));
        assert!(lines.first().is_some_and(|l| l.starts_with("ACTION")));
    }

    #[test]
    fn input_is_bounded_and_tolerant() {
        assert_eq!(
            read_input(std::io::Cursor::new(b"[1]".to_vec())).ok(),
            Some(Map::new())
        );
        // NaN and a lone surrogate are the shared reader's errors (PORT.md), never values
        let got = read_input(std::io::Cursor::new(
            br#"{"session_id": "s", "x": NaN}"#.to_vec(),
        ));
        assert_eq!(got.unwrap_err().code, "E_JSON_NUMBER");
        let got = read_input(std::io::Cursor::new(
            br#"{"session_id": "\ud800"}"#.to_vec(),
        ));
        assert_eq!(got.unwrap_err().code, "E_JSON_UNICODE");
        let got = read_input(std::io::Cursor::new(br#"{"session_id": "s"}"#.to_vec())).ok();
        assert_eq!(
            got.and_then(|m| m.get("session_id").cloned()),
            Some(json!("s"))
        );
        assert!(read_input(std::io::Cursor::new(b"{".to_vec())).is_err());
        assert_eq!(
            read_input(std::io::Cursor::new(Vec::new())).ok(),
            Some(Map::new())
        );
    }
}
