// SPDX-License-Identifier: Apache-2.0
//! The monotonic clock of Python's `time.monotonic()`, as whole nanoseconds.

// SAFETY (for the block): the system's C declaration (`time.h`, macOS 10.12 and later):
// `uint64_t clock_gettime_nsec_np(clockid_t clock_id)`. libSystem exports it on every supported release.
#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn clock_gettime_nsec_np(clock_id: libc::clockid_t) -> u64;
}

/// macOS: `CLOCK_UPTIME_RAW` (`mach_absolute_time`, the clock of `time.monotonic()`); it stops while the Mac sleeps.
#[cfg(target_os = "macos")]
pub(crate) fn monotonic_raw_ns() -> Option<u64> {
    // SAFETY: clock_gettime_nsec_np takes a clock id by value and returns a count by value; it touches no caller
    // memory. It returns 0 (with errno set) for a clock it does not know.
    let ns = unsafe { clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW) };
    (ns != 0).then_some(ns)
}

/// Elsewhere: `CLOCK_MONOTONIC` (Linux `time.monotonic()`).
#[cfg(not(target_os = "macos"))]
pub(crate) fn monotonic_raw_ns() -> Option<u64> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is one writable timespec, alive across the call; clock_gettime writes only that record.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    if rc != 0 {
        return None;
    }
    let secs = u64::try_from(ts.tv_sec).ok()?;
    let nanos = u64::try_from(ts.tv_nsec).ok()?;
    secs.checked_mul(1_000_000_000)?.checked_add(nanos)
}
