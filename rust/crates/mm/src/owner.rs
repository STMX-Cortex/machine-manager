// SPDX-License-Identifier: Apache-2.0
//! The owner verbs of bin/mm: off, on, slots, cleanup, event.

use mm_base::{MmError, fs, paths, py, pyjson, text};
use serde_json::{Map, Value, json};

use crate::cli::{Args, emit, err, kv, say, settings};

/// Python: os.remove under `except FileNotFoundError: pass`. Any other error stops the verb before it changes
/// anything else (Python: a traceback; here one E_WRITE line, exit 2; R5 B6).
pub fn remove_quiet(p: &std::path::Path) -> Result<(), MmError> {
    match std::fs::remove_file(p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(MmError::new(
            "E_WRITE",
            format!(
                "cannot remove {}",
                py::oserror_text(&e, Some(&p.to_string_lossy()))
            ),
            "check that the data folder is writable",
        )),
    }
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

fn write(p: &std::path::Path, text: &str) -> Result<(), MmError> {
    fs::write_atomic(p, text).map_err(|e| {
        MmError::new(
            "E_WRITE",
            format!("cannot write {}: {}", p.to_string_lossy(), e.kind()),
            "check that the data folder exists and is writable",
        )
    })
}

/// `mm off [--reason TEXT]` and `mm on`.
pub fn off_on(args: &mut Args, on: bool, profile: &Map<String, Value>) -> Result<i32, MmError> {
    let f = paths::path(&["off.json"])?;
    if on {
        // first: E_CLEAR (nothing changed, off.json kept) when its record cannot be written
        let was = mm_jobs::recover::clear_safe("mm on").map_err(crate::install::job_err)?;
        // unread: a broken off.json ends here too; never a recursive delete
        let failed = match std::fs::remove_file(&f) {
            Ok(()) => None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => Some(mm_jobs::error::os_class(&e)),
        };
        // the guard is checked again
        if mm_base::settings::control_state("off.json", "off")?
            .record
            .is_some()
        {
            return Ok(err(
                "E_CLEAR",
                &format!(
                    "off.json was not removed ({}); actions stay off{}",
                    failed.unwrap_or("it is back"),
                    if was.is_some() {
                        "; safe mode was cleared"
                    } else {
                        ""
                    }
                ),
                "remove it by hand (mm on never deletes a folder), then run mm on again",
            ));
        }
        say(&format!(
            "actions=on{}",
            if was.is_some() { " safe=cleared" } else { "" }
        ));
        return Ok(0);
    }
    let reason = args.opt_or("--reason", "mm off")?;
    let since = mm_base::time::now_local(None);
    let rec = mm_base::profile::stamp(
        &obj(json!({"off": true, "since": since, "reason": py::slice(&reason, None, Some(200))})),
        Some(profile),
        None,
    );
    write(&f, &pyjson::dumps_default(&Value::Object(rec)))?;
    say(&format!("actions=off since={}", since.replace(' ', "T")));
    Ok(0)
}

/// `mm slots pin N --minutes M [--reason TEXT]` and `mm slots unpin`.
pub fn slots(args: &mut Args, profile: &Map<String, Value>) -> Result<i32, MmError> {
    let s = settings(true)?;
    let f = paths::path(&["override.json"])?;
    if args.first() == Some("unpin") {
        remove_quiet(&f)?;
        say("pin=none");
        return Ok(0);
    }
    if args.first() != Some("pin") || args.len() < 2 {
        return Ok(err(
            "E_USAGE",
            "slots pin N --minutes M | slots unpin",
            "mm help",
        ));
    }
    let minutes = args.opt_float("--minutes", None)?;
    let reason = args.opt_or("--reason", "pinned by hand")?;
    // Python: int(args[1]); with no word left (`pin --minutes 5`) Python fails with an IndexError
    let Some(n) = args.get(1).and_then(crate::cli::PyInt::parse) else {
        return Ok(err(
            "E_USAGE",
            "slots pin needs a number",
            "mm slots pin 4 --minutes 60",
        ));
    };
    let Some(minutes) = minutes.filter(|m| (1.0..=1440.0).contains(m)) else {
        return Ok(err(
            "E_USAGE",
            "--minutes 1..1440 is required",
            &format!("mm slots pin {} --minutes 60", n.text()),
        ));
    };
    let (lo, hi) = (s.int("slots.floor")?, s.int("slots.ceiling")?);
    let Some(n) = n.as_i64().filter(|n| (lo..=hi).contains(n)) else {
        return Ok(err(
            "E_RANGE",
            &format!("slots {} outside {lo}..{hi}", n.text()),
            "choose a value in range",
        ));
    };
    let until = mm_base::time::now() + minutes * 60.0;
    let rec = mm_base::profile::stamp(
        &obj(json!({"slots": n, "until": until, "reason": py::slice(&reason, None, Some(200))})),
        Some(profile),
        None,
    );
    write(&f, &pyjson::dumps_default(&Value::Object(rec)))?;
    say(&format!(
        "pin={n} until={}",
        mm_base::time::now_local(Some(until)).replace(' ', "T")
    ));
    Ok(0)
}

/// `mm cleanup`: the delete candidates for a person, with exact commands (nothing is deleted).
pub fn cleanup(as_json: bool) -> Result<i32, MmError> {
    let Some(Value::Object(d)) = fs::read_json(&paths::path(&["state", "cleanup-list.json"])?)
    else {
        say("cleanup=none reason=no_list_yet");
        return Ok(1);
    };
    let raw: Vec<Value> = match d.get("items") {
        Some(Value::Array(a)) => a.clone(),
        _ => Vec::new(),
    };
    let mut items = Vec::new();
    for i in raw.iter().filter_map(Value::as_object) {
        let cmd = i.get("command").cloned().unwrap_or(Value::Null);
        let path = match i.get("path") {
            Some(v) if py::truthy(v) => py::str_of(v),
            _ => String::new(),
        };
        let withheld = py::truthy(&cmd)
            && (text::clean(&path, "") != path || text::has_controls(&py::str_of(&cmd)));
        let mut c = obj(text::clean_obj(&Value::Object(i.clone())));
        c.insert("command".into(), if withheld { Value::Null } else { cmd });
        c.insert("command_withheld".into(), json!(withheld));
        items.push(c);
    }
    let mut lines = Vec::new();
    for i in &items {
        let gb = match i.get("bytes") {
            None | Some(Value::Null) => Value::Null,
            Some(b) => json!(py::round(
                crate::cli::value_float(b).unwrap_or(f64::NAN) / 1e9,
                1
            )),
        };
        let g = |k: &str| i.get(k).cloned().unwrap_or(Value::Null);
        let mut line = kv(&[("rule", g("rule")), ("gb", gb), ("path", g("path"))]);
        let cmd = g("command");
        if py::truthy(&cmd) {
            line.push_str(&format!(" do={}", pyjson::dumps_default(&cmd)));
        } else if g("command_withheld") == json!(true) {
            line.push_str(" do=withheld");
        } else {
            let why = match i.get("why") {
                Some(v) if py::truthy(v) => v.clone(),
                _ => json!(""),
            };
            line.push_str(&format!(" keep={}", pyjson::dumps_default(&why)));
        }
        lines.push(line);
    }
    if lines.is_empty() {
        lines.push("cleanup=none".into());
    }
    let mut out = obj(text::clean_obj(&Value::Object(d.clone())));
    out.insert(
        "items".into(),
        Value::Array(items.iter().cloned().map(Value::Object).collect()),
    );
    emit(as_json, &Value::Object(out), &lines);
    Ok(if items.is_empty() { 1 } else { 0 })
}

/// `mm event timing-failure [--note TEXT]`.
pub fn event(args: &mut Args) -> Result<i32, MmError> {
    if args.first() != Some("timing-failure") {
        return Ok(err(
            "E_USAGE",
            "event timing-failure [--note TEXT]",
            "mm help",
        ));
    }
    let note = args.opt_or("--note", "")?;
    let shown = text::clean(&text::mask(&note), "");
    let rec = json!({"event": "timing-failure", "note": py::slice(&shown, None, Some(200)),
                     "time": mm_base::time::now_local(None)});
    let p = paths::path(&["state", "events.jsonl"])?;
    fs::append_line(&p, &pyjson::dumps_default(&rec), 1 << 20).map_err(|e| {
        MmError::new(
            "E_WRITE",
            format!("cannot write {}: {}", p.to_string_lossy(), e.kind()),
            "check that the data folder exists and is writable",
        )
    })?;
    say("event=timing-failure recorded=yes");
    Ok(0)
}
