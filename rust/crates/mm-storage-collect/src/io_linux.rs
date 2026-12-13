// SPDX-License-Identifier: Apache-2.0
//! `core/mmstorage_io_linux.py`: worker-only Linux whole-device counters from pinned sysfs directories.
//! No block-device opens. Not cfg-gated: sysfs and /proc are read under a root path that tests replace.

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;

use rustix::fs::{Mode, OFlags};
use serde_json::{Value, json};

use crate::common;
use crate::fail::{Fail, Res};
use crate::linux::{self, Root};
use crate::model;

/// The most /sys/dev/block entries.
pub const ENTRIES_MAX: usize = 1024;

/// `parse_stat(text)`: Linux block/stat sectors are always 512-byte units, independent of logical block size.
pub fn parse_stat(text: &str) -> Res<Value> {
    if text.chars().count() > 4096 {
        return Err(Fail::Invalid("invalid block statistics"));
    }
    let values = mm_base::py::split_ws(text);
    if !(11..=32).contains(&values.len())
        || !values
            .iter()
            .all(|v| (1..=20).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(Fail::Invalid("invalid block statistics"));
    }
    let mut v: Vec<u64> = Vec::with_capacity(values.len());
    for s in values {
        // 20 digits can exceed u64: that is a counter over MAX_COUNTER
        v.push(
            s.parse::<u64>()
                .map_err(|_| Fail::Invalid("invalid block counter"))?,
        );
    }
    let get = |i: usize| {
        v.get(i)
            .copied()
            .ok_or(Fail::Invalid("invalid block statistics"))
    };
    let sectors = |n: u64| {
        n.checked_mul(512)
            .ok_or(Fail::Invalid("invalid I/O counters"))
    };
    Ok(model::counters([
        Some(sectors(get(2)?)?),
        Some(sectors(get(6)?)?),
        Some(get(0)?),
        Some(get(4)?),
    ]))
}

/// The vector form: `parse_stat(input["text"])`.
pub(crate) fn vector_stat(input: &Value) -> Res<Value> {
    parse_stat(
        input
            .get("text")
            .and_then(Value::as_str)
            .ok_or(Fail::Invalid("text"))?,
    )
}

// ---------------------------------------------------------------- the sampler (worker side)

/// The reads of `_row`, so that tests can replace them (the Python tests patch `_read` and `_sequence`).
pub trait SysRead {
    /// `_read(fd, name, limit)`: one bounded read of `name` in the pinned directory, ASCII, stripped.
    fn read(&mut self, dir: BorrowedFd<'_>, name: &str, limit: usize) -> Res<String>;
}

/// The real reads: `openat(dir, name, O_RDONLY | O_CLOEXEC | O_NONBLOCK | O_NOFOLLOW)`, one `read` of
/// `limit + 1` bytes.
#[derive(Debug, Default, Clone, Copy)]
pub struct HostRead;

impl SysRead for HostRead {
    fn read(&mut self, dir: BorrowedFd<'_>, name: &str, limit: usize) -> Res<String> {
        let child = rustix::fs::openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW,
            Mode::empty(),
        )?;
        let mut buf = vec![0u8; limit.saturating_add(1)];
        let n = rustix::io::read(&child, &mut buf)?;
        if n > limit {
            return Err(Fail::Cut("metadata limit"));
        }
        let raw = buf.get(..n).unwrap_or(&[]);
        if !raw.is_ascii() {
            return Err(Fail::Invalid("invalid metadata text")); // UnicodeDecodeError
        }
        let text: String = raw.iter().map(|&b| char::from(b)).collect();
        Ok(mm_base::py::strip(&text, None).to_string())
    }
}

/// `_sequence(fd)`: the kernel disk sequence (`None` when the file is missing).
fn sequence(reader: &mut dyn SysRead, dir: BorrowedFd<'_>) -> Res<Option<String>> {
    let value = match reader.read(dir, "diskseq", 64) {
        Ok(v) => v,
        Err(e) if e.not_found() => return Ok(None),
        Err(e) => return Err(e),
    };
    let ok = (1..=20).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit());
    // 20 digits can exceed u64, which is over MAX_COUNTER
    match value.parse::<u64>() {
        Ok(n) if ok && n > 0 => Ok(Some(n.to_string())),
        _ => Err(Fail::Invalid("invalid disk sequence")),
    }
}

fn open_dir(path: &Path) -> Res<OwnedFd> {
    Ok(rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?)
}

fn uevent(
    reader: &mut dyn SysRead,
    dir: BorrowedFd<'_>,
) -> Res<indexmap::IndexMap<String, Option<String>>> {
    let text = reader.read(dir, "uevent", 4096)?;
    Ok(common::properties(Some(&text), ""))
}

/// `_row(root, dev)`: one whole disk's counters from its pinned sysfs directory; `None` for a partition.
pub fn row(sysroot: &Path, dev: &str) -> Res<Option<Value>> {
    row_with(&mut HostRead, sysroot, dev)
}

/// `_row` with replaceable reads.
pub fn row_with(reader: &mut dyn SysRead, sysroot: &Path, dev: &str) -> Res<Option<Value>> {
    let fd = open_dir(&sysroot.join(dev))?;
    let dir = fd.as_fd();
    let props = uevent(reader, dir)?;
    let devtype = common::prop(&props, "DEVTYPE");
    if devtype == Some("partition") {
        return Ok(None); // no duplicate parent/partition traffic
    }
    if devtype != Some("disk") || reader.read(dir, "dev", 64)? != dev {
        return Err(Fail::Invalid("invalid device identity"));
    }
    let name = format!("/dev/{}", common::prop(&props, "DEVNAME").unwrap_or(""));
    if !model::path(&name) || !mm_storage::io::safe(&name, 1024) {
        return Err(Fail::Invalid("invalid device name"));
    }
    let seq = sequence(reader, dir)?;
    let start = common::monotonic_ns()?;
    let wall = common::wall_time();
    let (count, reason) = match reader.read(dir, "stat", 4096).and_then(|t| parse_stat(&t)) {
        Ok(c) => (c, None),
        Err(e) => (model::counters([None; 4]), Some(e.reason())),
    };
    let end = common::monotonic_ns()?;
    if sequence(reader, dir)? != seq || uevent(reader, dir)? != props {
        return Err(Fail::Invalid("device changed"));
    }
    let check = open_dir(&sysroot.join(dev))?;
    let same = rustix::fs::fstat(&check)?.st_ino == rustix::fs::fstat(&fd)?.st_ino;
    if !same || sequence(reader, check.as_fd())? != seq {
        return Err(Fail::Invalid("device replaced"));
    }
    drop(check);
    let elapsed = end.saturating_sub(start);
    let middle = start.saturating_add(elapsed / 2);
    #[allow(clippy::cast_precision_loss)] // Python: (end - start) / 2e9, a float
    let time = wall + elapsed as f64 / 2e9;
    Ok(Some(
        json!({"key": dev, "generation": seq, "name": name, "scope": "whole_device", "time": time,
                   "monotonic_ns": middle, "counters": count, "reason": reason}),
    ))
}

/// `sample(sysroot)` on this host.
pub fn sample() -> Res<Value> {
    sample_with(&mut HostRead, &Root::host(), model::RECORDS_MAX)
}

/// `sample` under `root` (`/proc/...` and `/sys/dev/block` beneath it), with replaceable reads and record bound.
pub fn sample_with(reader: &mut dyn SysRead, root: &Root, records_max: usize) -> Res<Value> {
    let boot_text = common::read_bounded(&root.path("/proc/sys/kernel/random/boot_id"), 128)?;
    let boot = model::uuid_canon(mm_base::py::strip(&boot_text, None))
        .ok_or(Fail::Invalid("invalid boot identity"))?;
    let link = std::fs::read_link(root.path("/proc/self/ns/mnt"))?;
    let namespace = link
        .to_str()
        .filter(|n| linux::namespace_ok(n))
        .ok_or(Fail::Invalid("invalid namespace"))?
        .to_string();
    let sysroot = root.path("/sys/dev/block");
    let mut names: Vec<String> = Vec::new();
    let mut problem: Option<&'static str> = None;
    for (n, entry) in std::fs::read_dir(&sysroot)?.enumerate() {
        if n >= ENTRIES_MAX {
            problem = Some("truncated");
            break;
        }
        let entry = entry?;
        if let Some(name) = entry.file_name().to_str().filter(|d| linux::devt(d)) {
            names.push(name.to_string());
        }
    }
    names.sort_by_key(|d| linux::devt_key(d));
    let mut rows = Vec::new();
    for dev in &names {
        if rows.len() >= records_max {
            problem = Some("truncated");
            break;
        }
        match row_with(reader, &sysroot, dev) {
            Ok(Some(r)) => rows.push(r),
            Ok(None) => {}
            Err(e) => problem = problem.or(Some(e.reason())),
        }
    }
    Ok(
        json!({"boot": boot, "domain": format!("linux-sysfs-v1:{namespace}"), "time": common::wall_time(),
              "monotonic_ns": common::monotonic_ns()?, "state": if problem.is_some() { "PARTIAL" } else { "OK" },
              "reason": problem, "devices": rows}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sectors_are_512_bytes_and_extra_fields_are_allowed() {
        let want =
            json!({"read_bytes": 1024, "write_bytes": 2048, "read_ops": 10, "write_ops": 20});
        assert_eq!(parse_stat("10 0 2 99 20 0 4 99 0 200 300").unwrap(), want);
        assert_eq!(
            parse_stat("10 2 2 99 20 5 4 99 0 200 300 5 0 4 10 1 1").unwrap(),
            want
        );
    }

    #[test]
    fn bad_statistics_are_errors() {
        for bad in [
            "1 2 3",
            &"1 ".repeat(33),
            "a 0 0 0 0 0 0 0 0 0 0",
            "-1 0 0 0 0 0 0 0 0 0 0",
            "\u{663} 0 0 0 0 0 0 0 0 0 0",
        ] {
            assert!(parse_stat(bad).is_err(), "{bad}");
        }
        assert!(parse_stat(&format!("0 0 {} 0 0 0 0 0 0 0 0", u64::MAX)).is_err()); // * 512 overflows
        assert!(parse_stat("0 0 0 0 0 0 0 0 0 0 99999999999999999999").is_err());
        assert!(parse_stat(&format!("{} 0 0 0 0 0 0 0 0 0 0", u64::MAX)).is_ok());
        assert!(parse_stat(&" ".repeat(4097)).is_err());
    }
}
