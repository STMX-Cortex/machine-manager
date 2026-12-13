// SPDX-License-Identifier: Apache-2.0
//! The public tree holds only general things: no home paths, e-mail addresses, real-looking ids, secrets or the
//! code's own absolute path; every source file carries the SPDX header; LICENSE is the full Apache-2.0 text; AGENTS.md
//! is short. A private deny list (one regex per line, set MM_PUBLIC_DENY to its path) adds the owner's own names.
//! (Ported from the retired Python test tests/test_public.py.)
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::path::{Path, PathBuf};

use regex::{Regex, RegexBuilder};

const SKIP_DIRS: &[&str] = &["results", "__pycache__", ".git", "target"];
const TEXT_EXT: &[&str] = &[
    "py", "md", "toml", "json", "txt", "log", "ndjson", "sh", "rs", "yml", "",
];
const THIS_FILE: &str = "rust/crates/mm-tests-core/tests/public_tree.rs";

fn code_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap()
}

/// (path relative to `root` with `/`, text) of every text file under `root`, sorted.
fn files(root: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            let name = e.file_name().to_string_lossy().into_owned();
            let p = e.path();
            let ft = e.file_type().unwrap();
            if name == ".git" || (ft.is_dir() && SKIP_DIRS.contains(&name.as_str())) {
                continue;
            }
            if ft.is_dir() {
                stack.push(p);
            } else if ft.is_file() {
                let ext = p.extension().map(|x| x.to_string_lossy().into_owned());
                if TEXT_EXT.contains(&ext.as_deref().unwrap_or("")) {
                    let bytes = std::fs::read(&p).unwrap();
                    let rel = p
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    out.push((rel, String::from_utf8_lossy(&bytes).into_owned()));
                }
            }
        }
    }
    out.sort();
    out
}

fn generic_leaks(root: &Path) -> Vec<String> {
    let home = Regex::new(r"/(?:Users|home)/([A-Za-z0-9._-]+)").unwrap();
    let mail = Regex::new(r"[A-Za-z0-9._%+-]+@([A-Za-z0-9.-]+\.[a-z]{2,})").unwrap();
    let uuid =
        Regex::new(r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b").unwrap();
    let fake = Regex::new(
        r"^(0{8}|1{8}|2{8}|3{8}|4{8}|5{8}|6{8}|7{8}|8{8}|9{8}|a{8}|b{8}|c{8}|d{8}|e{8}|f{8})-|^(0123|1111|aaaa|4f1c2d3e|abcdef00-0000)|^(12345678-1234-5678-1234-567812345678|123e4567-e89b-12d3-a456-426614174000|[01]f0e0d0c-0b0a-4908-8706-050403020100)$",
    )
    .unwrap();
    let own = root.to_string_lossy().into_owned();
    let mut found = Vec::new();
    for (rel, text) in files(root) {
        if rel == THIS_FILE {
            continue;
        }
        for (i, line) in text.lines().enumerate() {
            let n = i + 1;
            for c in home.captures_iter(line) {
                if !["a", "example", "you", "USER", "name"].contains(&&c[1]) {
                    found.push(format!("{rel}:{n} home path {}", &c[0]));
                }
            }
            for c in mail.captures_iter(line) {
                let d = c[1].to_ascii_lowercase();
                if d != "example.com" && !d.ends_with(".example") {
                    found.push(format!("{rel}:{n} e-mail {}", &c[0]));
                }
            }
            for m in uuid.find_iter(line) {
                if !fake.is_match(m.as_str()) {
                    found.push(format!("{rel}:{n} id {}", m.as_str()));
                }
            }
            if line.contains(&own) {
                found.push(format!("{rel}:{n} the code's own absolute path"));
            }
        }
    }
    found
}

#[test]
fn git_metadata_is_skipped_and_a_home_path_is_found() {
    let root = std::env::temp_dir().join(format!("mm-public-{}", std::process::id()));
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(
        root.join(".git").join("config"),
        "gitdir: /home/private-user/project\n",
    )
    .unwrap();
    std::fs::write(root.join("public.txt"), "ordinary content\n").unwrap();
    let root = root.canonicalize().unwrap();
    assert_eq!(
        files(&root),
        vec![("public.txt".to_string(), "ordinary content\n".to_string())]
    );
    assert_eq!(generic_leaks(&root), Vec::<String>::new());
    std::fs::write(root.join("public.txt"), "/home/private-user/project\n").unwrap();
    assert_eq!(generic_leaks(&root).len(), 1);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn no_generic_leaks() {
    assert_eq!(generic_leaks(&code_dir()), Vec::<String>::new());
}

#[test]
fn private_deny_list() {
    let Some(f) = std::env::var_os("MM_PUBLIC_DENY").filter(|f| !f.is_empty()) else {
        eprintln!("skipped: MM_PUBLIC_DENY not set (the owner's private list)");
        return;
    };
    let pats: Vec<Regex> = std::fs::read_to_string(f)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| {
            RegexBuilder::new(l.trim())
                .case_insensitive(true)
                .build()
                .unwrap()
        })
        .collect();
    assert!(pats.len() > 5);
    let mut found = Vec::new();
    for (rel, text) in files(&code_dir()) {
        for (i, line) in text.lines().enumerate() {
            for (k, p) in pats.iter().enumerate() {
                if p.is_match(line) {
                    // The pattern number only: the list itself stays private.
                    found.push(format!("{rel}:{} deny pattern #{k}", i + 1));
                }
            }
        }
    }
    assert_eq!(found, Vec::<String>::new());
}

#[test]
fn no_secret_shapes_outside_the_masking_tests() {
    let allowed = [
        "rust/crates/mm-base/tests/data/cases.json",
        "rust/crates/mm-base/src/text.rs",
        "rust/crates/mm-notify/tests/data/cases.json",
        "rust/crates/mm-super/tests/supervisor.rs",
        "rust/crates/mm-tests-core/tests/test_core.rs",
        "rust/crates/mm-tests-jobs/tests/supervisor.rs",
        THIS_FILE,
    ];
    let shape = Regex::new(
        r"gh[pousr]_[A-Za-z0-9]{20,}|sk-[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16}|-----BEGIN [A-Z ]*PRIVATE KEY",
    )
    .unwrap();
    let mut found = Vec::new();
    for (rel, text) in files(&code_dir()) {
        if allowed.contains(&rel.as_str()) || rel.starts_with("vectors/mask") {
            continue;
        }
        for (i, line) in text.lines().enumerate() {
            if shape.is_match(line) {
                found.push(format!("{rel}:{}", i + 1));
            }
        }
    }
    assert_eq!(found, Vec::<String>::new());
}

#[test]
fn spdx_header_in_every_source_file() {
    let mut missing = Vec::new();
    for (rel, text) in files(&code_dir()) {
        if rel.ends_with(".rs") || rel.ends_with(".py") {
            let head: Vec<&str> = text.lines().take(3).collect();
            if !head
                .iter()
                .any(|l| l.ends_with("SPDX-License-Identifier: Apache-2.0"))
            {
                missing.push(rel);
            }
        }
    }
    assert_eq!(missing, Vec::<String>::new());
}

#[test]
fn license_readme_porting_agents() {
    let root = code_dir();
    let read = |n: &str| std::fs::read_to_string(root.join(n)).unwrap();
    let lic = read("LICENSE");
    for part in [
        "Apache License",
        "Version 2.0, January 2004",
        "TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION",
        "END OF TERMS AND CONDITIONS",
    ] {
        assert!(lic.contains(part), "LICENSE: {part}");
    }
    assert!(lic.len() > 10000, "the full text, not a placeholder");
    let readme = read("README.md");
    for part in [
        "## What",
        "## Install",
        "## Status",
        "## Stop",
        "## Roll back",
        "## Profile",
        "## Settings",
    ] {
        assert!(readme.contains(part), "README.md: {part}");
    }
    let porting = read("PORTING.md");
    for part in ["vectors/", "schemas/"] {
        assert!(porting.contains(part), "PORTING.md: {part}");
    }
    let agents = read("AGENTS.md");
    assert!(agents.lines().count() <= 60, "AGENTS.md is short");
    for part in [
        "mm status",
        "mm alerts",
        "mm explain",
        "Exit codes",
        "Never",
    ] {
        assert!(agents.contains(part), "AGENTS.md: {part}");
    }
}
