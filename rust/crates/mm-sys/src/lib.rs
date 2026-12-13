// SPDX-License-Identifier: Apache-2.0
//! mm-sys: every foreign call of the machine-manager port, behind a safe API (PORT.md, Safety).
//!
//! It wraps each `ctypes` use of the Python reference: `mmplat_darwin.py` (sysctl by name, KERN_PROCARGS2, the
//! Mach host statistics), `mmstorage_darwin.py` (getfsstat with MNT_NOWAIT, fstatfs, kern.bootsessionuuid) and
//! `mmstorage_io_darwin.py` (kern.bootsessionuuid; its IOKit counters come from the `ioreg` command, not from a
//! foreign call). It also holds the few host facts the Python reads through `os` (load average, page size, CPU
//! count) and the child set-up of `subprocess.Popen(start_new_session=True)`.
//!
//! Rules: owned values out, `Option`/`Result` for every failure, no raw pointer in a public type. Foreign calls are
//! compiled for macOS only; on another system the macOS functions return `None` or an `Unsupported` error. The host
//! facts have a pure-Rust Linux reading (the files glibc reads), so they give the host's value on both systems,
//! as Python's `os` functions do.
#![deny(clippy::undocumented_unsafe_blocks)]

use std::io;
use std::os::fd::BorrowedFd;
use std::process::Command;

mod clock;
mod host;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(not(target_os = "macos"))]
mod other;
mod passwd;
mod sized;
mod spawn;

#[cfg(target_os = "macos")]
use mac as imp;
#[cfg(not(target_os = "macos"))]
use other as imp;

/// `O_EVTONLY` (macOS `fcntl.h`): an open for event notification only. `mmstorage_darwin.probe` passes 0x8000.
pub const O_EVTONLY: i32 = 0x8000;
/// `MNT_RDONLY` in `StatFs::flags` (`st.flags & 1` in `mmstorage_darwin._mount`).
pub const MNT_RDONLY: u32 = 1;
/// The Python buffer size for `kern.bootsessionuuid` (`create_string_buffer(128)`).
pub const BOOT_UUID_BUFFER: usize = 128;

/// One `struct statfs` (the 64-bit inode form, xnu `bsd/sys/mount.h`, 2168 bytes) as owned values.
///
/// The three name fields hold the bytes before the first NUL, as Python's `bytes(st.mount)` gives them for a
/// ctypes `c_char` array. A field with no NUL at all holds its whole array (16 or 1024 bytes); the Python check
/// `len(bytes(st.mount)) >= 1024` then rejects it, and the same length check works here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatFs {
    /// `f_bsize`: the fundamental block size.
    pub bsize: u32,
    /// `f_iosize`: the optimal transfer block size.
    pub iosize: i32,
    /// `f_blocks`: total data blocks.
    pub blocks: u64,
    /// `f_bfree`: free blocks.
    pub bfree: u64,
    /// `f_bavail`: free blocks for an unprivileged user.
    pub bavail: u64,
    /// `f_files`: total file nodes.
    pub files: u64,
    /// `f_ffree`: free file nodes.
    pub ffree: u64,
    /// `f_fsid`: the two words of the file system id (`list(st.fsid)`).
    pub fsid: [i32; 2],
    /// `f_owner`: the user that mounted it.
    pub owner: u32,
    /// `f_type`: the file system type number.
    pub fs_type_number: u32,
    /// `f_flags`: the mount flags (`MNT_RDONLY` is bit 0).
    pub flags: u32,
    /// `f_fssubtype`: the file system subtype.
    pub subtype: u32,
    /// `f_fstypename`, up to the first NUL (`st.fstype`).
    pub fstype: Vec<u8>,
    /// `f_mntonname`, up to the first NUL (`st.mount`).
    pub mount: Vec<u8>,
    /// `f_mntfromname`, up to the first NUL (`st.source`).
    pub source: Vec<u8>,
    /// `f_flags_ext`: the extended flags.
    pub flags_ext: u32,
}

/// `vm_statistics64` with the fields of `mmplat_darwin._VMStats64` (152 bytes, `HOST_VM_INFO64_COUNT` 38).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct VmStatistics64 {
    pub free_count: u32,
    pub active_count: u32,
    pub inactive_count: u32,
    pub wire_count: u32,
    pub zero_fill_count: u64,
    pub reactivations: u64,
    pub pageins: u64,
    pub pageouts: u64,
    pub faults: u64,
    pub cow_faults: u64,
    pub lookups: u64,
    pub hits: u64,
    pub purges: u64,
    pub purgeable_count: u32,
    pub speculative_count: u32,
    pub decompressions: u64,
    pub compressions: u64,
    pub swapins: u64,
    pub swapouts: u64,
    pub compressor_page_count: u32,
    pub throttled_count: u32,
    pub external_page_count: u32,
    pub internal_page_count: u32,
    pub total_uncompressed_pages_in_compressor: u64,
}

const _: () = assert!(std::mem::size_of::<VmStatistics64>() == 152);

/// The bytes before the first NUL (Python's `.value` of a `create_string_buffer`, `bytes()` of a `c_char` array).
pub fn until_nul(raw: &[u8]) -> &[u8] {
    match raw.iter().position(|b| *b == 0) {
        Some(end) => raw.get(..end).unwrap_or(raw),
        None => raw,
    }
}

/// `mmplat_darwin.sysctl_raw`: the value of a sysctl by name (a size query, then the read), or `None` when either
/// call fails. A read that fails because the value grew (ENOMEM) starts again, at most 3 times (R2a S3).
/// Always `None` off macOS (`mmplat_linux.sysctl_raw`).
pub fn sysctl_raw(name: &str) -> Option<Vec<u8>> {
    imp::sysctl_raw(name)
}

/// One `sysctlbyname` read into a zeroed buffer of `cap` bytes; the bytes the kernel reported (`raw[:size]`).
/// The error keeps the errno (`OSError(get_errno(), ...)` in the Python). Off macOS: an `Unsupported` error without
/// an errno (`OSError("unsupported platform")`).
pub fn sysctl_fixed(name: &str, cap: usize) -> io::Result<Vec<u8>> {
    imp::sysctl_fixed(name, cap)
}

/// `kern.bootsessionuuid` read as `mmstorage_darwin.mounts` and `mmstorage_io_darwin._boot` read it: a 128-byte
/// buffer, then the bytes before the first NUL (`boot.value`). Decoding and checking are the caller's.
pub fn boot_session_uuid() -> io::Result<Vec<u8>> {
    sysctl_fixed("kern.bootsessionuuid", BOOT_UUID_BUFFER).map(|raw| until_nul(&raw).to_vec())
}

/// `sysctl {CTL_KERN, KERN_PROCARGS2, pid}` into a buffer of `size` bytes (`mmplat_darwin.proc_argv`): the bytes
/// the kernel wrote, or `None` when the call fails. The caller checks the length (`n.value < 4`) and parses.
pub fn procargs2(pid: i32, size: usize) -> Option<Vec<u8>> {
    imp::procargs2(pid, size)
}

/// `host_statistics64(mach_host_self(), HOST_VM_INFO64, ...)` (`mmplat_darwin.vm_stats`), or `None`.
pub fn vm_statistics64() -> Option<VmStatistics64> {
    imp::vm_statistics64()
}

/// `host_statistics(mach_host_self(), HOST_CPU_LOAD_INFO, ...)`: the (user, system, idle, nice) ticks summed over
/// all CPUs (`mmplat_darwin.cpu_ticks`), or `None`.
pub fn cpu_load_ticks() -> Option<[u32; 4]> {
    imp::cpu_load_ticks()
}

/// `getfsstat(buf, sizeof(buf), MNT_NOWAIT)` with room for `slots` records (`mmstorage_darwin.mounts` passes
/// `MOUNTS_MAX + 1`): the records the kernel copied (at most `slots`). MNT_NOWAIT copies cached metadata and does
/// not wait on an unreachable mount. The error keeps the errno.
pub fn getfsstat_nowait(slots: usize) -> io::Result<Vec<StatFs>> {
    imp::getfsstat_nowait(slots)
}

/// `fstatfs(fd)` (`mmstorage_darwin.probe`'s `sample`). The error keeps the errno.
pub fn fstatfs(fd: BorrowedFd<'_>) -> io::Result<StatFs> {
    imp::fstatfs(fd)
}

/// Python `os.getloadavg()`: the 1, 5 and 15 minute load averages of this host, or `None` (Python's `OSError`).
/// macOS: `getloadavg(3)`. Elsewhere: `/proc/loadavg`, the file glibc reads.
pub fn loadavg() -> Option<[f64; 3]> {
    imp::loadavg()
}

/// Python `os.sysconf("SC_PAGE_SIZE")` on this host, or `None`. macOS: `sysconf(_SC_PAGESIZE)`. Elsewhere:
/// `AT_PAGESZ` from `/proc/self/auxv`, the value glibc returns.
pub fn page_size() -> Option<u64> {
    imp::page_size()
}

/// Python `os.cpu_count()` on this host (`sysconf(_SC_NPROCESSORS_ONLN)`), or `None`. macOS: `sysconf`. Elsewhere:
/// the CPUs in `/sys/devices/system/cpu/online`, else the `cpuN` lines of `/proc/stat` (glibc's sources).
pub fn cpu_count() -> Option<u64> {
    imp::cpu_count()
}

/// A monotonic clock reading in nanoseconds, the clock of Python's `time.monotonic()`, for differences between
/// samples (also between two processes on this host). macOS: `CLOCK_UPTIME_RAW` (`mach_absolute_time`; it stops
/// while the Mac sleeps). Elsewhere: `CLOCK_MONOTONIC`. `None` when the clock cannot be read.
pub fn monotonic_raw_ns() -> Option<u64> {
    clock::monotonic_raw_ns()
}

/// The home folder of an account from the password database: `pwd.getpwnam(name).pw_dir`, or for `None` the
/// current user's (`pwd.getpwuid(os.getuid()).pw_dir`). `None` when there is no such account (Python's
/// KeyError), the name holds a NUL, or the lookup fails. `os.path.expanduser` uses it for `~user`, and for `~`
/// when HOME is not set.
pub fn passwd_home(name: Option<&str>) -> Option<String> {
    passwd::home(name)
}

/// The raw username bytes of the current process's real UID (`pwd.getpwuid(os.getuid()).pw_name`), or `None`.
pub fn current_username_bytes() -> Option<Vec<u8>> {
    passwd::current_username_bytes()
}

/// The UTF-8 username of the current process's real UID (`pwd.getpwuid(os.getuid()).pw_name`), or `None` when
/// missing or not valid UTF-8.
pub fn current_username() -> Option<String> {
    passwd::current_username()
}

/// Make `cmd`'s child the leader of a new session (`setsid()` before exec), as
/// `subprocess.Popen(start_new_session=True)` does. The child's process group id is then its pid.
pub fn set_new_session(cmd: &mut Command) {
    spawn::set_new_session(cmd);
}

pub use spawn::SpawnError;

/// Spawn `cmd` as the leader of a new session (as [`set_new_session`]), in `cwd` when given, and tell a set-up
/// failure (pipe or descriptor limit, fork, the folder, setsid) from a failure to execute the target (R2a B3).
/// Do not also set `Command::current_dir`.
pub fn spawn_new_session(
    cmd: &mut Command,
    cwd: Option<&std::path::Path>,
) -> Result<std::process::Child, SpawnError> {
    spawn::spawn_new_session(cmd, cwd)
}

#[cfg(test)]
mod tests;
