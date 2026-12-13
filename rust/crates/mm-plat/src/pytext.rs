// SPDX-License-Identifier: Apache-2.0
//! The few Python text rules the platform parsers need: `str.splitlines`, `str.split()`, `str.strip()`,
//! `int()` of a word, `bytes.decode("ascii", "replace")`.

/// Python `str.split()` (no argument): runs of whitespace separate, no empty words.
pub(crate) fn split_ws(s: &str) -> Vec<&str> {
    mm_base::py::split_ws(s)
}

/// Python `str.strip()` (no argument).
pub(crate) fn strip(s: &str) -> &str {
    mm_base::py::strip(s, None)
}

/// Python `str.splitlines()`: ends at `\n`, `\r`, `\r\n`, `\v`, `\f`, `\x1c`, `\x1d`, `\x1e`, `\x85`, U+2028,
/// U+2029; the line ends are dropped and no empty last line follows a final line end.
pub fn splitlines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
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
        if !brk {
            continue;
        }
        out.push(s.get(start..i).unwrap_or(""));
        let mut end = i.saturating_add(c.len_utf8());
        if c == '\r' && it.peek().is_some_and(|(_, n)| *n == '\n') {
            it.next();
            end = end.saturating_add(1);
        }
        start = end;
    }
    if start < s.len() {
        out.push(s.get(start..).unwrap_or(""));
    }
    out
}

/// Python `int(word)` (base 10, Unicode decimal digits, `_` between digits); `None` where Python raises or
/// past i64.
pub(crate) fn py_int(word: &str) -> Option<i64> {
    mm_base::py::parse_int(word)
}

/// Python `int(word)` (base 10) held exactly up to the i128 range, so every u64 counter is kept (R2a B4); `None`
/// where Python raises or beyond i128.
pub(crate) fn py_int_wide(word: &str) -> Option<i128> {
    match mm_base::py::int_parse(word, 10)? {
        serde_json::Value::Number(n) => mm_base::pyjson::number_text(&n).parse::<i128>().ok(),
        _ => None,
    }
}

/// Python `float(word)` (`mm_base::py::parse_float`, the one float parser of mm-read and mm-plat; R2a B7);
/// `None` where Python raises ValueError.
pub(crate) fn py_float(word: &str) -> Option<f64> {
    mm_base::py::parse_float(word)
}

/// Python `str.isdigit()` (Unicode).
pub(crate) fn isdigit(word: &str) -> bool {
    mm_base::py::isdigit(word)
}

/// Python `bytes.decode("ascii", "replace")`: each byte above 0x7f becomes U+FFFD.
pub(crate) fn ascii_lossy(raw: &[u8]) -> String {
    raw.iter()
        .map(|b| {
            if b.is_ascii() {
                char::from(*b)
            } else {
                '\u{fffd}'
            }
        })
        .collect()
}

/// Python `bytes.decode("utf-8", "replace")`.
pub(crate) fn utf8_lossy(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).into_owned()
}

/// Python `bytes.strip()` (ASCII whitespace: space, `\t\n\r\x0b\x0c`).
pub(crate) fn bytes_strip(raw: &[u8]) -> &[u8] {
    let ws = |b: &u8| matches!(*b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c);
    let start = raw.iter().position(|b| !ws(b)).unwrap_or(raw.len());
    let end = raw
        .iter()
        .rposition(|b| !ws(b))
        .map_or(start, |e| e.saturating_add(1));
    raw.get(start..end).unwrap_or(&[])
}

/// Python `bytes.isdigit()`: non-empty, ASCII digits only.
pub(crate) fn bytes_isdigit(raw: &[u8]) -> bool {
    !raw.is_empty() && raw.iter().all(u8::is_ascii_digit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitlines_matches_python() {
        assert_eq!(
            splitlines("a\nb\r\nc\rd\x0be\x1cf"),
            ["a", "b", "c", "d", "e", "f"]
        );
        assert_eq!(splitlines("a\n"), ["a"]);
        assert_eq!(splitlines("a\n\nb"), ["a", "", "b"]);
        assert!(splitlines("").is_empty());
        assert_eq!(splitlines("\n"), [""]);
        assert_eq!(splitlines("x\u{2028}y\u{85}"), ["x", "y"]);
    }

    #[test]
    fn delegates_follow_python() {
        assert!(isdigit("12") && isdigit("\u{b2}") && !isdigit("") && !isdigit("1a"));
        assert_eq!(
            py_int("\u{b2}"),
            None,
            "a digit that is not decimal: Python's int raises"
        );
    }

    #[test]
    fn split_and_strip_use_python_whitespace() {
        assert_eq!(split_ws(" a\x1fb\u{a0}c  "), ["a", "b", "c"]);
        assert_eq!(strip("\x1c a \u{3000}"), "a");
        assert!(split_ws("  ").is_empty());
    }

    #[test]
    fn py_int_rules() {
        assert_eq!(py_int(" 42 "), Some(42));
        assert_eq!(py_int("-7"), Some(-7));
        assert_eq!(py_int("+7"), Some(7));
        assert_eq!(py_int("1_000"), Some(1000));
        assert_eq!(py_int("007"), Some(7));
        for bad in [
            "",
            "-",
            "1__0",
            "_1",
            "1_",
            "1.0",
            "0x10",
            "abc",
            "99999999999999999999",
        ] {
            assert_eq!(py_int(bad), None, "{bad}");
        }
        assert_eq!(py_int("-9223372036854775808"), Some(i64::MIN));
    }

    #[test]
    fn byte_helpers() {
        assert_eq!(ascii_lossy(b"a\xffb"), "a\u{fffd}b");
        assert_eq!(bytes_strip(b" \tmax\n"), b"max");
        assert_eq!(bytes_strip(b"  "), b"");
        assert!(bytes_isdigit(b"123") && !bytes_isdigit(b"") && !bytes_isdigit(b"1 2"));
    }
}
