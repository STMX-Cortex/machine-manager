// SPDX-License-Identifier: Apache-2.0
//! Shared helpers for the ported platform, readings and storage tests (work group T3).
//!
//! The tests live in `tests/`; each names its Python source. The fixtures are the shared ones under the repository's
//! `tests/fixtures` folder: they are read in place, never copied.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The repository root (two folders above `rust/crates/mm-tests-plat`).
#[must_use]
pub fn repo_root() -> PathBuf {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    here.ancestors()
        .nth(3)
        .map_or_else(|| here.to_path_buf(), Path::to_path_buf)
}

/// The path of a shared fixture file (`tests/fixtures/<name>`).
#[must_use]
pub fn fixture_path(name: &str) -> PathBuf {
    repo_root().join("tests").join("fixtures").join(name)
}

/// A shared fixture as text (empty when it cannot be read; the test's assertion then fails).
#[must_use]
pub fn fixture(name: &str) -> String {
    std::fs::read_to_string(fixture_path(name)).unwrap_or_default()
}

/// A shared fixture as bytes (empty when it cannot be read).
#[must_use]
pub fn fixture_bytes(name: &str) -> Vec<u8> {
    std::fs::read(fixture_path(name)).unwrap_or_default()
}

/// A Python source file of the reference (`core/<name>`), as text.
#[must_use]
pub fn python_source(name: &str) -> String {
    std::fs::read_to_string(repo_root().join("core").join(name)).unwrap_or_default()
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A new empty folder under `$TMPDIR`, removed (with what the test wrote in it) when dropped.
#[derive(Debug)]
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Creates `$TMPDIR/mm-t3-<pid>-<n>-<nanos>`.
    ///
    /// # Errors
    /// The folder cannot be created.
    pub fn new() -> std::io::Result<Self> {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let path = std::env::temp_dir().join(format!("mm-t3-{}-{n}-{nanos}", std::process::id()));
        std::fs::create_dir(&path)?;
        Ok(Self { path })
    }

    /// The folder.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Writes `content` to `rel` inside the folder, creating parent folders.
    ///
    /// # Errors
    /// A folder or the file cannot be written.
    pub fn write(&self, rel: &str, content: impl AsRef<[u8]>) -> std::io::Result<PathBuf> {
        let target = self.path.join(rel.trim_start_matches('/'));
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&target, content)?;
        Ok(target)
    }

    /// Creates the folder `rel` (and its parents) inside the folder.
    ///
    /// # Errors
    /// The folder cannot be created.
    pub fn mkdir(&self, rel: &str) -> std::io::Result<PathBuf> {
        let target = self.path.join(rel.trim_start_matches('/'));
        std::fs::create_dir_all(&target)?;
        Ok(target)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Python's `assertAlmostEqual` (7 places): `round(a - b, 7) == 0`.
#[must_use]
pub fn almost_equal(a: f64, b: f64) -> bool {
    ((a - b) * 1e7).round() == 0.0
}

/// Python `==` on decoded JSON: numbers compare by value (`1 == 1.0`); everything else by structure. A bool is not a
/// number here (stricter than Python, so that a `true` where Python gives `1` is seen).
#[must_use]
pub fn py_eq(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    use serde_json::Value;
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            match (x.as_i64(), y.as_i64(), x.as_u64(), y.as_u64()) {
                (Some(i), Some(j), _, _) => i == j,
                (_, _, Some(i), Some(j)) => i == j,
                _ => x.as_f64() == y.as_f64(),
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| py_eq(v, w)))
        }
        _ => a == b,
    }
}

/// `assert_eq!` with [`py_eq`].
#[macro_export]
macro_rules! assert_py_eq {
    ($a:expr, $b:expr $(,)?) => {{
        let (a, b) = (&$a, &$b);
        assert!($crate::py_eq(a, b), "left:  {a}\nright: {b}");
    }};
    ($a:expr, $b:expr, $($msg:tt)+) => {{
        let (a, b) = (&$a, &$b);
        assert!($crate::py_eq(a, b), "left:  {a}\nright: {b}\n{}", format!($($msg)+));
    }};
}

/// A platform backend that answers like `inner`, except for the fields set here: the Python tests'
/// `mock.patch.object(mmread.plat, ...)` and `mock.patch.object(linux, "proc_*", ...)`.
#[derive(Debug)]
pub struct FakePlat<'a> {
    /// The backend that answers everything not replaced.
    pub inner: &'a dyn mm_plat::Plat,
    /// `LSOF` (Some(None): no lsof on this platform).
    pub lsof: Option<Option<String>>,
    /// `PS_ARGV` (Some(None): no ps).
    pub ps_argv: Option<Option<Vec<String>>>,
    /// `proc_start(pid)` for every pid.
    pub proc_start: Option<Option<String>>,
    /// `proc_parent(pid)` for every pid.
    pub proc_parent: Option<Option<i64>>,
    /// `proc_exe(pid)` for every pid.
    pub proc_exe: Option<Option<PathBuf>>,
}

impl<'a> FakePlat<'a> {
    /// A backend that answers exactly like `inner`.
    #[must_use]
    pub fn new(inner: &'a dyn mm_plat::Plat) -> Self {
        FakePlat {
            inner,
            lsof: None,
            ps_argv: None,
            proc_start: None,
            proc_parent: None,
            proc_exe: None,
        }
    }
}

impl mm_plat::Plat for FakePlat<'_> {
    fn name(&self) -> &'static str {
        self.inner.name()
    }
    fn sysctl_raw(&self, name: &str) -> Option<Vec<u8>> {
        self.inner.sysctl_raw(name)
    }
    fn sysctl_int(&self, name: &str) -> Option<i64> {
        self.inner.sysctl_int(name)
    }
    fn swapusage(&self) -> Option<(f64, f64)> {
        self.inner.swapusage()
    }
    fn vm_stats(&self) -> Option<mm_sys::VmStatistics64> {
        self.inner.vm_stats()
    }
    fn cpu_ticks(&self) -> Option<Vec<i64>> {
        self.inner.cpu_ticks()
    }
    fn page(&self) -> u64 {
        self.inner.page()
    }
    fn cores(&self) -> u64 {
        self.inner.cores()
    }
    fn memory_readings(&self) -> serde_json::Map<String, serde_json::Value> {
        self.inner.memory_readings()
    }
    fn proc_argv(&self, pid: i64) -> Option<Vec<std::ffi::OsString>> {
        self.inner.proc_argv(pid)
    }
    fn boot_time(&self) -> Option<f64> {
        self.inner.boot_time()
    }
    fn machine_facts(&self) -> mm_plat::MachineFacts {
        self.inner.machine_facts()
    }
    fn ps_argv(&self) -> Option<Vec<String>> {
        self.ps_argv.clone().unwrap_or_else(|| self.inner.ps_argv())
    }
    fn ps_args_argv(&self) -> Option<Vec<String>> {
        self.inner.ps_args_argv()
    }
    fn ps_lstart_argv(&self, pid: i64) -> Option<Vec<String>> {
        self.inner.ps_lstart_argv(pid)
    }
    fn lsof(&self) -> Option<String> {
        self.lsof.clone().unwrap_or_else(|| self.inner.lsof())
    }
    fn data_volume(&self) -> &'static str {
        self.inner.data_volume()
    }
    fn command_readings(&self) -> bool {
        self.inner.command_readings()
    }
    fn kernel_log(&self) -> Option<&'static str> {
        self.inner.kernel_log()
    }
    fn pmset(&self) -> Option<&'static str> {
        self.inner.pmset()
    }
    fn panic_dir(&self) -> Option<&'static str> {
        self.inner.panic_dir()
    }
    fn user_temp_argv(&self) -> Option<Vec<String>> {
        self.inner.user_temp_argv()
    }
    fn service(&self) -> &'static str {
        self.inner.service()
    }
    fn evidence_argvs(&self) -> Vec<Vec<String>> {
        self.inner.evidence_argvs()
    }
    fn banner_argv(&self, text: &str) -> Option<Vec<String>> {
        self.inner.banner_argv(text)
    }
    fn proc_start(&self, pid: i64) -> Option<String> {
        self.proc_start
            .clone()
            .unwrap_or_else(|| self.inner.proc_start(pid))
    }
    fn proc_parent(&self, pid: i64) -> Option<i64> {
        self.proc_parent
            .unwrap_or_else(|| self.inner.proc_parent(pid))
    }
    fn proc_exe(&self, pid: i64) -> Option<PathBuf> {
        self.proc_exe
            .clone()
            .unwrap_or_else(|| self.inner.proc_exe(pid))
    }
    fn proc_interpreter(&self, pid: i64, expected: &Path) -> bool {
        self.inner.proc_interpreter(pid, expected)
    }
    fn signal_process(
        &self,
        pid: i64,
        expected: &str,
        sig: i32,
    ) -> Result<(), mm_plat::SignalError> {
        self.inner.signal_process(pid, expected, sig)
    }
}

/// `mock.patch.object(mmread, "run", return_value=(rc, out))`: every command answers the same; the calls are kept.
#[derive(Debug, Default)]
pub struct FakeRunner {
    /// The answer to every call.
    pub answer: (Option<i32>, String),
    /// The argv of each call.
    pub calls: std::sync::Mutex<Vec<Vec<String>>>,
}

impl mm_read::Runner for FakeRunner {
    fn run(&self, argv: &[String], _timeout: f64) -> (Option<i32>, String) {
        if let Ok(mut c) = self.calls.lock() {
            c.push(argv.to_vec());
        }
        self.answer.clone()
    }
}

/// A collector failure as the tests compare it: "cut" for a bound (Python `Cut`), "os" for a system error
/// (`OSError`), else the `ValueError` text.
#[must_use]
pub fn fail_text(e: &mm_storage_collect::Fail) -> String {
    match e {
        mm_storage_collect::Fail::Cut(_) => "cut".to_owned(),
        mm_storage_collect::Fail::Os(_) => "os".to_owned(),
        mm_storage_collect::Fail::Invalid(m) => (*m).to_owned(),
    }
}

/// A storage reason as the collectors' `&'static str`: one of `mm_storage::model::REASONS`.
///
/// # Panics
/// For a text that is not a storage reason (a test bug).
#[must_use]
#[allow(clippy::panic)]
pub fn reason_static(r: &str) -> &'static str {
    mm_storage::model::REASONS
        .iter()
        .find(|x| **x == r)
        .copied()
        .unwrap_or_else(|| panic!("not a storage reason: {r}"))
}

/// The worker stand-in of the Python tests' `_work` patch: `(mode, payload, timeout) -> (doc, reason)`;
/// the payload is `null` when the collector sends none.
pub type WorkFn<'a> =
    &'a mut dyn FnMut(&str, &serde_json::Value, f64) -> (Option<serde_json::Value>, Option<String>);

/// A collector host with `sys.platform`, `_work` and (when given) `time.monotonic` replaced.
pub struct FakeEnv<'a> {
    /// `sys.platform`.
    pub platform: &'a str,
    /// `_work`.
    pub work: WorkFn<'a>,
    /// `time.monotonic` (None: the real clock).
    pub clock: Option<&'a mut dyn FnMut() -> f64>,
}

impl std::fmt::Debug for FakeEnv<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeEnv")
            .field("platform", &self.platform)
            .finish_non_exhaustive()
    }
}

impl mm_storage_collect::common::Env for FakeEnv<'_> {
    fn platform(&self) -> &str {
        self.platform
    }
    fn time(&mut self) -> f64 {
        mm_storage_collect::common::wall_time()
    }
    fn monotonic(&mut self) -> f64 {
        match self.clock.as_mut() {
            Some(c) => c(),
            None => mm_storage_collect::common::monotonic(),
        }
    }
    fn work(
        &mut self,
        mode: &str,
        payload: Option<&serde_json::Value>,
        timeout: f64,
    ) -> (Option<serde_json::Value>, Option<&'static str>) {
        let (doc, reason) = (self.work)(mode, payload.unwrap_or(&serde_json::Value::Null), timeout);
        (doc, reason.as_deref().map(reason_static))
    }
}

/// The name of the child test that each storage test binary carries (`#[test] fn storage_worker_child()`
/// calling [`worker_child`]).
pub const WORKER_TEST: &str = "storage_worker_child";

/// The shell glue of [`worker_argv`]: runs the test binary's worker child test with the worker's arguments
/// after `--`, keeps only the worker's output line (libtest prints its own lines), and exits with its code.
const WORKER_SH: &str = r#"m=$1; e=$2; shift 2
out=$(MM_T3_WORKER="$m" "$e" --exact storage_worker_child --nocapture --test-threads 1 -- "$@" 2>/dev/null)
rc=$?
printf '%s\n' "$out" | sed -n 's/^MM-T3-WORKER://p'
exit $rc"#;

/// The worker argv prefix for a real collection in a test. The `mm` binary runs `mm __storage-worker <module>`;
/// there is no `mm` binary in the workspace yet, so this test binary is its own worker: [`worker_child`] calls
/// `collect::worker_main(module, args)` exactly as the binary's hidden verb does.
///
/// # Panics
/// When this executable's path is not text.
#[must_use]
#[allow(clippy::unwrap_used)]
pub fn worker_argv(module: &str) -> Vec<String> {
    let exe = std::env::current_exe()
        .unwrap()
        .into_os_string()
        .into_string()
        .unwrap();
    vec![
        "/bin/sh".into(),
        "-c".into(),
        WORKER_SH.into(),
        "sh".into(),
        module.into(),
        exe,
    ]
}

/// The worker side of [`worker_argv`]: with `MM_T3_WORKER` set, run `collect::worker_main` on the arguments
/// after `--`, print its line with a marker, and exit with its code. Without it, do nothing.
pub fn worker_child() {
    use std::io::Write;
    let Some(module) = std::env::var_os("MM_T3_WORKER") else {
        return;
    };
    let args: Vec<String> = std::env::args().skip_while(|a| a != "--").skip(1).collect();
    let (code, line) = mm_storage_collect::collect::worker_main(&module.to_string_lossy(), &args)
        .unwrap_or((2, None));
    let mut out = std::io::stdout().lock();
    if let Some(line) = line {
        let _ = writeln!(out, "\nMM-T3-WORKER:{line}");
    }
    let _ = out.flush();
    std::process::exit(code);
}
