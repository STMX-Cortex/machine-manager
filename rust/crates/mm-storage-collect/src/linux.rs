// SPDX-License-Identifier: Apache-2.0
//! `core/mmstorage_linux.py`: opt-in Linux storage observation. No raw-device reads, mounts, runtime writes or
//! control. Not cfg-gated: /proc and /sys are read under a root path that tests replace.

use std::collections::{HashMap, HashSet};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use rustix::fs::{Mode, OFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::common::{self, Env};
use crate::fail::{Fail, Res};
use crate::model;

/// The largest mount table.
pub const MOUNT_BYTES: usize = 1 << 20;
/// The most mount table lines.
pub const MOUNT_LINES: usize = 4096;
/// The longest mount table line.
pub const LINE_BYTES: usize = 32768;
/// The most /sys/dev/block entries.
pub const SYS_ENTRIES: usize = 1024;
/// The largest worker output.
pub const WORK_BYTES: usize = 2 << 20;
/// The default overall time limit.
pub const TOTAL_TIMEOUT: f64 = 5.0;
/// The discovery worker time limit.
pub const DISCOVERY_TIMEOUT: f64 = 1.5;
/// The time limit of one probe worker.
pub const PROBE_TIMEOUT: f64 = 0.35;

const LOCAL: &[&str] = &[
    "ext2", "ext3", "ext4", "xfs", "btrfs", "f2fs", "vfat", "msdos", "exfat", "ntfs", "ntfs3",
    "hfs", "hfsplus", "ufs", "jfs", "reiserfs", "reiser4", "nilfs2", "squashfs", "iso9660", "udf",
    "bcachefs", "zfs",
];
const NETWORK: &[&str] = &[
    "nfs",
    "nfs4",
    "cifs",
    "smb3",
    "smbfs",
    "9p",
    "ceph",
    "afs",
    "coda",
    "ncpfs",
    "glusterfs",
    "lustre",
    "fuse.sshfs",
    "fuse.glusterfs",
    "fuse.ceph",
];
const MEMORY: &[&str] = &["tmpfs", "ramfs", "hugetlbfs"];
const PSEUDO: &[&str] = &[
    "proc",
    "sysfs",
    "devtmpfs",
    "devpts",
    "cgroup",
    "cgroup2",
    "securityfs",
    "tracefs",
    "debugfs",
    "pstore",
    "configfs",
    "fusectl",
    "mqueue",
    "rpc_pipefs",
    "binfmt_misc",
    "autofs",
    "bpf",
    "nsfs",
    "efivarfs",
    "selinuxfs",
    "smackfs",
    "resctrl",
    "nfsd",
    "functionfs",
];

/// `category(fs_type)`.
pub fn category(fs_type: &str) -> &'static str {
    if fs_type == "overlay" {
        return "overlay";
    }
    for (values, name) in [
        (LOCAL, "local"),
        (NETWORK, "network"),
        (MEMORY, "memory"),
        (PSEUDO, "pseudo"),
    ] {
        if values.contains(&fs_type) {
            return name;
        }
    }
    "unknown"
}

fn ascii_digits(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

/// `_devt(value)`: `major:minor`, each 1 to 10 ASCII digits and at most `2**32 - 1`.
pub fn devt(value: &str) -> bool {
    match value.split_once(':') {
        Some((a, b)) => [a, b].iter().all(|p| {
            ascii_digits(p, 1, 10) && p.parse::<u64>().is_ok_and(|n| n <= u64::from(u32::MAX))
        }),
        None => false,
    }
}

/// The `major:minor` text without leading zeros (`":".join(str(int(x)) ...)`); `value` passed `devt`.
fn devt_norm(value: &str) -> String {
    value
        .split(':')
        .map(|p| {
            p.parse::<u64>()
                .map_or_else(|_| p.to_string(), |n| n.to_string())
        })
        .collect::<Vec<_>>()
        .join(":")
}

/// The sort key of a `devt` name.
pub fn devt_key(value: &str) -> (u64, u64) {
    let mut parts = value
        .split(':')
        .map(|p| p.parse::<u64>().unwrap_or(u64::MAX));
    (
        parts.next().unwrap_or(u64::MAX),
        parts.next().unwrap_or(u64::MAX),
    )
}

/// `_word(value)`: decode the four mountinfo escapes `\040 \011 \012 \134`; any other backslash is an error.
/// Python: `re.search(r"\\(?!040|011|012|134)")` refuses, then one `re.sub` pass decodes.
fn word(value: &str) -> Res<String> {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some((before, after)) = rest.split_once('\\') {
        out.push_str(before);
        let code = after.get(..3);
        let c = match code {
            Some("040") => ' ',
            Some("011") => '\t',
            Some("012") => '\n',
            Some("134") => '\\',
            _ => return Err(Fail::Invalid("invalid mount escape")),
        };
        out.push(c);
        rest = after.get(3..).unwrap_or("");
    }
    out.push_str(rest);
    Ok(out)
}

/// One mountinfo row (the keys and order of the Python dict).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountRow {
    /// The kernel mount ID.
    pub mount_id: u64,
    /// The parent mount ID.
    pub parent_id: u64,
    /// `major:minor` of the filesystem.
    pub dev: String,
    /// The mount path.
    pub mount: String,
    /// The filesystem type.
    pub fs_type: String,
    /// `category(fs_type)`.
    pub category: String,
    /// `ro` in the mount or superblock flags.
    pub read_only: bool,
}

/// The parsed mount table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Mounts {
    /// The valid rows, duplicate IDs removed.
    pub mounts: Vec<MountRow>,
    /// `truncated`, `invalid_data` or none.
    pub reason: Option<&'static str>,
}

/// The bounds of `parse_mountinfo` (tests lower them, as the Python tests patch the module constants).
#[derive(Debug, Clone, Copy)]
pub struct MountLimits {
    /// `MOUNT_BYTES`.
    pub bytes: usize,
    /// `MOUNT_LINES`.
    pub lines: usize,
    /// `LINE_BYTES`.
    pub line_bytes: usize,
}

impl Default for MountLimits {
    fn default() -> Self {
        MountLimits {
            bytes: MOUNT_BYTES,
            lines: MOUNT_LINES,
            line_bytes: LINE_BYTES,
        }
    }
}

fn mount_row(raw_line: &[u8], limits: &MountLimits) -> Res<MountRow> {
    if raw_line.len() > limits.line_bytes {
        return Err(Fail::Cut("mount line too large"));
    }
    let decoded = mm_base::py::decode_surrogateescape(raw_line);
    let line = decoded.as_str();
    let (left, right, sep) = match line.split_once(" - ") {
        Some((l, r)) => (l, r, true),
        None => (line, "", false),
    };
    let (a, b) = (mm_base::py::split_ws(left), mm_base::py::split_ws(right));
    let dev_field = a.get(2).copied().unwrap_or("");
    if !sep || a.len() < 6 || b.len() != 3 || !devt(dev_field) {
        return Err(Fail::Invalid("invalid mount row"));
    }
    let (Some(&id_text), Some(&parent_text)) = (a.first(), a.get(1)) else {
        return Err(Fail::Invalid("invalid mount row"));
    };
    if !ascii_digits(id_text, 1, 19) || !ascii_digits(parent_text, 1, 19) {
        return Err(Fail::Invalid("invalid mount identity"));
    }
    let (Ok(mid), Ok(parent)) = (id_text.parse::<u64>(), parent_text.parse::<u64>()) else {
        return Err(Fail::Invalid("invalid mount identity"));
    };
    if !(0 < mid && mid <= model::BYTES_MAX) || parent > model::BYTES_MAX || mid == parent {
        return Err(Fail::Invalid("invalid mount identity"));
    }
    let mount = word(a.get(4).copied().unwrap_or(""))?;
    let fs_type = b.first().copied().unwrap_or("");
    if !model::path(&mount) || !model::text(fs_type, 64) {
        return Err(Fail::Invalid("invalid mount name"));
    }
    let flags: HashSet<&str> = a.get(5).copied().unwrap_or("").split(',').collect();
    let superflags: HashSet<&str> = b.get(2).copied().unwrap_or("").split(',').collect();
    let one = |s: &HashSet<&str>| s.contains("ro") != s.contains("rw");
    if !one(&flags) || !one(&superflags) {
        return Err(Fail::Invalid("invalid mount flags"));
    }
    Ok(MountRow {
        mount_id: mid,
        parent_id: parent,
        dev: devt_norm(dev_field),
        mount,
        fs_type: fs_type.to_string(),
        category: category(fs_type).to_string(),
        read_only: flags.contains("ro") || superflags.contains("ro"),
    })
}

/// `parse_mountinfo(text)`: the bounded pure parser. Keeps kernel mount IDs; never returns sources, options or
/// credentials. `Err(Cut)` for a table over the byte bound.
pub fn parse_mountinfo(text: &str) -> Res<Mounts> {
    parse_mountinfo_with(text, &MountLimits::default())
}

/// `parse_mountinfo` with explicit bounds.
pub fn parse_mountinfo_with(text: &str, limits: &MountLimits) -> Res<Mounts> {
    parse_mountinfo_raw(text.as_bytes(), limits)
}

/// `parse_mountinfo` of the raw bytes of the mount table: the byte bounds count the original bytes, as Python's
/// `encode("utf-8", "surrogateescape")` gives them back; a byte that is not UTF-8 fails the text checks.
pub fn parse_mountinfo_raw(text: &[u8], limits: &MountLimits) -> Res<Mounts> {
    if text.len() > limits.bytes {
        return Err(Fail::Cut("mount table too large"));
    }
    let (mut rows, mut seen, mut bad) = (Vec::new(), HashSet::new(), HashSet::new());
    let mut reason: Option<&'static str> = None;
    for (n, line) in text.split(|b| *b == b'\n').enumerate() {
        if n >= limits.lines {
            reason = Some("truncated");
            break;
        }
        if line.is_empty() {
            continue;
        }
        let row = mount_row(line, limits).and_then(|row| {
            if seen.contains(&row.mount_id) {
                bad.insert(row.mount_id);
                return Err(Fail::Invalid("duplicate mount identity"));
            }
            seen.insert(row.mount_id);
            Ok(row)
        });
        match row {
            Ok(row) => rows.push(row),
            Err(Fail::Cut(_)) => reason = Some("truncated"),
            Err(_) => {
                if reason != Some("truncated") {
                    reason = Some("invalid_data");
                }
            }
        }
    }
    rows.retain(|r| !bad.contains(&r.mount_id));
    Ok(Mounts {
        mounts: rows,
        reason,
    })
}

/// The vector form: `parse_mountinfo(input["text"])`.
pub(crate) fn vector_mounts(input: &Value) -> Res<Value> {
    let text = input
        .get("text")
        .and_then(Value::as_str)
        .ok_or(Fail::Invalid("text"))?;
    let parsed = parse_mountinfo(text)?;
    serde_json::to_value(parsed).map_err(|_| Fail::Invalid("unserializable"))
}

// ---------------------------------------------------------------- discovery (worker side)

/// The root that /proc, /sys and /run are read under: `/` on a real host, a fixture folder in tests.
#[derive(Debug, Clone)]
pub struct Root(pub PathBuf);

impl Root {
    /// The real host.
    pub fn host() -> Root {
        Root(PathBuf::from("/"))
    }

    /// An absolute host path under this root.
    pub fn path(&self, abs: &str) -> PathBuf {
        self.0.join(abs.trim_start_matches('/'))
    }
}

/// `re.fullmatch(r"mnt:\[[0-9]{1,20}\]", value)`.
pub fn namespace_ok(value: &str) -> bool {
    value
        .strip_prefix("mnt:[")
        .and_then(|r| r.strip_suffix(']'))
        .is_some_and(|d| ascii_digits(d, 1, 20))
}

/// The bounds of `_disks` (tests lower them, as the Python tests patch `SYS_ENTRIES` and `RECORDS_MAX`).
#[derive(Debug, Clone, Copy)]
pub struct DiskLimits {
    /// `SYS_ENTRIES`.
    pub entries: usize,
    /// `mmstorage.RECORDS_MAX`.
    pub records: usize,
}

impl Default for DiskLimits {
    fn default() -> Self {
        DiskLimits {
            entries: SYS_ENTRIES,
            records: model::RECORDS_MAX,
        }
    }
}

/// One block device of `_disks`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskScan {
    /// `major:minor`.
    pub dev: String,
    /// `/dev/<DEVNAME>`.
    pub name: String,
    /// `block` or `virtual`.
    pub kind: &'static str,
    /// 512-byte sectors times 512, if valid.
    pub size_bytes: Option<u64>,
    /// A partition.
    pub partition: bool,
    /// udev `ID_PART_ENTRY_UUID`.
    pub part_uuid: Option<String>,
    /// The lower-case WWN.
    pub wwn: Option<String>,
    /// udev `ID_FS_UUID`, if hex digits and dashes.
    pub fs_uuid: Option<String>,
    /// The partition start sector.
    pub start: Option<u64>,
    /// The disk sequence number text.
    pub diskseq: Option<String>,
    /// The storage id.
    pub id: String,
}

impl DiskScan {
    /// The Python dict (its key order).
    pub fn to_value(&self) -> Value {
        json!({"dev": self.dev, "name": self.name, "kind": self.kind, "size_bytes": self.size_bytes,
               "partition": self.partition, "part_uuid": self.part_uuid, "wwn": self.wwn, "fs_uuid": self.fs_uuid,
               "start": self.start, "diskseq": self.diskseq, "id": self.id})
    }
}

fn session_device(boot: &str, namespace: &str, dev: &str, diskseq: Option<&str>) -> Res<String> {
    let token = model::token(&[json!(boot), json!(namespace), json!(dev), json!(diskseq)])?;
    model::storage_id("device", "session", &token)
}

/// `_device_identity(row, boot, namespace)`.
fn device_identity(row: &DiskScan, boot: &str, namespace: &str) -> Res<String> {
    if row.partition
        && let Some(part_uuid) = row.part_uuid.as_deref().filter(|p| !p.is_empty())
        && let Ok(id) = model::storage_id("device", "uuid", part_uuid)
    {
        return Ok(id);
    }
    if let Some(wwn) = row.wwn.as_deref().filter(|w| !w.is_empty()) {
        if !row.partition {
            return model::storage_id("device", "wwn", wwn);
        }
        if let Some(start) = row.start {
            let token = model::token(&[json!("linux-partition"), json!(wwn), json!(start)])?;
            return model::storage_id("device", "native", &token);
        }
    }
    session_device(boot, namespace, &row.dev, row.diskseq.as_deref())
}

fn digits_value(text: Option<String>) -> Option<u64> {
    text.filter(|s| ascii_digits(s, 1, 19))
        .and_then(|s| s.parse::<u64>().ok())
}

/// `_disks(boot, namespace, sysroot, udev)`: the block devices under `sysroot` with udev properties from `udev`.
/// `Err(Os)` when `sysroot` cannot be listed.
pub fn disks(
    boot: &str,
    namespace: &str,
    sysroot: &Path,
    udev: &Path,
) -> Res<(Vec<DiskScan>, Option<&'static str>)> {
    disks_with(boot, namespace, sysroot, udev, &DiskLimits::default())
}

/// `_disks` with explicit bounds.
pub fn disks_with(
    boot: &str,
    namespace: &str,
    sysroot: &Path,
    udev: &Path,
    limits: &DiskLimits,
) -> Res<(Vec<DiskScan>, Option<&'static str>)> {
    let mut entries: Vec<String> = Vec::new();
    let mut reason: Option<&'static str> = None;
    for (n, entry) in std::fs::read_dir(sysroot)?.enumerate() {
        if n >= limits.entries {
            reason = Some("truncated");
            break;
        }
        let entry = entry?;
        if let Some(name) = entry.file_name().to_str().filter(|n| devt(n)) {
            entries.push(name.to_string());
        }
    }
    entries.sort_by_key(|d| devt_key(d));
    if entries.len() > limits.records {
        reason = Some("truncated");
    }
    let mut rows: Vec<DiskScan> = Vec::new();
    for dev in entries.iter().take(limits.records) {
        let root = sysroot.join(dev);
        let attrs =
            common::properties(common::optional(&root.join("uevent"), 16384).as_deref(), "");
        let props = common::properties(
            common::optional(&udev.join(format!("b{dev}")), 16384).as_deref(),
            "E:",
        );
        let Some(name) = common::prop(&attrs, "DEVNAME")
            .filter(|n| !n.is_empty())
            .map(|n| format!("/dev/{n}"))
        else {
            reason = reason.or(Some("invalid_data"));
            continue;
        };
        if !model::path(&name) || !common::unmasked(&name) {
            reason = reason.or(Some("invalid_data"));
            continue;
        }
        let size = digits_value(common::optional(&root.join("size"), 16384))
            .and_then(|s| s.checked_mul(512))
            .filter(|s| *s <= model::BYTES_MAX);
        if size.is_none() {
            reason = reason.or(Some("read_failed"));
        }
        let partition = common::prop(&attrs, "DEVTYPE") == Some("partition")
            || common::optional(&root.join("partition"), 16384).is_some();
        let wwn = [
            common::prop(&props, "ID_WWN_WITH_EXTENSION"),
            common::prop(&props, "ID_WWN"),
        ]
        .into_iter()
        .flatten()
        .find(|w| !w.is_empty())
        .map(str::to_string)
        .or_else(|| common::optional(&root.join("wwid"), 1024).filter(|w| !w.is_empty()))
        .or_else(|| {
            common::optional(&root.join("device").join("wwid"), 1024).filter(|w| !w.is_empty())
        })
        .filter(|w| model::text(w, 512))
        .map(|w| w.to_lowercase());
        let start = digits_value(common::optional(&root.join("start"), 64));
        let mut diskseq = common::optional(&root.join("diskseq"), 64);
        if partition && diskseq.is_none() {
            diskseq = common::optional(&root.join("..").join("diskseq"), 64);
        }
        let fs_uuid = common::prop(&props, "ID_FS_UUID")
            .filter(|u| {
                (1..=128).contains(&u.len())
                    && u.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
            })
            .map(str::to_string);
        let mut row = DiskScan {
            dev: dev.clone(),
            name,
            kind: "block",
            size_bytes: size,
            partition,
            part_uuid: common::prop(&props, "ID_PART_ENTRY_UUID").map(str::to_string),
            wwn,
            fs_uuid,
            start,
            diskseq,
            id: String::new(),
        };
        if mm_base::paths::realpath(&root.to_string_lossy()).contains("/virtual/") {
            row.kind = "virtual";
        }
        row.id = match device_identity(&row, boot, namespace) {
            Ok(id) => id,
            Err(_) => session_device(boot, namespace, dev, row.diskseq.as_deref())?,
        };
        rows.push(row);
    }
    // cloned WWNs/PARTUUIDs must not merge native objects
    let counts = common::counter(rows.iter().map(|r| r.id.clone()));
    for row in &mut rows {
        if counts.get(&row.id).copied().unwrap_or(0) > 1 {
            row.id = session_device(boot, namespace, &row.dev, row.diskseq.as_deref())?;
        }
    }
    Ok((rows, reason))
}

/// `discover()`: the worker-only metadata scan; never opens mount paths or block devices.
pub fn discover(root: &Root) -> Res<Value> {
    let boot_text = common::read_bounded(&root.path("/proc/sys/kernel/random/boot_id"), 128)?;
    let boot = model::uuid_canon(mm_base::py::strip(&boot_text, None))
        .ok_or(Fail::Invalid("invalid boot identity"))?;
    let link = std::fs::read_link(root.path("/proc/self/ns/mnt"))?;
    let namespace = link
        .to_str()
        .filter(|n| namespace_ok(n))
        .ok_or(Fail::Invalid("invalid mount namespace"))?
        .to_string();
    let raw = common::read_raw(&root.path("/proc/self/mountinfo"), MOUNT_BYTES)?;
    let parsed = parse_mountinfo_raw(&raw, &MountLimits::default())?;
    if !parsed.mounts.iter().any(|r| r.mount == "/") {
        return Err(Fail::Invalid("root mount unavailable"));
    }
    let (found, reason) = match disks(
        &boot,
        &namespace,
        &root.path("/sys/dev/block"),
        &root.path("/run/udev/data"),
    ) {
        Ok(v) => v,
        Err(Fail::Os(e)) => (Vec::new(), Some(crate::fail::os_reason(&e))),
        Err(other) => return Err(other),
    };
    Ok(json!({"boot": boot, "namespace": namespace,
              "mounts": serde_json::to_value(&parsed.mounts).map_err(|_| Fail::Invalid("mounts"))?,
              "disks": found.iter().map(DiskScan::to_value).collect::<Vec<_>>(),
              "reason": parsed.reason.or(reason)}))
}

// ---------------------------------------------------------------- the probe (worker side)

/// `os.fstatvfs` fields that `probe` reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vfs {
    /// `f_frsize`.
    pub frsize: u64,
    /// `f_blocks`.
    pub blocks: u64,
    /// `f_bfree`.
    pub bfree: u64,
    /// `f_bavail`.
    pub bavail: u64,
}

/// The system calls of `probe`, so that tests can replace them (the Python tests patch `os.open`, `os.close`,
/// `os.fstatvfs` and `_read`).
pub trait ProbeOs {
    /// `os.open(path, O_PATH | O_CLOEXEC | O_NOFOLLOW)`: a descriptor number.
    fn open_path(&mut self, path: &str) -> Res<i32>;
    /// `os.close(fd)`.
    fn close(&mut self, fd: i32);
    /// `_read(path, limit)` as bytes.
    fn read(&mut self, path: &Path, limit: usize) -> Res<Vec<u8>>;
    /// `os.fstatvfs(fd)`.
    fn fstatvfs(&mut self, fd: i32) -> Res<Vfs>;
}

/// The real system calls. `O_PATH` exists only on Linux; elsewhere `open_path` fails with ENOSYS.
#[derive(Debug, Default)]
pub struct HostProbe {
    fds: HashMap<i32, OwnedFd>,
}

impl ProbeOs for HostProbe {
    fn open_path(&mut self, path: &str) -> Res<i32> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            use std::os::fd::AsRawFd;
            let fd = rustix::fs::open(
                path,
                OFlags::PATH | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::empty(),
            )?;
            let n = fd.as_raw_fd();
            self.fds.insert(n, fd);
            Ok(n)
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let _ = (path, &self.fds, OFlags::empty(), Mode::empty());
            Err(Fail::from(rustix::io::Errno::NOSYS))
        }
    }

    fn close(&mut self, fd: i32) {
        self.fds.remove(&fd);
    }

    fn read(&mut self, path: &Path, limit: usize) -> Res<Vec<u8>> {
        common::read_raw(path, limit)
    }

    fn fstatvfs(&mut self, fd: i32) -> Res<Vfs> {
        let owned = self
            .fds
            .get(&fd)
            .ok_or(Fail::from(rustix::io::Errno::BADF))?;
        let v = rustix::fs::fstatvfs(owned)?;
        Ok(Vfs {
            frsize: v.f_frsize,
            blocks: v.f_blocks,
            bfree: v.f_bfree,
            bavail: v.f_bavail,
        })
    }
}

/// `_mount_id(fd)`: the `mnt_id:` line of `/proc/self/fdinfo/<fd>`.
fn mount_id_of(os: &mut dyn ProbeOs, root: &Root, fd: i32) -> Res<u64> {
    let raw = os.read(&root.path(&format!("/proc/self/fdinfo/{fd}")), 4096)?;
    let text = mm_base::py::decode_surrogateescape(&raw);
    for line in text.split('\n') {
        // re.fullmatch(r"mnt_id:\s+[0-9]{1,19}", line)
        if let Some(rest) = line.strip_prefix("mnt_id:") {
            let digits = rest.trim_start_matches(mm_base::py::is_space);
            if digits.len() < rest.len() && ascii_digits(digits, 1, 19) {
                return digits
                    .parse::<u64>()
                    .map_err(|_| Fail::Invalid("mount identity unavailable"));
            }
        }
    }
    Err(Fail::Invalid("mount identity unavailable"))
}

/// `_mount_dev(mount_id)`: the mountinfo `major:minor` of one live mount (Btrfs `fstat` reports a per-subvolume
/// `st_dev` instead).
fn mount_dev(os: &mut dyn ProbeOs, root: &Root, mount_id: u64) -> Res<Option<String>> {
    let raw = os.read(&root.path("/proc/self/mountinfo"), MOUNT_BYTES)?;
    Ok(parse_mountinfo_raw(&raw, &MountLimits::default())?
        .mounts
        .into_iter()
        .find(|r| r.mount_id == mount_id)
        .map(|r| r.dev))
}

fn probe_result(
    mount_id: Option<u64>,
    dev: Option<&str>,
    capacity: Value,
    reason: Option<&str>,
) -> Value {
    json!({"mount_id": mount_id, "dev": dev, "capacity": capacity, "reason": reason})
}

/// `probe(path, mount_ids)`: pin an `O_PATH` descriptor, identify its mount, read capacity, recheck the path.
pub fn probe(os: &mut dyn ProbeOs, root: &Root, path: &str, mount_ids: &[u64]) -> Res<Value> {
    let fd = os.open_path(path)?;
    let out = probe_fd(os, root, path, mount_ids, fd);
    os.close(fd);
    out
}

fn probe_fd(
    os: &mut dyn ProbeOs,
    root: &Root,
    path: &str,
    mount_ids: &[u64],
    fd: i32,
) -> Res<Value> {
    let none = model::capacity_none();
    let mount_id = mount_id_of(os, root, fd)?;
    // Compare the same kernel field that discovery recorded; a vanished row is an unknown mount, not a sample.
    let Some(dev) = mount_dev(os, root, mount_id)? else {
        return Ok(probe_result(None, None, none, Some("read_failed")));
    };
    if !mount_ids.contains(&mount_id) {
        // identity only: never sample an unselected overmount
        return Ok(probe_result(
            Some(mount_id),
            Some(&dev),
            none,
            Some("unsupported"),
        ));
    }
    let sampled = (|| -> Res<Option<Value>> {
        let v = os.fstatvfs(fd)?;
        if v.frsize == 0 {
            return Err(Fail::Invalid("invalid filesystem block size"));
        }
        let wide = |n: u64| u128::from(n).checked_mul(u128::from(v.frsize));
        let cap = model::capacity_wide(wide(v.blocks), wide(v.bfree), wide(v.bavail))?;
        let check = os.open_path(path)?;
        let again = mount_id_of(os, root, check);
        os.close(check);
        Ok((again? == mount_id).then_some(cap))
    })();
    Ok(match sampled {
        Ok(Some(cap)) => probe_result(Some(mount_id), Some(&dev), cap, None),
        Ok(None) => probe_result(None, Some(&dev), none, Some("read_failed")),
        Err(e) => probe_result(Some(mount_id), Some(&dev), none, Some(e.reason())),
    })
}

// ---------------------------------------------------------------- the worker entry

fn worker_probe(arg: &str) -> Res<Value> {
    let args = common::strict_text(arg)?;
    let path = common::get(&args, "path")?;
    let path_s = path
        .as_str()
        .ok_or(Fail::Invalid("invalid storage mounts"))?;
    model::select_mounts("local", &[path_s], &[], &[])?;
    let mids = common::get(&args, "mount_ids")?
        .as_array()
        .ok_or(Fail::Invalid("invalid probe identities"))?;
    if mids.is_empty() || mids.len() > MOUNT_LINES {
        return Err(Fail::Invalid("invalid probe identities"));
    }
    let mut ids = Vec::with_capacity(mids.len());
    for m in mids {
        let id = model::int_of(m)
            .filter(|n| *n > 0 && *n <= i128::from(model::BYTES_MAX))
            .and_then(|n| u64::try_from(n).ok())
            .ok_or(Fail::Invalid("invalid probe identities"))?;
        ids.push(id);
    }
    probe(&mut HostProbe::default(), &Root::host(), path_s, &ids)
}

/// The worker process (`python -I mmstorage_linux.py --discover | --probe JSON`): the exit code and the one
/// output line. Bad arguments exit 2 with no output; a failure is `{"error": reason}` with exit 0.
pub fn worker_main(args: &[String]) -> (i32, Option<String>) {
    let value = match args {
        [mode] if mode == "--discover" => discover(&Root::host()),
        [mode, arg] if mode == "--probe" => worker_probe(arg),
        _ => return (2, None),
    };
    let value = value.unwrap_or_else(|e| json!({"error": e.reason()}));
    (0, Some(common::worker_line(&value)))
}

// ---------------------------------------------------------------- the collector (parent side)

/// `_valid_probe(doc)`: the exact probe result shape.
pub fn valid_probe(doc: &Value) -> bool {
    let Some(m) = doc.as_object() else {
        return false;
    };
    if m.len() != 4
        || !["mount_id", "dev", "capacity", "reason"]
            .iter()
            .all(|k| m.contains_key(*k))
    {
        return false;
    }
    let mid = m.get("mount_id").unwrap_or(&Value::Null);
    let reason = m.get("reason").unwrap_or(&Value::Null);
    if !mid.is_null() {
        let ok = model::int_of(mid).is_some_and(|n| n > 0 && n <= i128::from(model::BYTES_MAX))
            && m.get("dev").and_then(Value::as_str).is_some_and(devt);
        if !ok {
            return false;
        }
    }
    if mid.is_null() && reason.is_null() {
        return false;
    }
    let Some(cap) = m.get("capacity").and_then(Value::as_object) else {
        return false;
    };
    let keys = ["total_bytes", "free_bytes", "available_bytes", "used_bytes"];
    if cap.len() != 4
        || !keys
            .iter()
            .all(|k| cap.get(*k).is_some_and(model::bytes_ok))
    {
        return false;
    }
    let field = |k: &str| cap.get(k).and_then(Value::as_u64);
    let Ok(expected) = model::capacity(
        field("total_bytes"),
        field("free_bytes"),
        field("available_bytes"),
    ) else {
        return false; // Python: capacity() raises ValueError, which _work turns into invalid_data
    };
    if Value::Object(cap.clone()) != expected {
        return false;
    }
    if cap.values().any(Value::is_null) {
        reason.as_str().and_then(common::reason_of).is_some()
    } else {
        reason.is_null()
    }
}

/// `_work`'s reading of one finished worker run: `(doc, None)` or `(None, reason)`.
pub fn interpret(mode: &str, run: &crate::run::Bounded) -> (Option<Value>, Option<&'static str>) {
    if let Some(reason) = run.reason() {
        return (None, Some(reason));
    }
    if run.rc != Some(0) {
        return (None, Some("read_failed"));
    }
    let Ok(doc) = common::strict_json(&run.out) else {
        return (None, Some("invalid_data"));
    };
    if let Some(reason) = common::worker_error(&doc) {
        return (None, Some(reason));
    }
    if mode == "--probe" && !valid_probe(&doc) {
        return (None, Some("invalid_data"));
    }
    (Some(doc), None)
}

/// The real host: `sys.platform`, the clocks, and workers started from `argv`.
#[derive(Debug, Clone)]
pub struct HostEnv {
    /// The worker argv prefix (`common::worker_argv("linux")` in the mm binary).
    pub worker: Vec<String>,
}

impl Env for HostEnv {
    fn platform(&self) -> &str {
        common::host_platform()
    }

    fn time(&mut self) -> f64 {
        common::wall_time()
    }

    fn monotonic(&mut self) -> f64 {
        common::monotonic()
    }

    fn work(
        &mut self,
        mode: &str,
        payload: Option<&Value>,
        timeout: f64,
    ) -> (Option<Value>, Option<&'static str>) {
        let max = if mode == "--discover" {
            WORK_BYTES
        } else {
            4096
        };
        interpret(
            mode,
            &common::run_worker(&self.worker, mode, payload, timeout, max),
        )
    }
}

/// `collect(machine_id, include, exclude, timeout_s)` on this host, with workers of this executable.
pub fn collect(
    machine_id: &str,
    include: &[String],
    exclude: &[String],
    timeout_s: f64,
) -> Res<Value> {
    let mut env = HostEnv {
        worker: common::worker_argv("linux")?,
    };
    collect_with(&mut env, machine_id, include, exclude, timeout_s)
}

/// The argument checks of `collect`; `Err` where Python raises `ValueError` before any worker.
pub(crate) fn check_args(
    machine_id: &str,
    include: &[String],
    exclude: &[String],
    timeout_s: f64,
) -> Res<()> {
    model::select_mounts("local", &[], include, exclude)?; // validate policy before any worker
    if !model::text(machine_id, 120)
        || !common::unmasked(machine_id)
        || !(0.05..=30.0).contains(&timeout_s)
    {
        return Err(Fail::Invalid("invalid storage collection arguments"));
    }
    Ok(())
}

/// `collect(...)`: one bounded foreground observation, with no cache writes. Non-Linux returns
/// UNKNOWN/unsupported. `Err` only for invalid arguments.
pub fn collect_with(
    env: &mut dyn Env,
    machine_id: &str,
    include: &[String],
    exclude: &[String],
    timeout_s: f64,
) -> Res<Value> {
    check_args(machine_id, include, exclude, timeout_s)?;
    let now = env.time();
    let deadline = env.monotonic() + timeout_s;
    if env.platform() != "linux" {
        return Ok(common::envelope(machine_id, now, Some("unsupported")));
    }
    let (data, error) = env.work("--discover", None, DISCOVERY_TIMEOUT.min(timeout_s));
    let data = match (data, error) {
        (_, Some(e)) => return Ok(common::envelope(machine_id, now, Some(e))),
        (Some(d), None) => d,
        (None, None) => return Ok(common::envelope(machine_id, now, Some("invalid_data"))),
    };
    Ok(
        assemble(env, machine_id, now, &data, include, exclude, deadline)
            .unwrap_or_else(|_| common::envelope(machine_id, now, Some("invalid_data"))),
    )
}

/// `_uuid_identity(value)`: an RFC UUID, else a namespaced native identity. `Err` for a non-string.
fn uuid_identity(value: &Value) -> Res<(&'static str, String)> {
    let s = value.as_str().ok_or(Fail::Invalid("not a string"))?;
    Ok(match model::uuid_canon(s) {
        Some(u) => ("uuid", u),
        None => ("native", format!("linux-fs-uuid:{}", s.to_lowercase())),
    })
}

fn selected(row: &Value, path: &str, include: &[String], exclude: &[String]) -> Res<bool> {
    let category = common::get(row, "category")?
        .as_str()
        .ok_or(Fail::Invalid("invalid storage mounts"))?;
    Ok(!model::select_mounts(category, &[path], include, exclude)?.is_empty())
}

fn str_field<'a>(row: &'a Value, key: &str) -> Res<&'a str> {
    common::get(row, key)?
        .as_str()
        .ok_or(Fail::Invalid("not a string"))
}

/// `_assemble(...)`: final records pass the full shared validator before leaving this module.
#[allow(clippy::too_many_lines)]
fn assemble(
    env: &mut dyn Env,
    machine_id: &str,
    now: f64,
    data: &Value,
    include: &[String],
    exclude: &[String],
    deadline: f64,
) -> Res<Value> {
    use common::{get, hash_key, or_value};
    use mm_base::py::truthy;
    let (Value::Array(rows), Value::Array(disks)) = (get(data, "mounts")?, get(data, "disks")?)
    else {
        return Err(Fail::Invalid("invalid discovery output"));
    };
    if rows.len() > MOUNT_LINES || disks.len() > model::RECORDS_MAX {
        return Err(Fail::Invalid("invalid discovery output"));
    }
    let boot = get(data, "boot")?
        .as_str()
        .filter(|b| model::uuid_canon(b).as_deref() == Some(*b));
    let namespace = get(data, "namespace")?.as_str().filter(|n| namespace_ok(n));
    let (Some(boot), Some(namespace)) = (boot, namespace) else {
        return Err(Fail::Invalid("invalid discovery identity"));
    };
    let mut problem = get(data, "reason")?.clone();
    let mut safe_rows: Vec<&Value> = Vec::new();
    for r in rows {
        let ok = get(r, "mount")?
            .as_str()
            .is_some_and(|m| model::path(m) && common::unmasked(m))
            && get(r, "fs_type")?
                .as_str()
                .is_some_and(|f| model::text(f, 64) && common::unmasked(f));
        if ok {
            safe_rows.push(r);
        }
    }
    let mut safe_disks: Vec<&Value> = Vec::new();
    for d in disks {
        if get(d, "name")?
            .as_str()
            .is_some_and(|n| model::text(n, model::TEXT_MAX) && common::unmasked(n))
        {
            safe_disks.push(d);
        }
    }
    if safe_rows.len() != rows.len() || safe_disks.len() != disks.len() {
        problem = or_value(problem, || json!("invalid_data"));
    }
    let (rows, disks) = (safe_rows, safe_disks);
    let mut diskmap: HashMap<String, &Value> = HashMap::new();
    for d in &disks {
        diskmap.insert(hash_key(get(d, "dev")?), d);
    }
    let mut ident_keys = Vec::new();
    for d in &disks {
        let fs = get(d, "fs_uuid")?;
        if truthy(fs) {
            let (basis, value) = uuid_identity(fs)?;
            ident_keys.push(format!("{basis}\u{0}{value}"));
        }
    }
    let uuids = common::counter(ident_keys);
    let mut bypath: IndexMap<String, Vec<&Value>> = IndexMap::new();
    let mut byid: HashMap<i128, &Value> = HashMap::new();
    let mut first: HashMap<(String, String), i128> = HashMap::new();
    for row in &rows {
        let mount = str_field(row, "mount")?;
        bypath.entry(mount.to_string()).or_default().push(row);
        let mid =
            model::int_of(get(row, "mount_id")?).ok_or(Fail::Invalid("invalid mount identity"))?;
        byid.insert(mid, row);
        let key = (
            hash_key(get(row, "dev")?),
            str_field(row, "fs_type")?.to_string(),
        );
        let low = first.get(&key).copied().unwrap_or(mid).min(mid);
        first.insert(key, low);
    }
    let mut wanted: Vec<String> = Vec::new();
    for (p, values) in &bypath {
        for r in values {
            if selected(r, p, include, exclude)? {
                wanted.push(p.clone());
                break;
            }
        }
    }
    let pairs: Vec<(&str, &str)> = rows
        .iter()
        .filter_map(|r| Some((r.get("fs_type")?.as_str()?, r.get("mount")?.as_str()?)))
        .collect();
    let automounts = common::automount_tree(pairs);
    wanted.sort_by(|a, b| (a.as_str() != "/", a).cmp(&(b.as_str() != "/", b)));
    let mut groups: IndexMap<(String, String), Map<String, Value>> = IndexMap::new();
    for path in &wanted {
        let candidates = bypath.get(path).cloned().unwrap_or_default();
        let remaining = deadline - env.monotonic();
        let (result, failure): (Option<Value>, Option<&'static str>) =
            if common::under_automount(&automounts, path) {
                (None, Some("unsupported")) // never wake an automount, including explicit selection
            } else {
                let mut ids = Vec::new();
                for r in &candidates {
                    if selected(r, path, include, exclude)? {
                        ids.push(get(r, "mount_id")?.clone());
                    }
                }
                let payload = json!({"path": path, "mount_ids": ids});
                if remaining <= 0.0 {
                    (None, Some("timeout"))
                } else {
                    env.work("--probe", Some(&payload), PROBE_TIMEOUT.min(remaining))
                }
            };
        let result = result.filter(truthy);
        if let Some(res) = &result
            && !res.is_object()
        {
            return Err(Fail::Invalid("invalid probe result")); // Python: AttributeError on .get
        }
        let res_get = |k: &str| {
            result
                .as_ref()
                .and_then(|r| r.get(k))
                .cloned()
                .unwrap_or(Value::Null)
        };
        let row: &Value;
        if result.is_some() && !res_get("mount_id").is_null() {
            let (rid, rdev) = (
                res_get("mount_id"),
                common::get(result.as_ref().unwrap_or(&Value::Null), "dev")?.clone(),
            );
            let found = candidates
                .iter()
                .copied()
                .find(|r| r.get("mount_id") == Some(&rid) && r.get("dev") == Some(&rdev));
            match found {
                Some(r) => row = r,
                None => {
                    // A hidden child/overmount cannot supply another filesystem's capacity.
                    let actual = model::int_of(&rid).and_then(|i| byid.get(&i).copied());
                    let covered = actual.is_some_and(|a| {
                        a.get("dev") == Some(&rdev)
                            && a.get("mount").and_then(Value::as_str).is_some_and(|m| {
                                path.starts_with(&format!("{}/", m.trim_end_matches('/')))
                            })
                    });
                    if !covered {
                        problem = or_value(problem, || json!("read_failed"));
                    }
                    continue;
                }
            }
        } else if let [only] = candidates.as_slice() {
            row = only;
            let from_result = res_get("reason");
            problem = or_value(problem, || match failure {
                Some(f) if !f.is_empty() => json!(f),
                _ => or_value(from_result, || json!("read_failed")),
            });
        } else {
            problem = or_value(problem, || json!(failure.unwrap_or("read_failed")));
            continue;
        }
        if !selected(row, path, include, exclude)? {
            continue;
        }
        let dev = get(row, "dev")?;
        let fs_type = str_field(row, "fs_type")?;
        let key = (hash_key(dev), fs_type.to_string());
        if !groups.contains_key(&key) {
            if groups.len() >= model::RECORDS_MAX {
                problem = json!("truncated");
                continue;
            }
            let disk = diskmap.get(&key.0).copied().filter(|d| truthy(d));
            let fs_uuid = disk
                .and_then(|d| d.get("fs_uuid"))
                .cloned()
                .unwrap_or(Value::Null);
            let stable = if truthy(&fs_uuid) {
                let (basis, value) = uuid_identity(&fs_uuid)?;
                (uuids.get(&format!("{basis}\u{0}{value}")).copied() == Some(1))
                    .then_some((basis, value))
            } else {
                None
            };
            let (basis, value) = match stable {
                Some(bv) => bv,
                None => {
                    let low = first
                        .get(&key)
                        .copied()
                        .ok_or(Fail::Invalid("missing first mount"))?;
                    let diskseq = disk
                        .and_then(|d| d.get("diskseq"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    let token = model::token(&[
                        json!(boot),
                        json!(namespace),
                        dev.clone(),
                        json!(fs_type),
                        json!(low),
                        diskseq,
                    ])?;
                    ("session", token)
                }
            };
            let device_ids = match disk {
                Some(d) => vec![get(d, "id")?.clone()],
                None => Vec::new(),
            };
            let mut g = Map::new();
            g.insert(
                "id".into(),
                json!(model::storage_id("filesystem", basis, &value)?),
            );
            g.insert("fs_type".into(), json!(fs_type));
            g.insert("category".into(), get(row, "category")?.clone());
            g.insert("mounts".into(), json!([]));
            g.insert("read_only".into(), get(row, "read_only")?.clone());
            g.insert("device_ids".into(), Value::Array(device_ids));
            g.insert("capacity_group".into(), Value::Null);
            g.insert("capacity".into(), model::capacity_none());
            g.insert("capacity_reason".into(), json!("read_failed"));
            groups.insert(key.clone(), g);
        }
        let fs = groups.get_mut(&key).ok_or(Fail::Invalid("missing group"))?;
        let mounts = fs
            .get_mut("mounts")
            .and_then(Value::as_array_mut)
            .ok_or(Fail::Invalid("mounts"))?;
        if mounts.len() >= model::MOUNTS_MAX {
            problem = json!("truncated");
            continue;
        }
        mounts.push(json!(path));
        let alias_count = mounts.len();
        if fs.get("read_only") != Some(get(row, "read_only")?) {
            fs.insert("read_only".into(), Value::Null);
        }
        let same = result.is_some() && row.get("mount_id") == Some(&res_get("mount_id"));
        let (cap, reason) = if same {
            let r = result.as_ref().unwrap_or(&Value::Null);
            (get(r, "capacity")?.clone(), get(r, "reason")?.clone())
        } else {
            (
                model::capacity_none(),
                json!(failure.filter(|f| !f.is_empty()).unwrap_or("read_failed")),
            )
        };
        // Free space can change between aliases. Keep the first successful sample, not a sum or an average.
        if !fs.get("capacity_reason").is_none_or(Value::is_null)
            && (reason.is_null() || alias_count == 1)
        {
            fs.insert("capacity".into(), cap);
            fs.insert("capacity_reason".into(), reason);
        }
    }
    let mut devices = Vec::new();
    for d in &disks {
        let mut m = Map::new();
        for k in ["id", "name", "kind", "size_bytes"] {
            m.insert(k.into(), get(d, k)?.clone());
        }
        devices.push(Value::Object(m));
    }
    sort_by_id(&mut devices)?;
    let mut filesystems: Vec<Value> = groups.into_values().map(Value::Object).collect();
    sort_by_id(&mut filesystems)?;
    for fs in &mut filesystems {
        if let Some(Value::Array(m)) = fs.get_mut("mounts") {
            m.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        }
    }
    let mut rec = common::envelope(machine_id, now, None);
    if let Some(m) = rec.as_object_mut() {
        m.insert("devices".into(), Value::Array(devices));
        m.insert("filesystems".into(), Value::Array(filesystems));
        if truthy(&problem) {
            m.insert("state".into(), json!("PARTIAL"));
            m.insert("reason".into(), problem);
        }
    }
    if !model::valid(&rec) {
        return Err(Fail::Invalid("invalid storage observation"));
    }
    Ok(rec)
}

/// `sorted(rows, key=lambda r: r["id"])`; `Err` for an id that is not a string (Python: `TypeError`, or the final
/// validation fails).
pub(crate) fn sort_by_id(rows: &mut [Value]) -> Res<()> {
    if rows
        .iter()
        .any(|r| r.get("id").and_then(Value::as_str).is_none())
        && rows.len() > 1
    {
        return Err(Fail::Invalid("unorderable ids"));
    }
    rows.sort_by(|a, b| {
        a.get("id")
            .and_then(Value::as_str)
            .cmp(&b.get("id").and_then(Value::as_str))
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_escapes_flags_and_sources_are_not_exposed() {
        let text = "10 1 8:1 / / rw,relatime - ext4 /dev/test rw\n\
                    11 10 8:1 /sub /data\\040disk ro - ext4 /dev/test rw\n\
                    12 10 0:2 / /remote rw - nfs4 PRIVATE_SOURCE rw,password=PRIVATE_OPTION\n\
                    13 10 8:1 /sub /literal\\134040 rw - ext4 /dev/test ro\n";
        let parsed = parse_mountinfo(text).unwrap();
        assert_eq!(parsed.reason, None);
        let paths: Vec<_> = parsed.mounts.iter().map(|r| r.mount.as_str()).collect();
        assert_eq!(paths, ["/", "/data disk", "/remote", "/literal\\040"]);
        assert!(parsed.mounts[1].read_only);
        assert!(parsed.mounts[3].read_only);
        assert!(!serde_json::to_string(&parsed).unwrap().contains("PRIVATE_"));
    }

    #[test]
    fn categories_are_conservative() {
        for (fs, expected) in [
            ("ext4", "local"),
            ("xfs", "local"),
            ("btrfs", "local"),
            ("zfs", "local"),
            ("overlay", "overlay"),
            ("nfs4", "network"),
            ("cifs", "network"),
            ("fuse.sshfs", "network"),
            ("tmpfs", "memory"),
            ("proc", "pseudo"),
            ("autofs", "pseudo"),
            ("fuse.unrecognized", "unknown"),
        ] {
            assert_eq!(category(fs), expected, "{fs}");
        }
    }

    #[test]
    fn bad_rows_are_partial_and_not_silently_repaired() {
        let valid = "10 1 8:1 / / rw - ext4 /dev/test rw\n";
        for bad in [
            "garbage",
            "11 1 8:1 / /bad\\012name rw - ext4 x rw",
            "11 1 8:1 / /a/../b rw - ext4 x rw",
            "11 1 8:1 / /bad\\777name rw - ext4 x rw",
            "11 1 8:1 / /a rw,ro - ext4 x rw",
            "11 11 8:1 / /a rw - ext4 x rw",
            "11 1 9999999999:0 / /a rw - ext4 x rw",
        ] {
            let got = parse_mountinfo(&format!("{valid}{bad}")).unwrap();
            assert_eq!(got.reason, Some("invalid_data"), "{bad}");
            assert_eq!(got.mounts.len(), 1, "{bad}");
        }
    }

    #[test]
    fn duplicate_mount_ids_are_all_removed() {
        let got = parse_mountinfo("10 1 8:1 / / rw - ext4 x rw\n10 1 8:2 / /data rw - xfs y rw\n")
            .unwrap();
        assert_eq!(
            got,
            Mounts {
                mounts: vec![],
                reason: Some("invalid_data")
            }
        );
    }

    #[test]
    fn parser_bounds_lines_and_bytes() {
        assert!(matches!(
            parse_mountinfo(&"x".repeat(MOUNT_BYTES + 1)),
            Err(Fail::Cut(_))
        ));
        let one_line = MountLimits {
            lines: 1,
            ..MountLimits::default()
        };
        let r = parse_mountinfo_with(
            "10 1 8:1 / / rw - ext4 x rw\n11 1 8:2 / /data rw - ext4 y rw\n",
            &one_line,
        )
        .unwrap();
        assert_eq!((r.mounts.len(), r.reason), (1, Some("truncated")));
        let short = MountLimits {
            line_bytes: 20,
            ..MountLimits::default()
        };
        assert_eq!(
            parse_mountinfo_with("10 1 8:1 / / rw - ext4 x rw", &short)
                .unwrap()
                .reason,
            Some("truncated")
        );
    }

    #[test]
    fn devices_normalize_and_bound() {
        assert!(devt("8:1"));
        assert!(devt("4294967295:0"));
        assert!(!devt("4294967296:0"));
        assert!(!devt("8:"));
        assert!(!devt("8:1:2"));
        assert!(!devt("\u{663}:1"));
        assert_eq!(devt_norm("008:01"), "8:1");
        let r = parse_mountinfo("10 1 008:01 / / rw - ext4 x rw").unwrap();
        assert_eq!(r.mounts[0].dev, "8:1");
    }

    #[test]
    fn invalid_utf8_in_a_path_is_refused_but_not_in_a_source() {
        let raw = b"10 1 8:1 / / rw - ext4 /dev/\xff rw\n11 1 8:1 / /a\xff rw - ext4 x rw\n";
        let got = parse_mountinfo_raw(raw, &MountLimits::default()).unwrap();
        assert_eq!(got.mounts.len(), 1);
        assert_eq!(got.reason, Some("invalid_data"));
    }
}
