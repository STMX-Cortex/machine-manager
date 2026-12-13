// SPDX-License-Identifier: Apache-2.0
//! Python's `json.dumps` and `json.loads`, byte for byte (PORT.md: never write a file or an output line with
//! `serde_json::to_string`).
//!
//!
//! Numbers (PORT.md, JSON numbers): serde_json runs with `arbitrary_precision`, so an integer keeps its exact
//! decimal text at any size, and the kind (int or float) is the text's form: a float has `.`, `e` or `E`. Use
//! [`is_int`], [`number_text`], [`number_to_f64`], [`number_to_i64`], [`int_value`] and [`float_value`]; never
//! format an integer through f64. A `Value` cannot hold NaN or an infinity: `loads` rejects `NaN`, `Infinity`,
//! `-Infinity` and a float token beyond the float range with E_JSON_NUMBER, and an unpaired surrogate escape with
//! E_JSON_UNICODE (Python accepts both; these are the port's two explicit input restrictions).

use std::collections::BTreeMap;

use serde_json::{Map, Number, Value};

use crate::MmError;
use crate::py;

/// The arguments of `json.dumps` that machine-manager uses. `Default` is `json.dumps(v)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpOpts {
    pub ensure_ascii: bool,
    pub sort_keys: bool,
    /// `indent=n`: a new line and n spaces per level (0 = new lines only).
    pub indent: Option<usize>,
    /// `separators=(item, key)`; None = Python's default (`", "`/`": "`, or `","`/`": "` with an indent).
    pub separators: Option<(String, String)>,
}

impl Default for DumpOpts {
    fn default() -> DumpOpts {
        DumpOpts {
            ensure_ascii: true,
            sort_keys: false,
            indent: None,
            separators: None,
        }
    }
}

impl DumpOpts {
    /// `json.dumps(v, sort_keys=True)`.
    pub fn sorted() -> DumpOpts {
        DumpOpts {
            sort_keys: true,
            ..DumpOpts::default()
        }
    }

    /// `json.dumps(v, indent=n)`.
    pub fn indented(n: usize) -> DumpOpts {
        DumpOpts {
            indent: Some(n),
            ..DumpOpts::default()
        }
    }

    /// `json.dumps(v, separators=(",", ":"))` (compact).
    pub fn compact() -> DumpOpts {
        DumpOpts {
            separators: Some((",".to_string(), ":".to_string())),
            ..DumpOpts::default()
        }
    }
}

/// `json.dumps(v, ...)` exactly.
pub fn dumps(v: &Value, opts: &DumpOpts) -> String {
    let (item, key) = match &opts.separators {
        Some((i, k)) => (i.as_str(), k.as_str()),
        None if opts.indent.is_some() => (",", ": "),
        None => (", ", ": "),
    };
    let mut out = String::new();
    let enc = Encoder { opts, item, key };
    enc.value(v, 0, &mut out);
    out
}

/// `json.dumps(v)`.
pub fn dumps_default(v: &Value) -> String {
    dumps(v, &DumpOpts::default())
}

/// `json.dumps(v, sort_keys=True)`.
pub fn dumps_sorted(v: &Value) -> String {
    dumps(v, &DumpOpts::sorted())
}

struct Encoder<'a> {
    opts: &'a DumpOpts,
    item: &'a str,
    key: &'a str,
}

impl Encoder<'_> {
    fn newline(&self, level: usize, out: &mut String) {
        if let Some(n) = self.opts.indent {
            out.push('\n');
            out.push_str(&" ".repeat(n.saturating_mul(level)));
        }
    }

    fn value(&self, v: &Value, level: usize, out: &mut String) {
        match v {
            Value::Null => out.push_str("null"),
            Value::Bool(true) => out.push_str("true"),
            Value::Bool(false) => out.push_str("false"),
            Value::Number(n) => out.push_str(&number(n)),
            Value::String(s) => string(s, self.opts.ensure_ascii, out),
            Value::Array(a) => {
                if a.is_empty() {
                    out.push_str("[]");
                    return;
                }
                out.push('[');
                let inner = level.saturating_add(1);
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push_str(self.item);
                    }
                    self.newline(inner, out);
                    self.value(x, inner, out);
                }
                self.newline(level, out);
                out.push(']');
            }
            Value::Object(m) => {
                if m.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push('{');
                let inner = level.saturating_add(1);
                let mut items: Vec<(&String, &Value)> = m.iter().collect();
                if self.opts.sort_keys {
                    items.sort_by(|a, b| a.0.cmp(b.0));
                }
                for (i, (k, x)) in items.into_iter().enumerate() {
                    if i > 0 {
                        out.push_str(self.item);
                    }
                    self.newline(inner, out);
                    string(k, self.opts.ensure_ascii, out);
                    out.push_str(self.key);
                    self.value(x, inner, out);
                }
                self.newline(level, out);
                out.push('}');
            }
        }
    }
}

/// A JSON number as Python writes it: an int as its exact decimal text, a float as `float.__repr__`.
fn number(n: &Number) -> String {
    if is_int(n) {
        return normal_int_text(n.as_str());
    }
    float_text(n.as_str().parse::<f64>().unwrap_or(f64::NAN))
}

// ------------------------------------------------------------------------------------------------ numbers

/// Python's limit for a str to int conversion (`sys.int_info.default_max_str_digits`).
pub const INT_MAX_STR_DIGITS: usize = 4300;

/// The number is a Python int (its text has no `.`, `e` or `E`), whatever its size.
pub fn is_int(n: &Number) -> bool {
    !n.as_str().contains(['.', 'e', 'E'])
}

/// The number is a Python float.
pub fn is_float(n: &Number) -> bool {
    !is_int(n)
}

/// A `Value` that is a JSON number of int kind (not a bool).
pub fn value_is_int(v: &Value) -> bool {
    matches!(v, Value::Number(n) if is_int(n))
}

fn normal_int_text(t: &str) -> String {
    // "-0" (a JSON token Python reads as 0); no other int text needs a change
    if t.strip_prefix('-')
        .is_some_and(|d| d.bytes().all(|b| b == b'0'))
    {
        "0".to_string()
    } else {
        t.to_string()
    }
}

/// Python `str(n)`: an int as its exact decimal text, a float as `float.__repr__`.
pub fn number_text(n: &Number) -> String {
    if is_int(n) {
        normal_int_text(n.as_str())
    } else {
        py::float_repr(n.as_str().parse::<f64>().unwrap_or(f64::NAN))
    }
}

fn number_error(what: String) -> MmError {
    MmError::new(
        "E_JSON_NUMBER",
        what,
        "use a finite number in the float range",
    )
}

/// Python `float(n)`: an int to the nearest float; E_JSON_NUMBER where Python raises OverflowError (an int too
/// large for a float).
pub fn number_to_f64(n: &Number) -> Result<f64, MmError> {
    match n.as_str().parse::<f64>() {
        Ok(f) if f.is_finite() => Ok(f),
        _ if is_int(n) => Err(number_error(
            "int too large to convert to float".to_string(),
        )),
        _ => Err(number_error(format!(
            "number out of the float range: {}",
            n.as_str()
        ))),
    }
}

/// An int-kind number as i64: E_RANGE beyond the i64 range, E_TYPE for a float.
pub fn number_to_i64(n: &Number) -> Result<i64, MmError> {
    if !is_int(n) {
        return Err(MmError::new(
            "E_TYPE",
            format!("{} is not an int", number_text(n)),
            "give a whole number",
        ));
    }
    n.as_str().parse::<i64>().map_err(|_| {
        MmError::new(
            "E_RANGE",
            format!("{} is out of the 64-bit range", n.as_str()),
            "give a smaller whole number",
        )
    })
}

/// An int value.
pub fn int_value(i: i64) -> Value {
    Value::Number(i.into())
}

/// An int value from its decimal text (`-?[0-9]+`, any size): E_JSON_NUMBER for another text.
pub fn int_value_from_text(text: &str) -> Result<Value, MmError> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(number_error(format!("not an integer: {text}")));
    }
    let trimmed = digits.trim_start_matches('0');
    let body = if trimmed.is_empty() { "0" } else { trimmed };
    let canon = if text.starts_with('-') && body != "0" {
        format!("-{body}")
    } else {
        body.to_string()
    };
    serde_json::from_str::<Number>(&canon)
        .map(Value::Number)
        .map_err(|e| number_error(format!("not an integer: {text}: {e}")))
}

/// A float value: E_JSON_NUMBER for NaN and the infinities (a `Value` cannot hold them; never write null).
pub fn float_value(f: f64) -> Result<Value, MmError> {
    Number::from_f64(f).map(Value::Number).ok_or_else(|| {
        number_error(format!(
            "{} is not a supported JSON number",
            py::float_repr(f)
        ))
    })
}

/// A float as `json.dumps` writes it (`NaN`, `Infinity`, `-Infinity` for the non-finite ones).
pub fn float_text(f: f64) -> String {
    if f.is_nan() {
        "NaN".to_string()
    } else if f.is_infinite() {
        if f > 0.0 { "Infinity" } else { "-Infinity" }.to_string()
    } else {
        py::float_repr(f)
    }
}

/// A JSON string as `json.dumps` writes it (`ensure_ascii`: every character outside space..~ as `\uXXXX`).
fn string(s: &str, ensure_ascii: bool, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if u32::from(c) < 0x20 => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c if ensure_ascii && u32::from(c) > 0x7e => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `json.dumps(s)` of one string.
pub fn quote(s: &str) -> String {
    let mut out = String::new();
    string(s, true, &mut out);
    out
}

// ------------------------------------------------------------------------------------------------ loads

/// Python's limit of nesting (its recursion limit; Python raises RecursionError there).
const MAX_DEPTH: usize = 900;

/// `json.loads(text)`: what Python accepts (NaN, Infinity, -Infinity; the last of a repeated key wins, in the
/// place of the first). The error is E_JSON with Python's message: `Expecting value: line 1 column 1 (char 0)`.
pub fn loads(text: &str) -> Result<Value, MmError> {
    parse(text, Mode::Plain).map(|(v, _)| v)
}

/// The strict reader of mmnotify, mmnotify_send, mmfleet, mmprometheus and mmstorage_linux: `json.loads(text,
/// object_pairs_hook=<refuse a repeated key>, parse_constant=<refuse NaN, Infinity, -Infinity>)`, with the port's
/// number and string rule (exact integers; E_JSON_NUMBER for a float token beyond the float range, which Python
/// reads as an infinity; E_JSON_UNICODE for an unpaired surrogate).
///
/// The errors come in Python's order: a constant fails where it stands (`parse_constant` runs at once); a
/// repeated key fails when its object closes (`object_pairs_hook` runs after the `}`), so a syntax error or a
/// constant later in the same object comes first. The codes:
///
/// - E_JSON_DUPLICATE `duplicate key` (the hook's ValueError),
/// - E_JSON_CONSTANT `nonfinite number` (the parse_constant ValueError),
/// - E_JSON, E_JSON_NUMBER, E_JSON_UNICODE as in [`loads`].
///
/// The two texts are mmnotify's; a reader with another text (mmfleet `status has duplicate JSON keys`,
/// mmprometheus `duplicate JSON key`, mmstorage_linux `nonfinite JSON`) maps the code to it.
pub fn loads_strict(text: &str) -> Result<Value, MmError> {
    parse(text, Mode::Strict).map(|(v, _)| v)
}

/// `json.loads(text, parse_float=Decimal, parse_int=Decimal)` (the GitHub billing reader, ad_ci_github): the parser
/// of [`loads`] (the same E_JSON texts and positions, the BOM error, the depth limit, the last repeated key wins in
/// the first's place), but every number token, int or float, is a `Number` with the token's exact decimal: every
/// digit as written (`0.10`, `7.50`, `-0`, `4.987e-06`); `1e400` and an int of more than 4300 digits are accepted
/// (a Decimal has no float range and no digit limit). The one spelling change is serde_json's: an exponent is
/// written `e` with its sign (`1E5` -> `1e+5`, `-1e5` -> `-1e+5`), the same Decimal (coefficient and exponent;
/// Python's `str(Decimal("1E5"))` is `1E+5`). The public serde_json API cannot hold the original spelling. NaN, Infinity and -Infinity are E_JSON_NUMBER (the port's JSON rule; Python
/// gives a float there); a lone surrogate is E_JSON_UNICODE, as in [`loads`].
///
/// A caller reads a number's exact token with [`decimal_text`] and parses it as a decimal; never through f64, and
/// not with [`number_text`], which gives Python's `str` of an int or a float (`0.10` -> `0.1`, `1e400` -> `inf`).
/// `Value ==` compares the token text (`0.10` is not `0.1`). Python's `json.dumps` refuses a Decimal; [`dumps`]
/// writes such a value as a float, so do not write it back out.
pub fn loads_decimal(text: &str) -> Result<Value, MmError> {
    parse(text, Mode::Decimal).map(|(v, _)| v)
}

/// `_usage_json(text)` of adapters/ad_deliver_claude.py: `json.loads(text, parse_int=number, parse_float=number,
/// parse_constant=number)`, where `number` gives NaN for a number Python cannot hold as a finite value ("keep
/// unconvertible JSON numbers local to their usage value"). The parser of [`loads`] (the same errors, positions,
/// depth limit, last repeated key wins in the first's place), except that such a number becomes `Value::Null` at
/// its place and its JSON Pointer (RFC 6901: `/codex_5h/used_percent`, `/rows/2`, `~0` for `~`, `~1` for `/`; the
/// whole text is `""`) is added to the list, in text order. The numbers that Python's `number` maps to NaN:
///
/// - the constants `NaN`, `Infinity`, `-Infinity`;
/// - a float token beyond the float range (`1e400`; a tiny one is 0.0 and stays);
/// - an int token of more than 4300 digits (Python's int-string limit), or one beyond the float range
///   (`math.isfinite(int)` raises OverflowError from 2**1024 - 2**970 up).
///
/// Valid ints stay exact, valid floats are floats. Syntax errors and lone surrogates stay errors (E_JSON,
/// E_JSON_UNICODE). A value that a later repeated key replaces takes its pointers out of the list.
///
/// The caller MUST treat every listed pointer as an invalid number (Python's NaN: `math.isfinite` false), never as
/// a missing value or JSON null. This is an explicit, listed replacement for a value a `Value` cannot hold, not
/// the silent repair that PORT.md forbids.
pub fn loads_local_numbers(text: &str) -> Result<(Value, Vec<String>), MmError> {
    parse(text, Mode::Local)
}

/// A bound on what [`loads_listing_nonfinite`] keeps (R6 fix 6): at most this many bytes of listed pointers (each
/// pointer as read, also one that a repeated key replaces later) ...
pub const LISTED_BYTES_MAX: usize = 1 << 20;
/// ... and at most this many listed numbers; over either it is E_JSON_LIMIT (a document the caller refuses).
pub const LISTED_COUNT_MAX: usize = 200_000;

/// Python's plain `json.loads(text)` where it gives a non-finite float (`NaN`, `Infinity`, `-Infinity`, `1e400`):
/// such a float becomes `Value::Null` at its place and its JSON Pointer is listed, as in [`loads_local_numbers`]
/// (the same pointer rules, a repeated key drops the replaced value's pointers). Everything else is [`loads`]: an
/// int of any size up to 4300 digits stays exact, an int of more than 4300 digits is E_JSON with Python's
/// ValueError text (the whole text fails, as in Python), a lone surrogate is E_JSON_UNICODE.
///
/// Each listed pointer comes with Python's float there (NaN, inf or -inf), for Python's `str()` of it.
/// Over [`LISTED_BYTES_MAX`] or [`LISTED_COUNT_MAX`] the whole text is E_JSON_LIMIT.
/// The caller MUST treat every listed pointer as Python's non-finite float, never as a missing value or JSON null.
pub fn loads_listing_nonfinite(text: &str) -> Result<(Value, Vec<(String, f64)>), MmError> {
    parse_all(text, Mode::Listed)
}

/// [`loads`], with the whole text judged first (R7 R2-3: the deletes job's previous record, where Python's
/// `read_json` gives its default for any text that `json.loads` refuses). A value the port cannot hold (NaN,
/// Infinity, -Infinity, a float token beyond the float range, an unpaired surrogate) does not stop the scan; the
/// first one is kept, and the outcome is typed by what the scan meets first (R7 R2-9), see [`SyntaxFirstError`].
/// A complete text with nothing restricted is the value of [`loads`].
pub fn loads_syntax_first(text: &str) -> Result<Value, SyntaxFirstError> {
    syntax_first(text, MAX_DEPTH)
}

/// Why [`loads_syntax_first`] gives no value (R7 R2-9): the typed cause, so that a caller never matches an error's
/// code or text. Each carries the error that [`loads`] would give for it (the same code, text, fix and position).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyntaxFirstError {
    /// Python's `json.loads` refuses the text: the scan met a syntax error (E_JSON with Python's ValueError text)
    /// before any resource limit. A value the port cannot hold before it does not matter.
    Malformed(MmError),
    /// The whole text is complete JSON that Python accepts, with a value the port cannot hold: the FIRST such value's
    /// E_JSON_NUMBER or E_JSON_UNICODE.
    Restricted(MmError),
    /// The scan met the parser's resource limit (the depth limit, Python's RecursionError at the port's limit) before
    /// any syntax error, so whether Python accepts the text is not known. The error is the first value the port
    /// cannot hold, when one came before the limit, else the limit's own E_JSON.
    Limit(MmError),
}

/// [`loads_syntax_first`] with a depth limit of `max_depth` open containers (the test seam of R2-9: a small limit
/// orders a limit against a syntax error and a restricted value without a deep text).
fn syntax_first(text: &str, max_depth: usize) -> Result<Value, SyntaxFirstError> {
    let chars: Vec<char> = text.chars().collect();
    if let Err(e) = no_bom(&chars) {
        return Err(SyntaxFirstError::Malformed(e));
    }
    let mut p = Parser::new(&chars, Mode::SyntaxFirst, max_depth);
    match p.document() {
        // R2-10: the first restricted value's error is built here, once, and only when it is returned; R2-14: so is
        // the depth limit's own (the scan's Err at the depth stop is only its end, never returned)
        Err(e) => match p.limit {
            Some(at) => Err(SyntaxFirstError::Limit(match p.deferred.take() {
                Some(r) => p.restriction_error(r),
                None => p.depth_error(at),
            })),
            None => Err(SyntaxFirstError::Malformed(e)),
        },
        Ok(v) => match p.deferred.take() {
            Some(r) => Err(SyntaxFirstError::Restricted(p.restriction_error(r))),
            None => Ok(v),
        },
    }
}

/// The decimal text of a number from [`loads_decimal`] (`0.10`, `-1e+5`, `1e+400`), for a decimal parser.
pub fn decimal_text(n: &Number) -> &str {
    n.as_str()
}

/// The reader variants on the one parser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// [`loads`].
    Plain,
    /// [`loads_strict`]: refuse a repeated key and the constants with Python's strict readers' errors.
    Strict,
    /// [`loads_decimal`]: each number keeps its exact decimal text.
    Decimal,
    /// [`loads_local_numbers`]: an unconvertible number is null at its place, and its pointer is listed.
    Local,
    /// [`loads_listing_nonfinite`]: a non-finite float is null at its place, and its pointer is listed.
    Listed,
    /// [`loads_syntax_first`]: [`Mode::Plain`], but the first value the port cannot hold is kept and the text is
    /// read on; [`syntax_first`] types the outcome ([`SyntaxFirstError`]).
    SyntaxFirst,
}

/// A value the port cannot hold, with only what builds its error later (R7 R2-10: Mode::SyntaxFirst keeps the
/// first one and builds its text and line/column once, at the end; the other modes build it at once).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Restriction {
    /// `NaN`, `Infinity` or `-Infinity` at `at` (`msg`: its error's message).
    Constant { msg: &'static str, at: usize },
    /// A float token beyond the float range: the chars `at..end`.
    Overflow { at: usize, end: usize },
    /// The unpaired surrogate `u`, its escape at `at`.
    Surrogate { u: u32, at: usize },
}

/// An open container of the parser's heap stack (no recursion: any depth up to MAX_DEPTH on a small stack).
enum Frame {
    /// The items so far; the next item's index is their count.
    Array(Vec<Value>),
    /// The members so far, the key of the value being read, and whether a key repeated (loads_strict).
    Object {
        map: Map<String, Value>,
        key: String,
        repeated: bool,
    },
}

/// The R7 parser unit controls' counters (R2-10, R2-11, R2-13 to R2-15), per test thread.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Built {
    /// Diagnostics built with a line and column ([`Parser::err`]).
    diagnostics: usize,
    /// Pointers built ([`pointer`]).
    pointers: usize,
    /// Descendant prefixes (`<pointer>/`) built for a removal, and each copy of one ([`Parser::drop_below`]).
    prefixes: usize,
    /// Pointer lengths counted ([`pointer_len`]).
    lengths: usize,
}

#[cfg(test)]
const BUILT_NONE: Built = Built {
    diagnostics: 0,
    pointers: 0,
    prefixes: 0,
    lengths: 0,
};

#[cfg(test)]
thread_local! {
    static BUILT: std::cell::Cell<Built> = const { std::cell::Cell::new(BUILT_NONE) };
}

/// Count one construction or evaluation on this thread's [`Built`] counters.
#[cfg(test)]
fn note(count: impl FnOnce(&mut Built) -> &mut usize) {
    BUILT.with(|b| {
        let mut c = b.get();
        let n = count(&mut c);
        *n = n.saturating_add(1);
        b.set(c);
    });
}

/// The RFC 6901 pointer of the value being read: one `/segment` per open container.
fn pointer(stack: &[Frame]) -> String {
    #[cfg(test)]
    note(|b| &mut b.pointers);
    let mut p = String::new();
    for f in stack {
        p.push('/');
        match f {
            Frame::Array(items) => p.push_str(&items.len().to_string()),
            Frame::Object { key, .. } => p.push_str(&key.replace('~', "~0").replace('/', "~1")),
        }
    }
    p
}

/// The exact byte length of [`pointer`]`(stack)`, counted without building it or copying a key (R7 item 3): one
/// `/` per open container, an array index in decimal, a key's UTF-8 bytes with one more byte for each `~` (`~0`)
/// and each `/` (`~1`). The root is `""` (0).
fn pointer_len(stack: &[Frame]) -> usize {
    #[cfg(test)]
    note(|b| &mut b.lengths);
    stack.iter().fold(0usize, |n, f| {
        let seg = match f {
            Frame::Array(items) => items
                .len()
                .checked_ilog10()
                .map_or(1, |d| (d as usize).saturating_add(1)),
            Frame::Object { key, .. } => key
                .len()
                .saturating_add(key.bytes().filter(|b| *b == b'~' || *b == b'/').count()),
        };
        n.saturating_add(1).saturating_add(seg)
    })
}

fn parse(text: &str, mode: Mode) -> Result<(Value, Vec<String>), MmError> {
    parse_all(text, mode).map(|(v, bad)| (v, bad.into_iter().map(|(p, _)| p).collect()))
}

/// The value, and the listed pointers with each one's float, in text order.
type Parsed = (Value, Vec<(String, f64)>);

/// Python's refusal of a text that starts with a BOM.
fn no_bom(chars: &[char]) -> Result<(), MmError> {
    if chars.first() == Some(&'\u{feff}') {
        return Err(MmError::new(
            "E_JSON",
            "Unexpected UTF-8 BOM (decode using utf-8-sig): line 1 column 1 (char 0)",
            "write valid JSON",
        ));
    }
    Ok(())
}

/// Every mode but [`Mode::SyntaxFirst`] ([`syntax_first`]).
fn parse_all(text: &str, mode: Mode) -> Result<Parsed, MmError> {
    parse_capped(text, mode, LISTED_BYTES_MAX)
}

/// [`parse_all`] with a bound of `listed_max` bytes of listed places in Mode::Listed (the test seam of R2-11: a
/// small bound instead of [`LISTED_BYTES_MAX`]; the error text stays that of the constant).
fn parse_capped(text: &str, mode: Mode, listed_max: usize) -> Result<Parsed, MmError> {
    let chars: Vec<char> = text.chars().collect();
    no_bom(&chars)?;
    let mut p = Parser::new(&chars, mode, MAX_DEPTH);
    p.listed_max = listed_max;
    let v = p.document()?;
    let mut listed: Vec<(usize, String, f64)> =
        p.bad.into_iter().map(|(k, (n, f))| (n, k, f)).collect();
    listed.sort_by_key(|(n, _, _)| *n);
    Ok((v, listed.into_iter().map(|(_, k, f)| (k, f)).collect()))
}

struct Parser<'a> {
    s: &'a [char],
    i: usize,
    mode: Mode,
    /// Mode::Local and Mode::Listed: the pointers of the numbers read as null, each with its place in the text
    /// and its float. A map: a lookup and the removal of a replaced value's pointers (a range) stay cheap.
    bad: BTreeMap<String, (usize, f64)>,
    /// The next place in the text.
    seq: usize,
    /// Mode::Listed: the bytes of every listed place so far ([`LISTED_BYTES_MAX`]).
    listed_bytes: usize,
    /// Mode::Listed: the bound on `listed_bytes`: [`LISTED_BYTES_MAX`], a smaller one only in the R2-11 unit
    /// controls.
    listed_max: usize,
    /// Mode::Local and Mode::Listed: the scalar just read was such a number (its float).
    hit: Option<f64>,
    /// Mode::SyntaxFirst: the first value the port cannot hold ([`Parser::restricted`]), its error not built.
    deferred: Option<Restriction>,
    /// The depth limit: [`MAX_DEPTH`] open containers, a smaller one only in the R2-9 unit controls.
    max_depth: usize,
    /// The scan stopped at the depth limit, at the open container at this place (R7 R2-9: a resource limit, not a
    /// syntax error; R2-14: in Mode::SyntaxFirst its diagnostic is built from this place only when it is returned).
    limit: Option<usize>,
}

impl<'a> Parser<'a> {
    fn new(s: &'a [char], mode: Mode, max_depth: usize) -> Parser<'a> {
        Parser {
            s,
            i: 0,
            mode,
            bad: BTreeMap::new(),
            seq: 0,
            listed_bytes: 0,
            listed_max: LISTED_BYTES_MAX,
            hit: None,
            deferred: None,
            max_depth,
            limit: None,
        }
    }

    /// The whole text: one value, white space around it, nothing after it.
    fn document(&mut self) -> Result<Value, MmError> {
        self.ws();
        let v = self.value()?;
        self.ws();
        if self.i < self.s.len() {
            return Err(self.err("Extra data", self.i));
        }
        Ok(v)
    }

    /// A value the port cannot hold (E_JSON_NUMBER, E_JSON_UNICODE): its error at once, or in Mode::SyntaxFirst
    /// Ok, with the first such value kept for the end of the text (the caller reads on); a later one is not
    /// built (R7 R2-10).
    fn restricted(&mut self, r: Restriction) -> Result<(), MmError> {
        if self.mode != Mode::SyntaxFirst {
            return Err(self.restriction_error(r));
        }
        if self.deferred.is_none() {
            self.deferred = Some(r);
        }
        Ok(())
    }

    /// The error of a value the port cannot hold: code, text, fix and position.
    fn restriction_error(&self, r: Restriction) -> MmError {
        match r {
            Restriction::Constant { msg, at } => self.number_err(msg, at),
            Restriction::Overflow { at, end } => {
                let text: String = self.s.get(at..end).unwrap_or(&[]).iter().collect();
                self.number_err(
                    &format!("Unsupported JSON number {text} (beyond the float range)"),
                    at,
                )
            }
            Restriction::Surrogate { u, at } => {
                let e = self.err(&format!("Unpaired surrogate \\u{u:04x}"), at);
                MmError::new(
                    "E_JSON_UNICODE",
                    e.what,
                    "write characters, or surrogates only in valid pairs",
                )
            }
        }
    }

    /// The constant `NaN`, `Infinity` or `-Infinity` (`n` chars, `msg` its error) at `start`, read as null when
    /// the port's refusal is deferred.
    fn constant(&mut self, n: usize, msg: &'static str, start: usize) -> Result<Value, MmError> {
        self.restricted(Restriction::Constant { msg, at: start })?;
        self.bump(n);
        Ok(Value::Null)
    }

    /// The depth limit met at the open container at `at` (Python's RecursionError there): its error at once, or in
    /// Mode::SyntaxFirst only its place, kept in `limit` (R7 R2-14: [`syntax_first`] builds its diagnostic only when
    /// it is the returned error). The Err given then only ends the scan; it has no text and is never returned.
    fn depth_stop(&mut self, at: usize) -> MmError {
        self.limit = Some(at);
        if self.mode == Mode::SyntaxFirst {
            return MmError::new(String::new(), String::new(), String::new());
        }
        self.depth_error(at)
    }

    /// The depth limit's error at the open container at `at` (code, text, fix and position).
    fn depth_error(&self, at: usize) -> MmError {
        self.err("maximum recursion depth exceeded", at)
    }

    fn number_err(&self, msg: &str, pos: usize) -> MmError {
        let e = self.err(msg, pos);
        MmError::new(
            "E_JSON_NUMBER",
            e.what,
            "use a finite number in the float range",
        )
    }

    fn err(&self, msg: &str, pos: usize) -> MmError {
        #[cfg(test)]
        note(|b| &mut b.diagnostics);
        let before = self.s.get(..pos).unwrap_or(self.s);
        let line = before
            .iter()
            .filter(|c| **c == '\n')
            .count()
            .saturating_add(1);
        let col = match before.iter().rposition(|c| *c == '\n') {
            Some(nl) => pos.saturating_sub(nl),
            None => pos.saturating_add(1),
        };
        MmError::new(
            "E_JSON",
            format!("{msg}: line {line} column {col} (char {pos})"),
            "write valid JSON",
        )
    }

    fn peek(&self) -> Option<char> {
        self.s.get(self.i).copied()
    }

    fn at(&self, k: usize) -> Option<char> {
        self.s.get(self.i.saturating_add(k)).copied()
    }

    fn bump(&mut self, n: usize) {
        self.i = self.i.saturating_add(n);
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.bump(1);
        }
    }

    fn word(&self, w: &str) -> bool {
        w.chars().enumerate().all(|(k, c)| self.at(k) == Some(c))
    }

    /// A value at `self.i` (white space skipped), its containers on a heap stack. The order of the checks, the
    /// error texts and positions are those of the recursive scanner of Python's json (py_scanstring, _parse_object,
    /// _parse_array); depth MAX_DEPTH + 1 is its RecursionError.
    fn value(&mut self) -> Result<Value, MmError> {
        let mut stack: Vec<Frame> = Vec::new();
        loop {
            let start = self.i;
            let mut v = match self.peek() {
                Some(open @ ('{' | '[')) => {
                    if stack.len() >= self.max_depth {
                        return Err(self.depth_stop(start));
                    }
                    self.bump(1);
                    self.ws();
                    if open == '[' {
                        if self.peek() == Some(']') {
                            self.bump(1);
                            Value::Array(Vec::new())
                        } else {
                            stack.push(Frame::Array(Vec::new()));
                            continue;
                        }
                    } else if self.peek() == Some('}') {
                        self.bump(1);
                        Value::Object(Map::new())
                    } else {
                        let key = self.key()?;
                        stack.push(Frame::Object {
                            map: Map::new(),
                            key,
                            repeated: false,
                        });
                        continue;
                    }
                }
                _ => {
                    let v = self.scalar(start)?;
                    if let Some(f) = self.hit.take() {
                        if self.mode == Mode::Listed {
                            // R6 fix 6: a bound on the memory of the listed places (all reads, also replaced ones);
                            // R7 item 3: the pointer's length is counted first, and it is built only when it fits
                            self.listed_bytes =
                                self.listed_bytes.saturating_add(pointer_len(&stack));
                            if self.listed_bytes > self.listed_max || self.seq >= LISTED_COUNT_MAX {
                                return Err(MmError::new(
                                    "E_JSON_LIMIT",
                                    format!(
                                        "more than {LISTED_COUNT_MAX} non-finite numbers or {} MiB of their places",
                                        LISTED_BYTES_MAX >> 20
                                    ),
                                    "write fewer non-finite numbers",
                                ));
                            }
                        }
                        let at = pointer(&stack);
                        self.bad.insert(at, (self.seq, f));
                        self.seq = self.seq.saturating_add(1);
                    }
                    v
                }
            };
            // v is complete: give it to the open containers, closing those that end here
            loop {
                let Some(top) = stack.last_mut() else {
                    return Ok(v);
                };
                let mut replaced = false;
                let closed = match top {
                    Frame::Array(items) => {
                        items.push(v);
                        self.ws();
                        match self.peek() {
                            Some(']') => {
                                self.bump(1);
                                true
                            }
                            Some(',') => {
                                let comma = self.i;
                                self.bump(1);
                                self.ws();
                                if self.peek() == Some(']') {
                                    return Err(self
                                        .err("Illegal trailing comma before end of array", comma));
                                }
                                false
                            }
                            _ => return Err(self.err("Expecting ',' delimiter", self.i)),
                        }
                    }
                    Frame::Object { map, key, repeated } => {
                        *repeated |= map.insert(std::mem::take(key), v).is_some();
                        self.ws();
                        match self.peek() {
                            Some('}') => {
                                self.bump(1);
                                if *repeated && self.mode == Mode::Strict {
                                    return Err(MmError::new(
                                        "E_JSON_DUPLICATE",
                                        "duplicate key",
                                        "write each key of an object once",
                                    ));
                                }
                                true
                            }
                            Some(',') => {
                                let comma = self.i;
                                self.bump(1);
                                self.ws();
                                if self.peek() == Some('}') {
                                    return Err(self.err(
                                        "Illegal trailing comma before end of object",
                                        comma,
                                    ));
                                }
                                *key = self.key()?;
                                replaced = map.contains_key(key.as_str());
                                false
                            }
                            _ => return Err(self.err("Expecting ',' delimiter", self.i)),
                        }
                    }
                };
                if !closed {
                    // a repeated key: the earlier value's pointers go now, before its replacement is read
                    // (R6 fix 5: never by a saved place that a nested repeated key could move). R7 R2-11: in
                    // Mode::Listed every listed pointer is at most `listed_max` bytes (the sum of all of them is),
                    // so none is at or below a longer prefix: its length is counted first, and it is not built.
                    // R2-15: the length is counted only for a key that replaces a value. R2-13: a prefix of
                    // exactly `listed_max` bytes has no listed pointer below it (each one is longer), so only
                    // its own entry goes, and no `<prefix>/` is built.
                    if replaced {
                        match self.mode {
                            Mode::Local => self.drop_below(&pointer(&stack), true),
                            Mode::Listed => {
                                let len = pointer_len(&stack);
                                if len <= self.listed_max {
                                    self.drop_below(&pointer(&stack), len < self.listed_max);
                                }
                            }
                            _ => {}
                        }
                    }
                    break;
                }
                v = match stack.pop() {
                    Some(Frame::Array(items)) => Value::Array(items),
                    Some(Frame::Object { map, .. }) => Value::Object(map),
                    None => Value::Null, // not reached: the stack had a top
                };
            }
        }
    }

    /// Remove the listed pointers of the value at `at`: the pointer itself, and with `descendants` every one below
    /// it (a range of the sorted map).
    fn drop_below(&mut self, at: &str, descendants: bool) {
        self.bad.remove(at);
        if !descendants {
            return;
        }
        let below = format!("{at}/");
        #[cfg(test)]
        note(|b| &mut b.prefixes);
        let from = below.clone();
        #[cfg(test)]
        note(|b| &mut b.prefixes);
        let gone: Vec<String> = self
            .bad
            .range(from..)
            .take_while(|(k, _)| k.starts_with(&below))
            .map(|(k, _)| k.clone())
            .collect();
        for k in gone {
            self.bad.remove(&k);
        }
    }

    /// An object member's key and its `:` (at a `"`), white space after it skipped.
    fn key(&mut self) -> Result<String, MmError> {
        if self.peek() != Some('"') {
            return Err(self.err("Expecting property name enclosed in double quotes", self.i));
        }
        let kstart = self.i;
        self.bump(1);
        let key = self.string(kstart)?;
        self.ws();
        if self.peek() != Some(':') {
            return Err(self.err("Expecting ':' delimiter", self.i));
        }
        self.bump(1);
        self.ws();
        Ok(key)
    }

    /// A value that is not a container, at `start`.
    fn scalar(&mut self, start: usize) -> Result<Value, MmError> {
        match self.peek() {
            Some('"') => {
                self.bump(1);
                Ok(Value::String(self.string(start)?))
            }
            Some('n') if self.word("null") => {
                self.bump(4);
                Ok(Value::Null)
            }
            Some('t') if self.word("true") => {
                self.bump(4);
                Ok(Value::Bool(true))
            }
            Some('f') if self.word("false") => {
                self.bump(5);
                Ok(Value::Bool(false))
            }
            Some('N' | 'I' | '-')
                if matches!(self.mode, Mode::Strict | Mode::Local | Mode::Listed) =>
            {
                let n = ["NaN", "Infinity", "-Infinity"]
                    .iter()
                    .find(|w| self.word(w))
                    .map(|w| w.len());
                match (n, self.mode) {
                    (Some(_), Mode::Strict) => Err(MmError::new(
                        "E_JSON_CONSTANT",
                        "nonfinite number",
                        "write a finite number",
                    )),
                    (Some(n), _) => {
                        let f = match n {
                            3 => f64::NAN,
                            8 => f64::INFINITY,
                            _ => f64::NEG_INFINITY,
                        };
                        self.bump(n);
                        self.hit = Some(f);
                        Ok(Value::Null)
                    }
                    (None, _) if self.peek() == Some('-') => self.number(start),
                    (None, _) => Err(self.err("Expecting value", start)),
                }
            }
            Some('N') if self.word("NaN") => self.constant(3, "Unsupported JSON number NaN", start),
            Some('I') if self.word("Infinity") => {
                self.constant(8, "Unsupported JSON number Infinity", start)
            }
            Some('-') if self.word("-Infinity") => {
                self.constant(9, "Unsupported JSON number -Infinity", start)
            }
            Some(c) if c == '-' || c.is_ascii_digit() => self.number(start),
            _ => Err(self.err("Expecting value", start)),
        }
    }

    fn hex4(&self, at: usize) -> Option<u32> {
        let mut v: u32 = 0;
        for k in 0..4 {
            let d = self.s.get(at.saturating_add(k))?.to_digit(16)?;
            v = v.checked_mul(16)?.checked_add(d)?;
        }
        Some(v)
    }

    /// The rest of a string after its opening quote (at `start`).
    fn string(&mut self, start: usize) -> Result<String, MmError> {
        let mut out = String::new();
        loop {
            let Some(c) = self.peek() else {
                return Err(self.err("Unterminated string starting at", start));
            };
            match c {
                '"' => {
                    self.bump(1);
                    return Ok(out);
                }
                '\\' => {
                    let esc_at = self.i;
                    match self.at(1) {
                        Some('"') => out.push('"'),
                        Some('\\') => out.push('\\'),
                        Some('/') => out.push('/'),
                        Some('b') => out.push('\u{8}'),
                        Some('f') => out.push('\u{c}'),
                        Some('n') => out.push('\n'),
                        Some('r') => out.push('\r'),
                        Some('t') => out.push('\t'),
                        Some('u') => {
                            let Some(u) = self.hex4(esc_at.saturating_add(2)) else {
                                return Err(
                                    self.err("Invalid \\uXXXX escape", esc_at.saturating_add(1))
                                );
                            };
                            self.bump(6);
                            if (0xd800..0xdc00).contains(&u)
                                && self.peek() == Some('\\')
                                && self.at(1) == Some('u')
                                && let Some(lo) = self.hex4(self.i.saturating_add(2))
                                && (0xdc00..0xe000).contains(&lo)
                            {
                                let cp = 0x10000u32
                                    .saturating_add((u.saturating_sub(0xd800)) << 10)
                                    .saturating_add(lo.saturating_sub(0xdc00));
                                out.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
                                self.bump(6);
                                continue;
                            }
                            // an unpaired surrogate: Python keeps it; a Rust string cannot hold it, and a
                            // replacement could merge two keys (PORT.md: rejected, never repaired)
                            match char::from_u32(u) {
                                Some(c) => out.push(c),
                                None => {
                                    self.restricted(Restriction::Surrogate { u, at: esc_at })?;
                                    // Mode::SyntaxFirst reads on; this string is never returned
                                    out.push('\u{fffd}');
                                }
                            }
                            continue;
                        }
                        Some(_) => return Err(self.err("Invalid \\escape", esc_at)),
                        None => return Err(self.err("Unterminated string starting at", start)),
                    }
                    self.bump(2);
                }
                c if u32::from(c) < 0x20 => {
                    return Err(self.err("Invalid control character at", self.i));
                }
                c => {
                    out.push(c);
                    self.bump(1);
                }
            }
        }
    }

    fn digits(&mut self) -> usize {
        let from = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.bump(1);
        }
        self.i.saturating_sub(from)
    }

    fn number(&mut self, start: usize) -> Result<Value, MmError> {
        if self.peek() == Some('-') {
            self.bump(1);
        }
        match self.peek() {
            Some('0') => self.bump(1),
            Some(c) if c.is_ascii_digit() => {
                self.digits();
            }
            _ => return Err(self.err("Expecting value", start)),
        }
        let mut float = false;
        if self.peek() == Some('.') && self.at(1).is_some_and(|c| c.is_ascii_digit()) {
            self.bump(1);
            self.digits();
            float = true;
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            let save = self.i;
            self.bump(1);
            if matches!(self.peek(), Some('+' | '-')) {
                self.bump(1);
            }
            if self.digits() == 0 {
                self.i = save;
            } else {
                float = true;
            }
        }
        let text: String = self.s.get(start..self.i).unwrap_or(&[]).iter().collect();
        if self.mode == Mode::Decimal {
            return serde_json::from_str::<Number>(&text)
                .map(Value::Number)
                .map_err(|e| {
                    self.number_err(&format!("Unsupported JSON number {text} ({e})"), start)
                });
        }
        if self.mode == Mode::Local {
            // Python's number(): NaN for what int() / float() cannot hold as a finite value
            let n = text.trim_start_matches('-').len();
            let f: f64 = text.parse().unwrap_or(f64::NAN);
            if (!float && n > INT_MAX_STR_DIGITS) || !f.is_finite() {
                self.hit = Some(f);
                return Ok(Value::Null);
            }
            return if float {
                float_value(f)
            } else {
                int_value_from_text(&text)
            };
        }
        if !float {
            let n = text.trim_start_matches('-').len();
            if n > INT_MAX_STR_DIGITS {
                return Err(MmError::new(
                    "E_JSON",
                    format!(
                        "Exceeds the limit ({INT_MAX_STR_DIGITS} digits) for integer string conversion: value has {n} \
                     digits; use sys.set_int_max_str_digits() to increase the limit"
                    ),
                    "write a shorter integer",
                ));
            }
            return int_value_from_text(&text);
        }
        let f: f64 = text.parse().unwrap_or(f64::NAN);
        if !f.is_finite() && self.mode == Mode::Listed {
            self.hit = Some(f);
            return Ok(Value::Null);
        }
        if !f.is_finite() {
            self.restricted(Restriction::Overflow {
                at: start,
                end: self.i,
            })?;
            return Ok(Value::Null);
        }
        float_value(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dumps_forms() {
        let v = json!({"b": 1, "a": [1.0, 0.1, 1e16, "é\n\u{7f}", null, true], "c": {}});
        assert_eq!(
            dumps_default(&v),
            r#"{"b": 1, "a": [1.0, 0.1, 1e+16, "\u00e9\n\u007f", null, true], "c": {}}"#
        );
        assert_eq!(
            dumps_sorted(&v),
            r#"{"a": [1.0, 0.1, 1e+16, "\u00e9\n\u007f", null, true], "b": 1, "c": {}}"#
        );
        assert_eq!(
            dumps(&json!({"a": [1, []]}), &DumpOpts::indented(1)),
            "{\n \"a\": [\n  1,\n  []\n ]\n}"
        );
        assert_eq!(quote("😀"), r#""\ud83d\ude00""#);
        let raw = DumpOpts {
            ensure_ascii: false,
            ..DumpOpts::default()
        };
        assert_eq!(dumps(&json!("é\u{7f}\u{1}"), &raw), "\"é\u{7f}\\u0001\"");
    }

    /// Python 3.14 oracle: json.loads(t, object_pairs_hook=<refuse repeats>, parse_constant=<refuse>), with
    /// mmnotify's texts (`duplicate key`, `nonfinite number`).
    #[test]
    fn loads_strict_matches_python() {
        let ok = [
            (
                r#"{"a": 1, "b": 2.5, "c": 123456789012345678901234567890, "d": -0, "e": 1e16, "f": [1.0, -3, 1E2, 0.1e-2]}"#,
                r#"{"a": 1, "b": 2.5, "c": 123456789012345678901234567890, "d": 0, "e": 1e+16, "f": [1.0, -3, 100.0, 0.001]}"#,
            ),
            (
                r#"{"x": {"y": 1}, "y": {"x": 2}}"#,
                r#"{"x": {"y": 1}, "y": {"x": 2}}"#,
            ),
            (r#"[{"a":1},{"a":2}]"#, r#"[{"a": 1}, {"a": 2}]"#),
            ("{}", "{}"),
        ];
        for (t, want) in ok {
            assert_eq!(dumps_default(&loads_strict(t).unwrap()), want, "{t}");
        }
        let v =
            loads_strict(r#"{"big": -98765432109876543210987654321, "f": 2.5, "i": 7}"#).unwrap();
        assert!(value_is_int(&v["big"]) && value_is_int(&v["i"]) && !value_is_int(&v["f"]));
        assert_eq!(
            number_text(v["big"].as_number().unwrap()),
            "-98765432109876543210987654321"
        );
        assert_eq!(number_to_f64(v["f"].as_number().unwrap()).unwrap(), 2.5);
        assert_eq!(number_to_i64(v["i"].as_number().unwrap()).unwrap(), 7);
        let err = [
            (r#"{"a": 1, "a": 2}"#, "E_JSON_DUPLICATE", "duplicate key"),
            (
                r#"{"a": {"b": 1, "b": 2}, "c": NaN}"#,
                "E_JSON_DUPLICATE",
                "duplicate key",
            ),
            (
                r#"{"\u0061": 1, "a": 2}"#,
                "E_JSON_DUPLICATE",
                "duplicate key",
            ),
            (
                r#"{"a": 1, "a": 2, "c": NaN}"#,
                "E_JSON_CONSTANT",
                "nonfinite number",
            ),
            (
                r#"{"a": 1, "a": 2, "c": x}"#,
                "E_JSON",
                "Expecting value: line 1 column 23 (char 22)",
            ),
            (
                r#"{"a": 1, "a": 2,"#,
                "E_JSON",
                "Expecting property name enclosed in double quotes: line 1 column 17 (char 16)",
            ),
            ("[NaN]", "E_JSON_CONSTANT", "nonfinite number"),
            ("[Infinity]", "E_JSON_CONSTANT", "nonfinite number"),
            ("-Infinity", "E_JSON_CONSTANT", "nonfinite number"),
            (
                "[-Inf]",
                "E_JSON",
                "Expecting value: line 1 column 2 (char 1)",
            ),
            // the port's rule (Python reads an infinity here)
            (
                "1e400",
                "E_JSON_NUMBER",
                "Unsupported JSON number 1e400 (beyond the float range): line 1 column 1 (char 0)",
            ),
            (r#"["\ud800"]"#, "E_JSON_UNICODE", ""),
        ];
        for (t, code, what) in err {
            let e = loads_strict(t).unwrap_err();
            assert_eq!(e.code, code, "{t}");
            if !what.is_empty() {
                assert_eq!(e.what, what, "{t}");
            }
        }
        // loads keeps Python's plain json.loads: the last repeated key wins
        assert_eq!(
            dumps_default(&loads(r#"{"a": 1, "a": 2}"#).unwrap()),
            r#"{"a": 2}"#
        );
    }

    #[test]
    fn loads_decimal_keeps_tokens() {
        let v = loads_decimal(
            r#" {"a": -1e5, "b": 0.10, "c": 1e400, "d": 1E5, "e": -0, "f": 4.987e-06, "g": 12, "a": 7.50} "#,
        )
        .unwrap();
        let o = v.as_object().unwrap();
        let keys: Vec<&str> = o.keys().map(String::as_str).collect();
        assert_eq!(keys, ["a", "b", "c", "d", "e", "f", "g"]);
        let texts: Vec<&str> = o
            .values()
            .map(|n| decimal_text(n.as_number().unwrap()))
            .collect();
        assert_eq!(
            texts,
            ["7.50", "0.10", "1e+400", "1e+5", "-0", "4.987e-06", "12"]
        );
        let big = format!("[{}, -{}.5]", "9".repeat(5000), "1".repeat(400));
        let v = loads_decimal(&big).unwrap();
        assert_eq!(decimal_text(v[0].as_number().unwrap()).len(), 5000);
        assert_eq!(decimal_text(v[1].as_number().unwrap()).len(), 403);
        for t in ["NaN", "[Infinity]", r#"{"x": -Infinity}"#] {
            assert_eq!(loads_decimal(t).unwrap_err().code, "E_JSON_NUMBER", "{t}");
        }
        assert_eq!(
            loads_decimal("[1, NaN]").unwrap_err().what,
            "Unsupported JSON number NaN: line 1 column 5 (char 4)"
        );
        assert_eq!(
            loads_decimal(r#"["\ud800"]"#).unwrap_err().code,
            "E_JSON_UNICODE"
        );
        // the same parser: the same E_JSON texts and positions as loads
        for t in [
            "",
            "[1,]",
            "{\"a\" 1}",
            "[1.]",
            "[01]",
            "\u{feff}1",
            "1 2",
            "[-]",
            "{\"a\": 1,}",
            "[1e]",
        ] {
            assert_eq!(
                loads_decimal(t).unwrap_err(),
                loads(t).unwrap_err(),
                "{t:?}"
            );
        }
        // the depth limit (900, Python's RecursionError)
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(|| {
                let deep = format!("{}{}", "[".repeat(901), "]".repeat(901));
                assert_eq!(loads_decimal(&deep).unwrap_err(), loads(&deep).unwrap_err());
                assert_eq!(loads(&deep).unwrap_err().code, "E_JSON");
            })
            .unwrap()
            .join()
            .unwrap();
        // loads and loads_strict are unchanged
        assert_eq!(
            dumps_default(&loads("[0.10, 1E5, -0]").unwrap()),
            "[0.1, 100000.0, 0]"
        );
        assert_eq!(loads("1e400").unwrap_err().code, "E_JSON_NUMBER");
        assert_eq!(loads_strict("[NaN]").unwrap_err().code, "E_JSON_CONSTANT");
        assert_eq!(loads(&"1".repeat(4301)).unwrap_err().code, "E_JSON");
    }

    /// Python's plain json.loads: non-finite floats listed, every int exact, more than 4300 digits fails.
    #[test]
    fn loads_listing_nonfinite_keeps_ints_exact() {
        let huge = format!("1{}", "0".repeat(400));
        let text = format!(
            r#"{{"a": [NaN, Infinity, -Infinity, 1e400, -1e400, 1e-400, 2.5], "p": {huge}, "m": -{huge}, "d": "{d}", "k": 1, "k": NaN}}"#,
            d = "9".repeat(4301)
        );
        let (v, bad) = loads_listing_nonfinite(&text).unwrap();
        let shown: Vec<String> = bad
            .iter()
            .map(|(p, f)| format!("{p}={}", crate::py::float_repr(*f)))
            .collect();
        assert_eq!(
            shown,
            [
                "/a/0=nan",
                "/a/1=inf",
                "/a/2=-inf",
                "/a/3=inf",
                "/a/4=-inf",
                "/k=nan"
            ]
        );
        assert_eq!(
            dumps_default(&v["a"]),
            "[null, null, null, null, null, 0.0, 2.5]"
        );
        assert_eq!(number_text(v["p"].as_number().unwrap()), huge);
        assert_eq!(number_text(v["m"].as_number().unwrap()), format!("-{huge}"));
        let (v, bad) = loads_listing_nonfinite(r#"{"k": NaN, "k": 1}"#).unwrap();
        assert!(bad.is_empty() && v["k"] == 1);
        // Python's ValueError for the int-string limit fails the whole text, NaN or not, also in a value that a
        // later repeated key replaces
        for t in [
            format!(r#"{{"s": {}}}"#, "9".repeat(4301)),
            format!(r#"{{"u": NaN, "s": -{}}}"#, "9".repeat(4301)),
            format!(r#"{{"s": {}, "s": 13}}"#, "9".repeat(4301)),
        ] {
            assert_eq!(loads_listing_nonfinite(&t).unwrap_err().code, "E_JSON");
        }
        assert!(loads_listing_nonfinite(&"9".repeat(4300)).is_ok());
        // R6 fix 5: a nested repeated key never moves an outer one's pointers (Python: {'x': nan}); a replaced
        // value's pointers go, the later ones stay, in text order
        let (_, bad) =
            loads_listing_nonfinite(r#"{"reason": {"x": Infinity}, "reason": {"x": 0, "x": NaN}}"#)
                .unwrap();
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].0, "/reason/x");
        assert!(bad[0].1.is_nan());
        let (v, bad) = loads_listing_nonfinite(
            r#"{"a": {"x": NaN, "y": [Infinity]}, "a": {"y": 1}, "b": -Infinity}"#,
        )
        .unwrap();
        assert_eq!(dumps_default(&v), r#"{"a": {"y": 1}, "b": null}"#);
        assert_eq!(bad.len(), 1);
        assert_eq!((bad[0].0.as_str(), bad[0].1), ("/b", f64::NEG_INFINITY));
        assert_eq!(
            loads_listing_nonfinite(r#""\ud800""#).unwrap_err().code,
            "E_JSON_UNICODE"
        );
    }

    /// Python 3.14 oracle: adapters/ad_deliver_claude.py `_usage_json` (NaN where `number` fails).
    #[test]
    fn loads_local_numbers_lists_pointers() {
        let big_ok = "179769313486231580793728971405303415079934132710037826936173778980444968292764750946649017977587207096330286416692887910946555547851940402630657488671505820681908902000708383676273854845817711531764475730270069855571366959622842914819860834936475292719074168444365510704342711559699508093042880177904174497791";
        let big_bad = "179769313486231580793728971405303415079934132710037826936173778980444968292764750946649017977587207096330286416692887910946555547851940402630657488671505820681908902000708383676273854845817711531764475730270069855571366959622842914819860834936475292719074168444365510704342711559699508093042880177904174497792";
        let text = format!(
            r#"{{"a": [1, Infinity, -Infinity, 1e400, -1e400, 1e-400, 2.5, -0], "n": NaN, "ok": {big_ok}, "bad": -{big_bad}, "x/y~z": {{"q": [{d4300}, {d4301}]}}, "e": 123456789012345678901234567890}}"#,
            d4300 = "1".repeat(4300),
            d4301 = "1".repeat(4301)
        );
        let (v, bad) = loads_local_numbers(&text).unwrap();
        assert_eq!(
            bad,
            [
                "/a/1",
                "/a/2",
                "/a/3",
                "/a/4",
                "/n",
                "/bad",
                "/x~1y~0z/q/0",
                "/x~1y~0z/q/1"
            ]
        );
        assert_eq!(
            dumps_default(&v["a"]),
            "[1, null, null, null, null, 0.0, 2.5, 0]"
        );
        assert!(v["n"].is_null() && v["bad"].is_null());
        assert_eq!(number_text(v["ok"].as_number().unwrap()), big_ok);
        assert_eq!(
            number_text(v["e"].as_number().unwrap()),
            "123456789012345678901234567890"
        );
        assert!(value_is_int(&v["e"]) && !value_is_int(&v["a"][6]));
        // the whole text, and a repeated key that replaces a listed value (Python: {"a": 1})
        assert_eq!(
            loads_local_numbers("NaN").unwrap(),
            (Value::Null, vec![String::new()])
        );
        let (v, bad) =
            loads_local_numbers(r#"{"a": {"b": NaN}, "c": [NaN], "a": 1, "c": NaN}"#).unwrap();
        assert_eq!(
            (dumps_default(&v), bad),
            (r#"{"a": 1, "c": null}"#.to_string(), vec!["/c".to_string()])
        );
        // errors stay errors
        assert_eq!(
            loads_local_numbers("[NaN,]").unwrap_err().what,
            "Illegal trailing comma before end of array: line 1 column 5 (char 4)"
        );
        assert_eq!(
            loads_local_numbers("[-Inf]").unwrap_err().what,
            "Expecting value: line 1 column 2 (char 1)"
        );
        assert_eq!(
            loads_local_numbers(r#"["\ud800"]"#).unwrap_err().code,
            "E_JSON_UNICODE"
        );
        assert_eq!(
            loads_local_numbers(r#"{"a": 1}"#).unwrap(),
            (serde_json::json!({"a": 1}), vec![])
        );
    }

    /// T5: every depth up to MAX_DEPTH on a 2 MiB thread (debug and release); MAX_DEPTH + 1 is the depth error.
    #[test]
    fn deep_nesting_on_a_small_stack() {
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(|| {
                for (open, close) in [("[", "]"), ("{\"k\": ", "}")] {
                    let ok = format!("{}1{}", open.repeat(MAX_DEPTH), close.repeat(MAX_DEPTH));
                    for f in [loads, loads_strict, loads_decimal] {
                        assert!(f(&ok).is_ok());
                    }
                    assert!(loads_local_numbers(&ok).is_ok());
                    let deep = format!(
                        "{}1{}",
                        open.repeat(MAX_DEPTH + 1),
                        close.repeat(MAX_DEPTH + 1)
                    );
                    let e = loads(&deep).unwrap_err();
                    assert_eq!(e.code, "E_JSON");
                    assert!(
                        e.what.starts_with("maximum recursion depth exceeded"),
                        "{}",
                        e.what
                    );
                    assert_eq!(loads_strict(&deep).unwrap_err(), e);
                    assert_eq!(loads_decimal(&deep).unwrap_err(), e);
                    assert_eq!(loads_local_numbers(&deep).unwrap_err(), e);
                }
                let v = loads(&format!(
                    "{}{}",
                    "[".repeat(MAX_DEPTH),
                    "]".repeat(MAX_DEPTH)
                ))
                .unwrap();
                assert_eq!(dumps_default(&v).len(), 2 * MAX_DEPTH);
                drop(v);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn loads_forms() {
        let v = loads(r#" {"a": 1, "b": 1.0, "a": 2, "d": "\ud83d\ude00"} "#).unwrap();
        assert_eq!(
            dumps_default(&v),
            r#"{"a": 2, "b": 1.0, "d": "\ud83d\ude00"}"#
        );
        for t in [
            "NaN",
            "[Infinity]",
            r#"{"x": -Infinity}"#,
            "1e400",
            "-1e400",
        ] {
            assert_eq!(loads(t).unwrap_err().code, "E_JSON_NUMBER", "{t}");
        }
        assert_eq!(
            loads("[1, NaN]").unwrap_err().what,
            "Unsupported JSON number NaN: line 1 column 5 (char 4)"
        );
        for t in [
            r#""\ud800""#,
            r#""\udc00x""#,
            r#"{"\ud800": 1, "\ufffd": 2}"#,
            r#""\ud800\ud800""#,
        ] {
            assert_eq!(loads(t).unwrap_err().code, "E_JSON_UNICODE", "{t}");
        }
        let big = "18446744073709551617";
        assert_eq!(dumps_default(&loads(big).unwrap()), big);
        let huge = format!("-1{}", "0".repeat(400));
        assert_eq!(dumps_default(&loads(&huge).unwrap()), huge);
        assert_eq!(loads(&"9".repeat(4301)).unwrap_err().code, "E_JSON");
        assert!(loads(&"9".repeat(4300)).is_ok());
        let n = loads(big).unwrap();
        let Value::Number(n) = n else { panic!() };
        assert!(is_int(&n));
        assert_eq!(number_to_i64(&n).unwrap_err().code, "E_RANGE");
        assert_eq!(number_to_f64(&n).unwrap(), 18446744073709551616.0);
        assert_eq!(float_value(f64::NAN).unwrap_err().code, "E_JSON_NUMBER");
        assert_eq!(int_value_from_text("-007").unwrap(), json!(-7));
        assert_eq!(
            dumps_default(&json!([1e16, 1.0, -0.0])),
            "[1e+16, 1.0, -0.0]"
        );
        assert_eq!(
            loads("[1,]").unwrap_err().what,
            "Illegal trailing comma before end of array: line 1 column 3 (char 2)"
        );
        assert_eq!(
            loads("").unwrap_err().what,
            "Expecting value: line 1 column 1 (char 0)"
        );
        assert_eq!(
            loads("1 2").unwrap_err().what,
            "Extra data: line 1 column 3 (char 2)"
        );
        assert_eq!(
            loads("\n\"a").unwrap_err().what,
            "Unterminated string starting at: line 2 column 1 (char 1)"
        );
        assert!(loads("01").is_err());
        assert!(loads("1.").is_err());
        assert!(loads("\"\u{1}\"").is_err());
        assert_eq!(loads("-0").unwrap(), json!(0));
        assert_eq!(dumps_default(&loads("1E2").unwrap()), "100.0");
        assert_eq!(
            dumps_default(&loads("18446744073709551615").unwrap()),
            "18446744073709551615"
        );
    }

    /// R7 item 3: the counted length is the built pointer's length (escapes, UTF-8, indexes 0, 9, 10, 100).
    #[test]
    fn pointer_len_is_the_pointer_length() {
        let obj = |k: &str| Frame::Object {
            map: Map::new(),
            key: k.to_string(),
            repeated: false,
        };
        let arr = |n: usize| Frame::Array(vec![Value::Null; n]);
        let stacks: Vec<Vec<Frame>> = vec![
            vec![],
            vec![obj("")],
            vec![obj("a~b/c~~//"), arr(0)],
            vec![arr(9), obj("\u{1F600}x"), arr(10)],
            vec![arr(100), obj("~1/0"), arr(99)],
        ];
        for s in &stacks {
            assert_eq!(pointer_len(s), pointer(s).len());
        }
    }
}

/// R7 round 2b: bounded parser-unit controls of the syntax-first reader (R2-9), its deferred diagnostic (R2-10) and
/// the Listed duplicate-key prefix (R2-11). Small texts, a small depth seam, no load.
#[cfg(test)]
mod syntax_first_controls {
    use super::*;

    fn malformed(e: &str) -> SyntaxFirstError {
        SyntaxFirstError::Malformed(MmError::new("E_JSON", e, "write valid JSON"))
    }

    fn nan_at(col: usize, pos: usize) -> MmError {
        MmError::new(
            "E_JSON_NUMBER",
            format!("Unsupported JSON number NaN: line 1 column {col} (char {pos})"),
            "use a finite number in the float range",
        )
    }

    fn depth_at(col: usize, pos: usize) -> MmError {
        MmError::new(
            "E_JSON",
            format!("maximum recursion depth exceeded: line 1 column {col} (char {pos})"),
            "write valid JSON",
        )
    }

    /// R2-9 MALFORMED: a syntax error met before the limit wins over a NaN before it; the limit (depth 2) after
    /// the syntax error is never reached.
    #[test]
    fn r2_9_malformed_before_limit() {
        let got = syntax_first("[NaN, x, [[[0]]]]", 2);
        assert_eq!(
            got,
            Err(malformed("Expecting value: line 1 column 7 (char 6)"))
        );
        // the same text at the real limit: the same syntax refusal
        assert_eq!(
            loads_syntax_first("[NaN, x, [[[0]]]]"),
            Err(malformed("Expecting value: line 1 column 7 (char 6)"))
        );
    }

    /// R2-9 LIMIT before a syntax error, nothing deferred: the limit's own E_JSON (code, text, fix, position).
    #[test]
    fn r2_9_limit_before_malformed() {
        assert_eq!(
            syntax_first("[[[x", 2),
            Err(SyntaxFirstError::Limit(depth_at(3, 2)))
        );
        // one level less is no limit: the syntax error is met
        assert_eq!(
            syntax_first("[[[x", 3),
            Err(malformed("Expecting value: line 1 column 4 (char 3)"))
        );
    }

    /// R2-9 LIMIT after a deferred restriction: the FIRST deferred error, exactly as `loads` gives it.
    #[test]
    fn r2_9_deferred_then_limit() {
        let text = "[NaN, Infinity, [[x";
        let got = syntax_first(text, 2);
        assert_eq!(got, Err(SyntaxFirstError::Limit(nan_at(2, 1))));
        assert_eq!(got, Err(SyntaxFirstError::Limit(loads(text).unwrap_err())));
    }

    /// R2-9 RESTRICTED: a complete, Python-accepted text: the first restricted value (a surrogate before a NaN,
    /// and a NaN before an overflowing float), as `loads` gives it; at exactly the limit's depth it is no limit.
    #[test]
    fn r2_9_complete_restricted() {
        let bs = '\\';
        let surrogate_first = format!("[\"{bs}ud800\", NaN]");
        let e = loads(&surrogate_first).unwrap_err();
        assert_eq!(e.code, "E_JSON_UNICODE");
        assert_eq!(
            syntax_first(&surrogate_first, MAX_DEPTH),
            Err(SyntaxFirstError::Restricted(e))
        );
        let nan_first = "[[NaN], 1e400]";
        assert_eq!(
            syntax_first(nan_first, 2),
            Err(SyntaxFirstError::Restricted(nan_at(3, 2)))
        );
        assert_eq!(
            syntax_first(nan_first, 2),
            Err(SyntaxFirstError::Restricted(loads(nan_first).unwrap_err()))
        );
    }

    /// R2-9: a complete text with nothing restricted is the value of `loads`; a BOM is Python's refusal.
    #[test]
    fn r2_9_complete_value_and_bom() {
        let text = "{\"a\": [1, 2.5, \"x\"], \"a\": {}}";
        assert_eq!(loads_syntax_first(text), Ok(loads(text).unwrap()));
        assert_eq!(syntax_first("[[0]]", 2), Ok(loads("[[0]]").unwrap()));
        assert_eq!(
            loads_syntax_first("\u{feff}[]"),
            Err(malformed(
                "Unexpected UTF-8 BOM (decode using utf-8-sig): line 1 column 1 (char 0)"
            ))
        );
    }

    /// R2-9 at the real limit (normal control of the round-2b A4 text, small): the NaN before 901 open arrays is
    /// the error; ordinary `loads` of the same text stops at the NaN with the same error.
    #[test]
    fn r2_9_real_depth_limit() {
        let deep = |head: &str| {
            format!(
                "{{\"list\":{{\"marker\":{head}}},\"tail\":{}0{}}}",
                "[".repeat(MAX_DEPTH + 1),
                "]".repeat(MAX_DEPTH + 1)
            )
        };
        let nan = deep("NaN");
        assert_eq!(
            loads_syntax_first(&nan),
            Err(SyntaxFirstError::Limit(nan_at(19, 18)))
        );
        assert_eq!(loads(&nan).unwrap_err(), nan_at(19, 18));
        let plain = deep("1");
        let limit = loads(&plain).unwrap_err();
        assert!(limit.what.starts_with("maximum recursion depth exceeded"));
        assert_eq!(
            loads_syntax_first(&plain),
            Err(SyntaxFirstError::Limit(limit))
        );
    }

    /// Reset this thread's counters; give (diagnostics, pointers) built since.
    fn counted<T>(f: impl FnOnce() -> T) -> (T, (usize, usize)) {
        let (out, c) = counts(f);
        (out, (c.diagnostics, c.pointers))
    }

    /// Reset this thread's counters; give all of them since.
    fn counts<T>(f: impl FnOnce() -> T) -> (T, Built) {
        BUILT.with(|b| b.set(BUILT_NONE));
        let out = f();
        (out, BUILT.with(|b| b.get()))
    }

    /// R2-10: a handful of restricted values of every kind in a complete text: the first one's error, built once
    /// (one diagnostic with a line and column), at its exact position.
    #[test]
    fn r2_10_one_diagnostic_for_many_restricted() {
        let text = "[1, NaN, Infinity, -Infinity, 1e400, NaN, -1e999]";
        let (got, (diagnostics, _)) = counted(|| syntax_first(text, MAX_DEPTH));
        assert_eq!(got, Err(SyntaxFirstError::Restricted(nan_at(5, 4))));
        assert_eq!(diagnostics, 1);
        let bs = '\\';
        let sur = format!("[\"{bs}udfff\", \"{bs}ud800x\", NaN, \"{bs}ud801\"]");
        let (got, (diagnostics, _)) = counted(|| syntax_first(&sur, MAX_DEPTH));
        let want = loads(&sur).unwrap_err();
        assert_eq!(want.code, "E_JSON_UNICODE");
        assert!(want.what.ends_with("(char 2)"), "{}", want.what);
        assert_eq!(got, Err(SyntaxFirstError::Restricted(want)));
        assert_eq!(diagnostics, 1);
        let over = "[1e400, NaN]";
        let (got, (diagnostics, _)) = counted(|| syntax_first(over, MAX_DEPTH));
        let want = MmError::new(
            "E_JSON_NUMBER",
            "Unsupported JSON number 1e400 (beyond the float range): line 1 column 2 (char 1)",
            "use a finite number in the float range",
        );
        assert_eq!(got, Err(SyntaxFirstError::Restricted(want.clone())));
        assert_eq!(diagnostics, 1);
        assert_eq!(loads(over), Err(want));
    }

    /// R2-10: restricted values, then a syntax error: no restriction diagnostic is built, only the syntax error's.
    #[test]
    fn r2_10_malformed_builds_no_restriction() {
        let (got, (diagnostics, _)) = counted(|| syntax_first("[NaN, NaN, 1e400, NaN", MAX_DEPTH));
        assert_eq!(
            got,
            Err(malformed(
                "Expecting ',' delimiter: line 1 column 22 (char 21)"
            ))
        );
        assert_eq!(diagnostics, 1);
    }

    /// R2-10 with a limit (depth 2): the first restricted value's error, built once; R7 R2-14: the limit's own
    /// diagnostic is not built (it is not the returned error), so exactly one diagnostic in all.
    #[test]
    fn r2_10_deferred_then_limit_builds_the_first() {
        let (got, (diagnostics, _)) = counted(|| syntax_first("[NaN, NaN, 1e400, [[0]]]", 2));
        assert_eq!(got, Err(SyntaxFirstError::Limit(nan_at(2, 1))));
        assert_eq!(diagnostics, 1);
    }

    /// R2-10: the ordinary modes still build and return the first restricted value's error at once, unchanged.
    #[test]
    fn r2_10_ordinary_modes_fail_at_once() {
        for f in [loads, loads_decimal] {
            let (got, (diagnostics, _)) = counted(|| f("[NaN, x"));
            assert_eq!(got, Err(nan_at(2, 1)));
            assert_eq!(diagnostics, 1);
        }
        let bs = '\\';
        let (got, (diagnostics, _)) = counted(|| loads(&format!("[\"{bs}ud800\", x")));
        assert_eq!(
            got,
            Err(MmError::new(
                "E_JSON_UNICODE",
                format!("Unpaired surrogate {bs}ud800: line 1 column 3 (char 2)"),
                "write characters, or surrogates only in valid pairs",
            ))
        );
        assert_eq!(diagnostics, 1);
    }

    fn limit_error() -> MmError {
        MmError::new(
            "E_JSON_LIMIT",
            "more than 200000 non-finite numbers or 1 MiB of their places",
            "write fewer non-finite numbers",
        )
    }

    /// R2-11 with a small bound (4 bytes): a repeated key whose pointer `/kkkk` (5 bytes) is over the bound builds
    /// no prefix; a NaN under it is E_JSON_LIMIT before its pointer is built; a finite replacement is Ok.
    #[test]
    fn r2_11_oversized_repeated_key_builds_no_prefix() {
        let (got, (_, pointers)) =
            counted(|| parse_capped("{\"kkkk\": 0, \"kkkk\": NaN}", Mode::Listed, 4));
        assert_eq!(got, Err(limit_error()));
        assert_eq!(pointers, 0);
        let (got, (_, pointers)) =
            counted(|| parse_capped("{\"kkkk\": 0, \"kkkk\": 1}", Mode::Listed, 4));
        assert_eq!(got, Ok((serde_json::json!({"kkkk": 1}), vec![])));
        assert_eq!(pointers, 0);
        // one level down: the prefix `/a/kk` (5 bytes) is over the bound too
        let (got, (_, pointers)) =
            counted(|| parse_capped("{\"a\": {\"kk\": [], \"kk\": 2}}", Mode::Listed, 4));
        assert_eq!(got, Ok((serde_json::json!({"a": {"kk": 2}}), vec![])));
        assert_eq!(pointers, 0);
    }

    /// R2-11: a permitted repeated key (its prefix at or under the bound) removes the replaced value's pointers as
    /// before, and the cumulative count keeps the replaced pointer's bytes.
    #[test]
    fn r2_11_permitted_repeated_key_removes_as_before() {
        // `/k` is exactly the bound (2 bytes): listed, then removed by the repeat (one pointer, one prefix)
        let (got, (_, pointers)) =
            counted(|| parse_capped("{\"k\": NaN, \"k\": 0}", Mode::Listed, 2));
        assert_eq!(got, Ok((serde_json::json!({"k": 0}), vec![])));
        assert_eq!(pointers, 2);
        // the replaced pointer's 2 bytes still count: a second NaN there is over the bound of 2
        let (got, (_, pointers)) =
            counted(|| parse_capped("{\"k\": NaN, \"k\": NaN}", Mode::Listed, 2));
        assert_eq!(got, Err(limit_error()));
        assert_eq!(pointers, 2);
        // nested: `/a/b` listed, the prefix `/a` removes it
        let (got, (_, pointers)) = counted(|| {
            parse_capped(
                "{\"a\": {\"b\": Infinity}, \"a\": -Infinity}",
                Mode::Listed,
                64,
            )
        });
        let (v, listed) = got.unwrap();
        assert_eq!(v, serde_json::json!({"a": null}));
        assert_eq!(listed, vec![("/a".to_string(), f64::NEG_INFINITY)]);
        assert_eq!(pointers, 3);
    }

    /// R2-11 at the real bound (normal control of the round-2b C5 text): an ASCII key of exactly LISTED_BYTES_MAX
    /// bytes, `k: 0` then `k: NaN`: today's E_JSON_LIMIT, and no pointer of that key is built.
    #[test]
    fn r2_11_real_bound_builds_no_prefix() {
        let k = "k".repeat(LISTED_BYTES_MAX);
        let text = format!("{{\"{k}\": 0, \"{k}\": NaN}}");
        let (got, (_, pointers)) = counted(|| loads_listing_nonfinite(&text));
        assert_eq!(got, Err(limit_error()));
        assert_eq!(pointers, 0);
    }

    /// R2-11: Mode::Local has no bound and removes as before.
    #[test]
    fn r2_11_local_unchanged() {
        let (got, (_, pointers)) =
            counted(|| loads_local_numbers("{\"kkkk\": NaN, \"kkkk\": {\"x\": 1e400}}"));
        assert_eq!(
            got,
            Ok((
                serde_json::json!({"kkkk": {"x": null}}),
                vec!["/kkkk/x".to_string()]
            ))
        );
        assert_eq!(pointers, 3);
    }

    /// One Mode::Listed scan with the bound `max`: its result, the listed pointers left, the cumulative listed
    /// bytes and the next place.
    type ListedRun = (Result<Value, MmError>, Vec<String>, usize, usize);

    /// Run Mode::Listed with the bound `max` on `text` ([`ListedRun`]), with the counters.
    fn listed_run(text: &str, max: usize) -> (ListedRun, Built) {
        counts(|| {
            let chars: Vec<char> = text.chars().collect();
            let mut p = Parser::new(&chars, Mode::Listed, MAX_DEPTH);
            p.listed_max = max;
            let v = p.document();
            (v, p.bad.keys().cloned().collect(), p.listed_bytes, p.seq)
        })
    }

    /// R7 R2-13: a repeated key whose pointer is exactly the bound: its own listed entry goes, and no descendant
    /// prefix (`<pointer>/`) and no copy of one is built; the cumulative bytes and places stay as before.
    #[test]
    fn r2_13_exact_cap_builds_no_descendant_prefix() {
        // `/k` is exactly the bound 2: listed, then removed by the repeat
        let ((v, left, bytes, seq), c) = listed_run("{\"k\": NaN, \"k\": 0}", 2);
        assert_eq!(v, Ok(serde_json::json!({"k": 0})));
        assert_eq!(left, Vec::<String>::new());
        assert_eq!((bytes, seq), (2, 1));
        // the listed pointer and the exact one removed; no prefix below it
        assert_eq!((c.prefixes, c.pointers), (0, 2));
        // the replaced pointer's bytes still count: a second NaN there is over the bound
        let ((v, _, _, _), c) = listed_run("{\"k\": NaN, \"k\": NaN}", 2);
        assert_eq!(v, Err(limit_error()));
        assert_eq!(c.prefixes, 0);
        // a container of finite values under a key at the bound (`/kk`, bound 3)
        let ((v, left, bytes, seq), c) = listed_run("{\"kk\": {\"x\": [1, 2]}, \"kk\": 2}", 3);
        assert_eq!(v, Ok(serde_json::json!({"kk": 2})));
        assert_eq!(left, Vec::<String>::new());
        assert_eq!((bytes, seq), (0, 0));
        assert_eq!((c.prefixes, c.pointers), (0, 1));
        // the public route at its real bound: a key of LISTED_BYTES_MAX - 1 bytes, its pointer exactly the bound
        let k = "k".repeat(LISTED_BYTES_MAX - 1);
        let text = format!("{{\"{k}\": 0, \"{k}\": 1}}");
        let (got, c) = counts(|| loads_listing_nonfinite(&text));
        let mut want = Map::new();
        want.insert(k, Value::from(1));
        assert_eq!(got, Ok((Value::Object(want), vec![])));
        assert_eq!((c.prefixes, c.pointers, c.lengths), (0, 1, 1));
    }

    /// R7 R2-13 below the bound: the exact and the descendant removal as today, with one prefix and its copy for
    /// each removal.
    #[test]
    fn r2_13_below_cap_removes_descendants_as_before() {
        // `/a/b` listed at the bound 4; the repeat at `/a` (2 bytes) removes it below the prefix `/a/`
        let ((v, left, bytes, seq), c) = listed_run("{\"a\": {\"b\": NaN}, \"a\": 0}", 4);
        assert_eq!(v, Ok(serde_json::json!({"a": 0})));
        assert_eq!(left, Vec::<String>::new());
        assert_eq!((bytes, seq), (4, 1));
        assert_eq!((c.prefixes, c.pointers), (2, 2));
        // one byte under the bound: `/k/` (an empty key, 3 bytes) is listed at the bound 3, and the repeat at `/k`
        // (2 bytes) still removes it
        let ((v, left, bytes, seq), c) = listed_run("{\"k\": {\"\": Infinity}, \"k\": 0}", 3);
        assert_eq!(v, Ok(serde_json::json!({"k": 0})));
        assert_eq!(left, Vec::<String>::new());
        assert_eq!((bytes, seq), (3, 1));
        assert_eq!((c.prefixes, c.pointers), (2, 2));
        // a sibling that only starts with the same text stays (`/ab` is not below `/a`)
        let ((v, left, bytes, seq), c) =
            listed_run("{\"ab\": NaN, \"a\": {\"x\": NaN}, \"a\": 1}", 64);
        assert_eq!(v, Ok(serde_json::json!({"ab": null, "a": 1})));
        assert_eq!(left, vec!["/ab".to_string()]);
        assert_eq!((bytes, seq), (7, 2));
        assert_eq!((c.prefixes, c.pointers), (2, 3));
    }

    /// R7 R2-13: Mode::Local has no bound: it removes below every replaced key, as before, and counts no length.
    #[test]
    fn r2_13_local_removes_below_as_before() {
        let (got, c) = counts(|| loads_local_numbers("{\"kkkk\": {\"x\": NaN}, \"kkkk\": 1e400}"));
        assert_eq!(
            got,
            Ok((serde_json::json!({"kkkk": null}), vec!["/kkkk".to_string()]))
        );
        assert_eq!((c.prefixes, c.pointers, c.lengths), (2, 3, 0));
    }

    /// R7 R2-14: LIMIT with nothing deferred: the depth limit's own diagnostic, built once, at its place (also on a
    /// later line); with a restriction before it, only the restriction's.
    #[test]
    fn r2_14_limit_builds_one_diagnostic() {
        let (got, (diagnostics, _)) = counted(|| syntax_first("[[[0]]]", 2));
        assert_eq!(got, Err(SyntaxFirstError::Limit(depth_at(3, 2))));
        assert_eq!(diagnostics, 1);
        let (got, (diagnostics, _)) = counted(|| syntax_first("[\n [\n  [0]]]", 2));
        assert_eq!(
            got,
            Err(SyntaxFirstError::Limit(MmError::new(
                "E_JSON",
                "maximum recursion depth exceeded: line 3 column 3 (char 7)",
                "write valid JSON",
            )))
        );
        assert_eq!(diagnostics, 1);
        let (got, (diagnostics, _)) = counted(|| syntax_first("[NaN,\n [\n  [0]]]", 2));
        assert_eq!(got, Err(SyntaxFirstError::Limit(nan_at(2, 1))));
        assert_eq!(diagnostics, 1);
    }

    /// R7 R2-14: every ordinary mode builds its depth error at once, with its code, text, fix and position.
    #[test]
    fn r2_14_ordinary_modes_build_the_depth_error_at_once() {
        let text = "[".repeat(MAX_DEPTH + 1);
        let want = depth_at(MAX_DEPTH + 1, MAX_DEPTH);
        for mode in [
            Mode::Plain,
            Mode::Strict,
            Mode::Decimal,
            Mode::Local,
            Mode::Listed,
        ] {
            let (got, (diagnostics, _)) = counted(|| parse_all(&text, mode));
            assert_eq!(got, Err(want.clone()), "{mode:?}");
            assert_eq!(diagnostics, 1, "{mode:?}");
        }
        let (got, (diagnostics, _)) = counted(|| loads(&text));
        assert_eq!(got, Err(want));
        assert_eq!(diagnostics, 1);
    }

    /// R7 R2-15: no pointer length is counted without a replaced key: a small finite array under a key, and
    /// objects whose keys repeat nothing.
    #[test]
    fn r2_15_no_length_work_without_a_replacement() {
        for text in [
            "{\"key\": [1, 2.5, 3, 4]}",
            "{\"a\": 1, \"b\": [1, 2], \"c\": {\"d\": 3, \"e\": [4, 5]}}",
        ] {
            let (got, c) = counts(|| loads_listing_nonfinite(text));
            assert_eq!(got, Ok((loads(text).unwrap(), vec![])), "{text}");
            assert_eq!((c.lengths, c.pointers, c.prefixes), (0, 0, 0), "{text}");
        }
    }

    /// R7 R2-15: a replaced key counts its pointer length once for each replacement (R2-11's check), and a listed
    /// number its own once (item 3).
    #[test]
    fn r2_15_repeated_key_counts_the_length() {
        let (got, c) = counts(|| loads_listing_nonfinite("{\"a\": [1, 2], \"a\": 3}"));
        assert_eq!(got, Ok((serde_json::json!({"a": 3}), vec![])));
        assert_eq!((c.lengths, c.pointers, c.prefixes), (1, 1, 2));
        let (got, c) = counts(|| loads_listing_nonfinite("{\"a\": 1, \"a\": 2, \"a\": 3}"));
        assert_eq!(got, Ok((serde_json::json!({"a": 3}), vec![])));
        assert_eq!((c.lengths, c.pointers, c.prefixes), (2, 2, 4));
        let (got, c) = counts(|| loads_listing_nonfinite("{\"a\": [NaN, 2], \"a\": 3}"));
        assert_eq!(got, Ok((serde_json::json!({"a": 3}), vec![])));
        assert_eq!((c.lengths, c.pointers, c.prefixes), (2, 2, 2));
    }
}
