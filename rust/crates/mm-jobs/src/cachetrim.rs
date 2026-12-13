// SPDX-License-Identifier: Apache-2.0
//! `bin/cachetrim.py`: the guarded build cache trim. It runs ONLY inside an exclusive queue call that the supervisor
//! takes, so no queued build is live. Usage: `--cache C --age MIN --wait S --log DELETES_LOG --live JSON
//! [--marker-file F --marker-text T] [--dry] [--machine M]`.
//!
//! It refuses (exit 3, deletes nothing) while any live tool runs by NAME for longer than --wait seconds, and checks
//! again after the find. Only `<2 hex>/*` files unused for --age minutes go. One line in the deletes log: count and
//! bytes. Exit 0 trimmed (or nothing to trim), 2 not the expected cache (or a usage error, as argparse), 3 refused,
//! 1 an error the Python would end with a traceback.

use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use mm_base::fs::{self as bfs, LOG_MAX_BYTES};
use mm_base::{SCHEMA_VERSION, profile, py, pyjson, time};
use serde_json::{Map, Value};

use crate::delete::{delete_entries, has_marker, live_list, old_cache_entries};
use crate::error::JobError;
use crate::outside::Outside;
use crate::recover::py_float;

/// The parsed options (argparse defaults).
#[derive(Debug, Clone, PartialEq)]
pub struct TrimArgs {
    pub cache: String,
    pub age: f64,
    pub wait: f64,
    pub poll: f64,
    pub log: String,
    pub live: String,
    pub marker_file: Option<String>,
    pub marker_text: String,
    pub dry: bool,
    pub machine: Option<String>,
}

const OPTS: [&str; 10] = [
    "--cache",
    "--age",
    "--wait",
    "--poll",
    "--log",
    "--live",
    "--marker-file",
    "--marker-text",
    "--dry",
    "--machine",
];

/// The usage line argparse prints.
pub const USAGE: &str = "usage: cachetrim [-h] --cache CACHE [--age AGE] [--wait WAIT] [--poll POLL] --log LOG \
[--live LIVE] [--marker-file MARKER_FILE] [--marker-text MARKER_TEXT] [--dry] [--machine MACHINE]";

fn looks_negative(s: &str) -> bool {
    // argparse: '^-\d+$|^-\d*\.\d+$' is a negative number, a value, not an option
    let Some(b) = s.strip_prefix('-') else {
        return false;
    };
    let digits = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit());
    digits(b)
        || b.split_once('.')
            .is_some_and(|(i, f)| (i.is_empty() || digits(i)) && digits(f))
}

/// argparse for these options: `--opt value`, `--opt=value`, a unique prefix of an option, the last one wins.
/// Err(the error text after `cachetrim: error: `), or Ok(None) for `-h`/`--help`.
pub fn parse_args(argv: &[String]) -> Result<Option<TrimArgs>, String> {
    let mut vals: Map<String, Value> = Map::new();
    let mut i = 0usize;
    let mut extra: Vec<String> = Vec::new();
    while let Some(a) = argv.get(i) {
        i = i.saturating_add(1);
        if a == "-h" || a == "--help" {
            return Ok(None);
        }
        if a == "--" {
            extra.extend(argv.iter().skip(i).cloned());
            break;
        }
        if !a.starts_with('-') || a == "-" || looks_negative(a) {
            extra.push(a.clone());
            continue;
        }
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n.to_string(), Some(v.to_string())),
            _ => (a.clone(), None),
        };
        let opt = if OPTS.contains(&name.as_str()) {
            name.clone()
        } else {
            let hits: Vec<&str> = OPTS
                .iter()
                .copied()
                .filter(|o| name.len() > 2 && o.starts_with(&name))
                .collect();
            match hits.as_slice() {
                [one] => (*one).to_string(),
                [] => {
                    extra.push(a.clone());
                    continue;
                }
                many => {
                    return Err(format!(
                        "ambiguous option: {name} could match {}",
                        many.join(", ")
                    ));
                }
            }
        };
        if opt == "--dry" {
            if inline.is_some() {
                return Err("argument --dry: ignored explicit argument".into());
            }
            vals.insert(opt, Value::Bool(true));
            continue;
        }
        let v = match inline {
            Some(v) => v,
            None => match argv.get(i) {
                Some(n) if !n.starts_with('-') || looks_negative(n) => {
                    i = i.saturating_add(1);
                    n.clone()
                }
                _ => return Err(format!("argument {opt}: expected one argument")),
            },
        };
        vals.insert(opt, Value::String(v));
    }
    let mut missing = Vec::new();
    for req in ["--cache", "--log"] {
        if !vals.contains_key(req) {
            missing.push(req);
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "the following arguments are required: {}",
            missing.join(", ")
        ));
    }
    if !extra.is_empty() {
        return Err(format!("unrecognized arguments: {}", extra.join(" ")));
    }
    let text = |k: &str| vals.get(k).and_then(Value::as_str).map(str::to_string);
    let float = |k: &str, d: f64| -> Result<f64, String> {
        match text(k) {
            None => Ok(d),
            Some(t) => py_float(&t)
                .ok_or_else(|| format!("argument {k}: invalid float value: {}", py::repr_str(&t))),
        }
    };
    // the poll interval is a sleep: a non-finite or non-positive one is an argument error before the loop (R4 B6:
    // `--poll inf` was a Duration panic; Python's time.sleep raises for a negative or nan one, and 0 spins)
    let (age, wait, poll) = (
        float("--age", 360.0)?,
        float("--wait", 60.0)?,
        float("--poll", 5.0)?,
    );
    if !(poll.is_finite() && poll > 0.0) {
        return Err(format!(
            "argument --poll: invalid interval: {} (a finite number of seconds above 0)",
            py::repr_str(&text("--poll").unwrap_or_default())
        ));
    }
    Ok(Some(TrimArgs {
        cache: text("--cache").unwrap_or_default(),
        age,
        wait,
        poll,
        log: text("--log").unwrap_or_default(),
        live: text("--live").unwrap_or_else(|| "{}".into()),
        marker_file: text("--marker-file"),
        marker_text: text("--marker-text").unwrap_or_default(),
        dry: vals.contains_key("--dry"),
        machine: text("--machine"),
    }))
}

/// The trim's seams: output, sleep, the clock of the age limit.
pub struct TrimIo<'a> {
    pub stdout: &'a mut dyn Write,
    pub stderr: &'a mut dyn Write,
    pub sleep: &'a mut dyn FnMut(f64),
    /// `time.time()` for the age limit.
    pub now: &'a mut dyn FnMut() -> f64,
}

impl std::fmt::Debug for TrimIo<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrimIo").finish_non_exhaustive()
    }
}

fn log(path: &str, machine: Option<&str>, line: &str) -> Result<(), JobError> {
    let mid = match machine {
        Some(m) if !m.is_empty() => m.to_string(),
        _ => profile::machine_id(None),
    };
    let full = format!(
        "{} {line} machine={mid} v={SCHEMA_VERSION}",
        time::now_local(None)
    );
    bfs::append_line(Path::new(path), &full, LOG_MAX_BYTES)
        .map_err(|e| JobError::os(&e, Some(path)))
}

/// `bin/cachetrim.py`'s entry point on the real machine, run as `mm __cachetrim ARGS` (COMMON.md DECISIONS 1):
/// the real outside, stdout/stderr, sleep and clock. `args` holds the arguments without the program name.
pub fn cachetrim_main(args: &[String]) -> i32 {
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    let mut sleep =
        |s: f64| std::thread::sleep(Duration::try_from_secs_f64(s).unwrap_or(Duration::ZERO));
    let mut now = time::now;
    let mut io = TrimIo {
        stdout: &mut stdout,
        stderr: &mut stderr,
        sleep: &mut sleep,
        now: &mut now,
    };
    main(args, &crate::outside::SYSTEM, &mut io)
}

/// `cachetrim.main(argv)`: the exit code.
pub fn main(argv: &[String], out: &dyn Outside, io: &mut TrimIo<'_>) -> i32 {
    let a = match parse_args(argv) {
        Ok(Some(a)) => a,
        Ok(None) => {
            let _ = writeln!(io.stdout, "{USAGE}");
            return 0;
        }
        Err(e) => {
            let _ = writeln!(io.stderr, "{USAGE}\ncachetrim: error: {e}");
            return 2;
        }
    };
    match trim(&a, out, io) {
        Ok(rc) => rc,
        Err(e) => {
            let _ = writeln!(io.stderr, "{e}");
            1
        }
    }
}

fn trim(a: &TrimArgs, out: &dyn Outside, io: &mut TrimIo<'_>) -> Result<i32, JobError> {
    let spec = pyjson::loads(&a.live)?;
    let m = a.machine.as_deref();
    let cache = bfs::log_path(&a.cache);
    if !has_marker(out, &a.cache, a.marker_file.as_deref(), &a.marker_text) {
        writeln!(
            io.stdout,
            "E_NOT_CACHE not the expected cache: {cache}; fix: check profile trim.cache and its marker"
        )?;
        log(
            &a.log,
            m,
            &format!("KEEP rule=trim path={cache} guard=not the expected cache (marker missing)"),
        )?;
        return Ok(2);
    }
    let spec: Map<String, Value> = match spec {
        Value::Object(o) => o,
        _ => {
            return Err(JobError::new(
                "AttributeError",
                "the --live spec is not a JSON object",
            ));
        }
    };
    // a malformed list (`{"names":7}`) stops the trim here, before any live check or delete (R4 B1)
    crate::outside::live_spec(&spec)?;
    let live = |out: &dyn Outside| live_list(out, out.read_ps(), &spec);
    let wait = Duration::try_from_secs_f64(a.wait.max(0.0)).unwrap_or(Duration::MAX);
    let deadline = Instant::now().checked_add(wait);
    loop {
        let lv = live(out)?;
        if lv.is_empty() {
            break;
        }
        if deadline.is_none_or(|d| Instant::now() >= d) {
            let five = lv.iter().take(5).cloned().collect::<Vec<_>>().join(",");
            writeln!(
                io.stdout,
                "refused live_tools={five} after_s={}",
                py::fmt_g(a.wait)
            )?;
            log(
                &a.log,
                m,
                &format!(
                    "KEEP rule=trim path={cache} guard=live_tools={five} after {}s",
                    py::fmt_g(a.wait)
                ),
            )?;
            return Ok(3);
        }
        (io.sleep)(a.poll);
    }
    let now = (io.now)();
    let (files, nbytes) = old_cache_entries(&a.cache, a.age, now, "[0-9a-f]{2}", None)?;
    let lv = live(out)?;
    if !lv.is_empty() {
        let five = lv.iter().take(5).cloned().collect::<Vec<_>>().join(",");
        writeln!(io.stdout, "refused live_tools_after_find={five}")?;
        log(
            &a.log,
            m,
            &format!("KEEP rule=trim path={cache} guard=live_tools after the find={five}"),
        )?;
        return Ok(3);
    }
    let age = py::fmt_g(a.age);
    if a.dry {
        log(
            &a.log,
            m,
            &format!(
                "WOULD-DELETE rule=trim path={cache} bytes={nbytes} guard=pass: live_tools=none entries={} age>{age}min",
                files.len()
            ),
        )?;
        writeln!(
            io.stdout,
            "would_trim entries={} bytes={nbytes}",
            files.len()
        )?;
        return Ok(0);
    }
    let (n, b) = delete_entries(&files, None);
    log(
        &a.log,
        m,
        &format!(
            "DELETE rule=trim path={cache} bytes={b} guard=pass: live_tools=none before and after the find entries={n} age>{age}min"
        ),
    )?;
    writeln!(io.stdout, "trimmed entries={n} bytes={b}")?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn args() {
        let a = parse_args(&v(&[
            "--cache", "/c", "--log=/l", "--ag", "10", "--dry", "--wait", "-1",
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(
            (a.cache.as_str(), a.log.as_str(), a.age, a.wait, a.dry),
            ("/c", "/l", 10.0, -1.0, true)
        );
        assert_eq!(a.live, "{}");
        assert_eq!(
            parse_args(&v(&["--cache", "/c"])).unwrap_err(),
            "the following arguments are required: --log"
        );
        assert!(
            parse_args(&v(&["--cache", "/c", "--log", "/l", "--age", "x"]))
                .unwrap_err()
                .contains("invalid float value: 'x'")
        );
        assert!(
            parse_args(&v(&["--cache", "/c", "--log", "/l", "--ma", "m"]))
                .unwrap_err()
                .contains("ambiguous")
        );
        assert!(
            parse_args(&v(&["--cache", "/c", "--log", "/l", "stray"]))
                .unwrap_err()
                .contains("unrecognized")
        );
        assert!(
            parse_args(&v(&["--cache"]))
                .unwrap_err()
                .contains("expected one argument")
        );
        assert_eq!(parse_args(&v(&["-h"])).unwrap(), None);
        // R4 B6: a poll interval that cannot be a sleep is an argument error, never a panic in the loop
        for bad in ["inf", "nan", "-Infinity", "0", "-1", "1e400"] {
            let opt = format!("--poll={bad}");
            let e = parse_args(&v(&["--cache", "/c", "--log", "/l", &opt])).unwrap_err();
            assert!(
                e.starts_with("argument --poll: invalid interval"),
                "{bad}: {e}"
            );
        }
        assert_eq!(
            parse_args(&v(&["--cache", "/c", "--log", "/l", "--poll", "0.5"]))
                .unwrap()
                .unwrap()
                .poll,
            0.5
        );
    }
}
