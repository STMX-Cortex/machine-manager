// SPDX-License-Identifier: Apache-2.0
//! The agent verbs of bin/mm: status, alerts, explain, ack, resources, settings show.

use mm_alerts::{AlertStore, LINE_MAX, alert_line, display_id, find_alert, shown_alert};
use mm_base::{MmError, Settings, paths, py, text};
use serde_json::{Map, Value, json};

use crate::cli::{
    Args, emit, err, jq, kv, kv_map, obj_or_empty, peek_settings, read_data_json,
    read_data_json_checked, say, settings, sub_obj, value_float,
};
use crate::compat;

type Obj = Map<String, Value>;

/// The active alerts and the acks of alerts-state.json (`(read_json(...) or {}).get(...) or {}`).
fn alert_state() -> Result<(Obj, Obj), MmError> {
    let stt = obj_or_empty(read_data_json_checked(&["alerts-state.json"])?);
    Ok((sub_obj(&stt, "active"), sub_obj(&stt, "acks")))
}

fn level_of(a: &Map<String, Value>) -> i64 {
    a.get("level")
        .and_then(Value::as_str)
        .map_or(0, mm_base::level_or_zero)
}

fn key_of(a: &Map<String, Value>) -> String {
    a.get("key")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn records(active: &Map<String, Value>) -> Vec<Map<String, Value>> {
    active
        .values()
        .filter_map(Value::as_object)
        .cloned()
        .collect()
}

/// `other.heartbeat_max_age_s`, read without writing a file; 90 when the settings cannot be read.
fn stale_after_s() -> f64 {
    let Ok(mut st) = mm_base::settings::SettingsFile::new(None, None) else {
        return 90.0;
    };
    st.peek()
        .and_then(|s| s.get("other.heartbeat_max_age_s"))
        .and_then(value_float)
        .unwrap_or(90.0)
}

/// `time.localtime(t)`'s argument from an alert's `first` (R5 B10): None (missing or null) is now; a number or a bool
/// its value; anything else an error, as Python's TypeError (never "now").
fn first_time(v: Option<&Value>) -> Result<Option<f64>, MmError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(if *b { 1.0 } else { 0.0 })),
        Some(Value::Number(n)) => mm_base::pyjson::number_to_f64(n).map(Some).map_err(|_| {
            MmError::new(
                "E_TIME",
                "timestamp out of range for platform time_t",
                "correct the alert's first time in alerts-state.json",
            )
        }),
        Some(_) => Err(MmError::new(
            "E_VALUE",
            "the alert's first time is not a number",
            "correct alerts-state.json",
        )),
    }
}

/// `mmcore.control_broken()` + the pause record's problem (`mmrecover.paused_problem(read_paused())`): the files
/// that cannot be used, each with its problem; empty when all can be used.
pub fn broken_problems() -> Result<Vec<String>, MmError> {
    let mut out = mm_base::settings::control_broken()?;
    let paused = mm_jobs::recover::read_paused();
    match mm_jobs::recover::paused_problem(&paused) {
        Some(p) => out.push(p.to_string()),
        None => {
            paused.map_err(crate::install::job_err)?;
        }
    }
    Ok(out)
}

/// `bin/mm hygiene_status(profile)`: the status line's hygiene words (stale_worktrees, stale_gb, cache_bloat) from
/// the last cleanup-list pass (deletes-last.json), or None when the profile has no stale or caches rule (then
/// `mm status` is as before). Values are None when no pass has given the hygiene part yet.
pub fn hygiene_status(profile: Option<&Obj>) -> Result<Option<Obj>, MmError> {
    if !profile.is_some_and(mm_base::hygiene::has_hygiene) {
        return Ok(None);
    }
    let d = read_data_json(&["state", "deletes-last.json"])?;
    let hy = match d.as_ref().and_then(|d| d.get("list")) {
        Some(Value::Object(l)) => l.get("hygiene"),
        _ => None,
    };
    let mut out = Obj::new();
    let Some(Value::Object(hy)) = hy else {
        for k in ["stale_worktrees", "stale_gb", "cache_bloat"] {
            out.insert(k.into(), Value::Null);
        }
        return Ok(Some(out));
    };
    let stale: Vec<&Vec<Value>> = match hy.get("stale") {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_array)
            .filter(|x| x.len() == 3)
            .collect(),
        _ => Vec::new(),
    };
    let mut gb = 0.0;
    for x in &stale {
        if let Some(Value::Number(n)) = x.get(1) {
            gb += mm_base::pyjson::number_to_f64(n)?;
        }
    }
    let bloat = match hy.get("bloat") {
        Some(Value::Array(a)) => a.len(),
        Some(Value::Object(m)) => m.len(),
        Some(Value::String(t)) => t.chars().count(),
        _ => 0,
    };
    out.insert("stale_worktrees".into(), json!(stale.len()));
    out.insert(
        "stale_gb".into(),
        mm_base::pyjson::float_value(py::round(gb, 1))?,
    );
    out.insert("cache_bloat".into(), json!(bloat));
    Ok(Some(out))
}

/// `mm status` without a profile (no hygiene line).
pub fn status(as_json: bool) -> Result<i32, MmError> {
    status_for(as_json, None)
}

/// `mm status` (bin/mm `cmd_status(args, as_json, profile)`): with a stale or caches rule in the profile, one more
/// line `hygiene stale_worktrees=N stale_gb=X cache_bloat=M` after the usual (at most 5) lines, never cut off.
pub fn status_for(as_json: bool, profile: Option<&Obj>) -> Result<i32, MmError> {
    let now = mm_base::time::now();
    let st = read_data_json_checked(&["status.json"])?;
    let (act, _acks) = alert_state()?;
    let mut top = records(&act);
    top.sort_by(|a, b| {
        let la = a.get("last").and_then(value_float).unwrap_or(0.0);
        let lb = b.get("last").and_then(value_float).unwrap_or(0.0);
        level_of(b)
            .cmp(&level_of(a))
            .then(lb.partial_cmp(&la).unwrap_or(std::cmp::Ordering::Equal))
            .then(key_of(a).cmp(&key_of(b)))
    });
    // fail closed: a control file or the pause record that cannot be used is shown with its problem (only then)
    let broken = broken_problems()?;
    let broken_line: Vec<String> = if broken.is_empty() {
        Vec::new()
    } else {
        let shown = text::clean(&broken.join("; "), "");
        vec![format!("broken={}", jq(py::slice(&shown, None, Some(200))))]
    };
    let Some(Value::Object(st)) = st else {
        let mut o = json!({"state": "UNKNOWN", "error": "E_NO_STATUS"});
        if !broken.is_empty()
            && let Value::Object(m) = &mut o
        {
            m.insert("broken".into(), json!(broken));
        }
        let mut lines = vec![format!(
            "E_NO_STATUS no status.json in {}; fix: mm start (or mm install)",
            paths::data_dir()?.to_string_lossy()
        )];
        lines.extend(broken_line);
        emit(as_json, &o, &lines);
        return Ok(3);
    };
    let t = match st.get("time") {
        None => 0.0,
        Some(v) => value_float(v).ok_or_else(|| {
            MmError::new("E_STATUS", "status.json time is not a number", "mm restart")
        })?,
    };
    let age = now - t;
    let stale = age > stale_after_s();
    let r = match st.get("readings") {
        Some(Value::Object(m)) if !m.is_empty() => m.clone(),
        _ => Map::new(),
    };
    let count = |lv: &str| {
        act.values()
            .filter(|a| a.get("level").and_then(Value::as_str) == Some(lv))
            .count()
    };
    let counts = [
        ("ACTION", count("ACTION")),
        ("ATTENTION", count("ATTENTION")),
        ("INFO", count("INFO")),
    ];
    let top_ids: Vec<String> = top.iter().take(3).map(display_id).collect();
    let mut obj = st.clone();
    obj.insert("status_age_s".into(), crate::cli::round_int_value(age)?);
    obj.insert("stale".into(), json!(stale));
    let mut cm = Map::new();
    for (k, n) in counts {
        cm.insert(k.into(), json!(n));
    }
    obj.insert("active".into(), Value::Object(cm));
    obj.insert("top".into(), json!(top_ids));
    // bool(off_state()): an off.json that cannot be used is the switch ON
    obj.insert(
        "off".into(),
        json!(
            mm_base::settings::control_state("off.json", "off")?
                .record
                .is_some()
        ),
    );
    if !broken.is_empty() {
        // only when a file cannot be used: the usual output stays as before
        obj.insert("broken".into(), json!(broken));
    }
    let g = |k: &str| st.get(k).cloned().unwrap_or(Value::Null);
    let rg = |k: &str| r.get(k).cloned().unwrap_or(Value::Null);
    let mut lines = vec![
        kv(&[
            ("state", if stale { json!("UNKNOWN") } else { g("state") }),
            ("mode", g("mode")),
            ("slots", g("slots")),
            ("would", g("slots_would")),
            ("busy", g("busy")),
            ("waiting", g("waiting")),
            ("machine", g("machine_id")),
        ]),
        kv(&[
            ("free_pct", rg("free_pct")),
            ("swap_mb", rg("swap_used_mb")),
            ("comp_mb", rg("comp_mb")),
            ("pressure", rg("pressure")),
            ("load5", rg("load5")),
            ("sys_pct", rg("sys_pct")),
            ("disk_gb", g("disk_gb")),
        ]),
        kv(&[
            ("action", json!(counts[0].1)),
            ("attention", json!(counts[1].1)),
            ("info", json!(counts[2].1)),
            (
                "top",
                json!(if top_ids.is_empty() {
                    "none".to_string()
                } else {
                    top_ids.join(",")
                }),
            ),
        ]),
    ];
    let has_broken = !broken_line.is_empty();
    lines.extend(broken_line);
    let reasons = st.get("reasons").filter(|v| py::truthy(v));
    let state = st.get("state").and_then(Value::as_str);
    if let Some(Value::Array(rs)) = reasons
        && matches!(state, Some("RED" | "AMBER" | "STEADY"))
        && !(has_broken && stale)
    {
        let joined = rs.iter().map(py::str_of).collect::<Vec<_>>().join("; ");
        let cut = py::slice(&joined, None, Some(160));
        lines.push(format!("why={}", jq(&text::clean(cut, ""))));
    }
    if stale {
        lines.push(format!(
            "E_STALE status.json {} s old; fix: mm start; launch gate open",
            py::fmt_f(age, 0)
        ));
    }
    lines.truncate(5);
    if let Some(hy) = hygiene_status(profile)? {
        // only with a stale or caches rule: the usual output stays as before; never cut off
        lines.push(format!("hygiene {}", kv_map(&hy, false)));
        obj.insert("hygiene".into(), Value::Object(hy));
    }
    emit(as_json, &text::clean_obj(&Value::Object(obj)), &lines);
    Ok(if stale { 3 } else { 0 })
}

/// The active alerts by level (highest first), then key; and the acks.
fn alert_recs() -> Result<(Vec<Obj>, Obj), MmError> {
    let (act, acks) = alert_state()?;
    let mut recs = records(&act);
    recs.sort_by(|a, b| {
        level_of(b)
            .cmp(&level_of(a))
            .then(key_of(a).cmp(&key_of(b)))
    });
    Ok((recs, acks))
}

/// `mm alerts`.
pub fn alerts(as_json: bool) -> Result<i32, MmError> {
    let (recs, acks) = alert_recs()?;
    let mut lines = Vec::new();
    let mut shown = Vec::new();
    for a in &recs {
        let acked = acks.contains_key(&key_of(a));
        let mut r = a.clone();
        let t = match a.get("text") {
            Some(v) if py::truthy(v) => py::str_of(v),
            _ => String::new(),
        };
        r.insert(
            "text".into(),
            json!(format!("{t}{}", if acked { " (acked)" } else { "" })),
        );
        lines.push(alert_line(&r, LINE_MAX));
        let mut s = shown_alert(a);
        s.insert("acked".into(), json!(acked));
        shown.push(Value::Object(s));
    }
    if lines.is_empty() {
        lines.push("alerts=none".into());
    }
    emit(as_json, &json!({"alerts": shown}), &lines);
    Ok(if recs.is_empty() { 1 } else { 0 })
}

/// A static `mm explain` entry for an alert name that is not active: what it means and what to check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaticExplain {
    pub key: &'static str,
    pub level: &'static str,
    pub text: &'static str,
    pub check: &'static str,
}

/// The static `mm explain` entries (Rust-only alerts; an active alert is shown from alerts-state.json as before).
pub const STATIC_EXPLAIN: &[StaticExplain] = &[StaticExplain {
    key: "USER_YIELD",
    level: "ATTENTION",
    text: "user_yield could not find out if a person uses the machine (probe loginctl on Linux, ioreg on macOS, \
           procs for yield_procs, manual_flags for manual_flags) in 3 probe runs in a row. The state is UNKNOWN \
           and the slot cap stays at the USER_ACTIVE cap until a probe run works again. More than 64 sessions \
           (for example SSH or tmux sessions) also give UNKNOWN.",
    check: "mm status; mm settings show user_yield; loginctl must be at /usr/bin/loginctl, /bin/loginctl or \
            /run/current-system/sw/bin/loginctl (macOS: /usr/sbin/ioreg) and must end in \
            user_yield.probe_timeout_s; procs: the process list (ps) must work; manual_flags: mm must be able to \
            look up each path (search permission on its folders; a missing file is fine); to stop the feature, set user_yield.enabled = false",
}];

/// The static entry for `ident` (an exact alert name), or None.
pub fn static_explain(ident: &str) -> Option<&'static StaticExplain> {
    STATIC_EXPLAIN.iter().find(|e| e.key == ident)
}

/// `mm explain NAME` for a static entry: `id=NAME level=LEVEL active=no`, `text="..."`, `check="..."`; exit 0.
fn explain_static(e: &StaticExplain, as_json: bool) -> i32 {
    let lines = vec![
        kv(&[
            ("id", json!(e.key)),
            ("level", json!(e.level)),
            ("active", json!("no")),
        ]),
        format!("text={}", mm_base::pyjson::dumps_default(&json!(e.text))),
        format!("check={}", mm_base::pyjson::dumps_default(&json!(e.check))),
    ];
    let obj = json!({"id": e.key, "key": e.key, "level": e.level, "active": false, "text": e.text,
        "check": e.check});
    emit(as_json, &obj, &lines);
    0
}

/// `mm explain ID`.
pub fn explain(args: &Args, as_json: bool, profile: &Map<String, Value>) -> Result<i32, MmError> {
    let Some(ident) = args.first() else {
        return Ok(err(
            "E_USAGE",
            "explain needs an alert id",
            "mm alerts, then mm explain ID",
        ));
    };
    let (act, acks) = alert_state()?;
    let Some(a) = find_alert(&act, ident) else {
        if let Some(entry) = static_explain(ident) {
            return Ok(explain_static(entry, as_json));
        }
        say(&kv(&[
            ("alert", json!("none")),
            ("id", json!(text::clean(ident, ""))),
        ]));
        return Ok(1);
    };
    let key = key_of(a);
    let idx = obj_or_empty(read_data_json(&["state", "evidence-index.json"])?);
    let mut ev: Option<String> = None;
    for v in idx.values() {
        if v.get("key").and_then(Value::as_str) == Some(key.as_str())
            && let Some(slot) = v.get("slot")
        {
            let p = paths::path(&["evidence", &py::str_of(slot)])?;
            ev = Some(p.to_string_lossy().into_owned());
            break;
        }
    }
    let inv = sub_obj(profile, "delivery")
        .get("investigator")
        .cloned()
        .unwrap_or(Value::Null);
    let shown = shown_alert(a);
    let cmd = shown.get("command").cloned().unwrap_or(Value::Null);
    let withheld = shown
        .get("command_withheld")
        .is_some_and(|v| v == &json!(true));
    let text_v = match shown.get("text") {
        Some(v) if py::truthy(v) => v.clone(),
        _ => json!(""),
    };
    let since = mm_base::time::now_local_checked(first_time(a.get("first"))?)?;
    let acked = acks.contains_key(&key);
    let get = |m: &Map<String, Value>, k: &str| m.get(k).cloned().unwrap_or(Value::Null);
    let ev_v = ev.clone().map_or(Value::Null, Value::String);
    let mut obj = Map::new();
    obj.insert("id".into(), get(&shown, "id"));
    obj.insert("key".into(), get(&shown, "key"));
    obj.insert("level".into(), get(&shown, "level"));
    obj.insert("text".into(), text_v.clone());
    obj.insert("command".into(), cmd.clone());
    obj.insert("command_withheld".into(), json!(withheld));
    obj.insert("since".into(), json!(since));
    obj.insert("count".into(), get(a, "count"));
    obj.insert("acked".into(), json!(acked));
    obj.insert("evidence".into(), ev_v.clone());
    obj.insert(
        "investigator".into(),
        if ev.is_some() {
            inv.clone()
        } else {
            Value::Null
        },
    );
    let mut lines = vec![
        kv(&[
            ("id", get(&obj, "id")),
            ("level", get(&obj, "level")),
            ("since", json!(since)),
            ("count", get(a, "count")),
            ("acked", json!(acked)),
        ]),
        format!("text={}", mm_base::pyjson::dumps_default(&text_v)),
    ];
    if withheld {
        let reason = if a.get("command").and_then(Value::as_str) == Some(text::WITHHELD_COMMAND) {
            "agent_value"
        } else {
            "control_characters"
        };
        lines.push(kv(&[
            ("command", json!("withheld")),
            ("reason", json!(reason)),
        ]));
    } else if py::truthy(&cmd) {
        lines.push(format!("command={}", mm_base::pyjson::dumps_default(&cmd)));
    }
    if ev.is_some() {
        lines.push(kv(&[("evidence", ev_v), ("investigator", inv)]));
    }
    emit(as_json, &Value::Object(obj), &lines);
    Ok(0)
}

/// `mm ack ID`.
pub fn ack(args: &Args) -> Result<i32, MmError> {
    let Some(ident) = args.first() else {
        return Ok(err(
            "E_USAGE",
            "ack needs an alert id",
            "mm alerts, then mm ack ID",
        ));
    };
    let (act, _) = alert_state()?;
    let Some(a) = find_alert(&act, ident) else {
        say(&kv(&[
            ("acked", json!("no")),
            ("id", json!(text::clean(ident, ""))),
            ("reason", json!("not_active")),
        ]));
        return Ok(1);
    };
    let s = settings(true)?;
    // Python: AlertStore(settings()) without a profile: its machine id is the host name
    let mut store = AlertStore::new(s, &paths::data_dir()?, mm_base::profile::machine_id(None));
    store.ack(&key_of(a))?;
    say(&kv(&[
        ("acked", json!("yes")),
        ("id", json!(display_id(a))),
    ]));
    Ok(0)
}

/// Python's `RESOURCE_JSON_DEPTH_MAX`: a resource file nested deeper counts as no file.
const RESOURCE_JSON_DEPTH_MAX: usize = 128;

fn depth_ok(v: &Value, depth: usize) -> bool {
    let kids: Box<dyn Iterator<Item = &Value>> = match v {
        Value::Array(a) => Box::new(a.iter()),
        Value::Object(m) => Box::new(m.values()),
        _ => return true,
    };
    if depth >= RESOURCE_JSON_DEPTH_MAX {
        return false;
    }
    let next = depth.saturating_add(1);
    for k in kids {
        if !depth_ok(k, next) {
            return false;
        }
    }
    true
}

fn load_limited(name: &str) -> Result<Option<Value>, MmError> {
    Ok(read_data_json(&[name])?.filter(|d| depth_ok(d, 0)))
}

/// `mm resources`: one row per resource record, from files only.
pub fn resources(args: &Args, as_json: bool, profile: &Map<String, Value>) -> Result<i32, MmError> {
    if !args.is_empty() {
        return Ok(err(
            "E_USAGE",
            &format!("unknown words: {}", args.quoted_words()),
            "mm help",
        ));
    }
    let s = peek_settings();
    let now = mm_base::time::now();
    let st = match load_limited("status.json")? {
        Some(v @ Value::Object(_)) => v,
        _ => Value::Null,
    };
    let mid = json!(mm_base::profile::machine_id(Some(profile)));
    let mut recs = vec![Value::Object(mm_decide::machine_resource(
        &st, &mid, now, &s,
    )?)];
    if let Some(Value::Object(doc)) = load_limited("resources.json")?
        && doc.get("kind").and_then(Value::as_str) == Some("resources")
    {
        let v = doc.get("schema_version").cloned().unwrap_or(Value::Null);
        let t = doc.get("time").cloned().unwrap_or(Value::Null);
        let is_one = matches!(&v, Value::Number(n) if !n.is_f64() && n.as_i64() == Some(1));
        if is_one {
            recs.extend(mm_decide::cap_records(
                doc.get("resources").unwrap_or(&Value::Null),
                &t,
            ));
        } else {
            let t_ok = matches!(t, Value::Number(_));
            recs.push(json!({"resource": "file", "id": "resources.json", "location": null,
                "time": if t_ok { t } else { Value::Null },
                "read_time": null, "stale_after_s": null, "state": "UNKNOWN",
                "why": format!("schema_version {} not known", py::slice(&py::str_of(&v), None, Some(20)))}));
        }
    }
    let remotes = mm_export::fleet::resources(profile, &paths::data_dir()?, now, &s)?;
    if !remotes.is_empty() {
        recs.extend(remotes);
        recs = mm_decide::cap_records(&Value::Array(recs), &json!(now));
    }
    let mut rows = Vec::new();
    for r in &recs {
        let row = mm_decide::resource_row(r, now, &s)?;
        rows.push(text::clean_obj(&text::mask_obj(&Value::Object(row))));
    }
    let mut lines: Vec<String> = rows
        .iter()
        .map(|r| r.as_object().map(|m| kv_map(m, true)).unwrap_or_default())
        .collect();
    let mut out = json!({"resources": rows});
    // [capacity] (U2, contract 2.5): disabled = no key and no line (the output stays as it was)
    match capacity_copy(&st, now, &s) {
        Some(Ok(cap)) => {
            lines.extend(mm_decide::capacity_line(&cap));
            if let Value::Object(o) = &mut out {
                o.insert("capacity".into(), cap);
            }
        }
        Some(Err(why)) => lines.push(format!("capacity unknown: {why}")),
        None => {}
    }
    // [transport] (U3, contract 3.4): disabled = no key and no line; one line per peer
    match transport_copy(&st, now, &s) {
        Some(Ok(tr)) => {
            lines.extend(mm_decide::transport_lines(&tr, &local_time));
            if let Value::Object(o) = &mut out {
                o.insert("transport".into(), tr);
            }
        }
        Some(Err(why)) => lines.push(format!("transport unknown: {why}")),
        None => {}
    }
    emit(as_json, &out, &lines);
    Ok(if mm_decide::status_fresh(&st, now, &s)? {
        0
    } else {
        3
    })
}

/// `[capacity]` (contract 2.5): None when `capacity.enabled` is false; else the status.json `capacity` object when
/// the status is fresh and the object passes the strict capacity schema, or why it is not copied.
fn capacity_copy(st: &Value, now: f64, s: &Settings) -> Option<Result<Value, &'static str>> {
    if !s.bool("capacity.enabled").unwrap_or(false) {
        return None;
    }
    if !mm_decide::status_fresh(st, now, s).unwrap_or(false) {
        return Some(Err("status.json is not fresh"));
    }
    let Some(cap) = st.get("capacity") else {
        return Some(Err("status.json has no capacity"));
    };
    // pool records share the status schema and its free `capacity` object; the machine block has its own schema
    let Ok(schema) = mm_alerts::schema::load("capacity") else {
        return Some(Err("the capacity schema cannot be read"));
    };
    match mm_alerts::schema::validate_strict(cap, &schema) {
        Ok(problems) if problems.is_empty() => Some(Ok(cap.clone())),
        _ => Some(Err("the capacity in status.json does not pass the schema")),
    }
}

/// `[transport]` (contract 3.4): None when `transport.enabled` is false; else the status.json `transport` object
/// when the status is fresh and the object passes the strict transport schema, or why it is not copied.
fn transport_copy(st: &Value, now: f64, s: &Settings) -> Option<Result<Value, &'static str>> {
    if !s.bool("transport.enabled").unwrap_or(false) {
        return None;
    }
    if !mm_decide::status_fresh(st, now, s).unwrap_or(false) {
        return Some(Err("status.json is not fresh"));
    }
    let Some(tr) = st.get("transport") else {
        return Some(Err("status.json has no transport"));
    };
    let Ok(schema) = mm_alerts::schema::load("transport") else {
        return Some(Err("the transport schema cannot be read"));
    };
    match mm_alerts::schema::validate_strict(tr, &schema) {
        Ok(problems) if problems.is_empty() => Some(Ok(tr.clone())),
        _ => Some(Err("the transport in status.json does not pass the schema")),
    }
}

/// A time in the plain lines: `%Y-%m-%d %H:%M:%S` local time, or the number when it cannot be shown so.
fn local_time(t: f64) -> String {
    mm_base::time::now_local_checked(Some(t)).unwrap_or_else(|_| py::float_repr(t))
}

/// `setting_value(key, v)`: a string masked and cleaned; heartbeat.url as `<scheme>://<host>/...` only.
fn setting_value(key: &str, v: &Value) -> Value {
    let Value::String(sv) = v else {
        return v.clone();
    };
    let mut t = sv.clone();
    if key == "heartbeat.url" && !t.is_empty() {
        t = compat::url_scheme_host(&t);
    }
    Value::String(text::mask(&text::clean(&t, "")))
}

/// `setting_word(key, v)`: one plain word: a bool as its TOML word, a string setting always JSON-quoted, a number
/// exact as kv gives it.
fn setting_word(key: &str, v: &Value) -> String {
    let v = setting_value(key, v);
    let t = match &v {
        Value::Bool(b) => return if *b { "true" } else { "false" }.to_string(),
        Value::Number(n) if n.is_f64() => crate::cli::kv_text(&v, true),
        other => py::str_of(other),
    };
    let kind = mm_base::settings::schema_entry(key).map_or("str", |e| e.kind);
    if kind != "str" && text::is_bare(&t) {
        t
    } else {
        jq(&t)
    }
}

/// `mm settings show [KEY|SECTION]`.
pub fn settings_show(
    args: &Args,
    as_json: bool,
    profile: &Map<String, Value>,
) -> Result<i32, MmError> {
    if args.first() != Some("show") || args.len() > 2 {
        return Ok(err("E_USAGE", "settings show [KEY|SECTION]", "mm help"));
    }
    let defaults = mm_base::settings::defaults();
    let mut keys: Vec<String> = defaults.keys().cloned().collect();
    if let Some(want) = args.get(1) {
        keys.retain(|k| k == want || k.split('.').next() == Some(want));
        if keys.is_empty() {
            return Ok(err(
                "E_USAGE",
                &format!("no setting or section {}", text::quoted(want)),
                "mm settings show, or mm settings show SECTION",
            ));
        }
    }
    let mut st = mm_adapters::settings(profile)?;
    st.peek();
    let (values, in_force, msg) = match (&st.problem, &st.flat) {
        (None, Some(flat)) => (flat.clone(), "current", None),
        (Some(p), Some(flat)) => (
            flat.clone(),
            "last_good",
            Some(format!("settings invalid; the last good values stay: {p}")),
        ),
        (p, None) => (
            defaults.clone(),
            "none",
            Some(format!(
                "settings invalid and no last good values: the tool reads and controls nothing (shown: the defaults): {}",
                p.as_deref().unwrap_or("None")
            )),
        ),
    };
    let mut lines = Vec::new();
    if let Some(m) = &msg {
        let mut rec = Map::new();
        rec.insert("level".into(), json!("ACTION"));
        rec.insert("key".into(), json!("SETTINGS_BAD"));
        rec.insert("name".into(), json!("SETTINGS_BAD"));
        rec.insert("text".into(), json!(text::mask_keep_quotes(m)));
        rec.insert("command".into(), json!("mm check"));
        lines.push(alert_line(&rec, LINE_MAX));
    }
    let mut shown = Map::new();
    for k in &keys {
        let v = values.get(k).cloned().unwrap_or(Value::Null);
        let d = defaults.get(k).cloned().unwrap_or(Value::Null);
        let differs = !mm_decide::py_eq(&v, &d);
        lines.push(format!(
            "{k}={} default={} differs={}",
            setting_word(k, &v),
            setting_word(k, &d),
            if differs { "yes" } else { "no" }
        ));
        shown.insert(
            k.clone(),
            json!({"value": setting_value(k, &v), "default": setting_value(k, &d), "differs": differs}),
        );
    }
    let problem = st.problem.as_ref().map_or(Value::Null, |p| {
        json!(text::clean(&text::mask_keep_quotes(p), ""))
    });
    emit(
        as_json,
        &json!({"in_force": in_force, "problem": problem, "settings": shown}),
        &lines,
    );
    Ok(if in_force == "current" { 0 } else { 1 })
}

/// `mm place`'s request (bin/mm cmd_place), in its key order: kind, shards, wide, agents, crate, diff_base, race,
/// packages, sha, branch. Unknown words: E_USAGE (the words as given, not quoted, as bin/mm prints them).
pub fn place_request(args: &mut Args) -> Result<Result<Map<String, Value>, String>, MmError> {
    let mut req = Map::new();
    req.insert("kind".into(), json!(args.opt_or("--kind", "other")?));
    let int_or = |n: Option<crate::cli::PyInt>, d: i64| n.map_or(Ok(json!(d)), |n| n.value());
    let shards = int_or(args.opt_int_exact("--shards")?, 1)?;
    req.insert("shards".into(), shards);
    req.insert("wide".into(), json!(args.flag("--wide")));
    let agents = int_or(args.opt_int_exact("--agents")?, 0)?;
    req.insert("agents".into(), agents);
    for (k, name) in [("crate", "--crate"), ("diff_base", "--diff-base")] {
        req.insert(k.into(), args.opt(name)?.map_or(Value::Null, Value::String));
    }
    req.insert("race".into(), json!(args.flag("--race")));
    for (k, name) in [
        ("packages", "--packages"),
        ("sha", "--sha"),
        ("branch", "--branch"),
    ] {
        req.insert(k.into(), args.opt(name)?.map_or(Value::Null, Value::String));
    }
    if !args.is_empty() {
        return Ok(Err(format!("unknown words: {}", args.0.join(" "))));
    }
    Ok(Ok(req))
}
