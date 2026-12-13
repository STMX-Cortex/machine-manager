// SPDX-License-Identifier: Apache-2.0
//! `mm place`: core/mmplace.py's context gathering; the pure mm_decide::place_fleet decides. Read-only.
//!
//! It never pushes or dispatches: for POOL it prints the exact commands from the profile.

use std::collections::{BTreeMap, HashSet};

use mm_adapters::{PoolAdapter, Queue};
use mm_base::{MmError, Settings, paths, py, pyjson, text};
use mm_decide::{PlaceAnswer, PlaceContext, PlaceRequest, Sample};
use serde_json::{Map, Value, json};

use crate::cli::{
    Args, emit, err, jq, kv, obj_or_empty, read_data_json_checked, settings, sub_obj, value_float,
};

type Obj = Map<String, Value>;

const WITHHELD: &str = "commands withheld: a request word held a character outputs replace";

/// `machine_view`: the machine's state from status.json (fresh), else from one sample (growth rules unchecked).
fn machine_view(now: f64, s: &Settings, queue: Option<&Queue>) -> Result<Obj, MmError> {
    let fresh = s
        .get("other.status_fresh_s")
        .and_then(value_float)
        .unwrap_or(0.0);
    if let Some(Value::Object(cur)) = read_data_json_checked(&["status.json"])? {
        let t = match cur.get("time") {
            None => 0.0,
            Some(v) => value_float(v).ok_or_else(|| {
                MmError::new(
                    "E_STATUS",
                    "status.json time is not a number",
                    "wait for the next supervisor tick",
                )
            })?,
        };
        if now - t < fresh {
            let mut m = Obj::new();
            m.insert(
                "state".into(),
                cur.get("state").cloned().unwrap_or(Value::Null),
            );
            m.insert(
                "reasons".into(),
                cur.get("reasons").cloned().unwrap_or_else(|| json!([])),
            );
            let readings = match cur.get("readings") {
                Some(Value::Object(r)) => r.clone(),
                _ => Obj::new(),
            };
            m.insert(
                "free_pct".into(),
                readings.get("free_pct").cloned().unwrap_or(Value::Null),
            );
            m.insert("source".into(), json!("supervisor"));
            return Ok(m);
        }
    }
    let (mut sample, _) = mm_read::memory_sample(mm_read::plat(), pyjson::float_value(now)?, None);
    if let Some(q) = queue {
        let (lp, _) = q.last_sample(now);
        let sys = lp
            .and_then(|l| l.to_value().get("sys_pct").cloned())
            .unwrap_or(Value::Null);
        sample.insert("sys_pct".into(), sys);
    }
    let c = mm_decide::classify(&[Sample::from_map(&sample)?], s, None, false)?;
    let mut m = Obj::new();
    m.insert("state".into(), json!(c.state));
    m.insert("reasons".into(), json!(c.reasons));
    m.insert(
        "free_pct".into(),
        sample.get("free_pct").cloned().unwrap_or(Value::Null),
    );
    m.insert(
        "source".into(),
        json!("one sample (the supervisor is not running: growth rules unchecked)"),
    );
    Ok(m)
}

fn stop_owned(p: &PoolAdapter, active_rows: &Obj) -> bool {
    active_rows.iter().any(|(key, value)| {
        p.owns(key) && value.get("name").and_then(Value::as_str) == Some("GUARD_STOP")
    })
}

fn decide(shown: &Value, ctx: &Value, s: &Settings) -> Result<PlaceAnswer, MmError> {
    mm_decide::place_fleet(
        &PlaceRequest::from_value(shown)?,
        &PlaceContext::from_value(ctx)?,
        s,
    )
}

/// `mmplace.place(req, s, profile, queue, pools)`: the placement record (stamped).
pub fn place(
    raw: &Obj,
    s: &Settings,
    profile: &Obj,
    queue: Option<&Queue>,
    adapters: &[PoolAdapter],
) -> Result<Obj, MmError> {
    let now = mm_base::time::now();
    // C-20: the request's words come from the caller (an agent): cleaned for every output; a request that cleaning
    // changes gets no commands, and its kind shows quoted in the reasons
    let req: Obj = raw
        .iter()
        .map(|(k, v)| match v {
            Value::String(t) => (k.clone(), Value::String(text::clean(t, ""))),
            other => (k.clone(), other.clone()),
        })
        .collect();
    let changed = req != *raw;
    let mv = machine_view(now, s, queue)?;
    let q = queue
        .and_then(|q| q.read(now).ok())
        .map(|r| r.to_value())
        .unwrap_or(Value::Null);
    let medians = queue.map(|q| q.medians(2 << 20)).unwrap_or_default();
    let mid = mm_base::profile::machine_id(Some(profile));
    let g = |k: &str| mv.get(k).cloned().unwrap_or(Value::Null);
    let machine = json!({"id": mid, "state": g("state"), "reasons": g("reasons"), "free_pct": g("free_pct"),
                         "queue": q, "medians": medians});
    let active_rows = sub_obj(
        &obj_or_empty(read_data_json_checked(&["alerts-state.json"])?),
        "active",
    );
    let active: HashSet<Option<&str>> = active_rows
        .values()
        .map(|v| v.get("name").and_then(Value::as_str))
        .collect();
    let mut pools: Vec<Value> = Vec::new();
    let mut guard_args: BTreeMap<String, Option<Vec<String>>> = BTreeMap::new();
    for candidate in adapters {
        match candidate {
            PoolAdapter::Generic(p) => {
                let mut row = p.candidate(&req, now);
                if let Value::Object(r) = &mut row {
                    let kept = r.get("stop_active").filter(|v| py::truthy(v)).cloned();
                    r.insert(
                        "stop_active".into(),
                        kept.unwrap_or_else(|| json!(stop_owned(candidate, &active_rows))),
                    );
                }
                pools.push(row);
                guard_args.insert(candidate.id().to_string(), p.guard_args(&req).0);
            }
            PoolAdapter::Github(p) => {
                let (left, src) = p.minutes_left(&mm_read::SystemRunner, s, now)?;
                let (gargs, gwhy) = p.guard_args(&req)?;
                guard_args.insert(candidate.id().to_string(), gargs);
                let ps = candidate.settings(s);
                let stopped = if candidate.scoped() {
                    stop_owned(candidate, &active_rows)
                } else {
                    active.contains(&Some("GUARD_STOP"))
                };
                pools.push(json!({
                    "id": candidate.id(), "minutes_left": left, "minutes_source": src,
                    "plan_minutes": p.cfg.get("plan_minutes").cloned().unwrap_or(json!(2)),
                    "job_minutes": p.cfg.get("job_minutes").cloned().unwrap_or(json!(40)),
                    "reserve_minutes": ps.get("github.reserve_minutes").cloned().unwrap_or(Value::Null),
                    "guard": null, "guard_why": gwhy, "stop_active": stopped}));
            }
        }
    }
    let kinds = sub_obj(profile, "kinds");
    let wide = kinds
        .get("wide")
        .filter(|v| py::truthy(v))
        .cloned()
        .unwrap_or(Value::Null);
    let data = paths::data_dir()?;
    let mut ctx = json!({
        "now": pyjson::float_value(now)?,
        "kinds": {"machine_only": kinds.get("machine_only").cloned().unwrap_or_else(|| json!({})),
                  "pool": kinds.get("pool").cloned().unwrap_or_else(|| json!({}))},
        "wide_kind": wide, "machine": machine, "pools": pools,
        "machines": mm_export::fleet::views(profile, &data, now, s)?,
    });
    let kind = req
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut shown = req.clone();
    shown.insert("kind".into(), json!(text::quoted(&kind))); // a profile's kind is bare and stays as it is
    let shown = Value::Object(shown);
    let mut ans = decide(&shown, &ctx, s)?;
    while let Some(ident) = ans.need_guard.clone().filter(|i| !i.is_empty()) {
        let by = adapters.iter().find(|p| p.id() == ident);
        let (Some(by), Some(Value::Array(rows))) = (by, ctx.get_mut("pools")) else {
            return Err(MmError::new(
                "E_PLACE",
                format!("no pool {ident} for its guard"),
                "mm check",
            ));
        };
        let gargs = guard_args
            .get(&ident)
            .cloned()
            .flatten()
            .unwrap_or_default();
        let (rc, line) = by.guard(&gargs);
        if let Some(Value::Object(row)) = rows
            .iter_mut()
            .find(|r| r.get("id").and_then(Value::as_str) == Some(&ident))
        {
            row.insert(
                "guard".into(),
                json!({"rc": rc, "line": text::clean(&text::mask(&line), "")}),
            );
        }
        ans = decide(&shown, &ctx, s)?;
    }
    if mv.get("source").and_then(Value::as_str) != Some("supervisor") {
        let src = mv.get("source").and_then(Value::as_str).unwrap_or_default();
        ans.reasons.push(format!("state source: {src}"));
    }
    let mut cmds: Vec<String> = Vec::new();
    let place = ans.place.clone().unwrap_or_default();
    let cand = ans.candidate.clone().unwrap_or_default();
    if place == "POOL" && changed {
        ans.reasons.push(WITHHELD.into());
    } else if place == "POOL" {
        let Some(pool) = adapters.iter().find(|p| p.id() == cand) else {
            return Err(MmError::new(
                "E_PLACE",
                format!("no pool {cand}"),
                "mm check",
            ));
        };
        let mut watch = format!("mm watch <run-id> --note {}", py::shlex_quote(&kind));
        if pool.scoped() {
            watch.push_str(" --pool ");
            watch.push_str(&py::shlex_quote(pool.id()));
        }
        let gargs = guard_args
            .get(pool.id())
            .cloned()
            .flatten()
            .unwrap_or_default();
        cmds = pool.commands(&req, &gargs, &watch)?;
    } else if place == "MACHINE" && cand != mid {
        if changed {
            ans.reasons.push(WITHHELD.into());
        } else {
            let cfgs = mm_export::fleet::configs(profile)?;
            let Some(cfg) = cfgs.iter().find(|c| c.id == cand) else {
                return Err(MmError::new(
                    "E_PLACE",
                    format!("no machine {cand}"),
                    "mm check",
                ));
            };
            cmds = mm_export::fleet::commands(cfg, &Value::Object(req.clone()));
        }
    }
    let a = ans.to_value();
    let mut rec = Obj::new();
    rec.insert("kind".into(), json!("placement"));
    rec.insert("time".into(), pyjson::float_value(now)?);
    rec.insert("request".into(), Value::Object(req));
    rec.insert(
        "place".into(),
        a.get("place").cloned().unwrap_or(Value::Null),
    );
    rec.insert(
        "candidate".into(),
        a.get("candidate").cloned().unwrap_or(Value::Null),
    );
    rec.insert("reasons".into(), json!(ans.reasons));
    rec.insert("commands".into(), json!(cmds));
    Ok(mm_base::profile::stamp(&rec, Some(profile), None))
}

/// `cmd_place`: the request from the words, then the placement; exit 0, 10 or 20.
pub fn cmd_place(args: &mut Args, as_json: bool, profile: &Obj) -> Result<i32, MmError> {
    let req = match crate::agent::place_request(args)? {
        Err(what) => return Ok(err("E_USAGE", &what, "mm help")),
        Ok(r) => r,
    };
    let s = settings(true)?;
    let queue = mm_adapters::queue(profile)?;
    let pools = mm_adapters::pools(profile)?;
    let rec = place(&req, &s, profile, queue.as_ref(), &pools)?;
    let g = |k: &str| rec.get(k).cloned().unwrap_or(Value::Null);
    let mut lines = vec![kv(&[("place", g("place")), ("candidate", g("candidate"))])];
    for (key, list) in [("why=", "reasons"), ("do=", "commands")] {
        if let Some(Value::Array(a)) = rec.get(list) {
            lines.extend(
                a.iter()
                    .map(|r| format!("{key}{}", jq(r.as_str().unwrap_or_default()))),
            );
        }
    }
    let rec = Value::Object(rec);
    emit(as_json, &rec, &lines);
    let place = rec.get("place").and_then(Value::as_str).unwrap_or_default();
    mm_decide::exit_code(place).ok_or_else(|| {
        MmError::new(
            "E_PLACE",
            format!("no exit code for place {}", py::repr_str(place)),
            "mm check",
        )
    })
}
