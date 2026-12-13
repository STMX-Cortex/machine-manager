// SPDX-License-Identifier: Apache-2.0
//! Every system but macOS: no foreign call. The macOS readings are unknown (`None`) or `Unsupported`; the host
//! facts come from the Linux files that glibc reads.

use std::io;
use std::os::fd::BorrowedFd;

use crate::host;
use crate::{StatFs, VmStatistics64};

fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "unsupported platform")
}

fn read_text(path: &str) -> Option<String> {
    std::fs::read(path)
        .ok()
        .map(|raw| String::from_utf8_lossy(&raw).into_owned())
}

pub(crate) fn sysctl_raw(_name: &str) -> Option<Vec<u8>> {
    None
}

pub(crate) fn sysctl_fixed(_name: &str, _cap: usize) -> io::Result<Vec<u8>> {
    Err(unsupported())
}

pub(crate) fn procargs2(_pid: i32, _size: usize) -> Option<Vec<u8>> {
    None
}

pub(crate) fn vm_statistics64() -> Option<VmStatistics64> {
    None
}

pub(crate) fn cpu_load_ticks() -> Option<[u32; 4]> {
    None
}

pub(crate) fn getfsstat_nowait(_slots: usize) -> io::Result<Vec<StatFs>> {
    Err(unsupported())
}

pub(crate) fn fstatfs(_fd: BorrowedFd<'_>) -> io::Result<StatFs> {
    Err(unsupported())
}

pub(crate) fn loadavg() -> Option<[f64; 3]> {
    host::parse_loadavg(&read_text("/proc/loadavg")?)
}

pub(crate) fn page_size() -> Option<u64> {
    host::parse_auxv_page_size(&std::fs::read("/proc/self/auxv").ok()?)
}

pub(crate) fn cpu_count() -> Option<u64> {
    if let Some(n) =
        read_text("/sys/devices/system/cpu/online").and_then(|t| host::parse_cpu_list(&t))
    {
        return Some(n);
    }
    host::count_stat_cpus(&read_text("/proc/stat")?)
}
