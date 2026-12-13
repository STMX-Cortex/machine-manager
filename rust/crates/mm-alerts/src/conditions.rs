// SPDX-License-Identifier: Apache-2.0
//! The alert rules (core/mmalerts.py): a pure function from a snapshot of readings to the active conditions.
//!
//! Each condition: key, name, level, text, value, band, worse, command, investigate. The AlertStore does dedupe,
//! bands, repeat, clear and ack (mmdecide.alert_raise / alert_absent). Pool (CI) conditions come from the CI
//! adapter. `Names` gives the words a project wants in its texts.
//!
//! The snapshot is the Python dict as JSON (`serde_json::Map`): every rule reads it with `.get()` tolerance, and a
//! reading of the wrong type is the Python exception as an `E_ALERT_INPUT` error.

use std::collections::{BTreeSet, HashSet};

use indexmap::IndexMap;
use mm_base::pyjson::float_value;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::base::{self, MmError, Settings};
use crate::pyfmt::{
    self, at, d, dict, f, g, get, hash_key, head, index, input_err, int_text, items, items_or, mid,
    num, num_cmp, num_opt, or, pair, s, s_opt, text, text_or_empty, triple,
};

/// Paths QUEUE_FILE_UNREADABLE names (design C-14, C-15): exactly this many when more files cannot be read.
pub const UNREADABLE_NAMED: usize = 5;

/// IDLE_WITH_WORK names at most this many owners (most units first).
pub const READY_OWNERS_NAMED: usize = 5;

pub use crate::base::Condition;

/// `mmalerts._c(key, name, level, text)` with the defaults: value None, band None, worse "up", command None,
/// investigate None.
pub fn cond(key: impl AsRef<str>, name: &str, level: &str, text: impl AsRef<str>) -> Condition {
    Condition::new(key.as_ref(), name, level, text.as_ref())
}

/// The keyword arguments of `mmalerts._c` as builder steps on a Condition.
pub trait CondExt: Sized {
    /// value= and band=
    #[must_use]
    fn value(self, value: Value, band: Value) -> Self;
    /// worse="down"
    #[must_use]
    fn worse_down(self) -> Self;
    /// command= (None: no command)
    #[must_use]
    fn command(self, command: Option<String>) -> Self;
    /// investigate={"question": ..., "hypotheses": [...]}
    #[must_use]
    fn investigate(self, question: &str, hypotheses: &[&str]) -> Self;
}

impl CondExt for Condition {
    fn value(mut self, value: Value, band: Value) -> Self {
        self.value = value;
        self.band = band;
        self
    }

    fn worse_down(mut self) -> Self {
        self.worse = "down".into();
        self
    }

    fn command(mut self, command: Option<String>) -> Self {
        self.command = command.map_or(Value::Null, Value::String);
        self
    }

    fn investigate(mut self, question: &str, hypotheses: &[&str]) -> Self {
        self.investigate = json!({"question": question, "hypotheses": hypotheses});
        self
    }
}

/// The words a project wants in its texts (the profile's `names`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Names {
    pub owner: String,
    pub recipient: String,
    pub trim_command: Option<String>,
    pub disk_command: Option<String>,
    pub jobs_file: String,
}

impl Default for Names {
    fn default() -> Self {
        Self {
            owner: "the owner".into(),
            recipient: "the recipient".into(),
            trim_command: None,
            disk_command: None,
            jobs_file: "the job file".into(),
        }
    }
}

impl Names {
    /// The defaults with a profile's `names` table on top (Python `dict(defaults, **names)`); a value that is not
    /// a text is shown as Python's `str()` of it, a null command is no command.
    pub fn from_map(names: Option<&Map<String, Value>>) -> Self {
        let mut n = Self::default();
        let Some(m) = names else { return n };
        let txt = |k: &str| m.get(k).map(s);
        let cmd = |k: &str| {
            m.get(k)
                .and_then(|v| if v.is_null() { None } else { Some(s(v)) })
        };
        if let Some(v) = txt("owner") {
            n.owner = v;
        }
        if let Some(v) = txt("recipient") {
            n.recipient = v;
        }
        if let Some(v) = txt("jobs_file") {
            n.jobs_file = v;
        }
        if m.contains_key("trim_command") {
            n.trim_command = cmd("trim_command");
        }
        if m.contains_key("disk_command") {
            n.disk_command = cmd("disk_command");
        }
        n
    }
}

/// One queue call: its PID (as the busy entry holds it) and the slots it holds (first seen first).
#[derive(Debug, Clone, PartialEq)]
pub struct QueueCall {
    pub pid: Value,
    pub slots: Vec<Value>,
}

/// mmalerts.queue_calls: call identity and held slots, using the earliest lock start for each PID.
/// The call id is `"<pid>:<float(min since)>"`; a PID with no start is no call.
pub fn queue_calls(busy: &[Value]) -> Result<IndexMap<String, QueueCall>, MmError> {
    type Held<'a> = (Value, Vec<&'a Map<String, Value>>);
    let mut by_pid: IndexMap<String, Held<'_>> = IndexMap::new();
    for b in busy {
        let b = dict(b)?;
        if let Some(pid) = or(get(b, "pid")) {
            let k = hash_key(pid)?;
            by_pid
                .entry(k)
                .or_insert_with(|| (pid.clone(), Vec::new()))
                .1
                .push(b);
        }
    }
    let mut calls = IndexMap::new();
    for (pid, held) in by_pid.values() {
        // min(starts) by Python's exact comparison, then float() of it
        let mut start: Option<&Value> = None;
        for b in held {
            if let Some(since) = get(b, "since") {
                num(since)?;
                if start.is_none_or(|m| num_cmp(since, m) == Some(std::cmp::Ordering::Less)) {
                    start = Some(since);
                }
            }
        }
        let Some(start) = start.map(num).transpose()? else {
            continue;
        };
        let mut seen = HashSet::new();
        let mut slots = Vec::new();
        for b in held {
            let slot = index(b, "slot")?;
            if seen.insert(hash_key(slot)?) {
                slots.push(slot.clone());
            }
        }
        calls.insert(
            format!("{}:{}", s(pid), pyfmt::float_text(start)),
            QueueCall {
                pid: pid.clone(),
                slots,
            },
        );
    }
    Ok(calls)
}

fn h(t: &str) -> String {
    let digest = Sha256::digest(t.as_bytes());
    digest.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

fn gb(b: Option<&Value>) -> Result<String, MmError> {
    match b {
        None => Ok("?".into()),
        Some(v) => Ok(format!("{} GB", f(num(v)? / 1e9, 1))),
    }
}

/// `_q(v)`: an agent value in a text (mmtext.quoted of `str(v)`).
fn q(v: &Value) -> String {
    base::quoted(&s(v))
}

fn qs(v: &str) -> String {
    base::quoted(v)
}

/// "; ".join(v) for a list of texts (a text joins its characters, as Python does).
fn join_texts(v: &Value, sep: &str) -> Result<String, MmError> {
    match v {
        Value::Array(a) => Ok(a.iter().map(text).collect::<Result<Vec<_>, _>>()?.join(sep)),
        Value::String(t) => Ok(t.chars().map(String::from).collect::<Vec<_>>().join(sep)),
        Value::Object(m) => Ok(m.keys().cloned().collect::<Vec<_>>().join(sep)),
        other => Err(input_err(format!(
            "can only join an iterable, not {}",
            pyfmt::type_name(other)
        ))),
    }
}

/// `v[:n]` of a list value (a missing or falsy value gives nothing).
fn first_n(v: &[Value], n: usize) -> &[Value] {
    v.get(..n.min(v.len())).unwrap_or(&[])
}

/// A key of an owner record (Python `o[k]`, a KeyError when missing).
fn owner_key<'a>(o: &'a Map<String, Value>, k: &str) -> Result<&'a Value, MmError> {
    o.get(k)
        .ok_or_else(|| input_err(format!("ready_work owner has no {k}")))
}

/// An owner record's text field (`o[k]` used as a str).
fn owner_text<'a>(o: &'a Map<String, Value>, k: &str) -> Result<&'a str, MmError> {
    text(owner_key(o, k)?)
}

/// `mmalerts._ready_work(rw, s)`: IDLE_WITH_WORK and READY_WORK_STALE from the snapshot's ready_work part (mm-super
/// ready, Supervisor::ready_work). Owner keys are `READY_STALE:<file stem>`; the folder's own keys start with `_`,
/// which no stem does.
pub fn ready_work(rw: &Value, st: &Settings) -> Result<Vec<Condition>, MmError> {
    let mut out = Vec::new();
    if !pyfmt::truthy(rw) {
        return Ok(out);
    }
    let rw = dict(rw)?;
    let rg = |k: &str| get(rw, k);
    if or(rg("not_folder")).is_some() {
        let why = match or(rg("folder_why")) {
            Some(v) => s(v),
            None => "is not a folder".into(),
        };
        let folder = or(rg("folder")).map_or_else(String::new, s);
        out.push(cond(
            "READY_STALE:_folder",
            "READY_WORK_STALE",
            "ATTENTION",
            format!("ready_work_dir {why}: {}", qs(&folder)),
        ));
    }
    let owners: Vec<&Map<String, Value>> = items_or(or(rg("owners")))?
        .iter()
        .map(dict)
        .collect::<Result<_, _>>()?;
    for o in &owners {
        let state = owner_text(o, "state")?;
        match state {
            "bad" => out.push(cond(
                format!("READY_STALE:{}", owner_text(o, "stem")?),
                "READY_WORK_STALE",
                "ATTENTION",
                format!(
                    "ready-work file {} is bad: {}; its units count as 0",
                    q(owner_key(o, "file")?),
                    s(owner_key(o, "why")?)
                ),
            )),
            "missing" => out.push(cond(
                format!("READY_STALE:{}", owner_text(o, "stem")?),
                "READY_WORK_STALE",
                "ATTENTION",
                format!(
                    "ready-work file {} of listed owner {} is missing; its units count as 0",
                    q(owner_key(o, "file")?),
                    q(owner_key(o, "stem")?)
                ),
            )),
            "stale" => out.push(cond(
                format!("READY_STALE:{}", owner_text(o, "stem")?),
                "READY_WORK_STALE",
                "ATTENTION",
                format!(
                    "{} ready-work file is {} min old (limit {})",
                    q(owner_key(o, "owner")?),
                    f(num(owner_key(o, "age_min")?)?, 0),
                    g(st.num("ready_work.stale_minutes")?)
                ),
            )),
            _ => {}
        }
    }
    let more = or(rg("more"));
    let truncated = or(rg("truncated")).is_some();
    if more.is_some() || truncated {
        let mut read = 0usize;
        for o in &owners {
            if owner_text(o, "state")? != "missing" && owner_key(o, "stem")? != "_list" {
                read = read.saturating_add(1);
            }
        }
        let text = if truncated {
            format!(
                "the folder listing stopped after 4096 entries: files past them are not read; {read} read (the \
                 first 64 by name, and every listed owner), {} more seen not counted",
                more.map_or(Ok("0".to_string()), d)?
            )
        } else {
            format!(
                "{} more ready-work files than the {read} read (the first 64 by name, and every listed owner); \
                 their units do not count",
                d(index(rw, "more")?)?
            )
        };
        out.push(cond(
            "READY_STALE:_more",
            "READY_WORK_STALE",
            "ATTENTION",
            text,
        ));
    }
    if let Some(e) = or(rg("state_error")) {
        out.push(cond(
            "READY_STALE:_state",
            "READY_WORK_STALE",
            "ATTENTION",
            format!(
                "the idle timer record cannot be read ({}); the timer runs in memory from this start; move the \
                 file away",
                s(e)
            ),
        ));
    }
    let zero = Value::from(0);
    let free = or(rg("free")).unwrap_or(&zero);
    let ready = or(rg("ready")).unwrap_or(&zero);
    let gt0 = |v: &Value| num_cmp(v, &zero) == Some(std::cmp::Ordering::Greater);
    if let Some(idle) = rg("idle_minutes")
        && gt0(free)
        && gt0(ready)
        && num(idle)? > st.num("ready_work.idle_minutes")?
    {
        let mut busy: Vec<&Map<String, Value>> = Vec::new();
        for o in &owners {
            let state = owner_text(o, "state")?;
            if (state == "ok" || state == "stale") && gt0(owner_key(o, "units")?) {
                busy.push(o);
            }
        }
        let units = |o: &Map<String, Value>| num(o.get("units").unwrap_or(&zero)).unwrap_or(0.0);
        busy.sort_by(|a, b| {
            units(b)
                .partial_cmp(&units(a))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| s_opt(a.get("owner")).cmp(&s_opt(b.get("owner"))))
                .then_with(|| s_opt(a.get("file")).cmp(&s_opt(b.get("file"))))
        });
        let mut who = Vec::new();
        for o in first_n_refs(&busy, READY_OWNERS_NAMED) {
            who.push(format!(
                "{} {}",
                q(owner_key(o, "owner")?),
                d(owner_key(o, "units")?)?
            ));
        }
        let mut who = who.join(", ");
        if busy.len() > READY_OWNERS_NAMED {
            who.push_str(&format!(
                ", and {} more",
                busy.len().saturating_sub(READY_OWNERS_NAMED)
            ));
        }
        let mut nxt = String::new();
        for o in &busy {
            let n = text_or_empty(get(o, "next"))?;
            if !n.is_empty() {
                nxt = n.to_string();
                break;
            }
        }
        let tail = if nxt.is_empty() {
            String::new()
        } else {
            format!(" (next: {})", qs(&head(&nxt, 120)))
        };
        out.push(
            cond(
                "IDLE_WITH_WORK",
                "IDLE_WITH_WORK",
                "ACTION",
                format!(
                    "{} free slot{} while {} ready units wait for {} min: {who}{tail}",
                    d(free)?,
                    if num_cmp(free, &Value::from(1)) == Some(std::cmp::Ordering::Equal) {
                        ""
                    } else {
                        "s"
                    },
                    d(ready)?,
                    f(num(idle)?, 0)
                ),
            )
            .command(Some("mm status".into())),
        );
    }
    Ok(out)
}

/// `v[:n]` of a list of references.
fn first_n_refs<T>(v: &[T], n: usize) -> &[T] {
    v.get(..n.min(v.len())).unwrap_or(&[])
}

/// mmalerts.evaluate: the active conditions for one evaluation. `active` holds the keys active before (for
/// hysteresis); `names` the profile's words (None: the defaults).
pub fn evaluate(
    snap: &Map<String, Value>,
    st: &Settings,
    now: f64,
    active: &BTreeSet<String>,
    names: Option<&Names>,
) -> Result<Vec<Condition>, MmError> {
    let mut out = Vec::new();
    let nm = names.cloned().unwrap_or_default();
    let trim_cmd = nm.trim_command.clone();
    let disk_cmd = nm.disk_command.clone().filter(|c| !c.is_empty());
    let sg = |k: &str| get(snap, k);

    // --- memory state (the controller acts on the same state)
    if let Some(stv) = or(sg("state")) {
        let (state, reasons) = pair(stv)?;
        let top = items_or(sg("top_outside"))?;
        let mut parts = Vec::new();
        for t in first_n(top, 3) {
            let (n, mb) = pair(t)?;
            parts.push(format!("{} {} MB", q(n), f(num(mb)?, 0)));
        }
        let tops = parts.join(", ");
        let tops = if tops.is_empty() {
            "n/a".to_string()
        } else {
            tops
        };
        if state.as_str() == Some("RED") {
            out.push(
                cond(
                    "MEM",
                    "MEM_RED",
                    "ACTION",
                    format!(
                        "machine RED: {}; slots to the floor; hold launches and heavy calls; top outside queue: {tops}",
                        join_texts(reasons, "; ")?
                    ),
                )
                .investigate(
                    "What caused the memory or CPU burst?",
                    &["a queue call grew", "agents started together", "an outside app"],
                ),
            );
        } else if state.as_str() == Some("AMBER") {
            out.push(cond(
                "MEM",
                "MEM_AMBER",
                "ATTENTION",
                format!(
                    "machine AMBER: {}; slots step down; top outside queue: {tops}",
                    join_texts(reasons, "; ")?
                ),
            ));
        }
    }

    for ev in items_or(sg("kernel_events"))? {
        let ev = dict(ev)?;
        let process = or(get(ev, "process"));
        let who = process.map_or_else(|| "the system".to_string(), s);
        let time = text_or_empty(get(ev, "time"))?;
        let txt = if get(ev, "kind").and_then(Value::as_str) == Some("suspending") {
            format!(
                "macOS suspended {} [{}] at {} ({}); it stays stopped until {} resumes or quits it",
                process.map_or_else(|| who.clone(), q),
                s_opt(get(ev, "pid")),
                mid(time, 11, 19),
                s_opt(get(ev, "why")),
                nm.owner
            )
        } else {
            format!(
                "kernel: no paging space at {} (swap exhausted); hold every launch",
                mid(time, 11, 19)
            )
        };
        out.push(
            cond(
                format!("KERNEL:{}:{who}", s_opt(get(ev, "kind"))),
                "KERNEL_SUSPEND",
                "ACTION",
                txt,
            )
            .investigate(
                "Why did the kernel report swap exhaustion?",
                &["swap total full", "compressor segments", "process storm"],
            ),
        );
    }

    for line in items_or(sg("kills_new"))? {
        let line = text(line)?;
        out.push(cond(
            format!("KILL:{}", h(line)),
            "GUARD_KILL",
            "ACTION",
            format!(
                "memory guard killed a queue process: {}",
                qs(&head(line, 160))
            ),
        ));
    }

    // --- disk and cache
    let disk_v = sg("disk_gb");
    let disk = disk_v.map(num).transpose()?;
    if let (Some(dv), Some(disk)) = (disk_v, disk) {
        let low = st.num("disk.low_gb")?;
        let rec = st.num("disk.recover_gb")?;
        if disk < low || (active.contains("DISK_LOW") && disk < rec) {
            out.push(
                cond(
                    "DISK_LOW",
                    "DISK_LOW",
                    "ACTION",
                    format!(
                        "disk {} GB free (alert < {} GB, clears > {} GB)",
                        f(disk, 1),
                        g(low),
                        g(rec)
                    ),
                )
                .value(dv.clone(), json!(10))
                .worse_down()
                .command(disk_cmd.clone()),
            );
        }
        if let Some(rate_v) = or(sg("disk_rate_gb_h")) {
            let rate = num(rate_v)?;
            if rate > 0.0 && disk >= low && (disk - low) / rate < st.num("disk.trend_hours")? {
                out.push(
                    cond(
                        "DISK_TREND",
                        "DISK_TREND",
                        "ATTENTION",
                        format!(
                            "disk {} GB, falling {} GB/h: {} GB in {} h",
                            f(disk, 1),
                            f(rate, 1),
                            g(low),
                            f((disk - low) / rate, 1)
                        ),
                    )
                    .value(dv.clone(), json!(10))
                    .worse_down(),
                );
            }
        }
    }
    if let Some(cv) = sg("cache_gb") {
        let cache = num(cv)?;
        let action = cache > st.num("disk.cache_action_gb")?
            || (match disk {
                Some(dk) => {
                    dk < st.num("disk.cache_action_disk_gb")?
                        && cache > st.num("disk.cache_attention_gb")?
                }
                None => false,
            });
        if action {
            let dtext = disk.map_or_else(|| "?".to_string(), |dk| f(dk, 0));
            out.push(
                cond(
                    "CACHE_BIG",
                    "CACHE_BIG",
                    "ACTION",
                    format!("build cache {} GB (disk {dtext} GB)", f(cache, 0)),
                )
                .value(cv.clone(), json!(10))
                .command(trim_cmd.clone()),
            );
        } else if cache > st.num("disk.cache_attention_gb")? {
            out.push(
                cond(
                    "CACHE_BIG",
                    "CACHE_BIG",
                    "ATTENTION",
                    format!("build cache {} GB", f(cache, 0)),
                )
                .value(cv.clone(), json!(10))
                .command(trim_cmd.clone()),
            );
        }
    }

    // --- usage
    if let Some(u) = or(sg("usage")) {
        let u = dict(u)?;
        if let Some(cw) = get(u, "codex_week") {
            let c = num(cw)?;
            if c >= st.num("usage.codex_action_pct")? {
                out.push(cond(
                    "CODEX",
                    "CODEX98",
                    "ACTION",
                    format!(
                        "Codex weekly {}%: tell {} a reset is needed now",
                        g(c),
                        nm.owner
                    ),
                ));
            } else if c >= st.num("usage.codex_attention_pct")? {
                out.push(cond(
                    "CODEX",
                    "CODEX95",
                    "ATTENTION",
                    format!(
                        "Codex weekly {}%: tell {} a reset is needed soon",
                        g(c),
                        nm.owner
                    ),
                ));
            }
        }
        let c5 = get(u, "claude_5h");
        let cwk = get(u, "claude_week");
        let act = st.num("usage.claude_action_pct")?;
        let wk_hit = match cwk {
            Some(v) => num(v)? >= act,
            None => false,
        };
        let c5_hit = || -> Result<bool, MmError> {
            match c5 {
                Some(v) => Ok(num(v)? >= act),
                None => Ok(false),
            }
        };
        if wk_hit || c5_hit()? {
            out.push(cond(
                "CLAUDE98",
                "CLAUDE98",
                "ACTION",
                format!(
                    "Claude weekly {}%, 5-hour {}%: tell {}",
                    s_opt(cwk),
                    s_opt(c5),
                    nm.owner
                ),
            ));
        }
        if let Some(proj @ (Value::Number(_) | Value::Bool(_))) = get(u, "proj") {
            let p = num(proj)?;
            if p > st.num("usage.claude_projection_pct")? {
                out.push(
                    cond(
                        "CLAUDE_PROJ",
                        "CLAUDE_PROJ",
                        "ATTENTION",
                        format!("Claude weekly projection {}%", f(p, 1)),
                    )
                    .value(proj.clone(), json!(2)),
                );
            }
        }
        if let Some(v) = c5 {
            let c = num(v)?;
            if c >= st.num("usage.claude_5h_attention_pct")? {
                out.push(cond(
                    "FIVE_H",
                    "FIVE_H",
                    "ATTENTION",
                    format!("Claude 5-hour {}%: no agent bursts before its reset", g(c)),
                ));
            }
        }
    }

    // --- the queue
    if let Some(qv) = or(sg("queue")) {
        let qm = dict(qv)?;
        if let Some(slots_v) = or(get(qm, "slots")) {
            queue_rules(qm, slots_v, st, now, &mut out)?;
        }
    }
    let hour = items_or(sg("history_hour"))?;
    let mut long_waits: i64 = 0;
    for c in hour {
        let c = dict(c)?;
        let wait = match c.get("wait") {
            None => 0.0,
            Some(v) => num(v)?,
        };
        if wait > 1200.0 {
            long_waits = long_waits.saturating_add(1);
        }
    }
    #[allow(clippy::cast_precision_loss)]
    if long_waits as f64 >= st.num("queue.waits_over_20_per_hour")? {
        out.push(
            cond(
                "QWAIT:hour",
                "QWAIT",
                "ATTENTION",
                format!("{long_waits} calls waited over 20 min in the last hour"),
            )
            .value(json!(long_waits), json!(3)),
        );
    }
    for c in items_or(sg("refused_recent"))? {
        let c = dict(c)?;
        let mode = index(c, "mode")?;
        let why = match mode.as_str() {
            Some("P") => "refused by placement",
            Some("A") => "refused as too large for an agent",
            _ => "admitted without memory rules (mem=na)",
        };
        out.push(cond(
            format!(
                "REFUSED:{}:{}",
                s(index(c, "pid")?),
                int_text(index(c, "end")?)?
            ),
            "REFUSED",
            "ATTENTION",
            format!(
                "queue call {why}: {}",
                qs(&head(text_or_empty(get(c, "cmd"))?, 120))
            ),
        ));
    }
    let empty = Map::new();
    let slot_cpu = match or(sg("slot_cpu")) {
        None => &empty,
        Some(v) => dict(v)?,
    };
    let calls: Vec<(String, Vec<Value>)> = if snap.contains_key("queue") {
        let busy = match or(sg("queue")) {
            None => &[][..],
            Some(qv) => match dict(qv)?.get("busy") {
                None => &[][..],
                Some(b) => items(Some(b)).map_err(|_| input_err("queue busy is not a list"))?,
            },
        };
        queue_calls(busy)?
            .into_iter()
            .map(|(k, c)| (k, c.slots))
            .collect()
    } else {
        // Older pure inputs omit the queue; live snapshots always supply it.
        slot_cpu
            .keys()
            .map(|k| (k.clone(), vec![Value::String(k.clone())]))
            .collect()
    };
    for (call, held) in calls {
        let mut cores: Option<f64> = None;
        for slot in &held {
            if let Some(r) = slot.as_str().and_then(|k| slot_cpu.get(k)) {
                let x = num(r)?;
                cores = Some(cores.map_or(x, |m| if x > m { x } else { m }));
            }
        }
        let Some(cores) = cores else { continue };
        #[allow(clippy::cast_precision_loss)]
        let width = held.len() as f64;
        if cores > st.num("queue.slot_cpu_cores")? * width {
            out.push(
                cond(
                    format!("SLOT_CPU:{call}"),
                    "SLOT_CPU",
                    "ATTENTION",
                    format!(
                        "call {call} process tree uses about {} cores over {} slots",
                        f(cores, 1),
                        held.len()
                    ),
                )
                .investigate(
                    "Which process in this call runs wider than its cap?",
                    &["go test -p unbounded", "cargo jobs", "pytest -n"],
                ),
            );
        }
    }
    if let Some(v) = sg("idle_minutes") {
        let idle = num(v)?;
        if idle >= st.num("queue.idle_room_minutes")? {
            out.push(cond(
                "IDLE_ROOM",
                "IDLE_ROOM",
                "INFO",
                format!(
                    "slots idle {} min, nothing waiting, machine GREEN",
                    f(idle, 0)
                ),
            ));
        }
    }

    if let Some(rw) = sg("ready_work") {
        out.extend(ready_work(rw, st)?);
    }

    // --- other sources
    if let Some(v) = sg("fsev_mb") {
        let fsev = num(v)?;
        if fsev > st.num("other.fseventsd_mb")? {
            out.push(cond(
                "FSEV",
                "FSEV",
                "ATTENTION",
                format!("fseventsd uses {} MB", f(fsev, 0)),
            ));
        }
    }
    if let Some(cv) = or(sg("cache5m")) {
        let cm = dict(cv)?;
        // c5m.get("m5", 0): a missing key is 0, a null is None (no share)
        let fetch = |k: &str| -> Option<Option<&Value>> {
            match cm.get(k) {
                None => Some(None),
                Some(Value::Null) => None,
                Some(v) => Some(Some(v)),
            }
        };
        let zero_or = |v: Option<&Value>| v.map_or(Ok(0.0), num);
        if let (Some(m5v), Some(h1v)) = (fetch("m5"), fetch("h1")) {
            let m5 = zero_or(m5v)?;
            if m5 > st.num("other.cache_5m_min_tokens_m")? * 1e6 {
                let h1 = zero_or(h1v)?;
                let sum = m5 + h1;
                let share = m5 * 100.0 / if sum > 1.0 { sum } else { 1.0 };
                if share > st.num("other.cache_5m_share_pct")? {
                    out.push(cond(
                        "CACHE_5M",
                        "CACHE_5M",
                        "ATTENTION",
                        format!(
                            "subagents wrote {}M tokens of 5-minute cache in 1 h ({}%)",
                            f(m5 / 1e6, 1),
                            f(share, 0)
                        ),
                    ));
                }
            }
        }
    }
    if sg("on_ac") == Some(&Value::Bool(false)) {
        out.push(cond(
            "POWER",
            "POWER",
            "ACTION",
            "machine on battery: timed jobs fail if it sleeps",
        ));
    }
    if let Some(gap) = or(sg("resumed_gap_s")) {
        out.push(cond(
            "RESUMED",
            "RESUMED",
            "INFO",
            format!(
                "machine resumed after {} min asleep: timed calls across the gap may fail",
                f(num(gap)? / 60.0, 0)
            ),
        ));
    }
    if let Some(r1) = or(sg("recipient_wait")) {
        let secs = num(at(r1, 1)?)?;
        if secs > st.num("other.recipient_tool_wait_minutes")? * 60.0 {
            out.push(
                cond(
                    "RECIPIENT_WAIT",
                    "RECIPIENT_WAIT",
                    "ATTENTION",
                    format!(
                        "{}'s {} call has no result for {} min",
                        nm.recipient,
                        s(at(r1, 0)?),
                        f(secs / 60.0, 0)
                    ),
                )
                .investigate(
                    "Is the recipient's session stalled?",
                    &["hook stall", "long command"],
                ),
            );
        }
    }
    if let Some(ss) = or(sg("stale_sources")) {
        for (name, why) in dict(ss)? {
            let guard = name == "memory-guard";
            out.push(cond(
                format!("SOURCE_STALE:{name}"),
                if guard { "GUARD_DOWN" } else { "SOURCE_STALE" },
                if guard { "ACTION" } else { "ATTENTION" },
                format!("source {name} is stale: {}", s(why)),
            ));
        }
    }
    // --- the guarded trim and the owner's cleanup list
    let tr = match or(sg("trim")) {
        None => &empty,
        Some(v) => dict(v)?,
    };
    if let Some(ev) = or(get(tr, "event")) {
        let (name, level, txt) = triple(ev)?;
        let name = text(name)?;
        out.push(cond(format!("TRIM:{name}"), name, text(level)?, text(txt)?));
    }
    if let Some(nmin) = or(get(tr, "needed_min"))
        && or(sg("trim_needed_ok")).is_some()
    {
        out.push(
            cond(
                "TRIM_NEEDED",
                "TRIM_NEEDED",
                "ACTION",
                format!(
                    "disk < {} GB and no drained queue moment for {} min: run the cache trim yourself",
                    g(st.num("disk.low_gb")?),
                    f(num(nmin)?, 0)
                ),
            )
            .command(trim_cmd.clone()),
        );
    }
    if let Some(clv) = or(sg("cleanup")) {
        let cl = dict(clv)?;
        if let Some(count) = or(get(cl, "count")) {
            cleanup_rule(cl, count, disk, st, &nm, disk_cmd.as_deref(), &mut out)?;
        }
    }
    out.extend(hygiene(snap.get("hygiene"))?);
    for p in items_or(sg("link_skipped"))? {
        let p = text(p)?;
        out.push(
            cond(
                format!("LINK_SKIPPED:{}", h(p)),
                "LINK_SKIPPED",
                "ATTENTION",
                format!(
                    "a configured delete or prune path goes through a link (or out of its folder); skipped: {}",
                    qs(p)
                ),
            )
            .command(Some(base::command_with("ls -ld %s", &[p]))),
        );
    }
    for item in items_or(sg("deletes_failed"))? {
        let (rid, err) = pair(item)?;
        let why = match rid.as_str() {
            Some("deletes_job") => {
                "the whole pass stopped: no rule or cleanup-list result this time"
            }
            Some("cleanup_list") => {
                "the delete rules ran; the list runs again after deletes.cleanup_list_hours"
            }
            _ => "the other rules and the cleanup list still run",
        };
        out.push(cond(
            format!("DELETES_FAILED:{}", s(rid)),
            "DELETES_FAILED",
            "ATTENTION",
            format!("deletes: {} failed: {} ({why})", q(rid), q(err)),
        ));
    }
    // --- the queue's slot and ticket files: a path there that is not a regular file counts as not held
    let bad = items_or(sg("queue_unreadable"))?;
    if !bad.is_empty() {
        let named = first_n(bad, UNREADABLE_NAMED);
        let named_txt: Vec<&str> = named.iter().map(text).collect::<Result<_, _>>()?;
        let more = if bad.len() > named.len() {
            format!(", and {} more", bad.len().saturating_sub(named.len()))
        } else {
            String::new()
        };
        let template = format!("ls -l{}", " %s".repeat(named.len()));
        out.push(
            cond(
                "QUEUE_FILE_UNREADABLE",
                "QUEUE_FILE_UNREADABLE",
                "ATTENTION",
                format!(
                    "{} queue slot or ticket file(s) cannot be opened or read; counted as not held: {}{more}",
                    bad.len(),
                    named.iter().map(q).collect::<Vec<_>>().join(", ")
                ),
            )
            .command(Some(base::command_with(&template, &named_txt))),
        );
    }
    for p in items_or(sg("slot_not_a_file"))? {
        let p = text(p)?;
        out.push(
            cond(
                format!("SLOT_NOT_A_FILE:{}", h(p)),
                "SLOT_NOT_A_FILE",
                "ATTENTION",
                format!(
                    "a queue slot or ticket path is not a regular file; counted as not held, never paused through: {}",
                    qs(p)
                ),
            )
            .command(Some(base::command_with("ls -ld %s", &[p]))),
        );
    }
    // --- the pause: a process that is not the queue launcher had the newest call's slot file open
    if let Some(prv) = or(sg("pause_refused")) {
        let pr = dict(prv)?;
        let pids: Vec<String> = items_or(get(pr, "pids"))?.iter().map(s).collect();
        let pids = pids.join(",");
        let command = if pids.is_empty() {
            "mm status".to_string()
        } else {
            format!("ps -o pid=,command= -p {pids}")
        };
        out.push(
            cond(
                "PAUSE_REFUSED",
                "PAUSE_REFUSED",
                "ATTENTION",
                text(index(pr, "text")?)?,
            )
            .command(Some(command)),
        );
    }

    // --- the tool itself
    if let Some(prob) = items_or(sg("readings_mismatch"))?.first() {
        out.push(
            cond(
                "READINGS_MISMATCH",
                "READINGS_MISMATCH",
                "ACTION",
                format!(
                    "fast readings disagree with the macOS commands ({}); using the commands",
                    head(text(prob)?, 120)
                ),
            )
            .command(Some("mm check".into())),
        );
    }
    if let Some(offv) = or(sg("off")) {
        let off = dict(offv)?;
        let since = off.get("since").map_or_else(|| "?".to_string(), s);
        out.push(
            cond(
                "OFF",
                "OFF",
                "ATTENTION",
                format!(
                    "automatic actions are off since {since} ({}); readings and alerts go on",
                    // str(off.get("reason") or "")[:60]: a reason that is not a text is shown as Python's str()
                    head(&or(get(off, "reason")).map_or_else(String::new, s), 60)
                ),
            )
            .command(Some("mm on".into())),
        );
    }

    for item in items_or(sg("jobs_dead"))? {
        let (pid, rc) = pair(item)?;
        let pid = d(pid)?;
        out.push(cond(
            format!("JOB_DEAD:{pid}"),
            "JOB_DEAD",
            "ATTENTION",
            format!(
                "pid {pid} in {} is dead and its rc file is missing: {}",
                nm.jobs_file,
                s(rc)
            ),
        ));
    }
    Ok(out)
}

/// The queue rules (QWAIT:calls, HEAD_BLOCK, LONG_CALL) for a queue with slots.
/// `_num(v)`: an int or a float, not a bool.
fn is_num(v: &Value) -> bool {
    matches!(v, Value::Number(_))
}

/// The items Python's `for x in v or []` meets, for the hygiene part's lists: a list's items; nothing for a false
/// value, a text or a dict (their characters and keys are never rows); a true number or bool is Python's TypeError.
fn loop_items(v: Option<&Value>) -> Result<Vec<&Value>, MmError> {
    match v {
        Some(Value::Array(a)) => Ok(a.iter().collect()),
        Some(x @ (Value::Number(_) | Value::Bool(_))) if mm_base::py::truthy(x) => Err(input_err(
            format!("'{}' object is not iterable", pyfmt::type_name(x)),
        )),
        _ => Ok(Vec::new()),
    }
}

/// A [path, a, b] row of the hygiene part.
fn row(x: &Value) -> Option<(&str, &Value, &Value)> {
    match x {
        Value::Array(a) if a.len() == 3 => match (a.first(), a.get(1), a.get(2)) {
            (Some(Value::String(p)), Some(b), Some(c)) => Some((p.as_str(), b, c)),
            _ => None,
        },
        _ => None,
    }
}

/// `_rows(v)`.
fn rows(v: Option<&Value>) -> Result<Vec<(&str, &Value, &Value)>, MmError> {
    Ok(loop_items(v)?.into_iter().filter_map(row).collect())
}

/// `mmalerts._hygiene(hy)`: STALE_WORKTREES and CACHE_BLOAT from the snapshot's hygiene part
/// (`mm_jobs::hygiene::summary`; the supervisor puts it there only when the profile has a stale or caches rule).
/// STALE_WORKTREES holds while stale or large is not empty; value N + M. A path only in "unknown" raises neither.
fn hygiene(hy: Option<&Value>) -> Result<Vec<Condition>, MmError> {
    let mut out = Vec::new();
    let Some(Value::Object(hy)) = hy else {
        return Ok(out);
    };
    let stale = rows(hy.get("stale"))?;
    let large = rows(hy.get("large"))?;
    if let Some(first) = stale.first().or(large.first()) {
        let mut total = 0.0;
        for x in stale.iter().filter(|x| is_num(x.1)) {
            total += num(x.1)?;
        }
        let pool = if stale.is_empty() { &large } else { &stale };
        let mut old = None;
        for x in pool.iter().filter(|x| is_num(x.2)) {
            match old {
                None => old = Some(x),
                Some(best) if num_cmp(x.2, best.2) == Some(std::cmp::Ordering::Greater) => {
                    old = Some(x);
                }
                Some(_) => {}
            }
        }
        let old = old.unwrap_or(first);
        let over = if large.is_empty() {
            String::new()
        } else {
            format!("; {} over stale_gb", large.len())
        };
        let age = if is_num(old.2) {
            f(num(old.2)?, 0)
        } else {
            "?".to_string()
        };
        let count = stale.len().saturating_add(large.len());
        out.push(
            cond(
                "STALE_WORKTREES",
                "STALE_WORKTREES",
                "ATTENTION",
                format!(
                    "{} stale worktrees, {} GB{over}; oldest {} ({age} h); run mm reclaim (dry run)",
                    stale.len(),
                    f(total, 1),
                    qs(old.0)
                ),
            )
            .value(Value::from(count), Value::Null)
            .command(Some("mm reclaim".into())),
        );
    }
    for x in loop_items(hy.get("bloat"))? {
        let Some((p, size, limit)) = row(x).filter(|r| is_num(r.1) && is_num(r.2)) else {
            continue;
        };
        out.push(
            cond(
                format!("CACHE_BLOAT:{}", h(p)),
                "CACHE_BLOAT",
                "ATTENTION",
                format!(
                    "cache {} holds {} GB (limit {} GB)",
                    qs(p),
                    f(num(size)?, 1),
                    g(num(limit)?)
                ),
            )
            .value(size.clone(), Value::Null)
            .command(Some("mm reclaim".into())),
        );
    }
    Ok(out)
}

fn queue_rules(
    qm: &Map<String, Value>,
    slots_v: &Value,
    st: &Settings,
    now: f64,
    out: &mut Vec<Condition>,
) -> Result<(), MmError> {
    let busy = match qm.get("busy") {
        None => &[][..],
        Some(b) => items(Some(b)).map_err(|_| input_err("queue busy is not a list"))?,
    };
    let tickets = match qm.get("tickets") {
        None => &[][..],
        Some(t) => items(Some(t)).map_err(|_| input_err("queue tickets is not a list"))?,
    };
    let wait_min = st.num("queue.wait_minutes")?;
    let mut waits: Vec<(&Map<String, Value>, f64)> = Vec::new();
    for t in tickets {
        let t = dict(t)?;
        if let Some(a) = get(t, "age_s") {
            let age = num(a)?;
            if age > wait_min * 60.0 {
                waits.push((t, age));
            }
        }
    }
    // one key for all waiting calls (C-14): a ticket's name, which agents choose, is never a key
    let mut oldest: Option<(&Map<String, Value>, f64)> = None;
    for (t, age) in &waits {
        if oldest.is_none_or(|(_, a)| *age > a) {
            oldest = Some((t, *age));
        }
    }
    if let Some((ot, age)) = oldest {
        out.push(
            cond(
                "QWAIT:calls",
                "QWAIT",
                "ATTENTION",
                format!(
                    "{} queue call(s) wait over {} min; the oldest waits {} min: {}",
                    waits.len(),
                    g(wait_min),
                    f(age / 60.0, 0),
                    qs(&head(text_or_empty(get(ot, "label"))?, 120))
                ),
            )
            .value(float_value(age / 60.0)?, json!(10)),
        );
    }
    if let Some(t0) = tickets.first() {
        let t0 = dict(t0)?;
        let mode = index(t0, "mode")?;
        if matches!(mode.as_str(), Some("W" | "X")) {
            let age = match or(get(t0, "age_s")) {
                None => 0.0,
                Some(a) => num(a)?,
            };
            let n_busy = mm_base::pyjson::int_value(i64::try_from(busy.len()).unwrap_or(i64::MAX));
            num(slots_v)?;
            if age > st.num("queue.head_block_minutes")? * 60.0
                && num_cmp(&n_busy, slots_v) == Some(std::cmp::Ordering::Less)
            {
                let mut holders = Vec::new();
                for b in busy {
                    let b = dict(b)?;
                    let label = match or(get(b, "label")) {
                        None => "?",
                        Some(l) => text(l)?,
                    };
                    holders.push(qs(&head(label, 40)));
                }
                let holders = if holders.is_empty() {
                    "none".to_string()
                } else {
                    holders.join(", ")
                };
                let age_s = num_opt(get(t0, "age_s"))?;
                let idle = idle_slots(slots_v, busy.len())?;
                out.push(cond(
                    format!("HEAD_BLOCK:{}", text(index(t0, "name")?)?),
                    "HEAD_BLOCK",
                    "ATTENTION",
                    format!(
                        "{} call at the head waits {} min, {} of {} slots idle, {} behind; holders: {holders}",
                        if mode.as_str() == Some("W") { "wide" } else { "exclusive" },
                        f(age_s / 60.0, 0),
                        idle,
                        d(slots_v)?,
                        tickets.len().saturating_sub(1)
                    ),
                ));
            }
        }
    }
    let long_s = st.num("queue.long_call_minutes")? * 60.0;
    for b in busy {
        let b = dict(b)?;
        if get(b, "mode").and_then(Value::as_str) != Some("S") {
            continue;
        }
        let Some(since_v) = or(get(b, "since")) else {
            continue;
        };
        let since = num(since_v)?;
        if now - since > long_s {
            out.push(cond(
                format!("LONG:{}:{}", s(index(b, "slot")?), s_opt(get(b, "pid"))),
                "LONG_CALL",
                "ATTENTION",
                format!(
                    "shared call runs {} min (split it): {}",
                    f((now - since) / 60.0, 0),
                    qs(&head(text_or_empty(get(b, "label"))?, 120))
                ),
            ));
        }
    }
    Ok(())
}

/// `"%d" % (slots - len(busy))`: exact for an int slot count, truncated for a float one.
fn idle_slots(slots: &Value, busy: usize) -> Result<String, MmError> {
    let busy = i128::try_from(busy).unwrap_or(i128::MAX);
    match slots {
        Value::Number(n) if mm_base::pyjson::is_int(n) => mm_base::pyjson::number_text(n)
            .parse::<i128>()
            .ok()
            .and_then(|x| x.checked_sub(busy))
            .map(|x| x.to_string())
            .ok_or_else(|| {
                MmError::new(
                    "E_RANGE",
                    "queue slots out of range",
                    "check the queue slots",
                )
            }),
        other => {
            #[allow(clippy::cast_precision_loss)]
            let idle = num(other)? - busy as f64;
            d(&float_value(idle)?)
        }
    }
}

/// The CLEANUP_LIST rule.
fn cleanup_rule(
    cl: &Map<String, Value>,
    count: &Value,
    disk: Option<f64>,
    st: &Settings,
    nm: &Names,
    disk_cmd: Option<&str>,
    out: &mut Vec<Condition>,
) -> Result<(), MmError> {
    let low_disk = match disk {
        Some(dk) => dk < st.num("disk.cache_action_disk_gb")?,
        None => false,
    };
    let attention_gb = st.num("deletes.cleanup_attention_gb")?;
    let bytes = match or(get(cl, "bytes")) {
        None => 0.0,
        Some(b) => num(b)?,
    };
    let large_list = attention_gb > 0.0 && bytes >= attention_gb * 1e9;
    let level = if low_disk || large_list {
        "ATTENTION"
    } else {
        "INFO"
    };
    let top_v = match cl.get("top") {
        None => &[][..],
        Some(t) => items(Some(t)).map_err(|_| input_err("cleanup top is not a list"))?,
    };
    let mut parts = Vec::new();
    for i in first_n(top_v, 3) {
        let i = dict(i)?;
        parts.push(format!(
            "{} {} ({})",
            q(index(i, "rule")?),
            q(index(i, "path")?),
            gb(get(i, "bytes"))?
        ));
    }
    let mut txt = format!(
        "{} delete candidates for {}, {}; largest: {}",
        d(count)?,
        nm.recipient,
        gb(get(cl, "bytes"))?,
        parts.join("; ")
    );
    if large_list && !low_disk {
        txt.push_str(&format!("; list over {} GB", g(attention_gb)));
    }
    let value = match or(get(cl, "bytes")) {
        None => float_value(0.0)?,
        Some(b) => float_value(num(b)? / 1e9)?,
    };
    out.push(
        cond("CLEANUP_LIST", "CLEANUP_LIST", level, txt)
            .command(Some(
                disk_cmd.map_or_else(|| "mm cleanup".to_string(), str::to_string),
            ))
            .value(value, json!(10)),
    );
    Ok(())
}

/// `evaluate` with the default names: the shape of `mm_decide::Evaluate` (replay passes it as its evaluator).
pub fn evaluate_default(
    snap: &Map<String, Value>,
    st: &Settings,
    now: f64,
    active: &BTreeSet<String>,
) -> Result<Vec<Condition>, MmError> {
    evaluate(snap, st, now, active, None)
}

/// The `conditions` vector: sorted [name, level] pairs of `evaluate(snap, s, now, set(active))`.
pub fn conditions_vector(input: &Value, st: &Settings) -> Result<Value, MmError> {
    let i = dict(input)?;
    let snap = dict(index(i, "snap")?)?;
    let now = num(index(i, "now")?)?;
    let mut active = BTreeSet::new();
    for k in items(get(i, "active"))? {
        active.insert(s(k));
    }
    let conds = evaluate(snap, st, now, &active, None)?;
    let mut pairs: Vec<(String, String)> = conds.into_iter().map(|c| (c.name, c.level)).collect();
    pairs.sort();
    Ok(Value::Array(
        pairs.into_iter().map(|(n, l)| json!([n, l])).collect(),
    ))
}
