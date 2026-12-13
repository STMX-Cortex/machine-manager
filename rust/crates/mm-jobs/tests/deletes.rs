// SPDX-License-Identifier: Apache-2.0
//! The delete cases of tests/data/deletes_cases.json (made by tests/gen/gen_deletes.py on the Python reference):
//! the same fixture tree, profile section, process list and fake lsof give the same deletes.log lines, counters,
//! link_skipped paths, failed rules and files left. Every fixture is in its own temporary folder.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

mod common;

use common::{Fake, Tmp, build, left, norm};
use mm_base::Settings;
use mm_jobs::delete::{Ctx, Run, RunOpts, cleanup_list};
use mm_jobs::outside::proc_named;
use serde_json::{Map, Value, json};

const CASES: &str = include_str!("data/deletes_cases.json");

/// On another file system than the one the cases were made on (APFS), a folder's own blocks differ.
fn same_blocks() -> bool {
    cfg!(target_os = "macos")
}

fn mask_bytes(l: &str) -> String {
    let re = regex::Regex::new(r"bytes=\d+").unwrap();
    re.replace_all(l, "bytes=N").into_owned()
}

#[test]
fn delete_cases_match_python() {
    let all: Value = serde_json::from_str(CASES).unwrap();
    let live = all["live"].as_object().unwrap().clone();
    let lsof_bodies = all["lsof"].as_object().unwrap();
    let mut n = 0;
    for c in all["cases"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let e = &c["expect"];
        let t = Tmp::new("del");
        let now = mm_base::time::now();
        build(&t.path, c["tree"].as_array().unwrap(), now);
        std::fs::create_dir(t.path.join("bin")).unwrap();
        let lsof = t.join("bin/lsof");
        let kind = c.get("lsof").and_then(Value::as_str).unwrap_or("free");
        let body = lsof_bodies[kind].as_str().unwrap().replace("{T}", &t.s());
        std::fs::write(&lsof, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&lsof, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let fake = Fake {
            lsof: Some(lsof),
            ..Fake::default()
        };
        let data = t.join(c.get("data").and_then(Value::as_str).unwrap_or("data"));
        let cfg = c["cfg"].as_object().unwrap().clone();
        let extra = vec![("t".to_string(), t.s()), ("user_tmp".to_string(), t.s())];
        // a delete pass verifies its data folder first (R6 fix 7): the folder is there, as after mm's start (and
        // taken out again below when this test made it, so the tree compare is Python's)
        let made = !std::path::Path::new(&data).exists();
        std::fs::create_dir_all(&data).unwrap();
        let ctx = Ctx::new(&fake, cfg, &extra, Some(&data)).unwrap();
        if c.get("kind").and_then(Value::as_str) == Some("cleanup") {
            let items = cleanup_list(&fake, &ctx, now, false).unwrap();
            let got: Value =
                serde_json::from_str(&norm(&serde_json::to_string(&items).unwrap(), &t.path))
                    .unwrap();
            assert_eq!(got, e["items"], "{name}: items");
        } else {
            let mut flat = Settings::defaults();
            flat.set("deletes.lsof_timeout_s", json!(60));
            let procs: Option<Vec<_>> = match c.get("procs") {
                Some(Value::Null) => None,
                Some(Value::Array(a)) => Some(
                    a.iter()
                        .map(|p| proc_named(p[0].as_i64().unwrap(), p[1].as_str().unwrap()))
                        .collect(),
                ),
                _ => Some(Vec::new()),
            };
            let log_file = t.path.join("deletes.log");
            let opts = RunOpts {
                enabled: Some(c["enabled"].as_bool().unwrap()),
                now: Some(now),
                procs: Some(Box::new(move || procs.clone())),
                live_spec: Some(live.clone()),
                log_file: Some(log_file.clone()),
                mid: Some("m1".into()),
                ..RunOpts::default()
            };
            let mut r = Run::new(&flat, &ctx, &fake, opts).unwrap();
            r.all(None).unwrap();
            let got: Vec<String> = r
                .lines
                .iter()
                .map(|l| norm(mm_base::py::slice(l, Some(20), None), &t.path))
                .collect();
            let want: Vec<String> = e["lines"]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| l.as_str().unwrap().to_string())
                .collect();
            if same_blocks() {
                assert_eq!(got, want, "{name}: lines");
                assert_eq!(r.freed, e["freed"].as_u64().unwrap(), "{name}: freed");
                assert_eq!(r.would, e["would"].as_u64().unwrap(), "{name}: would");
            } else {
                let m = |v: &[String]| v.iter().map(|l| mask_bytes(l)).collect::<Vec<_>>();
                assert_eq!(m(&got), m(&want), "{name}: lines");
            }
            let file = std::fs::read_to_string(&log_file).unwrap_or_default();
            assert_eq!(
                file.lines().count() as u64,
                e["file_lines"].as_u64().unwrap(),
                "{name}: file"
            );
            let ls: Vec<String> = r.link_skipped.iter().map(|p| norm(p, &t.path)).collect();
            assert_eq!(json!(ls), e["link_skipped"], "{name}: link_skipped");
            let errs: Vec<Value> = r
                .errors
                .iter()
                .map(|(i, w)| json!([i, norm(w, &t.path)]))
                .collect();
            assert_eq!(Value::Array(errs), e["errors"], "{name}: errors");
        }
        if made {
            let _ = std::fs::remove_dir(&data);
        }
        let rest: Vec<String> = left(&t.path)
            .into_iter()
            .filter(|p| !p.starts_with("bin") && p != "deletes.log")
            .collect();
        assert_eq!(json!(rest), e["left"], "{name}: left");
        n += 1;
    }
    assert_eq!(n, 20);
}

#[test]
fn every_line_parses_back() {
    // the deletes.log line format: mm_base::fs::parse_delete_line reads each line back
    let t = Tmp::new("parse");
    std::fs::create_dir_all(t.path.join("r/go-build1")).unwrap();
    common::set_mtime(&t.path.join("r/go-build1"), 1000.0);
    let fake = Fake::default();
    let mut cfg = Map::new();
    cfg.insert(
        "rules".into(),
        json!([{"id": "g", "type": "folders", "roots": ["{t}/r"], "patterns": ["*"], "age_minutes": 1},
               {"id": "n", "type": "note", "path": "a b\"c", "note": "x"}]),
    );
    std::fs::create_dir_all(t.join("data")).unwrap();
    let ctx = Ctx::new(&fake, cfg, &[("t".into(), t.s())], Some(&t.join("data"))).unwrap();
    let s = Settings::defaults();
    let opts = RunOpts {
        enabled: Some(false),
        log_file: Some(t.path.join("deletes.log")),
        mid: Some("m1".into()),
        ..RunOpts::default()
    };
    let mut r = Run::new(&s, &ctx, &fake, opts).unwrap();
    r.all(None).unwrap();
    assert_eq!(r.lines.len(), 2);
    for l in &r.lines {
        let d = mm_base::fs::parse_delete_line(l).unwrap().unwrap();
        assert_eq!(d.machine_id, "m1");
    }
    // lsof missing: held
    assert!(
        r.lines[0].contains("guard=lsof not available"),
        "{}",
        r.lines[0]
    );
}

#[test]
fn ids_select_rules() {
    let t = Tmp::new("ids");
    let fake = Fake::default();
    let mut cfg = Map::new();
    cfg.insert(
        "rules".into(),
        json!([{"id": "a", "type": "note"}, {"id": "b", "type": "note"}, {"id": 3, "type": "note"}]),
    );
    std::fs::create_dir_all(t.join("data")).unwrap();
    let ctx = Ctx::new(&fake, cfg, &[], Some(&t.join("data"))).unwrap();
    let s = Settings::defaults();
    let opts = RunOpts {
        log_file: Some(t.path.join("deletes.log")),
        mid: Some("m".into()),
        ..RunOpts::default()
    };
    let mut r = Run::new(&s, &ctx, &fake, opts).unwrap();
    let lines = r.all(Some(&[json!("b"), json!(3)])).unwrap().to_vec();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].contains(" NOTE rule=b path=- "));
    assert!(lines[1].contains(" NOTE rule=3 path=- "));
}
