// SPDX-License-Identifier: Apache-2.0
//! The hygiene part of `core/mmcore.py` (worktree and cache hygiene, `mm reclaim`): the profile keys checked on every
//! load and by `mm check` (`hygiene_problems`), and the rule lookups `cleanup_rules` and `has_hygiene`.

use serde_json::{Map, Value};

use crate::{paths, py, pyjson, text};

/// `mmcore.HYGIENE_FIX`: the fix of an E_PROFILE for a hygiene key.
pub const HYGIENE_FIX: &str =
    "correct it in the profile (README.md, Worktree and cache hygiene); mm check";
/// `mmcore.HYGIENE_KEYS`: the keys of the profile's [hygiene] table.
pub const HYGIENE_KEYS: [&str; 5] = [
    "holds_files",
    "holds_keys",
    "hold_command",
    "hold_command_timeout_s",
    "protect",
];
/// `mmcore.CACHE_RULE_KEYS`: the keys of a `caches` cleanup rule.
pub const CACHE_RULE_KEYS: [&str; 7] = [
    "id",
    "type",
    "paths",
    "max_gb",
    "protected",
    "queue_independent",
    "min_age_hours",
];
/// `mmcore.HOLD_COMMAND_TIMEOUT_MAX` (s).
pub const HOLD_COMMAND_TIMEOUT_MAX: i64 = 600;
/// `mmcore.HYGIENE_PLACEHOLDERS`: the placeholders a hygiene path may hold (expanded where it is used); any other
/// `{name}` is an error, as is `~user`.
pub const HYGIENE_PLACEHOLDERS: [&str; 4] = ["claude_tmp", "data", "code", "user_tmp"];

/// The names of every `{name}` (Python `\{([a-z_]+)\}` with findall), in order.
pub fn placeholder_names(v: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = v;
    while let Some(i) = rest.find('{') {
        let after = rest.get(i.saturating_add(1)..).unwrap_or("");
        let n = after
            .find(|c: char| !(c.is_ascii_lowercase() || c == '_'))
            .unwrap_or(after.len());
        if n > 0 && after.get(n..).is_some_and(|t| t.starts_with('}')) {
            out.push(after.get(..n).unwrap_or(""));
            rest = after.get(n.saturating_add(1)..).unwrap_or("");
        } else {
            rest = after;
        }
    }
    out
}

/// Python `_PLACEHOLDER_ANY.search(x)`: the text holds a `{name}` (lower-case letters and `_`).
pub fn has_placeholder(x: &str) -> bool {
    !placeholder_names(x).is_empty()
}

/// Python `_PLACEHOLDER_ANY.match(v)` at the start: the text starts with a `{name}`.
fn starts_with_placeholder(v: &str) -> bool {
    let Some(after) = v.strip_prefix('{') else {
        return false;
    };
    let n = after
        .find(|c: char| !(c.is_ascii_lowercase() || c == '_'))
        .unwrap_or(after.len());
    n > 0 && after.get(n..).is_some_and(|t| t.starts_with('}'))
}

/// `mmcore._number(v)`: an int or a float (not a bool), finite.
fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => {
            let x = pyjson::number_to_f64(n).ok().or_else(|| {
                // an int beyond the float range is still a finite Python int: only its sign matters here
                Some(if n.as_str().starts_with('-') {
                    f64::MIN
                } else {
                    f64::MAX
                })
            })?;
            x.is_finite().then_some(x)
        }
        _ => None,
    }
}

fn str_cut(v: &str, n: i64) -> &str {
    py::slice(v, None, Some(n))
}

/// `mmcore._abs_path(v)`: a path written as absolute: it starts with `/`, with `~` alone or `~/`, or with a known
/// `{placeholder}`; every `{name}` in it is a known placeholder; its expansion is not relative.
pub fn abs_path(v: &Value) -> bool {
    let Value::String(v) = v else {
        return false;
    };
    if v.is_empty() || v.contains('\0') {
        return false;
    }
    if placeholder_names(v)
        .iter()
        .any(|n| !HYGIENE_PLACEHOLDERS.contains(n))
    {
        return false;
    }
    if !(v.starts_with('/') || v == "~" || v.starts_with("~/")) && !starts_with_placeholder(v) {
        return false;
    }
    expansion_problem(v).is_none()
}

/// `mmcore._expansion_problem(v)`: why the expansion of a path written as absolute is not absolute, or None. Left
/// to the use time: a path that starts with `{user_tmp}` or `~`, or whose expansion still holds a placeholder.
pub fn expansion_problem(v: &str) -> Option<String> {
    if v.starts_with("{user_tmp}") || v == "~" || v.starts_with("~/") {
        return None;
    }
    let x = paths::expand(v, &[]);
    if has_placeholder(&x) {
        return None;
    }
    if !x.starts_with('/') {
        return Some(format!(
            "{} expands to a relative path ({})",
            text::quoted(str_cut(v, 200)),
            text::quoted(str_cut(&x, 200))
        ));
    }
    None
}

/// `mmcore._path_list(v)`: a list of paths written as absolute ([`abs_path`]).
pub fn path_list(v: &Value) -> bool {
    matches!(v, Value::Array(a) if a.iter().all(abs_path))
}

/// `mmcore._cache_path_problem(p)`: why a caches rule's path is refused, or None: it expands to a relative path, it
/// is `/`, it is or holds the home folder, or it is, holds or lies under the mm data folder (real paths).
pub fn cache_path_problem(p: &str) -> Option<String> {
    if let Some(why) = expansion_problem(p) {
        return Some(why);
    }
    let x = paths::expand(p, &[]);
    if !x.starts_with('/') {
        return None;
    }
    let real = paths::realpath(&x);
    let shown = text::quoted(str_cut(p, 200));
    if real == "/" {
        return Some(format!("{shown} is /"));
    }
    let home = paths::realpath(&paths::expanduser("~"));
    if home == real || home.starts_with(&format!("{real}/")) {
        return Some(format!("{shown} is or holds the home folder"));
    }
    let Ok(data) = paths::data_dir() else {
        return None;
    };
    let data = paths::realpath(&data.to_string_lossy());
    if data == real || data.starts_with(&format!("{real}/")) {
        return Some(format!("{shown} is or holds the mm data folder"));
    }
    if real.starts_with(&format!("{data}/")) {
        return Some(format!("{shown} lies under the mm data folder"));
    }
    None
}

/// `mmcore.cleanup_rules(prof)`: the profile's deletes.cleanup rules that are tables (none when there are none).
pub fn cleanup_rules(prof: &Map<String, Value>) -> Vec<&Map<String, Value>> {
    match prof.get("deletes") {
        Some(Value::Object(d)) => match d.get("cleanup") {
            Some(Value::Array(a)) => a.iter().filter_map(Value::as_object).collect(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn rule_type(r: &Map<String, Value>) -> Option<&str> {
    r.get("type").and_then(Value::as_str)
}

/// `mmcore.has_hygiene(prof)`: the profile has a stale-worktree rule (a git_worktrees rule with stale_hours) or a
/// caches rule: only then do the hygiene parts exist (cleanup-list fields, STALE_WORKTREES, CACHE_BLOAT, the mm status
/// line).
pub fn has_hygiene(prof: &Map<String, Value>) -> bool {
    cleanup_rules(prof).iter().any(|r| {
        (rule_type(r) == Some("git_worktrees") && r.contains_key("stale_hours"))
            || rule_type(r) == Some("caches")
    })
}

fn worktree_rule_problems(at: &str, r: &Map<String, Value>) -> Vec<String> {
    let mut out = Vec::new();
    for k in ["stale_hours", "stale_gb"] {
        if let Some(v) = r.get(k)
            && !number(v).is_some_and(|x| x > 0.0)
        {
            out.push(format!("{at} {k} must be a number above 0"));
        }
    }
    if let Some(m) = r.get("superseded_marker") {
        let ok = matches!(m, Value::String(m)
            if !matches!(m.as_str(), "" | "." | "..") && !m.contains('/') && !m.contains('\0'));
        if !ok {
            out.push(format!(
                "{at} superseded_marker must be a plain file name (no /)"
            ));
        }
    }
    if let Some(p) = r.get("pins_file")
        && !abs_path(p)
    {
        out.push(format!("{at} pins_file must be an absolute path"));
    }
    if let Some(p) = r.get("pins")
        && !path_list(p)
    {
        out.push(format!(
            "{at} pins must be a list of absolute paths (/, ~ or ~/, or a known {{placeholder}})"
        ));
    }
    out
}

fn cache_rule_problems(at: &str, r: &Map<String, Value>) -> Vec<String> {
    let mut out: Vec<String> = r
        .keys()
        .filter(|k| !CACHE_RULE_KEYS.contains(&k.as_str()))
        .map(|k| format!("{at} has an unknown key {k}"))
        .collect();
    if !matches!(r.get("id"), Some(Value::String(id)) if !id.is_empty()) {
        out.push(format!("{at} id is missing (a caches rule needs an id)"));
    }
    match r.get("paths") {
        Some(Value::Array(a)) if !a.is_empty() && a.iter().all(abs_path) => {
            for p in a.iter().filter_map(Value::as_str) {
                if let Some(why) = cache_path_problem(p) {
                    out.push(format!("{at} paths: {why}"));
                }
            }
        }
        _ => out.push(format!(
            "{at} paths must be a non-empty list of absolute paths"
        )),
    }
    if let Some(v) = r.get("max_gb")
        && !number(v).is_some_and(|x| x > 0.0)
    {
        out.push(format!("{at} max_gb must be a number above 0"));
    }
    if let Some(v) = r.get("min_age_hours")
        && !number(v).is_some_and(|x| x >= 0.0)
    {
        out.push(format!("{at} min_age_hours must be a number of 0 or more"));
    }
    for k in ["protected", "queue_independent"] {
        if let Some(v) = r.get(k)
            && !v.is_boolean()
        {
            out.push(format!("{at} {k} must be true or false"));
        }
    }
    out
}

/// `mmcore.hygiene_problems(prof)`: the problems of the hygiene keys (git_worktrees stale_hours, stale_gb,
/// superseded_marker, pins_file, pins; caches rules: id, paths (never /, the home folder or the mm data folder, nor
/// above them, nor under the mm data folder), the other keys; the [hygiene] table), each naming its key; none when
/// there are none or no such keys.
pub fn hygiene_problems(prof: &Map<String, Value>) -> Vec<String> {
    let mut out = Vec::new();
    for r in cleanup_rules(prof) {
        let id = py::str_of(r.get("id").unwrap_or(&Value::Null));
        let at = format!("deletes.cleanup {}", text::quoted(str_cut(&id, 64)));
        match rule_type(r) {
            Some("git_worktrees") => out.extend(worktree_rule_problems(&at, r)),
            Some("caches") => out.extend(cache_rule_problems(&at, r)),
            _ => {}
        }
    }
    let h = match prof.get("hygiene") {
        None | Some(Value::Null) => return out,
        Some(Value::Object(h)) => h,
        Some(_) => {
            out.push("hygiene must be a table".into());
            return out;
        }
    };
    for k in h.keys() {
        if !HYGIENE_KEYS.contains(&k.as_str()) {
            out.push(format!(
                "hygiene has an unknown key {}",
                text::quoted(str_cut(k, 64))
            ));
        }
    }
    if let Some(v) = h.get("holds_files")
        && !path_list(v)
    {
        out.push("hygiene.holds_files must be a list of absolute paths".into());
    }
    if let Some(v) = h.get("holds_keys")
        && !matches!(v, Value::Array(a)
            if a.iter().all(|k| matches!(k, Value::String(k) if !k.is_empty())))
    {
        out.push("hygiene.holds_keys must be a list of key names".into());
    }
    if let Some(c) = h.get("hold_command") {
        let ok = match c {
            Value::Array(a) => {
                a.first().is_some_and(abs_path)
                    && a.iter().all(
                        |w| matches!(w, Value::String(w) if !w.is_empty() && !w.contains('\0')),
                    )
            }
            _ => false,
        };
        if !ok {
            out.push(
                "hygiene.hold_command must be a list of words, the first an absolute path".into(),
            );
        }
    }
    if let Some(t) = h.get("hold_command_timeout_s")
        && !number(t).is_some_and(|x| x > 0.0 && x <= HOLD_COMMAND_TIMEOUT_MAX as f64)
    {
        out.push(format!(
            "hygiene.hold_command_timeout_s must be a number above 0 and at most {HOLD_COMMAND_TIMEOUT_MAX}"
        ));
    }
    if let Some(v) = h.get("protect")
        && !path_list(v)
    {
        out.push(format!(
            "hygiene.protect must be a list of absolute paths or globs, each starting with /, ~ or ~/, or a known \
             {{placeholder}} ({})",
            HYGIENE_PLACEHOLDERS
                .iter()
                .map(|n| format!("{{{n}}}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obj(v: Value) -> Map<String, Value> {
        match v {
            Value::Object(m) => m,
            _ => Map::new(),
        }
    }

    #[test]
    fn placeholders() {
        assert_eq!(placeholder_names("{data}/x/{nope}{X}{}"), ["data", "nope"]);
        assert!(starts_with_placeholder("{code}/x"));
        assert!(!starts_with_placeholder("x{code}"));
        assert!(abs_path(&json!("/opt/example")));
        assert!(abs_path(&json!("~/x/*")));
        assert!(abs_path(&json!("{user_tmp}/x")));
        assert!(!abs_path(&json!("x/*")));
        assert!(!abs_path(&json!("{nope}/x")));
        assert!(!abs_path(&json!("{datta}/x")));
        assert!(!abs_path(&json!("~nosuchuser/x")));
        assert!(!abs_path(&json!("/a\u{0}b")));
        assert!(!abs_path(&json!(3)));
    }

    #[test]
    fn problems() {
        let p = obj(json!({"deletes": {"cleanup": [
            {"id": "W", "type": "git_worktrees", "stale_hours": 0, "superseded_marker": "a/b", "pins": ["x"]},
            {"type": "caches", "paths": [], "max_gb": -1, "protected": 1, "extra": 1},
        ]}, "hygiene": {"bogus": 1, "protect": ["rel/*"], "hold_command_timeout_s": 601}}));
        let got = hygiene_problems(&p);
        assert_eq!(
            got[0],
            "deletes.cleanup W stale_hours must be a number above 0"
        );
        assert!(
            got.iter()
                .any(|x| x.contains("superseded_marker must be a plain file name"))
        );
        assert!(
            got.iter()
                .any(|x| x == "deletes.cleanup None has an unknown key extra")
        );
        assert!(
            got.iter()
                .any(|x| x == "deletes.cleanup None id is missing (a caches rule needs an id)")
        );
        assert!(got.iter().any(|x| x == "hygiene has an unknown key bogus"));
        assert!(
            got.iter()
                .any(|x| x.starts_with("hygiene.protect must be a list"))
        );
        assert!(has_hygiene(&p));
        assert!(!has_hygiene(&obj(
            json!({"deletes": {"cleanup": [{"type": "git_worktrees"}]}})
        )));
        assert!(hygiene_problems(&obj(json!({"deletes": {}}))).is_empty());
    }
}
