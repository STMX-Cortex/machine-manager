// SPDX-License-Identifier: Apache-2.0
//! `py::splitlines` and `py::word_class` against Python 3.14's own results (`str.splitlines`, `re` `\w`); the
//! expected values come from `python3 -I -c` runs, written here as cases.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code (PORT.md)

use mm_base::py;

/// (text, splitlines(), splitlines(True)) as Python 3.14 gives them.
const LINES: &[(&str, &[&str], &[&str])] = &[
    ("", &[], &[]),
    ("a", &["a"], &["a"]),
    ("a\n", &["a"], &["a\n"]),
    ("a\r\nb\nc", &["a", "b", "c"], &["a\r\n", "b\n", "c"]),
    ("a\n\nb\n", &["a", "", "b"], &["a\n", "\n", "b\n"]),
    ("\n", &[""], &["\n"]),
    ("\r\n", &[""], &["\r\n"]),
    ("\n\r", &["", ""], &["\n", "\r"]),
    ("\r\r\n", &["", ""], &["\r", "\r\n"]),
    ("a\rb", &["a", "b"], &["a\r", "b"]),
    ("x\x0by\x0cz", &["x", "y", "z"], &["x\x0b", "y\x0c", "z"]),
    (
        "1\x1c2\x1d3\x1e4",
        &["1", "2", "3", "4"],
        &["1\x1c", "2\x1d", "3\x1e", "4"],
    ),
    ("p\u{85}q", &["p", "q"], &["p\u{85}", "q"]),
    (
        "u\u{2028}v\u{2029}w",
        &["u", "v", "w"],
        &["u\u{2028}", "v\u{2029}", "w"],
    ),
    ("tail\x1f", &["tail\x1f"], &["tail\x1f"]),
    ("a\r", &["a"], &["a\r"]),
    ("\r\n\r\n", &["", ""], &["\r\n", "\r\n"]),
    (
        "\u{e9}\n\u{fc}\r\n\u{65e5}",
        &["\u{e9}", "\u{fc}", "\u{65e5}"],
        &["\u{e9}\n", "\u{fc}\r\n", "\u{65e5}"],
    ),
];

#[test]
fn splitlines_like_python() {
    for &(text, plain, kept) in LINES {
        assert_eq!(py::splitlines(text, false), plain, "{text:?}");
        assert_eq!(py::splitlines(text, true), kept, "{text:?} keepends");
        // keepends=True loses nothing
        assert_eq!(py::splitlines(text, true).concat(), text, "{text:?} concat");
    }
}

/// (code point, `re.fullmatch(r"\w", chr(cp)) is not None`) as Python 3.14 gives them, one per kind: Pc, Ll, Lu,
/// Nd, No (`²`, `½`, Aegean numbers), Nl (Roman numerals, `〇`), Lo, Lm and the non-word Mn, Mc, Po, Pd, Zs.
const WORD: &[(u32, bool)] = &[
    (0x5f, true),
    (0x61, true),
    (0x5a, true),
    (0x30, true),
    (0x39, true),
    (0xb2, true),
    (0xbd, true),
    (0x663, true),
    (0x301, false),
    (0xb7, false),
    (0x2d, false),
    (0xaa, true),
    (0x2b0, true),
    (0x1d2c, true),
    (0x2160, true),
    (0x20, false),
    (0xe31, false),
    (0x903, false),
    (0x1d7ce, true),
    (0x10107, true),
    (0x3007, true),
    (0xba, true),
];

#[test]
fn word_class_like_python() {
    let one = regex::Regex::new(&format!("^[{}]$", py::word_class())).unwrap();
    let not = regex::Regex::new(&format!("^[^{}]$", py::word_class())).unwrap();
    for &(cp, want) in WORD {
        let c = char::from_u32(cp).unwrap();
        let s = c.to_string();
        assert_eq!(one.is_match(&s), want, "U+{cp:04X}");
        assert_eq!(not.is_match(&s), !want, "U+{cp:04X} negated");
        assert_eq!(py::is_word(c), want, "U+{cp:04X} is_word");
    }
}

/// The class holds exactly the characters of `py::is_word` (Python checked: `re` `\w` == `isalnum() or "_"` for
/// every code point).
#[test]
fn word_class_is_is_word() {
    let one = regex::Regex::new(&format!("^[{}]$", py::word_class())).unwrap();
    for c in (0..=0x10_FFFF_u32).step_by(7).filter_map(char::from_u32) {
        assert_eq!(one.is_match(&c.to_string()), py::is_word(c), "{c:?}");
    }
}
