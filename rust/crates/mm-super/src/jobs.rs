// SPDX-License-Identifier: Apache-2.0
//! The slow jobs the loop runs in worker threads: `mmsuper.sizes_job` and `mmsuper.deletes_job`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mm_base::pyjson::SyntaxFirstError;
use mm_base::{MmError, Settings, py};
use serde_json::{Map, Value, json};

use crate::deps::{
    DeleteCtx, Deletes, DeliveryAdapter, Host, HygieneJob, Obj, job_err, scheduled_reclaim,
};
use crate::files;
use crate::pure::{fnum, list_part};

/// `mmsuper.sizes_job(paths, delivery)`: the size in GB of each named folder (`du -sk`, 30 min limit), the delivery's
/// 5-minute cache figure, and the time.
pub fn sizes_job(
    host: &dyn Host,
    paths: &Obj,
    delivery: Option<&Arc<dyn DeliveryAdapter>>,
) -> Result<Value, MmError> {
    let mut sizes = Map::new();
    for (name, p) in paths {
        let p = mm_base::paths::expand(&py::str_of(p), &[]);
        let argv: Vec<String> = ["/usr/bin/nice", "-n", "19", "/usr/bin/du", "-sk", &p]
            .iter()
            .map(ToString::to_string)
            .collect();
        let (rc, out) = host.run(&argv, 1800.0);
        let v = if rc == Some(0) {
            match py::split_ws(&out).first().and_then(|w| py::parse_int(w)) {
                Some(kb) => {
                    #[allow(clippy::cast_precision_loss)]
                    let gb = kb as f64 * 1024.0 / 1e9;
                    fnum(gb)?
                }
                None => Value::Null,
            }
        } else {
            Value::Null
        };
        sizes.insert(name.clone(), v);
    }
    let cache5m = delivery.map_or(Value::Null, |d| d.cache_5m(mm_base::time::now()));
    Ok(json!({"sizes": sizes, "cache5m": cache5m, "at": fnum(mm_base::time::now())?}))
}

/// Python `sum(i["bytes"] or 0 for i in items)`: an int while every value is an int.
fn sum_bytes(items: &[&Obj]) -> Result<Value, MmError> {
    let mut int: Option<i64> = Some(0);
    let mut float = 0.0_f64;
    for i in items {
        if let Some(Value::Number(n)) = i.get("bytes") {
            // the integer kind from the number's form (the JSON rule), its value only when it fits
            int = match (int, n.is_f64(), n.as_i64()) {
                (Some(acc), false, Some(x)) => acc.checked_add(x),
                _ => None,
            };
            float += n.as_f64().unwrap_or(0.0);
        }
    }
    int.map_or_else(|| fnum(float), |i| Ok(Value::from(i)))
}

/// The previous `state/deletes-last.json` (`bytes`: its bytes, None when no regular file could be read; `target`
/// names it in an error), as Python's `read_json(.., None)` with the port's restrictions (R7 R2-3, R2-9), by the
/// typed cause of [`SyntaxFirstError`] (never by an error's code or text):
/// - None (no previous record) for no bytes, text that is not UTF-8, or text that Python's `json.loads` refuses
///   (Malformed: a syntax error met before any limit; a truncated record too, also one that holds NaN before its end);
/// - Err for a complete text that Python accepts with a value the port cannot hold (Restricted: the first such
///   value's E_JSON_NUMBER or E_JSON_UNICODE), and for a text whose scan met the depth limit first (Limit: Python
///   may accept it, so it is not "no previous record"; the first restricted value before the limit, else the
///   limit's E_JSON). The error has the path in front, and the record stays as it is.
fn previous_record(target: &Path, bytes: Option<Vec<u8>>) -> Result<Option<Value>, MmError> {
    let Some(text) = bytes.and_then(|b| String::from_utf8(b).ok()) else {
        return Ok(None);
    };
    match mm_base::pyjson::loads_syntax_first(&text) {
        Ok(v) => Ok(Some(v)),
        Err(SyntaxFirstError::Malformed(_)) => Ok(None),
        Err(SyntaxFirstError::Restricted(e) | SyntaxFirstError::Limit(e)) => Err(MmError::new(
            e.code,
            format!("{}: {}", target.to_string_lossy(), e.what),
            e.fix,
        )),
    }
}

fn bytes_of(i: &Obj) -> f64 {
    i.get("bytes").and_then(Value::as_f64).unwrap_or(0.0)
}

/// `mmsuper.deletes_job`: one deletes pass (the rules), and the cleanup list when it is due. The rules' alerts hold
/// until the next pass; the list's part (`list`) is carried over from the last result until the list runs again.
#[allow(clippy::too_many_arguments)]
pub fn deletes_job(
    deletes: &dyn Deletes,
    s: &Settings,
    now: f64,
    enabled: bool,
    ctx: &DeleteCtx,
    with_list: bool,
    live_spec: &Obj,
    mid: &str,
) -> Result<Value, MmError> {
    deletes_job_with(
        deletes, s, now, enabled, ctx, with_list, live_spec, mid, None,
    )
}

/// `mmsuper.deletes_job(..., profile, reclaim)`: [`deletes_job`] with the hygiene part: the list's part gets
/// `hygiene` (the survey's summary) when the profile has a stale or caches rule, and `mm reclaim --apply` runs after
/// the list and state/cleanup-list.json when `HygieneJob.reclaim` (hygiene.scheduled) and the pass gave a survey
/// (`DeletePass.reclaim_due`), as Python. A failed survey or reclaim is one `errors` entry of the list's part
/// (`hygiene`, `reclaim`).
#[allow(clippy::too_many_arguments)]
pub fn deletes_job_with(
    deletes: &dyn Deletes,
    s: &Settings,
    now: f64,
    enabled: bool,
    ctx: &DeleteCtx,
    with_list: bool,
    live_spec: &Obj,
    mid: &str,
    hygiene: Option<&HygieneJob>,
) -> Result<Value, MmError> {
    let mut pass =
        deletes.pass_hygiene(s, ctx, enabled, now, live_spec, mid, with_list, hygiene)?;
    // R7 R2-4: the result time is checked and kept after the pass and before any state I/O (as base: a NaN or an
    // infinite `now` is E_JSON_NUMBER, and `state` is not created, opened or written)
    let time = fnum(now)?;
    // R6 fix 7: a failed state write keeps the pass's own errors (a failed deletes.log append) next to it, so
    // DELETES_FAILED:deletes_job shows both
    let pass_errors = pass.errors.clone();
    let keep_errors = |e: MmError| -> MmError {
        if pass_errors.is_empty() {
            e
        } else {
            MmError::new(
                e.code,
                format!(
                    "{}; the pass's errors: {}",
                    e.what,
                    files::dumps(&Value::Array(pass_errors.clone()))
                ),
                e.fix,
            )
        }
    };
    // R7 item 1: the state files only through the data folder the pass verified (a fake pass without one: the
    // folder verified here as the pass does); `state` itself is opened without following a link
    let data = match pass.data.take() {
        Some(d) => d,
        None => Arc::new(
            mm_jobs::delete::verify_data_folder()
                .map_err(job_err)
                .map_err(keep_errors)?,
        ),
    };
    // R7 R2-1: a text names the state folder under the configured path that the verification opened, never by a
    // second lookup of the configuration (a folder without such a path, which no pass gives: `state`, relative)
    let state_path = data
        .label()
        .map_or_else(|| PathBuf::from("state"), |d| Path::new(d).join("state"));
    // a state folder that cannot be opened is named with the first file the job writes, as the write by path did
    // (state/cleanup-list.json when the list ran, else state/deletes-last.json)
    let first = if matches!(pass.list, Some(Ok(_))) {
        "cleanup-list.json"
    } else {
        "deletes-last.json"
    };
    let state = data
        .sub_or_create("state")
        .map_err(|e| keep_errors(files::io_err(&state_path.join(first), &e)))?;
    let write_state = |name: &str, text: &str| -> Result<(), MmError> {
        state
            .replace_file(name, text)
            .map_err(|e| keep_errors(files::io_err(&state_path.join(name), &e)))
    };
    let mut res = Map::new();
    res.insert("time".into(), time.clone());
    res.insert("enabled".into(), Value::Bool(enabled));
    res.insert("would_bytes".into(), pass.would.clone());
    res.insert("freed_bytes".into(), pass.freed.clone());
    res.insert(
        "keep".into(),
        Value::from(pass.lines.iter().filter(|l| l.contains(" KEEP ")).count()),
    );
    res.insert("lines".into(), Value::from(pass.lines.len()));
    res.insert(
        "link_skipped".into(),
        Value::Array(pass.link_skipped.clone()),
    );
    res.insert("errors".into(), Value::Array(pass.errors.clone()));
    let lst = if let Some(list) = pass.list {
        let mut lst = Map::new();
        lst.insert("time".into(), time.clone());
        lst.insert("link_skipped".into(), json!([]));
        // the pass logged each failure's KEEP line in deletes.log
        let mut errors: Vec<Value> = Vec::new();
        if let Some(why) = &pass.survey_error {
            errors.push(json!(["hygiene", why]));
        }
        if let Err(why) = &list {
            errors.push(json!(["cleanup_list", why]));
        }
        if let Some(why) = &pass.reclaim_error {
            errors.push(json!(["reclaim", why]));
        }
        lst.insert("errors".into(), Value::Array(errors));
        match list {
            Err(_) => {}
            Ok(items) => {
                let mut rec = Map::new();
                rec.insert("time".into(), time.clone());
                rec.insert(
                    "items".into(),
                    Value::Array(items.iter().cloned().map(Value::Object).collect()),
                );
                let doc = mm_base::profile::stamp(&rec, None, Some(mid));
                write_state(
                    "cleanup-list.json",
                    &files::dumps_indent1(&Value::Object(doc)),
                )?;
                // KEEP items (skipped trees and links) are no candidates; hygiene items (with "kind") never count in
                // CLEANUP_LIST (STALE_WORKTREES and CACHE_BLOAT say them)
                let cands: Vec<&Obj> = items
                    .iter()
                    .filter(|i| i.get("command").is_some_and(py::truthy) && !i.contains_key("kind"))
                    .collect();
                let mut top = cands.clone();
                top.sort_by(|a, b| bytes_of(b).total_cmp(&bytes_of(a)));
                let top: Vec<Value> = top
                    .into_iter()
                    .take(5)
                    .cloned()
                    .map(Value::Object)
                    .collect();
                lst.insert(
                    "cleanup".into(),
                    json!({"time": time.clone(), "count": cands.len(), "bytes": sum_bytes(&cands)?, "top": top}),
                );
                let links: Vec<Value> = items
                    .iter()
                    .filter(|i| i.get("link").is_some_and(py::truthy))
                    .map(|i| i.get("path").cloned().unwrap_or(Value::Null))
                    .collect();
                lst.insert("link_skipped".into(), Value::Array(links));
            }
        }
        if let Some(h) = pass.hygiene.take() {
            lst.insert("hygiene".into(), Value::Object(h));
        }
        // H2R2-3: hygiene.scheduled runs after the cleanup-list pass and its file (Python order); a failed write of
        // state/cleanup-list.json above returned Err, so no reclaim ran
        if let (true, Some(h)) = (pass.reclaim_due, hygiene)
            && let Some((why, log_errors)) =
                scheduled_reclaim(s, ctx, &h.profile, enabled, now, live_spec, mid)?
        {
            if let Some(Value::Array(errs)) = lst.get_mut("errors") {
                errs.push(json!(["reclaim", why]));
            }
            if let Some(Value::Array(errs)) = res.get_mut("errors") {
                errs.extend(log_errors);
            }
        }
        lst
    } else {
        // the list did not run: its last state holds (only a regular file counts; a link, a FIFO or a device is
        // "no previous record", and no read waits)
        let name = "deletes-last.json";
        let prev = previous_record(&state_path.join(name), state.read_regular(name))?;
        list_part(prev.as_ref())
    };
    res.insert("list".into(), Value::Object(lst));
    let res = Value::Object(res);
    write_state("deletes-last.json", &files::dumps_sorted(&res))?;
    Ok(res)
}
