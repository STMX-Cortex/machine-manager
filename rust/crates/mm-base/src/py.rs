// SPDX-License-Identifier: Apache-2.0
//! Python's number and string behaviour where it reaches an output (PORT.md, known traps): `repr` of a float,
//! `round`, `//` and `%`, `%`-formats, slices by code points, Python's white space set, `isdigit`, `shlex.quote`,
//! `repr` of a value and truthiness.

use serde_json::Value;

use crate::unicode;

/// The Unicode version of the character tables (that of the Python that wrote them).
pub fn unicode_version() -> &'static str {
    unicode::UNICODE_VERSION
}

// ------------------------------------------------------------------------------------------------ floats

/// The shortest digits of a finite, non-negative float and its decimal point position: `x == 0.d1d2... * 10^decpt`.
fn shortest_digits(ax: f64) -> (String, i32) {
    // `{:e}` gives the shortest round-trip digits: "1.5e-5", "1e16", "0e0"
    let s = format!("{ax:e}");
    let (mant, exp) = s.split_once('e').unwrap_or((s.as_str(), "0"));
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let exp: i32 = exp.parse().unwrap_or(0);
    let decpt = exp.saturating_add(1);
    (nearest_shortest(ax, digits, decpt), decpt)
}

/// Among the shortest digit strings that read back as ax, Python (dtoa mode 0) takes the one nearest to ax, a tie
/// to the even digit; Rust's shortest may take the other one (705880889603161.2 vs .3). When a neighbour of the
/// last digit also reads back, the correctly rounded digits decide.
fn nearest_shortest(ax: f64, digits: String, decpt: i32) -> String {
    let n = digits.len();
    let Ok(m) = digits.parse::<u64>() else {
        return digits;
    };
    let shift = decpt.saturating_sub(i32::try_from(n).unwrap_or(0));
    let reads_back = |v: u64| format!("{v}e{shift}").parse::<f64>().ok() == Some(ax);
    let neighbour =
        m.checked_sub(1).is_some_and(reads_back) || m.checked_add(1).is_some_and(reads_back);
    if !neighbour {
        return digits;
    }
    let mut kept = round_exact(ax, shift.saturating_neg());
    while kept.len() > 1 && kept.first() == Some(&0) {
        kept.remove(0);
    }
    let text = digits_text(&kept);
    if text.len() == n && text.parse::<u64>().is_ok_and(reads_back) {
        text
    } else {
        digits
    }
}

fn exponent_text(e: i32) -> String {
    let sign = if e < 0 { '-' } else { '+' };
    format!("{sign}{:02}", e.unsigned_abs())
}

/// Python `repr(float)` (and `str(float)`): `1.0`, `0.1`, `1e+16`, `1e-05`, `inf`, `-inf`, `nan`, `-0.0`.
pub fn float_repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf" } else { "-inf" }.to_string();
    }
    let sign = if x.is_sign_negative() { "-" } else { "" };
    let (digits, decpt) = shortest_digits(x.abs());
    let n = i32::try_from(digits.len()).unwrap_or(i32::MAX);
    let body = if !(-4 < decpt && decpt <= 16) {
        let (first, rest) = digits.split_at(1.min(digits.len()));
        let mant = if rest.is_empty() {
            first.to_string()
        } else {
            format!("{first}.{rest}")
        };
        format!("{mant}e{}", exponent_text(decpt.saturating_sub(1)))
    } else if decpt <= 0 {
        format!("0.{}{digits}", "0".repeat(decpt.unsigned_abs() as usize))
    } else if decpt >= n {
        format!("{digits}{}.0", "0".repeat(decpt.saturating_sub(n) as usize))
    } else {
        let (a, b) = digits.split_at(decpt as usize);
        format!("{a}.{b}")
    };
    format!("{sign}{body}")
}

/// The exact decimal digits of a finite, non-negative float: (all digits, number of them before the point).
fn exact_digits(ax: f64) -> (Vec<u8>, usize) {
    // 1100 fraction digits hold every f64 exactly (the smallest subnormal has 1074)
    let s = format!("{ax:.1100}");
    let (int, frac) = s.split_once('.').unwrap_or((s.as_str(), ""));
    let mut digits: Vec<u8> = int.bytes().map(|b| b.wrapping_sub(b'0')).collect();
    let point = digits.len();
    digits.extend(frac.bytes().map(|b| b.wrapping_sub(b'0')));
    (digits, point)
}

/// A finite, non-negative float rounded half to even at `nd` digits after the point (nd may be negative), on its
/// exact value (Python's correctly rounded `_Py_dg_dtoa` mode 3): the digits of `value * 10^nd`, an integer.
fn round_exact(ax: f64, nd: i32) -> Vec<u8> {
    let (digits, point) = exact_digits(ax);
    let keep = i64::try_from(point)
        .unwrap_or(i64::MAX)
        .saturating_add(i64::from(nd));
    if keep < 0 {
        return vec![0];
    }
    let keep = usize::try_from(keep)
        .unwrap_or(usize::MAX)
        .min(digits.len());
    let mut kept: Vec<u8> = digits.get(..keep).unwrap_or(&[]).to_vec();
    let rest = digits.get(keep..).unwrap_or(&[]);
    let up = match rest.split_first() {
        None => false,
        Some((&first, tail)) => {
            first > 5
                || (first == 5
                    && (tail.iter().any(|&d| d != 0) || kept.last().is_some_and(|&d| d % 2 == 1)))
        }
    };
    if up {
        let mut i = kept.len();
        loop {
            if i == 0 {
                kept.insert(0, 1);
                break;
            }
            i = i.saturating_sub(1);
            match kept.get_mut(i) {
                Some(d) if *d == 9 => *d = 0,
                Some(d) => {
                    *d = d.saturating_add(1);
                    break;
                }
                None => break,
            }
        }
    }
    if kept.is_empty() {
        kept.push(0);
    }
    kept
}

fn digits_text(d: &[u8]) -> String {
    d.iter()
        .map(|&b| char::from(b'0'.saturating_add(b)))
        .collect()
}

/// Python `round(x, ndigits)` for a float: half to even on the exact binary value (`round(2.675, 2) == 2.67`,
/// `round(0.125, 2) == 0.12`, `round(1234.5, -2) == 1200.0`). inf and nan come back as they are.
/// Precondition: the rounded value fits a float. Where Python raises OverflowError (`round(1.7976931348623157e308,
/// -308)`) this gives inf: use [`round_checked`] for a number that comes from outside.
pub fn round(x: f64, ndigits: i32) -> f64 {
    const NDIGITS_MAX: i32 = 323;
    const NDIGITS_MIN: i32 = -308;
    if !x.is_finite() || ndigits > NDIGITS_MAX {
        return x;
    }
    if ndigits < NDIGITS_MIN || x == 0.0 {
        return 0.0f64.copysign(x);
    }
    let kept = round_exact(x.abs(), ndigits);
    let text = format!("{}e{}", digits_text(&kept), ndigits.saturating_neg());
    let v: f64 = text.parse().unwrap_or(f64::INFINITY);
    v.copysign(x)
}

/// Python `round(x, ndigits)` with Python's error: E_RANGE `rounded value too large to represent` where Python
/// raises OverflowError.
pub fn round_checked(x: f64, ndigits: i32) -> Result<f64, crate::MmError> {
    let r = round(x, ndigits);
    if x.is_finite() && !r.is_finite() {
        return Err(crate::MmError::new(
            "E_RANGE",
            "rounded value too large to represent",
            "round a smaller number, or to fewer digits",
        ));
    }
    Ok(r)
}

/// Python `round(x)` for a float: the nearest whole number, half to even; None for inf and nan (Python raises) and
/// beyond the i64 range.
pub fn round_int(x: f64) -> Option<i64> {
    let r = x.round_ties_even();
    if r.is_finite() && (-9.223_372_036_854_776e18..9.223_372_036_854_776e18).contains(&r) {
        #[allow(clippy::cast_possible_truncation)]
        Some(r as i64)
    } else {
        None
    }
}

/// Python `"%.<prec>f" % x` (also `format(x, ".<prec>f")`): correctly rounded, half to even on the exact value.
pub fn fmt_f(x: f64, prec: usize) -> String {
    if x.is_nan() {
        return "nan".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf" } else { "-inf" }.to_string();
    }
    let nd = i32::try_from(prec).unwrap_or(i32::MAX);
    let mut kept = round_exact(x.abs(), nd);
    while kept.len() <= prec {
        kept.insert(0, 0);
    }
    let split = kept.len().saturating_sub(prec);
    let (a, b) = kept.split_at(split);
    let sign = if x.is_sign_negative() { "-" } else { "" };
    if prec == 0 {
        format!("{sign}{}", digits_text(a))
    } else {
        format!("{sign}{}.{}", digits_text(a), digits_text(b))
    }
}

/// Python `"%d" % x` for a float: the whole part, toward zero (`2.7` -> `2`, `-2.7` -> `-2`, `-0.0` -> `0`); None
/// for inf and nan (Python raises).
pub fn fmt_d(x: f64) -> Option<String> {
    if !x.is_finite() {
        return None;
    }
    let t = fmt_f(x.trunc(), 0);
    Some(if t == "-0" { "0".to_string() } else { t })
}

/// Python `"%g" % x` (precision 6).
pub fn fmt_g(x: f64) -> String {
    fmt_g_prec(x, 6)
}

/// Python `"%.<prec>g" % x`: `prec` significant digits, trailing zeros dropped, the exponent form when the
/// exponent is below -4 or at least `prec`.
pub fn fmt_g_prec(x: f64, prec: usize) -> String {
    if x.is_nan() {
        return "nan".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf" } else { "-inf" }.to_string();
    }
    let p = prec.max(1);
    let pi = i32::try_from(p).unwrap_or(i32::MAX);
    let sign = if x.is_sign_negative() { "-" } else { "" };
    let ax = x.abs();
    if ax == 0.0 {
        return format!("{sign}0");
    }
    let (digits, point) = exact_digits(ax);
    let first = digits.iter().position(|&d| d != 0).unwrap_or(0);
    // the decimal exponent of the first non-zero digit
    let mut exp = i32::try_from(point)
        .unwrap_or(i32::MAX)
        .saturating_sub(i32::try_from(first).unwrap_or(0));
    exp = exp.saturating_sub(1);
    let nd = pi.saturating_sub(1).saturating_sub(exp);
    let mut kept = round_exact(ax, nd);
    // drop leading zeros the rounding kept, and note a carry (9.99 -> 10.0)
    while kept.len() > 1 && kept.first() == Some(&0) {
        kept.remove(0);
    }
    if kept.len() > p {
        exp = exp.saturating_add(1);
        kept.truncate(p);
    }
    if exp < -4 || exp >= pi {
        let (f, rest) = kept.split_at(1.min(kept.len()));
        let mut rest = digits_text(rest);
        while rest.ends_with('0') {
            rest.pop();
        }
        let mant = if rest.is_empty() {
            digits_text(f)
        } else {
            format!("{}.{rest}", digits_text(f))
        };
        format!("{sign}{mant}e{}", exponent_text(exp))
    } else {
        let decimals = usize::try_from(pi.saturating_sub(1).saturating_sub(exp)).unwrap_or(0);
        let mut s = fmt_f(ax, decimals);
        if s.contains('.') {
            while s.ends_with('0') {
                s.pop();
            }
            if s.ends_with('.') {
                s.pop();
            }
        }
        format!("{sign}{s}")
    }
}

// ------------------------------------------------------------------------------------------------ // and %

/// Python's `//` and `%`: floor toward minus infinity; None where Python raises (a zero divisor) or where its big
/// integers would not fit.
pub trait PyDivMod: Sized + Copy {
    fn py_floor_div(self, b: Self) -> Option<Self>;
    fn py_modulo(self, b: Self) -> Option<Self>;
}

impl PyDivMod for i64 {
    fn py_floor_div(self, b: i64) -> Option<i64> {
        let q = self.checked_div(b)?;
        let r = self.checked_rem(b)?;
        if r != 0 && ((r < 0) != (b < 0)) {
            q.checked_sub(1)
        } else {
            Some(q)
        }
    }

    fn py_modulo(self, b: i64) -> Option<i64> {
        if b == -1 {
            return Some(0); // i64::MIN % -1 is 0 in Python; checked_rem gives None there
        }
        let r = self.checked_rem(b)?;
        if r != 0 && ((r < 0) != (b < 0)) {
            r.checked_add(b)
        } else {
            Some(r)
        }
    }
}

/// Python's `_float_div_mod`: (floor quotient, modulo).
#[allow(clippy::arithmetic_side_effects)] // float arithmetic does not overflow
fn float_div_mod(vx: f64, wx: f64) -> Option<(f64, f64)> {
    if wx == 0.0 {
        return None;
    }
    let mut m = vx % wx;
    let mut div = (vx - m) / wx;
    if m != 0.0 {
        if (wx < 0.0) != (m < 0.0) {
            m += wx;
            div -= 1.0;
        }
    } else {
        m = 0.0f64.copysign(wx);
    }
    let floordiv = if div != 0.0 {
        let mut f = div.floor();
        if div - f > 0.5 {
            f += 1.0;
        }
        f
    } else {
        0.0f64.copysign(vx / wx)
    };
    Some((floordiv, m))
}

impl PyDivMod for f64 {
    fn py_floor_div(self, b: f64) -> Option<f64> {
        float_div_mod(self, b).map(|(q, _)| q)
    }

    fn py_modulo(self, b: f64) -> Option<f64> {
        float_div_mod(self, b).map(|(_, m)| m)
    }
}

/// Python `a // b` (int or float); None where Python raises ZeroDivisionError.
pub fn floor_div<T: PyDivMod>(a: T, b: T) -> Option<T> {
    a.py_floor_div(b)
}

/// Python `a % b` (int or float); None where Python raises ZeroDivisionError.
pub fn modulo<T: PyDivMod>(a: T, b: T) -> Option<T> {
    a.py_modulo(b)
}

// ------------------------------------------------------------------------------------------------ strings

/// `len(s)`: code points.
pub fn str_len(s: &str) -> usize {
    s.chars().count()
}

fn char_pos(s: &str, i: usize) -> usize {
    s.char_indices().nth(i).map_or(s.len(), |(b, _)| b)
}

fn norm_index(i: Option<i64>, n: usize, default: usize) -> usize {
    match i {
        None => default,
        Some(v) if v < 0 => {
            let back = usize::try_from(v.unsigned_abs()).unwrap_or(usize::MAX);
            n.saturating_sub(back)
        }
        Some(v) => usize::try_from(v).unwrap_or(usize::MAX).min(n),
    }
}

/// `s[start:end]` by code points, with Python's negative indexes and clamping (None = left out).
pub fn slice(s: &str, start: Option<i64>, end: Option<i64>) -> &str {
    let n = str_len(s);
    let a = norm_index(start, n, 0);
    let b = norm_index(end, n, n);
    if a >= b {
        return "";
    }
    let ba = char_pos(s, a);
    let bb = char_pos(s, b);
    s.get(ba..bb).unwrap_or("")
}

/// Python `c.isspace()` for one character (it includes `\x1c`-`\x1f` and `\x85`).
pub fn is_space(c: char) -> bool {
    unicode::is_space(c)
}

/// Python `s.isspace()`: not empty and every character white space.
pub fn isspace(s: &str) -> bool {
    !s.is_empty() && s.chars().all(is_space)
}

/// Python `c.isdigit()` for one character (Unicode: `²` is a digit, `½` is not).
pub fn is_digit(c: char) -> bool {
    unicode::is_digit(c)
}

/// Python `s.isdigit()`: not empty and every character a digit.
pub fn isdigit(s: &str) -> bool {
    !s.is_empty() && s.chars().all(is_digit)
}

/// Python `c.isdecimal()` (the `\d` of a str pattern).
pub fn is_decimal(c: char) -> bool {
    unicode::is_decimal(c)
}

/// Python `c.isalnum()`.
pub fn is_alnum(c: char) -> bool {
    unicode::is_alnum(c)
}

/// The `\w` of a Python str pattern: `isalnum()` or `_` (a combining mark is not one, unlike the regex crate's).
pub fn is_word(c: char) -> bool {
    unicode::is_word(c)
}

/// Python `c.isprintable()`.
pub fn is_printable(c: char) -> bool {
    unicode::is_printable(c)
}

/// Python `s.isprintable()` (true for an empty string).
pub fn isprintable(s: &str) -> bool {
    s.chars().all(is_printable)
}

/// `unicodedata.decimal(c)`: the value of a decimal digit (`int()` reads these), None for any other character.
pub fn decimal_value(c: char) -> Option<u32> {
    unicode::decimal_value(c)
}

/// The character is in one of mmtext.BAD_CATEGORIES (Cc, Cf, Zl, Zp).
pub fn is_bad_category(c: char) -> bool {
    unicode::is_bad(c)
}

/// `unicodedata.category(c) == cat` for cat in Cc, Cf, Zl, Zp (false for any other cat).
pub fn category_is(c: char, cat: &str) -> bool {
    let cp = u32::from(c);
    let cc = cp < 0x20 || (0x7f..=0x9f).contains(&cp);
    match cat {
        "Cc" => cc,
        "Zl" => cp == 0x2028,
        "Zp" => cp == 0x2029,
        "Cf" => unicode::is_bad(c) && !cc && cp != 0x2028 && cp != 0x2029,
        _ => false,
    }
}

/// Python's `\s` (str pattern) as the body of a regex class: `format!("[{}]", space_class())`.
pub fn space_class() -> String {
    unicode::space_class()
}

/// Python's `\d` (str pattern) as the body of a regex class.
pub fn decimal_class() -> String {
    unicode::decimal_class()
}

/// Python's `\w` (str pattern: `isalnum()` or `_`) as the body of a regex class.
pub fn word_class() -> String {
    unicode::word_class()
}

/// A line boundary of Python's `str.splitlines()`: LF, CR, VT, FF, FS, GS, RS, NEL, LINE SEPARATOR, PARAGRAPH
/// SEPARATOR (and CR LF as one).
fn is_line_break(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r'
            | '\u{b}'
            | '\u{c}'
            | '\u{1c}'
            | '\u{1d}'
            | '\u{1e}'
            | '\u{85}'
            | '\u{2028}'
            | '\u{2029}'
    )
}

/// Python `s.splitlines(keepends)`: the lines between line boundaries (CR LF is one boundary); no last empty line;
/// with `keepends`, each line keeps its boundary.
pub fn splitlines(s: &str, keepends: bool) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if !is_line_break(c) {
            continue;
        }
        let mut end = i.saturating_add(c.len_utf8());
        if c == '\r'
            && let Some((j, '\n')) = it.peek().copied()
        {
            it.next();
            end = j.saturating_add(1);
        }
        out.push(s.get(start..if keepends { end } else { i }).unwrap_or(""));
        start = end;
    }
    if start < s.len() {
        out.push(s.get(start..).unwrap_or(""));
    }
    out
}

/// Python `s.split()`: split at runs of white space, no empty parts.
pub fn split_ws(s: &str) -> Vec<&str> {
    s.split(is_space).filter(|p| !p.is_empty()).collect()
}

fn strip_set(chars: Option<&str>) -> impl Fn(char) -> bool + '_ {
    move |c| match chars {
        None => is_space(c),
        Some(set) => set.contains(c),
    }
}

/// Python `s.strip(chars)`; `None` strips Python's white space.
pub fn strip<'a>(s: &'a str, chars: Option<&str>) -> &'a str {
    s.trim_matches(strip_set(chars))
}

/// Python `s.lstrip(chars)`.
pub fn lstrip<'a>(s: &'a str, chars: Option<&str>) -> &'a str {
    s.trim_start_matches(strip_set(chars))
}

/// Python `s.rstrip(chars)`.
pub fn rstrip<'a>(s: &'a str, chars: Option<&str>) -> &'a str {
    s.trim_end_matches(strip_set(chars))
}

/// The white space `int(str)` skips: ASCII space and `\t\n\x0b\x0c\r`, and the non-ASCII white space
/// (Python turns it into a space first); `\x1c`-`\x1f` are white space for `str.strip` but not here.
fn is_int_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r') || (u32::from(c) >= 127 && is_space(c))
}

/// Python `int(s)` for a str in base 10: white space around it, a sign, Unicode decimal digits, single `_`
/// between digits. None where Python raises, or beyond the i64 range.
pub fn parse_int(s: &str) -> Option<i64> {
    let t = s.trim_matches(is_int_space);
    let (neg, body) = match t.chars().next() {
        Some('-') => (true, t.get(1..)?),
        Some('+') => (false, t.get(1..)?),
        _ => (false, t),
    };
    if body.is_empty() || body.starts_with('_') || body.ends_with('_') || body.contains("__") {
        return None;
    }
    let mut v: i64 = 0;
    for c in body.chars() {
        if c == '_' {
            continue;
        }
        let d = i64::from(unicode::decimal_value(c)?);
        v = v.checked_mul(10)?;
        v = if neg {
            v.checked_sub(d)?
        } else {
            v.checked_add(d)?
        };
    }
    Some(v)
}

/// Python `s.casefold()`: the full Unicode case folding (Unicode 16, PORT.md): `ß` -> `ss`, `İ` -> `i̇`,
/// `ﬁ` -> `fi`, `Σ` -> `σ` (no final-sigma rule).
pub fn casefold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match unicode::casefold(c) {
            Some(f) => out.push_str(f),
            None => out.push(c),
        }
    }
    out
}

/// The text that Python's `int()` and `float()` parse: each non-ASCII white space becomes a space and each
/// Unicode decimal digit its ASCII digit (`_PyUnicode_TransformDecimalAndSpaceToASCII`); None for any other
/// non-ASCII character (Python puts a `?` there, which fails the parse).
fn number_ascii(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii() {
            out.push(c);
        } else if is_space(c) {
            out.push(' ');
        } else {
            out.push(char::from_digit(unicode::decimal_value(c)?, 10)?);
        }
    }
    Some(out)
}

/// The ASCII white space that `int()` and `float()` skip around a number (`Py_ISSPACE`).
fn is_ascii_py_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r')
}

/// Python's underscore rule for `float()` (`_Py_string_to_number_with_underscores`): each `_` stands between two
/// ASCII digits. The text without them, or None.
fn without_underscores(s: &str) -> Option<String> {
    if !s.contains('_') {
        return Some(s.to_string());
    }
    let mut out = String::with_capacity(s.len());
    let mut prev = '\0';
    for c in s.chars() {
        if c == '_' {
            if !prev.is_ascii_digit() {
                return None;
            }
        } else {
            if prev == '_' && !c.is_ascii_digit() {
                return None;
            }
            out.push(c);
        }
        prev = c;
    }
    (prev != '_').then_some(out)
}

/// Python `float(s)` for a str: white space around it (as `int()`), a sign, Unicode decimal digits, `_` between
/// digits, `1.`, `.5`, an exponent, and the words `inf`, `infinity`, `nan` in any case. A token beyond the float
/// range is an infinity (Python gives `inf`, not an error) and a tiny one 0.0. Hexadecimal is not accepted
/// (that is `float.fromhex`). None where Python raises ValueError.
pub fn parse_float(s: &str) -> Option<f64> {
    let ascii = number_ascii(s)?;
    let clean = without_underscores(&ascii)?;
    let t = clean.trim_matches(is_ascii_py_space);
    let body = t.strip_prefix(['+', '-']).unwrap_or(t);
    let word = body.to_ascii_lowercase();
    if !matches!(word.as_str(), "inf" | "infinity" | "nan") {
        // digits [. digits] | . digits, then [e [sign] digits]
        let (mantissa, exponent) = match body.find(['e', 'E']) {
            Some(k) => (body.get(..k)?, Some(body.get(k.checked_add(1)?..)?)),
            None => (body, None),
        };
        let (whole, frac) = match mantissa.split_once('.') {
            Some((w, f)) => (w, f),
            None => (mantissa, ""),
        };
        let digits = |x: &str| x.bytes().all(|b| b.is_ascii_digit());
        if (whole.is_empty() && frac.is_empty()) || !digits(whole) || !digits(frac) {
            return None;
        }
        if let Some(e) = exponent {
            let e = e.strip_prefix(['+', '-']).unwrap_or(e);
            if e.is_empty() || !digits(e) {
                return None;
            }
        }
    }
    t.parse::<f64>().ok()
}

/// Python `int(s, base)` for a str, base 2 to 36 (machine-manager reads 10 and 16): white space around it (as
/// [`parse_int`]), a sign, the prefix `0x` / `0o` / `0b` of base 16 / 8 / 2, Unicode decimal digits and the ASCII
/// letters, single `_` between digits (and after a prefix). The value is exact at any size: a JSON int with its
/// decimal text (`pyjson::is_int`). None where Python raises ValueError, including its limit of 4300 digits for a
/// base that is not a power of two (`Exceeds the limit ... for integer string conversion`), and None for a value
/// of more than 4300 decimal digits (Python holds it but cannot write it in decimal; a JSON int is decimal text).
pub fn int_parse(s: &str, base: u32) -> Option<Value> {
    if !(2..=36).contains(&base) {
        return None;
    }
    let ascii = number_ascii(s)?;
    let t = ascii.trim_matches(is_ascii_py_space);
    let (neg, mut body) = match t.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let prefix = match base {
        16 => Some(['x', 'X']),
        8 => Some(['o', 'O']),
        2 => Some(['b', 'B']),
        _ => None,
    };
    if let Some(p) = prefix
        && let Some(rest) = body.strip_prefix('0').and_then(|r| r.strip_prefix(p))
    {
        body = rest.strip_prefix('_').unwrap_or(rest);
    }
    if body.is_empty() || body.starts_with('_') || body.ends_with('_') || body.contains("__") {
        return None;
    }
    let limit = crate::pyjson::INT_MAX_STR_DIGITS;
    let digit_count = body.bytes().filter(|b| *b != b'_').count();
    if !base.is_power_of_two() && digit_count > limit {
        return None;
    }
    // little-endian limbs of 10^9
    const LIMB: u64 = 1_000_000_000;
    let max_limbs = limit.div_ceil(9).saturating_add(1);
    let mut limbs: Vec<u64> = vec![0];
    for c in body.chars() {
        if c == '_' {
            continue;
        }
        let mut carry = u64::from(c.to_digit(base)?);
        for limb in &mut limbs {
            let v = limb.checked_mul(u64::from(base))?.checked_add(carry)?;
            *limb = v % LIMB;
            carry = v / LIMB;
        }
        if carry > 0 {
            limbs.push(carry);
            if limbs.len() > max_limbs {
                return None;
            }
        }
    }
    let mut text = String::new();
    let mut rest = limbs.iter().rev().skip_while(|l| **l == 0);
    match rest.next() {
        None => text.push('0'),
        Some(top) => {
            if neg {
                text.push('-');
            }
            text.push_str(&top.to_string());
            for l in rest {
                text.push_str(&format!("{l:09}"));
            }
        }
    }
    if text.trim_start_matches('-').len() > limit {
        return None;
    }
    crate::pyjson::int_value_from_text(&text).ok()
}

/// What stands in a [`decode_surrogateescape`] text for each byte that is not UTF-8: U+200B ZERO WIDTH SPACE.
pub const SURROGATE_STAND_IN: char = '\u{200b}';

/// Python `raw.decode("utf-8", "surrogateescape")` for command output, file names and argv words.
///
/// Valid UTF-8 gives Python's exact str. Python holds each byte that is not UTF-8 (the same bytes: both decoders
/// take the maximal valid subparts) as a lone surrogate U+DC80..U+DCFF; a Rust `String` cannot hold one, and the
/// port never repairs one silently (the JSON rule refuses a lone surrogate, PORT.md). Here each such byte becomes
/// [`SURROGATE_STAND_IN`], one character per byte, so `len()` in code points is Python's. It is, like Python's
/// surrogate (category Cs), not printable, not white space, not a word character, so `isprintable`, `split_ws`
/// and `\w` give Python's result; unlike it, it is in category Cf, so `text::clean` replaces it with `?` and
/// `text::has_controls` sees it, and a check that refuses Cs (mmstorage `_text`) refuses it. Where the exact
/// bytes matter (identity, `len(text.encode("utf-8", "surrogateescape"))`), keep `raw`; whether Python's str
/// has a surrogate at all is `std::str::from_utf8(raw).is_err()`.
pub fn decode_surrogateescape(raw: &[u8]) -> String {
    let mut out = String::with_capacity(raw.len());
    for chunk in raw.utf8_chunks() {
        out.push_str(chunk.valid());
        for _ in chunk.invalid() {
            out.push(SURROGATE_STAND_IN);
        }
    }
    out
}

/// Python's str of `raw.decode("utf-8", "surrogateescape")` as its code points: valid UTF-8 as its characters, each
/// other byte b as the lone surrogate U+DC00 + b (U+DC80..U+DCFF). For matching and sorting a file name as Python
/// does (`fnmatch` on the code points, `sorted()` by code point); the exact bytes stay with the caller for every
/// file call, and a log line is built from the bytes (`fs::log_path_bytes`).
pub fn surrogateescape_points(raw: &[u8]) -> Vec<u32> {
    let mut out = Vec::with_capacity(raw.len());
    for chunk in raw.utf8_chunks() {
        out.extend(chunk.valid().chars().map(u32::from));
        out.extend(chunk.invalid().iter().map(|b| 0xDC00 | u32::from(*b)));
    }
    out
}

/// `shlex.quote(s)`.
pub fn shlex_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    let safe = s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if safe {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

/// Python `repr(s)` for a str: single quotes unless the text holds `'` and no `"`; escapes as Python writes them.
pub fn repr_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len().saturating_add(2));
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if u32::from(c) < 0x20 || u32::from(c) == 0x7f => {
                out.push_str(&format!("\\x{:02x}", u32::from(c)));
            }
            c if u32::from(c) < 0x7f => out.push(c),
            c if is_printable(c) => out.push(c),
            c if u32::from(c) <= 0xff => out.push_str(&format!("\\x{:02x}", u32::from(c))),
            c if u32::from(c) <= 0xffff => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push_str(&format!("\\U{:08x}", u32::from(c))),
        }
    }
    out.push(quote);
    out
}

/// Python `repr(v)` of a JSON-shaped value: `None`, `True`, `1`, `1.0`, `'text'`, `[1, 2]`, `{'k': 1}`.
pub fn repr(v: &Value) -> String {
    match v {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) => number_text(n),
        Value::String(s) => repr_str(s),
        Value::Array(a) => format!("[{}]", a.iter().map(repr).collect::<Vec<_>>().join(", ")),
        Value::Object(m) => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, x)| format!("{}: {}", repr_str(k), repr(x)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// `str(n)` of a JSON number: an int as its exact decimal text, a float as `float_repr`.
pub fn number_text(n: &serde_json::Number) -> String {
    crate::pyjson::number_text(n)
}

/// Python `str(v)`: like `repr`, but a str is itself.
pub fn str_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => repr(other),
    }
}

/// Python `bool(v)`: None, False, 0, 0.0, "", [] and {} are false.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => {
            if crate::pyjson::is_int(n) {
                n.as_str().bytes().any(|b| (b'1'..=b'9').contains(&b))
            } else {
                n.as_str().parse::<f64>().is_ok_and(|f| f != 0.0)
            }
        }
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

/// `str(e)` of a Python OSError: `[Errno 2] No such file or directory: '/x'` (the path as Python's repr).
pub fn oserror_text(e: &std::io::Error, path: Option<&str>) -> String {
    let Some(code) = e.raw_os_error() else {
        return e.to_string();
    };
    let full = e.to_string();
    let suffix = format!(" (os error {code})");
    let msg = full.strip_suffix(&suffix).unwrap_or(&full);
    match path {
        Some(p) => format!("[Errno {code}] {msg}: {}", repr_str(p)),
        None => format!("[Errno {code}] {msg}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surrogateescape_points_are_python_code_points() {
        // Python: [ord(c) for c in b"0\xff/\xc3\xa9\x80".decode("utf-8", "surrogateescape")]
        assert_eq!(
            surrogateescape_points(b"0\xff/\xc3\xa9\x80"),
            [0x30, 0xDCFF, 0x2F, 0xE9, 0xDC80]
        );
        assert_eq!(surrogateescape_points("\u{10FFFF}".as_bytes()), [0x10FFFF]);
    }

    #[test]
    fn float_repr_forms() {
        let cases: &[(f64, &str)] = &[
            (1.0, "1.0"),
            (0.1, "0.1"),
            (1e16, "1e+16"),
            (1e15, "1000000000000000.0"),
            (1e-5, "1e-05"),
            (0.0001, "0.0001"),
            (1.5e-7, "1.5e-07"),
            (-0.0, "-0.0"),
            (0.0, "0.0"),
            (123.456, "123.456"),
            (f64::INFINITY, "inf"),
            (f64::NEG_INFINITY, "-inf"),
            (f64::NAN, "nan"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
            (5e-324, "5e-324"),
            (705880889603161.2, "705880889603161.2"),
        ];
        for (x, want) in cases {
            assert_eq!(float_repr(*x), *want, "{x}");
        }
    }

    #[test]
    fn rounding() {
        assert_eq!(round(2.675, 2), 2.67);
        assert_eq!(round(0.125, 2), 0.12);
        assert_eq!(round(0.375, 2), 0.38);
        assert_eq!(round(1234.5, -2), 1200.0);
        assert_eq!(round(2.5, 0), 2.0);
        assert_eq!(round(-2.5, 0), -2.0);
        assert!(round(-0.4, 0).is_sign_negative());
        assert_eq!(round(600.0, -3), 1000.0);
        assert_eq!(round(400.0, -3), 0.0);
        assert_eq!(round_int(2.5), Some(2));
        assert_eq!(round_int(3.5), Some(4));
        assert_eq!(round_int(f64::NAN), None);
        assert_eq!(fmt_f(0.25, 1), "0.2");
        assert_eq!(fmt_f(-0.0, 2), "-0.00");
        assert_eq!(fmt_f(9.995, 2), "9.99");
        assert_eq!(fmt_f(1234.5, 0), "1234");
        assert_eq!(fmt_g(1e-5), "1e-05");
        assert_eq!(fmt_d(2.7).as_deref(), Some("2"));
        assert_eq!(fmt_d(-2.7).as_deref(), Some("-2"));
        assert_eq!(fmt_d(-0.4).as_deref(), Some("0"));
        assert_eq!(fmt_d(1e20).as_deref(), Some("100000000000000000000"));
        assert_eq!(fmt_d(f64::NAN), None);
        assert_eq!(fmt_g(123456789.0), "1.23457e+08");
        assert_eq!(fmt_g(100.0), "100");
        assert_eq!(fmt_g(0.5), "0.5");
        assert_eq!(fmt_g(999999.5), "1e+06");
    }

    #[test]
    fn div_mod() {
        assert_eq!(floor_div(-7i64, 2), Some(-4));
        assert_eq!(modulo(-7i64, 2), Some(1));
        assert_eq!(modulo(7i64, -2), Some(-1));
        assert_eq!(floor_div(1i64, 0), None);
        assert_eq!(floor_div(i64::MIN, -1), None);
        assert_eq!(floor_div(-7.0f64, 2.0), Some(-4.0));
        assert_eq!(modulo(-7.0f64, 2.0), Some(1.0));
        assert_eq!(modulo(7.5f64, -2.0), Some(-0.5));
        assert_eq!(floor_div(1.0f64, 0.0), None);
    }

    #[test]
    fn strings() {
        assert_eq!(slice("héllo", Some(1), Some(-1)), "éll");
        assert_eq!(slice("abc", Some(-5), None), "abc");
        assert_eq!(slice("abc", Some(2), Some(1)), "");
        assert_eq!(split_ws(" a\x1cb  c\u{3000}"), vec!["a", "b", "c"]);
        assert_eq!(strip("\x1f a \u{85}", None), "a");
        assert_eq!(strip("xxaxx", Some("x")), "a");
        assert_eq!(lstrip("  a ", None), "a ");
        assert_eq!(rstrip("a\n\n", Some("\n")), "a");
        assert!(isdigit("1²") && !isdigit("") && !isdigit("½"));
        assert_eq!(parse_int(" 1_000 "), Some(1000));
        assert_eq!(parse_int("-٣"), Some(-3));
        assert_eq!(parse_int("1__0"), None);
        assert_eq!(parse_int("\x1c1"), None);
        assert_eq!(parse_int("\x1f1"), None);
        assert_eq!(parse_int("\u{85}1\u{3000}"), Some(1));
        assert_eq!(parse_int("1\x0b"), Some(1));
        assert_eq!(modulo(i64::MIN, -1), Some(0));
        assert_eq!(modulo(7i64, -1), Some(0));
        assert_eq!(
            round_checked(1.7976931348623157e308, -308)
                .unwrap_err()
                .what,
            "rounded value too large to represent"
        );
        assert_eq!(round_checked(1e308, -308).unwrap(), 1e308);
        assert!(round_checked(f64::INFINITY, 2).unwrap().is_infinite());
        assert_eq!(shlex_quote(""), "''");
        assert_eq!(shlex_quote("a/b.c"), "a/b.c");
        assert_eq!(shlex_quote("it's"), "'it'\"'\"'s'");
        assert_eq!(repr_str("a'b"), "\"a'b\"");
        assert_eq!(repr_str("a'\"b\n\x01é\u{a0}"), "'a\\'\"b\\n\\x01é\\xa0'");
        assert_eq!(
            repr(&serde_json::json!({"a": [1, 1.0, null, true]})),
            "{'a': [1, 1.0, None, True]}"
        );
        assert_eq!(decimal_value('\u{ff19}'), Some(9));
        assert!(
            category_is('\u{7}', "Cc")
                && category_is('\u{200e}', "Cf")
                && category_is('\u{2028}', "Zl")
        );
        assert!(
            category_is('\u{2029}', "Zp")
                && !category_is('\u{2029}', "Cf")
                && !category_is('a', "Cc")
        );
    }
}
