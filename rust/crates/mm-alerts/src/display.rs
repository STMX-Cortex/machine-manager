// SPDX-License-Identifier: Apache-2.0
//! How alerts are shown (core/mmcore.py): LINE_MAX, shown_command, explain_hint, display_id, shown_alert,
//! find_alert, alert_line, collapse, read_pushed. An alert record is the JSON object of alerts.jsonl or
//! alerts-state.json (`Record`).

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::base::{self, WITHHELD_COMMAND, clean, has_controls, level_rank, quoted, shell_quote};
use crate::pyfmt::{self, get, or, truthy};

/// An alert record (a JSON object; Python's dict).
pub type Record = Map<String, Value>;

/// The longest alert line.
pub const LINE_MAX: usize = 200;

/// The tail of alerts.jsonl that read_pushed reads.
pub const READ_PUSHED_MAX_BYTES: u64 = 256 << 10;

fn len(s: &str) -> usize {
    s.chars().count()
}

/// mmcore.shown_command: an alert's command as outputs may show it; None when there is none, or when it is
/// withheld (WITHHELD_COMMAND, or a command that holds a BAD_CATEGORIES character, C-17).
pub fn shown_command(cmd: Option<&Value>) -> Option<String> {
    let cmd = or(cmd)?;
    let text = pyfmt::s(cmd);
    if text == WITHHELD_COMMAND || has_controls(&text) {
        return None;
    }
    Some(text)
}

/// mmcore.display_id: the rule name, plus the key's ':' part when the key has one (MEM with name MEM_RED ->
/// MEM_RED; QWAIT:x -> QWAIT:x), cleaned.
pub fn display_id(rec: &Record) -> String {
    let key = or(get(rec, "key")).map(pyfmt::s).unwrap_or_default();
    let name = or(get(rec, "name"))
        .or_else(|| or(get(rec, "key")))
        .map_or_else(|| "?".to_string(), pyfmt::s);
    match key.find(':') {
        Some(i) => clean(&format!("{name}{}", key.get(i..).unwrap_or(""))),
        None => clean(&name),
    }
}

/// mmcore.explain_hint: `mm explain ID`, shell-safe (C-20 (4)).
pub fn explain_hint(rec: &Record) -> String {
    format!("mm explain {}", shell_quote(&display_id(rec)))
}

/// mmcore.shown_alert: an alert record as JSON outputs give it: every string cleaned, the command as
/// shown_command gives it (with command_withheld), and the id.
pub fn shown_alert(rec: &Record) -> Record {
    let mut out = match base::clean_obj(&Value::Object(rec.clone())) {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    let cmd = shown_command(rec.get("command"));
    let withheld = rec.get("command").is_some_and(truthy) && cmd.is_none();
    out.insert("id".into(), Value::String(display_id(rec)));
    out.insert("command".into(), cmd.map_or(Value::Null, Value::String));
    out.insert("command_withheld".into(), Value::Bool(withheld));
    out
}

/// mmcore.find_alert: the active alert entry for a key or display id (None when none or ambiguous).
pub fn find_alert<'a>(active: &'a Map<String, Value>, ident: &str) -> Option<&'a Record> {
    if let Some(v) = active.get(ident) {
        return v.as_object();
    }
    let entries: Vec<&Record> = active.values().filter_map(Value::as_object).collect();
    let mut hits: Vec<&Record> = entries
        .iter()
        .copied()
        .filter(|a| display_id(a) == ident)
        .collect();
    if hits.is_empty() {
        hits = entries
            .iter()
            .copied()
            .filter(|a| a.get("name").and_then(Value::as_str) == Some(ident))
            .collect();
    }
    if hits.len() == 1 {
        hits.first().copied()
    } else {
        None
    }
}

/// mmcore.alert_line: one alert as one line of at most max_len characters: `LEVEL KEY what/why | do: command`.
/// The command is never cut: a command too long for the line becomes `mm explain KEY`.
pub fn alert_line(rec: &Record, max_len: usize) -> String {
    let mut level = clean(&or(get(rec, "level")).map_or_else(|| "INFO".to_string(), pyfmt::s));
    let key = display_id(rec);
    let cleared = rec.get("why").and_then(Value::as_str) == Some("cleared");
    if cleared {
        level = "CLEARED".into();
    }
    // `count > 1`, exactly (a count is an int the store's readers made)
    let more = rec
        .get("_count")
        .is_some_and(|v| pyfmt::num_cmp(v, &Value::from(1)) == Some(std::cmp::Ordering::Greater));
    let count_txt = if more {
        format!(
            " x{}",
            rec.get("_count")
                .and_then(|v| pyfmt::d(v).ok())
                .unwrap_or_default()
        )
    } else {
        String::new()
    };
    let head = format!("{level} {}{count_txt} ", quoted(&key));
    let cmd = if cleared { None } else { rec.get("command") };
    let mut tail = String::new();
    if cmd.is_some_and(truthy) {
        let shown = shown_command(cmd);
        tail = format!(" | do: {}", shown.clone().unwrap_or_default());
        if shown.is_none()
            || len(&tail) > max_len / 2
            || len(&head).saturating_add(len(&tail)).saturating_add(40) > max_len
        {
            tail = format!(" | do: {}", explain_hint(rec));
        }
    }
    let raw = or(get(rec, "text")).map(pyfmt::s).unwrap_or_default();
    let mut text = clean(&mm_base::py::split_ws(&raw).join(" "));
    let room = i64::try_from(max_len)
        .unwrap_or(i64::MAX)
        .saturating_sub(i64::try_from(len(&head)).unwrap_or(i64::MAX))
        .saturating_sub(i64::try_from(len(&tail)).unwrap_or(i64::MAX));
    if i64::try_from(len(&text)).unwrap_or(i64::MAX) > room {
        let keep = usize::try_from(room.saturating_sub(3).max(0)).unwrap_or(0);
        let cut: String = text.chars().take(keep).collect();
        text = format!("{}...", mm_base::py::rstrip(&cut, None));
    }
    format!("{head}{text}{tail}")
        .chars()
        .take(max_len)
        .collect()
}

/// The dict key of an alert's key value (Python hashing: numbers by exact value; an unhashable value, which
/// Python refuses, by its repr).
fn key_of(v: Option<&Value>) -> String {
    match v {
        None => "none".into(),
        Some(x) => pyfmt::hash_key(x).unwrap_or_else(|_| format!("r{}", pyfmt::repr(x))),
    }
}

/// mmcore.collapse: repeats of one key collapse into its newest record, with _count; order: level (highest
/// first), then newest. A cleared record and an active one of the same key stay apart.
pub fn collapse(recs: &[Record]) -> Vec<Record> {
    let mut by: IndexMap<(String, bool), Record> = IndexMap::new();
    for r in recs {
        let cleared = r.get("why").and_then(Value::as_str) == Some("cleared");
        let k = (key_of(r.get("key")), cleared);
        // prev.get("_count", 1) + 1: the count is this function's own int, exact
        let count = match by.get(&k).and_then(|prev| prev.get("_count")) {
            Some(Value::Number(n)) if mm_base::pyjson::is_int(n) => {
                pyfmt::int_add1(n).unwrap_or(Value::from(2))
            }
            Some(_) => Value::from(2),
            None => Value::from(1),
        };
        let mut r = r.clone();
        r.insert("_count".into(), count);
        by.insert(k, r);
    }
    let mut out: Vec<Record> = by.into_values().collect();
    let rank = |r: &Record| -> i64 {
        if r.get("why").and_then(Value::as_str) == Some("cleared") {
            0
        } else {
            r.get("level")
                .and_then(Value::as_str)
                .and_then(|l| level_rank(l).ok())
                .map_or(0, |x| x.saturating_neg())
        }
    };
    // -(seq or 0), compared exactly: the newest (largest seq) first; a seq that is not a number counts as 0
    let zero = Value::from(0);
    let seq = |r: &Record| -> Value {
        match or(r.get("seq")) {
            Some(v @ (Value::Number(_) | Value::Bool(_))) => v.clone(),
            _ => zero.clone(),
        }
    };
    out.sort_by(|a, b| {
        rank(a)
            .cmp(&rank(b))
            .then_with(|| pyfmt::num_cmp(&seq(b), &seq(a)).unwrap_or(std::cmp::Ordering::Equal))
    });
    out
}

/// Python `isinstance(v, int)` (a bool is an int).
fn is_py_int(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Bool(_))) || v.is_some_and(mm_base::pyjson::value_is_int)
}

/// mmcore.read_pushed: pushed alert records with seq > after_seq, from the tail (max_bytes) of the log.
pub fn read_pushed(after_seq: i64, log_file: &Path, max_bytes: u64) -> Vec<Record> {
    read_pushed_after(&Value::from(after_seq), log_file, max_bytes)
}

/// read_pushed for a cursor of any size (an exact JSON int, as the hook's cursor file may hold one): every
/// record whose int `seq` is above it, compared exactly.
pub fn read_pushed_after(after_seq: &Value, log_file: &Path, max_bytes: u64) -> Vec<Record> {
    let Ok(mut f) = std::fs::File::open(log_file) else {
        return Vec::new();
    };
    let Ok(size) = f.seek(SeekFrom::End(0)) else {
        return Vec::new();
    };
    if f.seek(SeekFrom::Start(size.saturating_sub(max_bytes)))
        .is_err()
    {
        return Vec::new();
    }
    // at most max_bytes (Python reads to the end; a log that never ends, a device, must not hang the reader)
    let mut raw = Vec::new();
    if f.take(max_bytes).read_to_end(&mut raw).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&raw);
    let mut data = mm_base::py::splitlines(&text, false);
    if size > max_bytes && !data.is_empty() {
        data.remove(0);
    }
    let mut out = Vec::new();
    for line in data {
        let Some(Value::Object(r)) = base::loads(line) else {
            continue;
        };
        if is_py_int(r.get("seq"))
            && r.get("seq").and_then(|q| pyfmt::num_cmp(q, after_seq))
                == Some(std::cmp::Ordering::Greater)
        {
            out.push(r);
        }
    }
    out
}
