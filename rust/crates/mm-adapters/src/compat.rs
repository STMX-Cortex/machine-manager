// SPDX-License-Identifier: Apache-2.0
//! `json.loads(bytes)`: the encoding step (Python's `json.detect_encoding`: a BOM, else the zero-byte pattern of
//! UTF-16 or UTF-32, else UTF-8), then mm-base's shared readers (`pyjson::loads`, `pyjson::loads_strict`). The
//! number and string rules (NaN, the infinities, floats beyond the float range, lone surrogates) are only the
//! shared readers'; this file holds no JSON policy of its own. A lone surrogate in UTF-16 or UTF-32 bytes does
//! not decode (Python's `surrogatepass` keeps it; the port refuses it as E_JSON_UNICODE).

use mm_base::{MmError, pyjson};
use serde_json::Value;

/// `json.loads(bytes)` with Python's plain hooks: [`pyjson::loads`] after the encoding step.
pub fn loads_bytes(b: &[u8]) -> Result<Value, MmError> {
    pyjson::loads(&json_text(b)?)
}

/// The strict readers (`object_pairs_hook` refusing a repeated key, `parse_constant` refusing NaN and the
/// infinities) on bytes: [`pyjson::loads_strict`] after the encoding step.
pub fn loads_strict_bytes(b: &[u8]) -> Result<Value, MmError> {
    pyjson::loads_strict(&json_text(b)?)
}

/// The text of JSON bytes in the encoding `json.detect_encoding` finds. A surrogate code point that Python's
/// `surrogatepass` would keep is E_JSON_UNICODE (the port's rule); other bytes that do not decode are E_JSON
/// (Python's UnicodeDecodeError; the wording is the port's, PORT.md exception 2).
pub fn json_text(b: &[u8]) -> Result<String, MmError> {
    let (enc, body) = detect(b);
    let units16 = |be: bool| -> Vec<u16> {
        body.as_chunks::<2>()
            .0
            .iter()
            .map(|c| {
                if be {
                    u16::from_be_bytes(*c)
                } else {
                    u16::from_le_bytes(*c)
                }
            })
            .collect()
    };
    let units32 = |be: bool| -> Vec<u32> {
        body.as_chunks::<4>()
            .0
            .iter()
            .map(|c| {
                if be {
                    u32::from_be_bytes(*c)
                } else {
                    u32::from_le_bytes(*c)
                }
            })
            .collect()
    };
    let is_surrogate = |u: u32| (0xd800..=0xdfff).contains(&u);
    let (decoded, surrogate, name) = match enc {
        Enc::Utf8 => match std::str::from_utf8(body) {
            Ok(t) => (Some(t.to_string()), false, "utf-8"),
            // ED A0..BF xx is a UTF-8-encoded surrogate, which surrogatepass accepts
            Err(_) => (
                None,
                body.windows(2).any(|w| matches!(w, [0xed, 0xa0..=0xbf])),
                "utf-8",
            ),
        },
        Enc::Utf16(be) => {
            if body.len().is_multiple_of(2) {
                match String::from_utf16(&units16(be)) {
                    Ok(t) => (Some(t), false, "utf-16"),
                    // an even length fails only for an unpaired surrogate
                    Err(_) => (None, true, "utf-16"),
                }
            } else {
                (None, false, "utf-16")
            }
        }
        Enc::Utf32(be) => {
            if body.len().is_multiple_of(4) {
                let u = units32(be);
                match u
                    .iter()
                    .map(|x| char::from_u32(*x))
                    .collect::<Option<String>>()
                {
                    Some(t) => (Some(t), false, "utf-32"),
                    None => (
                        None,
                        u.iter().all(|x| *x <= 0x10_ffff) && u.iter().any(|x| is_surrogate(*x)),
                        "utf-32",
                    ),
                }
            } else {
                (None, false, "utf-32")
            }
        }
    };
    decoded.ok_or_else(|| {
        if surrogate {
            MmError::new(
                "E_JSON_UNICODE",
                "the JSON bytes hold an unpaired surrogate",
                "send valid Unicode text",
            )
        } else {
            MmError::new(
                "E_JSON",
                format!("the JSON bytes do not decode as {name}"),
                "send UTF-8 (or UTF-16, UTF-32) JSON",
            )
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Enc {
    Utf8,
    /// big-endian
    Utf16(bool),
    Utf32(bool),
}

/// `json.detect_encoding(b)`: the encoding and the body after a BOM.
fn detect(b: &[u8]) -> (Enc, &[u8]) {
    let starts = |p: &[u8]| b.starts_with(p);
    let rest = |n: usize| b.get(n..).unwrap_or_default();
    if starts(&[0, 0, 0xfe, 0xff]) {
        return (Enc::Utf32(true), rest(4));
    }
    if starts(&[0xff, 0xfe, 0, 0]) {
        return (Enc::Utf32(false), rest(4));
    }
    if starts(&[0xfe, 0xff]) {
        return (Enc::Utf16(true), rest(2));
    }
    if starts(&[0xff, 0xfe]) {
        return (Enc::Utf16(false), rest(2));
    }
    if starts(&[0xef, 0xbb, 0xbf]) {
        return (Enc::Utf8, rest(3));
    }
    let at = |i: usize| b.get(i).copied().unwrap_or(0);
    if b.len() >= 4 {
        if at(0) == 0 {
            return (
                if at(1) != 0 {
                    Enc::Utf16(true)
                } else {
                    Enc::Utf32(true)
                },
                b,
            );
        }
        if at(1) == 0 {
            return (
                if at(2) != 0 || at(3) != 0 {
                    Enc::Utf16(false)
                } else {
                    Enc::Utf32(false)
                },
                b,
            );
        }
    } else if b.len() == 2 {
        if at(0) == 0 {
            return (Enc::Utf16(true), b);
        }
        if at(1) == 0 {
            return (Enc::Utf16(false), b);
        }
    }
    (Enc::Utf8, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodings_and_shared_rules() {
        assert_eq!(loads_bytes(b"{\"a\": 1}").unwrap()["a"], 1);
        assert_eq!(loads_bytes(b"\xef\xbb\xbf[2]").unwrap()[0], 2);
        let utf16le: Vec<u8> = "[3]".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(loads_bytes(&utf16le).unwrap()[0], 3);
        // a lone surrogate in UTF-16 bytes, a lone surrogate escape, NaN: refused, never repaired
        let lone: Vec<u8> = [0x5b_u16, 0xd800, 0x5d]
            .iter()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        assert_eq!(loads_bytes(&lone).unwrap_err().code, "E_JSON_UNICODE");
        assert_eq!(
            loads_bytes(br#"["\ud800"]"#).unwrap_err().code,
            "E_JSON_UNICODE"
        );
        assert_eq!(loads_bytes(b"[NaN]").unwrap_err().code, "E_JSON_NUMBER");
        assert_eq!(
            loads_strict_bytes(b"[NaN]").unwrap_err().code,
            "E_JSON_CONSTANT"
        );
        assert_eq!(
            loads_strict_bytes(br#"{"a":1,"a":2}"#).unwrap_err().code,
            "E_JSON_DUPLICATE"
        );
        assert_eq!(loads_bytes(b"\xff").unwrap_err().code, "E_JSON");
        assert_eq!(
            loads_bytes(b"[\"\xed\xa0\x80\"]").unwrap_err().code,
            "E_JSON_UNICODE"
        );
    }
}
