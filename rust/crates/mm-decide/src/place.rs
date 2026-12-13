// SPDX-License-Identifier: Apache-2.0
//! Placement (mmdecide.expected_wait, place, place_fleet, EXIT, GUARD_SKIP).

use crate::alerts::s_pnum;
use crate::pyfmt::{PyNum, arith, cut, fmt_d_value, fmt_f, input_error, py_str, truthy};
use crate::{MmError, Settings};
use serde_json::{Map, Value};

/// `mmdecide.EXIT`: the exit code of each placement answer.
pub const EXIT: [(&str, i32); 4] = [("MACHINE", 0), ("GO", 0), ("POOL", 10), ("WAIT", 20)];

/// `EXIT[place]`.
pub fn exit_code(place: &str) -> Option<i32> {
    EXIT.iter().find(|(p, _)| *p == place).map(|(_, c)| *c)
}

pub const GUARD_SKIP: &str = "skipped (this pool needs no guard round; counts as passed)";

fn text_of(v: Option<&Value>, what: &str) -> Result<String, MmError> {
    match v {
        Some(Value::String(s)) => Ok(s.clone()),
        _ => Err(input_error(format!("{what} is missing or not a text"))),
    }
}

fn obj_or_empty(v: Option<&Value>) -> Map<String, Value> {
    v.and_then(Value::as_object).cloned().unwrap_or_default()
}

fn list_of_maps(v: Option<&Value>) -> Vec<Map<String, Value>> {
    match v {
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_object).cloned().collect(),
        _ => Vec::new(),
    }
}

/// One call in a queue (a busy slot or a waiting ticket): kind, since, mode.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Call {
    /// `b.get("kind") or "other"` reads it: an empty text is "other".
    pub kind: Option<String>,
    pub since: Option<f64>,
    pub mode: Option<String>,
}

impl Call {
    pub fn from_map(d: &Map<String, Value>) -> Call {
        let s = |k: &str| d.get(k).and_then(Value::as_str).map(String::from);
        Call {
            kind: s("kind"),
            since: d.get("since").and_then(arith).filter(|x| *x != 0.0),
            mode: s("mode"),
        }
    }
    fn kind_or_other(&self) -> &str {
        match &self.kind {
            Some(k) if !k.is_empty() => k,
            _ => "other",
        }
    }
    fn wide(&self) -> bool {
        matches!(self.mode.as_deref(), Some("W") | Some("X"))
    }
}

/// A machine's queue: slots, the busy calls and the waiting tickets.
#[derive(Debug, Clone, PartialEq)]
pub struct Queue {
    /// Exact (an int stays an int); 0 when missing or null.
    pub slots: PyNum,
    pub busy: Vec<Call>,
    pub tickets: Vec<Call>,
}

impl Default for Queue {
    fn default() -> Queue {
        Queue {
            slots: PyNum::Int(0),
            busy: Vec::new(),
            tickets: Vec::new(),
        }
    }
}

impl Queue {
    /// From the queue dict; None for a missing, null or empty one (Python `not q`).
    pub fn from_value(v: Option<&Value>) -> Result<Option<Queue>, MmError> {
        let Some(v) = v.filter(|v| truthy(v)) else {
            return Ok(None);
        };
        let d = v
            .as_object()
            .ok_or_else(|| input_error("queue is not an object"))?;
        let slots = match d.get("slots") {
            None | Some(Value::Null) => PyNum::Int(0),
            Some(x) => {
                PyNum::arith(x)?.ok_or_else(|| input_error("queue slots is not a number"))?
            }
        };
        let calls = |k: &str| list_of_maps(d.get(k)).iter().map(Call::from_map).collect();
        Ok(Some(Queue {
            slots,
            busy: calls("busy"),
            tickets: calls("tickets"),
        }))
    }
}

fn median(medians: &Map<String, Value>, kind: &str, default: PyNum) -> Result<PyNum, MmError> {
    match medians.get(kind) {
        None => Ok(default),
        Some(v) => {
            PyNum::arith(v)?.ok_or_else(|| input_error(format!("median of {kind} is not a number")))
        }
    }
}

/// `mmdecide.expected_wait`: minutes until a new shared call starts on a machine (work ahead divided by slots).
/// A result that is not finite (an overflow of huge medians) is E_JSON_NUMBER, never a missing wait (R2b B9).
pub fn expected_wait(
    q: Option<&Queue>,
    medians: &Map<String, Value>,
    default: f64,
    now: f64,
) -> Result<Option<f64>, MmError> {
    expected_wait_at(q, medians, PyNum::Float(default), now)
}

/// `expected_wait` with the default median as an exact Python number.
pub fn expected_wait_at(
    q: Option<&Queue>,
    medians: &Map<String, Value>,
    default: PyNum,
    now: f64,
) -> Result<Option<f64>, MmError> {
    let Some(q) = q.filter(|q| q.slots.truthy()) else {
        return Ok(None);
    };
    let mut ahead = PyNum::Float(0.0);
    for b in &q.busy {
        let typ = median(medians, b.kind_or_other(), default)?;
        let el = PyNum::Float(b.since.map_or(0.0, |since| (now - since) / 60.0));
        let d = typ.minus(el)?;
        // Python max(d, 1.0): d unless 1.0 > d
        ahead = ahead.plus(if PyNum::Float(1.0).gt(d) {
            PyNum::Float(1.0)
        } else {
            d
        })?;
    }
    for t in &q.tickets {
        ahead = ahead.plus(median(medians, t.kind_or_other(), default)?)?;
    }
    let busy = i128::try_from(q.busy.len()).unwrap_or(i128::MAX);
    if q.slots.minus(PyNum::Int(busy))?.gt(PyNum::Int(0)) && q.tickets.is_empty() {
        return Ok(Some(0.0));
    }
    let w = ahead.to_f64() / q.slots.to_f64();
    if !w.is_finite() {
        mm_base::pyjson::float_value(w)?;
    }
    Ok(Some(w))
}

/// A placement request: kind, shards (default 1), wide, agents.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaceRequest {
    pub kind: Option<String>,
    /// As given (Python checks its type in places): default 1.
    pub shards: Value,
    pub wide: bool,
    /// As given; a true value asks for an agent launch.
    pub agents: Value,
}

impl PlaceRequest {
    pub fn from_value(v: &Value) -> Result<PlaceRequest, MmError> {
        let d = v
            .as_object()
            .ok_or_else(|| input_error("req is not an object"))?;
        Ok(PlaceRequest {
            kind: d.get("kind").and_then(Value::as_str).map(String::from),
            shards: d.get("shards").cloned().unwrap_or_else(|| Value::from(1)),
            wide: d.get("wide").is_some_and(truthy),
            agents: d.get("agents").cloned().unwrap_or(Value::Null),
        })
    }
    fn need_kind(&self) -> Result<&str, MmError> {
        self.kind
            .as_deref()
            .ok_or_else(|| input_error("req kind is missing"))
    }
}

/// This machine, as placement sees it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlaceMachine {
    pub id: String,
    pub state: String,
    pub reasons: Vec<String>,
    /// As given (a number or None; shown with `%s`).
    pub free_pct: Value,
    pub queue: Option<Queue>,
    pub medians: Map<String, Value>,
}

impl PlaceMachine {
    pub fn from_value(v: &Value) -> Result<PlaceMachine, MmError> {
        let d = v
            .as_object()
            .ok_or_else(|| input_error("machine is not an object"))?;
        Ok(PlaceMachine {
            id: text_of(d.get("id"), "machine id")?,
            state: text_of(d.get("state"), "machine state")?,
            reasons: d
                .get("reasons")
                .and_then(Value::as_array)
                .map_or_else(Vec::new, |a| a.iter().map(py_str).collect()),
            free_pct: d.get("free_pct").cloned().unwrap_or(Value::Null),
            queue: Queue::from_value(d.get("queue"))?,
            medians: obj_or_empty(d.get("medians")),
        })
    }
}

/// A pool's budget guard: none read yet (None in `Pool::guard`), "skip", or a read `{rc, line}`.
#[derive(Debug, Clone, PartialEq)]
pub enum PoolGuard {
    Skip,
    Read { rc: Value, line: String },
}

/// One CI pool candidate: a GitHub-minutes pool, or a `generic` pool with its own unit.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pool {
    pub id: String,
    pub generic: bool,
    // generic pools
    pub plan_cost: Option<PyNum>,
    pub job_cost: Option<PyNum>,
    pub capacity_left: Option<PyNum>,
    pub reserve: Option<PyNum>,
    pub unit: Value,
    pub source: Value,
    // minutes pools
    pub minutes_left: Option<PyNum>,
    pub minutes_source: Value,
    pub plan_minutes: Option<PyNum>,
    pub job_minutes: Option<PyNum>,
    /// None: absent (github.reserve_minutes applies).
    pub reserve_minutes: Option<Value>,
    pub guard: Option<PoolGuard>,
    pub guard_why: Option<String>,
    pub stop_active: bool,
}

impl Pool {
    pub fn from_value(v: &Value) -> Result<Pool, MmError> {
        let d = v
            .as_object()
            .ok_or_else(|| input_error("a pool is not an object"))?;
        // a number (exact), None when missing or null; another type is an error (Python's arithmetic raises)
        let n = |k: &str| -> Result<Option<PyNum>, MmError> {
            match d.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => PyNum::arith(v)?
                    .map(Some)
                    .ok_or_else(|| input_error(format!("pool {k} is not a number"))),
            }
        };
        let raw = |k: &str| d.get(k).cloned().unwrap_or(Value::Null);
        let guard = match d.get("guard") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s == "skip" => Some(PoolGuard::Skip),
            Some(Value::Object(g)) => Some(PoolGuard::Read {
                rc: g
                    .get("rc")
                    .cloned()
                    .ok_or_else(|| input_error("guard has no rc"))?,
                line: g.get("line").map(py_str).unwrap_or_default(),
            }),
            Some(_) => return Err(input_error("guard is not null, \"skip\" or {rc, line}")),
        };
        Ok(Pool {
            id: text_of(d.get("id"), "pool id")?,
            generic: d.get("generic").is_some_and(truthy),
            plan_cost: n("plan_cost")?,
            job_cost: n("job_cost")?,
            capacity_left: n("capacity_left")?,
            reserve: n("reserve")?,
            unit: raw("unit"),
            source: raw("source"),
            minutes_left: n("minutes_left")?,
            minutes_source: raw("minutes_source"),
            plan_minutes: n("plan_minutes")?,
            job_minutes: n("job_minutes")?,
            reserve_minutes: d.get("reserve_minutes").cloned(),
            guard,
            guard_why: d.get("guard_why").filter(|v| truthy(v)).map(py_str),
            stop_active: d.get("stop_active").is_some_and(truthy),
        })
    }
}

/// A remote machine candidate (place_fleet), already validated by its reader.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RemoteMachine {
    pub id: String,
    pub eligible: bool,
    pub state: Option<String>,
    /// kind -> max shards (as given; only an int counts).
    pub kinds: Map<String, Value>,
    /// As given; only a finite number counts.
    pub wait_minutes: Value,
}

impl RemoteMachine {
    pub fn from_value(v: &Value) -> Result<RemoteMachine, MmError> {
        let d = v
            .as_object()
            .ok_or_else(|| input_error("a remote machine is not an object"))?;
        Ok(RemoteMachine {
            id: d.get("id").map(py_str).unwrap_or_default(),
            eligible: d.get("eligible").is_some_and(truthy),
            state: d.get("state").and_then(Value::as_str).map(String::from),
            kinds: obj_or_empty(d.get("kinds")),
            wait_minutes: d.get("wait_minutes").cloned().unwrap_or(Value::Null),
        })
    }
}

/// The placement context.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlaceContext {
    pub now: f64,
    pub wide_kind: Option<String>,
    /// kind -> why it runs only on a machine (a text).
    pub machine_only: Map<String, Value>,
    /// kind -> max shards in a pool.
    pub pool_kinds: Map<String, Value>,
    pub machine: PlaceMachine,
    pub pools: Vec<Pool>,
    pub machines: Vec<RemoteMachine>,
}

impl PlaceContext {
    pub fn from_value(v: &Value) -> Result<PlaceContext, MmError> {
        let d = v
            .as_object()
            .ok_or_else(|| input_error("ctx is not an object"))?;
        let kinds = d
            .get("kinds")
            .and_then(Value::as_object)
            .ok_or_else(|| input_error("ctx kinds is missing"))?;
        let now = d
            .get("now")
            .and_then(arith)
            .ok_or_else(|| input_error("ctx now is missing"))?;
        let list = |k: &str| match d.get(k) {
            Some(Value::Array(a)) => Ok(a.as_slice()),
            None | Some(Value::Null) => Ok(&[][..]),
            Some(_) => Err(input_error(format!("ctx {k} is not a list"))),
        };
        Ok(PlaceContext {
            now,
            wide_kind: d.get("wide_kind").and_then(Value::as_str).map(String::from),
            machine_only: obj_or_empty(kinds.get("machine_only")),
            pool_kinds: obj_or_empty(kinds.get("pool")),
            machine: PlaceMachine::from_value(
                d.get("machine")
                    .ok_or_else(|| input_error("ctx machine is missing"))?,
            )?,
            pools: list("pools")?
                .iter()
                .map(Pool::from_value)
                .collect::<Result<_, _>>()?,
            machines: list("machines")?
                .iter()
                .map(RemoteMachine::from_value)
                .collect::<Result<_, _>>()?,
        })
    }
}

/// The placement answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceAnswer {
    /// MACHINE, GO, POOL or WAIT; None when `need_guard` is set.
    pub place: Option<String>,
    pub candidate: Option<String>,
    pub reasons: Vec<String>,
    /// A pool id whose guard the caller must read before it calls `place` again.
    pub need_guard: Option<String>,
}

impl PlaceAnswer {
    pub fn to_value(&self) -> Value {
        let o = |x: &Option<String>| x.clone().map_or(Value::Null, Value::from);
        let mut m = Map::new();
        m.insert("place".into(), o(&self.place));
        m.insert("candidate".into(), o(&self.candidate));
        m.insert("reasons".into(), Value::from(self.reasons.clone()));
        m.insert("need_guard".into(), o(&self.need_guard));
        Value::Object(m)
    }
}

fn ans(place: &str, cand: Option<&str>, reasons: Vec<String>) -> PlaceAnswer {
    PlaceAnswer {
        place: Some(place.into()),
        candidate: cand.map(String::from),
        reasons,
        need_guard: None,
    }
}

fn plus(mut out: Vec<String>, more: impl IntoIterator<Item = String>) -> Vec<String> {
    out.extend(more);
    out
}

fn is_int(v: &Value) -> bool {
    mm_base::pyjson::value_is_int(v)
}

fn need(x: Option<PyNum>, k: &str) -> Result<PyNum, MmError> {
    x.ok_or_else(|| input_error(format!("pool {k} is missing or not a number")))
}

fn arith_of(v: &Value, what: &str) -> Result<PyNum, MmError> {
    PyNum::arith(v)?.ok_or_else(|| input_error(format!("{what} is not a number")))
}

/// `mmdecide.place`: placement over this machine and the pool candidates. Budgets, shards and limits are compared
/// as exact Python numbers (R2b B2).
pub fn place(req: &PlaceRequest, ctx: &PlaceContext, s: &Settings) -> Result<PlaceAnswer, MmError> {
    let m = &ctx.machine;
    let st = m.state.as_str();
    let reasons = &m.reasons;
    let out = vec![format!("state {}: {}", st, cut(&reasons.join("; "), 200))];
    if truthy(&req.agents) {
        let n = &req.agents;
        if st == "RED" {
            return Ok(ans(
                "WAIT",
                None,
                plus(
                    out,
                    [format!(
                        "RED: no agent launch now ({} asked)",
                        fmt_d_value(n)?
                    )],
                ),
            ));
        }
        let many = arith_of(n, "agents")?.gt(PyNum::Int(1));
        if st == "AMBER" && many {
            return Ok(ans(
                "WAIT",
                None,
                plus(out, ["AMBER: launch one agent at a time".to_string()]),
            ));
        }
        return Ok(ans(
            "GO",
            Some(&m.id),
            plus(out, [format!("{} agent(s) may start", fmt_d_value(n)?)]),
        ));
    }
    let empty = Queue::default();
    let q = m.queue.as_ref().unwrap_or(&empty);
    if req.wide || Some(req.need_kind()?) == ctx.wide_kind.as_deref() {
        let free = &m.free_pct;
        let mut why: Vec<String> = Vec::new();
        if st == "RED" || st == "AMBER" {
            why.push(format!("state {st}"));
        }
        let wide_free = s_pnum(s, "queue.wide_free_pct")?;
        let low = match free {
            Value::Null => true,
            v => arith_of(v, "free_pct")?.lt(wide_free),
        };
        if low {
            why.push(format!("free {}% < {}%", py_str(free), wide_free.fmt_g()));
        }
        if reasons
            .iter()
            .any(|r| r.contains("swap +") || r.contains("swap grew"))
        {
            why.push("swap is growing".into());
        }
        if q.busy.iter().any(Call::wide) || q.tickets.iter().any(Call::wide) {
            why.push("another wide or exclusive call holds or waits".into());
        }
        if !why.is_empty() {
            return Ok(ans(
                "WAIT",
                None,
                plus(out, [format!("--wide waits: {}", why.join("; "))]),
            ));
        }
        return Ok(ans(
            "MACHINE",
            Some(&m.id),
            plus(
                out,
                [format!(
                    "--wide may start: free {}%, swap flat, no other wide",
                    py_str(free)
                )],
            ),
        ));
    }
    let wait = expected_wait_at(
        m.queue.as_ref(),
        &m.medians,
        s_pnum(s, "queue.default_run_minutes")?,
        ctx.now,
    )?;
    let wtxt = format!(
        "expected wait on {}: {} min",
        m.id,
        wait.map_or_else(|| "?".to_string(), |w| fmt_f(w, 0))
    );
    let kind = req.need_kind()?;
    let Some(pool_max) = ctx.pool_kinds.get(kind) else {
        let why = match ctx.machine_only.get(kind) {
            Some(v) => py_str(v),
            None => format!("kind '{kind}' runs only on a machine"),
        };
        if st == "RED" {
            return Ok(ans("WAIT", None, plus(out, [format!("RED; {why}")])));
        }
        return Ok(ans("MACHINE", Some(&m.id), plus(out, [wtxt, why])));
    };
    let max_wait = s_pnum(s, "queue.placement_max_mac_wait_minutes")?;
    if st != "RED"
        && let Some(w) = wait
        && PyNum::Float(w).le(max_wait)
    {
        return Ok(ans(
            "MACHINE",
            Some(&m.id),
            plus(out, [format!("{wtxt} <= {}", max_wait.fmt_g())]),
        ));
    }
    let pool_max_n = || arith_of(pool_max, "pool max shards");
    let mut no_all: Vec<String> = Vec::new();
    for p in &ctx.pools {
        let shards = &req.shards;
        if p.generic {
            let mut no: Vec<String> = Vec::new();
            if !is_int(shards) || arith_of(shards, "shards")?.lt(PyNum::Int(1)) {
                no_all.push(format!("{}: shards must be a positive integer", p.id));
                continue;
            }
            let sh = arith_of(shards, "shards")?;
            if sh.gt(pool_max_n()?) {
                no_all.push(format!(
                    "{}: {} shards > {}",
                    p.id,
                    fmt_d_value(shards)?,
                    fmt_d_value(pool_max)?
                ));
                continue;
            }
            let worst =
                need(p.plan_cost, "plan_cost")?.plus(sh.times(need(p.job_cost, "job_cost")?)?)?;
            match p.capacity_left {
                None => no.push(format!("capacity left unknown ({})", py_str(&p.source))),
                Some(left) => {
                    let reserve = need(p.reserve, "reserve")?;
                    if left.minus(worst)?.le(reserve) {
                        no.push(format!(
                            "{} left {} - worst case {} <= reserve {}",
                            py_str(&p.unit),
                            left.fmt_g(),
                            worst.fmt_g(),
                            reserve.fmt_g()
                        ));
                    }
                }
            }
            if p.stop_active {
                no.push("GUARD_STOP is active".into());
            }
            if let Some(g) = &p.guard_why {
                no.push(g.clone());
            }
            if !no.is_empty() {
                no_all.push(format!("{}: {}", p.id, no.join("; ")));
                continue;
            }
            let left = need(p.capacity_left, "capacity_left")?;
            return Ok(ans(
                "POOL",
                Some(&p.id),
                plus(
                    out,
                    [
                        wtxt,
                        format!(
                            "{}: {} {} left ({}), worst case {}, reserve {}",
                            p.id,
                            left.fmt_g(),
                            py_str(&p.unit),
                            py_str(&p.source),
                            worst.fmt_g(),
                            need(p.reserve, "reserve")?.fmt_g()
                        ),
                    ],
                ),
            ));
        }
        let sh = arith_of(shards, "shards")?;
        let worst = need(p.plan_minutes, "plan_minutes")?
            .plus(sh.times(need(p.job_minutes, "job_minutes")?)?)?;
        let default_reserve = s_pnum(s, "github.reserve_minutes")?;
        let reserve = match &p.reserve_minutes {
            None => Some(default_reserve),
            Some(v) => PyNum::arith(v)?,
        };
        let reserve_n = || reserve.ok_or_else(|| input_error("reserve_minutes is not a number"));
        let mut no: Vec<String> = Vec::new();
        if sh.gt(pool_max_n()?) {
            no.push(format!(
                "{} shards > {}",
                sh.fmt_d()?,
                fmt_d_value(pool_max)?
            ));
        }
        match p.minutes_left {
            None => no.push(format!(
                "minutes left unknown ({})",
                py_str(&p.minutes_source)
            )),
            Some(left) => {
                if left.minus(worst)?.le(reserve_n()?) {
                    no.push(format!(
                        "minutes left {} - worst case {} <= reserve {}",
                        left.fmt_f(0),
                        worst.fmt_d()?,
                        reserve_n()?.fmt_g()
                    ));
                }
            }
        }
        if p.stop_active {
            no.push("GUARD_STOP is active".into());
        }
        if let Some(g) = &p.guard_why {
            no.push(g.clone());
        }
        if no.is_empty() {
            match &p.guard {
                None => {
                    return Ok(PlaceAnswer {
                        place: None,
                        candidate: None,
                        reasons: out,
                        need_guard: Some(p.id.clone()),
                    });
                }
                Some(PoolGuard::Read { rc, line }) => {
                    let rc_n = PyNum::arith(rc)?;
                    if !rc_n.is_some_and(|r| r.same(PyNum::Int(0))) {
                        // Python: {1: "refused", 2: "cannot read"}.get(rc, "rc=%s" % rc)
                        let word = match rc_n {
                            Some(r) if r.same(PyNum::Int(1)) => "refused".to_string(),
                            Some(r) if r.same(PyNum::Int(2)) => "cannot read".to_string(),
                            _ => format!("rc={}", py_str(rc)),
                        };
                        no.push(format!("guard {}: {}", word, cut(line, 160)));
                    }
                }
                Some(PoolGuard::Skip) => {}
            }
        }
        if no.is_empty() {
            let guard_text = match &p.guard {
                Some(PoolGuard::Read { line, .. }) => cut(line, 160),
                _ => GUARD_SKIP.to_string(),
            };
            return Ok(ans(
                "POOL",
                Some(&p.id),
                plus(
                    out,
                    [
                        wtxt,
                        format!(
                            "{}: {} minutes left ({}), worst case {}, reserve {}",
                            p.id,
                            need(p.minutes_left, "minutes_left")?.fmt_f(0),
                            py_str(&p.minutes_source),
                            worst.fmt_d()?,
                            reserve_n()?.fmt_g()
                        ),
                        format!("guard: {guard_text}"),
                    ],
                ),
            ));
        }
        no_all.push(format!("{}: {}", p.id, no.join("; ")));
    }
    if st == "RED" {
        return Ok(ans(
            "WAIT",
            None,
            plus(out, [format!("RED; no pool: {}", no_all.join(" | "))]),
        ));
    }
    Ok(ans(
        "MACHINE",
        Some(&m.id),
        plus(out, [wtxt, format!("no pool: {}", no_all.join(" | "))]),
    ))
}

/// `mmdecide.place_fleet`: placement with optional, already validated remote machine candidates. A local machine
/// wins equal waits; an eligible fast remote can precede pools, while a pool precedes a remote with a long queue.
pub fn place_fleet(
    req: &PlaceRequest,
    ctx: &PlaceContext,
    s: &Settings,
) -> Result<PlaceAnswer, MmError> {
    let answer = place(req, ctx, s)?;
    if ctx.machines.is_empty() || truthy(&req.agents) || req.wide || req.kind == ctx.wide_kind {
        return Ok(answer);
    }
    let kind = req.need_kind()?;
    let shards = &req.shards;
    let mut best: Option<(&RemoteMachine, PyNum)> = None;
    for machine in &ctx.machines {
        // `_num(wait)`: a finite number (an int of any size that fits a float)
        let wait = match PyNum::of(&machine.wait_minutes) {
            Ok(Some(w)) if w.to_f64().is_finite() => Some(w),
            _ => None,
        };
        let limit = machine.kinds.get(kind);
        let fits = match limit {
            Some(l) if is_int(l) && is_int(shards) => {
                let (sh, l) = (arith_of(shards, "shards")?, arith_of(l, "kind limit")?);
                PyNum::Int(1).le(sh) && sh.le(l)
            }
            _ => false,
        };
        let usable =
            machine.eligible && matches!(machine.state.as_deref(), Some("GREEN") | Some("STEADY"));
        if let Some(w) = wait
            && usable
            && w.ge(PyNum::Int(0))
            && fits
            && best.is_none_or(|(_, b)| w.lt(b))
        {
            best = Some((machine, w));
        }
    }
    let Some((best, best_wait)) = best else {
        return Ok(answer);
    };
    let local = &ctx.machine;
    let local_wait = expected_wait_at(
        local.queue.as_ref(),
        &local.medians,
        s_pnum(s, "queue.default_run_minutes")?,
        ctx.now,
    )?;
    let local_usable = matches!(local.state.as_str(), "GREEN" | "STEADY" | "AMBER");
    if local_usable && local_wait.is_some_and(|w| PyNum::Float(w).le(best_wait)) {
        return Ok(answer);
    }
    let fast_remote = best_wait.le(s_pnum(s, "queue.placement_max_mac_wait_minutes")?);
    if !fast_remote && (answer.need_guard.is_some() || answer.place.as_deref() == Some("POOL")) {
        return Ok(answer);
    }
    Ok(ans(
        "MACHINE",
        Some(&best.id),
        vec![
            format!(
                "remote machine {}: state {}, estimated wait {} min",
                best.id,
                best.state.as_deref().unwrap_or("None"),
                best_wait.fmt_f(1)
            ),
            "fresh remote status; controls remain on that machine".into(),
        ],
    ))
}
