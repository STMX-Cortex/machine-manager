// SPDX-License-Identifier: Apache-2.0
//! `mm reclaim` (bin/mm `cmd_reclaim`): stale worktrees and old cache entries (README.md, "Worktree and cache
//! hygiene"): one line per candidate, or the receipt with --json; the exit code is the receipt's (0 done, 3 refused,
//! 4 queue busy). The work is `mm_jobs::hygiene::run`.

use std::collections::BTreeSet;

use mm_base::{MmError, py, text};
use serde_json::{Map, Value, json};

use crate::cli::{Args, emit, err, kv, say, settings};

/// bin/mm RECLAIM_USAGE.
pub const RECLAIM_USAGE: &str = "mm reclaim [--apply] [--path P]... [--json]";

/// bin/mm RECLAIM_WORDS: the receipt verb as the line shows it.
fn word(verb: &str) -> &str {
    match verb {
        "WOULD-RECLAIM" => "WOULD-REMOVE",
        other => other,
    }
}

/// `os.path.abspath(p)`: p made absolute against the current folder and normalized (no link resolved).
fn abspath(p: &str) -> String {
    let full = if p.starts_with('/') {
        p.to_string()
    } else {
        let cwd = std::env::current_dir()
            .map(|d| d.to_string_lossy().into_owned())
            .unwrap_or_default();
        format!("{cwd}/{p}")
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in full.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            x => parts.push(x),
        }
    }
    // POSIX keeps exactly two leading slashes
    let lead = if full.starts_with("//") && !full.starts_with("///") {
        "//"
    } else {
        "/"
    };
    format!("{lead}{}", parts.join("/"))
}

fn get<'a>(m: &'a Map<String, Value>, k: &str) -> &'a Value {
    m.get(k).unwrap_or(&Value::Null)
}

/// `cmd_reclaim(args, as_json, profile)`.
pub fn cmd_reclaim(
    args: &mut Args,
    as_json: bool,
    profile: &Map<String, Value>,
) -> Result<i32, MmError> {
    let apply = args.flag("--apply");
    let mut paths = Vec::new();
    while args.0.iter().any(|a| a == "--path") {
        if let Some(p) = args.opt("--path")? {
            paths.push(p);
        }
    }
    if !args.is_empty() {
        return Ok(err(
            "E_USAGE",
            &format!("unknown words: {}", args.quoted_words()),
            RECLAIM_USAGE,
        ));
    }
    let s = settings(false)?;
    let opts = mm_jobs::hygiene::RunOpts {
        apply,
        paths: paths.clone(),
        ..mm_jobs::hygiene::RunOpts::default()
    };
    let rec = match mm_jobs::hygiene::run(profile, &s, &opts, &mm_jobs::SYSTEM) {
        Ok(r) => r,
        Err(e) if e.class == "MMError" => {
            // E_SETTINGS and the like: one line from the entry point, as for every verb
            say(&e.msg);
            return Ok(2);
        }
        Err(e) => {
            // never a traceback (the receipt could not be written)
            let raw = format!("{}: {}", e.class, e.msg);
            let joined = py::split_ws(&raw).join(" ");
            let why = py::slice(&joined, None, Some(200));
            say(&format!(
                "E_RECLAIM mm reclaim failed: {}; fix: see deletes.log and state/reclaim-last.json; mm check",
                text::clean(why, "")
            ));
            return Ok(3);
        }
    };
    let mut lines = Vec::new();
    let reason = get(&rec, "reason");
    if py::truthy(reason) {
        lines.push(kv(&[
            ("reclaim", json!("REFUSED")),
            ("reason", reason.clone()),
            ("mode", get(&rec, "mode").clone()),
            ("exit", get(&rec, "exit").clone()),
        ]));
    }
    let items: Vec<&Map<String, Value>> = match rec.get("items") {
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_object).collect(),
        _ => Vec::new(),
    };
    for i in &items {
        let verb = get(i, "verb").as_str().unwrap_or("");
        let mut words = vec![
            ("reclaim", json!(word(verb))),
            ("kind", get(i, "kind").clone()),
            ("path", get(i, "path").clone()),
        ];
        if verb != "KEEP" {
            let gb = match get(i, "bytes") {
                Value::Null => Value::Null,
                b => {
                    let n = b.as_f64().unwrap_or(f64::NAN);
                    mm_base::pyjson::float_value(py::round(n / 1e9, 1))?
                }
            };
            words.push(("gb", gb));
        }
        // a KEEP line names the stable reason word (the receipt and --json carry "<word>: <detail>", V4-2)
        let r = get(i, "reason").as_str().unwrap_or("");
        let why = if verb == "KEEP" {
            r.split_once(':').map_or(r, |(w, _)| w)
        } else {
            r
        };
        words.push(("why", json!(why)));
        lines.push(kv(&words));
    }
    // the receipt lists every candidate (V4-4); `--path` that names nothing with an item now (an empty cache, V3-5)
    // still says reclaim=none
    let mut want: BTreeSet<String> = BTreeSet::new();
    for p in &paths {
        want.insert(mm_jobs::pathx::realpath(p));
        want.insert(abspath(p));
    }
    let none_named = !paths.is_empty()
        && !py::truthy(reason)
        && !items.iter().any(|i| {
            let p = get(i, "path").as_str().unwrap_or("");
            want.contains(p) || want.contains(&mm_jobs::pathx::dirname(p))
        });
    if lines.is_empty() || none_named {
        lines.push(kv(&[
            ("reclaim", json!("none")),
            ("mode", get(&rec, "mode").clone()),
        ]));
    }
    emit(as_json, &Value::Object(rec.clone()), &lines);
    let code = get(&rec, "exit").as_i64().unwrap_or(3);
    Ok(i32::try_from(code).unwrap_or(3))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abspath_normalizes() {
        assert_eq!(abspath("/a/./b/../c/"), "/a/c");
        assert_eq!(abspath("/"), "/");
        assert_eq!(abspath("//x"), "//x");
        assert_eq!(abspath("/../x"), "/x");
    }

    #[test]
    fn words() {
        assert_eq!(word("WOULD-RECLAIM"), "WOULD-REMOVE");
        assert_eq!(word("KEEP"), "KEEP");
    }
}
