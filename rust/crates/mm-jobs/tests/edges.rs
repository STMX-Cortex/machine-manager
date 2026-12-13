// SPDX-License-Identifier: Apache-2.0
//! The link and identity guards one by one (rule 48), in temporary folders: what the Python refuses, the Rust
//! refuses.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

mod common;

use std::os::unix::fs::symlink;

use common::{Tmp, set_mtime};
use mm_jobs::delete::{
    delete_entries, gitfile_check, link_refusal, old_cache_entries, read_path_file,
    untouched_simple,
};

#[test]
fn link_refusal_rules() {
    let t = Tmp::new("lr");
    std::fs::create_dir_all(t.path.join("a/b")).unwrap();
    std::fs::create_dir_all(t.path.join("out")).unwrap();
    symlink(t.path.join("a"), t.path.join("la")).unwrap();
    let real = std::fs::canonicalize(&t.path)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    // a plain path, and one that does not exist: nothing refused
    assert_eq!(link_refusal(&format!("{real}/a/b"), None), None);
    assert_eq!(link_refusal(&format!("{real}/a/none/x"), None), None);
    // a link of the user's anywhere on the way
    let la = format!("{real}/la/b");
    assert_eq!(link_refusal(&la, None), Some(format!("a link: {real}/la")));
    // a link owned by root (macOS /tmp, /var) is allowed
    if cfg!(target_os = "macos") {
        assert_eq!(link_refusal("/tmp", None), None);
    }
    // the real path must stay inside the root
    assert_eq!(
        link_refusal(&format!("{real}/a/b"), Some(&format!("{real}/a"))),
        None
    );
    let outside = link_refusal(&format!("{real}/out"), Some(&format!("{real}/a")));
    assert_eq!(
        outside,
        Some(format!("real path {real}/out is outside {real}/a"))
    );
}

#[test]
fn cache_entries_never_follow_a_swapped_link() {
    let t = Tmp::new("swap");
    let c = t.path.join("c");
    std::fs::create_dir_all(c.join("ab")).unwrap();
    std::fs::create_dir_all(t.path.join("victim")).unwrap();
    for (d, n) in [("ab", "old1"), ("ab", "old2")] {
        std::fs::write(c.join(d).join(n), "data").unwrap();
        set_mtime(&c.join(d).join(n), 1000.0);
    }
    std::fs::write(t.path.join("victim/old1"), "keep me").unwrap();
    let cs = c.to_string_lossy().into_owned();
    let mut links = Vec::new();
    let (files, bytes) =
        old_cache_entries(&cs, 60.0, 1_000_000.0, "[0-9a-f]{2}", Some(&mut links)).unwrap();
    assert_eq!((files.len(), bytes), (2, 8));
    // after the find, the entry folder becomes a link to a folder with the same names
    std::fs::remove_dir_all(c.join("ab")).unwrap();
    symlink(t.path.join("victim"), c.join("ab")).unwrap();
    let mut links = Vec::new();
    let (n, b) = delete_entries(&files, Some(&mut links));
    assert_eq!((n, b), (0, 0));
    assert_eq!(links, vec![c.join("ab").to_string_lossy().into_owned()]);
    assert!(t.path.join("victim/old1").exists());
    // the cache folder itself swapped for a link
    std::fs::remove_file(c.join("ab")).unwrap();
    std::fs::rename(&c, t.path.join("c-real")).unwrap();
    symlink(t.path.join("c-real"), &c).unwrap();
    let mut links = Vec::new();
    assert_eq!(delete_entries(&files, Some(&mut links)), (0, 0));
    assert_eq!(links, vec![cs.clone()]);
    // without a list (cachetrim): still nothing followed
    assert_eq!(delete_entries(&files, None), (0, 0));
}

#[test]
fn only_regular_old_files_go() {
    let t = Tmp::new("reg");
    let c = t.path.join("c");
    std::fs::create_dir_all(c.join("ab/sub")).unwrap();
    std::fs::write(c.join("ab/f"), "12345").unwrap();
    symlink("/etc/hosts", c.join("ab/l")).unwrap();
    for p in ["ab/f", "ab/l", "ab/sub"] {
        set_mtime(&c.join(p), 1000.0);
    }
    let (files, bytes) =
        old_cache_entries(&c.to_string_lossy(), 1.0, 1_000_000.0, "[0-9a-f]{2}", None).unwrap();
    assert_eq!(files.files, vec![c.join("ab/f")]);
    assert_eq!(bytes, 5);
    assert_eq!(delete_entries(&files, None), (1, 5));
    assert!(std::fs::symlink_metadata(c.join("ab/l")).is_ok());
    // a bad entry regex and a missing cache are the rule's error (the Python raises)
    assert!(old_cache_entries(&c.to_string_lossy(), 1.0, 1.0, "(", None).is_err());
    assert!(old_cache_entries(&t.join("none"), 1.0, 1.0, "..", None).is_err());
}

#[test]
fn gitfile_and_path_files() {
    let t = Tmp::new("gf");
    let tree = t.join("tree");
    std::fs::create_dir_all(&tree).unwrap();
    let gd: std::collections::BTreeSet<String> = ["/r/.git/worktrees/tree".to_string()].into();
    assert_eq!(gitfile_check(&tree, &gd).unwrap_err(), "no .git");
    std::fs::write(t.path.join("tree/.git"), "gitdir: /r/.git/worktrees/tree\n").unwrap();
    assert_eq!(gitfile_check(&tree, &gd).unwrap(), "/r/.git/worktrees/tree");
    std::fs::write(t.path.join("tree/.git"), "gitdir: /r/.git/worktrees/tree").unwrap();
    assert!(gitfile_check(&tree, &gd).is_ok());
    std::fs::write(
        t.path.join("tree/.git"),
        "gitdir: /r/.git/worktrees/tree\n\n",
    )
    .unwrap();
    assert_eq!(
        gitfile_check(&tree, &gd).unwrap_err(),
        ".git does not read exactly its listed gitdir"
    );
    std::fs::remove_file(t.path.join("tree/.git")).unwrap();
    std::fs::write(t.path.join("gitfile"), "gitdir: /r/.git/worktrees/tree\n").unwrap();
    symlink(t.path.join("gitfile"), t.path.join("tree/.git")).unwrap();
    assert_eq!(
        gitfile_check(&tree, &gd).unwrap_err(),
        ".git is a link, not a regular file"
    );
    assert_eq!(read_path_file(&t.join("tree/.git")), None);
    std::fs::remove_file(t.path.join("tree/.git")).unwrap();
    std::fs::create_dir(t.path.join("tree/.git")).unwrap();
    assert_eq!(
        gitfile_check(&tree, &gd).unwrap_err(),
        ".git is a folder, not a regular file"
    );
    // a FIFO is refused without waiting
    let fifo = t.path.join("fifo");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(read_path_file(&fifo.to_string_lossy()), None);
}

#[test]
fn untouched_simple_walk() {
    let t = Tmp::new("us");
    let p = t.path.join("d");
    std::fs::create_dir_all(p.join(".ssh")).unwrap();
    std::fs::create_dir_all(p.join("x")).unwrap();
    std::fs::write(p.join("x/f"), "1").unwrap();
    for q in ["d/.ssh", "d/x/f", "d/x", "d"] {
        set_mtime(&t.path.join(q), 1000.0);
    }
    let ps = p.to_string_lossy().into_owned();
    assert!(untouched_simple(&ps, 1.0, 1_000_000.0, &[".ssh".into()]));
    // a young file inside a skipped folder does not count; one elsewhere does
    std::fs::write(p.join(".ssh/k"), "1").unwrap();
    set_mtime(&p.join(".ssh"), 1000.0);
    set_mtime(&p, 1000.0);
    assert!(untouched_simple(
        &ps,
        1.0,
        mm_base::time::now() + 30.0,
        &[".ssh".into()]
    ));
    assert!(!untouched_simple(
        &ps,
        1.0,
        mm_base::time::now() + 30.0,
        &[]
    ));
    assert!(!untouched_simple(&t.join("none"), 1.0, 1.0, &[]));
}
