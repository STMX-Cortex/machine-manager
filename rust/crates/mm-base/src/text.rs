// SPDX-License-Identifier: Apache-2.0
//! `core/mmtext.py`: the cleaning and masking of text an agent can make, for every output and file (design C-17,
//! C-20 to C-23). Pure functions; every writer goes through them.
//!
//! The Python patterns use `\b`, `\s`, `\S`, IGNORECASE and look-arounds; the `regex` crate's versions of these
//! differ or are missing. Each rule below names its Python pattern and does the same: Python's white space set,
//! Python's word characters for `\b` (checked by hand at the match start), the four extra letters that
//! IGNORECASE gives `[A-Z]` in Python (`İ ı ſ K`), and the look-arounds written by hand.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use regex::{Captures, Regex};
use serde_json::{Map, Value};

use crate::{py, pyjson};

/// The Unicode categories whose characters outputs show as [`CONTROL_STAND_IN`].
pub const BAD_CATEGORIES: [&str; 4] = ["Cc", "Cf", "Zl", "Zp"];
/// What is shown in place of each of them (plain ASCII, safe on every terminal).
pub const CONTROL_STAND_IN: &str = "?";
/// The characters a plain `key=value` value may hold bare (Python `BARE`, used with `fullmatch`).
pub const BARE: &str = r"[A-Za-z0-9._/:@+,~-]+";
/// The stored command of an alert whose command would have named an agent value that cleaning changes.
pub const WITHHELD_COMMAND: &str = "(withheld)";
/// The default longest line any pattern sees (C-22).
pub const TEXT_LINE_MAX_DEFAULT: usize = 4096;
/// The end of a cut line.
pub const CUT_MARK: &str = "[...cut]";
/// What stands in place of a private key block.
pub const KEY_MARK: &str = "***PRIVATE KEY***";

static TEXT_LINE_MAX: AtomicUsize = AtomicUsize::new(TEXT_LINE_MAX_DEFAULT);

/// Use n as TEXT_LINE_MAX (the profile's text_line_max).
pub fn set_text_line_max(n: usize) {
    TEXT_LINE_MAX.store(n, Ordering::Relaxed);
}

/// The TEXT_LINE_MAX in force.
pub fn text_line_max() -> usize {
    TEXT_LINE_MAX.load(Ordering::Relaxed)
}

fn cut_mark_len() -> usize {
    CUT_MARK.chars().count()
}

/// `BARE.fullmatch(s)`.
pub fn is_bare(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._/:@+,~-".contains(c))
}

/// One line as a pattern may see it: at most TEXT_LINE_MAX characters; a longer line keeps its start and ends with
/// CUT_MARK.
pub fn cut(line: &str) -> String {
    let max = text_line_max();
    if py::str_len(line) <= max {
        return line.to_string();
    }
    // Python: line[:TEXT_LINE_MAX - len(CUT_MARK)]
    let end = i64::try_from(max)
        .unwrap_or(i64::MAX)
        .saturating_sub(i64::try_from(cut_mark_len()).unwrap_or(0));
    format!("{}{CUT_MARK}", py::slice(line, None, Some(end)))
}

/// A text for mask(): at most limit characters, and fewer than TEXT_LINE_MAX - len(CUT_MARK); a longer text loses
/// its last, possibly split, word (CUT_MARK when there is no white space before the cut).
pub fn bounded(text: &str, limit: i64) -> String {
    let room = i64::try_from(text_line_max().saturating_sub(cut_mark_len())).unwrap_or(i64::MAX);
    let work = limit.min(room).max(1);
    let work_u = usize::try_from(work).unwrap_or(usize::MAX);
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= work_u {
        return text.to_string();
    }
    let head = chars.get(..work_u).unwrap_or(&chars);
    let next_space = chars.get(work_u).is_some_and(|c| py::is_space(*c));
    if next_space {
        return head.iter().collect();
    }
    let mut i = head.len();
    while i > 0
        && !head
            .get(i.saturating_sub(1))
            .is_some_and(|c| py::is_space(*c))
    {
        i = i.saturating_sub(1);
    }
    if i == 0 {
        CUT_MARK.to_string()
    } else {
        head.get(..i.saturating_sub(1))
            .unwrap_or(&[])
            .iter()
            .collect()
    }
}

/// The records of a text: split at its line feeds only, a final empty part dropped.
pub fn split_lines(text: &str) -> Vec<&str> {
    let mut parts: Vec<&str> = text.split('\n').collect();
    if parts.last() == Some(&"") {
        parts.pop();
    }
    parts
}

/// (line, line end) for each line of text split at its line feeds, the line cut; the end is "\n", or "" for the
/// last line (none after a final line feed).
pub fn lines(text: &str) -> Vec<(String, &'static str)> {
    let pieces: Vec<&str> = text.split('\n').collect();
    let last = pieces.len().saturating_sub(1);
    let mut out = Vec::with_capacity(pieces.len());
    for (i, piece) in pieces.iter().enumerate() {
        if i == last && piece.is_empty() {
            break;
        }
        out.push((cut(piece), if i < last { "\n" } else { "" }));
    }
    out
}

/// A match that [`search`] found in one cut line: the line and the spans of its groups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineMatch {
    pub line: String,
    pub spans: Vec<Option<(usize, usize)>>,
}

impl LineMatch {
    fn from_caps(line: &str, caps: &Captures<'_>) -> LineMatch {
        LineMatch {
            line: line.to_string(),
            spans: caps
                .iter()
                .map(|m| m.map(|m| (m.start(), m.end())))
                .collect(),
        }
    }

    /// `m.group(i)`: None when the group took no part (or does not exist).
    pub fn group(&self, i: usize) -> Option<&str> {
        let (a, b) = (*self.spans.get(i)?)?;
        self.line.get(a..b)
    }
}

/// The first match of rx in one line of text, each line cut (C-22); None when none.
pub fn search(rx: &Regex, text: &str) -> Option<LineMatch> {
    for (body, _) in lines(text) {
        if let Some(c) = rx.captures(&body) {
            return Some(LineMatch::from_caps(&body, &c));
        }
    }
    None
}

/// True when a line of text is longer than TEXT_LINE_MAX.
pub fn too_long(text: &str) -> bool {
    let max = text_line_max();
    text.split('\n').any(|l| py::str_len(l) > max)
}

/// A copied text for a file of machine-manager's: split at its line feeds, each line cut and cleaned. keep:
/// characters that stay (a tab-separated log's tab).
pub fn log_text(text: &str, keep: &str) -> String {
    text.split('\n')
        .map(|line| clean(&cut(line), keep))
        .collect::<Vec<_>>()
        .join("\n")
}

/// text holds a BAD_CATEGORIES character (a command that does is withheld).
pub fn has_controls(text: &str) -> bool {
    text.chars().any(crate::unicode::is_bad)
}

/// An agent value as outputs show it: each BAD_CATEGORIES character and each `|` as CONTROL_STAND_IN (but the
/// characters in keep).
pub fn clean(text: &str, keep: &str) -> String {
    text.chars()
        .map(|c| {
            if keep.contains(c) {
                c.to_string()
            } else if c == '|' || crate::unicode::is_bad(c) {
                CONTROL_STAND_IN.to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// clean() over every string inside lists and dicts (keys too).
pub fn clean_obj(o: &Value) -> Value {
    match o {
        Value::String(s) => Value::String(clean(s, "")),
        Value::Array(a) => Value::Array(a.iter().map(clean_obj).collect()),
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, v) in m {
                out.insert(clean(k, ""), clean_obj(v));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// An agent value inside plain output or an alert's free text: cleaned and masked, and JSON-quoted unless every
/// character is one of BARE's.
pub fn quoted(value: &str) -> String {
    let v = mask(&clean(value, ""));
    if is_bare(&v) { v } else { pyjson::quote(&v) }
}

/// machine-manager's command `template % values`, each value shell-quoted; WITHHELD_COMMAND when cleaning or
/// masking changes any of the values. The template knows `%s` and `%%`.
pub fn command_with(template: &str, values: &[&str]) -> String {
    if values.iter().any(|v| clean(v, "") != *v || mask(v) != *v) {
        return WITHHELD_COMMAND.to_string();
    }
    let mut out = String::new();
    let mut vals = values.iter();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '%' {
            match chars.peek() {
                Some('s') => {
                    chars.next();
                    out.push_str(&py::shlex_quote(vals.next().copied().unwrap_or("")));
                    continue;
                }
                Some('%') => {
                    chars.next();
                    out.push('%');
                    continue;
                }
                _ => {}
            }
        }
        out.push(c);
    }
    out
}

// --------------------------------------------------------------------------------------------- masking

/// The letters IGNORECASE adds in Python: `[A-Z]` also matches İ ı ſ K.
const CI_EXTRA: &str = "\u{130}\u{131}\u{17F}\u{212A}";

/// A pattern's ASCII letters as Python IGNORECASE matches them (outside classes only).
fn ci(p: &str) -> String {
    let mut out = String::new();
    for c in p.chars() {
        if c.is_ascii_alphabetic() {
            let l = c.to_ascii_lowercase();
            let u = c.to_ascii_uppercase();
            let extra = match l {
                'i' => "\u{130}\u{131}",
                's' => "\u{17F}",
                'k' => "\u{212A}",
                _ => "",
            };
            out.push_str(&format!("[{l}{u}{extra}]"));
        } else {
            out.push(c);
        }
    }
    out
}

fn sp() -> String {
    format!("[{}]", py::space_class())
}

fn nsp() -> String {
    format!("[^{}]", py::space_class())
}

type Rx = LazyLock<Option<Regex>>;

// _SECRET_RES[0]: (?i)\b([A-Z0-9_]*(?:TOKEN|SECRET|PASSWORD|PASSWD|PASSPHRASE|API_?KEY|ACCESS_?KEY|PRIVATE_?KEY
// |_KEY|CREDENTIALS?|AUTH))(\s*[=:]\s*)("[^"]*"|'[^']*'|\S+)   (\b checked by hand)
static R_ASSIGN: Rx = LazyLock::new(|| {
    let kw = ci(
        "TOKEN|SECRET|PASSWORD|PASSWD|PASSPHRASE|API_?KEY|ACCESS_?KEY|PRIVATE_?KEY|_KEY|CREDENTIALS?|AUTH",
    );
    let (s, ns) = (sp(), nsp());
    Regex::new(&format!(
        "([A-Za-z0-9_{CI_EXTRA}]*(?:{kw}))({s}*[=:]{s}*)(\"[^\"]*\"|'[^']*'|{ns}+)"
    ))
    .ok()
});

// _SECRET_RES[1]: (?i)(--(?:token|password|passphrase|secret|api-key|key|auth)(?:=|\s+))(\S+)
static R_FLAG: Rx = LazyLock::new(|| {
    let kw = ci("token|password|passphrase|secret|api-key|key|auth");
    let (s, ns) = (sp(), nsp());
    Regex::new(&format!("(--(?:{kw})(?:=|{s}+))({ns}+)")).ok()
});

// _SECRET_RES[2]: (?i)\b(bearer|basic|token)(\s+)([A-Za-z0-9._~+/=-]{8,})   (\b checked by hand)
static R_BEARER: Rx = LazyLock::new(|| {
    let kw = ci("bearer|basic|token");
    let s = sp();
    Regex::new(&format!("({kw})({s}+)([A-Za-z0-9._~+/={CI_EXTRA}-]{{8,}})")).ok()
});

// _SECRET_RES[3]: \b(gh[pousr]_...|...|(?<![A-Za-z0-9_-])eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9._-]{10,})
// (\b and the JWT look-behind checked by hand)
static R_PREFIX: Rx = LazyLock::new(|| {
    Regex::new(concat!(
        r"(gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|sk-[A-Za-z0-9_-]{16,}|xox[abpr]-[A-Za-z0-9-]{10,}",
        r"|AKIA[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{30,}|eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9._-]{10,})"
    ))
    .ok()
});

static R_KEY_BEGIN: Rx = LazyLock::new(|| Regex::new(r"-----BEGIN [A-Z ]*PRIVATE KEY-----").ok());
static R_KEY_END: Rx = LazyLock::new(|| Regex::new(r"-----END [A-Z ]*PRIVATE KEY-----").ok());

/// Every pattern compiles (a unit test checks it; a pattern that did not would be skipped, never a panic).
pub fn patterns_ok() -> bool {
    [
        &R_ASSIGN,
        &R_FLAG,
        &R_BEARER,
        &R_PREFIX,
        &R_KEY_BEGIN,
        &R_KEY_END,
    ]
    .iter()
    .all(|r| r.is_some())
}

fn prev_char(t: &str, at: usize) -> Option<char> {
    t.get(..at).and_then(|h| h.chars().next_back())
}

/// Python's `\b` before a word character at `at`: the character before is no Python word character.
fn word_start(t: &str, at: usize) -> bool {
    !prev_char(t, at).is_some_and(py::is_word)
}

fn next_pos(t: &str, at: usize) -> usize {
    t.get(at..)
        .and_then(|r| r.chars().next())
        .map_or(t.len().saturating_add(1), |c| {
            at.saturating_add(c.len_utf8())
        })
}

/// `rx.sub(repl, t)` where a match counts only when `accept(t, start)` (the hand-written `\b` and look-behind).
fn sub_with(
    rx: &Rx,
    t: &str,
    accept: impl Fn(&str, usize) -> bool,
    repl: impl Fn(&Captures<'_>) -> String,
) -> String {
    let Some(rx) = rx.as_ref() else {
        return t.to_string();
    };
    let mut out = String::new();
    let (mut last, mut pos) = (0usize, 0usize);
    while pos <= t.len() {
        let Some(caps) = rx.captures_at(t, pos) else {
            break;
        };
        let Some(m) = caps.get(0) else { break };
        if !accept(t, m.start()) {
            pos = next_pos(t, m.start());
            continue;
        }
        out.push_str(t.get(last..m.start()).unwrap_or(""));
        out.push_str(&repl(&caps));
        last = m.end();
        pos = if m.end() > m.start() {
            m.end()
        } else {
            next_pos(t, m.end())
        };
    }
    out.push_str(t.get(last..).unwrap_or(""));
    out
}

fn group<'a>(c: &Captures<'a>, i: usize) -> &'a str {
    c.get(i).map_or("", |m| m.as_str())
}

/// _SECRET_RES[6]: `(?i)(://[^/\s:@]*:)((?:[^@\s:]|:(?!//))+)(@)`: a URL's password, by hand.
fn mask_url_passwords(t: &str) -> String {
    let mut out = String::new();
    let (mut last, mut from) = (0usize, 0usize);
    while let Some(off) = t.get(from..).and_then(|r| r.find("://")) {
        let s = from.saturating_add(off);
        let mut j = s.saturating_add(3);
        // [^/\s:@]*
        while let Some(c) = t.get(j..).and_then(|r| r.chars().next()) {
            if c == '/' || c == ':' || c == '@' || py::is_space(c) {
                break;
            }
            j = j.saturating_add(c.len_utf8());
        }
        let matched = if t.get(j..).is_some_and(|r| r.starts_with(':')) {
            let g1_end = j.saturating_add(1);
            let mut k = g1_end;
            // (?:[^@\s:]|:(?!//))+
            while let Some(c) = t.get(k..).and_then(|r| r.chars().next()) {
                if c == '@' || py::is_space(c) {
                    break;
                }
                if c == ':'
                    && t.get(k.saturating_add(1)..)
                        .is_some_and(|r| r.starts_with("//"))
                {
                    break;
                }
                k = k.saturating_add(c.len_utf8());
            }
            if k > g1_end && t.get(k..).is_some_and(|r| r.starts_with('@')) {
                Some((g1_end, k))
            } else {
                None
            }
        } else {
            None
        };
        match matched {
            Some((g1_end, k)) => {
                out.push_str(t.get(last..g1_end).unwrap_or(""));
                out.push_str("***@");
                last = k.saturating_add(1);
                from = last;
            }
            None => from = s.saturating_add(1),
        }
    }
    out.push_str(t.get(last..).unwrap_or(""));
    out
}

fn path_lead(c: char) -> bool {
    py::is_space(c) || "\"'=([,".contains(c)
}

/// The spans of `_PATH_RE` = `(?:^|(?<=[\s"'=(\[,]))(?:~|\.\.?)?/[^\s"']*` over t, in order, by hand.
fn path_spans(t: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < t.len() {
        let ok_start = i == 0 || prev_char(t, i).is_some_and(path_lead);
        let rest = t.get(i..).unwrap_or("");
        let lead = if !ok_start {
            None
        } else if rest.starts_with("~/") || rest.starts_with("./") {
            Some(2)
        } else if rest.starts_with("../") {
            Some(3)
        } else if rest.starts_with('/') {
            Some(1)
        } else {
            None
        };
        match lead {
            Some(n) => {
                let mut e = i.saturating_add(n);
                while let Some(c) = t.get(e..).and_then(|r| r.chars().next()) {
                    if py::is_space(c) || c == '"' || c == '\'' {
                        break;
                    }
                    e = e.saturating_add(c.len_utf8());
                }
                out.push((i, e));
                i = e;
            }
            None => i = next_pos(t, i),
        }
    }
    out
}

fn random_class(c: char) -> bool {
    c.is_ascii_alphanumeric() || "+_=-".contains(c)
}

/// A long word that looks random: letters and digits mixed, high entropy (hex digests and UUIDs stay).
fn looks_random(w: &str) -> bool {
    let has_digit = w.chars().any(|c| c.is_ascii_digit());
    let has_alpha = w.chars().any(|c| c.is_ascii_alphabetic());
    let hexish = !w.is_empty() && w.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    if !(has_digit && has_alpha) || hexish {
        return false;
    }
    let mut counts: Vec<(char, usize)> = Vec::new();
    for c in w.chars() {
        match counts.iter_mut().find(|(k, _)| *k == c) {
            Some((_, n)) => *n = n.saturating_add(1),
            None => counts.push((c, 1)),
        }
    }
    #[allow(clippy::cast_precision_loss)]
    let n = py::str_len(w) as f64;
    let mut ent = 0.0f64;
    for (_, c) in counts {
        #[allow(clippy::cast_precision_loss)]
        let p = c as f64 / n;
        ent -= p * p.log2();
    }
    ent >= 4.2
}

/// _SECRET_RES[5]: `(?<![A-Za-z0-9+_=-])[A-Za-z0-9+_=-]{32,}(?![A-Za-z0-9+_=-])` (whole runs of 32 or more), kept
/// inside a path, else masked when it looks random.
fn mask_random_words(t: &str) -> String {
    let paths = path_spans(t);
    let starts: Vec<usize> = paths.iter().map(|p| p.0).collect();
    let mut out = String::new();
    let (mut last, mut i) = (0usize, 0usize);
    let b = t.as_bytes();
    while i < b.len() {
        if !b.get(i).is_some_and(|&c| random_class(char::from(c))) {
            i = i.saturating_add(1);
            continue;
        }
        let s = i;
        while b.get(i).is_some_and(|&c| random_class(char::from(c))) {
            i = i.saturating_add(1);
        }
        if i.saturating_sub(s) < 32 {
            continue;
        }
        let word = t.get(s..i).unwrap_or("");
        let k = starts.partition_point(|&a| a <= s);
        let in_path = k > 0 && paths.get(k.saturating_sub(1)).is_some_and(|p| i <= p.1);
        if !in_path && looks_random(word) {
            out.push_str(t.get(last..s).unwrap_or(""));
            out.push_str("***");
            last = i;
        }
    }
    out.push_str(t.get(last..).unwrap_or(""));
    out
}

/// mask()'s rules on one cut line (no private key block).
fn mask_line(t: &str) -> String {
    let t = sub_with(&R_ASSIGN, t, word_start, |c| {
        format!("{}{}***", group(c, 1), group(c, 2))
    });
    let t = sub_with(&R_FLAG, &t, |_, _| true, |c| format!("{}***", group(c, 1)));
    let t = sub_with(&R_BEARER, &t, word_start, |c| {
        format!("{}{}***", group(c, 1), group(c, 2))
    });
    let t = sub_with(
        &R_PREFIX,
        &t,
        |t, at| {
            word_start(t, at)
                && !(t.get(at..).is_some_and(|r| r.starts_with("eyJ"))
                    && prev_char(t, at) == Some('-'))
        },
        |_| "***".to_string(),
    );
    let t = mask_url_passwords(&t);
    mask_random_words(&t)
}

/// The end of the `_QUOTED_PART` = `"(?:[^"\\]|\\.)*"` match at i (a quote), by hand.
fn quoted_part_end(t: &str, i: usize) -> Option<usize> {
    let mut it = t.get(i.saturating_add(1)..)?.char_indices();
    while let Some((k, c)) = it.next() {
        match c {
            '"' => return Some(i.saturating_add(1).saturating_add(k).saturating_add(1)),
            '\\' => match it.next() {
                Some((_, n)) if n != '\n' => {}
                _ => return None,
            },
            _ => {}
        }
    }
    None
}

/// mask_line() with each quoted part held whole: a rule takes a whole quoted part or none of it; each part left is
/// masked inside its quotes.
fn mask_line_keep_quotes(t: &str) -> String {
    if t.contains('\0') {
        return mask_line(t);
    }
    let mut held: Vec<&str> = Vec::new();
    let mut joined = String::new();
    let mut pos = 0usize;
    while let Some(off) = t.get(pos..).and_then(|r| r.find('"')) {
        let i = pos.saturating_add(off);
        let Some(end) = quoted_part_end(t, i) else {
            break;
        };
        held.push(
            t.get(i.saturating_add(1)..end.saturating_sub(1))
                .unwrap_or(""),
        );
        joined.push_str(t.get(pos..i).unwrap_or(""));
        joined.push_str(&format!("\0{}\0", held.len().saturating_sub(1)));
        pos = end;
    }
    joined.push_str(t.get(pos..).unwrap_or(""));
    let masked = mask_line(&joined);
    // _HOLE_RE = "\x00([0-9]+)\x00"
    let mut out = String::new();
    let mut rest = masked.as_str();
    while let Some(z) = rest.find('\0') {
        let after = rest.get(z.saturating_add(1)..).unwrap_or("");
        let nd = after.bytes().take_while(u8::is_ascii_digit).count();
        let hole = nd > 0 && after.as_bytes().get(nd) == Some(&0);
        let part = if hole {
            after
                .get(..nd)
                .and_then(|d| d.parse::<usize>().ok())
                .and_then(|n| held.get(n))
        } else {
            None
        };
        match part {
            Some(p) => {
                out.push_str(rest.get(..z).unwrap_or(""));
                out.push('"');
                out.push_str(&mask_line(p));
                out.push('"');
                rest = after.get(nd.saturating_add(1)..).unwrap_or("");
            }
            None => {
                out.push_str(rest.get(..z.saturating_add(1)).unwrap_or(""));
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn mask_with(text: &str, one_line: fn(&str) -> String) -> String {
    if text.is_empty() {
        return String::new();
    }
    let (Some(kb), Some(ke)) = (R_KEY_BEGIN.as_ref(), R_KEY_END.as_ref()) else {
        return text.to_string();
    };
    let mut out = String::new();
    let mut in_key = false;
    for (body, end) in lines(text) {
        if in_key {
            let Some(m) = ke.find(&body) else { continue };
            in_key = false;
            out.push_str(&one_line(body.get(m.end()..).unwrap_or("")));
            out.push_str(end);
            continue;
        }
        if let Some(b) = kb.find(&body) {
            match ke.find_at(&body, b.end()) {
                None => {
                    out.push_str(&one_line(body.get(..b.start()).unwrap_or("")));
                    out.push_str(KEY_MARK);
                    in_key = true;
                }
                Some(e) => {
                    out.push_str(&one_line(body.get(..b.start()).unwrap_or("")));
                    out.push_str(KEY_MARK);
                    out.push_str(&one_line(body.get(e.end()..).unwrap_or("")));
                    out.push_str(end);
                }
            }
            continue;
        }
        out.push_str(&one_line(&body));
        out.push_str(end);
    }
    out
}

/// Secret-shaped parts of a text replaced by `***`: KEY=value pairs with secret names, --token style flags,
/// bearer strings, known token prefixes, private key blocks (as KEY_MARK), passwords in URLs and long random
/// words. Paths, hex digests and UUIDs are kept. The rules run line by line on cut lines (C-22).
pub fn mask(text: &str) -> String {
    mask_with(text, mask_line)
}

/// mask() of a text that holds quoted values: a rule takes a quoted part whole or not at all, so a closing quote
/// never goes. Each quoted part left is masked inside its quotes.
pub fn mask_keep_quotes(text: &str) -> String {
    mask_with(text, mask_line_keep_quotes)
}

/// mask_keep_quotes() over every string inside lists and dicts (keys too).
pub fn mask_obj(o: &Value) -> Value {
    match o {
        Value::String(s) => Value::String(mask_keep_quotes(s)),
        Value::Array(a) => Value::Array(a.iter().map(mask_obj).collect()),
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, v) in m {
                out.insert(mask_keep_quotes(k), mask_obj(v));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles() {
        assert!(patterns_ok());
    }

    #[test]
    fn basics() {
        assert_eq!(clean("a|b\u{7}\u{200e}c\td", "\t"), "a?b??c\td");
        assert!(has_controls("x\u{2028}") && !has_controls("x y"));
        assert_eq!(quoted("abc"), "abc");
        assert_eq!(quoted(""), "\"\"");
        assert_eq!(quoted("a b"), "\"a b\"");
        assert_eq!(command_with("ls -ld %s", &["a b"]), "ls -ld 'a b'");
        assert_eq!(command_with("ls -ld %s", &["a|b"]), WITHHELD_COMMAND);
        assert_eq!(split_lines("a\nb\n"), vec!["a", "b"]);
        assert_eq!(
            lines("a\nb\n"),
            vec![("a".to_string(), "\n"), ("b".to_string(), "\n")]
        );
        assert_eq!(lines("a"), vec![("a".to_string(), "")]);
    }

    #[test]
    fn masks() {
        assert_eq!(mask("TOKEN=abc def"), "TOKEN=*** def");
        assert_eq!(mask("xTOKEN=abc"), "xTOKEN=***");
        assert_eq!(mask("--token abc"), "--token ***");
        assert_eq!(
            mask("curl -H 'Authorization: Bearer abcdefghijklmnop12'"),
            "curl -H 'Authorization: Bearer ***'"
        );
        assert_eq!(mask("https://u:p4ss@host/x"), "https://u:***@host/x");
        assert_eq!(
            mask("a-eyJhbGciOiJIUzI1.eyJzdWIiOiIxMjM0"),
            "a-eyJhbGciOiJIUzI1.eyJzdWIiOiIxMjM0"
        );
        assert_eq!(mask("x eyJhbGciOiJIUzI1.eyJzdWIiOiIxMjM0"), "x ***");
        assert_eq!(
            mask("/w/go-build1234567890/b001/exe/main"),
            "/w/go-build1234567890/b001/exe/main"
        );
        assert_eq!(
            mask("a\n-----BEGIN RSA PRIVATE KEY-----\nxx\n-----END RSA PRIVATE KEY----- b\n"),
            "a\n***PRIVATE KEY*** b\n"
        );
        assert_eq!(mask_keep_quotes(r#"token="a b" x"#), r#"token=*** x"#);
    }

    #[test]
    fn search_and_objects() {
        let rx = Regex::new(r"b(\d)").unwrap();
        let m = search(&rx, "a\nxb7y\n").unwrap();
        assert_eq!(m.group(0), Some("b7"));
        assert_eq!(m.group(1), Some("7"));
        assert_eq!(m.group(2), None);
        assert!(search(&rx, "").is_none());
        let v = serde_json::json!({"k|": ["a|b", 1, {"TOKEN=x": "TOKEN=y z"}]});
        assert_eq!(
            clean_obj(&v),
            serde_json::json!({"k?": ["a?b", 1, {"TOKEN=x": "TOKEN=y z"}]})
        );
        assert_eq!(
            mask_obj(&v),
            serde_json::json!({"k|": ["a|b", 1, {"TOKEN=***": "TOKEN=*** z"}]})
        );
        assert_eq!(log_text("a\tb|\nc", "\t"), "a\tb?\nc");
        assert!(!too_long("abc"));
    }
}
