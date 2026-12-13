// SPDX-License-Identifier: Apache-2.0
//! `mm notify ...` (NOTIFY.md) over mm-notify. Only send, test and run reach the network.

use mm_base::{MmError, paths};
use serde_json::{Map, Value, json};

use crate::cli::{Args, emit, err, kv, kv_map};

type Obj = Map<String, Value>;

fn done(as_json: bool, obj: &Obj, lines: &[String], rc: i32) -> i32 {
    emit(as_json, &Value::Object(obj.clone()), lines);
    rc
}

fn unknown(sub: &str, args: &Args) -> Result<(), MmError> {
    if args.is_empty() {
        return Ok(());
    }
    Err(MmError::new(
        "E_USAGE",
        format!("mm notify {sub} does not take {}", args.quoted_words()),
        "mm help",
    ))
}

/// `cmd_notify(args, as_json, profile)`.
pub fn cmd_notify(args: &mut Args, as_json: bool, profile: &Obj) -> Result<i32, MmError> {
    let sub = if args.is_empty() {
        None
    } else {
        Some(args.0.remove(0))
    };
    let Some(sub) = sub else {
        return Ok(usage());
    };
    match sub.as_str() {
        "send" => {
            let key_file = match args.opt("--key-file")? {
                Some(k) if !k.is_empty() => Some(k),
                _ => paths::env_var("MM_NOTIFY_KEY_FILE").filter(|k| !k.is_empty()),
            };
            let level = args.opt("--level")?;
            let title = args.opt("--title")?;
            let body = args.opt_or("--text", "")?;
            let mut tags = Vec::new();
            while args.0.iter().any(|a| a == "--tag") {
                if let Some(t) = args.opt("--tag")? {
                    tags.push(t);
                }
            }
            unknown(&sub, args)?;
            let (Some(level), Some(title)) = (level, title) else {
                return Ok(err(
                    "E_USAGE",
                    "notify send needs --level and --title",
                    "mm notify send --level normal --title \"...\"",
                ));
            };
            let rec = match mm_notify::send(
                profile,
                key_file.as_deref(),
                &level,
                &title,
                &body,
                &tags,
                None,
            ) {
                Ok(r) => r,
                Err(e) if e.code == "E_NOTIFY_LIMIT" || e.code == "E_NOTIFY_DUPLICATE" => {
                    crate::cli::say(&e.to_string());
                    return Ok(1);
                }
                Err(e) => return Err(e),
            };
            let ok = rec.get("notify").and_then(Value::as_str) == Some("delivered");
            Ok(done(
                as_json,
                &rec,
                &[kv_map(&rec, false)],
                if ok { 0 } else { 1 },
            ))
        }
        "grant" => {
            let name = match args.0.first() {
                Some(a) if !a.starts_with("--") => Some(args.0.remove(0)),
                _ => None,
            };
            let level = args.opt_or("--max-level", mm_notify::GRANT_DEFAULT_LEVEL)?;
            let per_hour = args.opt_int("--per-hour", mm_notify::GRANT_DEFAULT_PER_HOUR)?;
            unknown(&sub, args)?;
            let Some(name) = name else {
                return Ok(err(
                    "E_USAGE",
                    "notify grant needs a NAME",
                    "mm notify grant NAME [--max-level normal] [--per-hour 5]",
                ));
            };
            let rec = mm_notify::grant(&name, &level, per_hour, None)?;
            Ok(done(as_json, &rec, &[kv_map(&rec, false)], 0))
        }
        "revoke" => {
            let name = if args.is_empty() {
                None
            } else {
                Some(args.0.remove(0))
            };
            unknown(&sub, args)?;
            let Some(name) = name else {
                return Ok(err(
                    "E_USAGE",
                    "notify revoke needs a NAME",
                    "mm notify grants, then mm notify revoke NAME",
                ));
            };
            let had = mm_notify::revoke(&name)?;
            let mut rec = Obj::new();
            rec.insert("revoked".into(), json!(had));
            rec.insert("grant".into(), json!(name));
            let line = if had {
                kv_map(&rec, false)
            } else {
                let mut r = rec.clone();
                r.insert("reason".into(), json!("not_found"));
                kv_map(&r, false)
            };
            Ok(done(as_json, &rec, &[line], if had { 0 } else { 1 }))
        }
        "grants" => {
            unknown(&sub, args)?;
            let rows = mm_notify::list_grants()?;
            let mut lines: Vec<String> = rows.iter().map(|r| kv_map(r, false)).collect();
            if lines.is_empty() {
                lines.push("grants=none".into());
            }
            let mut obj = Obj::new();
            let rc = if rows.is_empty() { 1 } else { 0 };
            obj.insert(
                "grants".into(),
                Value::Array(rows.into_iter().map(Value::Object).collect()),
            );
            Ok(done(as_json, &obj, &lines, rc))
        }
        "test" => {
            let level = args.opt_or("--level", "normal")?;
            unknown(&sub, args)?;
            let rec = mm_notify::test(profile, &level)?;
            Ok(done(as_json, &rec, &[kv_map(&rec, false)], 0))
        }
        "status" => {
            unknown(&sub, args)?;
            let rec = mm_notify::status(profile)?;
            Ok(done(as_json, &rec, &[kv_map(&rec, false)], 0))
        }
        "run" => {
            unknown(&sub, args)?;
            let out = mm_notify::run(profile, None)?;
            let rec = out.record;
            let state = rec.get("notify").cloned().unwrap_or(Value::Null);
            let line = if matches!(state.as_str(), Some("off" | "busy")) {
                kv(&[("notify", state)])
            } else {
                kv_map(&rec, false)
            };
            Ok(done(as_json, &rec, &[line], out.rc))
        }
        _ => Ok(usage()),
    }
}

fn usage() -> i32 {
    err(
        "E_USAGE",
        "mm notify needs send, grant, revoke, grants, test, status or run",
        "mm help",
    )
}
