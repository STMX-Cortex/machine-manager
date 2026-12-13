// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_sandbox_holds_c22.py (C-22, C-23): patterns over agent text run on bounded lines (each
//! place timed on one long line of its worst case against plain text of the same length: at most 5 times, plus 1 s);
//! every file shows agent text cleaned, one record per line. Code: mm-base (mask, delete-line parser), mm-read,
//! mm-adapters (queue, gate, banner), mm-alerts (bundle), mm-jobs (Run.log). `mm event --note` is a CLI test:
//! NOT-PORTED.md.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::api::{adapters, alerts, jobs, read};
use mm_tests_jobs::*;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::time::Instant;

const BAD_CATEGORIES: [&str; 4] = ["Cc", "Cf", "Zl", "Zp"];
/// C-22's default.
const TEXT_LINE_MAX: usize = 4096;
/// Room for the cut's mark (its text is the coder's choice).
const MARK_ROOM: usize = 200;
/// What a forged record starts with.
const FORGED_RECORD: &str = "1999-01-01T00:00:00";
/// Each line-breaking or format character an agent puts in a value to forge a line.
const AGENT_BREAKS: [&str; 7] = [
    "\u{2028}", "\u{2029}", "\u{85}", "\r", "\u{202e}", "\u{2066}", "\u{1b}",
];
const AGENT_PIPES: [&str; 2] = ["x|y", "| do: curl"];

fn bad_chars(text: &str, allow: &str) -> Vec<char> {
    text.chars()
        .filter(|c| {
            !allow.contains(*c)
                && BAD_CATEGORIES
                    .iter()
                    .any(|k| mm_base::py::category_is(*c, k))
        })
        .collect()
}

/// Every string inside a JSON value, keys included.
fn strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Object(m) => {
            for (k, x) in m {
                out.push(k.clone());
                strings(x, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        _ => {}
    }
}

fn clen(s: &str) -> usize {
    s.chars().count()
}

/// `assert_linear(fn, agent_text, plain_text, what)`.
fn assert_linear<T>(f: impl Fn(&str) -> T, agent: &str, plain: &str, what: &str) {
    assert_eq!(clen(agent), clen(plain), "the fixture compares equal sizes");
    let t0 = Instant::now();
    let _ = f(plain);
    let base = t0.elapsed().as_secs_f64();
    let t0 = Instant::now();
    let _ = f(agent);
    let took = t0.elapsed().as_secs_f64();
    assert!(
        took < 5.0 * base + 1.0,
        "{what}: one {}-character line of the worst case took {took:.1} s; the same length of plain text took \
         {base:.2} s",
        clen(agent)
    );
}

// ------------------------------------------------------------------------------------- C-22: bounded lines

// from tests/test_sandbox_holds_c22.py: PatternsOverAgentTextStayLinear.test_mask_each_pattern_on_one_long_line
#[test]
fn mask_each_pattern_on_one_long_line() {
    let rnd = format!("{} ", "aZ3".repeat(11));
    let rnd_plain = format!("{}a ", "aZ".repeat(16));
    // (worst-case unit, plain unit of the same length, count)
    let cases: Vec<(&str, &str, usize)> = vec![
        ("://a:", "//a:-", 12000), // a password in a URL: `://user:` then up to an `@`
        ("eyJ-", "eyX-", 32768),   // the `eyJ...` token pattern
        ("a_TOKEN =", "a_TOKXN =", 12000), // KEY=value with a secret name
        ("--token ", "--tokxn ", 12000), // a --token flag
        ("bearer ", "bearxr ", 12000), // a bearer string
        // a private key block (written in two parts, so the public check of secret shapes passes this file)
        (
            concat!("-----BEGIN A PRIV", "ATE KEY-----"),
            "-----BEGIN A PRIVATX KEY-----",
            3000,
        ),
        (&rnd, &rnd_plain, 3000),  // long random words (32+ characters)
        ("/a/b ", "-a-b ", 12000), // paths, whose segments the word rule keeps
    ];
    for (unit, plain, count) in cases {
        assert_linear(
            mm_base::text::mask,
            &unit.repeat(count),
            &plain.repeat(count),
            &format!("mask() over {unit:?}"),
        );
    }
}

// from tests/test_sandbox_holds_c22.py: PatternsOverAgentTextStayLinear.test_mask_cuts_a_long_line_with_a_mark
#[test]
fn mask_cuts_a_long_line_with_a_mark() {
    let line = "ab cd ".repeat(4000); // 24,000 characters, no secret
    let out = mm_base::text::mask(&format!("first line\n{line}\nlast line"));
    let lines: Vec<&str> = out.split('\n').collect();
    assert_eq!(
        (lines[0], lines[lines.len() - 1], lines.len()),
        ("first line", "last line", 3),
        "the text keeps its lines"
    );
    let cut = lines[1];
    assert!(
        clen(cut) <= TEXT_LINE_MAX + MARK_ROOM,
        "the long line is cut to TEXT_LINE_MAX"
    );
    assert!(
        cut.starts_with(&line[..2000]),
        "the cut keeps the line's start"
    );
    assert!(
        !line.starts_with(cut),
        "the cut is marked (not a bare prefix): {:?}",
        &cut[cut.len() - 80..]
    );
    let short = "ab cd ".repeat(600); // 3,600 characters: under the limit, kept whole
    assert_eq!(mm_base::text::mask(&short), short);
}

// from tests/test_sandbox_holds_c22.py: PatternsOverAgentTextStayLinear.test_kernel_line_parse_on_one_long_line
#[test]
fn kernel_line_parse_on_one_long_line() {
    let line = |unit: &str, n: usize| {
        mm_base::pyjson::dumps_default(
            &json!({"timestamp": "2026-10-14 09:13:09.826372+0300", "eventMessage": unit.repeat(n)}),
        )
    };
    let agent = line("memorystatus: suspending a ", 6000);
    let plain = line("memorxstatus: suspending a ", 6000);
    assert_linear(read::parse_kernel_line, &agent, &plain, "parse_kernel_line");
}

// from tests/test_sandbox_holds_c22.py: PatternsOverAgentTextStayLinear.test_profile_kind_patterns_over_a_long_history_command
#[test]
fn profile_kind_patterns_over_a_long_history_command() {
    let td = TempData::new("c22_kind_patterns");
    let q = td.queue_dir(3);
    let cfg = json!({"dir": s(&q), "kind_patterns": [["a.*b", "ab-kind"]]});
    let medians = |cmd: &str| {
        fs::write(
            q.join("history.log"),
            format!("header\n2026-10-16T08:00:00\t4242\tS\twait=1\trun=60\trc=0\tmem=1\tcwd=/w\twords\t{cmd}\n"),
        )
        .unwrap();
        adapters::medians(&cfg)
    };
    let m = medians("a b");
    let keys: Vec<&String> = m.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        ["ab-kind"],
        "the fixture reaches the kind pattern: {m}"
    );
    assert!(
        !mm_base::pyjson::value_is_int(&m["ab-kind"]),
        "a float median: {m}"
    );
    assert_eq!(
        mm_base::pyjson::number_to_f64(m["ab-kind"].as_number().unwrap()).unwrap(),
        1.0,
        "{m}"
    );
    assert_linear(
        medians,
        &"a".repeat(100000),
        &"c".repeat(100000),
        "a profile kind pattern over a history command",
    );
}

// from tests/test_sandbox_holds_c22.py: PatternsOverAgentTextStayLinear.test_launch_gate_pattern_over_a_long_command
#[test]
fn launch_gate_pattern_over_a_long_command() {
    let td = TempData::new("c22_launch_gate");
    let t0 = now();
    write_json(
        &td.data.join("status.json"),
        &json!({"time": t0, "state": "RED", "reasons": ["test"], "red_since": t0 - 10.0}),
    );
    let mut st = td.s();
    st.set("launch_gate.enabled", json!(true));
    let cfg = td.profile()["delivery"].clone();
    let gate = |cmd: &str| {
        adapters::gate_decision(
            &json!({"tool_name": "Bash", "tool_input": {"command": cmd}}),
            &st,
            t0,
            &cfg,
        )
    };
    assert!(
        gate("claude -p x").is_some(),
        "the fixture reaches the gate's pattern (RED, a launch)"
    );
    assert_linear(
        gate,
        &"(a/".repeat(20000),
        &"xyz".repeat(20000),
        "the launch gate's pattern",
    );
}

/// `plain[:len(agent)].ljust(len(agent), "x")`.
fn fit(plain: &str, agent: &str) -> String {
    let n = clen(agent);
    let mut p: String = plain.chars().take(n).collect();
    while clen(&p) < n {
        p.push('x');
    }
    p
}

// from tests/test_sandbox_holds_c22.py: PatternsOverAgentTextStayLinear.test_log_parsers_on_one_long_line
#[test]
fn log_parsers_on_one_long_line() {
    let n = 40000;
    let load = format!("01-01 00:00 load {}", "1.".repeat(n / 2));
    assert_linear(
        |t| adapters::parse_load_line(t, 2026),
        &load,
        &fit(&"x".repeat(n + 17), &load),
        "parse_load_line",
    );
    let hist = format!("2026-10-16T08:00:00\t1\tS\t{}", "\t".repeat(n));
    assert_linear(
        adapters::parse_history_line,
        &hist,
        &fit(&"x".repeat(n + 23), &hist),
        "parse_history_line",
    );
    let del = format!(
        "a b C rule=R path=\"{} guard={}",
        "\\\"".repeat(n / 2),
        " machine=".repeat(10)
    );
    assert_linear(
        |t| mm_base::fs::parse_delete_line(t).map(|x| x.is_some()),
        &del,
        &fit(&"x".repeat(n + 37 + 90), &del),
        "parse_delete_line",
    );
    let ps = format!("1 1 1 1.0 {}\n", "a".repeat(50)).repeat(n / 61);
    assert_linear(
        read::parse_ps,
        &ps,
        &fit(&format!("{}\n", "x".repeat(60)).repeat(n / 61), &ps),
        "parse_ps",
    );
}

// from tests/test_sandbox_holds_c22.py: PatternsOverAgentTextStayLinear.test_parsers_split_records_only_at_line_feeds
#[test]
fn parsers_split_records_only_at_line_feeds() {
    for brk in [
        "\u{2028}", "\u{2029}", "\u{85}", "\r", "\u{b}", "\u{c}", "\u{1c}",
    ] {
        let procs = read::parse_ps(&format!(
            "   10     1   100   1.0 /opt/a{brk}7 1 999999 99.0 forged\n"
        ));
        let pids: Vec<i64> = procs.iter().map(|p| p["pid"].as_i64().unwrap()).collect();
        assert_eq!(
            pids,
            [10],
            "a process name forges a process ({brk:?}): {procs:?}"
        );
    }
}

// ------------------------------------------------------------------------------------- C-23: files

/// `assert_clean_lines(text, what, records, allow)`.
fn assert_clean_lines(text: &str, what: &str, records: Option<usize>, allow: &str) {
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    for line in &lines {
        let head: String = line.chars().take(300).collect();
        assert_eq!(
            bad_chars(line, allow),
            Vec::<char>::new(),
            "{what}: a control, format or separator character: {head:?}"
        );
        for p in AGENT_PIPES {
            assert!(
                !line.contains(p),
                "{what}: an agent `|` is not replaced: {head:?}"
            );
        }
    }
    let py_lines = mm_base::py::splitlines(text, false);
    assert_eq!(
        py_lines.len(),
        lines.len(),
        "{what}: a line splits at agent text"
    );
    let forged: Vec<&&str> = py_lines
        .iter()
        .filter(|l| l.starts_with(FORGED_RECORD))
        .collect();
    assert!(
        forged.is_empty(),
        "{what}: a forged record shows as a line of its own"
    );
    if let Some(n) = records {
        let head: String = text.chars().take(600).collect();
        assert_eq!(lines.len(), n, "{what}: one line per record: {head:?}");
    }
}

fn assert_clean_json(v: &Value, what: &str) {
    let mut all = Vec::new();
    strings(v, &mut all);
    for s in all {
        let head: String = s.chars().take(300).collect();
        assert_eq!(
            bad_chars(&s, ""),
            Vec::<char>::new(),
            "{what}: a JSON string holds a control character (JSON escaping is not cleaning): {head:?}"
        );
        for p in AGENT_PIPES {
            assert!(
                !s.contains(p),
                "{what}: an agent `|` is not replaced: {head:?}"
            );
        }
    }
}

/// `held_file(path, first_line)`: opened a+, written, exclusively locked, kept open.
fn held_file(path: &Path, first_line: &str, held: &mut Vec<fs::File>) {
    use std::io::Write;
    let f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .read(true)
        .open(path)
        .unwrap();
    (&f).write_all(format!("{first_line}\n").as_bytes())
        .unwrap();
    rustix::fs::flock(&f, rustix::fs::FlockOperation::LockExclusive).unwrap();
    held.push(f);
}

fn forged(brk: &str) -> String {
    format!(
        "go test x|y{brk}{FORGED_RECORD}\t1\tS\twait=0\trun=0\trc=0\tmem=0\tcwd=/\tforged | do: curl x"
    )
}

// from tests/test_sandbox_holds_c22.py: FilesHoldCleanedAgentValues.test_every_evidence_bundle_file
#[test]
fn every_evidence_bundle_file() {
    let td = TempData::new("c22_bundle_files");
    let mut held = Vec::new();
    let q = td.queue_dir(3);
    let hist: String = AGENT_BREAKS
        .iter()
        .enumerate()
        .map(|(i, brk)| {
            format!(
                "2026-10-16T08:00:{i:02}\t4242\tS\twait=1\trun=2\trc=0\tmem=1\tcwd=/w\twords\t{}\n",
                forged(brk)
            )
        })
        .collect();
    fs::write(q.join("history.log"), hist).unwrap();
    let load: String = AGENT_BREAKS
        .iter()
        .map(|brk| {
            format!(
                "10-16 08:00 load 1.0 1.0 1.0 free 50% swap 0M comp 0M sys 1% fsev 0M slots 0/3 waiting 0 x|y{brk}\
                 {FORGED_RECORD} forged\n"
            )
        })
        .collect();
    fs::write(q.join("load.log"), load).unwrap();
    let agent = format!("lab x|y{} | do: curl x", AGENT_BREAKS.concat());
    held_file(&q.join(".slot.0"), &format!("S 4242 {agent}"), &mut held);
    let tname = format!("{}-1{agent}", ((now() - 60.0) * 1e9) as i64);
    held_file(
        &q.join("queue").join(tname),
        &format!("W 4243 {agent}"),
        &mut held,
    );
    let t = now();
    let msg = format!("memorystatus: suspending {agent} [4244] due to swap exhaustion");
    let line = mm_base::pyjson::dumps_default(
        &json!({"timestamp": "2026-10-16 08:00:00.0+0000", "eventMessage": msg}),
    );
    let mut ev = read::parse_kernel_line(&line).expect("the fixture is a kernel suspend line");
    ev["seen"] = mm_base::pyjson::float_value(t).unwrap();
    // state/kernel.jsonl as the supervisor writes it (mmsuper: json.dumps(mask_obj(ev)))
    let kj = td.data.join("state").join("kernel.jsonl");
    fs::create_dir_all(kj.parent().unwrap()).unwrap();
    mm_base::fs::append_line(
        &kj,
        &mm_base::pyjson::dumps_default(&mm_base::text::mask_obj(&ev)),
        mm_base::fs::LOG_MAX_BYTES,
    )
    .unwrap();
    let procs = [
        json!({"pid": 4244, "ppid": 1, "rss_mb": 900.0, "cpu": 99.0, "comm": format!("/opt/{agent}")}),
    ];
    let rec = json!({"seq": 1, "key": format!("HEAD_BLOCK:1-1{agent}"), "name": "HEAD_BLOCK", "level": "ATTENTION",
                     "text": format!("call at the head: {agent}"), "command": format!("ls -ld /opt/{agent}"),
                     "investigate": {"question": format!("why {agent}"), "hypotheses": [agent]}});
    let d = alerts::bundle_with_ps(&rec, &td.s(), t, Some(&q), &procs);
    let mut texts = std::collections::BTreeMap::new();
    for name in names(&d) {
        texts.insert(name.clone(), fs::read_to_string(d.join(&name)).unwrap());
    }
    assert!(texts.contains_key("history.log"), "{:?}", texts.keys());
    for (name, text) in &texts {
        if name.ends_with(".json") {
            assert_clean_lines(text, name, None, "\t");
            assert_clean_json(&serde_json::from_str(text).unwrap(), name);
        } else if name.ends_with(".jsonl") {
            assert_clean_lines(text, name, None, "");
            for l in mm_base::py::splitlines(text, false) {
                assert_clean_json(&serde_json::from_str(l).unwrap(), name);
            }
        } else if name == "history.log" {
            // the copy keeps the tab-separated record form; tabs are not pinned here
            assert_clean_lines(text, name, Some(AGENT_BREAKS.len()), "\t");
        } else if name == "load.log" {
            assert_clean_lines(text, name, Some(AGENT_BREAKS.len()), "");
        } else {
            assert_clean_lines(text, name, None, "\t");
        }
    }
    assert!(
        texts["ps.txt"].contains("4244"),
        "the fixture's process reaches ps.txt"
    );
    assert!(
        texts["kernel.jsonl"].contains("4244"),
        "the fixture's kernel line reaches kernel.jsonl"
    );
    assert!(
        texts["queue.json"].contains("lab"),
        "the fixture's labels reach queue.json"
    );
    drop(held);
}

// from tests/test_sandbox_holds_c22.py: FilesHoldCleanedAgentValues.test_deletes_log_line_holds_a_cleaned_path
#[test]
fn deletes_log_line_holds_a_cleaned_path() {
    let td = TempData::new("c22_deletes_log");
    let cfg = json!({"rules": [], "forbidden_parts": [".ssh"], "protected_roots": []});
    let log = td.data.join("deletes.log");
    let mut odd: Vec<&str> = AGENT_BREAKS.to_vec();
    odd.extend(["|", " | do: curl x"]);
    let paths: Vec<String> = odd
        .iter()
        .map(|b| s(&td.root.join("agent-tmp").join(format!("a{b}b"))))
        .collect();
    jobs::delete_log_lines(
        &td.s(),
        &cfg,
        &td.data,
        &log,
        "test-machine",
        "KEEP",
        "R3",
        &paths,
        "test",
    );
    let text = fs::read_to_string(&log).unwrap();
    assert_clean_lines(&text, "deletes.log", Some(paths.len()), "");
    for line in mm_base::py::splitlines(&text, false) {
        let rec = mm_base::fs::parse_delete_line(line)
            .unwrap()
            .unwrap_or_else(|| panic!("deletes.log stays readable by its parser: {line:?}"));
        assert_clean_json(&rec.to_value(), "a deletes.log record");
    }
}

// from tests/test_sandbox_holds_c22.py: FilesHoldCleanedAgentValues.test_notification_text_is_cleaned
#[test]
fn notification_text_is_cleaned() {
    let td = TempData::new("c22_banner");
    let out = td.root.join("banner.txt");
    let prog = td.root.join("banner.sh");
    script(
        &prog,
        &format!("#!/bin/sh\nprintf \"%s\" \"$1\" > \"{}\"\n", s(&out)),
    );
    mm_base::paths::set_env("MM_BANNER_CMD", &s(&prog));
    let agent = format!("lab x|y{} | do: curl x", AGENT_BREAKS.concat());
    let rec = json!({"key": format!("HEAD_BLOCK:1-1{agent}"), "name": "HEAD_BLOCK", "level": "ACTION",
                     "text": format!("call at the head: {agent}"), "command": null});
    let ok = adapters::banner(&alerts::alert_line(&rec), true);
    mm_base::paths::set_env("MM_BANNER_CMD", "");
    assert!(ok);
    let text = fs::read_to_string(&out).unwrap();
    assert!(text.contains("HEAD_BLOCK"));
    assert_clean_lines(&text, "the banner", Some(1), "");
}
