// SPDX-License-Identifier: Apache-2.0
//! The macOS backend (`mmplat_darwin.py`): sysctl, the Mach host statistics, KERN_PROCARGS2, kern.boottime,
//! through `mm-sys`. Nothing here runs a subprocess.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::pytext::{strip, utf8_lossy};
use crate::{MachineFacts, Plat, num, opt_num};

const MB: f64 = 1_048_576.0; // 2**20

/// A sysctl reader: the raw value of a name, `None` when it is missing (`mm_sys::sysctl_raw`, or a test's table).
pub type SysctlReader = Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;

/// The macOS backend. `PAGE` and `CORES` are read when it is built (Python reads them at import).
#[derive(Clone)]
pub struct Darwin {
    page: u64,
    cores: u64,
    /// None: the real sysctl. Some: [`Darwin::with_sysctl`]'s reader (a test seam).
    sysctl: Option<SysctlReader>,
}

impl std::fmt::Debug for Darwin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Darwin")
            .field("page", &self.page)
            .field("cores", &self.cores)
            .field(
                "sysctl",
                &if self.sysctl.is_some() {
                    "reader"
                } else {
                    "real"
                },
            )
            .finish()
    }
}

impl Default for Darwin {
    fn default() -> Self {
        Self::new()
    }
}

/// `sysctl_int` on raw bytes: 4 bytes `<i`, 8 bytes `<q`, else `None`.
pub(crate) fn int_of(raw: &[u8]) -> Option<i64> {
    if let Ok(b) = <[u8; 4]>::try_from(raw) {
        return Some(i64::from(i32::from_le_bytes(b)));
    }
    if let Ok(b) = <[u8; 8]>::try_from(raw) {
        return Some(i64::from_le_bytes(b));
    }
    None
}

/// Python `x or default` for an optional int: `None` and 0 take the default.
fn or_default(v: Option<i64>, default: u64) -> u64 {
    v.filter(|n| *n != 0)
        .map_or(default, |n| u64::try_from(n).unwrap_or(default))
}

/// `swapusage` on the raw `vm.swapusage` (struct xsw_usage: u64 total, avail, used; ...).
pub(crate) fn swap_of(raw: &[u8]) -> Option<(f64, f64)> {
    let word = |i: usize| -> Option<u64> {
        let end = i.checked_add(8)?;
        Some(u64::from_le_bytes(raw.get(i..end)?.try_into().ok()?))
    };
    let (total, used) = (word(0)?, word(16)?);
    Some((total as f64 / MB, used as f64 / MB))
}

/// `proc_argv` on raw KERN_PROCARGS2 bytes: argc, the executable path, NUL padding, then argc NUL-ended words.
pub(crate) fn argv_of(raw: &[u8]) -> Option<Vec<OsString>> {
    let head: [u8; 4] = raw.get(..4)?.try_into().ok()?;
    let argc = i32::from_ne_bytes(head);
    let rest = raw.get(4..)?;
    let end = rest.iter().position(|b| *b == 0);
    let end = match end {
        Some(e) if argc >= 1 => e,
        _ => return None,
    };
    let tail = rest.get(end..)?;
    let start = tail.iter().position(|b| *b != 0).unwrap_or(tail.len());
    let words: Vec<&[u8]> = tail.get(start..)?.split(|b| *b == 0).collect();
    let argc = usize::try_from(argc).ok()?;
    if words.len() < argc {
        return None;
    }
    Some(
        words
            .into_iter()
            .take(argc)
            .map(|w| OsString::from_vec(w.to_vec()))
            .collect(),
    )
}

/// `boot_time` on the raw kern.boottime (struct timeval, `<qq`).
pub(crate) fn boot_of(raw: &[u8]) -> Option<f64> {
    let sec = i64::from_le_bytes(raw.get(..8)?.try_into().ok()?);
    let usec = i64::from_le_bytes(raw.get(8..16)?.try_into().ok()?);
    Some(sec as f64 + usec as f64 / 1e6)
}

/// `machine_facts`' CPU name: the brand string before its first NUL, decoded (replace) and stripped; `None` if empty.
pub(crate) fn model_of(brand: Option<&[u8]>) -> Option<String> {
    let brand = brand?;
    let cut = brand.split(|b| *b == 0).next().unwrap_or(brand);
    let text = utf8_lossy(cut);
    let model = strip(&text);
    (!model.is_empty()).then(|| model.to_string())
}

/// [`Darwin::facts_from`].
fn facts_from(sysctl_raw: &dyn Fn(&str) -> Option<Vec<u8>>) -> MachineFacts {
    let int = |n: &str| sysctl_raw(n).and_then(|r| int_of(&r));
    let brand = sysctl_raw("machdep.cpu.brand_string");
    let mem = int("hw.memsize");
    MachineFacts {
        cores: int("hw.ncpu"),
        p_cores: int("hw.perflevel0.logicalcpu"),
        e_cores: int("hw.perflevel1.logicalcpu"),
        cpu_model: model_of(brand.as_deref()),
        ram_mb: mem.filter(|m| *m > 0).map(|m| m / 1_048_576),
    }
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| (*x).to_string()).collect()
}

impl Darwin {
    /// Build the backend: `PAGE = sysctl_int("vm.pagesize") or 16384`, `CORES = sysctl_int("hw.ncpu") or 10`.
    pub fn new() -> Self {
        let sysctl_int = |n: &str| mm_sys::sysctl_raw(n).and_then(|r| int_of(&r));
        Darwin {
            page: or_default(sysctl_int("vm.pagesize"), 16384),
            cores: or_default(sysctl_int("hw.ncpu"), 10),
            sysctl: None,
        }
    }

    /// `machine_facts()` from a sysctl reader (the raw value of a name): `hw.ncpu`, `hw.perflevel0.logicalcpu`,
    /// `hw.perflevel1.logicalcpu`, `machdep.cpu.brand_string`, `hw.memsize`. Tests give a table instead of sysctl.
    pub fn facts_from(sysctl_raw: &dyn Fn(&str) -> Option<Vec<u8>>) -> MachineFacts {
        facts_from(sysctl_raw)
    }

    /// The backend with its sysctl reads from `reader` (a test seam): `PAGE`, `CORES`, `sysctl_raw`,
    /// `sysctl_int`, `swapusage`, the sysctl readings of `memory_readings`, `boot_time`, `machine_facts` and
    /// `kern.argmax`. The Mach statistics (`vm_stats`, `cpu_ticks`) and KERN_PROCARGS2 stay real calls.
    pub fn with_sysctl(reader: SysctlReader) -> Self {
        let sysctl_int = |n: &str| reader(n).and_then(|r| int_of(&r));
        Darwin {
            page: or_default(sysctl_int("vm.pagesize"), 16384),
            cores: or_default(sysctl_int("hw.ncpu"), 10),
            sysctl: Some(reader),
        }
    }
}

impl Plat for Darwin {
    fn name(&self) -> &'static str {
        "darwin"
    }

    fn sysctl_raw(&self, name: &str) -> Option<Vec<u8>> {
        match &self.sysctl {
            Some(reader) => reader(name),
            None => mm_sys::sysctl_raw(name),
        }
    }

    fn sysctl_int(&self, name: &str) -> Option<i64> {
        int_of(&self.sysctl_raw(name)?)
    }

    fn swapusage(&self) -> Option<(f64, f64)> {
        swap_of(&self.sysctl_raw("vm.swapusage")?)
    }

    fn vm_stats(&self) -> Option<mm_sys::VmStatistics64> {
        mm_sys::vm_statistics64()
    }

    fn cpu_ticks(&self) -> Option<Vec<i64>> {
        mm_sys::cpu_load_ticks().map(|t| t.iter().map(|v| i64::from(*v)).collect())
    }

    fn page(&self) -> u64 {
        self.page
    }

    fn cores(&self) -> u64 {
        self.cores
    }

    fn memory_readings(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert(
            "free_pct".into(),
            self.sysctl_int("kern.memorystatus_level")
                .map_or(Value::Null, Value::from),
        );
        let su = self.swapusage();
        m.insert("swap_total_mb".into(), opt_num(su.map(|s| s.0)));
        m.insert("swap_used_mb".into(), opt_num(su.map(|s| s.1)));
        let comp = self
            .vm_stats()
            .map(|vm| f64::from(vm.compressor_page_count) * self.page as f64 / MB);
        m.insert("comp_mb".into(), opt_num(comp));
        m.insert(
            "pressure".into(),
            self.sysctl_int("kern.memorystatus_vm_pressure_level")
                .map_or(Value::Null, Value::from),
        );
        let seg = self.sysctl_int("vm.compressor.segment.total");
        let lim = self.sysctl_int("vm.compressor.segment.limit");
        let seg_pct = match (seg, lim) {
            (Some(seg), Some(lim)) if lim != 0 => Some(num(seg as f64 * 100.0 / lim as f64)),
            _ => None,
        };
        m.insert("seg_pct".into(), seg_pct.unwrap_or(Value::Null));
        m
    }

    fn proc_argv(&self, pid: i64) -> Option<Vec<OsString>> {
        let size = self.sysctl_int("kern.argmax")?;
        if size <= 4 {
            return None;
        }
        // ctypes.c_int(int(pid)) keeps the low 32 bits.
        let pid32 = pid as i32;
        let raw = mm_sys::procargs2(pid32, usize::try_from(size).ok()?)?;
        if raw.len() < 4 {
            return None;
        }
        argv_of(&raw)
    }

    fn boot_time(&self) -> Option<f64> {
        boot_of(&self.sysctl_raw("kern.boottime")?)
    }

    fn machine_facts(&self) -> MachineFacts {
        facts_from(&|n| self.sysctl_raw(n))
    }

    fn ps_argv(&self) -> Option<Vec<String>> {
        Some(s(&["/bin/ps", "-axo", "pid=,ppid=,rss=,%cpu=,comm="]))
    }

    fn ps_args_argv(&self) -> Option<Vec<String>> {
        Some(s(&["/bin/ps", "-axo", "args="]))
    }

    fn ps_lstart_argv(&self, pid: i64) -> Option<Vec<String>> {
        Some(vec![
            "/bin/ps".into(),
            "-o".into(),
            "lstart=".into(),
            "-p".into(),
            pid.to_string(),
        ])
    }

    fn lsof(&self) -> Option<String> {
        Some("/usr/sbin/lsof".into())
    }

    fn data_volume(&self) -> &'static str {
        "/System/Volumes/Data"
    }

    fn command_readings(&self) -> bool {
        true
    }

    fn kernel_log(&self) -> Option<&'static str> {
        Some("/usr/bin/log")
    }

    fn pmset(&self) -> Option<&'static str> {
        Some("/usr/bin/pmset")
    }

    fn panic_dir(&self) -> Option<&'static str> {
        Some("/Library/Logs/DiagnosticReports")
    }

    fn user_temp_argv(&self) -> Option<Vec<String>> {
        Some(s(&["/usr/bin/getconf", "DARWIN_USER_TEMP_DIR"]))
    }

    fn service(&self) -> &'static str {
        "launchd"
    }

    fn evidence_argvs(&self) -> Vec<Vec<String>> {
        vec![
            s(&["/usr/bin/vm_stat"]),
            s(&[
                "/usr/sbin/sysctl",
                "vm.swapusage",
                "vm.loadavg",
                "vm.compressor.segment.total",
                "kern.memorystatus_level",
            ]),
            s(&["/usr/bin/memory_pressure", "-Q"]),
        ]
    }

    fn banner_argv(&self, text: &str) -> Option<Vec<String>> {
        Some(vec![
            "/usr/bin/osascript".into(),
            "-e".into(),
            format!("display notification \"{text}\" with title \"machine-manager\""),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_parsers() {
        assert_eq!(int_of(&7i32.to_le_bytes()), Some(7));
        assert_eq!(int_of(&(-2i32).to_le_bytes()), Some(-2));
        assert_eq!(int_of(&(1i64 << 40).to_le_bytes()), Some(1 << 40));
        assert_eq!(int_of(b"abc"), None);
        let mut sw = Vec::new();
        for v in [2048u64 << 20, 1024 << 20, 512 << 20] {
            sw.extend_from_slice(&v.to_le_bytes());
        }
        assert_eq!(swap_of(&sw), Some((2048.0, 512.0)));
        assert_eq!(swap_of(&sw[..23]), None);
        let mut bt = Vec::new();
        bt.extend_from_slice(&100i64.to_le_bytes());
        bt.extend_from_slice(&500_000i64.to_le_bytes());
        assert_eq!(boot_of(&bt), Some(100.5));
        assert_eq!(
            model_of(Some(b"  Apple M4 \0junk")),
            Some("Apple M4".into())
        );
        assert_eq!(model_of(Some(b"\0")), None);
        assert_eq!(model_of(None), None);
    }

    #[test]
    fn procargs_parser() {
        let mut raw = 2i32.to_ne_bytes().to_vec();
        raw.extend_from_slice(b"/bin/sleep\0\0\0\0sleep\x00\xff5\0PATH=x\0");
        let want: Vec<OsString> = vec![
            OsString::from("sleep"),
            OsString::from_vec(b"\xff5".to_vec()),
        ];
        assert_eq!(argv_of(&raw), Some(want));
        let mut zero = 0i32.to_ne_bytes().to_vec();
        zero.extend_from_slice(b"/x\0a\0");
        assert_eq!(argv_of(&zero), None);
        let mut nonul = 1i32.to_ne_bytes().to_vec();
        nonul.extend_from_slice(b"/x");
        assert_eq!(argv_of(&nonul), None);
        let mut short = 3i32.to_ne_bytes().to_vec();
        short.extend_from_slice(b"/x\0a\0");
        assert_eq!(argv_of(&short), None);
    }

    #[test]
    fn commands_and_banner() {
        let d = Darwin::new();
        assert_eq!(
            d.ps_lstart_argv(42),
            Some(vec![
                "/bin/ps".into(),
                "-o".into(),
                "lstart=".into(),
                "-p".into(),
                "42".into()
            ])
        );
        assert_eq!(
            d.banner_argv("hi").and_then(|v| v.get(2).cloned()),
            Some("display notification \"hi\" with title \"machine-manager\"".to_string())
        );
        assert_eq!(d.data_volume(), "/System/Volumes/Data");
    }

    #[test]
    fn facts_from_a_sysctl_table() {
        let table = |n: &str| -> Option<Vec<u8>> {
            match n {
                "hw.ncpu" => Some(12_i32.to_le_bytes().to_vec()),
                "hw.perflevel0.logicalcpu" => Some(8_i32.to_le_bytes().to_vec()),
                "hw.memsize" => Some((36_i64 << 30).to_le_bytes().to_vec()),
                "machdep.cpu.brand_string" => Some(b"  Test CPU \0junk".to_vec()),
                "vm.pagesize" => Some(4096_i64.to_le_bytes().to_vec()),
                _ => None,
            }
        };
        let want = MachineFacts {
            cores: Some(12),
            p_cores: Some(8),
            e_cores: None,
            cpu_model: Some("Test CPU".into()),
            ram_mb: Some(36 * 1024),
        };
        assert_eq!(Darwin::facts_from(&table), want);
        let d = Darwin::with_sysctl(Arc::new(table));
        assert_eq!(d.machine_facts(), want);
        assert_eq!((d.page(), d.cores()), (4096, 12));
        assert_eq!(d.sysctl_int("hw.perflevel0.logicalcpu"), Some(8));
        assert_eq!(d.boot_time(), None);
        let empty = Darwin::with_sysctl(Arc::new(|_: &str| None));
        assert_eq!(empty.machine_facts(), MachineFacts::default());
        assert_eq!((empty.page(), empty.cores()), (16384, 10));
        assert!(format!("{empty:?}").contains("reader"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn live_readings_are_sane() {
        let d = Darwin::new();
        assert!(d.page() >= 4096 && d.cores() >= 1);
        let f = d.machine_facts();
        assert!(f.cores.unwrap_or(0) >= 1);
        assert!(f.ram_mb.unwrap_or(0) > 0);
        let m = d.memory_readings();
        let keys: Vec<&str> = m.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "free_pct",
                "swap_total_mb",
                "swap_used_mb",
                "comp_mb",
                "pressure",
                "seg_pct"
            ]
        );
        assert!(m.get("free_pct").is_some_and(Value::is_i64));
        assert!(d.cpu_ticks().is_some_and(|t| t.len() == 4));
        assert!(d.boot_time().is_some_and(|t| t > 1e9));
        let own = d
            .proc_argv(i64::from(std::process::id()))
            .unwrap_or_default();
        assert!(!own.is_empty());
        assert_eq!(d.sysctl_int("no.such.name"), None);
    }
}
