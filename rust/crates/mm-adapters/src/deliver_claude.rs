// SPDX-License-Identifier: Apache-2.0
//! Delivery adapter "claude-code-hook" (adapters/ad_deliver_claude.py): warnings to one Claude Code session (the
//! recipient), plus the session facts the supervisor reads from Claude Code (usage-watch state, the recipient's open
//! tool calls, its job lines, cache writes). The hook process itself is in [`crate::hook`].

use crate::compat;
use crate::pytime;
use crate::pyval::{self, float, str_of};
use crate::queue_fifo::compile_pattern;
use mm_base::{MmError, Settings, paths, py, pyjson, text};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// The usage levels, in the file's names.
pub const USAGE_LEVELS: [&str; 4] = ["claude_5h", "claude_weekly", "codex_weekly", "codex_5h"];
/// (level, read_usage key) in read_usage's order.
const LEVEL_KEYS: [(&str, &str); 4] = [
    ("claude_5h", "claude_5h"),
    ("claude_weekly", "claude_week"),
    ("codex_weekly", "codex_week"),
    ("codex_5h", "codex_5h"),
];
/// The usage services as resource records: (short name, usage level, read_usage key) per window.
/// (short name, usage level, read_usage key) of one window.
pub type Window = (&'static str, &'static str, &'static str);

pub const SERVICES: [(&str, [Window; 2]); 2] = [
    (
        "claude",
        [
            ("5h", "claude_5h", "claude_5h"),
            ("week", "claude_weekly", "claude_week"),
        ],
    ),
    (
        "codex",
        [
            ("5h", "codex_5h", "codex_5h"),
            ("week", "codex_weekly", "codex_week"),
        ],
    ),
];
/// The tools whose open calls are not waits.
pub const IGNORE_WAIT_TOOLS: [&str; 5] =
    ["Agent", "Task", "Workflow", "Monitor", "AskUserQuestion"];

// ------------------------------------------------------------------------------------------------ usage

/// A usage-state value as `_usage_json` keeps it: a finite number (kept exact), NaN for a number Python cannot
/// hold as a finite float (an int beyond the float range), or another JSON value. The non-finite constants and
/// float tokens beyond the float range are the shared reader's errors (PORT.md), so the whole file is unusable
/// where Python made only that value NaN.
#[derive(Debug, Clone, PartialEq)]
pub enum UsageNum {
    Num(Value),
    NaN,
    NotNum,
}

/// `_usage_json`'s number rule for one value.
pub fn usage_num(v: &Value) -> UsageNum {
    match v {
        Value::Number(_) if pyval::finite(v).is_some() => UsageNum::Num(v.clone()),
        Value::Number(_) => UsageNum::NaN,
        _ => UsageNum::NotNum,
    }
}

/// `number(v)` of read_usage: a finite int or float, not a bool.
fn finite_of(r: Option<&Value>) -> Option<(f64, Value)> {
    match usage_num(r?) {
        UsageNum::Num(v) => pyval::num(&v).map(|x| (x, v)),
        _ => None,
    }
}

/// Python `str(v)` of a usage value (`%s`); an int beyond the float range is NaN in `_usage_json`.
fn raw_str(r: &Value) -> String {
    match usage_num(r) {
        UsageNum::NaN => "nan".into(),
        _ => str_of(r),
    }
}

/// read_usage's result: current usage levels in percent; unknown rows keep their stale-source reasons.
#[derive(Debug, Clone, PartialEq)]
pub struct Usage {
    pub age_s: f64,
    pub max_age_s: Value,
    /// level -> why, in level order.
    pub stale_levels: Vec<(String, String)>,
    pub claude_5h: Option<Value>,
    pub claude_week: Option<Value>,
    pub codex_week: Option<Value>,
    pub codex_5h: Option<Value>,
    pub proj: Option<Value>,
}

impl Usage {
    fn slot(&mut self, key: &str) -> Option<&mut Option<Value>> {
        match key {
            "claude_5h" => Some(&mut self.claude_5h),
            "claude_week" => Some(&mut self.claude_week),
            "codex_week" => Some(&mut self.codex_week),
            "codex_5h" => Some(&mut self.codex_5h),
            _ => None,
        }
    }

    /// The Python dict.
    pub fn to_value(&self) -> Value {
        let stale: Map<String, Value> = self
            .stale_levels
            .iter()
            .map(|(k, v)| (k.clone(), json!(v)))
            .collect();
        json!({"age_s": float(self.age_s), "max_age_s": self.max_age_s, "stale_levels": stale,
               "claude_5h": self.claude_5h, "claude_week": self.claude_week, "codex_week": self.codex_week,
               "codex_5h": self.codex_5h, "proj": self.proj})
    }
}

/// `float(v)` of a usage value; None where Python raises.
fn py_float_of(r: &Value) -> Option<f64> {
    match r {
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => py::parse_float(s),
        Value::Number(_) => match usage_num(r) {
            UsageNum::Num(v) => pyval::num(&v),
            _ => Some(f64::NAN),
        },
        _ => None,
    }
}

/// A JSON Pointer token (RFC 6901): `~` is `~0`, `/` is `~1`.
fn pointer_token(k: &str) -> String {
    k.replace('~', "~0").replace('/', "~1")
}

/// `read_usage(file, now, s)` on the file's text; None when it is unreadable or not usable.
///
/// `_usage_json` is `pyjson::loads_local_numbers`: a number Python's hook makes NaN is null at its place and its
/// pointer is listed. Every listed pointer is an invalid number (NaN) here, never a missing value: it gives
/// `status nan` and `reset_at invalid` as Python does; elsewhere NaN and null take the same branch.
pub fn read_usage_text(text_: &str, now: f64, s: &Settings) -> Option<Usage> {
    let (d, bad) = pyjson::loads_local_numbers(text_).ok()?;
    let nan = |p: &str| bad.iter().any(|b| b == p);
    if !d.is_object() {
        return None; // d.get: AttributeError
    }
    let lv = d.get("levels");
    let checked = match d.get("checked_at") {
        None => 0.0,
        Some(_) if nan("/checked_at") => f64::NAN,
        Some(c) => py_float_of(c)?,
    };
    let max_age: Value = match d.get("max_age_seconds") {
        None => s.get("usage.watch_state_max_age_s")?.clone(),
        Some(_) if nan("/max_age_seconds") => return None,
        Some(m) => match usage_num(m) {
            UsageNum::Num(v) => v,
            _ => return None,
        },
    };
    let empty = Value::Object(Map::new());
    let lv = lv.unwrap_or(&empty);
    let max_age_f = pyval::num(&max_age)?;
    if !lv.is_object() || !checked.is_finite() || !max_age_f.is_finite() || max_age_f < 0.0 {
        return None;
    }
    let allowance = s.num("usage.read_clock_allowance_s").ok()?;
    let mut out = Usage {
        age_s: now - checked,
        max_age_s: max_age,
        stale_levels: Vec::new(),
        claude_5h: None,
        claude_week: None,
        codex_week: None,
        codex_5h: None,
        proj: None,
    };
    for (level, key) in LEVEL_KEYS {
        let row = lv.get(level);
        let at = |field: &str| format!("/levels/{}/{}", pointer_token(level), pointer_token(field));
        let why = match row {
            Some(r) if r.is_object() => {
                let status = r.get("status");
                if status == Some(&json!("not_offered")) {
                    continue;
                }
                let read_at = finite_of(r.get("read_at"));
                let reset = r.get("reset_at");
                if !matches!(status, Some(Value::String(st)) if st == "ok" || st == "cached") {
                    format!(
                        "status {}",
                        match status {
                            None => "missing".to_string(),
                            Some(_) if nan(&at("status")) => "nan".to_string(),
                            Some(v) => raw_str(v),
                        }
                    )
                } else if finite_of(r.get("used_percent")).is_none() {
                    "used_percent missing or invalid".to_string()
                } else if read_at.is_none() {
                    "read_at missing or invalid".to_string()
                } else if let Some((ra, _)) = &read_at
                    && ra - now > allowance
                {
                    format!("read_at {} s in future", py::fmt_f(ra - now, 0))
                } else if let Some((ra, _)) = &read_at
                    && now - ra > max_age_f
                {
                    format!("reading {} s old", py::fmt_f(now - ra, 0))
                } else if reset.is_some()
                    && (nan(&at("reset_at"))
                        || reset.is_some_and(|x| matches!(usage_num(x), UsageNum::NaN)))
                {
                    "reset_at invalid".to_string()
                } else if finite_of(reset).is_some_and(|(x, _)| x <= now) {
                    "window reset".to_string()
                } else {
                    let used = finite_of(r.get("used_percent")).map(|x| x.1);
                    if let Some(slot) = out.slot(key) {
                        *slot = used;
                    }
                    continue;
                }
            }
            _ => "row missing or invalid".to_string(),
        };
        out.stale_levels.push((level.to_string(), why));
    }
    if out.claude_week.is_some() {
        out.proj = finite_of(d.get("claude_weekly_projection")).map(|x| x.1);
    }
    Some(out)
}

/// `read_usage(file, now, s)`.
pub fn read_usage(file: &Path, now: f64, s: &Settings) -> Option<Usage> {
    let text_ = std::fs::read_to_string(file).ok()?;
    read_usage_text(&text_, now, s)
}

/// One level's reset time and plan offer (`usage_resets`).
#[derive(Debug, Clone, PartialEq)]
pub struct Reset {
    pub reset_at: Option<Value>,
    pub not_offered: bool,
}

/// `usage_resets(file)` on the file's text: {level: reset}; empty when it cannot be read.
pub fn usage_resets_text(text_: &str) -> Vec<(String, Reset)> {
    // `_usage_json`: a listed (NaN) reset_at is no finite reset, as the null at its place is not
    let Ok((d, _)) = pyjson::loads_local_numbers(text_) else {
        return Vec::new();
    };
    let lv = d.get("levels");
    let mut out = Vec::new();
    for level in USAGE_LEVELS {
        let Some(row) = lv.and_then(|l| l.get(level)).filter(|r| r.is_object()) else {
            continue;
        };
        let reset_at = finite_of(row.get("reset_at")).map(|x| x.1);
        out.push((
            level.to_string(),
            Reset {
                reset_at,
                not_offered: row.get("status") == Some(&json!("not_offered")),
            },
        ));
    }
    out
}

pub fn usage_resets(file: &Path) -> Vec<(String, Reset)> {
    std::fs::read_to_string(file).map_or_else(|_| Vec::new(), |t| usage_resets_text(&t))
}

/// The resets as the Python dict (`usage_resources` takes this shape).
pub fn resets_value(resets: &[(String, Reset)]) -> Value {
    let m: Map<String, Value> = resets
        .iter()
        .map(|(k, r)| {
            (
                k.clone(),
                json!({"reset_at": r.reset_at, "not_offered": r.not_offered}),
            )
        })
        .collect();
    Value::Object(m)
}

/// `int(x)` of a finite number: an int stays; a float truncates toward zero, exactly.
fn int_of(v: &Value) -> Value {
    match v {
        Value::Number(n) if mm_base::pyjson::is_int(n) => v.clone(),
        Value::Number(n) => {
            let x = n.as_f64().unwrap_or(0.0).trunc();
            // the float's exact whole value as integer text (never an integer formatted through f64 rounding)
            let t = if x == 0.0 {
                "0".to_string()
            } else {
                format!("{x:.0}")
            };
            serde_json::from_str::<serde_json::Number>(&t).map_or(Value::Null, Value::Number)
        }
        _ => Value::Null,
    }
}

/// `usage_resources(usage, resets, now, s)`: the usage services' resource records (claude, then codex). Pure.
pub fn usage_resources(
    usage: &Value,
    resets: &Value,
    now: f64,
    s: &Settings,
) -> Result<Vec<Value>, MmError> {
    let u = usage.as_object();
    let empty = Map::new();
    let resets = resets.as_object().unwrap_or(&empty);
    let g = u.unwrap_or(&empty);
    let stale = g
        .get("stale_levels")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let default_age = s
        .get("usage.watch_state_max_age_s")
        .cloned()
        .ok_or_else(|| {
            MmError::new(
                "E_SETTING",
                "setting usage.watch_state_max_age_s is missing",
                "mm check",
            )
        })?;
    let mut out = Vec::new();
    for (sid, windows) in SERVICES {
        let mut values = Vec::new();
        let mut known = false;
        let mut why: Vec<String> = Vec::new();
        for (short, level, key) in windows {
            let lv = resets
                .get(level)
                .and_then(Value::as_object)
                .unwrap_or(&empty);
            if lv.get("not_offered") == Some(&Value::Bool(true)) {
                continue;
            }
            let used = match g.get(key).filter(|v| pyval::finite(v).is_some()) {
                Some(v) => pyval::round_nd(v, 1)?,
                None => Value::Null,
            };
            let reset = match lv.get("reset_at").filter(|v| pyval::finite(v).is_some()) {
                Some(r) if !used.is_null() => int_of(r),
                _ => Value::Null,
            };
            known = known || !used.is_null();
            values.push(json!({"key": format!("used_{short}_pct"), "value": used}));
            values.push(json!({"key": format!("reset_{short}"), "value": reset}));
            if let Some(Value::String(w)) = stale.get(level) {
                why.push(format!("{level}: {}", py::slice(w, None, Some(80))));
            }
        }
        let read_time = match (u, g.get("age_s").and_then(pyval::finite)) {
            (Some(_), Some(a)) => float(now - a),
            _ => Value::Null,
        };
        let stale_after = g
            .get("max_age_s")
            .filter(|v| pyval::finite(v).is_some())
            .cloned()
            .unwrap_or_else(|| default_age.clone());
        let why_v = match u {
            None => json!("usage state unreadable"),
            Some(_) if why.is_empty() => Value::Null,
            Some(_) => json!(why.join("; ")),
        };
        out.push(json!({"resource": "service", "id": sid, "location": "cloud", "read_time": read_time,
                        "stale_after_s": stale_after, "state": if known { Value::Null } else { json!("UNKNOWN") },
                        "why": why_v, "values": values}));
    }
    Ok(out)
}

// ------------------------------------------------------------------------------------------------ session facts

static PID_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(&format!(r"\bpid=([{}]+)", py::decimal_class())).ok());
static RC_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(&format!(r"\brc=([^{},;)`]+)", py::space_class())).ok());

fn cfg_text(cfg: &Map<String, Value>, key: &str) -> Option<String> {
    cfg.get(key).filter(|v| py::truthy(v)).map(str_of)
}

/// At most `chars` characters of a text file (Python `open(f).read(chars)`).
fn read_chars(path: &Path, chars: usize) -> Option<String> {
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    f.take(u64::try_from(chars.saturating_mul(4)).unwrap_or(u64::MAX))
        .read_to_end(&mut buf)
        .ok()?;
    let t = String::from_utf8_lossy(&buf);
    Some(t.chars().take(chars).collect())
}

/// `jobs(cfg, base)`: (pid, rc_path) pairs from `pid=N ... rc=PATH` tokens in the recipient's job file, above its
/// end marker.
pub fn jobs(cfg: &Map<String, Value>, base: Option<&str>) -> Vec<(i64, String)> {
    let mut out = Vec::new();
    let Some(f) = paths::env_var("MM_JOBS_FILE")
        .filter(|x| !x.is_empty())
        .or_else(|| cfg_text(cfg, "jobs_file"))
    else {
        return out;
    };
    let Some(mut t) = read_chars(Path::new(&paths::expand(&f, &[])), 64 << 10) else {
        return out;
    };
    if let Some(marker) = cfg_text(cfg, "jobs_end_marker")
        && let Some(at) = t.find(&marker)
    {
        t.truncate(at);
    }
    let (Some(pid_re), Some(rc_re)) = (PID_RE.as_ref(), RC_RE.as_ref()) else {
        return out;
    };
    for (line, _) in text::lines(&t) {
        let m = pid_re
            .captures(&line)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_string());
        let r = rc_re
            .captures(&line)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_string());
        if let (Some(m), Some(r)) = (m, r)
            && !["0", "1", "2"].contains(&r.as_str())
            && let Some(pid) = py::parse_int(&m)
        {
            let p = if r.starts_with('/') {
                r
            } else {
                base.map_or(r.clone(), |b| paths::join(b, &r))
            };
            out.push((pid, p));
        }
    }
    out
}

/// `oldest_open_tool_call(transcript, ignore, nbytes, now)`: (tool name, age seconds) of the oldest tool call
/// without a result in the tail of a session transcript.
pub fn oldest_open_tool_call(
    transcript: &Path,
    ignore: &[String],
    nbytes: u64,
    now: f64,
) -> Option<(Value, f64)> {
    let mut f = std::fs::File::open(transcript).ok()?;
    let end = f.seek(SeekFrom::End(0)).ok()?;
    f.seek(SeekFrom::Start(end.saturating_sub(nbytes))).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    let data = String::from_utf8_lossy(&buf).into_owned();
    let lines = text::split_lines(&data);
    let skip = usize::from(lines.len() > 1);
    let mut calls: Vec<(String, (Value, Value))> = Vec::new();
    let mut done: Vec<String> = Vec::new();
    for line in lines.iter().skip(skip) {
        // json.loads(line), a ValueError skips the line; the port's E_JSON_NUMBER / E_JSON_UNICODE skip it too
        let Ok(d) = pyjson::loads(line) else {
            continue;
        };
        let Some(d) = d.as_object() else { continue };
        if d.get("isSidechain").is_some_and(py::truthy) {
            continue;
        }
        let msg = d.get("message").filter(|v| py::truthy(v));
        let Some(Value::Array(content)) = msg
            .and_then(Value::as_object)
            .and_then(|m| m.get("content"))
        else {
            continue;
        };
        for c in content {
            let Some(c) = c.as_object() else { continue };
            let ty = c.get("type").and_then(Value::as_str);
            let name = c.get("name").cloned().unwrap_or(Value::Null);
            if ty == Some("tool_use")
                && !name.as_str().is_some_and(|n| ignore.iter().any(|i| i == n))
            {
                let id = py::repr(c.get("id").unwrap_or(&Value::Null));
                let ts = d.get("timestamp").cloned().unwrap_or(Value::Null);
                match calls.iter_mut().find(|(i, _)| *i == id) {
                    Some(slot) => slot.1 = (name, ts),
                    None => calls.push((id, (name, ts))),
                }
            } else if ty == Some("tool_result") {
                done.push(py::repr(c.get("tool_use_id").unwrap_or(&Value::Null)));
            }
        }
    }
    let mut best: Option<(&Value, &Value)> = None;
    for (id, (n, ts)) in &calls {
        if done.contains(id) || !py::truthy(ts) {
            continue;
        }
        let less = match best {
            None => true,
            Some((_, b)) => str_of(ts) < str_of(b),
        };
        if less {
            best = Some((n, ts));
        }
    }
    let (name, ts) = best?;
    let t = pytime::utc_epoch(ts.as_str()?)?;
    #[allow(clippy::cast_precision_loss)]
    Some((name.clone(), now - t as f64))
}

/// `cache_5m(project_dir, now, window)`: recent subagent cache tokens, once per message id; an overflowing sum is
/// unknown (None).
pub fn cache_5m(project_dir: &Path, now: f64, window: f64) -> Option<Value> {
    let mut m5: Option<f64> = Some(0.0);
    let mut h1: Option<f64> = Some(0.0);
    let mut skipped: i64 = 0;
    let mut seen: Vec<String> = Vec::new();
    let sessions = std::fs::read_dir(project_dir).ok()?;
    for sess in sessions.filter_map(Result::ok) {
        let sub = sess.path().join("subagents");
        let Ok(files) = std::fs::read_dir(&sub) else {
            continue;
        };
        for f in files.filter_map(Result::ok) {
            let fname = f.file_name().to_string_lossy().into_owned();
            let fp = f.path();
            if !fname.ends_with(".jsonl") {
                continue;
            }
            let Some(mt) = std::fs::metadata(&fp).ok().and_then(|m| m.modified().ok()) else {
                continue;
            };
            let mt = mt
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0.0, |d| d.as_secs_f64());
            if now - mt > window {
                continue;
            }
            let Ok(bytes) = std::fs::read(&fp) else {
                continue;
            };
            for raw in bytes.split_inclusive(|b| *b == b'\n') {
                if !raw.windows(12).any(|w| w == b"ephemeral_5m") {
                    skipped = skipped.saturating_add(1);
                    continue;
                }
                let parsed = (|| -> Option<(f64, String, Value)> {
                    // `_usage_json(raw)`: a NaN-listed number is null at its place; every field read here takes
                    // the same branch for NaN and null (not a string, not an object, not a finite number)
                    let (d, _) = pyjson::loads_local_numbers(&compat::json_text(raw).ok()?).ok()?;
                    if !d.is_object() {
                        return None;
                    }
                    let ts = match d.get("timestamp") {
                        None => String::new(),
                        Some(Value::String(s)) => s.clone(),
                        Some(_) => return None,
                    };
                    #[allow(clippy::cast_precision_loss)]
                    let t = pytime::utc_epoch(&ts)? as f64;
                    let msg = d.get("message").filter(|m| m.is_object())?;
                    let mid = match msg.get("id") {
                        Some(Value::String(s)) if !s.is_empty() => s.clone(),
                        _ => return None,
                    };
                    let usage = msg.get("usage").filter(|u| u.is_object())?;
                    let cc = usage.get("cache_creation").filter(|c| c.is_object())?;
                    Some((t, mid, cc.clone()))
                })();
                let Some((t, mid, cc)) = parsed else {
                    skipped = skipped.saturating_add(1);
                    continue;
                };
                if now - t > window || seen.contains(&mid) {
                    skipped = skipped.saturating_add(1);
                    continue;
                }
                seen.push(mid);
                let add = |acc: Option<f64>, k: &str| -> Option<f64> {
                    let acc = acc?;
                    match cc.get(k).map(usage_num) {
                        Some(UsageNum::Num(v)) => {
                            let x = acc + pyval::num(&v).unwrap_or(0.0);
                            x.is_finite().then_some(x)
                        }
                        _ => Some(acc),
                    }
                };
                m5 = add(m5, "ephemeral_5m_input_tokens");
                h1 = add(h1, "ephemeral_1h_input_tokens");
            }
        }
    }
    Some(json!({"m5": m5.map(float), "h1": h1.map(float), "skipped": skipped}))
}

/// `banner(text, enabled)`: a notification for an ACTION alert (MM_BANNER_CMD in tests); false where the platform
/// has none.
pub fn banner(
    runner: &dyn mm_read::Runner,
    plat: &dyn mm_plat::Plat,
    text_: &str,
    enabled: bool,
) -> bool {
    if !enabled {
        return false;
    }
    let safe = text::clean(&text::mask_keep_quotes(text_), "")
        .replace('\\', " ")
        .replace('"', "'");
    let safe = py::slice(&safe, None, Some(200)).to_string();
    let argv = match paths::env_var("MM_BANNER_CMD").filter(|c| !c.is_empty()) {
        Some(cmd) => Some(vec![cmd, safe]),
        None => plat.banner_argv(&safe),
    };
    let Some(argv) = argv else { return false };
    runner.run(&argv, 10.0).0 == Some(0)
}

// ------------------------------------------------------------------------------------------------ recipient

/// `recipient(cfg)`: the recipient's session id from its file (recipient_file + recipient_regex), or None.
pub fn recipient(cfg: &Map<String, Value>) -> Option<String> {
    let f = paths::env_var("MM_RECIPIENT_FILE")
        .filter(|x| !x.is_empty())
        .or_else(|| match cfg.get("recipient_file") {
            Some(Value::String(s)) => Some(s.clone()),
            _ => None,
        })?;
    let head = read_chars(Path::new(&paths::expand(&f, &[])), 4096)?;
    let rx = cfg
        .get("recipient_regex")
        .map_or_else(|| "(?!)".to_string(), str_of);
    if rx == "(?!)" {
        return None; // Python's never-matching default
    }
    let re = compile_pattern(&rx, "recipient_regex").ok()?;
    let m = text::search(&re, &head)?;
    m.group(1).map(str::to_string)
}

static MODEL_DATE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(&format!("-[{}]{{8}}$", py::decimal_class())).ok());
static MODEL_BRACKET: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"(?s)\[.*\]$").ok());

/// `model_name(value)`: 'claude-opus-5-5[1m]' and 'claude-opus-5-5-20261001' both name claude-opus-5-5.
pub fn model_name(value: Option<&Value>) -> String {
    let v = match value {
        Some(x) if py::truthy(x) => str_of(x),
        _ => String::new(),
    };
    let t = text::cut(py::strip(&v, None)).to_lowercase();
    let t = match MODEL_BRACKET.as_ref() {
        Some(re) => re.replace(&t, "").into_owned(),
        None => t,
    };
    match MODEL_DATE.as_ref() {
        Some(re) => re.replace(&t, "").into_owned(),
        None => t,
    }
}

/// `recipient_models(transcript, s)`: the models of the newest reply records in the session's own transcript.
pub fn recipient_models(transcript: &Path, s: Option<&Settings>) -> Vec<String> {
    let replies = s
        .and_then(|s| s.num("hook.subagent_model_replies").ok())
        .unwrap_or(20.0);
    #[allow(clippy::cast_possible_truncation)]
    let replies = replies.trunc() as i64;
    let scan_mb = s
        .and_then(|s| s.num("hook.subagent_model_scan_mb").ok())
        .unwrap_or(16.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let scan = (scan_mb * f64::from(1u32 << 20)).trunc().max(0.0) as u64;
    let mut found: Vec<String> = Vec::new();
    let mut seen = 0i64;
    let Ok(mut fh) = std::fs::File::open(transcript) else {
        return Vec::new();
    };
    let Ok(mut pos) = fh.seek(SeekFrom::End(0)) else {
        return Vec::new();
    };
    let mut carry: Vec<u8> = Vec::new();
    let mut read = 0u64;
    while pos > 0 && read < scan && seen < replies {
        let size = (1u64 << 20).min(pos);
        pos = pos.saturating_sub(size);
        read = read.saturating_add(size);
        let mut chunk = vec![0u8; usize::try_from(size).unwrap_or(0)];
        if fh.seek(SeekFrom::Start(pos)).is_err() || fh.read_exact(&mut chunk).is_err() {
            return Vec::new();
        }
        chunk.extend_from_slice(&carry);
        let mut lines: Vec<&[u8]> = chunk.split(|b| *b == b'\n').collect();
        carry = if pos > 0 && !lines.is_empty() {
            lines.remove(0).to_vec()
        } else {
            Vec::new()
        };
        for line in lines.iter().rev() {
            if !line.windows(11).any(|w| w == b"\"assistant\"") {
                continue;
            }
            let Ok(rec) = compat::loads_bytes(line) else {
                continue;
            };
            let model = match (rec.get("type"), rec.get("message")) {
                (Some(Value::String(t)), Some(m)) if t == "assistant" && m.is_object() => {
                    m.get("model")
                }
                _ => None,
            };
            if let Some(Value::String(m)) = model
                && !m.is_empty()
                && m != "<synthetic>"
            {
                let name = model_name(Some(&json!(m)));
                if !found.contains(&name) {
                    found.push(name);
                }
                seen = seen.saturating_add(1);
                if seen >= replies {
                    break;
                }
            }
        }
    }
    found
}

/// `subagent_compaction(data, event, s)`: a subagent's compaction (SessionStart, source compact, no agent_id, a
/// model that is not among the recipient's own reply models).
pub fn subagent_compaction(data: &Map<String, Value>, event: &str, s: Option<&Settings>) -> bool {
    if event != "SessionStart" || data.get("source") != Some(&json!("compact")) {
        return false;
    }
    let model = model_name(data.get("model"));
    let Some(Value::String(path)) = data.get("transcript_path") else {
        return false;
    };
    if model.is_empty() || path.is_empty() {
        return false;
    }
    let own = recipient_models(Path::new(path), s);
    !own.is_empty() && !own.contains(&model)
}

/// `cursor_file(session)`.
pub fn safe_session(session: Option<&str>) -> String {
    let s: String = session
        .unwrap_or("unknown")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    py::slice(&s, None, Some(80)).to_string()
}

pub fn cursor_file(session: Option<&str>) -> Result<PathBuf, MmError> {
    paths::path(&["state", &format!("cursor-{}.json", safe_session(session))])
}

/// `gate_decision(data, s, now, cfg)`: the launch gate's deny reason, or None. Fail-open: no settings, the off
/// switch, safe mode, a stale or missing status.json, or any doubt -> no denial.
pub fn gate_decision(
    data: &Map<String, Value>,
    s: Option<&Settings>,
    now: f64,
    cfg: &Map<String, Value>,
) -> Option<String> {
    let s = s?;
    if !s.get("launch_gate.enabled").is_some_and(py::truthy) {
        return None;
    }
    // `mmcore.off_state() or mmcore.safe_state()`: the one control-file reader of the supervisor and mm status
    // (R6 review S1). A file that cannot be used (also a dangling link) is a set guard: no denial, as Python d0fe3fe
    for (name, flag) in [("off.json", "off"), ("safe.json", "safe")] {
        match mm_base::settings::control_state(name, flag) {
            Ok(c) if c.record.is_none() => {}
            _ => return None,
        }
    }
    // the gate fails open on any doubt, as in Python: a status.json the port refuses (E_JSON_NUMBER,
    // E_JSON_UNICODE) gives no denial, like an unreadable one; it never stops an automatic action
    let cur = mm_base::fs::read_json_checked(&paths::path(&["status.json"]).ok()?).ok()??;
    let cur = cur.as_object()?;
    if cur.get("state") != Some(&json!("RED")) {
        return None;
    }
    let red_since_v = cur.get("red_since").filter(|v| py::truthy(v))?;
    let red_since = float_of_value(red_since_v)?;
    let time = match cur.get("time") {
        None => 0.0,
        Some(t) => float_of_value(t)?,
    };
    if now - time > s.num("other.status_fresh_s").ok()?
        || now - red_since > s.num("launch_gate.max_minutes").ok()? * 60.0
    {
        return None;
    }
    let tool = data.get("tool_name");
    let cmd = match data.get("tool_input") {
        Some(Value::Object(ti)) => match ti.get("command") {
            Some(c) if py::truthy(c) => c.clone(),
            _ => json!(""),
        },
        _ => json!(""),
    };
    let rx = cfg.get("launch_bash_regex").filter(|v| py::truthy(v));
    let launch = tool == Some(&json!("Bash"))
        && rx.is_some()
        && match cmd.as_str() {
            Some(c) => {
                text::too_long(c)
                    || rx
                        .and_then(|r| compile_pattern(&str_of(r), "launch_bash_regex").ok())
                        .is_some_and(|re| text::search(&re, c).is_some())
            }
            None => true, // Python raises inside the hook: no output, no denial; counted as no launch below
        };
    cmd.as_str()?;
    let listed = match cfg.get("launch_tools") {
        Some(Value::Array(a)) => tool.is_some_and(|t| a.contains(t)),
        _ => false,
    };
    if !(listed || launch) {
        return None;
    }
    let reasons: Vec<String> = match cur.get("reasons") {
        Some(Value::Array(a)) => a.iter().map(str_of).collect(),
        _ => Vec::new(),
    };
    // Python's now_local raises for NaN or a time out of range: the hook ends with no denial
    let since = mm_base::time::now_local_checked(Some(red_since)).ok()?;
    Some(format!(
        "E_GATE_RED machine RED ({}); fix: wait until it is not RED (at most {} min from {}), then retry; mm status",
        py::slice(&reasons.join("; "), None, Some(120)),
        py::fmt_g(s.num("launch_gate.max_minutes").ok()?),
        py::slice(&since, Some(11), None)
    ))
}

/// Python `float(v)` of a JSON value (a number, a bool or numeric text); None where Python raises.
pub fn float_of_value(v: &Value) -> Option<f64> {
    match v {
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Number(n) => mm_base::pyjson::number_to_f64(n).ok(),
        Value::String(s) => py::parse_float(s),
        _ => None,
    }
}

/// The adapter object the supervisor uses.
#[derive(Debug, Clone)]
pub struct Delivery {
    pub cfg: Map<String, Value>,
}

impl Delivery {
    pub fn new(cfg: &Map<String, Value>) -> Delivery {
        Delivery { cfg: cfg.clone() }
    }

    pub fn recipient(&self) -> Option<String> {
        recipient(&self.cfg)
    }

    pub fn usage_file(&self) -> Option<PathBuf> {
        cfg_text(&self.cfg, "usage_state").map(|f| PathBuf::from(paths::expand(&f, &[])))
    }

    pub fn usage(&self, now: f64, s: &Settings) -> Option<Usage> {
        read_usage(&self.usage_file()?, now, s)
    }

    /// `resources(usage, s, now)`: the usage services' records ([] without a usage file).
    pub fn resources(
        &self,
        usage: Option<&Usage>,
        s: &Settings,
        now: f64,
    ) -> Result<Vec<Value>, MmError> {
        let Some(f) = self.usage_file() else {
            return Ok(Vec::new());
        };
        let u = usage.map_or(Value::Null, Usage::to_value);
        usage_resources(&u, &resets_value(&usage_resets(&f)), now, s)
    }

    pub fn open_tool_call(&self, now: f64) -> Option<(Value, f64)> {
        let sid = self.recipient().filter(|x| !x.is_empty())?;
        let d = cfg_text(&self.cfg, "transcripts_dir")?;
        let ignore: Vec<String> = match self.cfg.get("ignore_wait_tools") {
            Some(Value::Array(a)) => a.iter().map(str_of).collect(),
            _ => IGNORE_WAIT_TOOLS.iter().map(|x| (*x).to_string()).collect(),
        };
        let path = PathBuf::from(paths::join(
            &paths::expand(&d, &[]),
            &format!("{sid}.jsonl"),
        ));
        oldest_open_tool_call(&path, &ignore, 512 << 10, now)
    }

    pub fn jobs(&self) -> Vec<(i64, String)> {
        let base = cfg_text(&self.cfg, "jobs_base").map(|b| paths::expand(&b, &[]));
        jobs(&self.cfg, base.as_deref())
    }

    pub fn cache_5m(&self, now: f64) -> Option<Value> {
        let d = cfg_text(&self.cfg, "transcripts_dir")?;
        cache_5m(Path::new(&paths::expand(&d, &[])), now, 3600.0)
    }

    pub fn banner(
        &self,
        runner: &dyn mm_read::Runner,
        plat: &dyn mm_plat::Plat,
        text_: &str,
        enabled: bool,
    ) -> bool {
        banner(runner, plat, text_, enabled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_names() {
        assert_eq!(
            model_name(Some(&json!("Claude-Opus-5-5[1m]"))),
            "claude-opus-5-5"
        );
        assert_eq!(
            model_name(Some(&json!("claude-opus-5-5-20261001"))),
            "claude-opus-5-5"
        );
        assert_eq!(model_name(None), "");
    }

    #[test]
    fn int_truncates() {
        assert_eq!(int_of(&json!(5.9)), json!(5));
        assert_eq!(int_of(&json!(-5.9)), json!(-5));
        assert_eq!(int_of(&json!(-0.5)), json!(0));
        assert_eq!(int_of(&json!(7)), json!(7));
    }

    #[test]
    fn sessions() {
        assert_eq!(safe_session(Some("ab/c-1")), "ab_c-1");
        assert_eq!(safe_session(None), "unknown");
    }
}
