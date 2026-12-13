// SPDX-License-Identifier: Apache-2.0
//! Python's character classes (`str.isspace`, `isdigit`, `isdecimal`, `isalnum`, `isprintable`, the `\w` of a str
//! pattern and mmtext.BAD_CATEGORIES) by range tables that tests/gen/gen_unicode.py wrote from Python.

mod tables;

pub(crate) use tables::UNICODE_VERSION;

fn in_table(table: &[(u32, u32)], c: char) -> bool {
    let cp = u32::from(c);
    table
        .binary_search_by(|&(lo, hi)| {
            if hi < cp {
                std::cmp::Ordering::Less
            } else if lo > cp {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

pub(crate) fn is_space(c: char) -> bool {
    in_table(tables::SPACE, c)
}

pub(crate) fn is_digit(c: char) -> bool {
    in_table(tables::DIGIT, c)
}

pub(crate) fn is_decimal(c: char) -> bool {
    in_table(tables::DECIMAL, c)
}

pub(crate) fn is_alnum(c: char) -> bool {
    in_table(tables::ALNUM, c)
}

pub(crate) fn is_word(c: char) -> bool {
    in_table(tables::WORD, c)
}

pub(crate) fn is_printable(c: char) -> bool {
    in_table(tables::PRINTABLE, c)
}

/// A character of mmtext.BAD_CATEGORIES (Cc, Cf, Zl, Zp).
pub(crate) fn is_bad(c: char) -> bool {
    in_table(tables::BAD, c)
}

/// `unicodedata.decimal(c)`: the value of a decimal digit, None for any other character.
pub(crate) fn decimal_value(c: char) -> Option<u32> {
    let cp = u32::from(c);
    let i = tables::DECIMAL_RUNS.partition_point(|&(_, hi, _)| hi < cp);
    match tables::DECIMAL_RUNS.get(i) {
        Some(&(lo, _, v)) if lo <= cp => Some(v.saturating_add(cp.saturating_sub(lo))),
        _ => None,
    }
}

/// `c.casefold()` where it differs from c (the full case folding, `ß` -> `ss`); None where it is c itself.
pub(crate) fn casefold(c: char) -> Option<&'static str> {
    let cp = u32::from(c);
    tables::CASEFOLD
        .binary_search_by_key(&cp, |&(k, _)| k)
        .ok()
        .and_then(|i| tables::CASEFOLD.get(i))
        .map(|&(_, f)| f)
}

/// The body of a regex class (for `[...]`) with every character of a table: the `regex` crate's own `\s`, `\d`
/// and `\w` differ from Python's, so patterns use these.
fn class_body(table: &[(u32, u32)]) -> String {
    let mut out = String::new();
    for &(lo, hi) in table {
        if lo == hi {
            out.push_str(&format!("\\x{{{lo:X}}}"));
        } else {
            out.push_str(&format!("\\x{{{lo:X}}}-\\x{{{hi:X}}}"));
        }
    }
    out
}

/// Python's `\s` as a regex class body.
pub(crate) fn space_class() -> String {
    class_body(tables::SPACE)
}

/// Python's `\d` as a regex class body.
pub(crate) fn decimal_class() -> String {
    class_body(tables::DECIMAL)
}

/// Python's `\w` as a regex class body.
pub(crate) fn word_class() -> String {
    class_body(tables::WORD)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        for c in [
            '\t', '\n', '\x1c', '\x1f', ' ', '\u{85}', '\u{a0}', '\u{3000}',
        ] {
            assert!(is_space(c), "{c:?}");
        }
        for c in ['a', '\u{200b}', '\x00'] {
            assert!(!is_space(c), "{c:?}");
        }
        assert!(is_digit('²') && !is_decimal('²') && is_decimal('٣'));
        assert!(!is_digit('½'));
        assert!(is_alnum('½') && is_word('_') && !is_word('-'));
        assert!(!is_word('\u{301}')); // a combining mark is no \w in Python
        assert!(is_bad('\u{7f}') && is_bad('\u{200e}') && is_bad('\u{2028}') && !is_bad('a'));
        assert!(is_printable(' ') && !is_printable('\u{a0}') && !is_printable('\n'));
        assert_eq!(decimal_value('7'), Some(7));
        assert_eq!(decimal_value('٣'), Some(3));
        assert_eq!(decimal_value('a'), None);
        assert_eq!(decimal_value('²'), None);
        // the port's semantic reference (PORT.md): Python 3.14 with Unicode 16.0.0
        assert_eq!(UNICODE_VERSION, "16.0.0");
    }
}
