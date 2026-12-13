// SPDX-License-Identifier: Apache-2.0
//! Python `posixpath` functions on text, as `mmplat_linux.cgroup_memory` uses them.

/// `os.path.normpath`.
pub(crate) fn normpath(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let lead = path
        .len()
        .saturating_sub(path.trim_start_matches('/').len());
    let prefix = match lead {
        0 => "",
        2 => "//",
        _ => "/",
    };
    let mut comps: Vec<&str> = Vec::new();
    for comp in path.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        let keep = comp != ".."
            || (prefix.is_empty() && comps.is_empty())
            || comps.last().is_some_and(|c| *c == "..");
        if keep {
            comps.push(comp);
        } else {
            comps.pop();
        }
    }
    let out = format!("{prefix}{}", comps.join("/"));
    if out.is_empty() { ".".to_string() } else { out }
}

fn parts(path: &str) -> Vec<&str> {
    path.split('/')
        .filter(|c| !c.is_empty() && *c != ".")
        .collect()
}

/// `os.path.commonpath((a, b))` for two absolute paths (the only use here). `None` where Python raises
/// ValueError (one absolute, one relative).
pub(crate) fn commonpath(a: &str, b: &str) -> Option<String> {
    if a.starts_with('/') != b.starts_with('/') {
        return None;
    }
    let (pa, pb) = (parts(a), parts(b));
    let common: Vec<&str> = pa
        .iter()
        .zip(pb.iter())
        .take_while(|(x, y)| x == y)
        .map(|(x, _)| *x)
        .collect();
    let prefix = if a.starts_with('/') { "/" } else { "" };
    Some(format!("{prefix}{}", common.join("/")))
}

/// `os.path.relpath(path, start)` for two absolute paths (no current folder is involved).
pub(crate) fn relpath(path: &str, start: &str) -> String {
    let start_n = normpath(start);
    let path_n = normpath(path);
    let sl: Vec<&str> = start_n.split('/').filter(|c| !c.is_empty()).collect();
    let pl: Vec<&str> = path_n.split('/').filter(|c| !c.is_empty()).collect();
    let i = sl.iter().zip(pl.iter()).take_while(|(x, y)| x == y).count();
    let mut rel: Vec<&str> = vec![".."; sl.len().saturating_sub(i)];
    rel.extend(pl.iter().skip(i));
    if rel.is_empty() {
        ".".to_string()
    } else {
        rel.join("/")
    }
}

/// `os.path.join(a, b)` for two parts.
pub(crate) fn join(a: &str, b: &str) -> String {
    if b.starts_with('/') {
        b.to_string()
    } else if a.is_empty() || a.ends_with('/') {
        format!("{a}{b}")
    } else {
        format!("{a}/{b}")
    }
}

/// `os.path.dirname`.
pub(crate) fn dirname(path: &str) -> String {
    let i = path.rfind('/').map_or(0, |i| i.saturating_add(1));
    let head = path.get(..i).unwrap_or("");
    if !head.is_empty() && head.bytes().any(|b| b != b'/') {
        head.trim_end_matches('/').to_string()
    } else {
        head.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values from CPython's posixpath.
    #[test]
    fn normpath_cases() {
        for (inp, want) in [
            ("", "."),
            ("/", "/"),
            ("//", "//"),
            ("///", "/"),
            ("//a/../b", "//b"),
            ("/a/./b/../c/", "/a/c"),
            ("/..", "/"),
            ("../a", "../a"),
            ("a/../..", ".."),
            ("a/..", "."),
            ("/a//b", "/a/b"),
        ] {
            assert_eq!(normpath(inp), want, "{inp}");
        }
    }

    #[test]
    fn commonpath_relpath_join_dirname() {
        assert_eq!(commonpath("/", "/a/b").as_deref(), Some("/"));
        assert_eq!(commonpath("/a", "/a/b").as_deref(), Some("/a"));
        assert_eq!(commonpath("/ab", "/a/b").as_deref(), Some("/"));
        assert_eq!(commonpath("//x", "//x/y").as_deref(), Some("/x"));
        assert_eq!(commonpath("/a", "b"), None);
        assert_eq!(relpath("/a/b/c", "/a"), "b/c");
        assert_eq!(relpath("/a", "/a"), ".");
        assert_eq!(relpath("/a", "/b/c"), "../../a");
        assert_eq!(join("/sys/fs/cgroup", "a/b"), "/sys/fs/cgroup/a/b");
        assert_eq!(join("/", "a"), "/a");
        assert_eq!(join("/x", "/y"), "/y");
        assert_eq!(join("/x", "."), "/x/.");
        assert_eq!(dirname("/a/b"), "/a");
        assert_eq!(dirname("/a"), "/");
        assert_eq!(dirname("/"), "/");
        assert_eq!(dirname("//a"), "//");
        assert_eq!(dirname("a"), "");
        assert_eq!(dirname("/a//b"), "/a");
    }
}
