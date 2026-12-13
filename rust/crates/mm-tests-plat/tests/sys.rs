// SPDX-License-Identifier: Apache-2.0
//! The mm-sys halves of the native macOS checks (crate mm-sys, C5): the statfs ABI of
//! tests/test_storage_darwin.py Native and the compressor sysctls of tests/test_live.py. They check shapes, and
//! compare two live readings of the same fact; they never hold a machine value. The collector halves are in
//! storage_darwin.rs and live.rs.
#![cfg(target_os = "macos")]
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::os::fd::AsFd;

// from tests/test_storage_darwin.py: Native.test_real_mount_abi_and_root_capacity_matches_statvfs
// (the ABI half: getfsstat MNT_NOWAIT lists "/", fstatfs of "/" is the same row, and its total equals statvfs)
#[test]
fn real_mount_abi_and_root_capacity_matches_statvfs() {
    let rows = mm_sys::getfsstat_nowait(4097).unwrap();
    let listed = rows
        .iter()
        .find(|r| r.mount == b"/")
        .expect("root in the mount table");
    let root = std::fs::File::open("/").unwrap();
    let st = mm_sys::fstatfs(root.as_fd()).unwrap();
    assert_eq!(st.mount, b"/");
    assert_eq!(
        (st.fsid, &st.fstype, &st.source),
        (listed.fsid, &listed.fstype, &listed.source)
    );
    assert_eq!(
        st.flags & mm_sys::MNT_RDONLY,
        listed.flags & mm_sys::MNT_RDONLY
    );
    assert!(st.bsize > 0);
    let v = rustix::fs::statvfs("/").unwrap();
    assert_eq!(
        u128::from(st.blocks) * u128::from(st.bsize),
        u128::from(v.f_blocks) * u128::from(v.f_frsize)
    );
    assert!(st.bavail <= st.bfree && st.bfree <= st.blocks);
}

// from tests/test_storage_darwin.py: Native (mmstorage_darwin.mounts): the boot identity is a UUID
#[test]
fn boot_session_uuid_is_a_uuid() {
    let raw = mm_sys::boot_session_uuid().unwrap();
    let text = String::from_utf8(raw).unwrap();
    let parts: Vec<usize> = text.split('-').map(str::len).collect();
    assert_eq!(parts, [8, 4, 4, 4, 12], "{text}");
    assert!(
        text.chars().all(|c| c == '-' || c.is_ascii_hexdigit()),
        "{text}"
    );
}

// from tests/test_live.py: Live.test_compressor_segments_when_exposed_by_kernel (the sysctl half: the fast read
// agrees with the command on whether the kernel exposes the two names)
#[test]
fn compressor_segments_when_exposed_by_kernel() {
    let names = ["vm.compressor.segment.total", "vm.compressor.segment.limit"];
    let out = std::process::Command::new("/usr/sbin/sysctl")
        .args(names)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).to_lowercase();
    let total = mm_sys::sysctl_raw(names[0]);
    let limit = mm_sys::sysctl_raw(names[1]);
    if !out.status.success() && stderr.contains("unknown oid") {
        assert!(
            total.is_none() || limit.is_none(),
            "an unavailable kernel metric must remain unknown"
        );
        eprintln!("skipped: kernel does not expose compressor segment sysctls");
        return;
    }
    assert!(out.status.success(), "{stderr}");
    for raw in [total.unwrap(), limit.unwrap()] {
        assert!(matches!(raw.len(), 4 | 8), "an int sysctl: {raw:?}");
    }
}

// from tests/test_live.py: Live.test_fast_readings_match_the_commands (the mm-sys readings exist on this Mac)
#[test]
fn fast_reading_sources_exist() {
    for name in [
        "kern.memorystatus_level",
        "kern.memorystatus_vm_pressure_level",
        "vm.swapusage",
        "vm.pagesize",
    ] {
        assert!(mm_sys::sysctl_raw(name).is_some(), "{name}");
    }
    assert!(
        mm_sys::sysctl_raw("vm.swapusage").unwrap().len() >= 24,
        "struct xsw_usage"
    );
    assert!(mm_sys::vm_statistics64().is_some());
    assert!(mm_sys::cpu_load_ticks().is_some());
    let load = mm_sys::loadavg().unwrap();
    assert!(load.iter().all(|x| x.is_finite() && *x >= 0.0), "{load:?}");
}
