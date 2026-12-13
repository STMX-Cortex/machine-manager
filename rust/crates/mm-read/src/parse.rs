// SPDX-License-Identifier: Apache-2.0
//! `mmread`'s text parsers: every one takes text, so tests feed fake inputs.

use std::sync::OnceLock;

use mm_base::py::{int_parse, parse_float, parse_int, split_ws, strip};
use mm_base::pyjson::number_to_f64;
use mm_base::text::{cut, search, split_lines};
use regex::Regex;
use serde_json::{Map, Value};

use crate::num;

/// A regex built once. The patterns are fixed text that compiles; were one to fail, it matches nothing.
pub(crate) fn rx(cell: &'static OnceLock<Option<Regex>>, pattern: &str) -> Option<&'static Regex> {
    cell.get_or_init(|| Regex::new(pattern).ok()).as_ref()
}

/// Python `float(text)` for command text (`mm_base::py::parse_float`, R2a B7); `None` where Python raises. A
/// non-finite result (`nan`, `inf`, a decimal beyond the float range) is invalid input too (PORT.md, Explicit
/// exceptions; R2a B5): the row or reading takes the path of other unparseable text, never a null for a number.
fn py_float(text: &str) -> Option<f64> {
    parse_float(text).filter(|v| v.is_finite())
}

/// Python `int(text)` (base 10) as an exact JSON int of any size (R2a B4); `None` where Python raises.
fn py_int_exact(text: &str) -> Option<Value> {
    int_parse(text, 10)
}

/// Python `float(int(text))`: the int to the nearest float; `None` where `int` raises, or where the int is too
/// large for a float (Python's OverflowError).
fn py_int_f64(text: &str) -> Option<f64> {
    match py_int_exact(text)? {
        Value::Number(n) => number_to_f64(&n).ok(),
        _ => None,
    }
}

/// `parse_vm_stat`: vm_stat output -> {"page_size": n, "<name>": pages}, in the order Python fills the dict.
/// Numbers are exact JSON ints of any size, as Python's int (R2a B4).
pub fn parse_vm_stat(text: &str) -> Map<String, Value> {
    static PAGE: OnceLock<Option<Regex>> = OnceLock::new();
    static LINE: OnceLock<Option<Regex>> = OnceLock::new();
    let mut out = Map::new();
    if let Some(n) = rx(&PAGE, r"page size of (\d+) bytes")
        .and_then(|r| r.captures(text))
        .and_then(|c| py_int_exact(c.get(1)?.as_str()))
    {
        out.insert("page_size".into(), n);
    }
    let Some(line_rx) = rx(&LINE, r#"^"?([^":]+)"?:\s+(\d+)\.?$"#) else {
        return out;
    };
    for line in mm_plat::splitlines(text) {
        if let Some(c) = line_rx.captures(strip(line, None))
            && let (Some(name), Some(v)) =
                (c.get(1), c.get(2).and_then(|v| py_int_exact(v.as_str())))
        {
            out.insert(strip(name.as_str(), None).to_string(), v);
        }
    }
    out
}

/// `parse_memory_pressure`: "System-wide memory free percentage: N%" -> N. A capture Python's `float` refuses
/// ("1.2.3") raises ValueError there; here it is `None`.
pub fn parse_memory_pressure(text: &str) -> Option<f64> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    let c = rx(&R, r"System-wide memory free percentage:\s*([0-9.]+)%")?.captures(text)?;
    py_float(c.get(1)?.as_str())
}

fn unit_mb(unit: &str) -> Option<f64> {
    match unit {
        "K" => Some(1.0 / 1024.0),
        "M" => Some(1.0),
        "G" => Some(1024.0),
        _ => None,
    }
}

/// `parse_swapusage`: "total = 2048.00M  used = 499.38M ..." -> (total_mb, used_mb).
pub fn parse_swapusage(text: &str) -> Option<(f64, f64)> {
    static T: OnceLock<Option<Regex>> = OnceLock::new();
    static U: OnceLock<Option<Regex>> = OnceLock::new();
    let one = |r: &Regex| -> Option<f64> {
        let c = r.captures(text)?;
        Some(py_float(c.get(1)?.as_str())? * unit_mb(c.get(2)?.as_str())?)
    };
    let total = one(rx(&T, r"\btotal\s*=\s*([0-9.]+)([KMG])")?)?;
    let used = one(rx(&U, r"\bused\s*=\s*([0-9.]+)([KMG])")?)?;
    Some((total, used))
}

/// `parse_loadavg`: the first three `N.N` numbers.
pub fn parse_loadavg(text: &str) -> Option<(f64, f64, f64)> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    // A number beyond the float range fails the reading; it never shifts the later numbers forward.
    let nums: Vec<Option<f64>> = rx(&R, r"[0-9]+\.[0-9]+")?
        .find_iter(text)
        .take(3)
        .map(|m| py_float(m.as_str()))
        .collect();
    match nums.as_slice() {
        [Some(a), Some(b), Some(c)] => Some((*a, *b, *c)),
        _ => None,
    }
}

/// `parse_df_free_gb`: `df -k <volume>` -> free GB (10^9 bytes): the fourth column of the last non-blank line.
pub fn parse_df_free_gb(text: &str) -> Option<f64> {
    let lines: Vec<&str> = mm_plat::splitlines(text)
        .into_iter()
        .filter(|l| !strip(l, None).is_empty())
        .collect();
    if lines.len() < 2 {
        return None;
    }
    let parts = split_ws(lines.last()?);
    // Python `int(kb) * 1024 / 1e9`: the exact int to a float (scaling by 1024 is exact), None on overflow.
    let kb = py_int_f64(parts.get(3)?)?;
    Some(kb * 1024.0 / 1e9).filter(|v| v.is_finite())
}

/// `parse_pmset`: `pmset -g batt` -> on AC power, on battery, or unknown.
pub fn parse_pmset(text: &str) -> Option<bool> {
    if text.contains("AC Power") {
        Some(true)
    } else if text.contains("Battery Power") {
        Some(false)
    } else {
        None
    }
}

/// `parse_kernel_line`: a `log stream --style ndjson` line (or a plain log line) -> the event dict of the two
/// memorystatus events, or `None`. The pattern sees the message's lines cut (`mmtext.search`).
///
/// `_KERNEL_RE`: `memorystatus: (suspending (\S.*) \[(\d+)\] due to (.*)|triggering no paging space action)`. The
/// name runs to the LAST " [<pid>] due to ": greedy `.*` in a leftmost-first engine picks the same split as
/// Python's backtracking.
pub fn parse_kernel_line(line: &str) -> Option<Value> {
    static KERNEL: OnceLock<Option<Regex>> = OnceLock::new();
    static STAMP: OnceLock<Option<Regex>> = OnceLock::new();
    let (text, stamp): (Option<String>, Value) = match mm_base::pyjson::loads(line) {
        Ok(Value::Object(d)) => {
            let text = match d.get("eventMessage") {
                None => Some(String::new()),
                Some(Value::String(s)) => Some(s.clone()),
                Some(_) => None, // not a str: the pattern sees ""
            };
            (text, d.get("timestamp").cloned().unwrap_or(Value::Null))
        }
        Ok(_) => (Some(line.to_string()), Value::Null),
        Err(_) => {
            let head = cut(line);
            let stamp = rx(&STAMP, r"^(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\.\d+)")
                .and_then(|r| r.captures(&head))
                .and_then(|c| c.get(1))
                .map_or(Value::Null, |m| Value::from(m.as_str()));
            (Some(line.to_string()), stamp)
        }
    };
    let pattern = rx(
        &KERNEL,
        r"memorystatus: (suspending (\S.*) \[(\d+)\] due to (.*)|triggering no paging space action)",
    )?;
    let m = search(pattern, text.as_deref().unwrap_or(""))?;
    let mut out = Map::new();
    match m.group(2).filter(|g| !g.is_empty()) {
        Some(process) => {
            out.insert("kind".into(), Value::from("suspending"));
            out.insert("process".into(), Value::from(process));
            out.insert("pid".into(), py_int_exact(m.group(3)?)?);
            out.insert(
                "why".into(),
                Value::from(strip(m.group(4).unwrap_or(""), None)),
            );
            out.insert("time".into(), stamp);
        }
        None => {
            out.insert("kind".into(), Value::from("no-paging-space"));
            out.insert("time".into(), stamp);
        }
    }
    Some(Value::Object(out))
}

/// One process row of `ps` (`parse_ps`), with the keys Linux's `read_ps` adds. `to_value` writes the Python
/// dict in its key order; a `None` field is a key the dict does not have.
#[derive(Debug, Clone, PartialEq)]
pub struct Proc {
    /// `pid`.
    pub pid: i64,
    /// `ppid`.
    pub ppid: i64,
    /// `rss_mb`: rss KiB / 1024.
    pub rss_mb: f64,
    /// `cpu`: %cpu.
    pub cpu: f64,
    /// `comm`.
    pub comm: String,
    /// `start_time` (Linux): `Some(None)` is a key holding None.
    pub start_time: Option<Option<String>>,
    /// `name_alias` (Linux, when the executable is known).
    pub name_alias: Option<String>,
    /// `alias_truncated` (Linux).
    pub alias_truncated: Option<bool>,
    /// `name_truncated` (Linux, when the executable is unknown and the name is 15+ characters).
    pub name_truncated: Option<bool>,
}

impl Proc {
    /// The Python dict.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("pid".into(), Value::from(self.pid));
        m.insert("ppid".into(), Value::from(self.ppid));
        m.insert("rss_mb".into(), num(self.rss_mb));
        m.insert("cpu".into(), num(self.cpu));
        m.insert("comm".into(), Value::from(self.comm.as_str()));
        if let Some(st) = &self.start_time {
            m.insert(
                "start_time".into(),
                st.as_deref().map_or(Value::Null, Value::from),
            );
        }
        if let Some(a) = &self.name_alias {
            m.insert("name_alias".into(), Value::from(a.as_str()));
        }
        if let Some(t) = self.alias_truncated {
            m.insert("alias_truncated".into(), Value::from(t));
        }
        if let Some(t) = self.name_truncated {
            m.insert("name_truncated".into(), Value::from(t));
        }
        Value::Object(m)
    }
}

/// Python `s.split(None, maxsplit)`: at most `maxsplit` splits; the last part keeps its inner and trailing space.
pub(crate) fn split_ws_max(s: &str, maxsplit: usize) -> Vec<&str> {
    let is_space = mm_base::py::is_space;
    let mut out = Vec::new();
    let mut rest = s.trim_start_matches(is_space);
    while !rest.is_empty() {
        if out.len() == maxsplit {
            out.push(rest);
            break;
        }
        match rest.find(is_space) {
            Some(i) => {
                out.push(rest.get(..i).unwrap_or(""));
                rest = rest.get(i..).unwrap_or("").trim_start_matches(is_space);
            }
            None => {
                out.push(rest);
                break;
            }
        }
    }
    out
}

/// `parse_ps`: `ps -axo pid=,ppid=,rss=,%cpu=,comm=` -> the rows. Records end only at line feeds (C-22).
/// A row with pid <= 0 stays, as in Python (`int("-2")` is valid); the signal paths refuse such a pid. `rss` is
/// exact at any size (`int(rss) / 1024`); `pid` and `ppid` are i64 fields, so a row with a pid beyond i64 is
/// dropped (PORT.md, Explicit exceptions 5).
pub fn parse_ps(text: &str) -> Vec<Proc> {
    let mut out = Vec::new();
    for line in split_lines(text) {
        let parts = split_ws_max(line, 4);
        let [pid, ppid, rss, cpu, comm] = parts.as_slice() else {
            continue;
        };
        let (Some(pid), Some(ppid), Some(rss), Some(cpu)) = (
            parse_int(pid),
            parse_int(ppid),
            py_int_f64(rss),
            py_float(cpu),
        ) else {
            continue;
        };
        out.push(Proc {
            pid,
            ppid,
            rss_mb: rss / 1024.0,
            cpu,
            comm: (*comm).to_string(),
            start_time: None,
            name_alias: None,
            alias_truncated: None,
            name_truncated: None,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fx(name: &str) -> String {
        std::fs::read_to_string(format!(
            "{}/../../../tests/fixtures/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    #[test]
    fn vm_stat_fixture() {
        let d = parse_vm_stat(&fx("vm_stat.txt"));
        assert!(
            d.get("page_size")
                .and_then(Value::as_i64)
                .is_some_and(|p| p > 0)
        );
        assert!(d.get("Pages occupied by compressor").is_some());
        assert_eq!(d.keys().next().map(String::as_str), Some("page_size"));
        let d = parse_vm_stat(
            "Mach page size of 16384 bytes)\n\"Pages free\":  12.\nbad line\nPages x: 5\n",
        );
        assert_eq!(
            Value::Object(d),
            json!({"page_size": 16384, "Pages free": 12, "Pages x": 5})
        );
    }

    #[test]
    fn small_parsers() {
        assert!(parse_memory_pressure(&fx("memory_pressure.txt")).is_some());
        assert_eq!(
            parse_memory_pressure("System-wide memory free percentage: 63%"),
            Some(63.0)
        );
        assert_eq!(
            parse_memory_pressure("System-wide memory free percentage: 1.2.3%"),
            None
        );
        assert_eq!(
            parse_swapusage("total = 2048.00M  used = 499.38M  free = 1548.62M"),
            Some((2048.0, 499.38))
        );
        assert_eq!(
            parse_swapusage("total = 1.00G  used = 512.00K"),
            Some((1024.0, 0.5))
        );
        assert_eq!(parse_swapusage("total = 1.00G"), None);
        assert!(parse_swapusage(&fx("swapusage.txt")).is_some());
        assert_eq!(parse_loadavg("{ 1.50 2.25 3.00 }"), Some((1.5, 2.25, 3.0)));
        assert_eq!(parse_loadavg("1.5 2"), None);
        assert!(parse_loadavg(&fx("loadavg.txt")).is_some());
        assert_eq!(
            parse_df_free_gb("Filesystem 1024-blocks Used Available\n/dev/x 100 50 1000000 5%\n\n"),
            Some(1.024)
        );
        assert_eq!(parse_df_free_gb("only one line"), None);
        assert_eq!(parse_df_free_gb("h\n/dev/x 1 2\n"), None);
        assert!(parse_df_free_gb(&fx("df.txt")).is_some());
        assert_eq!(parse_pmset(&fx("pmset-ac.txt")), Some(true));
        assert_eq!(parse_pmset("Now drawing from 'Battery Power'"), Some(false));
        assert_eq!(parse_pmset(""), None);
    }

    #[test]
    fn kernel_lines() {
        let nd = r#"{"timestamp": "2026-10-14 09:13:09.8+0300", "eventMessage": "memorystatus: suspending a [b] due to x [42] due to memory pressure "}"#;
        assert_eq!(
            parse_kernel_line(nd),
            Some(
                json!({"kind": "suspending", "process": "a [b] due to x", "pid": 42, "why": "memory pressure", "time": "2026-10-14 09:13:09.8+0300"})
            )
        );
        assert_eq!(
            parse_kernel_line(
                "2026-10-14 09:13:09.826133+0300 0x1 Default kernel: memorystatus: triggering no paging space action"
            ),
            Some(json!({"kind": "no-paging-space", "time": "2026-10-14 09:13:09.826133"}))
        );
        assert_eq!(parse_kernel_line(r#"{"eventMessage": 5}"#), None);
        assert_eq!(parse_kernel_line("5"), None);
        assert_eq!(parse_kernel_line("nothing here"), None);
        assert_eq!(
            parse_kernel_line(
                r#"{"timestamp": 7, "eventMessage": "memorystatus: triggering no paging space action"}"#
            ),
            Some(json!({"kind": "no-paging-space", "time": 7}))
        );
        for line in fx("kernel-sample.ndjson").lines() {
            let _ = parse_kernel_line(line);
        }
    }

    #[test]
    fn ps_rows() {
        let rows = parse_ps(
            "  1   0  2048  0.5 /sbin/launchd\n 22 1 1024 1.0 my  tool  \nbad\n3 1 x 0 y\n",
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].comm, "my  tool  ");
        assert_eq!(
            rows[0].to_value(),
            json!({"pid": 1, "ppid": 0, "rss_mb": 2.0, "cpu": 0.5, "comm": "/sbin/launchd"})
        );
        assert_eq!(
            parse_ps("1 0 1 0 a\rb\n").first().map(|p| p.comm.clone()),
            Some("a\rb".to_string())
        );
        assert_eq!(
            parse_ps("-2 1 1024 0.0 worker\n").first().map(|p| p.pid),
            Some(-2),
            "kept, as in Python"
        );
        assert_eq!(split_ws_max("  a b  c  ", 1), ["a", "b  c  "]);
        assert_eq!(split_ws_max("a", 4), ["a"]);
        assert!(split_ws_max("   ", 4).is_empty());
    }

    #[test]
    fn integers_beyond_i64_stay_exact() {
        let d = parse_vm_stat(
            "Mach Virtual Memory Statistics: (page size of 18446744073709551616 bytes)\n\
             Pages free: 9223372036854775808.\nPages big: 123456789012345678901234567890.\n",
        );
        assert_eq!(
            serde_json::to_string(&Value::Object(d)).unwrap(),
            r#"{"page_size":18446744073709551616,"Pages free":9223372036854775808,"Pages big":123456789012345678901234567890}"#
        );
        let ev = parse_kernel_line("memorystatus: suspending app [18446744073709551615] due to x")
            .unwrap();
        assert_eq!(ev["pid"].to_string(), "18446744073709551615");
        let rows = parse_ps("1 0 18446744073709551616 0.5 big\n9223372036854775808 0 1 0.0 huge\n");
        assert!(
            rows.iter().map(|p| p.pid).eq([1]),
            "a pid beyond i64 is a typed-field limit"
        );
        assert_eq!(
            rows.first().map(|p| p.rss_mb),
            Some(18446744073709551616.0 / 1024.0)
        );
        assert_eq!(
            parse_df_free_gb(
                "Filesystem 1K-blocks Used Available\n/dev/x 1 1 9223372036854775808 /\n"
            ),
            Some(9223372036854775808.0 * 1024.0 / 1e9)
        );
    }

    #[test]
    fn floats_and_ints_take_python_text() {
        let rows =
            parse_ps("1 0 1_024 1_0.0 init\n2 0 1024 1e1 b\n3 0 1024 .5 c\n4 0 1024 0x1 d\n");
        let got: Vec<(i64, f64, f64)> = rows.iter().map(|p| (p.pid, p.rss_mb, p.cpu)).collect();
        assert_eq!(got, [(1, 1.0, 10.0), (2, 1.0, 10.0), (3, 1.0, 0.5)]);
    }

    #[test]
    fn non_finite_numbers_are_invalid_text() {
        assert!(
            parse_ps("1 0 1024 nan init\n2 0 1024 inf b\n3 0 1024 0.5 c\n")
                .iter()
                .map(|p| p.pid)
                .eq([3])
        );
        let huge = "9".repeat(400);
        assert_eq!(
            parse_memory_pressure(&format!("System-wide memory free percentage: {huge}%")),
            None
        );
        assert_eq!(
            parse_swapusage(&format!("total = {huge}.0M  used = 1.00M")),
            None
        );
        assert_eq!(
            parse_loadavg(&format!("{{ 1.50 {huge}.0 3.00 4.00 }}")),
            None,
            "never shifted forward"
        );
        assert_eq!(
            parse_loadavg("{ 1.50 2.25 3.00 9.00 }"),
            Some((1.5, 2.25, 3.0))
        );
    }
}
