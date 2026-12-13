// SPDX-License-Identifier: Apache-2.0
//! The fixture of the worktree and cache hygiene tests (contract H1 sections 6-13, H2 section 14.3): the Rust form of
//! tests/test_hygiene_reclaim.py `ProfileBase` and `Base`, and of the helpers that test_hygiene_v2, v3, v5 and v7
//! share (`snapshot`, `tree_state`, the supervisor pass, the relative HOME).
//!
//! Each test makes a real git repository with real worktrees (git in the test), a temporary HOME and data folder
//! (`TempData`), its own profile file and a fake queue folder; locks are real flocks held by this process, and
//! processes that hold a tree are children the test starts and ends itself (`Kids`). The run's clock is 30 days
//! ahead of the files (`Hyg::now`), so a tree made by the test is STALE for it unless it is made fresh.
//!
//! `mm reclaim` runs in process through `api::hygiene` (contract 14.2), and as the `mm` program for the CLI cases.

use crate::api::hygiene as h;
use crate::{Kids, TempData, age, base_settings, now, read, real, s, script, write};
use mm_base::settings::Settings;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

pub use crate::api::hygiene::{QueueCall, Seams};

/// The receipt schema (section 4).
pub const SCHEMA: &str = "mm.reclaim-receipt.v1";
/// The receipt's keys (V2-12 adds "reason").
pub const RECEIPT_KEYS: [&str; 8] = [
    "schema",
    "time",
    "machine",
    "mode",
    "exit",
    "reason",
    "items",
    "freed_bytes",
];
/// A receipt item's keys.
pub const ITEM_KEYS: [&str; 6] = ["kind", "rule", "path", "verb", "reason", "bytes"];
/// The superseded marker of the tests' stale rules (ignored by the fixture repository's .gitignore, V2-17).
pub const MARKER: &str = "SUPERSEDED";
pub const GIT: &str = "/usr/bin/git";
pub const GIT_ENV: [(&str, &str); 5] = [
    ("GIT_AUTHOR_NAME", "t"),
    ("GIT_AUTHOR_EMAIL", "t@example.com"),
    ("GIT_COMMITTER_NAME", "t"),
    ("GIT_COMMITTER_EMAIL", "t@example.com"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
];
/// One supervisor tick with its deletes pass (git, du, lsof on a few small trees).
pub const STEP_LIMIT_S: f64 = 120.0;
/// The deletion alert names (test_hygiene_alerts.DELETE_NAMES).
pub const DELETE_NAMES: [&str; 5] = [
    "CLEANUP_LIST",
    "LINK_SKIPPED",
    "DELETES_FAILED",
    "STALE_WORKTREES",
    "CACHE_BLOAT",
];

// ------------------------------------------------------------------------------------------------ small helpers

/// `toml_value(v)` of test_hygiene_reclaim.py: a bool, number, text or list as TOML.
pub fn toml_value(v: &Value) -> String {
    match v {
        Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(_) => serde_json::to_string(v).unwrap(),
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(toml_value).collect::<Vec<_>>().join(", ")
        ),
        other => panic!("toml_value: {other}"),
    }
}

/// The SHA-256 of `data` (FIPS 180-4), for `h12` and the file hashes of `tree_state` (no hashing crate here).
pub fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut hs: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = hs;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, y) in hs.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 32];
    for (i, x) in hs.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

/// The hex SHA-256 of a text.
pub fn sha256_hex(data: &[u8]) -> String {
    sha256(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// `h12(text)`: the first 12 hex digits of the text's SHA-256 (the alert key suffix).
pub fn h12(text: &str) -> String {
    sha256_hex(text.as_bytes())[..12].to_string()
}

/// `tree_state(path)` / `snapshot(root, skip)`: {relative path: (kind, sha256 or link target)} of everything under
/// root except the folders in `skip` (compared as real paths); links are recorded, never followed.
pub fn snapshot(root: &Path, skip: &[&Path]) -> BTreeMap<String, (String, String)> {
    let skip: BTreeSet<PathBuf> = skip.iter().map(|p| real(p)).collect();
    let mut out = BTreeMap::new();
    fn walk(
        root: &Path,
        d: &Path,
        skip: &BTreeSet<PathBuf>,
        out: &mut BTreeMap<String, (String, String)>,
    ) {
        let mut names: Vec<PathBuf> = match fs::read_dir(d) {
            Ok(rd) => rd.flatten().map(|e| e.path()).collect(),
            Err(_) => return,
        };
        names.sort();
        for p in names {
            if skip.contains(&p) {
                continue;
            }
            let st = fs::symlink_metadata(&p).unwrap();
            let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
            if st.file_type().is_symlink() {
                let target = fs::read_link(&p).unwrap().to_string_lossy().into_owned();
                out.insert(rel, ("link".into(), target));
            } else if st.is_dir() {
                out.insert(rel, ("dir".into(), String::new()));
                walk(root, &p, skip, out);
            } else {
                out.insert(rel, ("file".into(), sha256_hex(&fs::read(&p).unwrap())));
            }
        }
    }
    walk(root, root, &skip, &mut out);
    out
}

/// `tree_state(path)`.
pub fn tree_state(path: &Path) -> BTreeMap<String, (String, String)> {
    snapshot(path, &[])
}

/// `reason_word(item)`: the stable reason word that starts an item's reason ("in_use: pid 12" -> "in_use").
pub fn reason_word(item: &Value) -> String {
    item["reason"]
        .as_str()
        .unwrap_or("")
        .chars()
        .take_while(|c| c.is_ascii_lowercase() || *c == '_')
        .collect()
}

/// `write(path, text)` of test_hygiene_v2.py (default text: 4096 x).
pub fn put(path: &Path, text: &str) -> PathBuf {
    write(path, text);
    path.to_path_buf()
}

/// 4096 bytes of x (the Python `write(path)` default).
pub fn x4096() -> String {
    "x".repeat(4096)
}

/// (st_dev, st_ino) of the path itself (lstat).
pub fn ident(p: &Path) -> (u64, u64) {
    let st = fs::symlink_metadata(p).unwrap_or_else(|e| panic!("lstat {}: {e}", p.display()));
    (st.dev(), st.ino())
}

/// The text between fixed parts: `holes(text, ["2 stale worktrees, ", " GB; ", " h)"])` gives the texts between
/// them, when text starts with the first part, holds the others in order, and ends with the last; else None.
pub fn holes<'t>(text: &'t str, lits: &[&str]) -> Option<Vec<&'t str>> {
    let (first, rest) = lits.split_first()?;
    let mut at = text.strip_prefix(first)?;
    let mut out = Vec::new();
    for (i, lit) in rest.iter().enumerate() {
        let last = i + 1 == rest.len();
        let k = if last {
            if !at.ends_with(lit) {
                return None;
            }
            at.len() - lit.len()
        } else {
            at.find(lit)?
        };
        out.push(&at[..k]);
        at = &at[k + lit.len()..];
    }
    Some(out)
}

/// A number as `\d+(\.\d+)?` text whose value is `want`.
pub fn num_is(text: &str, want: f64) -> bool {
    !text.is_empty()
        && text.chars().all(|c| c.is_ascii_digit() || c == '.')
        && text.parse::<f64>().is_ok_and(|v| v == want)
}

/// JSON values equal, numbers by kind (int or float) and value (PORT.md, Tests).
pub fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            mm_base::pyjson::is_int(x) == mm_base::pyjson::is_int(y)
                && x.as_f64().zip(y.as_f64()).is_some_and(|(p, q)| p == q)
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

/// The value is a JSON int (not a float).
pub fn is_int(v: &Value) -> bool {
    v.is_number() && mm_base::pyjson::value_is_int(v)
}

/// The value is a JSON float (a number written with `.`, `e` or `E`).
pub fn is_float(v: &Value) -> bool {
    v.is_number() && !mm_base::pyjson::value_is_int(v)
}

/// Owned texts of paths.
pub fn paths(ps: &[&Path]) -> Vec<String> {
    ps.iter().map(|p| s(p)).collect()
}

/// An open file that holds an exclusive flock (non-blocking), after writing `first_line` into it.
pub fn flock_file(p: &Path, first_line: &str) -> fs::File {
    fs::write(p, first_line).unwrap();
    let f = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(p)
        .unwrap();
    rustix::fs::flock(&f, rustix::fs::FlockOperation::NonBlockingLockExclusive)
        .unwrap_or_else(|e| panic!("flock {}: {e}", p.display()));
    f
}

/// `/bin/cp -RPp src dst` (shutil.copytree(src, dst, symlinks=True) with the times kept).
pub fn copy_tree(src: &Path, dst: &Path) {
    let ok = Command::new("/bin/cp")
        .arg("-RPp")
        .arg(src)
        .arg(dst)
        .status()
        .unwrap()
        .success();
    assert!(ok, "cp -RPp {} {}", src.display(), dst.display());
}

/// `os.symlink(target, link)`.
pub fn symlink(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

/// `os.rename(a, b)`.
pub fn rename(a: &Path, b: &Path) {
    fs::rename(a, b).unwrap_or_else(|e| panic!("rename {} {}: {e}", a.display(), b.display()));
}

/// Why the in-use check cannot run on this host (R2: lsof on macOS, /proc on Linux), or None.
pub fn inuse_tool_missing() -> Option<String> {
    if cfg!(target_os = "macos") {
        let found = ["/usr/sbin/lsof", "/usr/bin/lsof"]
            .iter()
            .any(|p| Path::new(p).exists());
        (!found).then(|| "lsof is not installed on this host".to_string())
    } else {
        (!Path::new("/proc/self/fd").is_dir())
            .then(|| "/proc is not mounted on this host".to_string())
    }
}

/// The receipt's items.
pub fn items(r: &Value) -> Vec<Value> {
    r["items"].as_array().cloned().unwrap_or_default()
}

/// Any item with this verb.
pub fn any_verb(r: &Value, verb: &str) -> bool {
    items(r).iter().any(|i| i["verb"] == verb)
}

/// The items with one of these verbs.
pub fn with_verbs(r: &Value, verbs: &[&str]) -> Vec<Value> {
    items(r)
        .into_iter()
        .filter(|i| verbs.iter().any(|v| i["verb"] == *v))
        .collect()
}

/// The receipt's top-level reason ("" when null).
pub fn reason_of(r: &Value) -> String {
    r["reason"].as_str().unwrap_or("").to_string()
}

/// The text starts with the word (followed by a non-word character or its end): Python `^word\b`.
pub fn starts_word(text: &str, word: &str) -> bool {
    text.strip_prefix(word).is_some_and(|rest| {
        rest.chars()
            .next()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
    })
}

/// The exit code of a receipt.
pub fn exit_of(r: &Value) -> i64 {
    r["exit"].as_i64().unwrap_or_else(|| panic!("no exit: {r}"))
}

/// The receipt as text (Python `json.dumps(r)`, for `assertIn(word, json.dumps(r))`).
pub fn dumps(v: &Value) -> String {
    serde_json::to_string(v).unwrap()
}

/// A calm sampler (test_hygiene_alerts.calm).
pub fn calm() -> crate::api::supervisor::Sampler {
    Box::new(|t| crate::sample_of(&[], t))
}

// ------------------------------------------------------------------------------------------------ one run

/// The arguments of `run_h` (test_hygiene_reclaim.Base.run_h): Default is a dry run of the fixture's profile with
/// the fixture's settings on the fixture's clock, on the real outside world.
#[derive(Default)]
pub struct Go<'a> {
    pub apply: bool,
    pub paths: Vec<String>,
    pub settings: Option<Settings>,
    pub now: Option<f64>,
    pub profile: Option<Map<String, Value>>,
    pub seams: Seams<'a>,
    pub out: Option<&'a dyn mm_jobs::Outside>,
}

impl std::fmt::Debug for Go<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Go")
            .field("apply", &self.apply)
            .field("paths", &self.paths)
            .finish_non_exhaustive()
    }
}

/// Puts HOME (and the current folder) back when dropped.
#[derive(Debug)]
pub struct HomeGuard {
    home: Option<String>,
    cwd: Option<PathBuf>,
}

impl Drop for HomeGuard {
    fn drop(&mut self) {
        if let Some(c) = &self.cwd {
            let _ = std::env::set_current_dir(c);
        }
        if let Some(home) = &self.home {
            mm_base::paths::set_env("HOME", home);
        }
    }
}

/// HOME = home (mm-base's override) and, when given, the current folder = cwd, until the guard is dropped
/// (`mock.patch.dict(os.environ, {"HOME": home})` and `os.chdir(cwd)` of the Python tests).
pub fn home_in(home: &str, cwd: Option<&Path>) -> HomeGuard {
    let g = HomeGuard {
        home: mm_base::paths::env_var("HOME"),
        cwd: cwd.map(|_| std::env::current_dir().unwrap()),
    };
    if let Some(c) = cwd {
        std::env::set_current_dir(c).unwrap();
    }
    mm_base::paths::set_env("HOME", home);
    g
}

// ------------------------------------------------------------------------------------------------ the fixture

/// test_hygiene_reclaim.ProfileBase / Base: the data folder, the profile parts, the repository, the queue.
pub struct Hyg {
    pub td: TempData,
    /// The test's real root folder.
    pub base: PathBuf,
    pub repo: PathBuf,
    pub trees: PathBuf,
    pub q: PathBuf,
    pub log: PathBuf,
    pub receipt_file: PathBuf,
    /// The `[[deletes.cleanup]]` rules (JSON objects in key order).
    pub rules: Vec<Value>,
    /// The `[hygiene]` table.
    pub hygiene: Map<String, Value>,
    pub protected_roots: Vec<String>,
    /// The run's clock: 30 days after the files the test makes.
    pub now: f64,
    /// The supervisor's clock (SupervisorPass: the real clock + 60 s).
    pub t: Arc<Mutex<f64>>,
    locks: Arc<Mutex<Vec<fs::File>>>,
    pub kids: Mutex<Kids>,
}

impl std::fmt::Debug for Hyg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hyg")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl Hyg {
    /// `ProfileBase.setUp`: no repository (T25, T26 build on this alone).
    pub fn profile_base(name: &str) -> Hyg {
        let td = TempData::new(name);
        mm_base::paths::set_env("MM_CODE", &s(&crate::code_dir()));
        let base = real(&td.root);
        let repo = base.join("repo");
        let trees = base.join("trees");
        fs::create_dir_all(&trees).unwrap();
        let q = td.queue_dir(3);
        let log = td.data.join("deletes.log");
        let receipt_file = td.data.join("state").join("reclaim-last.json");
        let mut hy = Hyg {
            td,
            base,
            repo,
            trees,
            q,
            log,
            receipt_file,
            rules: Vec::new(),
            hygiene: Map::new(),
            protected_roots: vec!["{data}/repo".into()],
            now: now() + 30.0 * crate::DAY,
            t: Arc::new(Mutex::new(now() + 60.0)),
            locks: Arc::new(Mutex::new(Vec::new())),
            kids: Mutex::new(Kids::default()),
        };
        hy.rules = vec![hy.rule(&[])];
        hy
    }

    /// `Base.setUp`: a repository with a main branch of one commit (.gitignore: the marker, .records/, ignored/).
    pub fn new(name: &str) -> Hyg {
        let hy = Hyg::profile_base(name);
        hy.git_in(&hy.base, &["init", "-q", "-b", "main", &s(&hy.repo)]);
        write(
            &hy.repo.join(".gitignore"),
            format!("{MARKER}\n.records/\nignored/\n"),
        );
        write(&hy.repo.join("f"), "one\n");
        hy.git(&["add", ".gitignore", "f"]);
        hy.git(&["commit", "-q", "-m", "fixture"]);
        hy
    }

    /// `rule(**over)`: the stale rule W1 (repo, roots [trees], merged_into main, stale_hours 24); a Null value
    /// drops the key.
    pub fn rule(&self, over: &[(&str, Value)]) -> Value {
        let mut r = Map::new();
        r.insert("id".into(), json!("W1"));
        r.insert("type".into(), json!("git_worktrees"));
        r.insert("repo".into(), json!(s(&self.repo)));
        r.insert("roots".into(), json!([s(&self.trees)]));
        r.insert("merged_into".into(), json!("main"));
        r.insert("stale_hours".into(), json!(24));
        for (k, v) in over {
            r.insert((*k).to_string(), v.clone());
        }
        r.retain(|_, v| !v.is_null());
        Value::Object(r)
    }

    /// `cache_rule(cid, path, **over)` of test_hygiene_v2.Base.
    pub fn cache_rule(&self, cid: &str, path: &str, over: &[(&str, Value)]) -> Value {
        let mut r = Map::new();
        r.insert("id".into(), json!(cid));
        r.insert("type".into(), json!("caches"));
        r.insert("paths".into(), json!([path]));
        r.insert("max_gb".into(), json!(0.000001));
        r.insert("protected".into(), json!(false));
        r.insert("queue_independent".into(), json!(false));
        r.insert("min_age_hours".into(), json!(1));
        for (k, v) in over {
            r.insert((*k).to_string(), v.clone());
        }
        r.retain(|_, v| !v.is_null());
        Value::Object(r)
    }

    /// `profile_text()`: the test profile with this test's protected roots, rules and [hygiene] table.
    pub fn profile_text(&self) -> String {
        let mut text = read(&crate::profile_file());
        let old = "protected_roots = [\"{data}/repo\"]\n";
        assert!(text.contains(old), "the test profile holds {old}");
        let roots: Vec<Value> = self.protected_roots.iter().map(|r| json!(r)).collect();
        text = text.replacen(
            old,
            &format!("protected_roots = {}\n", toml_value(&Value::Array(roots))),
            1,
        );
        for r in &self.rules {
            text.push_str("\n[[deletes.cleanup]]\n");
            for (k, v) in r.as_object().unwrap() {
                text.push_str(&format!("{k} = {}\n", toml_value(v)));
            }
        }
        if !self.hygiene.is_empty() {
            text.push_str("\n[hygiene]\n");
            for (k, v) in &self.hygiene {
                text.push_str(&format!("{k} = {}\n", toml_value(v)));
            }
        }
        text
    }

    /// `write_profile(text=None)`: base/profile.toml; MM_PROFILE names it.
    pub fn write_profile(&self) -> PathBuf {
        self.write_profile_text(&self.profile_text())
    }

    pub fn write_profile_text(&self, text: &str) -> PathBuf {
        let p = self.base.join("profile.toml");
        fs::write(&p, text).unwrap();
        self.td.use_profile(&p);
        p
    }

    /// `profile()`: `mmcore.load_profile(write_profile())`.
    pub fn profile(&self) -> Map<String, Value> {
        let p = self.write_profile();
        mm_base::profile::load_profile(Some(&p)).unwrap_or_else(|e| panic!("load_profile: {e:?}"))
    }

    /// `settings(**over)`: base_settings with hygiene.apply_enabled true.
    pub fn settings(&self, over: &[(&str, Value)]) -> Settings {
        let mut all: Vec<(&str, Value)> = vec![("hygiene.apply_enabled", json!(true))];
        all.extend(over.iter().cloned());
        base_settings(&all)
    }

    // ---- git and the fixture

    /// `git(*args, cwd=None)`: /usr/bin/git -C cwd|repo ARGS, which must succeed; its stdout.
    pub fn git(&self, args: &[&str]) -> String {
        self.git_in(&self.repo, args)
    }

    pub fn git_in(&self, cwd: &Path, args: &[&str]) -> String {
        let (code, out, err) = self.git_check(cwd, args);
        assert_eq!(code, 0, "git {args:?}: {err}");
        out
    }

    /// git without the check: (exit code, stdout, stderr).
    pub fn git_check(&self, cwd: &Path, args: &[&str]) -> (i32, String, String) {
        let o = Command::new(GIT)
            .arg("-C")
            .arg(cwd)
            .args(args)
            .envs(mm_base::paths::env_overrides())
            .envs(GIT_ENV)
            .output()
            .unwrap();
        (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    }

    /// `add_tree(name, fresh=False, path=None)`: a clean worktree on its own new branch at trees/<name> (or path);
    /// fresh: its times are one minute before the run's clock.
    pub fn add_tree(&self, name: &str, fresh: bool, path: Option<&Path>) -> PathBuf {
        let p = path.map_or_else(|| self.trees.join(name), Path::to_path_buf);
        self.git(&["worktree", "add", "-q", "-b", name, &s(&p)]);
        if fresh {
            age(&p, self.now - 60.0);
        }
        p
    }

    /// `add_tree(name)`: an old (STALE) tree at trees/<name>.
    pub fn tree(&self, name: &str) -> PathBuf {
        self.add_tree(name, false, None)
    }

    /// `commit_in(tree, name)`: one commit on the tree's own branch (unmerged).
    pub fn commit_in(&self, tree: &Path, name: &str) {
        write(&tree.join(name), "work on the side\n");
        self.git_in(tree, &["add", name]);
        self.git_in(tree, &["commit", "-q", "-m", "side work"]);
    }

    /// `listed()`: the paths `git worktree list --porcelain` shows.
    pub fn listed(&self) -> BTreeSet<String> {
        self.git(&["worktree", "list", "--porcelain"])
            .lines()
            .filter_map(|l| l.strip_prefix("worktree ").map(String::from))
            .collect()
    }

    pub fn branch_exists(&self, name: &str) -> bool {
        let r = format!("refs/heads/{name}");
        self.git_check(&self.repo, &["show-ref", "--verify", "--quiet", &r])
            .0
            == 0
    }

    /// `assert_untouched(path)`: the tree still exists and git still lists it.
    pub fn assert_untouched(&self, path: &Path) {
        assert!(path.is_dir(), "removed: {}", path.display());
        assert!(
            self.listed().contains(&s(path)),
            "git no longer lists {}",
            path.display()
        );
    }

    // ---- the run

    /// `run_h(...)`: `mmhygiene.run` with the fixture's log and receipt files; checks schema and mode.
    pub fn run_h(&self, g: Go<'_>) -> Value {
        let prof = match g.profile {
            Some(p) => p,
            None => self.profile(),
        };
        let st = match g.settings {
            Some(x) => x,
            None => self.settings(&[]),
        };
        let opts = h::RunOpts {
            apply: g.apply,
            paths: g.paths,
            allow_dirty: false,
            now: Some(g.now.unwrap_or(self.now)),
            log_file: Some(self.log.clone()),
            receipt_file: Some(self.receipt_file.clone()),
            seams: g.seams,
        };
        let r = Value::Object(h::run(&prof, &st, &opts, g.out));
        assert_eq!(r["schema"], SCHEMA, "{r}");
        assert_eq!(r["mode"], if g.apply { "apply" } else { "dry-run" }, "{r}");
        r
    }

    /// A dry run with the defaults.
    pub fn dry(&self) -> Value {
        self.run_h(Go::default())
    }

    /// An apply run naming these paths.
    pub fn apply(&self, ps: &[&Path]) -> Value {
        self.run_h(Go {
            apply: true,
            paths: paths(ps),
            ..Default::default()
        })
    }

    /// `mmhygiene.scan(profile, settings, now)`.
    pub fn scan(&self, st: Option<Settings>, now: Option<f64>) -> Value {
        let st = st.unwrap_or_else(|| self.settings(&[]));
        Value::Object(h::scan(&self.profile(), &st, now.unwrap_or(self.now)))
    }

    /// `item(receipt, path)`: the one item of that path.
    pub fn item(&self, r: &Value, path: &Path) -> Value {
        let p = s(path);
        let got: Vec<Value> = items(r).into_iter().filter(|i| i["path"] == p).collect();
        assert_eq!(got.len(), 1, "one item for {p} in {}", r["items"]);
        got.into_iter().next().unwrap()
    }

    /// `assert_keep(receipt, path, word)`.
    pub fn assert_keep(&self, r: &Value, path: &Path, word: &str) -> Value {
        let it = self.item(r, path);
        assert_eq!(
            (it["verb"].as_str().unwrap_or(""), reason_word(&it).as_str()),
            ("KEEP", word),
            "{it}"
        );
        it
    }

    /// `keep_words(receipt, path)` of test_hygiene_v3: the item is KEEP; its reason word.
    pub fn keep_word(&self, r: &Value, path: &Path) -> String {
        let it = self.item(r, path);
        assert_eq!(it["verb"], "KEEP", "{it}");
        reason_word(&it)
    }

    /// `items_under(receipt, folder)`.
    pub fn items_under(&self, r: &Value, folder: &Path) -> Vec<Value> {
        let f = s(folder);
        let pre = format!("{f}/");
        items(r)
            .into_iter()
            .filter(|i| {
                let p = i["path"].as_str().unwrap_or("");
                p == f || p.starts_with(&pre)
            })
            .collect()
    }

    // ---- locks, scripts, child processes

    /// `hold_lock(name, first_line)`: queue/<name> with that first line, held by an exclusive flock of this process
    /// until the test ends.
    pub fn hold_lock(&self, name: &str, first_line: &str) -> PathBuf {
        let p = self.q.join(name);
        let f = flock_file(&p, first_line);
        self.locks.lock().unwrap().push(f);
        p
    }

    /// `hold_lock(".slot.N")` with the default first line.
    pub fn hold_slot(&self, name: &str) -> PathBuf {
        self.hold_lock(name, "S 4242 fixture-job\n")
    }

    /// The fixture's lock list (a thread that takes a lock keeps its file there).
    pub fn lock_keeper(&self) -> Arc<Mutex<Vec<fs::File>>> {
        Arc::clone(&self.locks)
    }

    /// `script(name, body)`: base/bin/<name>, "#!/bin/sh\n" + body, mode 0700.
    pub fn script(&self, name: &str, body: &str) -> PathBuf {
        script(
            &self.base.join("bin").join(name),
            &format!("#!/bin/sh\n{body}"),
        )
    }

    /// `holds(doc, keys)` of test_hygiene_v2: holds.json with this text, and the [hygiene] keys that read it.
    pub fn holds_text(&mut self, text: &str, keys: &[&str]) -> PathBuf {
        let p = self.base.join("holds.json");
        fs::write(&p, text).unwrap();
        self.hygiene.insert("holds_files".into(), json!([s(&p)]));
        self.hygiene.insert("holds_keys".into(), json!(keys));
        p
    }

    /// `holds(doc)` with the keys evidence_roots and never_touch.
    pub fn holds(&mut self, doc: &Value) -> PathBuf {
        self.holds_text(
            &serde_json::to_string(doc).unwrap(),
            &["evidence_roots", "never_touch"],
        )
    }

    /// The [hygiene] table from pairs.
    pub fn set_hygiene(&mut self, pairs: &[(&str, Value)]) {
        self.hygiene = crate::obj(pairs);
    }

    // ---- the mm program

    /// `self.mm(*args)`: the mm program on this data folder (fixture environment, PATH /usr/bin:/bin):
    /// (exit code, stdout, stderr). `exe` is the test binary's `env!("CARGO_BIN_EXE_mm-r6-jobs-fixture")`.
    pub fn mm(&self, exe: &str, args: &[&str]) -> (i32, String, String) {
        let o = Command::new(exe)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .envs(mm_base::paths::env_overrides())
            .env("MM_TEST_CHECK_READINGS", "empty")
            .current_dir(&self.base)
            .args(args)
            .output()
            .unwrap();
        (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    }

    /// `mm_settings(**over)`: settings.toml with the machine values and these overrides.
    pub fn mm_settings(&self, over: &[(&str, Value)]) {
        self.td.write_settings(over);
    }

    /// The `E_PROFILE ` lines of `mm check` on the fixture profile (T25 `errors()`), and the profile path.
    pub fn check_errors(&self, exe: &str) -> (PathBuf, Vec<String>) {
        let p = self.write_profile();
        let (_, out, _) = self.mm(exe, &["check"]);
        let errs = out
            .lines()
            .filter(|l| l.starts_with("E_PROFILE "))
            .map(String::from)
            .collect();
        (p, errs)
    }

    // ---- the supervisor pass (test_hygiene_v2.SupervisorPass)

    /// `supervise_settings(**over)`: act mode, deletes on, the cleanup list every hour.
    pub fn supervise_settings(&self, over: &[(&str, Value)]) {
        let mut all: Vec<(&str, Value)> = vec![
            ("mode.observe", json!(false)),
            ("deletes.enabled", json!(true)),
            ("deletes.cleanup_list_hours", json!(1)),
        ];
        for (k, v) in over {
            all.retain(|(key, _)| key != k);
            all.push((k, v.clone()));
        }
        self.td.write_settings(&all);
    }

    /// `supervise(ticks=2)` on the fixture's profile.
    pub fn supervise(&self) {
        let prof = self.profile();
        self.supervise_with(&prof);
    }

    /// `supervise(ticks=2)` on this profile: the supervisor's own ticks with its slow jobs on the fixture's clock;
    /// each tick's deletes pass ends before the next tick; the clock moves 5 s per tick.
    pub fn supervise_with(&self, prof: &Map<String, Value>) {
        use crate::api::supervisor::{Opts, Supervisor};
        let clock = Arc::clone(&self.t);
        let mut sup = Supervisor::new(
            prof,
            Opts {
                clock: Some(Box::new(move || *clock.lock().unwrap())),
                sampler: Some(calm()),
                slow_jobs: true,
                ..Default::default()
            },
        );
        for _ in 0..2 {
            sup.tick();
            sup.join_deletes(STEP_LIMIT_S);
            *self.t.lock().unwrap() += 5.0;
        }
    }

    /// Move the supervisor's clock on.
    pub fn advance(&self, secs: f64) {
        *self.t.lock().unwrap() += secs;
    }

    /// The supervisor's clock now.
    pub fn t_now(&self) -> f64 {
        *self.t.lock().unwrap()
    }

    /// `superseded(name, path)`: a tree with the marker (STALE on the real clock).
    pub fn superseded(&self, name: &str, path: Option<&Path>) -> PathBuf {
        let tree = self.add_tree(name, false, path);
        write(&tree.join(MARKER), "replaced by a newer tree\n");
        tree
    }

    /// `receipt()`: state/reclaim-last.json, or None.
    pub fn receipt(&self) -> Option<Value> {
        fs::read_to_string(&self.receipt_file)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
    }

    /// `log_records()`: the deletes.log lines in today's format.
    pub fn log_records(&self) -> Vec<mm_base::fs::DeleteLine> {
        read(&self.log)
            .lines()
            .filter_map(|l| mm_base::fs::parse_delete_line(l).ok().flatten())
            .collect()
    }

    /// `alert_names()`: the names of the active alerts and of the pushed records.
    pub fn alert_names(&self) -> BTreeSet<String> {
        self.td
            .alert_records()
            .iter()
            .filter_map(|a| a["name"].as_str().map(String::from))
            .collect()
    }

    /// `list_part()`: the "list" part of state/deletes-last.json.
    pub fn list_part(&self) -> Value {
        fs::read_to_string(self.td.data.join("state").join("deletes-last.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .map(|v| v["list"].clone())
            .unwrap_or(Value::Null)
    }

    /// The items of state/cleanup-list.json.
    pub fn cleanup_items(&self) -> Vec<Value> {
        fs::read_to_string(self.td.data.join("state").join("cleanup-list.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v["items"].as_array().cloned())
            .unwrap_or_default()
    }

    /// The paths of a result part list (`[[path, ...], ...]`).
    pub fn part_paths(part: &Value, key: &str) -> Vec<String> {
        part[key]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|e| e[0].as_str().or_else(|| e.as_str()).map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// `shlex.quote(p)`.
pub fn quote(p: &str) -> String {
    crate::api::jobs::shell_command(&[p])
}

/// The cleanup-list command of a STALE tree: `mm reclaim --apply --path <p>` (shell-quoted).
pub fn reclaim_command(p: &Path) -> String {
    format!("mm reclaim --apply --path {}", quote(&s(p)))
}

/// The file's mtime (seconds).
pub fn mtime_of(p: &Path) -> f64 {
    let st = fs::symlink_metadata(p).unwrap();
    st.mtime() as f64 + st.mtime_nsec() as f64 * 1e-9
}

/// `set_time` for a whole tree is `crate::age`; re-exported for the test files.
pub fn set_age(p: &Path, when: f64) {
    age(p, when);
}

/// `os.utime(p, (when, when))` on one entry.
pub fn touch(p: &Path, when: f64) {
    crate::set_time(p, when);
}

// ------------------------------------------------------------------------------------------------ T25 profile

/// `T25ProfileErrors.valid()`: every new key, valid.
pub fn valid(b: &mut Hyg) {
    let pins = s(&b.base.join("pins.json"));
    let pinned = s(&b.base.join("pinned"));
    b.rules = vec![
        b.rule(&[
            ("stale_gb", json!(5)),
            ("superseded_marker", json!(MARKER)),
            ("pins_file", json!(pins)),
            ("pins", json!([pinned])),
        ]),
        json!({"id": "C1", "type": "caches", "paths": ["/opt/example/cache/build"], "max_gb": 20,
               "protected": false, "queue_independent": false, "min_age_hours": 1}),
    ];
    b.set_hygiene(&[
        ("holds_files", json!(["/opt/example/holds.json"])),
        ("holds_keys", json!(["evidence_roots", "never_touch"])),
        (
            "hold_command",
            json!(["/opt/example/bin/holdcheck", "--op", "delete"]),
        ),
        ("hold_command_timeout_s", json!(10)),
        (
            "protect",
            json!(["/opt/example/archive", "/*/runner-tree", "/*/kits/*"]),
        ),
    ]);
}

/// One bad key (where: "rule", "cache" or "hygiene"; a Null value drops the key): `mm check` gives an E_PROFILE
/// line naming the key before "; fix: ", and load_profile refuses with E_PROFILE naming it.
pub fn bad_key(b: &mut Hyg, exe: &str, where_: &str, key: &str, value: Value) {
    valid(b);
    match where_ {
        "rule" => {
            b.rules[0]
                .as_object_mut()
                .unwrap()
                .insert(key.into(), value.clone());
        }
        "cache" => {
            b.rules[1]
                .as_object_mut()
                .unwrap()
                .insert(key.into(), value.clone());
        }
        _ => {
            b.hygiene.insert(key.into(), value.clone());
        }
    }
    for r in &mut b.rules {
        r.as_object_mut().unwrap().retain(|_, v| !v.is_null());
    }
    let (path, errors) = b.check_errors(exe);
    assert!(
        !errors.is_empty(),
        "mm check finds no error for {key} = {value}"
    );
    assert!(
        errors
            .iter()
            .any(|l| l.split("; fix: ").next().unwrap().contains(key)),
        "{key} = {value}: {errors:?}"
    );
    let e = mm_base::profile::load_profile(Some(&path))
        .err()
        .unwrap_or_else(|| panic!("load_profile accepts {key} = {value}"));
    assert_eq!(e.code, "E_PROFILE", "{e:?}");
    assert!(
        format!("{} {}", e.code, e.what).contains(key),
        "{key} = {value}: {e:?}"
    );
}

// ------------------------------------------------------------------------------------------------ V3-T3, V5-T1

/// The levels of the V3-T3 cache child: depth 1 (the child) to 4.
pub const SWAP_LEVELS: [&str; 4] = ["old-dir", "a", "b", "c"];

/// Where the swap is made inside the clear helper's walk (`Seams::after_entry`, called only by the helper).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwapPoint {
    /// ClearSpy (V3-T3): at the first entry the walk reports that is the parent folder or lies directly in it, so
    /// the parent has been listed and the target is not entered yet.
    Early,
    /// LateClearSpy (V5-T1): when the walk reports the target itself (it has checked the parent's listing and kept
    /// the folder), before it descends into it: the B1 window.
    Late,
}

/// `make_cache_child(cache, levels)`: cache/<levels[0]>/<levels[1]>/... with one 4 KiB file per level (named after
/// the level) and f.o at the bottom; the child's path.
pub fn make_cache_child(cache: &Path, levels: &[&str]) -> PathBuf {
    let mut p = cache.to_path_buf();
    for level in levels {
        p = p.join(level);
        write(&p.join(format!("{level}.o")), x4096());
    }
    write(&p.join("f.o"), x4096());
    cache.join(levels.first().copied().unwrap_or("old-dir"))
}

/// `V3T3SwapInsideTheWalk.setUp`: the cache C1 with the child old-dir/a/b/c and a second old child other.bin.
/// (fixture, cache, child)
pub fn swap_fixture(name: &str) -> (Hyg, PathBuf, PathBuf) {
    let mut b = Hyg::new(name);
    let cache = b.base.join("cache").join("build");
    let child = make_cache_child(&cache, &SWAP_LEVELS);
    write(&cache.join("other.bin"), x4096());
    b.rules = vec![b.cache_rule("C1", &s(&cache), &[])];
    (b, cache, child)
}

#[derive(Debug, Default)]
struct Spy {
    calls: usize,
    swapped: bool,
    missed: Option<String>,
}

/// `swap_in_walk(depth, to_moved)` of V3-T3 (Early) and V5-T1 (Late): inside the clear helper's walk, the folder at
/// that depth is moved out and a link left in its place (to an outside copy, or to the moved folder itself). The
/// helper was reached; the link stays and points where it pointed; the moved folder and the outside copy are
/// unchanged; the cache folder stays; the child is KEEP link with its bytes; exit 3; the other old child RECLAIMED.
pub fn swap_in_walk(
    b: &Hyg,
    cache: &Path,
    child: &Path,
    depth: usize,
    to_moved: bool,
    point: SwapPoint,
) -> Value {
    let target = SWAP_LEVELS
        .iter()
        .take(depth)
        .fold(cache.to_path_buf(), |p, l| p.join(l));
    let parent = target.parent().unwrap().to_path_buf();
    let moved = b.base.join(format!("moved-{depth}"));
    let victim = b.base.join(format!("victim-{depth}"));
    if !to_moved {
        copy_tree(&target, &victim); // an outside folder with the same layout and files
    }
    let link_to = if to_moved {
        moved.clone()
    } else {
        victim.clone()
    };
    let target_state = tree_state(&target);
    let spy = Mutex::new(Spy::default());
    let seam = |p: &Path, _n: usize| {
        let mut sp = spy.lock().unwrap();
        sp.calls += 1;
        if sp.swapped || sp.missed.is_some() {
            return;
        }
        let hit = match point {
            SwapPoint::Early => p == parent || p.parent() == Some(parent.as_path()),
            SwapPoint::Late => p == target,
        };
        if !hit {
            return;
        }
        if !fs::symlink_metadata(&target).is_ok_and(|m| m.is_dir()) {
            sp.missed = Some("the target was no folder at the swap point".into());
            return;
        }
        rename(&target, &moved);
        symlink(&link_to, &target);
        sp.swapped = true;
    };
    let r = b.run_h(Go {
        apply: true,
        seams: Seams {
            after_entry: Some(&seam),
            ..Default::default()
        },
        ..Default::default()
    });
    let sp = spy.lock().unwrap();
    assert!(
        sp.calls > 0,
        "the clear helper was reached (after_entry was called)"
    );
    assert_eq!(sp.missed, None);
    assert!(
        sp.swapped,
        "the swap happened inside the helper's walk ({point:?})"
    );
    assert!(target.is_symlink(), "the link is not removed");
    assert_eq!(fs::read_link(&target).unwrap(), link_to);
    assert_eq!(
        tree_state(&moved),
        target_state,
        "the moved folder (outside now) is untouched"
    );
    if !to_moved {
        assert_eq!(
            tree_state(&victim),
            target_state,
            "the link target outside the cache is untouched"
        );
    }
    assert!(cache.is_dir(), "the cache folder stays");
    let it = b.item(&r, child);
    assert_eq!(
        (it["verb"].as_str().unwrap_or(""), reason_word(&it).as_str()),
        ("KEEP", "link"),
        "{it}"
    );
    assert!(
        is_int(&it["bytes"]),
        "V3-4: the bytes freed so far are recorded: {it}"
    );
    assert_eq!(
        exit_of(&r),
        3,
        "an eligible item that fails during its action exits 3: {r}"
    );
    assert_eq!(b.item(&r, &cache.join("other.bin"))["verb"], "RECLAIMED");
    r
}
