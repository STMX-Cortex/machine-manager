// SPDX-License-Identifier: Apache-2.0
//! macOS foreign calls: sysctl, the Mach host statistics, getfsstat/fstatfs, getloadavg, sysconf.

use std::ffi::{CString, c_int, c_void};
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::sync::OnceLock;

use crate::{StatFs, VmStatistics64, until_nul};

/// xnu `struct statfs` with 64-bit inodes (`bsd/sys/mount.h`; `mmstorage_darwin._native`'s `StatFS`).
/// Declared here because the `libc` crate hides the words of `fsid_t`.
#[repr(C)]
#[derive(Clone, Copy)]
struct RawStatFs {
    bsize: u32,
    iosize: i32,
    blocks: u64,
    bfree: u64,
    bavail: u64,
    files: u64,
    ffree: u64,
    fsid: [i32; 2],
    owner: u32,
    fs_type: u32,
    flags: u32,
    subtype: u32,
    fstypename: [u8; 16],
    mntonname: [u8; 1024],
    mntfromname: [u8; 1024],
    flags_ext: u32,
    reserved: [u32; 7],
}

// The Python refuses any other layout (`c.sizeof(StatFS) != 2168`); here the compiler does.
const _: () = assert!(std::mem::size_of::<RawStatFs>() == 2168);
const _: () = assert!(std::mem::size_of::<*const c_void>() == 8);

const RAW_ZERO: RawStatFs = RawStatFs {
    bsize: 0,
    iosize: 0,
    blocks: 0,
    bfree: 0,
    bavail: 0,
    files: 0,
    ffree: 0,
    fsid: [0; 2],
    owner: 0,
    fs_type: 0,
    flags: 0,
    subtype: 0,
    fstypename: [0; 16],
    mntonname: [0; 1024],
    mntfromname: [0; 1024],
    flags_ext: 0,
    reserved: [0; 7],
};

impl RawStatFs {
    fn owned(&self) -> StatFs {
        StatFs {
            bsize: self.bsize,
            iosize: self.iosize,
            blocks: self.blocks,
            bfree: self.bfree,
            bavail: self.bavail,
            files: self.files,
            ffree: self.ffree,
            fsid: self.fsid,
            owner: self.owner,
            fs_type_number: self.fs_type,
            flags: self.flags,
            subtype: self.subtype,
            fstype: until_nul(&self.fstypename).to_vec(),
            mount: until_nul(&self.mntonname).to_vec(),
            source: until_nul(&self.mntfromname).to_vec(),
            flags_ext: self.flags_ext,
        }
    }
}

const MNT_NOWAIT: c_int = 2;
const HOST_CPU_LOAD_INFO: c_int = 3;
const HOST_VM_INFO64: c_int = 4;
const KERN_SUCCESS: c_int = 0;
const CTL_KERN: c_int = 1;
const KERN_PROCARGS2: c_int = 49;
// HOST_VM_INFO64_COUNT for the Python layout: sizeof(_VMStats64) // 4.
const VM_INFO64_COUNT: u32 = (std::mem::size_of::<VmStatistics64>() / 4) as u32;

// SAFETY (for the block): these are the system's C declarations (xnu `bsd/sys/mount.h`, `mach/mach_host.h`,
// `mach/mach_init.h`); the argument and result types match them. libSystem exports them on every macOS release.
unsafe extern "C" {
    #[cfg_attr(target_arch = "x86_64", link_name = "getfsstat$INODE64")]
    #[cfg_attr(not(target_arch = "x86_64"), link_name = "getfsstat")]
    fn sys_getfsstat(buf: *mut RawStatFs, bufsize: c_int, flags: c_int) -> c_int;
    #[cfg_attr(target_arch = "x86_64", link_name = "fstatfs$INODE64")]
    #[cfg_attr(not(target_arch = "x86_64"), link_name = "fstatfs")]
    fn sys_fstatfs(fd: c_int, buf: *mut RawStatFs) -> c_int;
    fn mach_host_self() -> u32;
    fn host_statistics64(host: u32, flavor: c_int, info: *mut c_int, count: *mut u32) -> c_int;
    fn host_statistics(host: u32, flavor: c_int, info: *mut c_int, count: *mut u32) -> c_int;
}

/// The host port, taken once. Python calls `mach_host_self()` per reading and never releases the right; one
/// right for the life of the process gives the same port with no growing reference count.
fn host_port() -> u32 {
    static HOST: OnceLock<u32> = OnceLock::new();
    // SAFETY: mach_host_self takes no argument and returns a port name by value; it cannot fail unsafely.
    *HOST.get_or_init(|| unsafe { mach_host_self() })
}

/// sysctlbyname with an output buffer of `buf.len()` bytes (or a size query when `buf` is `None`).
/// Returns the size the kernel reported, or the errno.
fn sysctl_by_name(name: &CString, buf: Option<&mut [u8]>) -> io::Result<usize> {
    let (ptr, mut size) = match buf {
        Some(b) => (b.as_mut_ptr().cast::<c_void>(), b.len()),
        None => (std::ptr::null_mut(), 0),
    };
    // SAFETY: `name` is a NUL-ended C string that lives across the call. `ptr` is null (a size query) or points to
    // a writable buffer of exactly `size` bytes, which the kernel never writes past. `size` is a valid
    // `size_t` the call may update. No new value is set (null, 0).
    let rc = unsafe { libc::sysctlbyname(name.as_ptr(), ptr, &mut size, std::ptr::null_mut(), 0) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(size)
}

pub(crate) fn sysctl_raw(name: &str) -> Option<Vec<u8>> {
    let cname = CString::new(name).ok()?;
    crate::sized::read_sized(|buf| sysctl_by_name(&cname, buf))
}

pub(crate) fn sysctl_fixed(name: &str, cap: usize) -> io::Result<Vec<u8>> {
    let cname = CString::new(name).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut buf = vec![0u8; cap];
    let got = sysctl_by_name(&cname, Some(&mut buf))?;
    buf.truncate(got.min(cap));
    Ok(buf)
}

pub(crate) fn procargs2(pid: i32, size: usize) -> Option<Vec<u8>> {
    let mut mib: [c_int; 3] = [CTL_KERN, KERN_PROCARGS2, pid];
    let mut buf = vec![0u8; size.max(1)];
    let mut n = size;
    // SAFETY: `mib` holds 3 ints and its length 3 is passed. `buf` is writable for at least `n` bytes (its
    // length is max(size, 1) >= n) and outlives the call; the kernel writes at most `n` bytes and updates `n`.
    // No new value is set (null, 0).
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast::<c_void>(),
            &mut n,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    buf.truncate(n.min(size));
    Some(buf)
}

pub(crate) fn vm_statistics64() -> Option<VmStatistics64> {
    let mut st = VmStatistics64::default();
    let mut count = VM_INFO64_COUNT;
    // SAFETY: `st` is a repr(C) struct of `count` (38) 32-bit words, writable and alive across the call; the
    // kernel writes at most `count` words and updates `count`. The host port is a valid send right.
    let rc = unsafe {
        host_statistics64(
            host_port(),
            HOST_VM_INFO64,
            (&raw mut st).cast::<c_int>(),
            &mut count,
        )
    };
    (rc == KERN_SUCCESS).then_some(st)
}

pub(crate) fn cpu_load_ticks() -> Option<[u32; 4]> {
    let mut ticks = [0u32; 4];
    let mut count: u32 = 4;
    // SAFETY: `ticks` is 4 writable 32-bit words (HOST_CPU_LOAD_INFO_COUNT), alive across the call; the kernel
    // writes at most `count` words and updates `count`. The host port is a valid send right.
    let rc = unsafe {
        host_statistics(
            host_port(),
            HOST_CPU_LOAD_INFO,
            ticks.as_mut_ptr().cast::<c_int>(),
            &mut count,
        )
    };
    (rc == KERN_SUCCESS).then_some(ticks)
}

pub(crate) fn getfsstat_nowait(slots: usize) -> io::Result<Vec<StatFs>> {
    let too_big = || io::Error::from(io::ErrorKind::InvalidInput);
    let bytes = slots
        .checked_mul(std::mem::size_of::<RawStatFs>())
        .ok_or_else(too_big)?;
    let bufsize = c_int::try_from(bytes).map_err(|_| too_big())?;
    let mut rows = vec![RAW_ZERO; slots];
    // SAFETY: `rows` holds `slots` zeroed records of the exact kernel layout (size asserted above), writable and
    // alive across the call; `bufsize` is their total byte size, so the kernel copies at most `slots` records.
    // A null buffer is never passed (an empty Vec has a dangling but aligned pointer and bufsize 0, which the
    // kernel treats as a count query and does not write through).
    let count = unsafe { sys_getfsstat(rows.as_mut_ptr(), bufsize, MNT_NOWAIT) };
    if count < 0 {
        return Err(io::Error::last_os_error());
    }
    let copied = usize::try_from(count).unwrap_or(0).min(slots);
    Ok(rows.iter().take(copied).map(RawStatFs::owned).collect())
}

pub(crate) fn fstatfs(fd: BorrowedFd<'_>) -> io::Result<StatFs> {
    let mut st = RAW_ZERO;
    // SAFETY: `fd` is an open descriptor borrowed for the call; `st` is one writable record of the exact kernel
    // layout, alive across the call.
    let rc = unsafe { sys_fstatfs(fd.as_raw_fd(), &mut st) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(st.owned())
}

pub(crate) fn loadavg() -> Option<[f64; 3]> {
    let mut avg = [0f64; 3];
    // SAFETY: `avg` holds 3 writable doubles and 3 is passed as their count; the call writes at most 3.
    let n = unsafe { libc::getloadavg(avg.as_mut_ptr(), 3) };
    (n == 3).then_some(avg)
}

fn sysconf(name: c_int) -> Option<u64> {
    // SAFETY: sysconf takes an integer name and returns a value; it touches no caller memory.
    let v = unsafe { libc::sysconf(name) };
    u64::try_from(v).ok().filter(|v| *v > 0)
}

pub(crate) fn page_size() -> Option<u64> {
    sysconf(libc::_SC_PAGESIZE)
}

pub(crate) fn cpu_count() -> Option<u64> {
    sysconf(libc::_SC_NPROCESSORS_ONLN)
}
