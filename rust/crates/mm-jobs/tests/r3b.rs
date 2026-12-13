// SPDX-License-Identifier: Apache-2.0
//! The delete findings of review R3b (B1, B2, S1, S2, S3), each with the review's input, in temporary folders. A
//! fake lsof (a shell script in the folder) stands for the live-process check; nothing outside the folder is
//! read for a decision or touched.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

mod common;

use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use common::{Fake, Tmp, set_mtime};
use mm_base::Settings;
use mm_jobs::delete::{
    Ctx, ROOT_REFUSED, Run, RunOpts, delete_entries, forbidden, old_cache_entries,
};
use mm_jobs::held::{self, Dir, TreeError};
use serde_json::{Map, Value, json};

const OLD: f64 = 1000.0;

fn real(t: &Tmp) -> String {
    std::fs::canonicalize(&t.path)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

fn mkdir(p: &str) {
    std::fs::create_dir_all(p).unwrap();
}

fn file(p: &str) {
    std::fs::write(p, "data").unwrap();
}

/// Every path under `root` gets an old mtime (deepest first, so a folder's own time is set last).
fn age_all(root: &str) {
    let mut all = Vec::new();
    let mut stack = vec![std::path::PathBuf::from(root)];
    while let Some(d) = stack.pop() {
        all.push(d.clone());
        if std::fs::symlink_metadata(&d).is_ok_and(|m| m.is_dir()) {
            for e in std::fs::read_dir(&d).unwrap() {
                stack.push(e.unwrap().path());
            }
        }
    }
    all.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for p in all {
        if !std::fs::symlink_metadata(&p).unwrap().is_symlink() {
            set_mtime(&p, OLD);
        }
    }
}

/// A fake lsof that holds nothing; with `swap`, its 4th call (the re-check's socket list) replaces
/// `<t>/parent` by a link to `<t>/other`.
fn lsof(t: &str, swap: bool) -> String {
    let p = format!("{t}/lsof");
    let act = if swap {
        format!(
            "n=$(cat '{t}/count' 2>/dev/null || echo 0); n=$((n+1)); echo $n > '{t}/count'\n\
             if [ \"$n\" = 4 ]; then mv '{t}/parent' '{t}/parent-old'; ln -s '{t}/other' '{t}/parent'; fi\n"
        )
    } else {
        String::new()
    };
    std::fs::write(&p, format!("#!/bin/sh\n{act}exit 1\n")).unwrap();
    std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    p
}

fn pass(t: &str, cfg: Value, data: &str, fake: &Fake) -> Vec<String> {
    let ctx = Ctx::new(
        fake,
        cfg.as_object().unwrap().clone(),
        &[("t".into(), t.into())],
        Some(data),
    )
    .unwrap();
    let mut s = Settings::defaults();
    s.set("deletes.lsof_timeout_s", json!(60));
    let opts = RunOpts {
        enabled: Some(true),
        now: Some(mm_base::time::now()),
        procs: Some(Box::new(|| Some(Vec::new()))),
        live_spec: Some(Map::new()),
        log_file: Some(Path::new(t).join("deletes.log")),
        mid: Some("m1".into()),
        ..RunOpts::default()
    };
    let mut r = Run::new(&s, &ctx, fake, opts).unwrap();
    match r.all(None) {
        Ok(_) => assert!(r.errors.is_empty(), "{:?}", r.errors),
        // a refused data folder fails the pass (R6 fix 6): its line is in `lines` only
        Err(e) => assert_eq!(e.class, ROOT_REFUSED, "{e:?}"),
    }
    r.lines.iter().map(|l| l[20..].to_string()).collect()
}

/// The note of a line that a refused data folder kept out of every log file (R6 fix 6).
const NOTE: &str = " (not in deletes.log: the data folder is refused, the pass failed)";

fn exists(p: &str) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

#[test]
fn b1_own_files_stay_in_the_data_folder() {
    let t = Tmp::new("b1");
    let r = real(&t);
    for d in ["data/evidence/01", "protected/01", "protected/02"] {
        mkdir(&format!("{r}/{d}"));
        file(&format!("{r}/{d}/x"));
    }
    file(&format!("{r}/protected/f.1"));
    file(&format!("{r}/protected/g.1"));
    age_all(&r);
    let fake = Fake::default();
    let cfg = json!({
        "protected_roots": [format!("{r}/protected")],
        "rules": [
            // R3b's input: an absolute slot folder
            {"id": "abs", "type": "own_files", "slot_dir": format!("{r}/protected")},
            // a `..` escape and the data folder itself
            {"id": "up", "type": "own_files", "slot_dir": "../protected"},
            {"id": "root", "type": "own_files", "slot_dir": ".", "slot_pattern": "*"},
            // own names that escape: absolute, `..`, the data folder itself
            {"id": "names", "type": "own_files", "slot_dir": "none",
             "files": [format!("{r}/protected/f.1"), "../protected/g.1", "."]},
            // still deleted: an old slot inside the data folder
            {"id": "own", "type": "own_files"},
        ]
    });
    let lines = pass(&r, cfg, &format!("{r}/data"), &fake);
    // Python's own_name_problem reasons (live-risks Fix 2, Addendum 3): the names are refused before any lookup
    assert_eq!(
        lines[..3].to_vec(),
        vec![
            format!(
                "KEEP rule=abs path={r}/protected guard=refused: slot_dir is an absolute name machine=m1 v=1"
            ),
            format!(
                "KEEP rule=up path={r}/data/../protected guard=refused: slot_dir has a .. part machine=m1 v=1"
            ),
            format!(
                "KEEP rule=root path={r}/data/. guard=refused: slot_dir has a . or empty part machine=m1 v=1"
            ),
        ]
    );
    let names = "guard=refused: files name";
    assert_eq!(
        lines[3..6].to_vec(),
        vec![
            format!(
                "KEEP rule=names path={r}/protected/f.1 {names} is an absolute name machine=m1 v=1"
            ),
            format!(
                "KEEP rule=names path={r}/data/../protected/g.1 {names} has a .. part machine=m1 v=1"
            ),
            format!("KEEP rule=names path={r}/data/. {names} has a . or empty part machine=m1 v=1"),
        ]
    );
    assert!(lines[6].starts_with(&format!("DELETE rule=own path={r}/data/evidence/01 ")));
    assert_eq!(lines.len(), 7);
    for p in [
        "protected/01/x",
        "protected/02/x",
        "protected/f.1",
        "protected/g.1",
        "data",
    ] {
        assert!(exists(&format!("{r}/{p}")), "{p}");
    }
    assert!(!exists(&format!("{r}/data/evidence/01")));
}

/// R6 item 7 (fix 1): a TOML date or time in an own_files rule keeps its type (mm-base), so the delete pass refuses
/// it as Python's own_files_shape and own_name_problem do; its text is never used as a name. Old candidates whose
/// names are that text stay.
#[test]
fn r6_toml_dates_in_own_files_never_delete() {
    let t = Tmp::new("r6dates");
    let r = real(&t);
    mkdir(&format!("{r}/data/1979-05-27/01"));
    file(&format!("{r}/data/1979-05-27/01/x"));
    file(&format!("{r}/data/1979-05-27T07:32:00"));
    file(&format!("{r}/data/07:32:00"));
    age_all(&r);
    let doc = mm_base::settings::parse_toml(
        "[[deletes.rules]]\nid = \"d1\"\ntype = \"own_files\"\nslot_dir = 1979-05-27\n\n\
         [[deletes.rules]]\nid = \"d2\"\ntype = \"own_files\"\nslot_dir = \"none\"\n\
         files = [1979-05-27T07:32:00, [07:32:00]]\n\n\
         [[deletes.rules]]\nid = \"d3\"\ntype = \"own_files\"\nslot_dir = \"none\"\nfiles = 07:32:00\n\n\
         [[deletes.rules]]\nid = \"d4\"\ntype = \"own_files\"\nslot_pattern = 07:32:00\n",
    )
    .unwrap();
    let cfg = doc["deletes"].clone();
    // the typed value, never the text
    assert_eq!(
        cfg["rules"][0]["slot_dir"],
        json!({"$toml_datetime": "datetime.date(1979, 5, 27)"})
    );
    let lines = pass(&r, cfg, &format!("{r}/data"), &Fake::default());
    let data = format!("{r}/data");
    assert_eq!(
        lines,
        vec![
            format!(
                "KEEP rule=d1 path={data} guard=refused: slot_dir is not a name machine=m1 v=1"
            ),
            format!(
                "KEEP rule=d2 path={data} guard=refused: files name is not a text name machine=m1 v=1"
            ),
            format!(
                "KEEP rule=d2 path={data} guard=refused: files name is not a text name machine=m1 v=1"
            ),
            format!(
                "KEEP rule=d3 path={data} guard=refused: files is not a list of names machine=m1 v=1"
            ),
            format!(
                "KEEP rule=d4 path={data} guard=refused: slot_pattern is not a text pattern machine=m1 v=1"
            ),
        ]
    );
    for p in [
        "data/1979-05-27/01/x",
        "data/1979-05-27T07:32:00",
        "data/07:32:00",
    ] {
        assert!(exists(&format!("{r}/{p}")), "{p}");
    }
}

/// R6 review B2 (all platforms): a configured data folder path that holds U+FFFD may stand for a byte that is not
/// UTF-8: own_files refuses the whole rule with one KEEP line; nothing is deleted.
#[test]
fn r6_b2_a_data_path_with_u_fffd_is_refused() {
    let t = Tmp::new("r6b2any");
    let r = real(&t);
    let data = format!("{r}/d\u{FFFD}");
    mkdir(&format!("{data}/evidence/01"));
    file(&format!("{data}/evidence/01/x"));
    age_all(&r);
    let cfg = json!({"rules": [{"id": "own", "type": "own_files"}]});
    let lines = pass(&r, cfg, &data, &Fake::default());
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].starts_with(&format!(
            "KEEP rule=- path={data} guard=refused: the data folder's path holds U+FFFD"
        )) && lines[0].ends_with(&format!("{NOTE} machine=m1 v=1")),
        "{lines:?}"
    );
    assert!(!exists(&format!("{r}/deletes.log")), "nothing is written");
    assert!(exists(&format!("{data}/evidence/01/x")));
}

/// R6 review B2 (Linux: a name with the raw byte 0xff): a data link to a folder named `d\xff` must never act on
/// its sibling `d\u{FFFD}` (the lossy text of that name): the rule is refused, and the path is shown as Python logs
/// it (`\udcff`).
#[cfg(target_os = "linux")]
#[test]
fn r6_b2_a_real_data_path_that_is_not_utf8_is_refused() {
    let t = Tmp::new("r6b2");
    let r = real(&t);
    let raw = Path::new(&r).join(std::ffi::OsStr::from_bytes(b"d\xff"));
    let sib = format!("{r}/d\u{FFFD}");
    for d in [raw.clone(), Path::new(&sib).to_path_buf()] {
        std::fs::create_dir_all(d.join("evidence/01")).unwrap();
        std::fs::write(d.join("evidence/01/x"), "data").unwrap();
    }
    std::os::unix::fs::symlink(&raw, format!("{r}/link")).unwrap();
    age_all(&r);
    let cfg = json!({"rules": [{"id": "own", "type": "own_files"}]});
    let lines = pass(&r, cfg, &format!("{r}/link"), &Fake::default());
    assert_eq!(
        lines,
        vec![format!(
            "KEEP rule=- path={r}/d\\udcff guard=refused: the data folder's real path is not UTF-8 text (this port \
             never acts on it){NOTE} machine=m1 v=1"
        )]
    );
    assert!(raw.join("evidence/01/x").exists());
    assert!(
        exists(&format!("{sib}/evidence/01/x")),
        "the sibling is never touched"
    );
}

/// R6 review S2: a slot whose name is not UTF-8 is matched on Python's surrogateescape text and never dropped
/// silently: a link gets Python's KEEP line with `\udcff` in the path; a folder is refused (this port never
/// deletes such a name). Where the file system refuses the name (APFS: EILSEQ), there is nothing to test.
#[test]
fn r6_s2_a_slot_name_that_is_not_utf8_gets_a_keep_line() {
    let t = Tmp::new("r6s2");
    let r = real(&t);
    let ev = format!("{r}/data/evidence");
    mkdir(&ev);
    if !bad_name(&ev) {
        return;
    }
    std::fs::remove_file(Path::new(&ev).join(std::ffi::OsStr::from_bytes(b"\xff"))).unwrap();
    std::os::unix::fs::symlink(
        &r,
        Path::new(&ev).join(std::ffi::OsStr::from_bytes(b"0\xff")),
    )
    .unwrap();
    std::fs::create_dir(Path::new(&ev).join(std::ffi::OsStr::from_bytes(b"1\xff"))).unwrap();
    age_all(&r);
    let cfg = json!({"rules": [{"id": "own", "type": "own_files", "slot_pattern": "[01]*"}]});
    let lines = pass(&r, cfg, &format!("{r}/data"), &Fake::default());
    assert_eq!(
        lines,
        vec![
            format!(
                "KEEP rule=own path={ev}/0\\udcff guard=refused: slot is a link machine=m1 v=1"
            ),
            format!(
                "KEEP rule=own path={ev}/1\\udcff guard=refused: slot name is not UTF-8 text (this port never \
                 deletes it) machine=m1 v=1"
            ),
        ]
    );
    let log = std::fs::read(format!("{r}/deletes.log")).unwrap();
    assert!(
        String::from_utf8(log)
            .unwrap()
            .contains("evidence/0\\udcff guard=")
    );
    assert!(
        Path::new(&ev)
            .join(std::ffi::OsStr::from_bytes(b"1\xff"))
            .exists()
    );
}

/// Make a file whose name is the byte 0xff; false where the file system refuses such names (APFS: EILSEQ).
fn bad_name(dir: &str) -> bool {
    let p = Path::new(dir).join(std::ffi::OsStr::from_bytes(b"\xff"));
    match std::fs::write(&p, "data") {
        Ok(()) => true,
        Err(e) if e.raw_os_error() == Some(92) || e.raw_os_error() == Some(84) => false,
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn b2_names_that_are_not_utf8_are_never_deleted() {
    let t = Tmp::new("b2");
    let r = real(&t);
    mkdir(&format!("{r}/data")); // a pass verifies its data folder first (R6 fix 7)
    mkdir(&format!("{r}/cache/ab"));
    mkdir(&format!("{r}/root/one"));
    mkdir(&format!("{r}/root/two/deep"));
    if !bad_name(&format!("{r}/cache/ab")) {
        eprintln!(
            "b2: this file system refuses names that are not UTF-8 (APFS); the case cannot occur here"
        );
        return;
    }
    file(&format!("{r}/cache/ab/ok"));
    assert!(bad_name(&format!("{r}/root/one")));
    assert!(bad_name(&format!("{r}/root/two/deep")));
    age_all(&r);
    // the cache leaf: never found, never unlinked
    let (found, bytes) = old_cache_entries(
        &format!("{r}/cache"),
        1.0,
        mm_base::time::now(),
        "[0-9a-f]{2}",
        None,
    )
    .unwrap();
    assert_eq!(
        found.files,
        vec![Path::new(&format!("{r}/cache/ab/ok")).to_path_buf()]
    );
    assert_eq!(bytes, 4);
    assert_eq!(delete_entries(&found, None), (1, 4));
    assert_eq!(
        std::fs::read_dir(format!("{r}/cache/ab")).unwrap().count(),
        1
    );
    // a recursive candidate holding such a name, at depth 1 and at depth 2: refused whole
    let fake = Fake {
        lsof: Some(lsof(&r, false)),
        ..Fake::default()
    };
    let cfg = json!({"rules": [{"id": "f", "type": "folders", "roots": ["{t}/root"], "patterns": ["*"],
                                "age_minutes": 1}]});
    let lines = pass(&r, cfg, &format!("{r}/data"), &fake);
    assert_eq!(
        lines,
        vec![
            format!(
                "KEEP rule=f path={r}/root/one guard=holds a name that is not UTF-8 machine=m1 v=1"
            ),
            format!(
                "KEEP rule=f path={r}/root/two guard=holds a name that is not UTF-8 machine=m1 v=1"
            ),
        ]
    );
    assert_eq!(
        std::fs::read_dir(format!("{r}/root/one")).unwrap().count(),
        1
    );
    assert_eq!(
        std::fs::read_dir(format!("{r}/root/two/deep"))
            .unwrap()
            .count(),
        1
    );
    // the delete path refuses too, before its first unlink
    let at = Dir::open(&format!("{r}/root")).unwrap();
    let e = held::remove_entry(&at, "two", &format!("{r}/root/two")).unwrap_err();
    assert!(matches!(e, TreeError::Refused(_)), "{e:?}");
    assert!(exists(&format!("{r}/root/two/deep")));
}

#[test]
fn s1_a_swapped_ancestor_redirects_no_cache_delete() {
    let t = Tmp::new("s1c");
    let r = real(&t);
    for top in ["parent", "other"] {
        mkdir(&format!("{r}/{top}/cache/ab"));
        file(&format!("{r}/{top}/cache/ab/f"));
    }
    age_all(&r);
    let (found, _) = old_cache_entries(
        &format!("{r}/parent/cache"),
        1.0,
        mm_base::time::now(),
        "[0-9a-f]{2}",
        None,
    )
    .unwrap();
    assert_eq!(found.len(), 1);
    // R3b's sequence: after the last check, `parent` is renamed and replaced by a link to another tree
    std::fs::rename(format!("{r}/parent"), format!("{r}/parent-old")).unwrap();
    std::os::unix::fs::symlink(format!("{r}/other"), format!("{r}/parent")).unwrap();
    let mut links = Vec::new();
    assert_eq!(delete_entries(&found, Some(&mut links)), (0, 0));
    assert!(exists(&format!("{r}/other/cache/ab/f")));
    assert!(exists(&format!("{r}/parent-old/cache/ab/f")));
}

#[test]
fn s1_a_swapped_ancestor_redirects_no_folder_delete() {
    let t = Tmp::new("s1f");
    let r = real(&t);
    mkdir(&format!("{r}/data")); // a pass verifies its data folder first (R6 fix 7)
    for top in ["parent", "other"] {
        mkdir(&format!("{r}/{top}/root/x"));
        file(&format!("{r}/{top}/root/x/f"));
    }
    age_all(&r);
    let fake = Fake {
        lsof: Some(lsof(&r, true)),
        ..Fake::default()
    };
    let cfg = json!({"rules": [{"id": "f", "type": "folders", "roots": ["{t}/parent/root"], "patterns": ["*"],
                                "age_minutes": 1}]});
    let lines = pass(&r, cfg, &format!("{r}/data"), &fake);
    assert_eq!(
        lines,
        vec![format!(
            "KEEP rule=f path={r}/parent/root/x guard=re-check: the folder changed after the find machine=m1 v=1"
        )]
    );
    assert!(exists(&format!("{r}/other/root/x/f")));
    assert!(exists(&format!("{r}/parent-old/root/x/f")));
}

#[test]
fn s2_another_file_system_is_refused_whole() {
    // a mount cannot be made without privileges: the walk is checked against another device number
    let t = Tmp::new("s2");
    let r = real(&t);
    mkdir(&format!("{r}/root/x/sub"));
    file(&format!("{r}/root/x/sub/f"));
    let at = Dir::open(&format!("{r}/root")).unwrap();
    let x = at.sub("x").unwrap();
    assert!(held::check_tree(&x, &format!("{r}/root/x")).is_ok());
    let other = x.id.0.wrapping_add(1);
    let e = held::check_tree_on(&x, &format!("{r}/root/x"), other).unwrap_err();
    assert_eq!(e.text(), format!("another file system at {r}/root/x/sub"));
    let e = held::remove_entry_on(&at, "x", &format!("{r}/root/x"), other).unwrap_err();
    assert!(matches!(e, TreeError::Refused(_)));
    assert!(exists(&format!("{r}/root/x/sub/f")));
    // on its own file system the same tree goes, all of it
    held::remove_entry(&at, "x", &format!("{r}/root/x")).unwrap();
    assert!(!exists(&format!("{r}/root/x")));
}

#[test]
fn s3_another_spelling_of_a_protected_root_is_protected() {
    let t = Tmp::new("s3");
    let r = real(&t);
    mkdir(&format!("{r}/data")); // a pass verifies its data folder first (R6 fix 7)
    mkdir(&format!("{r}/Protected/x"));
    file(&format!("{r}/Protected/x/f"));
    age_all(&r);
    if !exists(&format!("{r}/protected")) {
        eprintln!("s3: this file system is case-sensitive; the alias cannot occur here");
        return;
    }
    let fake = Fake {
        lsof: Some(lsof(&r, false)),
        ..Fake::default()
    };
    let cfg = json!({"protected_roots": [format!("{r}/Protected")],
                     "rules": [{"id": "f", "type": "folders", "roots": ["{t}/protected"], "patterns": ["*"],
                                "age_minutes": 1}]});
    let ctx = Ctx::new(
        &fake,
        cfg.as_object().unwrap().clone(),
        &[("t".into(), r.clone())],
        Some(&format!("{r}/data")),
    )
    .unwrap();
    assert!(forbidden(&format!("{r}/protected/x"), &ctx));
    assert!(forbidden(&format!("{r}/PROTECTED"), &ctx));
    assert!(!forbidden(&format!("{r}/data"), &ctx));
    let lines = pass(&r, cfg, &format!("{r}/data"), &fake);
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].starts_with(&format!("KEEP rule=f path={r}/protected/x guard=")),
        "{}",
        lines[0]
    );
    assert!(exists(&format!("{r}/Protected/x/f")));
}

/// R6 fix 4 item 1 (fix 5 item 6): a data link whose target is missing and not UTF-8 (`d\xff`) must never act on
/// the lossy sibling `d\u{FFFD}`, where an old `files` name WOULD be deleted; the root is checked before the
/// shape lines, so the refused root is exactly one KEEP line. A link target may hold any bytes (also on APFS);
/// only EILSEQ skips, any other setup error fails.
#[test]
fn r6_fix4_a_dangling_data_link_never_acts_on_its_lossy_sibling() {
    let t = Tmp::new("r6f4dangle");
    let r = real(&t);
    let sib = format!("{r}/d\u{FFFD}");
    let plain = format!("{r}/plain");
    for d in [&sib, &plain] {
        mkdir(d);
        file(&format!("{d}/f.1"));
    }
    let target = Path::new(&r).join(std::ffi::OsStr::from_bytes(b"d\xff"));
    match std::os::unix::fs::symlink(&target, format!("{r}/link")) {
        Ok(()) => {}
        Err(e) if e.raw_os_error() == Some(92) || e.raw_os_error() == Some(84) => {
            eprintln!("r6 fix4: this file system refuses such a link target (EILSEQ)");
            return;
        }
        Err(e) => panic!("{e}"),
    }
    age_all(&r);
    // the files name is valid and old: through the wrong root it would be deleted
    let cfg =
        json!({"rules": [{"id": "own", "type": "own_files", "files": ["f.1"], "slot_dir": 5}]});
    let lines = pass(&r, cfg.clone(), &format!("{r}/link"), &Fake::default());
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].starts_with("KEEP rule=- path=")
            && lines[0].contains(
                " guard=refused: the data folder cannot be opened without following a link (FileNotFoundError)"
            ),
        "{lines:?}"
    );
    assert!(
        exists(&format!("{sib}/f.1")),
        "the sibling's old file stays"
    );
    // R6 fix 6: the refusal is in memory only, also with an explicit log file (pass() names {r}/deletes.log)
    assert!(
        lines[0].ends_with(&format!("{NOTE} machine=m1 v=1")),
        "{lines:?}"
    );
    assert!(
        !exists(&format!("{r}/deletes.log")),
        "the explicit log file gets no line"
    );
    // the same rule on a plain folder deletes the same old file: the candidate is real
    let lines = pass(&r, cfg, &plain, &Fake::default());
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with(&format!("DELETE rule=own path={plain}/f.1 "))),
        "{lines:?}"
    );
}

/// R6 fix 4 item 2: the configured path is opened once (a link on the way is followed), and its canonical path,
/// checked against the fd, is the path of every line; the old slot is deleted through the fd.
#[test]
fn r6_fix4_a_data_link_is_verified_and_logged_by_its_real_path() {
    let t = Tmp::new("r6f4link");
    let r = real(&t);
    mkdir(&format!("{r}/real/evidence/01"));
    file(&format!("{r}/real/evidence/01/x"));
    std::os::unix::fs::symlink(format!("{r}/real"), format!("{r}/link")).unwrap();
    age_all(&r);
    let cfg = json!({"rules": [{"id": "own", "type": "own_files", "files": "x"}]});
    let lines = pass(&r, cfg, &format!("{r}/link"), &Fake::default());
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(
        lines[0].starts_with(&format!(
            "KEEP rule=own path={r}/real guard=refused: files is not a list of names"
        )),
        "{lines:?}"
    );
    assert!(
        lines[1].starts_with(&format!("DELETE rule=own path={r}/real/evidence/01 bytes=")),
        "{lines:?}"
    );
    assert!(!exists(&format!("{r}/real/evidence/01")));
}

/// R6 fix 4 item 4 (case-insensitive APFS): a data path spelled in another case than the disk is the same folder
/// (same st_dev, st_ino): it is not refused, an old slot is deleted, and the lines show the canonical path. On a
/// case-sensitive volume the other spelling does not exist: skipped.
#[test]
fn r6_fix4_a_data_path_in_another_case_still_deletes() {
    let t = Tmp::new("r6f4case");
    let r = real(&t);
    mkdir(&format!("{r}/Data/evidence/01"));
    file(&format!("{r}/Data/evidence/01/x"));
    if !exists(&format!("{r}/dATA")) {
        eprintln!("r6 fix4: this volume is case-sensitive; the case cannot occur here");
        return;
    }
    age_all(&r);
    let cfg = json!({"rules": [{"id": "own", "type": "own_files"}]});
    let lines = pass(&r, cfg, &format!("{r}/dATA"), &Fake::default());
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].starts_with(&format!("DELETE rule=own path={r}/Data/evidence/01 bytes=")),
        "{lines:?}"
    );
    assert!(!exists(&format!("{r}/Data/evidence/01")));
}

/// R6 fix 4 items 5 and 6 (Linux: raw name bytes): slot names are sorted and matched on Python's code points (a
/// byte that is not UTF-8 is U+DC80 + byte), so a pattern range over the surrogates matches and `0\udcff` comes
/// before `0￿`; a path is written from its bytes: one `\udcXX` both bare and inside JSON quotes (Python's
/// json.dumps), in the lines and in deletes.log.
#[test]
fn r6_fix4_raw_slot_names_sort_match_and_log_as_python() {
    let t = Tmp::new("r6f4raw");
    let r = real(&t);
    let ev = format!("{r}/data/evidence");
    mkdir(&ev);
    if !bad_name(&ev) {
        eprintln!(
            "r6 fix4: this file system refuses names that are not UTF-8 (APFS); the case cannot occur here"
        );
        return;
    }
    std::fs::remove_file(Path::new(&ev).join(std::ffi::OsStr::from_bytes(b"\xff"))).unwrap();
    for name in [&b"0\xef\xbf\xbf"[..], b"0\xff", b"a b\xff"] {
        std::os::unix::fs::symlink(&r, Path::new(&ev).join(std::ffi::OsStr::from_bytes(name)))
            .unwrap();
    }
    std::fs::create_dir(Path::new(&ev).join(std::ffi::OsStr::from_bytes(b"1\xff"))).unwrap();
    age_all(&r);
    let cfg = json!({"rules": [
        {"id": "sorted", "type": "own_files", "slot_pattern": "0*"},
        {"id": "range", "type": "own_files", "slot_pattern": "1[\u{d7ff}-\u{e000}]"},
        {"id": "quoted", "type": "own_files", "slot_pattern": "a*"},
    ]});
    let lines = pass(&r, cfg, &format!("{r}/data"), &Fake::default());
    let want = vec![
        format!("KEEP rule=sorted path={ev}/0\\udcff guard=refused: slot is a link machine=m1 v=1"),
        format!(
            "KEEP rule=sorted path={ev}/0\u{ffff} guard=refused: slot is a link machine=m1 v=1"
        ),
        format!(
            "KEEP rule=range path={ev}/1\\udcff guard=refused: slot name is not UTF-8 text (this port never \
             deletes it) machine=m1 v=1"
        ),
        format!(
            "KEEP rule=quoted path=\"{ev}/a b\\udcff\" guard=refused: slot is a link machine=m1 v=1"
        ),
    ];
    assert_eq!(lines, want);
    let log = String::from_utf8(std::fs::read(format!("{r}/deletes.log")).unwrap()).unwrap();
    let logged: Vec<String> = log.lines().map(|l| l[20..].to_string()).collect();
    assert_eq!(logged, want, "the log file holds the same text");
}

/// A pass with the DEFAULT deletes.log (MM_DATA = `data`): the lines and the errors.
type Outcome = (Vec<String>, Vec<(Value, String)>, Option<mm_jobs::JobError>);

/// A pass with the DEFAULT deletes.log (MM_DATA = `data`): the lines, the errors, and the error of a failed pass.
fn pass_default(cfg: Value, data: &str) -> Outcome {
    mm_base::paths::set_env("MM_DATA", data);
    let fake = Fake::default();
    let ctx = Ctx::new(&fake, cfg.as_object().unwrap().clone(), &[], Some(data)).unwrap();
    let mut s = Settings::defaults();
    s.set("deletes.lsof_timeout_s", json!(60));
    let opts = RunOpts {
        enabled: Some(true),
        now: Some(mm_base::time::now()),
        procs: Some(Box::new(|| Some(Vec::new()))),
        live_spec: Some(Map::new()),
        mid: Some("m1".into()),
        ..RunOpts::default()
    };
    let mut r = Run::new(&s, &ctx, &fake, opts).unwrap();
    let failed = r.all(None).err();
    let lines = r.lines.iter().map(|l| l[20..].to_string()).collect();
    (lines, r.errors.clone(), failed)
}

/// R6 fix 5 item 2: the default deletes.log is written and rotated only through the verified data-folder fd. A
/// refused folder gets no file at all (its lines stay in the result and say so); a log that is a link is never
/// followed, and that failed append is one error, not a second KEEP line. (One test: MM_DATA is process-wide.)
#[test]
fn r6_fix5_the_default_log_goes_only_through_the_verified_folder() {
    let t = Tmp::new("r6f5log");
    let r = real(&t);
    let cfg = json!({"rules": [{"id": "own", "type": "own_files"}]});
    // (b) a refused folder: no deletes.log is made there, the line says it is not in deletes.log
    let bad = format!("{r}/d\u{FFFD}");
    mkdir(&format!("{bad}/evidence/01"));
    // (a) rotation through the fd: an old log over the limit moves to deletes.log.1
    let good = format!("{r}/data");
    mkdir(&format!("{good}/evidence/01"));
    std::fs::write(
        format!("{good}/deletes.log"),
        vec![b'x'; usize::try_from(mm_base::fs::LOG_MAX_BYTES).unwrap() + 1],
    )
    .unwrap();
    // (c) a log that is a link: never followed
    let linked = format!("{r}/linked");
    mkdir(&format!("{linked}/evidence/01"));
    std::os::unix::fs::symlink(format!("{r}/outside.log"), format!("{linked}/deletes.log"))
        .unwrap();
    age_all(&r);

    let (lines, errors, failed) = pass_default(cfg.clone(), &bad);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("guard=refused: the data folder's path holds U+FFFD")
            && lines[0].ends_with(&format!("{NOTE} machine=m1 v=1")),
        "{lines:?}"
    );
    assert!(errors.is_empty(), "{errors:?}");
    // R6 fix 6: the refused root fails the pass (Python raises)
    assert_eq!(failed.map(|e| e.class), Some(ROOT_REFUSED.to_string()));
    assert!(!exists(&format!("{bad}/deletes.log")));
    let lossy_sibling = std::fs::read_dir(&r).unwrap().count();

    let (lines, errors, failed) = pass_default(cfg.clone(), &good);
    assert!(
        errors.is_empty() && failed.is_none(),
        "{errors:?} {failed:?}"
    );
    assert!(
        lines[0].starts_with(&format!("DELETE rule=own path={good}/evidence/01 ")),
        "{lines:?}"
    );
    assert_eq!(
        std::fs::metadata(format!("{good}/deletes.log.1"))
            .unwrap()
            .len(),
        mm_base::fs::LOG_MAX_BYTES + 1,
        "rotated"
    );
    let log = std::fs::read_to_string(format!("{good}/deletes.log")).unwrap();
    assert_eq!(log.lines().count(), lines.len(), "{log}");
    assert!(log.contains("DELETE rule=own"));

    let (lines, errors, failed) = pass_default(cfg, &linked);
    assert!(
        failed.is_none(),
        "a failed append is no failed pass: {failed:?}"
    );
    assert_eq!(lines.len(), 1, "no 'rule failed' line: {lines:?}");
    assert!(
        lines[0].starts_with(&format!("DELETE rule=own path={linked}/evidence/01 ")),
        "{lines:?}"
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].0, json!("deletes.log"));
    assert!(errors[0].1.starts_with("not written: "), "{errors:?}");
    assert!(
        !exists(&format!("{r}/outside.log")),
        "the link is never followed"
    );
    assert_eq!(
        std::fs::read_dir(&r).unwrap().count(),
        lossy_sibling,
        "nothing new beside the folders"
    );
}

/// R6 fix 6 item 4: the default log's writer never blocks on a FIFO and never writes or rotates a file with more
/// than one link (its other name would get the lines); a plain file is written and rotated.
#[test]
fn r6_fix6_the_log_writer_takes_only_a_plain_file() {
    let t = Tmp::new("r6f6log");
    let r = real(&t);
    let d = Dir::open(&r).unwrap();
    // a FIFO (no reader): an error at once, never a wait
    let st = std::process::Command::new("mkfifo")
        .arg(format!("{r}/fifo.log"))
        .status()
        .unwrap();
    assert!(st.success());
    assert!(d.append_line("fifo.log", "x", 1 << 20).is_err());
    // a hard-linked file: an error, the other name unchanged
    file(&format!("{r}/other"));
    std::fs::hard_link(format!("{r}/other"), format!("{r}/linked.log")).unwrap();
    assert!(d.append_line("linked.log", "x", 1 << 20).is_err());
    assert_eq!(
        std::fs::read_to_string(format!("{r}/other")).unwrap(),
        "data"
    );
    // rotation: a hard-linked rotation target stops it, and nothing is written
    std::fs::write(format!("{r}/big.log"), "0123456789").unwrap();
    std::fs::hard_link(format!("{r}/other"), format!("{r}/big.log.1")).unwrap();
    assert!(d.append_line("big.log", "x", 4).is_err());
    assert_eq!(
        std::fs::read_to_string(format!("{r}/big.log")).unwrap(),
        "0123456789"
    );
    assert_eq!(
        std::fs::read_to_string(format!("{r}/other")).unwrap(),
        "data"
    );
    // a plain file: rotated over the limit, then written
    std::fs::remove_file(format!("{r}/big.log.1")).unwrap();
    d.append_line("big.log", "line", 4).unwrap();
    assert_eq!(
        std::fs::read_to_string(format!("{r}/big.log.1")).unwrap(),
        "0123456789"
    );
    assert_eq!(
        std::fs::read_to_string(format!("{r}/big.log")).unwrap(),
        "line\n"
    );
}

/// R6 fix 7 (A): the data folder is verified once at the START of the pass: on a missing root no rule runs at all,
/// also no rule of another type (here an old folder that the same rule deletes when the root is there).
#[test]
fn r6_fix7_no_rule_runs_on_a_missing_data_folder() {
    let t = Tmp::new("r6f7none");
    let r = real(&t);
    mkdir(&format!("{r}/root/old"));
    mkdir(&format!("{r}/data"));
    age_all(&r);
    let fake = Fake {
        lsof: Some(lsof(&r, false)),
        ..Fake::default()
    };
    let cfg = json!({"rules": [{"id": "f", "type": "folders", "roots": ["{t}/root"], "patterns": ["*"],
                                "age_minutes": 1}]});
    let lines = pass(&r, cfg.clone(), &format!("{r}/missing"), &fake);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].starts_with(&format!(
            "KEEP rule=- path={r}/missing guard=refused: the data folder cannot be opened"
        )) && lines[0].ends_with(&format!("{NOTE} machine=m1 v=1")),
        "{lines:?}"
    );
    assert!(
        exists(&format!("{r}/root/old")),
        "the folders rule never ran"
    );
    assert!(!exists(&format!("{r}/deletes.log")));
    // the control: with the data folder there, the same rule deletes it
    let lines = pass(&r, cfg, &format!("{r}/data"), &fake);
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with(&format!("DELETE rule=f path={r}/root/old "))),
        "{lines:?}"
    );
}

/// R6 fix 7 (B, C): a root that changes after the pass verified it is refused by own_files even for a rule
/// without an id (shown as `?`; never an ordinary rule failure), and a refused Run runs no rule again.
#[test]
fn r6_fix7_a_changed_root_fails_the_pass_without_an_id_and_stays_failed() {
    let t = Tmp::new("r6f7id");
    let r = real(&t);
    let data = format!("{r}/data");
    mkdir(&format!("{data}/evidence/01"));
    age_all(&r);
    let fake = Fake::default();
    let cfg = json!({"rules": [{"type": "own_files"}, {"id": "n", "type": "note", "note": "x"}]});
    let ctx = Ctx::new(&fake, cfg.as_object().unwrap().clone(), &[], Some(&data)).unwrap();
    let s = Settings::defaults();
    let opts = RunOpts {
        enabled: Some(true),
        now: Some(mm_base::time::now()),
        procs: Some(Box::new(|| Some(Vec::new()))),
        live_spec: Some(Map::new()),
        log_file: Some(Path::new(&r).join("deletes.log")),
        mid: Some("m1".into()),
        ..RunOpts::default()
    };
    let mut run = Run::new(&s, &ctx, &fake, opts).unwrap();
    run.ensure_root().unwrap();
    // the folder is swapped after the verification
    std::fs::rename(&data, format!("{r}/old-data")).unwrap();
    mkdir(&format!("{data}/evidence/01"));
    let e = run.all(None).unwrap_err();
    assert_eq!(e.class, ROOT_REFUSED, "{e:?}");
    assert_eq!(run.lines.len(), 1, "{:?}", run.lines);
    assert!(
        run.lines[0][20..].starts_with(&format!(
            "KEEP rule=? path={data} guard=refused: the data folder changed while it was opened"
        )),
        "{:?}",
        run.lines
    );
    assert!(exists(&format!("{data}/evidence/01")) && exists(&format!("{r}/old-data/evidence/01")));
    // C: the refused Run runs no rule again (the note rule never logs)
    let e2 = run.all(None).unwrap_err();
    assert_eq!(e2.class, ROOT_REFUSED);
    assert_eq!(run.lines.len(), 1, "{:?}", run.lines);
    assert!(!exists(&format!("{r}/deletes.log")), "nothing is written");
}
