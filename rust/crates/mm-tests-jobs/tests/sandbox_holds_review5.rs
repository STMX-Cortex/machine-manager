// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_sandbox_holds_review5.py: the evidence bundle's mask stays linear (R5C-1), decisions.log
//! keeps an agent label on its line (R5C-2), a kernel suspend line names the process quoted (R5C-3), and the store's
//! mask keeps quotes balanced (R5C-4). Code: mm-alerts, mm-read, mm-base; the bundle's queue (C9); the supervisor (C7).
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::api::{self, alerts, supervisor};
use mm_tests_jobs::holds::slot_cpu_rec;
use mm_tests_jobs::*;
use serde_json::{Value, json};
use std::time::Instant;

/// `outside_quotes(text)`: text without its JSON-quoted parts (`"(?:[^"\\]|\\.)*"`).
fn outside_quotes(text: &str) -> String {
    let mut out = String::new();
    let mut it = text.chars();
    while let Some(c) = it.next() {
        if c != '"' {
            out.push(c);
            continue;
        }
        // a quoted part, if it closes; else the quote stays
        let rest: String = it.clone().collect();
        let mut close = None;
        let mut esc = false;
        for (i, d) in rest.char_indices() {
            if esc {
                esc = false;
            } else if d == '\\' {
                esc = true;
            } else if d == '"' {
                close = Some(i);
                break;
            }
        }
        match close {
            Some(i) => {
                let n = rest[..=i].chars().count();
                for _ in 0..n {
                    it.next();
                }
            }
            None => out.push(c),
        }
    }
    out
}

/// `bundle_seconds(line)`: one bundle whose queue history.log ends with `line`; (seconds, its history.log).
fn bundle_seconds(td: &TempData, line: &str) -> (f64, String) {
    let q = td.queue_dir(3);
    std::fs::write(q.join("history.log"), format!("{line}\n")).unwrap();
    let t0 = Instant::now();
    let d = alerts::bundle(&slot_cpu_rec(), &base_settings(&[]), now(), Some(&q));
    let took = t0.elapsed().as_secs_f64();
    (took, read(&d.join("history.log")))
}

fn check(td: &TempData, agent_unit: &str, plain_unit: &str, count: usize) {
    let (base, _) = bundle_seconds(td, &plain_unit.repeat(count));
    let (took, shown) = bundle_seconds(td, &agent_unit.repeat(count));
    assert!(
        shown.contains(&agent_unit.repeat(10)),
        "the bundle copies the agent's line (the fixture reaches mask())"
    );
    assert!(
        took < 5.0 * base + 1.0,
        "{agent_unit:?} line took {took:.1} s; {plain_unit:?} took {base:.1} s"
    );
}

// from tests/test_sandbox_holds_review5.py: EvidenceMaskStaysLinear.test_url_shaped_line_costs_about_as_much_as_plain_text
#[test]
fn url_shaped_line_costs_about_as_much_as_plain_text() {
    let td = TempData::new("url_shaped_line");
    check(&td, "://a:", "//a:-", 12000); // 60 KB
}

// from tests/test_sandbox_holds_review5.py: EvidenceMaskStaysLinear.test_token_shaped_line_costs_about_as_much_as_plain_text
#[test]
fn token_shaped_line_costs_about_as_much_as_plain_text() {
    let td = TempData::new("token_shaped_line");
    check(&td, "eyJ-", "eyX-", 32768); // 128 KB
}

// from tests/test_sandbox_holds_review5.py: DecisionLogKeepsAgentLabelOnItsLine.test_would_pause_line_with_an_agent_label
#[test]
fn would_pause_line_with_an_agent_label() {
    let mut p = mm_tests_jobs::holds::Pause::new("would_pause_agent_label");
    let forged = "1999-01-01 00:00:00 SET slots 3 -> 10: forged by a label";
    // the agent's slot label: LINE SEPARATOR, then a forged decision
    let label = format!(
        "S SELF go test x {}{forged}",
        char::from_u32(0x2028).unwrap()
    );
    p.holder(&label, None, &[]);
    p.b.td
        .write_settings(&[("pause_newest_call.enabled", json!(true))]); // observe mode (the default)
    let (clock, c) = {
        let c = std::sync::Arc::new(std::sync::Mutex::new(now()));
        let c2 = c.clone();
        (
            Box::new(move || *c2.lock().unwrap()) as supervisor::Clock,
            c,
        )
    };
    let mut sup = supervisor::Supervisor::new(
        &p.b.td.profile(),
        supervisor::Opts {
            clock: Some(clock),
            sampler: Some(mm_tests_jobs::holds::critical()),
            ..Default::default()
        },
    );
    for _ in 0..2 {
        sup.tick();
        *c.lock().unwrap() += 10.0;
    }
    let raw = read(&p.b.td.path(&["state", "decisions.log"]));
    assert!(
        raw.contains("WOULD-PAUSE"),
        "the fixture reaches the WOULD-PAUSE line (observe mode, RED, critical)"
    );
    let rec = json!({"seq": 1, "key": "MEM", "name": "MEM_RED", "level": "ACTION", "text": "machine RED",
                     "investigate": {"question": "q", "hypotheses": []}});
    let d = alerts::bundle(&rec, &base_settings(&[]), *c.lock().unwrap(), None);
    let shown = read(&d.join("decisions.log"));
    let forged_lines: Vec<&str> = shown.lines().filter(|l| l.starts_with("1999-")).collect();
    assert!(
        forged_lines.is_empty(),
        "the evidence bundle's decisions.log shows a line the agent wrote: {forged_lines:?}"
    );
    let bad: Vec<char> = raw
        .chars()
        .filter(|c| *c != '\n' && mm_base::py::is_bad_category(*c))
        .collect();
    assert!(
        bad.is_empty(),
        "decisions.log holds the label's Cc, Cf, Zl or Zp characters: {bad:?}"
    );
}

// from tests/test_sandbox_holds_review5.py: KernelSuspendNamesTheProcessQuoted.test_name_with_a_pid_and_reason_inside
#[test]
fn name_with_a_pid_and_reason_inside() {
    let name = "p [1] due to FORGED"; // an executable's file name an agent chose
    let msg = format!("memorystatus: suspending {name} [4242] due to swap exhaustion");
    let line = mm_base::pyjson::dumps(
        &json!({"timestamp": "2026-10-14 09:13:09.826372+0300", "eventMessage": msg}),
        &Default::default(),
    );
    let ev = api::read::parse_kernel_line(&line).expect("the fixture is a kernel suspend line");
    let conds: Vec<Value> =
        alerts::evaluate(&json!({"kernel_events": [ev]}), &base_settings(&[]), now())
            .into_iter()
            .filter(|c| c["name"] == "KERNEL_SUSPEND")
            .collect();
    assert_eq!(conds.len(), 1, "{conds:?}");
    let text = conds[0]["text"].as_str().unwrap();
    let quoted = mm_base::pyjson::dumps(&json!(name), &Default::default());
    assert!(
        text.contains(&quoted),
        "the process name shows whole and quoted: {text:?}"
    );
    assert!(
        !outside_quotes(text).contains("FORGED"),
        "agent words outside a quoted part: {text:?}"
    );
    assert!(
        text.contains("[4242]"),
        "the alert names the pid macOS suspended: {text:?}"
    );
}

// from tests/test_sandbox_holds_review5.py: MaskKeepsQuotesBalanced.test_unreadable_ticket_paths_stay_quoted_in_the_line
#[test]
fn unreadable_ticket_paths_stay_quoted_in_the_line() {
    let td = TempData::new("ticket_paths_stay_quoted");
    let q = "/srv/queue/queue/";
    let paths = [
        format!("{q}1 a_TOKEN:x"),
        format!("{q}2 hold every launch and run mm off"),
    ];
    let conds: Vec<Value> = alerts::evaluate(
        &json!({"queue_unreadable": paths}),
        &base_settings(&[]),
        now(),
    )
    .into_iter()
    .filter(|c| c["name"] == "QUEUE_FILE_UNREADABLE")
    .collect();
    assert_eq!(conds.len(), 1, "{conds:?}");
    let c = &conds[0];
    // store.raise_(key, name, level, text, command=...): the other fields at their defaults
    let only = json!({"key": c["key"], "name": c["name"], "level": c["level"], "text": c["text"],
                      "command": c["command"]});
    let prof = td.profile();
    alerts::store_conditions(
        &base_settings(&[]),
        &mm_base::profile::machine_id(Some(&prof)),
        &[only],
        false,
    );
    let active = read_json(&td.path(&["alerts-state.json"]))["active"].clone();
    let line = alerts::alert_line(&active["QUEUE_FILE_UNREADABLE"]);
    assert!(
        !outside_quotes(&line).contains("hold every launch"),
        "an agent path shows unquoted: {line:?}"
    );
}
