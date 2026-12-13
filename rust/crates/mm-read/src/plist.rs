// SPDX-License-Identifier: Apache-2.0
//! `mmstorage_darwin._plist`: the bounds checks, then `plistlib.loads` of an XML plist (Python's plistlib on
//! expat), as JSON values.
//!
//! The values: `<dict>` an object (a repeated key keeps its first position and takes the last value),
//! `<array>` a list, `<string>`/`<key>` text, `<integer>` an int (a value outside 64 bits becomes a float, which
//! every caller treats as Python treats an out-of-range int: invalid), `<true/>`/`<false/>` bools, and `<real>`,
//! `<data>` and `<date>` a float (every caller reads them as "not a str, int, bool, dict or list").
//!
//! The XML reader follows expat where plistlib's result depends on it: the declared encoding (UTF-8, US-ASCII,
//! ISO-8859-1), line-end normalization, character and the five predefined entity references, CDATA, comments,
//! processing instructions, one DOCTYPE, attributes (checked, then ignored), and well-formedness errors. An
//! undefined entity is skipped only when the DOCTYPE has an external subset (or a parameter-entity reference) and
//! the document is not standalone, as expat does; otherwise it is an error.

use serde_json::{Map, Value};

/// Failure of [`parse_plist_with`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlistError {
    /// A byte, node, or depth limit was exceeded.
    Cut(&'static str),
    /// Invalid XML or plist structure.
    Invalid(&'static str),
}

impl std::fmt::Display for PlistError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlistError::Cut(s) | PlistError::Invalid(s) => f.write_str(s),
        }
    }
}

type Fail = PlistError;
type Res<T> = Result<T, PlistError>;

fn bounded_tree(doc: &Value, depth_max: usize, nodes_max: usize) -> Res<()> {
    let mut stack: Vec<(&Value, usize)> = vec![(doc, 0)];
    let mut count = 0usize;
    while let Some((value, depth)) = stack.pop() {
        count = count.saturating_add(1);
        if count > nodes_max || depth > depth_max {
            return Err(Fail::Cut("metadata tree limit"));
        }
        let next = depth.saturating_add(1);
        match value {
            Value::Object(map) => stack.extend(map.values().map(|v| (v, next))),
            Value::Array(items) => stack.extend(items.iter().map(|v| (v, next))),
            _ => {}
        }
    }
    Ok(())
}

const BAD: Fail = Fail::Invalid("invalid metadata format");

/// `_plist(raw, depth_max)` with explicit bounds (`PLIST_BYTES`, `NODES_MAX`).
pub fn parse_plist_with(
    raw: &[u8],
    depth_max: usize,
    bytes_max: usize,
    nodes_max: usize,
) -> Res<Value> {
    if raw.len() > bytes_max {
        return Err(Fail::Cut("metadata byte limit"));
    }
    if !raw.trim_ascii_start().starts_with(b"<?xml")
        || raw
            .to_ascii_uppercase()
            .windows(8)
            .any(|w| w == b"<!ENTITY")
    {
        return Err(Fail::Invalid("invalid metadata format"));
    }
    let opens = raw.iter().filter(|&&b| b == b'<').count();
    if opens > nodes_max.saturating_mul(3) {
        return Err(Fail::Cut("metadata node limit"));
    }
    container_depth(raw, depth_max)?;
    // plistlib's format detection reads the first bytes: leading whitespace is not an XML plist.
    if !raw.starts_with(b"<?xml") {
        return Err(Fail::Invalid("invalid file"));
    }
    let root = parse_xml_plist(raw)?.unwrap_or(Value::Null);
    bounded_tree(&root, depth_max, nodes_max)?;
    Ok(root)
}

/// The `re.finditer(rb'<(/?)(dict|array)\b[^>]*>', raw)` depth scan: `Cut` above `depth_max` or below zero.
fn container_depth(raw: &[u8], depth_max: usize) -> Res<()> {
    let mut depth: i64 = 0;
    let mut pos = 0usize;
    while let Some(off) = raw
        .get(pos..)
        .and_then(|r| r.iter().position(|&b| b == b'<'))
    {
        let start = pos.saturating_add(off);
        let mut i = start.saturating_add(1);
        let closing = raw.get(i) == Some(&b'/');
        if closing {
            i = i.saturating_add(1);
        }
        let rest = raw.get(i..).unwrap_or(&[]);
        let name_len = if rest.starts_with(b"dict") {
            4
        } else if rest.starts_with(b"array") {
            5
        } else {
            0
        };
        let after = i.saturating_add(name_len);
        let boundary = raw
            .get(after)
            .is_none_or(|b| !(b.is_ascii_alphanumeric() || *b == b'_'));
        let close = raw
            .get(after..)
            .and_then(|r| r.iter().position(|&b| b == b'>'));
        match (name_len > 0 && boundary, close) {
            (true, Some(c)) => {
                let end = after.saturating_add(c); // index of '>'
                if closing {
                    depth = depth.saturating_sub(1);
                } else if raw.get(end.saturating_sub(1)) != Some(&b'/') {
                    depth = depth.saturating_add(1);
                }
                if depth > i64::try_from(depth_max).unwrap_or(i64::MAX) || depth < 0 {
                    return Err(Fail::Cut("metadata depth limit"));
                }
                pos = end.saturating_add(1);
            }
            (true, None) => break, // no later '>' at all: no later match either
            _ => pos = start.saturating_add(1),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- the plistlib builder

enum Frame {
    Dict(Map<String, Value>),
    Array(Vec<Value>),
}

enum Slot {
    Key(String),
    Push,
    Root,
}

#[derive(Default)]
struct Builder {
    stack: Vec<(Frame, Slot)>,
    current_key: Option<String>,
    root: Option<Value>,
    data: String,
}

impl Builder {
    /// Where `add_object` puts the next value (consumes `current_key`).
    fn slot(&mut self) -> Res<Slot> {
        if let Some(k) = self.current_key.take() {
            return match self.stack.last() {
                Some((Frame::Dict(_), _)) => Ok(Slot::Key(k)),
                // a list: "unexpected element"; an empty stack: a Python IndexError (uncaught there)
                _ => Err(Fail::Invalid("unexpected element")),
            };
        }
        match self.stack.last() {
            None => Ok(Slot::Root),
            Some((Frame::Array(_), _)) => Ok(Slot::Push),
            Some((Frame::Dict(_), _)) => Err(Fail::Invalid("unexpected element")),
        }
    }

    fn place(&mut self, slot: Slot, value: Value) -> Res<()> {
        match (slot, self.stack.last_mut()) {
            (Slot::Root, _) => self.root = Some(value),
            (Slot::Key(k), Some((Frame::Dict(m), _))) => {
                m.insert(k, value);
            }
            (Slot::Push, Some((Frame::Array(v), _))) => v.push(value),
            _ => return Err(Fail::Invalid("unexpected element")),
        }
        Ok(())
    }

    fn add_object(&mut self, value: Value) -> Res<()> {
        let slot = self.slot()?;
        self.place(slot, value)
    }

    fn start(&mut self, name: &str) -> Res<()> {
        self.data.clear();
        let frame = match name {
            "dict" => Frame::Dict(Map::new()),
            "array" => Frame::Array(Vec::new()),
            _ => return Ok(()),
        };
        let slot = self.slot()?;
        self.stack.push((frame, slot));
        Ok(())
    }

    fn take_data(&mut self) -> String {
        std::mem::take(&mut self.data)
    }

    fn pop(&mut self) -> Res<()> {
        let (frame, slot) = self.stack.pop().ok_or(Fail::Invalid("unexpected end"))?;
        let value = match frame {
            Frame::Dict(m) => Value::Object(m),
            Frame::Array(v) => Value::Array(v),
        };
        self.place(slot, value)
    }

    fn end(&mut self, name: &str) -> Res<()> {
        match name {
            "dict" => {
                if self.current_key.as_deref().is_some_and(|k| !k.is_empty()) {
                    return Err(Fail::Invalid("missing value for key"));
                }
                self.pop()
            }
            "array" => self.pop(),
            "key" => {
                let top_dict = matches!(self.stack.last(), Some((Frame::Dict(_), _)));
                if self.current_key.as_deref().is_some_and(|k| !k.is_empty()) || !top_dict {
                    return Err(Fail::Invalid("unexpected key"));
                }
                self.current_key = Some(self.take_data());
                Ok(())
            }
            "true" => self.add_object(Value::Bool(true)),
            "false" => self.add_object(Value::Bool(false)),
            "integer" => {
                let raw = self.take_data();
                // exact at any size (a JSON int keeps its decimal text)
                let base = if raw.starts_with("0x") || raw.starts_with("0X") {
                    16
                } else {
                    10
                };
                let v = mm_base::py::int_parse(&raw, base)
                    .ok_or(Fail::Invalid("invalid literal for int()"))?;
                self.add_object(v)
            }
            "real" => {
                let raw = self.take_data();
                let v = mm_base::py::parse_float(&raw)
                    .ok_or(Fail::Invalid("could not convert string to float"))?;
                self.add_object(float_value(v))
            }
            "string" => {
                let s = self.take_data();
                self.add_object(Value::String(s))
            }
            "data" => {
                let raw = self.take_data();
                if !base64_ok(&raw) {
                    return Err(Fail::Invalid("Incorrect padding"));
                }
                self.add_object(float_value(0.0))
            }
            "date" => {
                let raw = self.take_data();
                if !date_ok(&raw) {
                    return Err(Fail::Invalid("invalid date"));
                }
                self.add_object(float_value(0.0))
            }
            _ => Ok(()),
        }
    }
}

/// A Python float in the JSON tree: `<real>`, `<data>` and `<date>` become one (callers only test the kind). A
/// non-finite real, which JSON cannot hold, stands as 0.0 (never null).
fn float_value(v: f64) -> Value {
    mm_base::pyjson::float_value(if v.is_finite() { v } else { 0.0 })
        .unwrap_or_else(|_| Value::from(0.0))
}

/// `binascii.a2b_base64` (non-strict, Python 3.14) succeeds: other characters are ignored; `n` data characters
/// with `n % 4 == 1` fail; `n % 4` of 2 or 3 needs enough `=` after the last data character.
fn base64_ok(text: &str) -> bool {
    let alphabet = |c: char| c.is_ascii_alphanumeric() || c == '+' || c == '/';
    let n = text.chars().filter(|&c| alphabet(c)).count();
    let rem = n % 4;
    if rem == 0 {
        return true;
    }
    if rem == 1 {
        return false;
    }
    let tail = text
        .rfind(alphabet)
        .and_then(|i| text.get(i.saturating_add(1)..))
        .unwrap_or(text);
    tail.chars().filter(|&c| c == '=').count() >= 4usize.saturating_sub(rem)
}

/// `plistlib._date_from_string` succeeds: `re.match` of the ISO pattern ending in `Z` (trailing text allowed),
/// then `datetime(*fields)`, which needs at least year, month and day, each in range.
fn date_ok(text: &str) -> bool {
    let b = text.as_bytes();
    let two = |i: usize| -> Option<u32> {
        let d = b.get(i..i.checked_add(2)?)?;
        if d.iter().all(u8::is_ascii_digit) {
            std::str::from_utf8(d).ok()?.parse().ok()
        } else {
            None
        }
    };
    let Some(year) = b
        .get(0..4)
        .filter(|d| d.iter().all(u8::is_ascii_digit))
        .and_then(|d| std::str::from_utf8(d).ok()?.parse::<u32>().ok())
    else {
        return false;
    };
    // the greedy parse: each optional part needs its separator and two digits; then 'Z' must follow
    let mut fields = vec![year];
    let mut i = 4usize;
    for sep in *b"--T::" {
        if b.get(i) == Some(&sep)
            && let Some(v) = two(i.saturating_add(1))
        {
            fields.push(v);
            i = i.saturating_add(3);
        } else {
            break;
        }
    }
    if b.get(i) != Some(&b'Z') || fields.len() < 3 {
        return false; // no match (AttributeError) or too few fields for datetime() (TypeError)
    }
    let (y, m, d) = (
        fields.first().copied().unwrap_or(0),
        fields.get(1).copied().unwrap_or(0),
        fields.get(2).copied().unwrap_or(0),
    );
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    let limits = [23u32, 59, 59];
    (1..=9999).contains(&y)
        && (1..=days).contains(&d)
        && fields.iter().skip(3).zip(limits).all(|(v, hi)| *v <= hi)
}

// ---------------------------------------------------------------- the expat-like XML reader

fn xml_char(c: char) -> bool {
    matches!(u32::from(c), 0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF)
}

fn xml_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r')
}

fn name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c == ':' || u32::from(c) >= 0x80
}

fn name_char(c: char) -> bool {
    name_start(c) || c.is_ascii_digit() || c == '-' || c == '.'
}

struct Decl {
    encoding: Option<String>,
    standalone: bool,
    end: usize,
}

/// The XML declaration at the start: `<?xml version=... [encoding=...] [standalone=...] ?>`, in this order.
fn xml_decl(raw: &[u8]) -> Res<Decl> {
    let end = raw.windows(2).position(|w| w == b"?>").ok_or(BAD)?;
    let inner = raw.get(5..end).ok_or(BAD)?;
    let text = std::str::from_utf8(inner).map_err(|_| BAD)?;
    let mut rest = text;
    let mut attrs: Vec<(&str, &str)> = Vec::new();
    loop {
        let trimmed = rest.trim_start_matches([' ', '\t', '\n', '\r']);
        if trimmed.is_empty() {
            break;
        }
        if trimmed.len() == rest.len() {
            return Err(BAD); // attributes need leading whitespace
        }
        let eq = trimmed.find('=').ok_or(BAD)?;
        let name = trimmed
            .get(..eq)
            .ok_or(BAD)?
            .trim_end_matches([' ', '\t', '\n', '\r']);
        let after = trimmed
            .get(eq.saturating_add(1)..)
            .ok_or(BAD)?
            .trim_start_matches([' ', '\t', '\n', '\r']);
        let quote = after
            .chars()
            .next()
            .filter(|q| *q == '"' || *q == '\'')
            .ok_or(BAD)?;
        let body = after.get(1..).ok_or(BAD)?;
        let close = body.find(quote).ok_or(BAD)?;
        attrs.push((name, body.get(..close).ok_or(BAD)?));
        rest = body.get(close.saturating_add(1)..).ok_or(BAD)?;
    }
    let mut it = attrs.into_iter().peekable();
    match it.next() {
        Some(("version", v))
            if !v.is_empty()
                && v.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._:-".contains(c)) => {}
        _ => return Err(BAD),
    }
    let mut encoding = None;
    if let Some(&("encoding", e)) = it.peek() {
        let ok = e.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && e.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
        if !ok {
            return Err(BAD);
        }
        encoding = Some(e.to_ascii_lowercase());
        it.next();
    }
    let mut standalone = false;
    if let Some(&("standalone", s)) = it.peek() {
        standalone = match s {
            "yes" => true,
            "no" => false,
            _ => return Err(BAD),
        };
        it.next();
    }
    if it.next().is_some() {
        return Err(BAD);
    }
    Ok(Decl {
        encoding,
        standalone,
        end: end.saturating_add(2),
    })
}

fn decode(raw: &[u8], encoding: Option<&str>) -> Res<String> {
    match encoding {
        None | Some("utf-8" | "utf8") => String::from_utf8(raw.to_vec()).map_err(|_| BAD),
        Some("us-ascii" | "ascii") if raw.is_ascii() => {
            Ok(raw.iter().map(|&b| char::from(b)).collect())
        }
        Some("iso-8859-1" | "iso8859-1" | "latin-1" | "latin1") => {
            Ok(raw.iter().map(|&b| char::from(b)).collect())
        }
        // Python's expat also takes other single-byte codecs; diskutil and ioreg write UTF-8 only.
        _ => Err(BAD),
    }
}

struct Reader<'a> {
    s: &'a str,
    pos: usize,
    skip_undefined: bool,
}

impl<'a> Reader<'a> {
    fn rest(&self) -> &'a str {
        self.s.get(self.pos..).unwrap_or("")
    }

    fn at(&self, lit: &str) -> bool {
        self.rest().starts_with(lit)
    }

    fn advance(&mut self, n: usize) {
        self.pos = self.pos.saturating_add(n);
    }

    fn skip_ws(&mut self) -> bool {
        let n = self.rest().bytes().take_while(|b| xml_space(*b)).count();
        self.advance(n);
        n > 0
    }

    fn name(&mut self) -> Res<&'a str> {
        let rest = self.rest();
        let mut chars = rest.char_indices();
        match chars.next() {
            Some((_, c)) if name_start(c) => {}
            _ => return Err(BAD),
        }
        let len = chars
            .find(|&(_, c)| !name_char(c))
            .map_or(rest.len(), |(i, _)| i);
        self.advance(len);
        rest.get(..len).ok_or(BAD)
    }

    /// Up to and past `end`; the text before it.
    fn until(&mut self, end: &str) -> Res<&'a str> {
        let rest = self.rest();
        let i = rest.find(end).ok_or(BAD)?;
        self.advance(i.saturating_add(end.len()));
        rest.get(..i).ok_or(BAD)
    }

    fn comment(&mut self) -> Res<()> {
        self.advance(4);
        self.until("--")?;
        if !self.at(">") {
            return Err(BAD); // "--" inside a comment
        }
        self.advance(1);
        Ok(())
    }

    fn pi(&mut self) -> Res<()> {
        self.advance(2);
        let target = self.name()?;
        if target.eq_ignore_ascii_case("xml") {
            return Err(BAD); // a second XML declaration
        }
        if !self.at("?>") && !self.rest().bytes().next().is_some_and(xml_space) {
            return Err(BAD);
        }
        self.until("?>").map(|_| ())
    }

    fn quoted(&mut self) -> Res<&'a str> {
        let q = match self.rest().bytes().next() {
            Some(b'"') => "\"",
            Some(b'\'') => "'",
            _ => return Err(BAD),
        };
        self.advance(1);
        self.until(q)
    }

    /// `<!DOCTYPE name [external id] [internal subset]>`; sets `skip_undefined` as expat's
    /// `hasParamEntityRefs` would allow (the standalone rule is applied by the caller).
    fn doctype(&mut self) -> Res<bool> {
        self.advance(9);
        if !self.skip_ws() {
            return Err(BAD);
        }
        self.name()?;
        let mut param_refs = false;
        let had_ws = self.skip_ws();
        if had_ws && (self.at("SYSTEM") || self.at("PUBLIC")) {
            let public = self.at("PUBLIC");
            self.advance(6);
            if !self.skip_ws() {
                return Err(BAD);
            }
            self.quoted()?;
            if public {
                if !self.skip_ws() {
                    return Err(BAD);
                }
                self.quoted()?;
            }
            param_refs = true;
            self.skip_ws();
        }
        if self.at("[") {
            self.advance(1);
            let mut quote: Option<char> = None;
            let rest = self.rest();
            let mut end = None;
            for (i, c) in rest.char_indices() {
                match (quote, c) {
                    (Some(q), c) if c == q => quote = None,
                    (Some(_), _) => {}
                    (None, '"' | '\'') => quote = Some(c),
                    (None, '%') => param_refs = true,
                    (None, ']') => {
                        end = Some(i);
                        break;
                    }
                    _ => {}
                }
            }
            self.advance(end.ok_or(BAD)?.saturating_add(1));
            self.skip_ws();
        }
        if !self.at(">") {
            return Err(BAD);
        }
        self.advance(1);
        Ok(param_refs)
    }

    /// Character data with references decoded.
    fn text(&self, raw: &str, out: &mut String) -> Res<()> {
        let mut rest = raw;
        while let Some(i) = rest.find('&') {
            out.push_str(rest.get(..i).ok_or(BAD)?);
            let after = rest.get(i.saturating_add(1)..).ok_or(BAD)?;
            let semi = after.find(';').ok_or(BAD)?;
            let name = after.get(..semi).ok_or(BAD)?;
            if let Some(num) = name.strip_prefix('#') {
                let (digits, radix) = match num.strip_prefix('x') {
                    Some(h) => (h, 16),
                    None => (num, 10),
                };
                if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
                    return Err(BAD);
                }
                let c = u32::from_str_radix(digits, radix)
                    .ok()
                    .and_then(char::from_u32)
                    .filter(|c| xml_char(*c));
                out.push(c.ok_or(BAD)?);
            } else {
                let mut chars = name.chars();
                if !chars.next().is_some_and(name_start) || !chars.all(name_char) {
                    return Err(BAD);
                }
                match name {
                    "lt" => out.push('<'),
                    "gt" => out.push('>'),
                    "amp" => out.push('&'),
                    "apos" => out.push('\''),
                    "quot" => out.push('"'),
                    _ if self.skip_undefined => {}
                    _ => return Err(BAD),
                }
            }
            rest = after.get(semi.saturating_add(1)..).ok_or(BAD)?;
        }
        out.push_str(rest);
        Ok(())
    }

    /// A start tag after `<`: the name and whether it is empty (`/>`).
    fn start_tag(&mut self) -> Res<(&'a str, bool)> {
        self.advance(1);
        let name = self.name()?;
        let mut seen: Vec<&str> = Vec::new();
        loop {
            let had_ws = self.skip_ws();
            if self.at("/>") {
                self.advance(2);
                return Ok((name, true));
            }
            if self.at(">") {
                self.advance(1);
                return Ok((name, false));
            }
            if !had_ws {
                return Err(BAD);
            }
            let attr = self.name()?;
            if seen.contains(&attr) {
                return Err(BAD); // duplicate attribute
            }
            seen.push(attr);
            self.skip_ws();
            if !self.at("=") {
                return Err(BAD);
            }
            self.advance(1);
            self.skip_ws();
            let value = self.quoted()?;
            if value.contains('<') {
                return Err(BAD);
            }
            self.text(value, &mut String::new())?;
        }
    }
}

/// `plistlib.loads` of an XML plist that starts with its XML declaration: the root object, if any.
fn parse_xml_plist(raw: &[u8]) -> Res<Option<Value>> {
    let decl = xml_decl(raw)?;
    let body = decode(raw.get(decl.end..).ok_or(BAD)?, decl.encoding.as_deref())?;
    let body = body.replace("\r\n", "\n").replace('\r', "\n");
    if !body.chars().all(xml_char) {
        return Err(BAD);
    }
    let mut r = Reader {
        s: &body,
        pos: 0,
        skip_undefined: false,
    };
    let mut b = Builder::default();
    let mut doctype_seen = false;
    // the prolog
    loop {
        r.skip_ws();
        if r.at("<!--") {
            r.comment()?;
        } else if r.at("<?") {
            r.pi()?;
        } else if r.at("<!DOCTYPE") {
            if doctype_seen {
                return Err(BAD);
            }
            doctype_seen = true;
            r.skip_undefined = r.doctype()? && !decl.standalone;
        } else if r.at("<") && !r.at("<!") {
            break;
        } else {
            return Err(BAD); // no element, or text before it
        }
    }
    // the root element and its content, without recursion
    let mut open: Vec<&str> = Vec::new();
    loop {
        if r.at("</") {
            r.advance(2);
            let name = r.name()?;
            r.skip_ws();
            if !r.at(">") || open.pop() != Some(name) {
                return Err(BAD); // mismatched tag
            }
            r.advance(1);
            b.end(name)?;
        } else if r.at("<!--") {
            r.comment()?;
        } else if r.at("<![CDATA[") {
            r.advance(9);
            let data = r.until("]]>")?;
            b.data.push_str(data);
        } else if r.at("<?") {
            r.pi()?;
        } else if r.at("<!") {
            return Err(BAD);
        } else if r.at("<") {
            let (name, empty) = r.start_tag()?;
            b.start(name)?;
            if empty {
                b.end(name)?;
            } else {
                open.push(name);
            }
        } else {
            let rest = r.rest();
            let len = rest.find('<').unwrap_or(rest.len());
            let raw_text = rest.get(..len).ok_or(BAD)?;
            if raw_text.contains("]]>") {
                return Err(BAD);
            }
            let mut decoded = String::new();
            r.text(raw_text, &mut decoded)?;
            b.data.push_str(&decoded);
            r.advance(len);
        }
        if open.is_empty() {
            break; // the root element closed
        }
        if r.rest().is_empty() {
            return Err(BAD); // no closing tag
        }
    }
    // the epilog: whitespace, comments and processing instructions only
    loop {
        r.skip_ws();
        if r.rest().is_empty() {
            break;
        }
        if r.at("<!--") {
            r.comment()?;
        } else if r.at("<?") {
            r.pi()?;
        } else {
            return Err(BAD); // junk after document element
        }
    }
    Ok(b.root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const H: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n";
    const D: &str = "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n";

    fn load(body: &str) -> Res<Value> {
        parse_plist_with(format!("{H}{body}").as_bytes(), 12, 1 << 21, 16384)
    }

    fn load_raw(raw: &[u8]) -> Res<Value> {
        parse_plist_with(raw, 12, 1 << 21, 16384)
    }

    // Each expected value below is what Python 3.14 plistlib.loads gives for the same bytes.

    #[test]
    fn entities_references_and_cdata_follow_expat() {
        assert_eq!(
            load(&format!("{D}<plist><string>a&foo;b</string></plist>")).unwrap(),
            json!("ab")
        );
        assert!(load("<plist><string>a&foo;b</string></plist>").is_err());
        assert_eq!(
            load("<plist><string>&#x41;&#66;&lt;</string></plist>").unwrap(),
            json!("AB<")
        );
        assert_eq!(
            load("<plist><string>a\r\nb\rc</string></plist>").unwrap(),
            json!("a\nb\nc")
        );
        assert_eq!(
            load("<plist><string><![CDATA[<x>]]></string></plist>").unwrap(),
            json!("<x>")
        );
        assert_eq!(
            load("<plist><dict><key>a&amp;b</key><true/></dict></plist>").unwrap(),
            json!({"a&b": true})
        );
        assert!(load("<plist><string>&#0;</string></plist>").is_err());
        assert!(load("<plist><string>&#x110000;</string></plist>").is_err());
        let sys = "<?xml version=\"1.0\"?><!DOCTYPE plist SYSTEM \"x.dtd\" [ <!ELEMENT a ANY> ]><plist><string>&x;</string></plist>";
        assert_eq!(load_raw(sys.as_bytes()).unwrap(), json!(""));
        let standalone = "<?xml version=\"1.0\" standalone=\"yes\"?><!DOCTYPE plist SYSTEM \"x.dtd\"><plist><string>&x;</string></plist>";
        assert!(load_raw(standalone.as_bytes()).is_err());
        assert!(
            load_raw(b"<?xml version=\"1.0\"?><!DOCTYPE plist><plist><string>&x;</string></plist>")
                .is_err()
        );
        assert!(load_raw(b"<?xml version=\"1.0\"?><!DOCTYPE a><!DOCTYPE b><plist/>").is_err());
    }

    #[test]
    fn builder_follows_plistlib() {
        assert_eq!(load("<plist><dict/><array/></plist>").unwrap(), json!([]));
        assert_eq!(
            load("<plist><dict><key></key><string>v</string><key></key></dict></plist>").unwrap(),
            json!({"": "v"})
        );
        let dup = "<plist><dict><key>a</key><integer>1</integer><key>b</key><true/><key>a</key><integer>2</integer></dict></plist>";
        let got = load(dup).unwrap();
        assert_eq!(got, json!({"a": 2, "b": true}));
        assert_eq!(
            got.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["a", "b"]
        );
        let ints = "<plist><array><integer> 1_0 </integer><integer>0x_ff</integer><integer>-5</integer></array></plist>";
        assert_eq!(load(ints).unwrap(), json!([10, 255, -5]));
        let big = load("<plist><integer>99999999999999999999999</integer></plist>").unwrap();
        // exact at any size (the JSON rule), as Python's int
        assert_eq!(
            mm_base::pyjson::dumps_default(&big),
            "99999999999999999999999"
        );
        assert!(mm_base::pyjson::value_is_int(&big));
        let real = load("<plist><real>1_0.5</real></plist>").unwrap();
        assert!(!mm_base::pyjson::value_is_int(&real) && real.is_number());
        // Python's int() takes Unicode decimal digits
        assert_eq!(
            load("<plist><integer>\u{0661}\u{0662}</integer></plist>").unwrap(),
            json!(12)
        );
        assert!(load("<plist><real>x</real></plist>").is_err());
        assert!(load("<plist><key>x</key></plist>").is_err()); // Python: IndexError
        assert_eq!(
            load("<plist><foo><string>s</string></foo></plist>").unwrap(),
            json!("s")
        );
        assert_eq!(
            load("<plist><string>a<b/>c</string></plist>").unwrap(),
            json!("c")
        );
        assert!(load("<plist><dict><key>a</key></dict></plist>").is_err());
        assert_eq!(
            load("<plist version=\"1.0\" a='x'><true/></plist>").unwrap(),
            json!(true)
        );
        assert_eq!(load("<plist><true/></plist >").unwrap(), json!(true));
        assert_eq!(
            load("<plist><?foo bar?><true/></plist>").unwrap(),
            json!(true)
        );
    }

    #[test]
    fn dates_and_data() {
        assert!(load("<plist><date>2020Z</date></plist>").is_err());
        assert!(load("<plist><date>2020-02-30Z</date></plist>").is_err());
        assert!(
            load("<plist><date>2020-02-29T01Zjunk</date></plist>")
                .unwrap()
                .is_f64()
        );
        assert!(
            load("<plist><data>aGVsbG8=</data></plist>")
                .unwrap()
                .is_f64()
        );
        assert!(load("<plist><data>aGVsb</data></plist>").is_err());
        assert!(load("<plist><data>\u{e9}</data></plist>").unwrap().is_f64());
        for (s, ok) in [
            ("aGVsbA", false),
            ("aGVsbA=", false),
            ("aGVsbA==", true),
            ("aG=Vs", true),
            ("aGVs=bG8=", true),
            ("aGVsbG8=junk", false),
            ("====", true),
            ("a===", false),
            ("ab=c=", true),
            ("aGVsbG8", false),
            ("aGVsbG8=j", true),
            ("aGVsbG8=ju", false),
            ("aGVsbA==ab==", true),
            ("aGVsbA=x=", true),
            ("ab=", false),
            ("abc=d", true),
            ("a=bc=", true),
            ("ab\n==", true),
        ] {
            assert_eq!(base64_ok(s), ok, "{s}");
        }
    }

    #[test]
    fn well_formedness_errors() {
        for body in [
            "",
            "<plist/>x",
            "<plist><string>\u{1}</string></plist>",
            "<plist><string>\u{fffe}</string></plist>",
            "<plist a=\"1\" a=\"2\"><true/></plist>",
            "<plist a=\"1\"b=\"2\"><true/></plist>",
            "<plist><!-- a -- b --><true/></plist>",
            "<plist><string>a]]>b</string></plist>",
            "<plist><string>a & b</string></plist>",
            "<plist a=\"<\"><true/></plist>",
            "<plist><dict></array></plist>",
            "<1plist/>",
            "<plist>",
        ] {
            assert!(load(body).is_err(), "{body:?}");
        }
        assert!(load_raw(b"<?xml?>bad").is_err());
        assert!(load_raw(b" <?xml version=\"1.0\"?><plist><true/></plist>").is_err());
        assert!(
            load_raw(b"<?xml encoding=\"utf-8\" version=\"1.0\"?><plist><true/></plist>").is_err()
        );
        assert!(load_raw(b"<?xml version=\"1.0\"?><plist><string>\xff</string></plist>").is_err());
        assert!(load_raw(b"<?xml version=\"1.0\" encoding=\"us-ascii\"?><plist><string>\xc3\xa9</string></plist>").is_err());
        let latin = load_raw(
            b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><plist><string>\xe9</string></plist>",
        );
        assert_eq!(latin.unwrap(), json!("\u{e9}"));
        assert_eq!(
            load_raw(b"<?xml version='1.0'?><plist><true/></plist>").unwrap(),
            json!(true)
        );
        assert_eq!(
            load_raw(b"<?xml version=\"2.0\"?><plist><true/></plist>").unwrap(),
            json!(true)
        );
        assert_eq!(
            load_raw(b"<?xml version=\"1.0\"?><a:plist xmlns:a=\"u\"><true/></a:plist>").unwrap(),
            json!(true)
        );
    }

    #[test]
    fn bounds_come_before_decoding() {
        let raw = format!("{H}<plist><true/></plist>");
        assert!(matches!(
            parse_plist_with(raw.as_bytes(), 12, 3, 16384),
            Err(Fail::Cut(_))
        ));
        assert!(matches!(
            parse_plist_with(raw.as_bytes(), 12, 1 << 21, 1),
            Err(Fail::Cut(_))
        ));
        let ent = format!("{H}<!DOCTYPE p [<!entity x \"y\">]><plist/>");
        assert!(matches!(
            parse_plist_with(ent.as_bytes(), 12, 1 << 21, 16384),
            Err(Fail::Invalid(_))
        ));
        let deep = format!(
            "{H}<plist>{}{}</plist>",
            "<array>".repeat(13),
            "</array>".repeat(13)
        );
        assert!(matches!(
            parse_plist_with(deep.as_bytes(), 12, 1 << 21, 16384),
            Err(Fail::Cut(_))
        ));
        let ok = format!(
            "{H}<plist>{}<array/>{}</plist>",
            "<array>".repeat(12),
            "</array>".repeat(12)
        );
        assert!(parse_plist_with(ok.as_bytes(), 12, 1 << 21, 16384).is_ok());
        let unbalanced = format!("{H}<plist></dict><dict/></plist>");
        assert!(matches!(
            parse_plist_with(unbalanced.as_bytes(), 12, 1 << 21, 16384),
            Err(Fail::Cut(_))
        ));
    }
}
