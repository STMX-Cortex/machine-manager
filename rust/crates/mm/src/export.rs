// SPDX-License-Identifier: Apache-2.0
//! The verbs over mm-export and mm-storage-collect: storage (capacity, io, record), metrics, serve, tailscale, and
//! the hidden storage worker verb.

use std::sync::Arc;

use mm_base::{MmError, paths, py, pyjson, text};
use mm_storage::num::Num;
use mm_storage_collect::Fail;
use serde_json::{Map, Value, json};

use crate::cli::{Args, emit, err, kv, kv_map, peek_settings, say, say_raw};

const STORAGE_TIMEOUT_S: f64 = 5.0;

fn obj(v: &Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

fn list_len(v: &Value, k: &str) -> usize {
    v.get(k).and_then(Value::as_array).map_or(0, Vec::len)
}

fn g(v: &Value, k: &str) -> Value {
    v.get(k).cloned().unwrap_or(Value::Null)
}

/// Python `except ValueError` around a collector: a Cut or bad data is the verb's E_STORAGE line; an OSError
/// (Python: a traceback) is the failure's own E_STORAGE line.
fn collect_error(f: &Fail, what: &str, fix: &str) -> Result<i32, MmError> {
    match f {
        Fail::Cut(_) | Fail::Invalid(_) => Ok(err("E_STORAGE", what, fix)),
        Fail::Os(_) => Err(f.to_mm_error()),
    }
}

/// `mm __storage-worker <linux|darwin|io> <args>`: a collector worker (Python ran the module's file).
pub fn storage_worker(args: &[String]) -> i32 {
    let Some((module, rest)) = args.split_first() else {
        return err(
            "E_USAGE",
            "__storage-worker needs a module",
            "linux, darwin or io",
        );
    };
    match mm_storage_collect::collect::worker_main(module, rest) {
        Some((rc, line)) => {
            if let Some(l) = line {
                say(&l);
            }
            rc
        }
        None => err(
            "E_USAGE",
            &format!("unknown storage worker {}", py::repr_str(module)),
            "linux, darwin or io",
        ),
    }
}

/// `mm storage [--include PATH] [--exclude PATH]`, `mm storage io`, `mm storage record`.
pub fn storage(args: &Args, as_json: bool, profile: &Map<String, Value>) -> Result<i32, MmError> {
    match args.first() {
        Some("io") => return storage_io(args.0.get(1..).unwrap_or(&[]), as_json, profile),
        Some("record") => return storage_record(args.0.get(1..).unwrap_or(&[]), as_json, profile),
        _ => {}
    }
    let policy_max = mm_storage::model::POLICY_MAX;
    let a = &args.0;
    if !a.len().is_multiple_of(2) || a.len() > 4usize.saturating_mul(policy_max) {
        return Ok(err(
            "E_USAGE",
            "storage accepts up to 256 --include PATH and --exclude PATH pairs each",
            "see STORAGE.md",
        ));
    }
    let (mut include, mut exclude) = (Vec::new(), Vec::new());
    for pair in a.chunks(2) {
        match pair {
            [k, v] if k == "--include" => include.push(v.clone()),
            [k, v] if k == "--exclude" => exclude.push(v.clone()),
            _ => {
                return Ok(err(
                    "E_USAGE",
                    "storage accepts repeated --include PATH and --exclude PATH",
                    "see STORAGE.md",
                ));
            }
        }
    }
    let mid = mm_base::profile::machine_id(Some(profile));
    let rec =
        match mm_storage_collect::collect::collect(&mid, &include, &exclude, STORAGE_TIMEOUT_S) {
            Ok(r) => r,
            Err(f) => {
                return collect_error(
                    &f,
                    "invalid machine identity or mount selection",
                    "use canonical absolute paths; see STORAGE.md",
                );
            }
        };
    let rec = text::clean_obj(&text::mask_obj(&rec));
    let mut lines = vec![kv(&[
        ("storage", g(&rec, "state")),
        ("reason", g(&rec, "reason")),
        ("devices", json!(list_len(&rec, "devices"))),
        ("filesystems", json!(list_len(&rec, "filesystems"))),
    ])];
    let fss: Vec<Value> = rec
        .get("filesystems")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut all_ok = true;
    for f in &fss {
        let mut m = Map::new();
        m.insert("filesystem".into(), g(f, "id"));
        m.insert("type".into(), g(f, "fs_type"));
        m.insert(
            "mounts".into(),
            json!(pyjson::dumps_default(&g(f, "mounts"))),
        );
        m.insert("read_only".into(), g(f, "read_only"));
        m.insert("capacity_group".into(), g(f, "capacity_group"));
        m.insert("reason".into(), g(f, "capacity_reason"));
        for (k, v) in obj(&g(f, "capacity")) {
            m.insert(k, v);
        }
        lines.push(kv_map(&m, false));
        all_ok &= g(f, "capacity_reason").is_null();
    }
    emit(as_json, &rec, &lines);
    Ok(if g(&rec, "state") == json!("OK") && all_ok {
        0
    } else {
        1
    })
}

fn storage_io(a: &[String], as_json: bool, profile: &Map<String, Value>) -> Result<i32, MmError> {
    let mut interval = 1.0;
    if !a.is_empty() {
        let ok = a.len() == 2
            && a.first().is_some_and(|k| k == "--interval")
            && a.get(1).is_some_and(|v| py::str_len(v) <= 32);
        if !ok {
            return Ok(err(
                "E_USAGE",
                "storage io accepts --interval SECONDS",
                "see STORAGE.md",
            ));
        }
        match a.get(1).and_then(|v| py::parse_float(v)) {
            Some(x) => interval = x,
            None => {
                return Ok(err(
                    "E_STORAGE",
                    "invalid I/O interval",
                    "use 0.1 to 30 seconds; see STORAGE.md",
                ));
            }
        }
    }
    let mid = mm_base::profile::machine_id(Some(profile));
    let rec = match mm_storage_collect::io_collect::collect(&mid, Num::Float(interval)) {
        Ok(r) => r,
        Err(f) => {
            return collect_error(
                &f,
                "invalid machine identity or I/O interval",
                "use 0.1 to 30 seconds; see STORAGE.md",
            );
        }
    };
    let rec = text::clean_obj(&text::mask_obj(&rec));
    let mut lines = vec![kv(&[
        ("storage_io", g(&rec, "state")),
        ("reason", g(&rec, "reason")),
        ("devices", json!(list_len(&rec, "devices"))),
        ("removed", json!(list_len(&rec, "removed_ids"))),
    ])];
    let devs: Vec<Value> = rec
        .get("devices")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut all_ok = true;
    for d in &devs {
        let mut m = Map::new();
        m.insert("device".into(), g(d, "id"));
        m.insert("name".into(), g(d, "name"));
        m.insert("scope".into(), g(d, "scope"));
        m.insert("interval_s".into(), g(d, "interval_s"));
        m.insert("reason".into(), g(d, "rate_reason"));
        for (k, v) in obj(&g(d, "rates")) {
            m.insert(k, v);
        }
        lines.push(kv_map(&m, false));
        all_ok &= g(d, "rate_reason").is_null();
    }
    emit(as_json, &rec, &lines);
    Ok(if g(&rec, "state") == json!("OK") && all_ok {
        0
    } else {
        1
    })
}

fn storage_record(
    a: &[String],
    as_json: bool,
    profile: &Map<String, Value>,
) -> Result<i32, MmError> {
    let policy_max = mm_storage::model::POLICY_MAX;
    let usage = || {
        err(
            "E_USAGE",
            "storage record accepts --include PATH, --exclude PATH and one --interval SECONDS",
            "see STORAGE.md",
        )
    };
    let bad_interval = || {
        err(
            "E_STORAGE",
            "invalid I/O interval",
            "use 0.1 to 30 seconds; see STORAGE.md",
        )
    };
    if !a.len().is_multiple_of(2) || a.len() > 4usize.saturating_mul(policy_max).saturating_add(2) {
        return Ok(usage());
    }
    let (mut include, mut exclude, mut interval) = (Vec::new(), Vec::new(), None::<f64>);
    for pair in a.chunks(2) {
        match pair {
            [k, v] if k == "--interval" && interval.is_none() && py::str_len(v) <= 32 => {
                match py::parse_float(v) {
                    Some(x) => interval = Some(x),
                    None => return Ok(bad_interval()),
                }
            }
            [k, v] if k == "--include" => include.push(v.clone()),
            [k, v] if k == "--exclude" => exclude.push(v.clone()),
            _ => return Ok(usage()),
        }
    }
    let interval = interval.unwrap_or(1.0);
    if !(interval.is_finite() && (0.1..=30.0).contains(&interval)) {
        return Ok(bad_interval());
    }
    if include.len() > policy_max || exclude.len() > policy_max {
        return Ok(err(
            "E_USAGE",
            "storage accepts up to 256 --include PATH and --exclude PATH pairs each",
            "see STORAGE.md",
        ));
    }
    let ident = mm_base::profile::machine_id(Some(profile));
    let refused = || {
        err(
            "E_STORAGE",
            "invalid machine identity, mount selection or I/O interval",
            "use canonical absolute paths and 0.1 to 30 seconds; see STORAGE.md",
        )
    };
    let capacity =
        match mm_storage_collect::collect::collect(&ident, &include, &exclude, STORAGE_TIMEOUT_S) {
            Ok(r) => r,
            Err(Fail::Os(e)) => return Err(Fail::Os(e).to_mm_error()),
            Err(_) => return Ok(refused()),
        };
    let io = match mm_storage_collect::io_collect::collect(&ident, Num::Float(interval)) {
        Ok(r) => r,
        Err(Fail::Os(e)) => return Err(Fail::Os(e).to_mm_error()),
        Err(_) => return Ok(refused()),
    };
    let Ok(doc) = mm_export::storage_fleet::build(&ident, &capacity, &io) else {
        return Ok(refused());
    };
    let data = paths::data_dir()?;
    if mm_export::storage_fleet::write_local(&data, &doc).is_err() {
        return Ok(err(
            "E_WRITE",
            "cannot write storage.json",
            "check that the data directory exists and is writable",
        ));
    }
    let cap = g(&doc, "capacity");
    let iov = g(&doc, "io");
    emit(
        as_json,
        &doc,
        &[kv(&[
            ("storage_record", json!("written")),
            ("path", json!(mm_export::storage_fleet::FILE)),
            ("capacity", g(&cap, "state")),
            ("io", g(&iov, "state")),
            ("filesystems", json!(list_len(&cap, "filesystems"))),
            ("devices", json!(list_len(&iov, "devices"))),
        ])],
    );
    Ok(if mm_export::storage_fleet::complete(&doc) {
        0
    } else {
        1
    })
}

/// `mm metrics`: Prometheus text from the cached snapshots (files only). Exit 3 when the status is not fresh.
pub fn metrics(args: &Args, as_json: bool, profile: &Map<String, Value>) -> Result<i32, MmError> {
    if !args.is_empty() || as_json {
        return Ok(err(
            "E_USAGE",
            "metrics accepts no arguments or --json",
            "mm metrics [--profile FILE] [--data DIR]",
        ));
    }
    let data = paths::data_dir()?;
    let (body, fresh) =
        mm_export::prometheus::export(profile, &data, &peek_settings(), mm_base::time::now())?;
    say_raw(&body);
    Ok(if fresh { 0 } else { 3 })
}

/// `mm serve [--bind 127.0.0.1|::1] [--port 9877]`: the loopback /metrics and /status.json listener, until SIGINT
/// or SIGTERM.
pub fn serve(args: &mut Args, as_json: bool, profile: &Map<String, Value>) -> Result<i32, MmError> {
    let bind = args.opt_or("--bind", "127.0.0.1")?;
    let port = args.opt_int("--port", i64::from(mm_export::serve::PORT))?;
    if !args.is_empty() || as_json {
        return Ok(err(
            "E_USAGE",
            "serve accepts only --bind and --port",
            "mm help",
        ));
    }
    if !matches!(bind.as_str(), "127.0.0.1" | "::1") || !(1..=65535).contains(&port) {
        return Ok(err(
            "E_RANGE",
            "serve needs a loopback IP and port 1..65535",
            "mm help",
        ));
    }
    let source = Arc::new(mm_export::serve::Files {
        profile: profile.clone(),
        data: None,
    });
    let mut out = std::io::stdout();
    match mm_export::serve::run(
        source,
        &bind,
        port,
        &mut out,
        &crate::signals::stop_on_signals,
    ) {
        Ok(rc) => Ok(rc),
        Err(_) => Ok(err(
            "E_SERVE",
            "cannot bind or run monitoring server",
            "check the loopback address and port",
        )),
    }
}

/// `mm tailscale --peer PEER --user USER [--port N] [--dry-run]`: the foreground SSH tunnel (or its plan).
pub fn tailscale(args: &mut Args, as_json: bool) -> Result<i32, MmError> {
    let peer = args.opt("--peer")?;
    let user = args.opt("--user")?;
    let port = args.opt_int("--port", mm_export::tailscale::PORT)?;
    let dry = args.flag("--dry-run");
    if !args.is_empty() || (as_json && !dry) {
        return Ok(err(
            "E_USAGE",
            "tailscale accepts --peer, --user, --port and --dry-run; --json needs --dry-run",
            "see TAILSCALE.md",
        ));
    }
    // Python: a missing peer or user is not a str: the same ValueError as a bad one
    let plan = match (peer, user) {
        (Some(p), Some(u)) => mm_export::tailscale::tunnel(&p, &u, port).ok(),
        _ => None,
    };
    let Some(plan) = plan else {
        return Ok(err(
            "E_TAILSCALE",
            "need full peer MagicDNS name or Tailscale IP, SSH user and local port 1024..65535",
            "see TAILSCALE.md",
        ));
    };
    if dry {
        emit(
            as_json,
            &plan.to_value(),
            &[
                kv(&[
                    ("tunnel", json!("planned")),
                    ("status_url", json!(plan.status_url)),
                ]),
                kv(&[("argv", json!(pyjson::dumps_default(&json!(plan.argv))))]),
            ],
        );
        return Ok(0);
    }
    let _ = mm_export::tailscale::run(&plan);
    Ok(err(
        "E_TAILSCALE",
        "cannot execute /usr/bin/ssh",
        "install OpenSSH; see TAILSCALE.md",
    ))
}

/// The hidden fetch workers' verbs: `mm __fleet-fetch` (Python `mmfleet.py --fetch`) and `mm __storage-fetch`
/// (`mmstorage_fleet.py --fetch`).
pub const FLEET_FETCH_VERB: &str = "__fleet-fetch";
pub const STORAGE_FETCH_VERB: &str = "__storage-fetch";

/// A fetch worker: the request from stdin (at most 2 * MAX_URL bytes), the body to stdout; exit 1 with no output
/// on any error (URLs and transport errors never reach logs or output); 2 for extra words.
pub fn fetch_worker(storage: bool, args: &[String]) -> i32 {
    use std::io::{Read, Write};
    if !args.is_empty() {
        return 2;
    }
    let mut req = Vec::new();
    let limit = u64::try_from(mm_export::fleet::MAX_URL.saturating_mul(2)).unwrap_or(u64::MAX);
    if std::io::stdin().take(limit).read_to_end(&mut req).is_err() {
        return 1;
    }
    let body = if storage {
        mm_export::storage_fleet::worker_main(&req)
    } else {
        mm_export::fleet::worker_main(&req)
    };
    match body {
        Ok(b) => {
            let mut out = std::io::stdout().lock();
            if out.write_all(&b).and_then(|()| out.flush()).is_ok() {
                0
            } else {
                1
            }
        }
        Err(_) => 1,
    }
}

fn worker_argv(verb: &str) -> Result<Vec<String>, MmError> {
    Ok(vec![
        crate::install::mm_exe()?.to_string_lossy().into_owned(),
        verb.to_string(),
    ])
}

fn collect_err(e: mm_export::fleet::CollectError) -> MmError {
    match e {
        mm_export::fleet::CollectError::Profile(e) => e,
        mm_export::fleet::CollectError::Io(e) => MmError::new(
            "E_WRITE",
            format!(
                "cannot write the fleet cache: {}",
                py::oserror_text(&e, None)
            ),
            "check the data folder",
        ),
    }
}

/// `cmd_collect(args, as_json, profile)`: remote statuses into fleet.json, then the storage snapshots.
pub fn collect(args: &Args, as_json: bool, profile: &Map<String, Value>) -> Result<i32, MmError> {
    if !args.is_empty() {
        return Ok(err(
            "E_USAGE",
            &format!("unknown words: {}", args.quoted_words()),
            "mm collect [--json]",
        ));
    }
    let s = crate::cli::settings(false)?;
    let data = paths::data_dir()?;
    let fleet_argv = worker_argv(FLEET_FETCH_VERB)?;
    let fetch = |c: &mm_export::fleet::MachineConfig| mm_export::fleet::fetch(c, &fleet_argv);
    let rec = mm_export::fleet::collect(profile, &data, &s, None, &fetch).map_err(collect_err)?;
    let machines: Vec<Map<String, Value>> = match rec.get("machines") {
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_object).cloned().collect(),
        _ => Vec::new(),
    };
    let failures = machines
        .iter()
        .filter(|r| r.get("status").is_none_or(Value::is_null))
        .count();
    // storage only after fleet.json is written; --json output stays the fleet record alone
    let storage_argv = worker_argv(STORAGE_FETCH_VERB)?;
    let sfetch =
        |c: &mm_export::fleet::MachineConfig| mm_export::storage_fleet::fetch(c, &storage_argv);
    let mut storage: Vec<(String, bool)> = Vec::new();
    for (id, ok) in mm_export::storage_fleet::collect(profile, &data, None, &sfetch)? {
        match storage.iter_mut().find(|(k, _)| *k == id) {
            Some(slot) => slot.1 = ok,
            None => storage.push((id, ok)),
        }
    }
    let mut lines = vec![kv(&[
        ("collected", json!(machines.len())),
        ("unavailable", json!(failures)),
    ])];
    for row in &machines {
        let status = match row.get("status") {
            Some(Value::Object(m)) => m.clone(),
            _ => Map::new(),
        };
        let id = row.get("id").cloned().unwrap_or(Value::Null);
        let mut f = Map::new();
        f.insert("machine".into(), id.clone());
        f.insert(
            "state".into(),
            status
                .get("state")
                .cloned()
                .unwrap_or_else(|| json!("UNKNOWN")),
        );
        f.insert(
            "source_time".into(),
            status.get("time").cloned().unwrap_or(Value::Null),
        );
        f.insert(
            "error".into(),
            row.get("error").cloned().unwrap_or(Value::Null),
        );
        if let Some((_, ok)) = storage
            .iter()
            .find(|(k, _)| id.as_str() == Some(k.as_str()))
        {
            f.insert("storage".into(), json!(if *ok { "OK" } else { "UNKNOWN" }));
        }
        lines.push(kv_map(&f, false));
    }
    emit(as_json, &rec, &lines);
    Ok(if failures > 0 || !storage.iter().all(|(_, ok)| *ok) {
        1
    } else {
        0
    })
}
