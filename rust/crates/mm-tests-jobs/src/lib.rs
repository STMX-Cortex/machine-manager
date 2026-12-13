// SPDX-License-Identifier: Apache-2.0
//! The shared fixture of the ported job tests (work group T4): the Rust form of `tests/mmtest.py` `TempData` and the
//! helpers the Python test files share (`make`, `age`, `sampler_of`, the queue folder, process helpers).
//!
//! Every test gets its own folder under `$TMPDIR/mm-tests-jobs`. The data folder, MM_BASE, MM_PROFILE and HOME point
//! into it through `mm_base::paths::set_env` (the process environment is never changed). Those overrides are one
//! table for the whole process, so a `TempData` holds a process-wide lock for its lifetime: tests that use the data
//! folder run one at a time. The only processes these helpers start are children of the test itself (`Kids`), and
//! each is killed when the test ends.
#![forbid(unsafe_code)]
// A test-support crate: a failed step is a failed test.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use serde_json::{Map, Value, json};
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub use mm_base::settings::Settings;

pub mod api;
pub mod holds;
pub mod hygiene;

/// The checkout (the folder that holds `core/`, `tests/`, `rust/`).
pub fn code_dir() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    fs::canonicalize(&p).unwrap_or(p)
}

/// `tests/fixtures`.
pub fn fixtures() -> PathBuf {
    code_dir().join("tests").join("fixtures")
}

/// `mmtest.PROFILE`.
pub fn profile_file() -> PathBuf {
    fixtures().join("profile-test.toml")
}

/// `time.time()`.
pub fn now() -> f64 {
    mm_base::time::now()
}

pub const DAY: f64 = 86400.0;

/// `OLD = time.time() - 30 * 86400` of the test files.
pub fn old() -> f64 {
    now() - 30.0 * DAY
}

/// A path as text (the tests' paths are UTF-8).
pub fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// `os.path.realpath`.
pub fn real(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// `os.utime(p, (when, when), follow_symlinks=False)`.
pub fn set_time(p: &Path, when: f64) {
    let secs = when.floor();
    let ts = rustix::fs::Timespec {
        tv_sec: secs as i64,
        tv_nsec: ((when - secs) * 1e9) as _,
    };
    let times = rustix::fs::Timestamps {
        last_access: ts,
        last_modification: ts,
    };
    rustix::fs::utimensat(
        rustix::fs::CWD,
        p,
        &times,
        rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
    )
    .unwrap_or_else(|e| panic!("utime {}: {e}", p.display()));
}

/// `age(path, when)`: the times of path and everything under it (links themselves, never their targets).
pub fn age(path: &Path, when: f64) {
    fn walk(p: &Path, when: f64) {
        if let Ok(rd) = fs::read_dir(p) {
            for e in rd.flatten() {
                let ep = e.path();
                let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
                if is_dir {
                    walk(&ep, when);
                }
                set_time(&ep, when);
            }
        }
    }
    let is_dir = fs::symlink_metadata(path)
        .map(|m| m.is_dir())
        .unwrap_or(false);
    if is_dir {
        walk(path, when);
    }
    set_time(path, when);
}

/// `make(path, files=("a.o",), when=OLD)`: a folder of 4096-byte files, aged.
pub fn make_with(path: &Path, files: &[&str], when: f64) -> PathBuf {
    fs::create_dir_all(path).unwrap();
    for f in files {
        fs::write(path.join(f), "x".repeat(4096)).unwrap();
    }
    age(path, when);
    path.to_path_buf()
}

/// `make(path)`: one old `a.o`.
pub fn make(path: &Path) -> PathBuf {
    make_with(path, &["a.o"], old())
}

/// Write a file (and its folders).
pub fn write(p: &Path, text: impl AsRef<[u8]>) {
    if let Some(d) = p.parent() {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(p, text).unwrap();
}

/// Write an executable script (mode 0700).
pub fn script(p: &Path, text: &str) -> PathBuf {
    write(p, text);
    fs::set_permissions(p, fs::Permissions::from_mode(0o700)).unwrap();
    p.to_path_buf()
}

/// `os.path.lexists`.
pub fn lexists(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

/// Sorted names in a folder.
pub fn names(p: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(p)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// The file's text, or "" when it cannot be read.
pub fn read(p: &Path) -> String {
    fs::read_to_string(p).unwrap_or_default()
}

/// `json.load(open(p))`.
pub fn read_json(p: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display())))
        .unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// `mmcore.write_atomic(p, json.dumps(v))`.
pub fn write_json(p: &Path, v: &Value) {
    if let Some(d) = p.parent() {
        fs::create_dir_all(d).unwrap();
    }
    mm_base::fs::write_atomic(p, &mm_base::pyjson::dumps(v, &Default::default())).unwrap();
}

/// A JSON object from pairs.
pub fn obj(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), v.clone()))
        .collect()
}

/// `mmtest.base_settings(**over)`: the defaults with fixed machine values (cores 10, floor 3, ceiling 10).
pub fn base_settings(over: &[(&str, Value)]) -> Settings {
    let mut flat = mm_base::settings::defaults();
    flat.insert("slots.cores".into(), json!(10));
    flat.insert("slots.floor".into(), json!(3));
    flat.insert("slots.ceiling".into(), json!(10));
    for (k, v) in over {
        flat.insert((*k).to_string(), v.clone());
    }
    Settings::from_flat(flat).unwrap()
}

/// `sampler_of(**kw)`: the fixed memory sample of the supervisor tests, with overrides.
pub fn sample_of(over: &[(&str, Value)], t: f64) -> Map<String, Value> {
    let mut d = obj(&[
        ("t", json!(t)),
        ("free_pct", json!(80)),
        ("swap_used_mb", json!(100)),
        ("swap_total_mb", json!(2048)),
        ("comp_mb", json!(300)),
        ("pressure", json!(1)),
        ("seg_pct", json!(1)),
        ("load1", json!(1)),
        ("load5", json!(1)),
        ("sys_pct", Value::Null),
        ("sys_pct_fixture", json!(10)),
    ]);
    for (k, v) in over {
        d.insert((*k).to_string(), v.clone());
    }
    d
}

static DATA_LOCK: Mutex<()> = Mutex::new(());

/// The data-folder lock alone (for tests that change the shared overrides without a `TempData`).
pub fn data_lock() -> MutexGuard<'static, ()> {
    DATA_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A temporary folder that is removed on drop (unless MM_KEEP_TMP=1).
#[derive(Debug)]
pub struct TempDir {
    pub path: PathBuf,
}

impl TempDir {
    pub fn new(prefix: &str) -> TempDir {
        let base = std::env::temp_dir().join("mm-tests-jobs");
        fs::create_dir_all(&base).unwrap();
        let mut rnd = [0u8; 6];
        let _ = getrandom_bytes(&mut rnd);
        let tag: String = rnd.iter().map(|b| format!("{b:02x}")).collect();
        let short: String = prefix.chars().take(30).collect();
        let path = base.join(format!("{short}-{}-{tag}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        TempDir { path: real(&path) }
    }
}

impl TempDir {
    /// A temporary folder with a short path (`$TMPDIR/mmj-<pid>-<tag>`), for a Unix socket below it: a socket path
    /// must stay under 104 bytes. The path is NOT resolved, as the Python's `mkdtemp(dir="/tmp")`: on macOS the
    /// temporary folder is reached through a link (/tmp, /var), so a socket bound there carries the unresolved name.
    pub fn short() -> TempDir {
        let mut rnd = [0u8; 4];
        let _ = getrandom_bytes(&mut rnd);
        let tag: String = rnd.iter().map(|b| format!("{b:02x}")).collect();
        let path = std::env::temp_dir().join(format!("mmj-{}-{tag}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        TempDir { path }
    }
}

fn getrandom_bytes(buf: &mut [u8]) -> std::io::Result<()> {
    use std::io::Read;
    fs::File::open("/dev/urandom")?.read_exact(buf)
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if std::env::var_os("MM_KEEP_TMP").is_some_and(|v| v == "1") {
            return;
        }
        // Make every folder writable again (a test may have removed a permission), then remove.
        fn open_up(p: &Path) {
            if let Ok(rd) = fs::read_dir(p) {
                for e in rd.flatten() {
                    if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                        let _ = fs::set_permissions(e.path(), fs::Permissions::from_mode(0o700));
                        open_up(&e.path());
                    }
                }
            }
        }
        open_up(&self.path);
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// `mmtest.TempData`: the test's root folder, its data folder (with `state/`), the test profile, settings.toml,
/// HOME, MM_BASE, a fixture systemctl and a fake gh. Holds the data-folder lock while it lives.
#[derive(Debug)]
pub struct TempData {
    pub root: PathBuf,
    pub data: PathBuf,
    pub fake_gh: PathBuf,
    // The order matters: the folder goes before the lock is released.
    _dir: TempDir,
    _lock: MutexGuard<'static, ()>,
}

impl TempData {
    pub fn new(name: &str) -> TempData {
        let lock = data_lock();
        let dir = TempDir::new(name);
        let root = dir.path.clone();
        let data = root.join("data");
        fs::create_dir_all(data.join("state")).unwrap();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let systemctl = script(&root.join("systemctl-fixture"), "#!/bin/sh\nexit 0\n");
        let fake_gh = script(
            &root.join("fake-gh"),
            "#!/bin/sh\n[ \"$1\" = \"--version\" ] && { echo \"gh version 0.0 (fake)\"; exit 0; }\nexit 1\n",
        );
        for (k, v) in [
            ("MM_DATA", s(&data)),
            ("MM_BASE", s(&root.join("base"))),
            ("MM_PROFILE", s(&profile_file())),
            ("HOME", s(&home)),
            ("XDG_CONFIG_HOME", s(&root.join("config"))),
            ("MM_SYSTEMCTL", s(&systemctl)),
            ("MM_GH", s(&fake_gh)),
            ("MM_LAUNCHCTL", String::new()),
        ] {
            mm_base::paths::set_env(k, &v);
        }
        let td = TempData {
            root,
            data,
            fake_gh,
            _dir: dir,
            _lock: lock,
        };
        td.write_settings(&[]);
        td
    }

    /// `write_settings(**over)`: settings.toml with the machine values and these overrides (flat keys); its mtime
    /// moves one second on, so a running reader sees a change.
    pub fn write_settings(&self, over: &[(&str, Value)]) {
        let mut all: Vec<(String, Value)> = vec![
            ("slots.cores".into(), json!(10)),
            ("slots.floor".into(), json!(3)),
            ("slots.ceiling".into(), json!(10)),
        ];
        for (k, v) in over {
            if let Some(slot) = all.iter_mut().find(|(key, _)| key == k) {
                slot.1 = v.clone();
            } else {
                all.push(((*k).to_string(), v.clone()));
            }
        }
        let mut secs: Vec<(String, Vec<(String, Value)>)> = Vec::new();
        for (k, v) in all {
            let (sec, key) = k.split_once('.').unwrap();
            match secs.iter_mut().find(|(s, _)| s == sec) {
                Some((_, body)) => body.push((key.to_string(), v)),
                None => secs.push((sec.to_string(), vec![(key.to_string(), v)])),
            }
        }
        let mut lines = Vec::new();
        for (sec, body) in secs {
            lines.push(format!("[{sec}]"));
            for (k, v) in body {
                lines.push(format!("{k} = {v}"));
            }
        }
        let p = self.data.join("settings.toml");
        let before = fs::metadata(&p).ok().and_then(|m| m.modified().ok());
        fs::write(&p, lines.join("\n") + "\n").unwrap();
        let m = fs::metadata(&p).unwrap().modified().unwrap();
        let m = before.map_or(m, |b| b.max(m));
        let t = m
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
            + 1.0;
        set_time(&p, t);
    }

    /// A data-folder path.
    pub fn path(&self, parts: &[&str]) -> PathBuf {
        let mut p = self.data.clone();
        for x in parts {
            p.push(x);
        }
        p
    }

    /// `self.s()`: `mmcore.Settings().load()` from the data folder's settings.toml.
    pub fn s(&self) -> Settings {
        let mut f = mm_base::settings::SettingsFile::new(None, None).unwrap();
        f.load(true).cloned().expect("valid settings")
    }

    /// `mmcore.load_profile()` (MM_PROFILE: the test profile, or the one the test set).
    pub fn profile(&self) -> Map<String, Value> {
        mm_base::profile::load_profile(None).unwrap()
    }

    /// Point MM_PROFILE at another profile file (TempData's next test sets it back).
    pub fn use_profile(&self, p: &Path) {
        mm_base::paths::set_env("MM_PROFILE", &s(p));
    }

    /// A copy of the test profile with `extra` TOML appended; MM_PROFILE then names it.
    pub fn profile_with(&self, extra: &str) -> PathBuf {
        let p = self.root.join("profile.toml");
        write(&p, read(&profile_file()) + extra);
        self.use_profile(&p);
        p
    }

    /// `queue_dir(slots)`: `<data>/queue` with the fixture launcher, a slots file, load.log and history.log.
    pub fn queue_dir(&self, slots: i64) -> PathBuf {
        let q = self.data.join("queue");
        fs::create_dir_all(q.join("queue")).unwrap();
        fs::copy(fixtures().join("launcher.py"), q.join("launcher.py")).unwrap();
        fs::write(q.join("slots"), format!("{slots}\n")).unwrap();
        for f in ["load.log", "history.log"] {
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(q.join(f))
                .unwrap();
        }
        q
    }

    /// The pushed alert records (`alerts.jsonl`), one JSON object per line.
    pub fn pushed(&self) -> Vec<Value> {
        jsonl(&self.data.join("alerts.jsonl"))
    }

    /// `alert_records(data)` of test_sandbox_holds.py: the active alerts and the pushed log.
    pub fn alert_records(&self) -> Vec<Value> {
        let mut out = Vec::new();
        if let Some(Value::Object(st)) =
            mm_base::fs::read_json(&self.data.join("alerts-state.json"))
            && let Some(Value::Object(active)) = st.get("active")
        {
            out.extend(active.values().filter(|a| a.is_object()).cloned());
        }
        out.extend(self.pushed());
        out
    }
}

/// Each JSON line of a file (bad lines skipped).
pub fn jsonl(p: &Path) -> Vec<Value> {
    read(p)
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// The processes a test started: each is continued and killed when the test ends.
#[derive(Debug, Default)]
pub struct Kids {
    pub kids: Vec<Child>,
}

impl Kids {
    /// Start a child (stdin, stdout, stderr null).
    pub fn spawn(&mut self, argv: &[&str]) -> u32 {
        self.spawn_in(argv, None)
    }

    pub fn spawn_in(&mut self, argv: &[&str], cwd: Option<&Path>) -> u32 {
        self.spawn_env(argv, cwd, &[])
    }

    /// `subprocess.Popen(argv, cwd=cwd, env=dict(os.environ, **env))`.
    pub fn spawn_env(&mut self, argv: &[&str], cwd: Option<&Path>, env: &[(&str, &str)]) -> u32 {
        let mut c = Command::new(argv[0]);
        c.args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(d) = cwd {
            c.current_dir(d);
        }
        for (k, v) in env {
            c.env(k, v);
        }
        let child = c.spawn().unwrap();
        let pid = child.id();
        self.kids.push(child);
        pid
    }

    /// `subprocess.Popen(["/bin/sleep", "300"])`.
    pub fn sleeper(&mut self) -> u32 {
        self.spawn(&["/bin/sleep", "300"])
    }

    /// A child whose stdout the test reads: returns its pid and the first line it prints.
    pub fn spawn_reading_line(&mut self, argv: &[&str]) -> (u32, String) {
        let mut child = Command::new(argv[0])
            .args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let out = child.stdout.take().unwrap();
        let mut line = String::new();
        BufReader::new(out).read_line(&mut line).unwrap();
        let pid = child.id();
        self.kids.push(child);
        (pid, line)
    }
}

impl Drop for Kids {
    fn drop(&mut self) {
        for c in &mut self.kids {
            let _ = Command::new("/bin/kill")
                .args(["-CONT", &c.id().to_string()])
                .stderr(Stdio::null())
                .status();
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// `ps -o stat= -p PID` (the process state letters; "" when gone).
pub fn proc_stat(pid: u32) -> String {
    let out = Command::new("/bin/ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The process is stopped (`T`).
pub fn stopped(pid: u32) -> bool {
    proc_stat(pid).starts_with('T')
}

/// SIGSTOP to a child this test started (through /bin/kill: no unsafe code).
pub fn stop(pid: u32) {
    let ok = Command::new("/bin/kill")
        .args(["-STOP", &pid.to_string()])
        .status()
        .unwrap()
        .success();
    assert!(ok, "kill -STOP {pid}");
    wait_until(|| stopped(pid), Duration::from_secs(5), "the stop");
}

/// Poll until `cond` holds, or fail naming `what`.
pub fn wait_until(mut cond: impl FnMut() -> bool, limit: Duration, what: &str) {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(cond(), "timed out waiting for {what}");
}

/// `run_within(fn, limit, unblock)` of test_sandbox_holds_r1.py: fn() in a thread; its value; past the limit,
/// unblock() (so the thread can end), then a failure naming the hang.
pub fn run_within<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
    limit: Duration,
    unblock: Option<Box<dyn FnOnce() + Send>>,
) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    match rx.recv_timeout(limit) {
        Ok(v) => v,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            if let Some(u) = unblock {
                u();
            }
            let _ = rx.recv_timeout(Duration::from_secs(30));
            panic!("hung: the step did not end within {} s", limit.as_secs())
        }
        Err(e) => panic!("the step failed: {e}"),
    }
}

/// `fifo_unblocker(path)`: opens the FIFO read-write without blocking, then closes it.
pub fn fifo_unblocker(path: PathBuf) -> Box<dyn FnOnce() + Send> {
    Box::new(move || {
        use std::os::unix::fs::OpenOptionsExt;
        if let Ok(f) = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
            .open(&path)
        {
            std::thread::sleep(Duration::from_millis(500));
            drop(f);
        }
    })
}

/// `os.mkfifo(p)` (the mkfifo command: rustix has no mknodat on macOS).
pub fn mkfifo(p: &Path) {
    let ok = Command::new("/usr/bin/mkfifo")
        .arg(p)
        .status()
        .unwrap()
        .success();
    assert!(ok, "mkfifo {}", p.display());
}

/// `mmtest.root_link_folder()`: (link, folder, real folder) for C-7 tests: a link owned by root and an existing real
/// folder reached through it, or None.
pub fn root_link_folder() -> Option<(PathBuf, PathBuf, PathBuf)> {
    use std::os::unix::fs::MetadataExt;
    let cands: Vec<(&str, Option<&str>)> = if cfg!(target_os = "macos") {
        vec![("/var", Some("empty"))]
    } else {
        vec![
            ("/bin", None),
            ("/sbin", None),
            ("/lib", None),
            ("/lib64", None),
        ]
    };
    for (link, sub) in cands {
        let Ok(st) = fs::symlink_metadata(link) else {
            continue;
        };
        if !st.file_type().is_symlink() || st.uid() != 0 {
            continue;
        }
        let sub = match sub {
            Some(x) => Some(x.to_string()),
            None => {
                let mut ns: Vec<String> = fs::read_dir(link)
                    .ok()?
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect();
                ns.sort();
                ns.into_iter().find(|n| {
                    let p = Path::new(link).join(n);
                    p.is_dir() && !p.is_symlink()
                })
            }
        };
        if let Some(sub) = sub {
            let folder = Path::new(link).join(sub);
            if folder.is_dir() {
                let r = real(&folder);
                return Some((PathBuf::from(link), folder, r));
            }
        }
    }
    None
}

/// `shlex.split` for the commands these tests print (single quotes, double quotes, backslashes, spaces).
pub fn shlex_split(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut have = false;
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\'' => {
                have = true;
                for d in it.by_ref() {
                    if d == '\'' {
                        break;
                    }
                    cur.push(d);
                }
            }
            '"' => {
                have = true;
                while let Some(d) = it.next() {
                    match d {
                        '"' => break,
                        '\\' => {
                            if let Some(&n) = it.peek()
                                && matches!(n, '"' | '\\' | '$' | '`')
                            {
                                cur.push(n);
                                it.next();
                                continue;
                            }
                            cur.push('\\');
                        }
                        _ => cur.push(d),
                    }
                }
            }
            '\\' => {
                have = true;
                if let Some(n) = it.next() {
                    cur.push(n);
                }
            }
            c if c.is_whitespace() => {
                if have {
                    out.push(std::mem::take(&mut cur));
                    have = false;
                }
            }
            _ => {
                have = true;
                cur.push(c);
            }
        }
    }
    if have {
        out.push(cur);
    }
    out
}

/// tests/slot_trial_helpers.py: synthetic queue-trial inputs; no process or machine-data access.
pub mod slot_trial {
    use serde_json::{Value, json};

    pub const NOW: f64 = 1_800_000_000.0;

    /// `settings(**over)`: base_settings with slots.green_load1_per_core 0.8 and slots.raise_free_margin_pct 0
    /// (the trials call the controller without free_pct; test_slot_hysteresis.py tests the margin).
    pub fn settings(over: &[(&str, Value)]) -> mm_base::Settings {
        let mut all: Vec<(&str, Value)> = vec![
            ("slots.green_load1_per_core", json!(0.8)),
            ("slots.raise_free_margin_pct", json!(0)),
        ];
        all.extend(over.iter().cloned());
        super::base_settings(&all)
    }

    /// `busy(pid, slots, mode)`: one holder row per slot.
    pub fn busy(pid: i64, slots: &[&str], mode: &str) -> Vec<Value> {
        slots
            .iter()
            .map(|slot| json!({"slot": slot, "pid": pid, "mode": mode, "label": format!("{mode} {pid} trial"),
                               "since": NOW - 60.0}))
            .collect()
    }

    /// `busy()` with its defaults: pid 4100, (.gate.lock, .slot.2), mode W.
    pub fn busy_default() -> Vec<Value> {
        busy(4100, &[".gate.lock", ".slot.2"], "W")
    }
}
