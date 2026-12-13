// SPDX-License-Identifier: Apache-2.0
//! Each function gives sane values on this host; the Linux parsers on fixture text.

use super::*;
use crate::host;

#[test]
fn until_nul_cuts_at_the_first_nul() {
    assert_eq!(until_nul(b"abc\0def\0"), b"abc");
    assert_eq!(until_nul(b"abc"), b"abc");
    assert_eq!(until_nul(b"\0"), b"");
}

#[test]
fn host_facts_are_sane() {
    let avg = loadavg().expect("load average");
    assert!(avg.iter().all(|v| v.is_finite() && *v >= 0.0));
    let page = page_size().expect("page size");
    assert!(page >= 4096 && page.is_power_of_two());
    assert!(cpu_count().expect("cpu count") >= 1);
}

#[test]
fn new_session_child_leads_its_group() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "ps -o pgid= -p $$"]);
    set_new_session(&mut cmd);
    let out = cmd.output().expect("run sh");
    let pgid: u32 = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .expect("pgid");
    assert!(pgid > 1);
}

#[test]
fn spawn_tells_setup_from_exec() {
    let mut ok = Command::new("/bin/sh");
    ok.args(["-c", "pwd; ps -o pgid= -p $$; echo $$"])
        .stdout(std::process::Stdio::piped());
    let dir = std::env::temp_dir().canonicalize().unwrap();
    let out = spawn_new_session(&mut ok, Some(&dir))
        .expect("spawn")
        .wait_with_output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    assert_eq!(std::path::Path::new(lines[0]).canonicalize().unwrap(), dir);
    assert_eq!(lines[1], lines[2], "the child leads its own group");
    let mut missing = Command::new("/nonexistent/program");
    assert!(matches!(
        spawn_new_session(&mut missing, None),
        Err(SpawnError::Exec(_))
    ));
    let mut not_exec = Command::new("/etc/hosts");
    assert!(matches!(
        spawn_new_session(&mut not_exec, None),
        Err(SpawnError::Exec(_))
    ));
    let mut gone = Command::new("/bin/pwd");
    let no_dir = std::path::Path::new("/nonexistent/folder");
    assert!(matches!(
        spawn_new_session(&mut gone, Some(no_dir)),
        Err(SpawnError::Setup(_))
    ));
    let mut file_dir = Command::new("/bin/pwd");
    assert!(matches!(
        spawn_new_session(&mut file_dir, Some(std::path::Path::new("/etc/hosts"))),
        Err(SpawnError::Setup(_))
    ));
}

#[test]
fn linux_parsers_on_fixtures() {
    assert_eq!(
        host::parse_loadavg("0.52 0.58 0.59 1/389 12345\n"),
        Some([0.52, 0.58, 0.59])
    );
    assert_eq!(host::parse_loadavg("0.52 x 0.59"), None);
    assert_eq!(host::parse_loadavg(""), None);
    assert_eq!(host::parse_cpu_list("0-3,5,7-9\n"), Some(8));
    assert_eq!(host::parse_cpu_list("0\n"), Some(1));
    assert_eq!(host::parse_cpu_list("3-1"), None);
    assert_eq!(host::parse_cpu_list(""), None);
    let stat = "cpu  1 2 3 4\ncpu0 1 2 3 4\ncpu1 1 2 3 4\nintr 5\ncpufreq 1\n";
    assert_eq!(host::count_stat_cpus(stat), Some(2));
    assert_eq!(host::count_stat_cpus("cpu 1 2\n"), None);
    let mut auxv = Vec::new();
    for (k, v) in [(33usize, 7usize), (6, 16384), (0, 0)] {
        auxv.extend_from_slice(&k.to_ne_bytes());
        auxv.extend_from_slice(&v.to_ne_bytes());
    }
    assert_eq!(host::parse_auxv_page_size(&auxv), Some(16384));
    assert_eq!(host::parse_auxv_page_size(&auxv[16..]), Some(16384));
    assert_eq!(host::parse_auxv_page_size(&auxv[32..]), None);
    assert_eq!(host::parse_auxv_page_size(b""), None);
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use std::os::fd::AsFd;

    #[test]
    fn sysctl_reads_memory_and_cores() {
        let mem = sysctl_raw("hw.memsize").expect("hw.memsize");
        assert_eq!(mem.len(), 8);
        let bytes: [u8; 8] = mem.as_slice().try_into().unwrap();
        assert!(i64::from_le_bytes(bytes) > 0);
        let ncpu = sysctl_raw("hw.ncpu").expect("hw.ncpu");
        assert_eq!(ncpu.len(), 4);
        assert!(sysctl_raw("no.such.sysctl.name").is_none());
        assert!(sysctl_raw("bad\0name").is_none());
        let brand = sysctl_raw("machdep.cpu.brand_string").expect("brand");
        assert!(!until_nul(&brand).is_empty());
    }

    #[test]
    fn boot_uuid_is_text() {
        let raw = boot_session_uuid().expect("boot uuid");
        let text = std::str::from_utf8(&raw).expect("ascii");
        assert_eq!(text.len(), 36, "{text}");
        assert_eq!(text.matches('-').count(), 4);
        let err = sysctl_fixed("no.such.sysctl.name", 16).unwrap_err();
        assert!(err.raw_os_error().is_some());
    }

    #[test]
    fn procargs_of_this_process() {
        let argmax = sysctl_raw("kern.argmax").expect("argmax");
        let size = i32::from_le_bytes(argmax.as_slice().try_into().unwrap());
        let raw = procargs2(std::process::id() as i32, size as usize).expect("own args");
        assert!(raw.len() >= 4);
        let argc = i32::from_ne_bytes(raw[..4].try_into().unwrap());
        assert!(argc >= 1);
        assert!(procargs2(-5, size as usize).is_none());
    }

    #[test]
    fn host_statistics_are_sane() {
        let vm = vm_statistics64().expect("vm stats");
        assert!(vm.free_count > 0 || vm.active_count > 0);
        assert!(vm.wire_count > 0);
        let t = cpu_load_ticks().expect("ticks");
        assert!(t.iter().map(|v| u64::from(*v)).sum::<u64>() > 0);
    }

    #[test]
    fn mount_table_has_the_root() {
        let rows = getfsstat_nowait(4097).expect("getfsstat");
        let root = rows.iter().find(|r| r.mount == b"/").expect("root mount");
        assert!(!root.fstype.is_empty());
        assert!(root.bsize > 0 && root.blocks > 0);
        assert_eq!(
            root.flags & MNT_RDONLY,
            MNT_RDONLY,
            "the sealed system volume is read-only"
        );
        assert!(
            rows.iter()
                .all(|r| r.mount.len() < 1024 && r.fstype.len() < 16)
        );
        // Fewer slots than mounts: only the slots are filled.
        assert_eq!(getfsstat_nowait(1).expect("one").len(), 1);
        assert!(getfsstat_nowait(0).expect("none").is_empty());
        assert!(getfsstat_nowait(usize::MAX).is_err());
    }

    #[test]
    fn fstatfs_matches_the_mount_table() {
        let dir = std::fs::File::open("/").expect("open root");
        let st = fstatfs(dir.as_fd()).expect("fstatfs");
        assert_eq!(st.mount, b"/");
        let rows = getfsstat_nowait(4097).expect("getfsstat");
        assert!(
            rows.iter()
                .any(|r| r.fsid == st.fsid && r.fstype == st.fstype)
        );
    }
}

#[test]
fn monotonic_raw_ns_moves_forward() {
    let a = crate::monotonic_raw_ns();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let b = crate::monotonic_raw_ns();
    assert!(a.is_some() && b.is_some(), "no clock reading: {a:?} {b:?}");
    if let (Some(a), Some(b)) = (a, b) {
        assert!(b > a && b - a >= 4_000_000, "{a} -> {b}");
    }
}
