// SPDX-License-Identifier: Apache-2.0
//! The adapter for mm-export (C12): the only place that names its API. Shared by the metrics, storage-metrics,
//! monitoring, dashboards, fleet, storage-fleet and Tailscale ports (`#[path = "common/export_api.rs"] mod api;`).
//!
//! Python patches of module values (`STORAGE_TEXT_BYTES`, `RESPONSE_TEXT_BYTES`, `SNAPSHOT_BYTES`,
//! `READ_DEADLINE_S`, `time.monotonic`) go to mm-export's test seams as arguments or fields: `prometheus_storage::
//! Limits`, `storage_fleet::Knobs` and `serve::Server::snapshot_bytes`. The fetch worker is the test binary
//! `mm-t5-fetch-worker`.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use mm_base::{MmError, Settings};
use mm_export::fleet::{self, MachineConfig};
use mm_export::prometheus::{self, StorageEntry};
use mm_export::{prometheus_storage, serve, storage_fleet, tailscale};
use serde_json::{Map, Value, json};

/// The data folder of this (child) run: MM_DATA.
fn data() -> PathBuf {
    mm_base::paths::data_dir().unwrap()
}

/// The transport worker argv (`[worker, "fleet" | "storage"]`).
fn worker_argv(kind: &str) -> Vec<String> {
    vec![
        env!("CARGO_BIN_EXE_mm-t5-fetch-worker").to_string(),
        kind.to_string(),
    ]
}

/// A peer: `(ident, status)`; status Null is Python None.
pub type Peer<'a> = (&'a str, Value);
/// A storage tuple: `(ident, snapshot, fresh)`; the snapshot is any JSON value (Null is None).
pub type Storage<'a> = (&'a str, Value, bool);

fn opt(v: &Value) -> Option<Value> {
    (!v.is_null()).then(|| v.clone())
}

fn entries(storage: &[Storage<'_>]) -> Vec<StorageEntry> {
    storage
        .iter()
        .map(|(id, snap, fresh)| StorageEntry {
            machine_id: id.to_string(),
            snapshot: opt(snap),
            fresh: *fresh,
        })
        .collect()
}

fn entry_tuple(e: StorageEntry) -> (String, Value, bool) {
    (e.machine_id, e.snapshot.unwrap_or(Value::Null), e.fresh)
}

/// The module constants the Python tests patch. None keeps the crate's value.
#[derive(Debug, Clone, Copy, Default)]
pub struct Limits {
    /// `mmprometheus_storage.STORAGE_TEXT_BYTES`.
    pub storage_text_bytes: Option<usize>,
    /// `mmprometheus_storage.RESPONSE_TEXT_BYTES`.
    pub response_text_bytes: Option<usize>,
}

/// `mmprometheus.render(ident, status, resources, peers, now, settings, storage=storage)`: (text, healthy).
/// status and resources: a dict or Null (None).
pub fn render(
    ident: &str,
    status: &Value,
    resources: &Value,
    peers: &[Peer<'_>],
    now: f64,
    settings: &Settings,
    storage: &[Storage<'_>],
) -> (String, bool) {
    render_limited(
        ident,
        status,
        resources,
        peers,
        now,
        settings,
        storage,
        Limits::default(),
    )
}

/// `render` with `STORAGE_TEXT_BYTES` / `RESPONSE_TEXT_BYTES` patched (`mock.patch.object(storage_metrics, ...)`).
#[allow(clippy::too_many_arguments)]
pub fn render_limited(
    ident: &str,
    status: &Value,
    resources: &Value,
    peers: &[Peer<'_>],
    now: f64,
    settings: &Settings,
    storage: &[Storage<'_>],
    limits: Limits,
) -> (String, bool) {
    let defaults = prometheus_storage::Limits::default();
    let limits = prometheus_storage::Limits {
        storage_text_bytes: limits
            .storage_text_bytes
            .unwrap_or(defaults.storage_text_bytes),
        response_text_bytes: limits
            .response_text_bytes
            .unwrap_or(defaults.response_text_bytes),
    };
    let peers: Vec<(String, Option<Value>)> = peers
        .iter()
        .map(|(id, s)| (id.to_string(), opt(s)))
        .collect();
    prometheus::render_limited(
        ident,
        status,
        resources,
        &peers,
        now,
        settings,
        &entries(storage),
        &limits,
    )
    .unwrap()
}

/// `mmprometheus.read_snapshot(path, limit)`: the dict, or Null (None).
pub fn read_snapshot(path: &Path, limit: usize) -> Value {
    prometheus::read_snapshot(path, limit).unwrap_or(Value::Null)
}

/// `mmprometheus.export(profile, settings, now)`: (text, healthy), from the MM_DATA folder.
pub fn export(profile: &Map<String, Value>, settings: &Settings, now: f64) -> (String, bool) {
    prometheus::export(profile, &data(), settings, now).unwrap()
}

/// `out = prom.Metrics(); r = storage_metrics.add(out, ident, snapshot, fresh[, Budget(limit=limit)])`:
/// (r, out.text()).
pub fn storage_add(
    ident: &str,
    snapshot: &Value,
    fresh: bool,
    limit: Option<usize>,
) -> (bool, String) {
    let mut out = prometheus::Metrics::new();
    let mut budget = prometheus_storage::Budget::new(limit);
    let r = prometheus_storage::add(&mut out, ident, opt(snapshot).as_ref(), fresh, &mut budget);
    (r, out.text())
}

/// `storage_metrics.budget_for(legacy_bytes).limit`.
pub fn budget_for(legacy_bytes: usize) -> usize {
    prometheus_storage::budget_for(legacy_bytes).limit
}

/// `storage_metrics.STORAGE_TEXT_BYTES`.
pub fn storage_text_bytes() -> usize {
    prometheus_storage::STORAGE_TEXT_BYTES
}

/// `storage_metrics.RESPONSE_TEXT_BYTES`.
pub fn response_text_bytes() -> usize {
    prometheus_storage::RESPONSE_TEXT_BYTES
}

/// `storage_metrics.STATE_RESERVE_BYTES`.
pub fn state_reserve_bytes() -> usize {
    prometheus_storage::STATE_RESERVE_BYTES
}

/// `mmserve.RESPONSE_BYTES`.
pub fn serve_response_bytes() -> usize {
    serve::RESPONSE_BYTES
}

// ------------------------------------------------------------------------------------------------ mmserve

/// A replacement for `mmprometheus.export` inside the server (`mock.patch("mmprometheus.export", ...)`): the text and
/// health, or an error (OSError / MMError) with its private message.
pub type ExportHook = Arc<dyn Fn() -> Result<(String, bool), String> + Send + Sync>;

/// The server's patched module values. None keeps the crate's value.
#[derive(Clone, Default)]
pub struct ServeHooks {
    /// `mmserve.CONNECTION_WALL_S`.
    pub connection_wall_s: Option<f64>,
    pub export: Option<ExportHook>,
    /// `mmstorage_fleet.SNAPSHOT_BYTES` (GET /storage.json re-serialization bound).
    pub snapshot_bytes: Option<usize>,
}

/// The server's files source with the test clock and exporter (mm-export's `Source` trait is the hook).
struct HookSource {
    files: serve::Files,
    now: Mutex<Option<f64>>,
    export: Option<ExportHook>,
}

impl serve::Source for HookSource {
    fn now(&self) -> f64 {
        self.now
            .lock()
            .ok()
            .and_then(|n| *n)
            .unwrap_or_else(mm_base::time::now)
    }

    fn metrics(&self, now: f64) -> Result<String, MmError> {
        match &self.export {
            Some(hook) => hook()
                .map(|(text, _)| text)
                .map_err(|e| MmError::new("E_TEST", e, "fixture")),
            None => self.files.metrics(now),
        }
    }

    fn status(&self, now: f64) -> Result<Option<Value>, MmError> {
        self.files.status(now)
    }

    fn storage(&self, now: f64) -> Result<Option<Value>, MmError> {
        self.files.storage(now)
    }
}

/// `mmserve.Server(profile, bind, 0)` serving on its own thread (`serve_forever(poll_interval=.01)`).
pub struct Serve {
    server: Arc<serve::Server>,
    source: Arc<HookSource>,
    thread: std::thread::JoinHandle<()>,
}

impl Serve {
    /// Bind and start. The error keeps the OS error (PermissionDenied: no loopback sockets; errno 49/97/99: no IPv6).
    pub fn start(
        profile: &Map<String, Value>,
        bind: &str,
        hooks: ServeHooks,
    ) -> std::io::Result<Serve> {
        let source = Arc::new(HookSource {
            files: serve::Files {
                profile: profile.clone(),
                data: Some(data()),
            },
            now: Mutex::new(None),
            export: hooks.export,
        });
        let mut server = serve::Server::bind(source.clone(), bind, 0).map_err(|e| match e {
            serve::ServeError::Io(e) => e,
            other => std::io::Error::other(other.to_string()),
        })?;
        if let Some(w) = hooks.connection_wall_s {
            server.wall = std::time::Duration::from_secs_f64(w);
        }
        if let Some(b) = hooks.snapshot_bytes {
            server.snapshot_bytes = b;
        }
        let server = Arc::new(server);
        let s = Arc::clone(&server);
        let thread = std::thread::spawn(move || s.serve());
        Ok(Serve {
            server,
            source,
            thread,
        })
    }

    /// `server.server_port`.
    pub fn port(&self) -> u16 {
        self.server.port()
    }

    /// `mock.patch("mmserve.time.time", return_value=now)`; None is the real clock.
    pub fn set_now(&self, now: Option<f64>) {
        *self.source.now.lock().unwrap() = now;
    }

    /// `server.workers._value`: free worker slots.
    pub fn free_workers(&self) -> usize {
        self.server.free_workers()
    }

    /// `shutdown(); server_close(); thread.join(5)`: true when the serving thread ended.
    pub fn stop(self) -> bool {
        self.server.stopper().stop();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !self.thread.is_finished() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let done = self.thread.is_finished();
        if done {
            let _ = self.thread.join();
        }
        done
    }
}

/// `mmserve.CONNECTIONS`.
pub fn serve_connections() -> usize {
    serve::CONNECTIONS
}

/// `mmserve.CONTENT_TYPE`.
pub fn serve_content_type() -> String {
    serve::CONTENT_TYPE.to_string()
}

// ------------------------------------------------------------------------------------------------ mmfleet

/// A machine config as the Python dict (`mmfleet.configs` rows): every field, storage_url / ssh_argv only when set.
fn cfg_value(c: &MachineConfig) -> Value {
    let n = mm_export::json::number_value;
    let mut v = json!({"id": c.id, "status_url": c.status_url, "timeout_s": n(c.timeout_s),
                       "stale_after_s": n(c.stale_after_s), "job_minutes": n(c.job_minutes),
                       "storage_stale_after_s": n(c.storage_stale_after_s), "kinds": c.kinds,
                       "start_argv": c.start_argv});
    if let Some(u) = &c.storage_url {
        v["storage_url"] = json!(u);
    }
    if let Some(a) = &c.ssh_argv {
        v["ssh_argv"] = json!(a);
    }
    v
}

/// A config dict back to the validated config (through `configs`, as the Python functions take the dict).
fn config(v: &Value) -> MachineConfig {
    let mut p = Map::new();
    p.insert("machine_id".into(), json!("t5-adapter-central"));
    p.insert("machines".into(), json!([v]));
    fleet::configs(&p).unwrap().remove(0)
}

/// `mmfleet.validate_status(value, cfg, now)`: the validated status, or the FleetError text.
pub fn fleet_validate_status(value: &Value, cfg: &Value, now: f64) -> Result<Value, String> {
    let stale = mm_export::prometheus::num(cfg.get("stale_after_s")).unwrap();
    let c = MachineConfig::for_status(
        cfg["id"].as_str().unwrap(),
        cfg["status_url"].as_str().unwrap(),
        stale,
    );
    fleet::validate_status(value, &c, now).map_err(|e| e.0)
}

/// A replacement status read (`fetcher=` of `mmfleet.collect`): the raw bytes, or the error (OSError) text.
pub type Fetcher<'a> = dyn Fn(&Value) -> Result<Vec<u8>, String> + Send + Sync + 'a;

fn real_fetch(c: &MachineConfig) -> Result<Vec<u8>, fleet::FleetError> {
    fleet::fetch(c, &worker_argv("fleet"))
}

/// `mmfleet.collect(profile, s, now=now, fetcher=fetcher)`: the fleet record it also writes to fleet.json. With no
/// fetcher it uses the real transport (tests point it at loopback only).
pub fn fleet_collect(
    profile: &Map<String, Value>,
    settings: &Settings,
    now: Option<f64>,
    fetcher: Option<&Fetcher<'_>>,
) -> Value {
    match fetcher {
        Some(f) => {
            let wrapped = |c: &MachineConfig| f(&cfg_value(c)).map_err(fleet::FleetError);
            fleet::collect(profile, &data(), settings, now, &wrapped).unwrap()
        }
        None => fleet::collect(profile, &data(), settings, now, &real_fetch).unwrap(),
    }
}

/// `mmfleet.configs(profile)`: the machine configs, or the MMError text.
pub fn fleet_configs(profile: &Map<String, Value>) -> Result<Value, String> {
    fleet::configs(profile)
        .map(|cs| json!(cs.iter().map(cfg_value).collect::<Vec<_>>()))
        .map_err(|e| e.to_string())
}

/// `mmfleet.views(profile, now, s)`.
pub fn fleet_views(profile: &Map<String, Value>, now: f64, settings: &Settings) -> Vec<Value> {
    fleet::views(profile, &data(), now, settings).unwrap()
}

/// `mmfleet.resources(profile, now, s)`.
pub fn fleet_resources(profile: &Map<String, Value>, now: f64, settings: &Settings) -> Vec<Value> {
    fleet::resources(profile, &data(), now, settings).unwrap()
}

/// `mmfleet.commands(cfg, req)`.
pub fn fleet_commands(cfg: &Value, req: &Value) -> Vec<String> {
    fleet::commands(&config(cfg), req)
}

/// `mmfleet.fetch(cfg)`: the raw response bytes from the transport worker, or the error (ValueError) text.
pub fn fleet_fetch(cfg: &Value) -> Result<Vec<u8>, String> {
    real_fetch(&config(cfg)).map_err(|e| e.0)
}

/// `mmfleet.cached_statuses(profile, now)`: (id, status or Null) per configured peer.
pub fn fleet_cached_statuses(profile: &Map<String, Value>, now: f64) -> Vec<(String, Value)> {
    fleet::cached_statuses(profile, &data(), now)
        .unwrap()
        .into_iter()
        .map(|(id, s)| (id, s.unwrap_or(Value::Null)))
        .collect()
}

// ------------------------------------------------------------------------------------------------ mmtailscale

/// `mmtailscale.tunnel(peer, user[, port])`: the plan `{"argv": [...], "status_url": ...}`, or the ValueError text.
/// The inputs are JSON values because the Python tests pass None, True, 19877.0 and "19877"; the typed Rust API
/// takes a str and an int, so a value of another kind is the Python ValueError here.
pub fn tailscale_tunnel(peer: &Value, user: &Value, port: Option<&Value>) -> Result<Value, String> {
    let (Some(peer), Some(user)) = (peer.as_str(), user.as_str()) else {
        return Err("peer and user must be text".into());
    };
    let port = match port {
        None => tailscale::PORT,
        Some(Value::Number(n)) if mm_base::pyjson::is_int(n) => {
            mm_base::pyjson::number_to_i64(n).map_err(|e| e.to_string())?
        }
        Some(_) => return Err("port must be an int".into()),
    };
    tailscale::tunnel(peer, user, port)
        .map(|p| p.to_value())
        .map_err(|e| e.to_string())
}

/// `mmtailscale.SSH`.
pub fn tailscale_ssh() -> String {
    tailscale::SSH.to_string()
}

// ------------------------------------------------------------------------------------------------ mmstorage_fleet

/// mm-export's storage-fleet seams: each None keeps the crate's value (`Knobs::default`).
fn knobs(
    snapshot_bytes: Option<usize>,
    read_deadline_s: Option<f64>,
    monotonic: Option<storage_fleet::Clock>,
) -> storage_fleet::Knobs {
    let d = storage_fleet::Knobs::default();
    storage_fleet::Knobs {
        snapshot_bytes: snapshot_bytes.unwrap_or(d.snapshot_bytes),
        read_deadline_s: read_deadline_s.unwrap_or(d.read_deadline_s),
        monotonic: monotonic.or(d.monotonic),
    }
}

/// `mmstorage_fleet.build(mid, capacity, io)` with `SNAPSHOT_BYTES` patched when Some: the snapshot, or the
/// ValueError text.
pub fn sf_build(
    mid: &str,
    capacity: &Value,
    io: &Value,
    snapshot_bytes: Option<usize>,
) -> Result<Value, String> {
    storage_fleet::build_with(mid, capacity, io, &knobs(snapshot_bytes, None, None))
        .map_err(|e| e.0.to_string())
}

/// `mmstorage_fleet.valid(doc)`.
pub fn sf_valid(doc: &Value) -> bool {
    storage_fleet::valid(doc)
}

/// `mmstorage_fleet.complete(doc)`.
pub fn sf_complete(doc: &Value) -> bool {
    storage_fleet::complete(doc)
}

/// `mmstorage_fleet.dumps(doc)`: ASCII JSON plus a newline.
pub fn sf_dumps(doc: &Value) -> String {
    storage_fleet::dumps(doc)
}

/// `mmstorage_fleet._clean_text(doc)`: true when every text is already masked and cleaned.
pub fn sf_clean_text(doc: &Value) -> bool {
    storage_fleet::clean_text(doc)
}

/// `mmstorage_fleet.read(path, limit)`: the strict JSON value, or Null (None).
pub fn sf_read(path: &Path, limit: usize) -> Value {
    storage_fleet::read(path, limit, None).unwrap_or(Value::Null)
}

/// `mmstorage_fleet.collect(profile, now=now, fetcher=fetcher)` with `SNAPSHOT_BYTES` patched when Some:
/// (peer id, cached a good snapshot) per peer with a storage_url.
pub fn sf_collect(
    profile: &Map<String, Value>,
    now: Option<f64>,
    fetcher: Option<&Fetcher<'_>>,
    snapshot_bytes: Option<usize>,
) -> Vec<(String, bool)> {
    let k = knobs(snapshot_bytes, None, None);
    let real = |c: &MachineConfig| storage_fleet::fetch(c, &worker_argv("storage"));
    match fetcher {
        Some(f) => {
            let wrapped = |c: &MachineConfig| f(&cfg_value(c)).map_err(fleet::FleetError);
            storage_fleet::collect_with(profile, &data(), now, &wrapped, &k).unwrap()
        }
        None => storage_fleet::collect_with(profile, &data(), now, &real, &k).unwrap(),
    }
}

/// `mmstorage_fleet.fetch(cfg)`: the canonical snapshot bytes from the transport worker, or the FleetError text.
pub fn sf_fetch(cfg: &Value) -> Result<Vec<u8>, String> {
    storage_fleet::fetch(&config(cfg), &worker_argv("storage")).map_err(|e| e.0)
}

/// `mmstorage_fleet.worker_output(raw, cfg, now)`: the canonical bytes, or the FleetError text.
pub fn sf_worker_output(raw: &[u8], cfg: &Value, now: f64) -> Result<Vec<u8>, String> {
    let stale = mm_export::prometheus::as_f64(
        mm_export::prometheus::num(cfg.get("storage_stale_after_s")).unwrap(),
    );
    storage_fleet::worker_output(raw, cfg["id"].as_str().unwrap(), stale, now).map_err(|e| e.0)
}

/// The exporter reader's patched values (`READ_DEADLINE_S`, `time.monotonic`).
#[derive(Clone, Default)]
pub struct ReaderHooks {
    pub read_deadline_s: Option<f64>,
    pub monotonic: Option<storage_fleet::Clock>,
}

/// `mmstorage_fleet.exported_snapshots(profile, now)`: (machine id, snapshot or Null, fresh), local first. The
/// reader's memory of checked files lives as long as the process (each data_test is its own process).
pub fn sf_exported_snapshots(
    profile: &Map<String, Value>,
    now: f64,
    hooks: &ReaderHooks,
) -> Vec<(String, Value, bool)> {
    let k = knobs(None, hooks.read_deadline_s, hooks.monotonic.clone());
    storage_fleet::exported_snapshots_with(profile, &data(), now, &k)
        .unwrap()
        .into_iter()
        .map(entry_tuple)
        .collect()
}
