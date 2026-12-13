// SPDX-License-Identifier: Apache-2.0
//! The Linux backend (`mmplat_linux.py`): /proc memory, swap, PSI, CPU and process identities, with cgroup
//! limits. Pure parsers take fixture text. It is not cfg-gated: every /proc and /sys path is read under
//! `root` ("/" by default), so tests on any system feed fixture files. Only `signal_process` needs Linux itself
//! (pidfds); elsewhere it fails closed as the Python does without `os.pidfd_open`.

use std::ffi::OsString;
use std::io::Read;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::posixpath::{commonpath, dirname, join, normpath, relpath};
use crate::pytext::{
    ascii_lossy, bytes_isdigit, bytes_strip, isdigit, py_float, py_int, py_int_wide, split_ws,
    splitlines, strip, utf8_lossy,
};
use crate::{MachineFacts, OsError, Plat, SignalError, num, opt_num, sigcont, sigstop};

const READ_MAX: u64 = 1 << 20;

/// The Linux backend.
#[derive(Debug, Clone)]
pub struct Linux {
    /// The folder that stands for `/` when reading /proc and /sys ("/" on a real host).
    pub root: PathBuf,
    /// `_PS`: the first executable of /bin/ps, /usr/bin/ps on this host (not under `root`, as in the Python).
    pub ps: Option<String>,
    /// `LSOF`: the first executable of /usr/bin/lsof, /usr/sbin/lsof on this host.
    pub lsof: Option<String>,
    /// `PAGE`: `os.sysconf("SC_PAGE_SIZE") or 4096` on this host.
    pub page: u64,
    /// `CORES`: `os.cpu_count() or 10` on this host.
    pub cores: u64,
    /// `PSI_SUPPORTED`: `/proc/pressure/memory` exists (under `root`).
    pub psi_supported: bool,
}

impl Default for Linux {
    fn default() -> Self {
        Self::new()
    }
}

/// `_first_exe(paths)`: the first path that is a regular file (links followed) and executable for this user.
fn first_exe(paths: &[&str]) -> Option<String> {
    paths
        .iter()
        .find(|p| {
            std::fs::metadata(p).is_ok_and(|m| m.is_file())
                && rustix::fs::access(**p, rustix::fs::Access::EXEC_OK).is_ok()
        })
        .map(|p| (*p).to_string())
}

// --------------------------------------------------------------------------------------------- pure parsers

/// `parse_proc_stat_cpu`: the first `cpu` line -> (user, system, idle, nice, iowait, irq, softirq, steal).
pub fn parse_proc_stat_cpu(text: &str) -> Option<Vec<i64>> {
    for line in splitlines(text) {
        let parts = split_ws(line);
        if parts.first() != Some(&"cpu") {
            continue;
        }
        let mut v = Vec::new();
        for x in parts.iter().skip(1).take(8) {
            v.push(py_int(x)?);
        }
        if v.len() < 4 {
            return None;
        }
        v.resize(8, 0); // an old kernel shows fewer columns
        let g = |i: usize| v.get(i).copied().unwrap_or(0);
        return Some(vec![g(0), g(2), g(3), g(1), g(4), g(5), g(6), g(7)]);
    }
    None
}

/// `parse_proc_stat_btime`: the `btime` line -> boot time in epoch seconds.
pub fn parse_proc_stat_btime(text: &str) -> Option<f64> {
    for line in splitlines(text) {
        let parts = split_ws(line);
        if let [key, value] = parts.as_slice()
            && *key == "btime"
        {
            // Python `float(int(value))`: exact int, correctly rounded (`i128 as f64` rounds to nearest).
            return py_int_wide(value).map(|v| v as f64);
        }
    }
    None
}

/// `parse_cmdline`: /proc/<pid>/cmdline bytes -> the words, or `None` when empty.
pub fn parse_cmdline(raw: Option<&[u8]>) -> Option<Vec<OsString>> {
    let raw = raw.filter(|r| !r.is_empty())?;
    let body = raw.strip_suffix(b"\0").unwrap_or(raw);
    Some(
        body.split(|b| *b == 0)
            .map(|w| OsString::from_vec(w.to_vec()))
            .collect(),
    )
}

/// `parse_meminfo_total_mb`: the first `MemTotal:` line -> MB (kB // 1024), `None` when invalid or not positive.
pub fn parse_meminfo_total_mb(text: &str) -> Option<i64> {
    for line in splitlines(text) {
        let parts = split_ws(line);
        if parts.first() == Some(&"MemTotal:") && parts.len() >= 2 {
            let kb = py_int_wide(parts.get(1)?)?;
            return (kb > 0).then(|| i64::try_from(kb / 1024).ok()).flatten();
        }
    }
    None
}

/// `parse_cpuinfo_model`: the first `model name`, else `Hardware`, else `Processor` with a value.
pub fn parse_cpuinfo_model(text: &str) -> Option<String> {
    const KEYS: [&str; 3] = ["model name", "Hardware", "Processor"];
    let mut found: [Option<&str>; 3] = [None; 3];
    for line in splitlines(text) {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let (key, value) = (strip(key), strip(value));
        if value.is_empty() {
            continue;
        }
        if let Some(i) = KEYS.iter().position(|k| *k == key)
            && let Some(slot) = found.get_mut(i)
            && slot.is_none()
        {
            *slot = Some(value);
        }
    }
    found.iter().flatten().next().map(|v| (*v).to_string())
}

/// `parse_meminfo`: valid non-negative sizes in KiB (`Key: N kB`, N all digits); the last line of a key wins.
/// A digit that is not decimal (`²`) passes Python's `isdigit` and then makes `int` raise ValueError (an
/// uncaught crash there); here that line is skipped.
pub fn parse_meminfo(text: &str) -> MemInfo {
    let mut out = MemInfo::new();
    for (name, v) in meminfo_wide(text) {
        // MemInfo holds i64 (PORT.md, Explicit exceptions 5): a size beyond i64 leaves its key out here;
        // `parse_memory` reads the exact sizes.
        if let Ok(v) = i64::try_from(v) {
            out.insert(name, v);
        }
    }
    out
}

/// `parse_meminfo` with every size exact up to i128 (R2a B4): (key, KiB) pairs, a later line of a key replacing
/// its value in place.
fn meminfo_wide(text: &str) -> Vec<(String, i128)> {
    let mut out: Vec<(String, i128)> = Vec::new();
    for line in splitlines(text) {
        let p = split_ws(line);
        if let [key, n, unit] = p.as_slice()
            && let Some(name) = key.strip_suffix(':')
            && *unit == "kB"
            && isdigit(n)
            && let Some(v) = py_int_wide(n)
        {
            match out.iter_mut().find(|(key, _)| key == name) {
                Some(slot) => slot.1 = v,
                None => out.push((name.to_string(), v)),
            }
        }
    }
    out
}

/// The dict `parse_meminfo` returns: keys in first-insertion order; a later line of a key replaces its value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemInfo(Vec<(String, i64)>);

impl MemInfo {
    /// An empty map.
    pub fn new() -> Self {
        MemInfo(Vec::new())
    }
    /// `d[k] = v`.
    pub fn insert(&mut self, k: String, v: i64) {
        match self.0.iter_mut().find(|(key, _)| *key == k) {
            Some(slot) => slot.1 = v,
            None => self.0.push((k, v)),
        }
    }
    /// `d.get(k)`.
    pub fn get(&self, k: &str) -> Option<i64> {
        self.0.iter().find(|(key, _)| key == k).map(|(_, v)| *v)
    }
    /// The (key, KiB) pairs in order.
    pub fn entries(&self) -> &[(String, i64)] {
        &self.0
    }
}

/// `parse_psi`: memory PSI `some`/`full` avg10 shares (0..100); the last valid value of a kind wins.
pub fn parse_psi(text: &str) -> (Option<f64>, Option<f64>) {
    let (mut some, mut full) = (None, None);
    for line in splitlines(text) {
        let p = split_ws(line);
        let slot = match p.first() {
            Some(&"some") => &mut some,
            Some(&"full") => &mut full,
            _ => continue,
        };
        for item in p.iter().skip(1) {
            if let Some(v) = item.strip_prefix("avg10=").and_then(py_float)
                && v.is_finite()
                && (0.0..=100.0).contains(&v)
            {
                *slot = Some(v);
            }
        }
    }
    (some, full)
}

/// `parse_memory(meminfo, psi, psi_supported)`: the Linux sample's memory part, in the Python key order.
pub fn parse_memory(meminfo: &str, psi: &str, psi_supported: bool) -> Map<String, Value> {
    let m = meminfo_wide(meminfo);
    let get = |k: &str| m.iter().find(|(key, _)| key == k).map(|(_, v)| *v);
    let (some, full) = parse_psi(psi);
    let (total, available) = (get("MemTotal"), get("MemAvailable"));
    let (swap, swapfree) = (get("SwapTotal"), get("SwapFree"));
    let free_pct = match (total, available) {
        (Some(t), Some(a)) if t != 0 && a <= t => Some(a as f64 * 100.0 / t as f64),
        _ => None,
    };
    let swap_used = match (swap, swapfree) {
        (Some(s), Some(f)) if f <= s => Some(s.saturating_sub(f) as f64 / 1024.0),
        _ => None,
    };
    let mut out = Map::new();
    out.insert("linux".into(), Value::from(1));
    out.insert(
        "psi_supported".into(),
        Value::from(i64::from(psi_supported)),
    );
    out.insert("free_pct".into(), opt_num(free_pct));
    out.insert(
        "swap_total_mb".into(),
        opt_num(swap.map(|s| s as f64 / 1024.0)),
    );
    out.insert("swap_used_mb".into(), opt_num(swap_used));
    out.insert("comp_mb".into(), Value::Null);
    out.insert("seg_pct".into(), Value::Null);
    out.insert("pressure".into(), Value::Null);
    out.insert("psi_some_pct".into(), opt_num(some));
    out.insert("psi_full_pct".into(), opt_num(full));
    out
}

/// `_mount_word`: mountinfo's `\NNN` octal escapes -> the character with that code.
fn mount_word(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while let Some(&c) = chars.get(i) {
        let octal = |j: usize| chars.get(j).and_then(|d| d.to_digit(8));
        if c == '\\'
            && let (Some(a), Some(b), Some(d)) = (
                octal(i.wrapping_add(1)),
                octal(i.wrapping_add(2)),
                octal(i.wrapping_add(3)),
            )
        {
            // Three octal digits: at most 0o777, so no overflow.
            let code = a
                .saturating_mul(64)
                .saturating_add(b.saturating_mul(8))
                .saturating_add(d);
            out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
            i = i.saturating_add(4);
            continue;
        }
        out.push(c);
        i = i.saturating_add(1);
    }
    out
}

/// `parse_proc_start`: /proc/PID/stat start ticks (field 22, after the last ')'), as text; `None` when invalid.
pub fn parse_proc_start(text: &str) -> Option<String> {
    let close = text.rfind(')')?;
    let tail = crate_slice_chars(text, close, 2)?;
    // Exact at any size, as Python's `str(int(...))` (R2a B4).
    let ticks = match mm_base::py::int_parse(split_ws(tail).get(19)?, 10)? {
        Value::Number(n) => mm_base::pyjson::number_text(&n),
        _ => return None,
    };
    (!ticks.starts_with('-')).then_some(ticks)
}

/// Python `text[i + skip:]` where `i` is the byte index of an ASCII character (`)`): `None` never happens for a
/// valid index; slicing past the end gives "".
fn crate_slice_chars(text: &str, byte_index: usize, skip: usize) -> Option<&str> {
    let mut rest = text.get(byte_index..)?.chars();
    for _ in 0..skip {
        if rest.next().is_none() {
            return Some("");
        }
    }
    Some(rest.as_str())
}

fn parse_proc_parent(text: &str) -> Option<i64> {
    let close = text.rfind(')')?;
    let tail = crate_slice_chars(text, close, 2)?;
    py_int(split_ws(tail).get(1)?)
}

/// Python `int(text) / 2**20` for a string of ASCII digits (any length): the correctly rounded float.
fn digits_mib(digits: &[u8]) -> Option<f64> {
    std::str::from_utf8(digits)
        .ok()?
        .parse::<f64>()
        .ok()
        .map(|v| v / 1_048_576.0)
}

/// `cap_bytes < 1 << 60` for a string of ASCII digits (any length).
fn digits_below_2_60(digits: &[u8]) -> bool {
    let trimmed: &[u8] = {
        let start = digits
            .iter()
            .position(|b| *b != b'0')
            .unwrap_or(digits.len());
        digits.get(start..).unwrap_or(&[])
    };
    if trimmed.len() > 19 {
        return false;
    }
    std::str::from_utf8(trimmed)
        .ok()
        .and_then(|s| {
            if s.is_empty() {
                Some(0)
            } else {
                s.parse::<u64>().ok()
            }
        })
        .is_some_and(|v| v < 1 << 60)
}

// --------------------------------------------------------------------------------------------- the backend

impl Linux {
    /// The backend of this host: root "/", the host's ps, lsof, page size and CPU count.
    pub fn new() -> Self {
        Self::with_root(PathBuf::from("/"))
    }

    /// The backend reading /proc and /sys under `root` (tests). ps, lsof, the page size and the CPU count stay
    /// the host's, as in the Python module.
    pub fn with_root(root: PathBuf) -> Self {
        let mut l = Linux {
            root,
            ps: first_exe(&["/bin/ps", "/usr/bin/ps"]),
            lsof: first_exe(&["/usr/bin/lsof", "/usr/sbin/lsof"]),
            page: mm_sys::page_size().filter(|p| *p != 0).unwrap_or(4096),
            cores: mm_sys::cpu_count().filter(|c| *c != 0).unwrap_or(10),
            psi_supported: false,
        };
        l.psi_supported = l.at("/proc/pressure/memory").exists();
        l
    }

    /// The real path of an absolute path under `root`.
    pub fn at(&self, abs: &str) -> PathBuf {
        if self.root == Path::new("/") {
            PathBuf::from(abs)
        } else {
            self.root.join(abs.trim_start_matches('/'))
        }
    }

    /// `_read(path, limit)`: at most `limit` bytes, or `None` on any error (a folder too).
    fn read(&self, abs: &str, limit: u64) -> Option<Vec<u8>> {
        let f = std::fs::File::open(self.at(abs)).ok()?;
        let mut out = Vec::new();
        f.take(limit).read_to_end(&mut out).ok()?;
        Some(out)
    }

    fn read_ascii(&self, abs: &str) -> Option<String> {
        self.read(abs, READ_MAX).map(|r| ascii_lossy(&r))
    }

    /// `cgroup_memory()`: (limit, room) in MiB. (None, None) unlimited; (Some(0), None) unknown; a malformed or
    /// unreadable bound never becomes unlimited.
    pub fn cgroup_memory(&self) -> (Option<f64>, Option<f64>) {
        let (Some(raw), Some(mounts)) = (
            self.read("/proc/self/cgroup", 65536),
            self.read("/proc/self/mountinfo", READ_MAX),
        ) else {
            return (Some(0.0), None);
        };
        let raw = utf8_lossy(&raw);
        let groups: Vec<Vec<&str>> = splitlines(&raw)
            .into_iter()
            .map(|l| l.splitn(3, ':').collect())
            .collect();
        fn field<'a>(x: &[&'a str], i: usize) -> &'a str {
            x.get(i).copied().unwrap_or("")
        }
        let unified = groups
            .iter()
            .find(|x| x.len() == 3 && field(x, 0) == "0" && field(x, 1).is_empty())
            .map(|x| field(x, 2));
        let legacy = groups
            .iter()
            .find(|x| x.len() == 3 && field(x, 1).split(',').any(|c| c == "memory"))
            .map(|x| field(x, 2));
        // On hybrid systems the explicit v1 memory membership owns the controller.
        let use_unified = legacy.is_none();
        let Some(entry) = (if use_unified { unified } else { legacy }) else {
            return (None, None);
        };
        let mounts = utf8_lossy(&mounts);
        let mut candidates: Vec<(usize, String, String)> = Vec::new();
        for line in splitlines(&mounts) {
            let Some((before, after)) = line.split_once(" - ") else {
                continue;
            };
            let (left, right) = (split_ws(before), split_ws(after));
            if left.len() < 5 || right.len() < 3 {
                continue;
            }
            let fstype = right.first().copied().unwrap_or("");
            let wanted = if use_unified {
                fstype == "cgroup2"
            } else {
                fstype == "cgroup"
                    && right
                        .get(2)
                        .is_some_and(|o| o.split(',').any(|c| c == "memory"))
            };
            if !wanted {
                continue;
            }
            let root = normpath(&mount_word(left.get(3).copied().unwrap_or("")));
            let mount = mount_word(left.get(4).copied().unwrap_or(""));
            let entry_norm = normpath(entry);
            if !root.starts_with('/') || !mount.starts_with('/') || !entry_norm.starts_with('/') {
                continue;
            }
            if commonpath(&root, &entry_norm).as_deref() != Some(root.as_str()) {
                continue;
            }
            let path = join(&mount, &relpath(&entry_norm, &root));
            candidates.push((root.chars().count(), normpath(&mount), normpath(&path)));
        }
        // The widest view retains ancestor limits hidden by a subtree bind mount.
        let Some((_, root, mut path)) = candidates.into_iter().min() else {
            return (Some(0.0), None);
        };
        let (cap_name, used_name) = if use_unified {
            ("memory.max", "memory.current")
        } else {
            ("memory.limit_in_bytes", "memory.usage_in_bytes")
        };
        let (mut limits, mut rooms, mut unknown) = (Vec::<f64>::new(), Vec::<f64>::new(), false);
        // A bound on the walk: dirname reaches `root` in at most one step per path component.
        for _ in 0..=path.len() {
            let cap_path = format!("{path}/{cap_name}");
            let maximum = self.read(&cap_path, 128);
            let current = self.read(&format!("{path}/{used_name}"), 128);
            match maximum {
                None => {
                    // At the hierarchy root the controller may be off. A missing child bound or a present but
                    // unreadable root bound cannot establish safety.
                    let here = self.at(&path);
                    let cap_real = self.at(&cap_path);
                    if !here.is_dir() || std::fs::symlink_metadata(&cap_real).is_ok() {
                        unknown = true;
                    }
                }
                Some(max) => {
                    let m = bytes_strip(&max);
                    if m == b"max" && use_unified {
                    } else if bytes_isdigit(m) {
                        if use_unified || digits_below_2_60(m) {
                            // v1's PAGE_COUNTER_MAX means unlimited
                            match digits_mib(m) {
                                Some(cap) => {
                                    limits.push(cap);
                                    let cur = current
                                        .as_deref()
                                        .map(bytes_strip)
                                        .filter(|c| bytes_isdigit(c));
                                    match cur.and_then(digits_mib) {
                                        Some(used) => rooms.push(if cap - used > 0.0 {
                                            cap - used
                                        } else {
                                            0.0
                                        }),
                                        None => unknown = true,
                                    }
                                }
                                None => unknown = true,
                            }
                        }
                    } else {
                        unknown = true;
                    }
                }
            }
            if path == root {
                break;
            }
            path = dirname(&path);
        }
        let min = |v: &[f64]| v.iter().copied().reduce(f64::min);
        if unknown {
            return (Some(min(&limits).unwrap_or(0.0)), None);
        }
        match min(&limits) {
            Some(l) => (Some(l), min(&rooms)),
            None => (None, None),
        }
    }

    fn stat_text(&self, pid: i64) -> Option<String> {
        self.read(&format!("/proc/{pid}/stat"), 16384)
            .map(|r| utf8_lossy(&r))
    }
}

impl Plat for Linux {
    fn name(&self) -> &'static str {
        "linux"
    }

    fn sysctl_raw(&self, _name: &str) -> Option<Vec<u8>> {
        None
    }

    fn sysctl_int(&self, _name: &str) -> Option<i64> {
        None
    }

    fn swapusage(&self) -> Option<(f64, f64)> {
        let m = parse_meminfo(&self.read_ascii("/proc/meminfo").unwrap_or_default());
        match (m.get("SwapTotal"), m.get("SwapFree")) {
            (Some(t), Some(f)) if f <= t => {
                Some((t as f64 / 1024.0, t.saturating_sub(f) as f64 / 1024.0))
            }
            _ => None,
        }
    }

    fn vm_stats(&self) -> Option<mm_sys::VmStatistics64> {
        None // macOS only (the compressor)
    }

    fn cpu_ticks(&self) -> Option<Vec<i64>> {
        parse_proc_stat_cpu(&self.read_ascii("/proc/stat")?)
    }

    fn page(&self) -> u64 {
        self.page
    }

    fn cores(&self) -> u64 {
        self.cores
    }

    fn memory_readings(&self) -> Map<String, Value> {
        let raw = self.read_ascii("/proc/meminfo");
        let psi = self.read_ascii("/proc/pressure/memory");
        let mut sample = parse_memory(
            raw.as_deref().unwrap_or(""),
            psi.as_deref().unwrap_or(""),
            self.psi_supported,
        );
        // The tightest cgroup memory boundary, parents included: host reclaim cannot raise the cgroup's room.
        let total = raw.as_deref().and_then(parse_meminfo_total_mb);
        let (limit, room) = self.cgroup_memory();
        if let Some(limit) = limit {
            let free = sample.get("free_pct").and_then(Value::as_f64);
            // Python multiplies by `total` here; a None total with a known free_pct (two MemTotal lines that
            // disagree) raises TypeError there. Here the room stays unknown.
            let host_room = match (free, total) {
                (Some(f), Some(t)) => Some(f * t as f64 / 100.0),
                _ => None,
            };
            let value = match (total, host_room, room) {
                (Some(t), Some(h), Some(r)) if t != 0 && limit > 0.0 => {
                    Some(num(h.min(r) * 100.0 / (t as f64).min(limit)))
                }
                _ => None,
            };
            sample.insert("free_pct".into(), value.unwrap_or(Value::Null));
        }
        sample
    }

    fn proc_argv(&self, pid: i64) -> Option<Vec<OsString>> {
        parse_cmdline(
            self.read(&format!("/proc/{pid}/cmdline"), READ_MAX)
                .as_deref(),
        )
    }

    fn boot_time(&self) -> Option<f64> {
        parse_proc_stat_btime(&self.read_ascii("/proc/stat")?)
    }

    fn machine_facts(&self) -> MachineFacts {
        let info = self.read("/proc/cpuinfo", READ_MAX);
        let ram = self
            .read_ascii("/proc/meminfo")
            .and_then(|t| parse_meminfo_total_mb(&t));
        let (limit, _) = self.cgroup_memory();
        let ram_mb = match limit {
            None => ram,
            Some(l) => match ram {
                Some(r) if r != 0 && l > 0.0 => Some(if (r as f64) <= l { r } else { l as i64 }),
                _ => None,
            },
        };
        MachineFacts {
            cores: mm_sys::cpu_count().and_then(|c| i64::try_from(c).ok()),
            p_cores: None,
            e_cores: None,
            cpu_model: info.and_then(|i| parse_cpuinfo_model(&utf8_lossy(&i))),
            ram_mb,
        }
    }

    fn ps_argv(&self) -> Option<Vec<String>> {
        let ps = self.ps.clone()?;
        Some(vec![ps, "-eo".into(), "pid=,ppid=,rss=,%cpu=,comm=".into()])
    }

    fn ps_args_argv(&self) -> Option<Vec<String>> {
        let ps = self.ps.clone()?;
        Some(vec![ps, "-ww".into(), "-eo".into(), "args=".into()])
    }

    fn ps_lstart_argv(&self, pid: i64) -> Option<Vec<String>> {
        let ps = self.ps.clone()?;
        Some(vec![
            ps,
            "-o".into(),
            "lstart=".into(),
            "-p".into(),
            pid.to_string(),
        ])
    }

    fn lsof(&self) -> Option<String> {
        self.lsof.clone()
    }

    fn data_volume(&self) -> &'static str {
        "/"
    }

    fn command_readings(&self) -> bool {
        false
    }

    fn kernel_log(&self) -> Option<&'static str> {
        None
    }

    fn pmset(&self) -> Option<&'static str> {
        None
    }

    fn panic_dir(&self) -> Option<&'static str> {
        None
    }

    fn user_temp_argv(&self) -> Option<Vec<String>> {
        None
    }

    fn service(&self) -> &'static str {
        "systemd"
    }

    fn evidence_argvs(&self) -> Vec<Vec<String>> {
        Vec::new()
    }

    fn banner_argv(&self, _text: &str) -> Option<Vec<String>> {
        None
    }

    fn proc_start(&self, pid: i64) -> Option<String> {
        let ticks = self.stat_text(pid).and_then(|t| parse_proc_start(&t))?;
        let boot = self.read("/proc/sys/kernel/random/boot_id", 128)?;
        let boot = ascii_lossy(&boot);
        Some(format!("linux:{}:{ticks}", strip(&boot)))
    }

    fn proc_parent(&self, pid: i64) -> Option<i64> {
        parse_proc_parent(&self.stat_text(pid)?)
    }

    fn proc_exe(&self, pid: i64) -> Option<PathBuf> {
        std::fs::read_link(self.at(&format!("/proc/{pid}/exe"))).ok()
    }

    fn proc_interpreter(&self, pid: i64, expected: &Path) -> bool {
        let (Ok(a), Ok(b)) = (
            std::fs::metadata(self.at(&format!("/proc/{pid}/exe"))),
            std::fs::metadata(expected),
        ) else {
            return false;
        };
        a.ino() == b.ino() && a.dev() == b.dev()
    }

    fn signal_process(&self, pid: i64, expected: &str, sig: i32) -> Result<(), SignalError> {
        if sig != sigstop() && sig != sigcont() {
            return Err(SignalError::NotPermitted);
        }
        signal_linux(self, pid, expected, sig)
    }
}

/// The pid `os.pidfd_open(int(pid))` gets: past a C int, Python's OverflowError; zero or negative, the kernel's
/// EINVAL (refused here before `Pid::from_raw`, whose debug assertion rejects a negative value: R2a B2).
// Used by the Linux signal path; tested on every system.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn pidfd_target(pid: i64) -> Result<rustix::process::Pid, SignalError> {
    let raw = i32::try_from(pid).map_err(|_| {
        SignalError::Os(OsError::msg(
            "OverflowError",
            "signed integer is greater than maximum",
        ))
    })?;
    let einval = || {
        SignalError::Os(OsError::from_io(&std::io::Error::from(
            rustix::io::Errno::INVAL,
        )))
    };
    if raw <= 0 {
        return Err(einval());
    }
    rustix::process::Pid::from_raw(raw).ok_or_else(einval)
}

#[cfg(target_os = "linux")]
fn signal_linux(l: &Linux, pid: i64, expected: &str, sig: i32) -> Result<(), SignalError> {
    use rustix::process::{PidfdFlags, Signal, pidfd_open, pidfd_send_signal};
    let os = |e: rustix::io::Errno| SignalError::Os(OsError::from_io(&std::io::Error::from(e)));
    let pid_t = pidfd_target(pid)?;
    let fd = pidfd_open(pid_t, PidfdFlags::empty()).map_err(os)?;
    let current = l
        .proc_start(pid)
        .ok_or_else(|| SignalError::Os(OsError::msg("OSError", "process identity unreadable")))?;
    if current != expected {
        return Err(SignalError::Os(OsError::msg(
            "ProcessLookupError",
            "process identity changed",
        )));
    }
    let signal = Signal::from_named_raw(sig).ok_or_else(|| os(rustix::io::Errno::INVAL))?;
    pidfd_send_signal(&fd, signal).map_err(os)
}

#[cfg(not(target_os = "linux"))]
fn signal_linux(_l: &Linux, _pid: i64, _expected: &str, _sig: i32) -> Result<(), SignalError> {
    Err(SignalError::Os(OsError::msg(
        "OSError",
        "Linux pause/resume requires pidfd support (Linux 5.3+)",
    )))
}

#[cfg(test)]
mod tests;
