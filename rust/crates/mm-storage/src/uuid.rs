// SPDX-License-Identifier: Apache-2.0
//! Python `str(uuid.UUID(text))`: the canonical form of a UUID string, with Python's tolerance.
//!
//! `uuid.UUID(hex)` removes every `urn:` and then every `uuid:`, strips `{` and `}` at both ends, removes every
//! `-`, needs exactly 32 characters left, and reads them with `int(text, 16)` (`mm_base::py::int_parse`). That
//! `int` call accepts more than hex digits: surrounding whitespace (any Unicode space), a sign, a `0x` prefix (and
//! one `_` after it), single `_` between digits, and any Unicode decimal digit (category Nd).

use mm_base::{py, pyjson};
use serde_json::Value;

/// `str(uuid.UUID(text))`, or `None` where Python raises `ValueError`.
pub fn canonical(text: &str) -> Option<String> {
    let h = text.replace("urn:", "").replace("uuid:", "");
    let h = h.trim_matches(|c| c == '{' || c == '}').replace('-', "");
    if h.chars().count() != 32 {
        return None;
    }
    // int(h, 16): exact at any size; UUID refuses a value outside 0 <= v < 2**128.
    let value = py::int_parse(&h, 16)?;
    let value = match &value {
        Value::Number(n) => pyjson::number_text(n).parse::<u128>().ok()?,
        _ => return None,
    };
    Some(format_uuid(value))
}

/// True when `text` is already the canonical form (`str(uuid.UUID(text)) == text`).
pub fn is_canonical(text: &str) -> bool {
    // Only the canonical form can equal the output, and the canonical form always parses.
    let b = text.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, &c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            _ => c.is_ascii_digit() || (b'a'..=b'f').contains(&c),
        })
}

/// The 8-4-4-4-12 lower-case form of a 128-bit value.
fn format_uuid(v: u128) -> String {
    let h = format!("{v:032x}");
    let mut out = String::with_capacity(36);
    for (i, c) in h.chars().enumerate() {
        if matches!(i, 8 | 12 | 16 | 20) {
            out.push('-');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_forms() {
        let c = "12345678-1234-5678-1234-567812345678";
        for text in [
            "{12345678-1234-5678-1234-567812345678}",
            "12345678123456781234567812345678",
            "urn:uuid:12345678-1234-5678-1234-567812345678",
            "12345678-1234-5678-1234-567812345678",
        ] {
            assert_eq!(canonical(text).as_deref(), Some(c));
        }
        assert_eq!(
            canonical("ABCDEF00-0000-0000-0000-000000000000").as_deref(),
            Some("abcdef00-0000-0000-0000-000000000000")
        );
        assert_eq!(canonical("1234"), None);
        assert!(is_canonical(c));
        assert!(!is_canonical("ABCDEF00-0000-0000-0000-000000000000"));
        assert!(!is_canonical("{12345678-1234-5678-1234-567812345678}"));
    }
}
