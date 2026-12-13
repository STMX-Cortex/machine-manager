// SPDX-License-Identifier: Apache-2.0
//! The Linux backend on fixture text and fixture folders (tests/test_linux.py, tests/test_platform.py cases).

use super::*;
use std::fs;

const MEM: &str =
    "MemTotal: 1024000 kB\nMemAvailable: 819200 kB\nSwapTotal: 204800 kB\nSwapFree: 102400 kB\n";
const PSI: &str = "some avg10=0.50 avg60=0.20 avg300=0.10 total=10\nfull avg10=0.10 avg60=0.05 avg300=0.01 total=1\n";
const STAT: &str = include_str!("../../../../../tests/fixtures/proc-stat.txt");
const CMDLINE: &[u8] = include_bytes!("../../../../../tests/fixtures/proc-cmdline.bin");

/// A fixture root folder, removed on drop.
struct Root(PathBuf);

impl Root {
    fn new(files: &[(&str, Option<&[u8]>)]) -> Self {
        // A counter as well: macOS gives SystemTime in microseconds, so two tests in parallel could share a folder.
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let base = std::env::temp_dir().join(format!(
            "mm-c5-plat-{}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for (path, body) in files {
            let p = base.join(path.trim_start_matches('/'));
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            match body {
                Some(b) => fs::write(&p, b).unwrap(),
                // A present but unreadable file: a folder in its place.
                None => fs::create_dir_all(&p).unwrap(),
            }
        }
        fs::create_dir_all(&base).unwrap();
        Root(base)
    }
    fn linux(&self) -> Linux {
        Linux::with_root(self.0.clone())
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn f(v: &Value) -> Option<f64> {
    v.as_f64()
}

#[test]
fn memory_from_meminfo_and_psi() {
    let got = parse_memory(MEM, PSI, true);
    assert_eq!(got.get("free_pct").and_then(f), Some(80.0));
    assert_eq!(got.get("swap_total_mb").and_then(f), Some(200.0));
    assert_eq!(got.get("swap_used_mb").and_then(f), Some(100.0));
    assert_eq!(got.get("comp_mb"), Some(&Value::Null));
    assert_eq!(got.get("psi_some_pct").and_then(f), Some(0.5));
    assert_eq!(got.get("psi_full_pct").and_then(f), Some(0.1));
    let keys: Vec<&str> = got.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "linux",
            "psi_supported",
            "free_pct",
            "swap_total_mb",
            "swap_used_mb",
            "comp_mb",
            "seg_pct",
            "pressure",
            "psi_some_pct",
            "psi_full_pct"
        ]
    );
    assert_eq!(got.get("linux"), Some(&Value::from(1)));
    assert_eq!(
        parse_memory(MEM, PSI, false).get("psi_supported"),
        Some(&Value::from(0))
    );
}

#[test]
fn bad_memory_never_becomes_healthy() {
    for text in [
        String::new(),
        MEM.replace("819200", "9999999"),
        MEM.replace("819200", "-1"),
        MEM.replace(" kB", " MB"),
    ] {
        assert_eq!(
            parse_memory(&text, PSI, true).get("free_pct"),
            Some(&Value::Null),
            "{text}"
        );
    }
    let bad_swap = MEM.replace("102400 kB", "999999 kB");
    assert_eq!(
        parse_memory(&bad_swap, PSI, true).get("swap_used_mb"),
        Some(&Value::Null)
    );
    let off = MEM.replace("204800", "0").replace("102400 kB", "0 kB");
    let s = parse_memory(&off, PSI, true);
    assert_eq!(
        (
            s.get("swap_total_mb").and_then(f),
            s.get("swap_used_mb").and_then(f)
        ),
        (Some(0.0), Some(0.0))
    );
    for bad in ["nan", "inf", "-1", "101", "oops"] {
        assert_eq!(parse_psi(&format!("some avg10={bad}")).0, None, "{bad}");
    }
}

#[test]
fn proc_stat_parsers() {
    assert_eq!(
        parse_proc_stat_cpu(STAT),
        Some(vec![4705, 584, 3699176, 356, 23060, 0, 277, 12])
    );
    assert_eq!(
        parse_proc_stat_cpu("cpu  1 2 3 4\n"),
        Some(vec![1, 3, 4, 2, 0, 0, 0, 0])
    );
    for bad in ["", "cpu0 1 2 3 4 5\n", "cpu  1 x 3 4\n", "cpu  1 2\n"] {
        assert_eq!(parse_proc_stat_cpu(bad), None, "{bad:?}");
    }
    assert_eq!(parse_proc_stat_btime(STAT), Some(1792900000.0));
    for bad in ["", "btime\n", "btime x\n", "cpu 1 2 3 4\n"] {
        assert_eq!(parse_proc_stat_btime(bad), None, "{bad:?}");
    }
}

#[test]
fn cmdline_parser() {
    let words = |v: &[&str]| -> Vec<OsString> { v.iter().map(OsString::from).collect() };
    assert_eq!(
        parse_cmdline(Some(CMDLINE)),
        Some(words(&[
            "/usr/bin/python3",
            "-I",
            "/opt/example/queue/run-queued.py",
            "--",
            "go",
            "test",
            "./..."
        ]))
    );
    assert_eq!(
        parse_cmdline(Some(b"a\0\0b\0")),
        Some(words(&["a", "", "b"]))
    );
    assert_eq!(
        parse_cmdline(Some(b"no-final-nul")),
        Some(words(&["no-final-nul"]))
    );
    assert_eq!(
        parse_cmdline(Some(b"x\xff\0")),
        Some(vec![OsString::from_vec(b"x\xff".to_vec())])
    );
    assert_eq!(parse_cmdline(Some(b"")), None);
    assert_eq!(parse_cmdline(None), None);
}

#[test]
fn meminfo_and_cpuinfo() {
    assert_eq!(parse_meminfo_total_mb(MEM), Some(1000));
    assert_eq!(parse_meminfo_total_mb("MemTotal: 0 kB"), None);
    assert_eq!(
        parse_meminfo_total_mb("MemTotal: x kB\nMemTotal: 2048 kB"),
        None,
        "the first line decides"
    );
    assert_eq!(parse_meminfo_total_mb("MemTotal: 2048"), Some(2));
    let fx = |name: &str| {
        fs::read_to_string(format!(
            "{}/../../../tests/fixtures/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    };
    assert_eq!(
        parse_cpuinfo_model(&fx("proc-cpuinfo-x86.txt")).as_deref(),
        Some("Example CPU E-2000 @ 3.00GHz")
    );
    assert_eq!(
        parse_cpuinfo_model(&fx("proc-cpuinfo-arm.txt")).as_deref(),
        Some("Example Board Rev 2")
    );
    assert_eq!(parse_cpuinfo_model(&fx("proc-cpuinfo-arm64.txt")), None);
    for bad in ["", "model name\t:\n", "processor\t: 0\n"] {
        assert_eq!(parse_cpuinfo_model(bad), None, "{bad:?}");
    }
    assert_eq!(
        parse_cpuinfo_model("processor\t: 0\nHardware\t: Board\nmodel name\t: Intel(R) X\n")
            .as_deref(),
        Some("Intel(R) X")
    );
    assert_eq!(
        parse_cpuinfo_model("Processor\t: ARMv7\nHardware : B\n").as_deref(),
        Some("B")
    );
    assert_eq!(
        parse_cpuinfo_model("Processor\t: ARMv7\n").as_deref(),
        Some("ARMv7")
    );
    assert_eq!(parse_cpuinfo_model("model name\t:\nprocessor : 1\n"), None);
    let m = parse_meminfo("A: 1 kB\nB: x kB\nA: 2 kB\nC: 3 kB extra\n");
    assert_eq!(m.entries(), [("A".to_string(), 2)]);
}

#[test]
fn start_ticks_ignore_spaces_and_parentheses_in_comm() {
    let mut fields = vec!["0"; 18];
    fields.extend(["987654", "0"]);
    let text = format!("123 (long ) name) S {}", fields.join(" "));
    assert_eq!(parse_proc_start(&text).as_deref(), Some("987654"));
    assert_eq!(parse_proc_parent(&text), Some(0));
    assert_eq!(parse_proc_start("no paren"), None);
    assert_eq!(parse_proc_start("1 (x) S 1"), None);
}

#[test]
fn mount_words_unescape() {
    assert_eq!(mount_word("/a\\040b"), "/a b");
    assert_eq!(mount_word("/a\\04"), "/a\\04");
    assert_eq!(mount_word("\\134\\777"), "\\\u{1ff}");
}

fn cg(files: &[(&str, Option<&[u8]>)]) -> (Option<f64>, Option<f64>) {
    Root::new(files).linux().cgroup_memory()
}

#[test]
fn cgroup_limit_uses_tightest_ancestor_and_room() {
    let mut files: Vec<(&str, Option<&[u8]>)> = vec![
        ("/proc/self/cgroup", Some(b"0::/a/b\n")),
        (
            "/proc/self/mountinfo",
            Some(b"1 0 0:1 / /sys/fs/cgroup rw - cgroup2 cgroup rw\n"),
        ),
        ("/sys/fs/cgroup/memory.max", Some(b"max")),
        ("/sys/fs/cgroup/a/b/memory.max", Some(b"104857600")),
        ("/sys/fs/cgroup/a/b/memory.current", Some(b"10485760")),
        ("/sys/fs/cgroup/a/memory.max", Some(b"209715200")),
        ("/sys/fs/cgroup/a/memory.current", Some(b"199229440")),
    ];
    assert_eq!(cg(&files), (Some(100.0), Some(10.0)));
    files.pop();
    assert_eq!(cg(&files), (Some(100.0), None));
}

#[test]
fn cgroup_delegated_mount_and_zero_or_bad_bounds() {
    let base: Vec<(&str, Option<&[u8]>)> = vec![
        ("/proc/self/cgroup", Some(b"0::/delegated/child\n")),
        (
            "/proc/self/mountinfo",
            Some(b"1 0 0:1 /delegated /sys/fs/cgroup rw - cgroup2 cgroup rw\n"),
        ),
        ("/sys/fs/cgroup/memory.max", Some(b"max")),
        ("/sys/fs/cgroup/child/memory.current", Some(b"10")),
    ];
    let with = |v: Option<&'static [u8]>| {
        let mut f = base.clone();
        f.push(("/sys/fs/cgroup/child/memory.max", v));
        cg(&f)
    };
    assert_eq!(
        with(Some(b"104857600")),
        (Some(100.0), Some((104857600.0 - 10.0) / 1048576.0))
    );
    assert_eq!(with(Some(b"0")), (Some(0.0), Some(0.0)));
    assert_eq!(with(Some(b"broken")), (Some(0.0), None));
    // Present but unreadable (the Python test's None with no such folder on the host).
    assert_eq!(with(None), (Some(0.0), None));
    // Missing in an existing folder: the controller is off there; the "max" root sets no bound.
    assert_eq!(cg(&base), (None, None));
}

#[test]
fn cgroup_v1_and_hybrid() {
    let big = (1u64 << 62).to_string();
    let v1: Vec<(&str, Option<&[u8]>)> = vec![
        ("/proc/self/cgroup", Some(b"5:memory:/job\n")),
        (
            "/proc/self/mountinfo",
            Some(b"1 0 0:1 / /sys/fs/cgroup/memory rw - cgroup cgroup rw,memory\n"),
        ),
        (
            "/sys/fs/cgroup/memory/memory.limit_in_bytes",
            Some(big.as_bytes()),
        ),
        (
            "/sys/fs/cgroup/memory/job/memory.limit_in_bytes",
            Some(b"104857600"),
        ),
        (
            "/sys/fs/cgroup/memory/job/memory.usage_in_bytes",
            Some(b"94371840"),
        ),
    ];
    assert_eq!(cg(&v1), (Some(100.0), Some(10.0)));
    let hybrid: Vec<(&str, Option<&[u8]>)> = vec![
        ("/proc/self/cgroup", Some(b"0::/unified\n5:memory:/limited\n")),
        (
            "/proc/self/mountinfo",
            Some(
                b"1 0 0:1 / /sys/fs/cgroup/unified rw - cgroup2 cgroup rw\n2 0 0:2 / /sys/fs/cgroup/memory rw - cgroup cgroup rw,memory\n",
            ),
        ),
        ("/sys/fs/cgroup/memory/memory.limit_in_bytes", Some(big.as_bytes())),
        ("/sys/fs/cgroup/memory/limited/memory.limit_in_bytes", Some(b"104857600")),
        ("/sys/fs/cgroup/memory/limited/memory.usage_in_bytes", Some(b"94371840")),
    ];
    assert_eq!(cg(&hybrid), (Some(100.0), Some(10.0)));
}

#[test]
fn full_mount_keeps_parent_limit_when_subtree_is_also_mounted() {
    let files: Vec<(&str, Option<&[u8]>)> = vec![
        ("/proc/self/cgroup", Some(b"0::/parent/job\n")),
        (
            "/proc/self/mountinfo",
            Some(b"1 0 0:1 / /sys/fs/cgroup rw - cgroup2 cgroup rw\n2 0 0:1 /parent/job /view rw - cgroup2 cgroup rw\n"),
        ),
        ("/sys/fs/cgroup/memory.max", Some(b"max")),
        ("/sys/fs/cgroup/parent/job/memory.max", Some(b"max")),
        ("/sys/fs/cgroup/parent/memory.max", Some(b"104857600")),
        ("/sys/fs/cgroup/parent/memory.current", Some(b"94371840")),
        ("/view/memory.max", Some(b"max")),
    ];
    assert_eq!(cg(&files), (Some(100.0), Some(10.0)));
}

#[test]
fn cgroup_unknown_and_unlimited() {
    assert_eq!(cg(&[]), (Some(0.0), None), "no /proc files: unknown");
    let no_entry: Vec<(&str, Option<&[u8]>)> = vec![
        ("/proc/self/cgroup", Some(b"3:cpu:/x\n")),
        ("/proc/self/mountinfo", Some(b"")),
    ];
    assert_eq!(cg(&no_entry), (None, None));
    let no_mount: Vec<(&str, Option<&[u8]>)> = vec![
        ("/proc/self/cgroup", Some(b"0::/x\n")),
        (
            "/proc/self/mountinfo",
            Some(b"1 0 0:1 / /x rw - ext4 a rw\n"),
        ),
    ];
    assert_eq!(cg(&no_mount), (Some(0.0), None));
}

#[test]
fn readings_and_facts_from_a_fixture_root() {
    let root = Root::new(&[
        ("/proc/meminfo", Some(MEM.as_bytes())),
        ("/proc/pressure/memory", Some(PSI.as_bytes())),
        ("/proc/stat", Some(STAT.as_bytes())),
        ("/proc/cpuinfo", Some(b"model name\t: Test CPU\n")),
        ("/proc/42/cmdline", Some(b"sleep\x0010\x00")),
        (
            "/proc/42/stat",
            Some(b"42 (sleep) S 7 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 5555 0\n"),
        ),
        ("/proc/sys/kernel/random/boot_id", Some(b"abc-boot\n")),
        ("/proc/self/cgroup", Some(b"0::/a\n")),
        (
            "/proc/self/mountinfo",
            Some(b"1 0 0:1 / /sys/fs/cgroup rw - cgroup2 cgroup rw\n"),
        ),
        ("/sys/fs/cgroup/memory.max", Some(b"max")),
        ("/sys/fs/cgroup/a/memory.max", Some(b"104857600")),
        ("/sys/fs/cgroup/a/memory.current", Some(b"99614720")),
    ]);
    let l = root.linux();
    assert!(l.psi_supported);
    assert_eq!(l.cgroup_memory(), (Some(100.0), Some(5.0)));
    let m = l.memory_readings();
    assert_eq!(
        m.get("free_pct").and_then(f),
        Some(5.0),
        "min(host 800, room 5) * 100 / min(1000, 100)"
    );
    let facts = l.machine_facts();
    assert_eq!(facts.ram_mb, Some(100));
    assert_eq!(facts.cpu_model.as_deref(), Some("Test CPU"));
    assert_eq!((facts.p_cores, facts.e_cores), (None, None));
    assert_eq!(l.swapusage(), Some((200.0, 100.0)));
    assert_eq!(l.cpu_ticks().map(|t| t.len()), Some(8));
    assert_eq!(l.boot_time(), Some(1792900000.0));
    assert_eq!(
        l.proc_argv(42),
        Some(vec![OsString::from("sleep"), OsString::from("10")])
    );
    assert_eq!(l.proc_start(42).as_deref(), Some("linux:abc-boot:5555"));
    assert_eq!(l.proc_parent(42), Some(7));
    assert_eq!(l.proc_start(43), None);
    assert_eq!(l.sysctl_int("hw.ncpu"), None);
    assert!(l.vm_stats().is_none());
    assert!(l.cores >= 1);

    let empty = Root::new(&[]).linux();
    assert!(!empty.psi_supported);
    assert_eq!(empty.swapusage(), None);
    assert_eq!(empty.memory_readings().get("comp_mb"), Some(&Value::Null));
    assert_eq!(empty.memory_readings().get("free_pct"), Some(&Value::Null));
    assert_eq!(empty.machine_facts().ram_mb, None);
}

#[test]
fn pidfd_target_refuses_zero_negative_and_huge_pids() {
    for pid in [0, -1, -2, i64::from(i32::MIN)] {
        let Err(SignalError::Os(e)) = pidfd_target(pid) else {
            panic!("{pid} accepted")
        };
        assert_eq!(
            e.errno,
            Some(rustix::io::Errno::INVAL.raw_os_error()),
            "{pid}"
        );
    }
    let Err(SignalError::Os(e)) = pidfd_target(1 << 40) else {
        panic!("huge pid accepted")
    };
    assert_eq!(e.class, "OverflowError");
    assert_eq!(pidfd_target(42).map(|p| p.as_raw_nonzero().get()), Ok(42));
    // The whole call refuses before any system call, on any system.
    let l = Root::new(&[]).linux();
    assert!(matches!(
        l.signal_process(-2, "unused", sigstop()),
        Err(SignalError::Os(_))
    ));
}

#[test]
fn signal_refuses_other_signals_and_fails_closed() {
    let l = Root::new(&[]).linux();
    assert_eq!(l.signal_process(1, "x", 9), Err(SignalError::NotPermitted));
    let err = l.signal_process(i64::from(std::process::id()), "not-this", sigstop());
    assert!(matches!(err, Err(SignalError::Os(_))), "{err:?}");
}

#[test]
fn commands() {
    let l = Root::new(&[]).linux();
    if let Some(ps) = l.ps.clone() {
        assert_eq!(
            l.ps_argv(),
            Some(vec![
                ps.clone(),
                "-eo".into(),
                "pid=,ppid=,rss=,%cpu=,comm=".into()
            ])
        );
        assert_eq!(
            l.ps_args_argv(),
            Some(vec![ps, "-ww".into(), "-eo".into(), "args=".into()])
        );
    }
    let none = Linux { ps: None, ..l };
    assert_eq!(none.ps_argv(), None);
    assert_eq!(none.ps_lstart_argv(1), None);
    assert_eq!(none.data_volume(), "/");
}

#[test]
fn integers_beyond_i64_stay_exact() {
    // R2a B4: u64 counters (and larger) are kept wherever the result can hold them.
    assert_eq!(
        parse_proc_stat_btime("btime 9223372036854775808\n"),
        Some(9223372036854775808.0)
    );
    assert_eq!(
        parse_meminfo_total_mb("MemTotal: 18446744073709551615 kB\n"),
        Some(18014398509481983)
    );
    let stat =
        |ticks: &str| format!("1 (a b) S 0 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 {ticks} 1 1\n");
    assert_eq!(
        parse_proc_start(&stat("123456789012345678901234567890")).as_deref(),
        Some("123456789012345678901234567890")
    );
    assert_eq!(parse_proc_start(&stat("007")).as_deref(), Some("7"));
    assert_eq!(parse_proc_start(&stat("-0")).as_deref(), Some("0"));
    assert_eq!(parse_proc_start(&stat("-1")), None);
    let big = "MemTotal: 18446744073709551615 kB\nMemAvailable: 9223372036854775808 kB\n\
               SwapTotal: 18446744073709551615 kB\nSwapFree: 1 kB\n";
    let m = parse_memory(big, "", false);
    let pct = 9223372036854775808.0 * 100.0 / 18446744073709551615.0;
    assert_eq!(m["free_pct"].as_f64(), Some(pct));
    assert_eq!(
        m["swap_total_mb"].as_f64(),
        Some(18446744073709551615.0 / 1024.0)
    );
    assert_eq!(
        m["swap_used_mb"].as_f64(),
        Some(18446744073709551614.0 / 1024.0)
    );
    assert_eq!(
        parse_meminfo(big).get("MemTotal"),
        None,
        "MemInfo is an i64 map"
    );
}

#[test]
fn psi_takes_python_float_text() {
    // R2a B7: one Python float parser (underscores, signs, exponents; never hex).
    assert_eq!(
        parse_psi("some avg10=1_0.0 avg60=0\nfull avg10=2e0\n"),
        (Some(10.0), Some(2.0))
    );
    assert_eq!(parse_psi("some avg10=0x1\n"), (None, None));
}
