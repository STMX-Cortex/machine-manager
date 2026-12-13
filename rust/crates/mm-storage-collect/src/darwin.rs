// SPDX-License-Identifier: Apache-2.0
//! `core/mmstorage_darwin.py`: opt-in macOS storage observation. Read-only, bounded workers; no runtime writes.
//! The native calls (getfsstat MNT_NOWAIT, fstatfs, sysctl) come only from `mm-sys`.

use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::common::{self, Env};
use crate::fail::{Fail, Res};
use crate::model;

/// The default overall time limit.
pub const TOTAL_TIMEOUT: f64 = 5.0;
/// The mount-inventory worker time limit.
pub const DISCOVERY_TIMEOUT: f64 = 1.5;
/// The time limit of one diskutil call.
pub const METADATA_TIMEOUT: f64 = 0.8;
/// The time limit of one probe worker.
pub const PROBE_TIMEOUT: f64 = 0.35;
/// The most mounts from getfsstat.
pub const MOUNTS_MAX: usize = 4096;
/// The largest plist.
pub const PLIST_BYTES: usize = 2 << 20;
/// The most nodes in a metadata tree.
pub const NODES_MAX: usize = 16384;

const LOCAL: &[&str] = &[
    "apfs", "hfs", "msdos", "exfat", "ntfs", "cd9660", "udf", "zfs", "ufs",
];
const NETWORK: &[&str] = &["nfs", "smbfs", "afpfs", "webdav", "cifs"];
const PSEUDO: &[&str] = &["autofs", "devfs", "fdesc", "volfs"];

/// `category(fs_type)`.
pub fn category(fs_type: &str) -> &'static str {
    for (types, name) in [(LOCAL, "local"), (NETWORK, "network"), (PSEUDO, "pseudo")] {
        if types.contains(&fs_type) {
            return name;
        }
    }
    if fs_type == "tmpfs" || fs_type == "ramfs" {
        "memory"
    } else {
        "unknown"
    }
}

/// `_uuid(value)`: the canonical UUID text of a string of at most 64 code points, else `None`.
pub fn uuid_of(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|s| s.chars().count() <= 64)
        .and_then(model::uuid_canon)
}

/// `_disk(value)`: `disk[0-9]{1,6}(?:s[0-9]{1,6}){0,2}`, the whole string.
pub fn disk(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("disk") else {
        return false;
    };
    let mut parts = rest.split('s');
    let digits = |p: &str| (1..=6).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit());
    let first_ok = parts.next().is_some_and(digits);
    let tail: Vec<&str> = parts.collect();
    first_ok && tail.len() <= 2 && tail.iter().all(|p| digits(p))
}

/// `_disk(value)` for any JSON value.
pub fn disk_value(value: &Value) -> bool {
    value.as_str().is_some_and(disk)
}

/// `_bounded_tree(doc, depth_max)`: at most `nodes_max` nodes and `depth_max` levels, or `Cut`.
pub fn bounded_tree(doc: &Value, depth_max: usize, nodes_max: usize) -> Res<()> {
    let mut stack: Vec<(&Value, usize)> = vec![(doc, 0)];
    let mut count = 0usize;
    while let Some((value, depth)) = stack.pop() {
        count = count.saturating_add(1);
        if count > nodes_max || depth > depth_max {
            return Err(Fail::Cut("metadata tree limit"));
        }
        let next = depth.saturating_add(1);
        match value {
            Value::Object(map) => stack.extend(map.values().map(|v| (v, next))),
            Value::Array(items) => stack.extend(items.iter().map(|v| (v, next))),
            _ => {}
        }
    }
    Ok(())
}

/// `doc.get(key)` where `doc` must be a dict (Python raises `AttributeError` otherwise).
pub(crate) fn dict_get<'a>(doc: &'a Value, key: &str) -> Res<Option<&'a Value>> {
    match doc {
        Value::Object(map) => Ok(map.get(key)),
        _ => Err(Fail::Invalid("not a dict")),
    }
}

/// The bounds of the metadata parsers (tests lower them, as the Python tests patch the constants).
#[derive(Debug, Clone, Copy)]
pub struct MetaLimits {
    /// `mmstorage.RECORDS_MAX`.
    pub records: usize,
    /// `NODES_MAX`.
    pub nodes: usize,
}

impl Default for MetaLimits {
    fn default() -> Self {
        MetaLimits {
            records: model::RECORDS_MAX,
            nodes: NODES_MAX,
        }
    }
}

/// One `diskutil list` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskRow {
    /// `diskN...`.
    pub dev: String,
    /// The size, if valid.
    pub size_bytes: Option<u64>,
    /// The canonical DiskUUID.
    pub uuid: Option<String>,
    /// The canonical VolumeUUID.
    pub volume_uuid: Option<String>,
}

impl DiskRow {
    /// The Python dict.
    pub fn to_value(&self) -> Value {
        json!({"dev": self.dev, "size_bytes": self.size_bytes, "uuid": self.uuid, "volume_uuid": self.volume_uuid})
    }
}

/// The parsed disk inventory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disks {
    /// Sorted by the numbers in the device name.
    pub disks: Vec<DiskRow>,
    /// `invalid_data`, `truncated` or none.
    pub reason: Option<&'static str>,
}

impl Disks {
    /// The Python dict.
    pub fn to_value(&self) -> Value {
        json!({"disks": self.disks.iter().map(DiskRow::to_value).collect::<Vec<_>>(), "reason": self.reason})
    }
}

fn disk_key(dev: &str) -> Vec<u64> {
    dev.split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .map(|p| p.parse::<u64>().unwrap_or(u64::MAX))
        .collect()
}

/// `parse_disks(doc)`: sanitize `diskutil list -plist`; never retain names, labels, sources or mount options.
pub fn parse_disks(doc: &Value) -> Res<Disks> {
    parse_disks_with(doc, &MetaLimits::default())
}

/// `parse_disks` with explicit bounds.
pub fn parse_disks_with(doc: &Value, limits: &MetaLimits) -> Res<Disks> {
    bounded_tree(doc, 12, limits.nodes)?;
    let Some(Value::Array(roots)) = dict_get(doc, "AllDisksAndPartitions")? else {
        return Err(Fail::Invalid("missing disk inventory"));
    };
    let mut pending: Vec<&Value> = roots.iter().collect();
    let mut found: IndexMap<String, DiskRow> = IndexMap::new();
    let mut duplicates: Vec<String> = Vec::new();
    let mut reason: Option<&'static str> = None;
    while let Some(row) = pending.pop() {
        let Value::Object(map) = row else {
            reason = reason.or(Some("invalid_data"));
            continue;
        };
        let Some(dev) = map
            .get("DeviceIdentifier")
            .and_then(Value::as_str)
            .filter(|d| disk(d))
        else {
            reason = reason.or(Some("invalid_data"));
            continue;
        };
        if found.contains_key(dev) && !duplicates.iter().any(|d| d == dev) {
            duplicates.push(dev.to_string());
        }
        let size = map.get("Size").unwrap_or(&Value::Null);
        let size_bytes = if model::bytes_ok(size) {
            size.as_u64()
        } else {
            reason = reason.or(Some("invalid_data"));
            None
        };
        let entry = DiskRow {
            dev: dev.to_string(),
            size_bytes,
            uuid: map.get("DiskUUID").and_then(uuid_of),
            volume_uuid: map.get("VolumeUUID").and_then(uuid_of),
        };
        found.insert(dev.to_string(), entry); // an update keeps the first position, as a Python dict does
        for key in ["Partitions", "APFSVolumes"] {
            match map.get(key) {
                None => {}
                Some(Value::Array(children)) => pending.extend(children.iter()),
                Some(_) => reason = reason.or(Some("invalid_data")),
            }
        }
    }
    for dev in &duplicates {
        found.shift_remove(dev);
        reason = reason.or(Some("invalid_data"));
    }
    let mut values: Vec<DiskRow> = found.into_values().collect();
    values.sort_by_key(|r| disk_key(&r.dev)); // stable, as Python's sorted
    if values.len() > limits.records {
        reason = Some("truncated");
    }
    values.truncate(limits.records);
    Ok(Disks {
        disks: values,
        reason,
    })
}

/// One APFS volume of `diskutil apfs list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApfsVolume {
    /// The canonical APFSVolumeUUID.
    pub volume_uuid: Option<String>,
    /// The container reference (`diskN`).
    pub container: String,
    /// The canonical APFSContainerUUID.
    pub container_uuid: Option<String>,
}

/// The proven APFS container membership.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Apfs {
    /// Volume device -> membership, in the order found.
    pub volumes: IndexMap<String, ApfsVolume>,
    /// `truncated` or none.
    pub reason: Option<&'static str>,
}

impl Apfs {
    /// The Python dict.
    pub fn to_value(&self) -> Value {
        let mut vols = Map::new();
        for (dev, v) in &self.volumes {
            vols.insert(
                dev.clone(),
                json!({"volume_uuid": v.volume_uuid, "container": v.container, "container_uuid": v.container_uuid}),
            );
        }
        json!({"volumes": vols, "reason": self.reason})
    }
}

/// `parse_apfs(doc)`: proven APFS container membership only; no aggregate capacity and no guessed topology.
pub fn parse_apfs(doc: &Value) -> Res<Apfs> {
    parse_apfs_with(doc, &MetaLimits::default())
}

/// `parse_apfs` with explicit bounds.
pub fn parse_apfs_with(doc: &Value, limits: &MetaLimits) -> Res<Apfs> {
    bounded_tree(doc, 12, limits.nodes)?;
    let Some(Value::Array(containers)) = dict_get(doc, "Containers")? else {
        return Err(Fail::Invalid("missing APFS inventory"));
    };
    let mut out: IndexMap<String, ApfsVolume> = IndexMap::new();
    let mut refs: HashSet<String> = HashSet::new();
    let mut reason: Option<&'static str> = None;
    if containers.len() > limits.records {
        reason = Some("truncated");
    }
    for container in containers.iter().take(limits.records) {
        let reference = dict_get(container, "ContainerReference")?.and_then(Value::as_str);
        let Some(reference) = reference.filter(|r| disk(r) && !refs.contains(*r)) else {
            return Err(Fail::Invalid("ambiguous APFS container"));
        };
        refs.insert(reference.to_string());
        let cuuid = dict_get(container, "APFSContainerUUID")?.and_then(uuid_of);
        let Some(Value::Array(volumes)) = dict_get(container, "Volumes")? else {
            return Err(Fail::Invalid("invalid APFS volumes"));
        };
        for volume in volumes {
            let dev = dict_get(volume, "DeviceIdentifier")?.and_then(Value::as_str);
            let Some(dev) = dev.filter(|d| disk(d) && !out.contains_key(*d)) else {
                return Err(Fail::Invalid("ambiguous APFS volume"));
            };
            if out.len() >= limits.records {
                reason = Some("truncated");
                break;
            }
            out.insert(
                dev.to_string(),
                ApfsVolume {
                    volume_uuid: dict_get(volume, "APFSVolumeUUID")?.and_then(uuid_of),
                    container: reference.to_string(),
                    container_uuid: cuuid.clone(),
                },
            );
        }
    }
    Ok(Apfs {
        volumes: out,
        reason,
    })
}

// ---------------------------------------------------------------- mount metadata (worker side)

/// `_safe(value, path, limit)`: valid text (or path) that masking leaves unchanged.
pub fn safe(value: &str, path: bool, limit: usize) -> bool {
    (if path {
        model::path(value)
    } else {
        model::text(value, limit)
    }) && common::unmasked(value)
}

fn safe_value(value: &Value, path: bool, limit: usize) -> bool {
    value.as_str().is_some_and(|s| safe(s, path, limit))
}

/// `_plist(raw, depth_max)`.
pub fn plist(raw: &[u8], depth_max: usize) -> Res<Value> {
    crate::plist::parse_plist_with(raw, depth_max, PLIST_BYTES, NODES_MAX)
}

/// `_mount(st)`: the sanitized row of one `statfs`; never the source path or mount options.
pub fn mount_row(st: &mm_sys::StatFs) -> Res<Value> {
    let path = mm_base::py::decode_surrogateescape(&st.mount);
    if !st.fstype.is_ascii() {
        return Err(Fail::Invalid("invalid mount metadata")); // UnicodeDecodeError
    }
    let fs_type: String = st.fstype.iter().map(|&b| char::from(b)).collect();
    if st.mount.len() >= 1024
        || st.fstype.len() >= 16
        || !safe(&path, true, model::TEXT_MAX)
        || !safe(&fs_type, false, 64)
    {
        return Err(Fail::Invalid("invalid mount metadata"));
    }
    let source = mm_base::py::decode_surrogateescape(&st.source);
    let dev = source.strip_prefix("/dev/").filter(|d| disk(d));
    Ok(
        json!({"mount": path, "fs_type": fs_type, "fsid": st.fsid, "dev": dev, "category": category(&fs_type),
              "read_only": st.flags & mm_sys::MNT_RDONLY != 0}),
    )
}

/// `mounts()`: MNT_NOWAIT copies cached mount metadata; it does not refresh unreachable mount capacity.
pub fn mounts() -> Res<Value> {
    let rows = mm_sys::getfsstat_nowait(MOUNTS_MAX.saturating_add(1))?;
    let mut reason = (rows.len() > MOUNTS_MAX).then_some("truncated");
    let mut result = Vec::new();
    for st in rows.iter().take(MOUNTS_MAX) {
        match mount_row(st) {
            Ok(row) => result.push(row),
            Err(_) => reason = reason.or(Some("invalid_data")),
        }
    }
    if !result
        .iter()
        .any(|r| r.get("mount").and_then(Value::as_str) == Some("/"))
    {
        return Err(Fail::Invalid("root identity missing"));
    }
    let raw = mm_sys::boot_session_uuid()?;
    if !raw.is_ascii() {
        return Err(Fail::Invalid("invalid boot identity"));
    }
    let text: String = raw.iter().map(|&b| char::from(b)).collect();
    let boot = uuid_of(&json!(text)).ok_or(Fail::Invalid("invalid boot identity"))?;
    Ok(json!({"boot": boot, "mounts": result, "reason": reason}))
}

/// The system calls of `probe`, so that tests can replace them (the Python tests patch `_native`, `os.open` and
/// `os.close`).
pub trait ProbeOs {
    /// `os.open(path, O_EVTONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK)`: a descriptor number.
    fn open_evtonly(&mut self, path: &str) -> Res<i32>;
    /// `os.close(fd)`.
    fn close(&mut self, fd: i32);
    /// `fstatfs64(fd)`.
    fn fstatfs(&mut self, fd: i32) -> Res<mm_sys::StatFs>;
}

/// The real system calls (macOS only; elsewhere `open_evtonly` fails with ENOSYS).
#[derive(Debug, Default)]
pub struct HostProbe {
    fds: std::collections::HashMap<i32, std::os::fd::OwnedFd>,
}

impl ProbeOs for HostProbe {
    fn open_evtonly(&mut self, path: &str) -> Res<i32> {
        #[cfg(target_os = "macos")]
        {
            use rustix::fs::{Mode, OFlags};
            use std::os::fd::AsRawFd;
            let evtonly = OFlags::from_bits_retain(u32::try_from(mm_sys::O_EVTONLY).unwrap_or(0));
            let fd = rustix::fs::open(
                path,
                evtonly | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
                Mode::empty(),
            )?;
            let n = fd.as_raw_fd();
            self.fds.insert(n, fd);
            Ok(n)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (path, &self.fds);
            Err(Fail::from(rustix::io::Errno::NOSYS))
        }
    }

    fn close(&mut self, fd: i32) {
        self.fds.remove(&fd);
    }

    fn fstatfs(&mut self, fd: i32) -> Res<mm_sys::StatFs> {
        use std::os::fd::AsFd;
        let owned = self
            .fds
            .get(&fd)
            .ok_or(Fail::from(rustix::io::Errno::BADF))?;
        Ok(mm_sys::fstatfs(owned.as_fd())?)
    }
}

fn row_key(row: &Value) -> Res<(Value, Value, Value)> {
    Ok((
        common::get(row, "fsid")?.clone(),
        common::get(row, "fs_type")?.clone(),
        common::get(row, "dev")?.clone(),
    ))
}

fn no_row() -> Value {
    json!({"row": null, "capacity": model::capacity_none(), "reason": "read_failed"})
}

/// `probe(path, candidates)`: pin a metadata-only descriptor; verify fsid/type/source/mount before and after
/// sampling. `Err` for a zero block size or inconsistent counts (Python raises `ValueError`).
pub fn probe(os: &mut dyn ProbeOs, path: &str, candidates: &[Value]) -> Res<Value> {
    let fd = os.open_evtonly(path)?;
    let out = probe_fd(os, path, candidates, fd);
    os.close(fd);
    out
}

fn probe_fd(os: &mut dyn ProbeOs, path: &str, candidates: &[Value], fd: i32) -> Res<Value> {
    let st = os.fstatfs(fd)?;
    let row = mount_row(&st)?;
    let key = row_key(&row)?;
    let mut known = false;
    for c in candidates {
        if row_key(c)? == key {
            known = true;
            break;
        }
    }
    if row.get("mount").and_then(Value::as_str) != Some(path) || !known {
        return Ok(no_row());
    }
    if st.bsize == 0 {
        return Err(Fail::Invalid("invalid block size"));
    }
    let wide = |n: u64| u128::from(n).checked_mul(u128::from(st.bsize));
    let cap = model::capacity_wide(wide(st.blocks), wide(st.bfree), wide(st.bavail))?;
    let check = os.open_evtonly(path)?;
    let after = os.fstatfs(check).and_then(|st| mount_row(&st));
    os.close(check);
    if after? != row {
        return Ok(no_row());
    }
    Ok(json!({"row": row, "capacity": cap, "reason": null}))
}

fn worker_probe(arg: &str) -> Res<Value> {
    let args = common::strict_text(arg)?;
    let path = common::get(&args, "path")?;
    let path_s = path
        .as_str()
        .ok_or(Fail::Invalid("invalid storage mounts"))?;
    model::select_mounts("local", &[path_s], &[], &[])?;
    let candidates = common::get(&args, "candidates")?
        .as_array()
        .ok_or(Fail::Invalid("invalid probe candidates"))?;
    if candidates.len() > MOUNTS_MAX {
        return Err(Fail::Invalid("invalid probe candidates"));
    }
    probe(&mut HostProbe::default(), path_s, candidates)
}

/// The worker process (`python -I mmstorage_darwin.py --mounts | --probe JSON`): the exit code and the one output
/// line. Bad arguments exit 2 with no output; a failure is `{"error": reason}` with exit 0.
pub fn worker_main(args: &[String]) -> (i32, Option<String>) {
    let value = match args {
        [mode] if mode == "--mounts" => mounts(),
        [mode, arg] if mode == "--probe" => worker_probe(arg),
        _ => return (2, None),
    };
    let value = value.unwrap_or_else(|e| json!({"error": e.reason()}));
    (0, Some(common::worker_line(&value)))
}

// ---------------------------------------------------------------- the collector (parent side)

/// The fixed diskutil argv of a metadata mode, or `None` (`--info` takes only a safe device identifier).
pub fn diskutil_argv(mode: &str, payload: Option<&Value>) -> Option<Vec<String>> {
    let tail: Vec<&str> = match mode {
        "--disks" => vec!["list", "-plist"],
        "--apfs" => vec!["apfs", "list", "-plist"],
        "--info" => vec![
            "info",
            "-plist",
            payload.and_then(Value::as_str).filter(|d| disk(d))?,
        ],
        _ => return None,
    };
    let mut argv = vec!["/usr/sbin/diskutil".to_string()];
    argv.extend(tail.into_iter().map(str::to_string));
    Some(argv)
}

/// `Ok(Err(reason))` for a worker's `{"error": reason}` document.
fn decode_doc(mode: &str, payload: Option<&Value>, raw: &[u8]) -> Res<Result<Value, &'static str>> {
    let worker = mode == "--mounts" || mode == "--probe";
    let doc = if worker {
        common::strict_json(raw)?
    } else {
        plist(raw, 12)?
    };
    if let Some(e) = common::worker_error(&doc) {
        return Ok(Err(e));
    }
    Ok(Ok(match mode {
        "--disks" => parse_disks(&doc)?.to_value(),
        "--apfs" => parse_apfs(&doc)?.to_value(),
        "--info" => {
            // Only safe device identifiers enter this fixed argv; no path, shell or user label.
            let dev = payload.and_then(Value::as_str).filter(|d| disk(d));
            if dev.is_none() || dict_get(&doc, "DeviceIdentifier")?.and_then(Value::as_str) != dev {
                return Err(Fail::Invalid("device info mismatch"));
            }
            let field = |k: &str| doc.get(k).and_then(uuid_of);
            let container = doc
                .get("APFSContainerReference")
                .cloned()
                .unwrap_or(Value::Null);
            if !container.is_null() && !disk_value(&container) {
                return Err(Fail::Invalid("invalid container reference"));
            }
            json!({"volume_uuid": field("VolumeUUID"), "snapshot_uuid": field("APFSSnapshotUUID"),
                   "container": container, "snapshot": doc.get("APFSSnapshot") == Some(&Value::Bool(true))})
        }
        _ => doc,
    }))
}

/// `_work`'s reading of one finished run (worker or diskutil): `(doc, None)` or `(None, reason)`.
pub fn interpret(
    mode: &str,
    payload: Option<&Value>,
    run: &crate::run::Bounded,
) -> (Option<Value>, Option<&'static str>) {
    if let Some(reason) = run.reason() {
        return (None, Some(reason));
    }
    if run.rc != Some(0) {
        return (None, Some("read_failed"));
    }
    match decode_doc(mode, payload, &run.out) {
        Ok(Ok(doc)) => (Some(doc), None),
        Ok(Err(e)) => (None, Some(e)),
        Err(e) => (None, Some(e.reason())),
    }
}

/// The real host: `sys.platform`, the clocks, workers from `worker`, and the fixed diskutil commands.
#[derive(Debug, Clone)]
pub struct HostEnv {
    /// The worker argv prefix (`common::worker_argv("darwin")` in the mm binary).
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
        let run = if mode == "--mounts" || mode == "--probe" {
            common::run_worker(&self.worker, mode, payload, timeout, PLIST_BYTES)
        } else {
            match diskutil_argv(mode, payload) {
                Some(argv) => crate::run::run_bounded(&argv, timeout, PLIST_BYTES),
                None => return (None, Some("invalid_data")),
            }
        };
        interpret(mode, payload, &run)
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
        worker: common::worker_argv("darwin")?,
    };
    collect_with(&mut env, machine_id, include, exclude, timeout_s)
}

/// The record bounds of `_assemble` (`model.RECORDS_MAX` and `model.MOUNTS_MAX`; the Python tests patch them).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupLimits {
    /// Filesystem records at most.
    pub records: usize,
    /// Mount paths per filesystem at most.
    pub mounts: usize,
}

impl Default for GroupLimits {
    fn default() -> Self {
        GroupLimits {
            records: model::RECORDS_MAX,
            mounts: model::MOUNTS_MAX,
        }
    }
}

/// `collect(...)` with a replaceable host. `Err` only for invalid arguments.
pub fn collect_with(
    env: &mut dyn Env,
    machine_id: &str,
    include: &[String],
    exclude: &[String],
    timeout_s: f64,
) -> Res<Value> {
    collect_limited(
        env,
        machine_id,
        include,
        exclude,
        timeout_s,
        GroupLimits::default(),
    )
}

/// `collect_with` with other record bounds.
pub fn collect_limited(
    env: &mut dyn Env,
    machine_id: &str,
    include: &[String],
    exclude: &[String],
    timeout_s: f64,
    limits: GroupLimits,
) -> Res<Value> {
    model::select_mounts("local", &[], include, exclude)?;
    if !safe(machine_id, false, 120) || !(0.05..=30.0).contains(&timeout_s) {
        return Err(Fail::Invalid("invalid storage collection arguments"));
    }
    let now = env.time();
    let deadline = env.monotonic() + timeout_s;
    if env.platform() != "darwin" {
        return Ok(common::envelope(machine_id, now, Some("unsupported")));
    }
    let (data, error) = env.work("--mounts", None, DISCOVERY_TIMEOUT.min(timeout_s));
    let data = match (data, error) {
        (_, Some(e)) => return Ok(common::envelope(machine_id, now, Some(e))),
        (Some(d), None) => d,
        (None, None) => return Ok(common::envelope(machine_id, now, Some("invalid_data"))),
    };
    let nonce = session_nonce();
    Ok(assemble(
        env, machine_id, now, &data, include, exclude, deadline, &nonce, limits,
    )
    .unwrap_or_else(|_| common::envelope(machine_id, now, Some("invalid_data"))))
}

/// `str(uuid.uuid4())`: fallback IDs cannot mistake a recycled diskN/fsid for persistent hardware.
fn session_nonce() -> String {
    let mut b = [0u8; 16];
    if getrandom::fill(&mut b).is_err() {
        let t = common::wall_time().to_bits().to_le_bytes();
        for (i, x) in t.iter().enumerate() {
            if let Some(slot) = b.get_mut(i) {
                *slot = *x;
            }
        }
    }
    if let Some(v) = b.get_mut(6) {
        *v = (*v & 0x0f) | 0x40;
    }
    if let Some(v) = b.get_mut(8) {
        *v = (*v & 0x3f) | 0x80;
    }
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        h.get(0..8).unwrap_or(""),
        h.get(8..12).unwrap_or(""),
        h.get(12..16).unwrap_or(""),
        h.get(16..20).unwrap_or(""),
        h.get(20..32).unwrap_or("")
    )
}

fn snapshot_dev(dev: &str) -> bool {
    // re.fullmatch(r"disk[0-9]+s[0-9]+s[0-9]+", dev)
    let Some(rest) = dev.strip_prefix("disk") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('s').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn row_ok(row: &Value) -> Res<bool> {
    use common::get;
    if !safe_value(get(row, "mount")?, true, model::TEXT_MAX)
        || !safe_value(get(row, "fs_type")?, false, 64)
    {
        return Ok(false);
    }
    let fsid = get(row, "fsid")?;
    let fsid_ok = fsid.as_array().is_some_and(|f| {
        f.len() == 2
            && f.iter().all(|n| {
                model::int_of(n).is_some_and(|n| (-(1i128 << 31)..(1i128 << 31)).contains(&n))
            })
    });
    if !fsid_ok {
        return Ok(false);
    }
    let dev = get(row, "dev")?;
    if !(dev.is_null() || disk_value(dev)) {
        return Ok(false);
    }
    let fs_type = get(row, "fs_type")?.as_str().unwrap_or("");
    if get(row, "category")?.as_str() != Some(category(fs_type)) {
        return Ok(false);
    }
    Ok(get(row, "read_only")?.is_boolean())
}

fn selected(row: &Value, path: &str, include: &[String], exclude: &[String]) -> Res<bool> {
    let category = common::get(row, "category")?
        .as_str()
        .ok_or(Fail::Invalid("invalid storage mounts"))?;
    Ok(!model::select_mounts(category, &[path], include, exclude)?.is_empty())
}

fn token_of(values: &[Value]) -> String {
    mm_base::pyjson::dumps(
        &Value::Array(values.to_vec()),
        &mm_base::pyjson::DumpOpts::compact(),
    )
}

/// `_assemble(...)` for macOS.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn assemble(
    env: &mut dyn Env,
    machine_id: &str,
    now: f64,
    data: &Value,
    include: &[String],
    exclude: &[String],
    deadline: f64,
    nonce: &str,
    limits: GroupLimits,
) -> Res<Value> {
    use common::{get, or_value};
    use mm_base::py::truthy;
    let rows = get(data, "mounts")?
        .as_array()
        .ok_or(Fail::Invalid("invalid mount inventory"))?;
    let boot = get(data, "boot")?;
    if rows.len() > MOUNTS_MAX || uuid_of(boot).as_ref().map(|u| json!(u)).as_ref() != Some(boot) {
        return Err(Fail::Invalid("invalid mount inventory"));
    }
    let boot = boot.as_str().unwrap_or("");
    let mut problem = get(data, "reason")?.clone();
    let mut bypath: IndexMap<String, Vec<&Value>> = IndexMap::new();
    for row in rows {
        if !row_ok(row)? {
            problem = or_value(problem, || json!("invalid_data"));
            continue;
        }
        let mount = get(row, "mount")?.as_str().unwrap_or("").to_string();
        bypath.entry(mount).or_default().push(row);
    }
    // A JSON null document is Python's None.
    let work = |env: &mut dyn Env, mode: &str, payload: Option<&Value>, limit: f64| {
        let remaining = deadline - env.monotonic();
        let (doc, failure) = if remaining <= 0.0 {
            (None, Some("timeout"))
        } else {
            env.work(mode, payload, limit.min(remaining))
        };
        (doc.filter(|d| !d.is_null()), failure)
    };
    let (disks_doc, failure) = work(env, "--disks", None, METADATA_TIMEOUT);
    let disks_doc = disks_doc.filter(truthy);
    problem = or_value(problem, || match failure {
        Some(f) => json!(f),
        None => disks_doc
            .as_ref()
            .and_then(|d| d.get("reason"))
            .cloned()
            .unwrap_or(Value::Null),
    });
    let empty_list = json!([]);
    let disks = disks_doc
        .as_ref()
        .and_then(|d| d.get("disks"))
        .unwrap_or(&empty_list)
        .as_array()
        .ok_or(Fail::Invalid("disks"))?
        .clone();
    let mut any_apfs = false;
    for r in rows {
        if get(r, "fs_type")? == "apfs" {
            any_apfs = true;
            break;
        }
    }
    let (apfs_doc, failure) = if any_apfs {
        work(env, "--apfs", None, METADATA_TIMEOUT)
    } else {
        (Some(json!({"volumes": {}, "reason": null})), None)
    };
    let apfs_doc = apfs_doc.filter(truthy);
    problem = or_value(problem, || match failure {
        Some(f) => json!(f),
        None => apfs_doc
            .as_ref()
            .and_then(|d| d.get("reason"))
            .cloned()
            .unwrap_or(Value::Null),
    });
    let empty_map = json!({});
    let volumes = apfs_doc
        .as_ref()
        .and_then(|d| d.get("volumes"))
        .unwrap_or(&empty_map)
        .as_object()
        .ok_or(Fail::Invalid("volumes"))?
        .clone();
    let session = |kind: &str, values: &[Value]| -> Res<String> {
        let mut all = vec![json!(boot), json!("darwin-global"), json!(nonce)];
        all.extend_from_slice(values);
        model::storage_id(kind, "session", &token_of(&all))
    };
    let mut duuid_keys = Vec::new();
    for d in &disks {
        let u = get(d, "uuid")?;
        if truthy(u) {
            duuid_keys.push(common::hash_key(u));
        }
    }
    let duuids = common::counter(duuid_keys);
    let mut device_map: HashMap<String, String> = HashMap::new();
    let mut devices = Vec::new();
    for d in &disks {
        let dev = get(d, "dev")?;
        let dev_s = dev.as_str().ok_or(Fail::Invalid("dev"))?;
        let u = get(d, "uuid")?;
        let ident = if truthy(u) && duuids.get(&common::hash_key(u)).copied() == Some(1) {
            model::storage_id("device", "uuid", u.as_str().ok_or(Fail::Invalid("uuid"))?)?
        } else {
            session("device", std::slice::from_ref(dev))?
        };
        device_map.insert(dev_s.to_string(), ident.clone());
        devices.push(json!({"id": ident, "name": format!("/dev/{dev_s}"), "kind": "unknown", "size_bytes": get(d, "size_bytes")?}));
    }
    // Count UUID ownership by distinct native objects, not mounted aliases. Clones stay distinct.
    let mut fsuuids: IndexMap<String, Value> = IndexMap::new();
    for d in &disks {
        let v = get(d, "volume_uuid")?;
        if truthy(v) {
            fsuuids.insert(
                get(d, "dev")?
                    .as_str()
                    .ok_or(Fail::Invalid("dev"))?
                    .to_string(),
                v.clone(),
            );
        }
    }
    for (dev, v) in &volumes {
        let vu = get(v, "volume_uuid")?;
        if truthy(vu) {
            fsuuids.insert(dev.clone(), vu.clone());
        }
    }
    let mut cuuids: HashMap<String, std::collections::HashSet<String>> = HashMap::new();
    for v in volumes.values() {
        let c = get(v, "container_uuid")?;
        if truthy(c) {
            cuuids
                .entry(common::hash_key(c))
                .or_default()
                .insert(common::hash_key(get(v, "container")?));
        }
    }
    let mut info: HashMap<String, Value> = HashMap::new();
    // `_automount_tree(rows)` reads every row; `mount` only of autofs rows.
    let mut pairs = Vec::new();
    for r in rows {
        if get(r, "fs_type")? == "autofs" {
            pairs.push((
                "autofs",
                get(r, "mount")?
                    .as_str()
                    .ok_or(Fail::Invalid("autofs mount"))?,
            ));
        }
    }
    let automounts = common::automount_tree(pairs);
    let mut wanted: Vec<String> = Vec::new();
    for (p, values) in &bypath {
        for r in values {
            if selected(r, p, include, exclude)? {
                wanted.push(p.clone());
                break;
            }
        }
    }
    wanted.sort_by(|a, b| (a.as_str() != "/", a).cmp(&(b.as_str() != "/", b)));
    let mut samples: Vec<(String, Value, Option<Value>, Option<&'static str>)> = Vec::new();
    for path in &wanted {
        let candidates: Vec<Value> = bypath
            .get(path)
            .map(|v| v.iter().map(|r| (*r).clone()).collect())
            .unwrap_or_default();
        let (result, failure) = if common::under_automount(&automounts, path) {
            (None, Some("unsupported"))
        } else {
            let payload = json!({"path": path, "candidates": candidates});
            work(env, "--probe", Some(&payload), PROBE_TIMEOUT)
        };
        let row: Value;
        if let Some(res) = &result {
            row = dict_get(res, "row")?.cloned().unwrap_or(Value::Null);
            if !candidates.contains(&row) {
                problem = or_value(problem, || json!("read_failed"));
                continue;
            }
        } else if let [only] = candidates.as_slice() {
            row = only.clone();
            problem = or_value(problem, || json!(failure.unwrap_or("read_failed")));
        } else {
            problem = or_value(problem, || json!(failure.unwrap_or("read_failed")));
            continue;
        }
        if !selected(&row, path, include, exclude)? {
            continue;
        }
        samples.push((path.clone(), row, result, failure));
    }
    // Probe capacity first: optional diskutil info cannot starve the root capacity sample.
    for (path, row, _, _) in &samples {
        let dev = get(row, "dev")?;
        let Some(dev_s) = dev.as_str().filter(|d| !d.is_empty()) else {
            continue;
        };
        let apfs_outside = get(row, "fs_type")? == "apfs" && !volumes.contains_key(dev_s);
        if !info.contains_key(dev_s)
            && (!fsuuids.contains_key(dev_s) || apfs_outside)
            && !common::under_automount(&automounts, path)
        {
            let (value, failure) = work(env, "--info", Some(dev), PROBE_TIMEOUT);
            info.insert(
                dev_s.to_string(),
                value.clone().filter(truthy).unwrap_or_else(|| json!({})),
            );
            if let Some(f) = failure {
                problem = or_value(problem, || json!(f));
            } else {
                let vu = get(value.as_ref().unwrap_or(&Value::Null), "volume_uuid")?;
                if truthy(vu) {
                    fsuuids.insert(dev_s.to_string(), vu.clone());
                }
            }
        }
    }
    let info_get = |dev: &str, key: &str| info.get(dev).and_then(|v| v.get(key)).cloned();
    let mut count_keys = Vec::new();
    for (dev, value) in &fsuuids {
        let snap = info_get(dev, "snapshot").is_some_and(|s| truthy(&s));
        if !snapshot_dev(dev) && !snap {
            count_keys.push(common::hash_key(value));
        }
    }
    let counts = common::counter(count_keys);
    let mut groups: IndexMap<String, (Vec<Value>, Map<String, Value>)> = IndexMap::new();
    for (path, row, result, failure) in &samples {
        let key_values = vec![
            get(row, "fsid")?.clone(),
            get(row, "fs_type")?.clone(),
            get(row, "dev")?.clone(),
        ];
        let key = common::hash_key(&Value::Array(key_values.clone()));
        if !groups.contains_key(&key) {
            if groups.len() >= limits.records {
                problem = json!("truncated");
                continue;
            }
            let dev = get(row, "dev")?;
            let dev_s = dev.as_str().unwrap_or("");
            let extra = |k: &str| {
                if dev.is_string() {
                    info_get(dev_s, k)
                } else {
                    None
                }
            };
            let snapshot = (truthy(dev) && snapshot_dev(dev_s))
                || extra("snapshot").is_some_and(|s| truthy(&s));
            let fsuuid = if snapshot {
                extra("snapshot_uuid").unwrap_or(Value::Null)
            } else {
                fsuuids
                    .get(dev_s)
                    .filter(|_| dev.is_string())
                    .cloned()
                    .unwrap_or(Value::Null)
            };
            let stable = truthy(&fsuuid)
                && (snapshot || counts.get(&common::hash_key(&fsuuid)).copied() == Some(1));
            let ident = if stable {
                model::storage_id(
                    "filesystem",
                    "uuid",
                    fsuuid.as_str().ok_or(Fail::Invalid("uuid"))?,
                )?
            } else {
                session("filesystem", &key_values)?
            };
            let mut volume = if dev.is_string() {
                volumes.get(dev_s).cloned()
            } else {
                None
            };
            if volume.is_none()
                && let Some(container) = extra("container").filter(truthy)
            {
                let mut found = None;
                for v in volumes.values() {
                    if get(v, "container")? == &container {
                        found = Some(v.clone());
                        break;
                    }
                }
                volume = found;
            }
            let mut group = Value::Null;
            if let Some(v) = volume.filter(truthy) {
                let cuuid = get(&v, "container_uuid")?;
                let owners = cuuids
                    .get(&common::hash_key(cuuid))
                    .map_or(0, std::collections::HashSet::len);
                group = json!(match cuuid.as_str() {
                    Some(c) if truthy(cuuid) && owners == 1 =>
                        model::storage_id("capacity", "uuid", c)?,
                    _ => session("capacity", &[get(&v, "container")?.clone()])?,
                });
            }
            let device_ids = match device_map.get(dev_s).filter(|_| dev.is_string()) {
                Some(id) => vec![json!(id)],
                None => Vec::new(),
            };
            let mut g = Map::new();
            g.insert("id".into(), json!(ident));
            g.insert("fs_type".into(), get(row, "fs_type")?.clone());
            g.insert("category".into(), get(row, "category")?.clone());
            g.insert("mounts".into(), json!([]));
            g.insert("read_only".into(), get(row, "read_only")?.clone());
            g.insert("device_ids".into(), Value::Array(device_ids));
            g.insert("capacity_group".into(), group);
            g.insert("capacity".into(), model::capacity_none());
            g.insert("capacity_reason".into(), json!("read_failed"));
            groups.insert(key.clone(), (key_values, g));
        }
        let (_, fs) = groups.get_mut(&key).ok_or(Fail::Invalid("missing group"))?;
        let mounts = fs
            .get_mut("mounts")
            .and_then(Value::as_array_mut)
            .ok_or(Fail::Invalid("mounts"))?;
        if mounts.len() >= limits.mounts {
            problem = json!("truncated");
            continue;
        }
        mounts.push(json!(path));
        let alias_count = mounts.len();
        if fs.get("read_only") != Some(get(row, "read_only")?) {
            fs.insert("read_only".into(), Value::Null);
        }
        let (cap, reason) = match result.as_ref().filter(|r| truthy(r)) {
            Some(r) => (get(r, "capacity")?.clone(), get(r, "reason")?.clone()),
            None => (
                model::capacity_none(),
                failure.map_or(Value::Null, Value::from),
            ),
        };
        if !fs.get("capacity_reason").is_none_or(Value::is_null)
            && (reason.is_null() || alias_count == 1)
        {
            fs.insert("capacity".into(), cap);
            fs.insert("capacity_reason".into(), reason);
        }
    }
    let identities = common::counter(
        groups
            .values()
            .filter_map(|(_, g)| g.get("id").and_then(Value::as_str).map(str::to_string)),
    );
    for (key_values, fs) in groups.values_mut() {
        let id = fs
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if identities.get(&id).copied().unwrap_or(0) > 1 {
            fs.insert("id".into(), json!(session("filesystem", key_values)?));
            problem = or_value(problem, || json!("invalid_data"));
        }
    }
    crate::linux::sort_by_id(&mut devices)?;
    let mut filesystems: Vec<Value> = groups
        .into_values()
        .map(|(_, g)| Value::Object(g))
        .collect();
    crate::linux::sort_by_id(&mut filesystems)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_names_follow_the_pattern() {
        for good in ["disk0", "disk3s1", "disk3s1s1", "disk123456"] {
            assert!(disk(good), "{good}");
        }
        for bad in [
            "disk",
            "disk1s",
            "disk1s1s1s1",
            "disk1234567",
            "../private",
            "disk1t1",
            "Disk1",
            "disk\u{663}",
        ] {
            assert!(!disk(bad), "{bad}");
        }
    }

    #[test]
    fn categories_are_conservative() {
        for (fs, expected) in [
            ("apfs", "local"),
            ("hfs", "local"),
            ("smbfs", "network"),
            ("autofs", "pseudo"),
            ("tmpfs", "memory"),
            ("macfuse", "unknown"),
        ] {
            assert_eq!(category(fs), expected);
        }
    }

    #[test]
    fn disk_inventory_is_bounded_sorted_and_strips_labels() {
        let doc = json!({"AllDisksAndPartitions": [
            {"DeviceIdentifier": "disk10", "Size": 5, "VolumeName": "PRIVATE"},
            {"DeviceIdentifier": "disk2", "Size": 7, "Partitions": [{"DeviceIdentifier": "disk2s1", "Size": 3}]}]});
        let got = parse_disks(&doc).unwrap();
        let devs: Vec<_> = got.disks.iter().map(|d| d.dev.as_str()).collect();
        assert_eq!(devs, ["disk2", "disk2s1", "disk10"]);
        assert!(!got.to_value().to_string().contains("PRIVATE"));
        let one = MetaLimits {
            records: 1,
            ..MetaLimits::default()
        };
        let got = parse_disks_with(&doc, &one).unwrap();
        assert_eq!((got.disks.len(), got.reason), (1, Some("truncated")));
    }

    #[test]
    fn bad_or_duplicate_devices_are_not_invented() {
        let doc = json!({"AllDisksAndPartitions": [
            {"DeviceIdentifier": "disk1", "Size": -1}, {"DeviceIdentifier": "disk2"}, {"DeviceIdentifier": "disk2"},
            {"DeviceIdentifier": "disk3", "Partitions": {}}, 7]});
        let got = parse_disks(&doc).unwrap();
        assert_eq!(got.reason, Some("invalid_data"));
        let devs: Vec<_> = got
            .disks
            .iter()
            .map(|d| (d.dev.as_str(), d.size_bytes))
            .collect();
        assert_eq!(devs, [("disk1", None), ("disk3", None)]);
        assert!(parse_disks(&json!({})).is_err());
        assert!(parse_disks(&json!([])).is_err());
    }

    #[test]
    fn apfs_duplicates_are_rejected() {
        let vol = |d: &str| json!({"DeviceIdentifier": d});
        let dup_container = json!({"Containers": [
            {"ContainerReference": "disk3", "Volumes": []}, {"ContainerReference": "disk3", "Volumes": []}]});
        assert!(parse_apfs(&dup_container).is_err());
        let dup_volume = json!({"Containers": [{"ContainerReference": "disk3", "Volumes": [vol("disk3s1"), vol("disk3s1")]}]});
        assert!(parse_apfs(&dup_volume).is_err());
        let no_volumes = json!({"Containers": [{"ContainerReference": "disk3"}]});
        assert!(parse_apfs(&no_volumes).is_err());
        let many = json!({"Containers": [{"ContainerReference": "disk3", "Volumes": [vol("disk3s1"), vol("disk3s2")]}]});
        let one = MetaLimits {
            records: 1,
            ..MetaLimits::default()
        };
        let got = parse_apfs_with(&many, &one).unwrap();
        assert_eq!((got.volumes.len(), got.reason), (1, Some("truncated")));
    }

    #[test]
    fn tree_bounds_count_nodes_and_depth() {
        assert!(bounded_tree(&json!([[[1]]]), 3, 10).is_ok());
        assert!(matches!(
            bounded_tree(&json!([[[1]]]), 2, 10),
            Err(Fail::Cut(_))
        ));
        assert!(matches!(
            bounded_tree(&json!([1, 2]), 12, 2),
            Err(Fail::Cut(_))
        ));
        assert!(bounded_tree(&json!([1, 2]), 12, 3).is_ok());
    }
}
