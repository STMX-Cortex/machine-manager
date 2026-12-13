// SPDX-License-Identifier: Apache-2.0
//! Small Python `os.path` / `shutil` / `str` equivalents the jobs need on text paths, with Python's answers for
//! links and errors (`isdir` follows a link, `islink` and `lexists` do not; an error is False).

use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use mm_base::paths;
use mm_base::py;

/// `os.path.dirname(p)`.
pub fn dirname(p: &str) -> String {
    let i = p.rfind('/').map_or(0, |k| k.saturating_add(1));
    let head = p.get(..i).unwrap_or("");
    if !head.is_empty() && head.chars().any(|c| c != '/') {
        head.trim_end_matches('/').to_string()
    } else {
        head.to_string()
    }
}

/// `os.path.basename(p)`.
pub fn basename(p: &str) -> &str {
    let i = p.rfind('/').map_or(0, |k| k.saturating_add(1));
    p.get(i..).unwrap_or("")
}

/// `os.path.isabs(p)`.
pub fn isabs(p: &str) -> bool {
    p.starts_with('/')
}

/// `os.path.join(a, b)`.
pub fn join(a: &str, b: &str) -> String {
    paths::join(a, b)
}

/// `os.path.realpath(p)` (not strict).
pub fn realpath(p: &str) -> String {
    paths::realpath(p)
}

/// `os.path.isdir(p)` (follows a link).
pub fn isdir(p: impl AsRef<Path>) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_dir())
}

/// `os.path.isfile(p)` (follows a link).
pub fn isfile(p: impl AsRef<Path>) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file())
}

/// `os.path.islink(p)`.
pub fn islink(p: impl AsRef<Path>) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

/// `os.path.exists(p)` (follows a link).
pub fn exists(p: impl AsRef<Path>) -> bool {
    std::fs::metadata(p).is_ok()
}

/// `os.path.lexists(p)`.
pub fn lexists(p: impl AsRef<Path>) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// `st.st_mtime`: seconds as a float (Python: sec + nsec * 1e-9).
pub fn mtime(m: &Metadata) -> f64 {
    m.mtime() as f64 + m.mtime_nsec() as f64 * 1e-9
}

/// `str.splitlines()`: Python's line boundaries (`\n`, `\r`, `\r\n`, `\v`, `\f`, `\x1c`-`\x1e`, `\x85`,
/// U+2028, U+2029); no empty last line.
pub fn splitlines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        let brk = matches!(
            c,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if brk {
            out.push(s.get(start..i).unwrap_or(""));
            let mut next = i.saturating_add(c.len_utf8());
            if c == '\r' && it.peek().is_some_and(|(_, n)| *n == '\n') {
                it.next();
                next = next.saturating_add(1);
            }
            start = next;
        }
    }
    if start < s.len() {
        out.push(s.get(start..).unwrap_or(""));
    }
    out
}

/// `shutil.which(cmd)`: a name with a `/` is itself when it is an executable file; else the first executable
/// file of that name on PATH (`os.defpath` when PATH is unset).
pub fn which(cmd: &str) -> Option<String> {
    let ok = |p: &str| {
        std::fs::metadata(p).is_ok_and(|m| !m.is_dir())
            && rustix::fs::access(p, rustix::fs::Access::EXEC_OK).is_ok()
    };
    if cmd.contains('/') {
        return ok(cmd).then(|| cmd.to_string());
    }
    let path = paths::env_var("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
    if path.is_empty() {
        return None;
    }
    let mut seen: Vec<&str> = Vec::new();
    for d in path.split(':') {
        if seen.contains(&d) {
            continue;
        }
        seen.push(d);
        let p = join(d, cmd);
        if ok(&p) {
            return Some(p);
        }
    }
    None
}

/// Python `s[:n]` on code points.
pub fn head(s: &str, n: i64) -> &str {
    py::slice(s, None, Some(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix() {
        assert_eq!(dirname("/a/b/"), "/a/b");
        assert_eq!(dirname("/a/b"), "/a");
        assert_eq!(dirname("/a"), "/");
        assert_eq!(dirname("//a"), "//");
        assert_eq!(dirname("a"), "");
        assert_eq!(dirname("a//b"), "a");
        assert_eq!(basename("/a/b/"), "");
        assert_eq!(basename("/a/b"), "b");
        assert_eq!(splitlines("a\r\nb\rc\x0bd\n"), vec!["a", "b", "c", "d"]);
        assert_eq!(splitlines(""), Vec::<&str>::new());
        assert_eq!(splitlines("\n\n"), vec!["", ""]);
        assert_eq!(
            which("sh").as_deref().map(|p| p.ends_with("/sh")),
            Some(true)
        );
        assert_eq!(which("/nonexistent/x"), None);
    }
}
