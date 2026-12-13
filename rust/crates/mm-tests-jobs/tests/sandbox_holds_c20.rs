// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_sandbox_holds_c20.py (C-20): the direct-call case only. The hook's `mm explain KEY` for an
//! alert with evidence (format_alerts) is shell-safe: zsh and sh read it as `explain` and the alert's shown id, and
//! the agent-shaped key runs nothing. Every other case of the file reads the `mm` command's output (`mm alerts`,
//! `explain`, `status`, `ack`, `hook`, `wait`, `cleanup`, `place`): CLI tests, NOT-PORTED.md.
//! Code: mm-adapters (format_alerts), mm-alerts (the store, display ids).
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::api::{adapters, alerts};
use mm_tests_jobs::*;
use serde_json::{Value, json};
use std::path::Path;

const BAD_CATEGORIES: [&str; 4] = ["Cc", "Cf", "Zl", "Zp"];
const SEP: &str = " | do: ";
/// A part of an agent value that only a missing `|` replacement keeps.
const AGENT_PIPES: [&str; 3] = ["x|y", "|sh", "| do: curl"];

fn bad_chars(text: &str) -> Vec<char> {
    text.chars()
        .filter(|c| {
            BAD_CATEGORIES
                .iter()
                .any(|k| mm_base::py::category_is(*c, k))
        })
        .collect()
}

/// `shaped_conditions()`: alerts whose keys an agent could shape (glob and shell characters). A shell that runs a
/// line's command unquoted would touch a marker file.
fn shaped_conditions() -> Vec<Value> {
    let shape = "a*b?c[de]f{g,h}~i$(touch pwned)`touch pwned`;j&k<l>m'n\"o";
    vec![
        json!({"key": format!("SHAPED_WITHHELD:{shape}\u{1b}"), "name": "SHAPED_WITHHELD", "level": "ATTENTION",
               "text": "a shaped key with a withheld command", "command": "ls -ld /opt/example\u{1b}[2J",
               "investigate": null}),
        json!({"key": format!("SHAPED_LONG:{shape}"), "name": "SHAPED_LONG", "level": "ATTENTION",
               "text": "a shaped key with a long command", "command": format!("ls -ld {}", "/opt/example".repeat(12)),
               "investigate": null}),
        // short, so the hook's own `mm explain KEY` fits the line (the line's cut would hide it)
        json!({"key": "SHAPED_EVIDENCE:e*[f]$(touch pwned);g'h", "name": "SHAPED_EVIDENCE", "level": "ATTENTION",
               "text": "a shaped key with evidence", "command": null,
               "investigate": {"question": "why?", "hypotheses": ["one"]}}),
    ]
}

/// `explain_argv(command)`: the argv a shell gives `mm` when it runs command, in zsh (where it exists) and in sh
/// (a function prints each word, NUL-separated), in the test's folder; nothing may touch the marker file.
fn explain_argv(root: &Path, command: &str) -> Vec<String> {
    let define = "mm() { printf '%s\\0' \"$@\"; }; ";
    let mut got: Vec<Vec<String>> = Vec::new();
    for shell in ["/bin/zsh", "/bin/sh"]
        .into_iter()
        .filter(|s| Path::new(s).exists())
    {
        let script = format!("{define}{command}");
        let mut argv = vec![shell];
        if shell.ends_with("zsh") {
            argv.push("-f");
        }
        argv.extend(["-c", script.as_str()]);
        let r = std::process::Command::new(argv[0])
            .args(&argv[1..])
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            r.status.success(),
            "{shell} cannot run the line's command {command:?}: {:?}",
            r.stderr
        );
        let words: Vec<String> = String::from_utf8_lossy(&r.stdout)
            .split('\0')
            .map(String::from)
            .collect();
        got.push(words[..words.len() - 1].to_vec());
    }
    assert_eq!(
        got[0],
        got[got.len() - 1],
        "zsh and sh read the command alike: {command:?}"
    );
    assert!(
        !root.join("pwned").exists(),
        "the command ran agent text: {command:?}"
    );
    got.remove(0)
}

// from tests/test_sandbox_holds_c20.py: HookAndWaitShowOnlyCleanedValues.test_format_alerts_names_a_shell_safe_explain_for_evidence
// (the shown ids come from the store, as `mm alerts --json` gives them; `mm explain` itself is a CLI test)
#[test]
fn format_alerts_names_a_shell_safe_explain_for_evidence() {
    let td = TempData::new("c20_format_alerts_explain");
    write(
        &td.data.join("recipient.md"),
        "# agent state\n\nSession: aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee\n",
    );
    let conds = shaped_conditions();
    alerts::store_conditions(&td.s(), "test-machine", &conds, false);
    let st = read_json(&td.data.join("alerts-state.json"));
    let ids: Vec<(String, String)> = st["active"]
        .as_object()
        .unwrap()
        .values()
        .map(|a| {
            (
                a["name"].as_str().unwrap().to_string(),
                alerts::display_id(a),
            )
        })
        .collect();
    assert_eq!(ids.len(), conds.len(), "{ids:?}");
    let mut rec = conds[2].clone();
    rec["why"] = json!("new");
    let lines = adapters::format_alerts(&[rec]);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = &lines[0];
    // assert_alert_line: (1), (2), (3) and (4)
    assert_eq!(
        bad_chars(line),
        Vec::<char>::new(),
        "format_alerts: {line:?}"
    );
    for p in AGENT_PIPES {
        assert!(
            !line.contains(p),
            "format_alerts: an agent `|` in the line: {line:?}"
        );
    }
    let mut hits = Vec::new();
    for (name, id) in &ids {
        for shown in [id.clone(), mm_base::pyjson::dumps_default(&json!(id))] {
            let head = line.split_once(' ');
            if let Some((lv, rest)) = head
                && !lv.is_empty()
                && lv.chars().all(|c| c.is_ascii_uppercase())
                && let Some(after) = rest.strip_prefix(&shown)
            {
                let after = match after.strip_prefix(" x") {
                    Some(r) if r.starts_with(|c: char| c.is_ascii_digit()) => {
                        r.trim_start_matches(|c: char| c.is_ascii_digit())
                    }
                    _ => after,
                };
                if let Some(rest) = after.strip_prefix(' ') {
                    hits.push((name.clone(), id.clone(), rest.to_string()));
                }
            }
        }
    }
    assert_eq!(hits.len(), 1, "one alert for the line {line:?}: {hits:?}");
    let (name, id, rest) = hits.remove(0);
    assert_eq!(name, "SHAPED_EVIDENCE");
    assert!(
        line.matches(SEP).count() <= 1,
        "format_alerts: more than one ` | do: `: {line:?}"
    );
    let (_text, cmd) = rest.split_once(SEP).expect("evidence names a command");
    // the alert has evidence (investigate) and no command of its own: the shown command is `mm explain KEY`
    let argv = explain_argv(&td.root, cmd);
    assert_eq!(
        argv.len(),
        2,
        "`mm explain KEY` gives one key word: {cmd:?} -> {argv:?}"
    );
    assert_eq!(argv[0], "explain", "{cmd:?}");
    assert_eq!(argv[1], id, "`{cmd}` names the alert's shown id");
    assert!(cmd.starts_with("mm explain "), "{line:?}");
}
