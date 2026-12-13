// SPDX-License-Identifier: Apache-2.0
//! The `mm notify` verbs' logic (`mmnotify.send`, `test`, `run`, `status`): limits, the duplicate memory, the
//! outbox with backoff, the mm alert feed and the crash rule (plan under the lock, ONE state write before any
//! delivery, deliver without the lock, one result write).

use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use mm_base::{MmError, py, pyjson, text};
use serde_json::{Map, Value};

use crate::config::{Config, config, py_int};
use crate::deliver::DeliverResult;
use crate::grants::{find_grant, key_from_file, read_grants, sha256_hex, token_hex};
use crate::render::{Msg, tag_ok};
use crate::state::{
    Audit, Item, Lock, Num, RunLock, State, audit, folder, load_state, new_state, save_state,
};
use crate::{
    BACKOFF_FIRST_S, BACKOFF_MAX_S, DUPLICATE_S, HOUR_MAX, INT_MAX, OUTBOX_KEEP_S, OUTBOX_MAX,
};
use crate::{
    RECENT_MAX, RETRYABLE, RUN_DEADLINE_S, RUN_DELIVERIES, TAGS_MAX, TEXT_MAX, TITLE_MAX, rank,
};

/// `one_line(text, limit)`: a text as it may leave the machine. Bounded at a whole word to
/// min(4 * limit, TEXT_LINE_MAX - len(CUT_MARK)) characters (mmtext.bounded) before masking, so mask() sees every
/// token whole; then masked, white space folded, cleaned, at most limit characters (`...` at a cut).
pub fn one_line(value: &str, limit: usize) -> String {
    let work = i64::try_from(limit.saturating_mul(4)).unwrap_or(i64::MAX);
    let t = text::bounded(value, work);
    let masked = text::mask(&t);
    let t = text::clean(&py::split_ws(&masked).join(" "), "");
    if t.chars().count() <= limit {
        return t;
    }
    // Python t[:limit - 3]: a negative end below limit 3 counts from the end
    let end = i64::try_from(limit).unwrap_or(i64::MAX).saturating_sub(3);
    format!("{}...", py::rstrip(py::slice(&t, None, Some(end)), None))
}

/// `new_id()`: 12 hex digits.
fn new_id() -> Result<String, MmError> {
    token_hex(6)
}

/// `_backoff(tries)`: 30 s, 60 s, 120 s ... at most 15 min (the exponent is capped: tries may be huge).
pub fn backoff(tries: i64) -> i64 {
    let exp = tries.saturating_sub(1).clamp(0, 32);
    let pow = 1i64
        .checked_shl(u32::try_from(exp).unwrap_or(32))
        .unwrap_or(i64::MAX);
    BACKOFF_FIRST_S.saturating_mul(pow).min(BACKOFF_MAX_S)
}

fn off_error(fix: &str) -> MmError {
    MmError::new(
        "E_NOTIFY_OFF",
        "phone notifications are off in this profile",
        fix,
    )
}

fn secret_of(cfg: &Config) -> Result<Option<Map<String, Value>>, MmError> {
    match &cfg.secret_file {
        None => Ok(None),
        Some(p) => crate::secret::read_secret(p, Some(&cfg.service)).map(Some),
    }
}

/// `secret_state(cfg)`: ok, none (no secret_file), missing or bad.
pub fn secret_state(cfg: Option<&Config>) -> &'static str {
    let Some(p) = cfg.and_then(|c| c.secret_file.as_deref()) else {
        return "none";
    };
    if std::fs::symlink_metadata(p).is_err() {
        return "missing";
    }
    match cfg.map(secret_of) {
        Some(Ok(_)) => "ok",
        _ => "bad",
    }
}

/// `mmnotify.deliver`: one delivery. Its MmError (a config problem) goes to the caller; any other failure inside
/// it (a panic) is E_NOTIFY_NET, retryable. The detail is bounded with one_line.
pub fn deliver_one(
    cfg: &Config,
    secret: Option<&Map<String, Value>>,
    msg: &Msg,
) -> Result<DeliverResult, MmError> {
    let map = cfg.to_map();
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        crate::deliver::deliver(&map, secret, msg, cfg.timeout())
    }));
    let r = match r {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => return Err(e),
        Err(_) => {
            return Ok(DeliverResult {
                ok: false,
                status: None,
                error: Some("E_NOTIFY_NET".into()),
                detail: "delivery failed".into(),
            });
        }
    };
    let err = r
        .error
        .filter(|e| ["E_NOTIFY_HTTP", "E_NOTIFY_NET", "E_NOTIFY_REFUSED"].contains(&e.as_str()));
    let ok = r.ok && err.is_none();
    let err = if !ok && err.is_none() {
        Some("E_NOTIFY_NET".to_string())
    } else {
        err
    };
    Ok(DeliverResult {
        ok,
        status: r.status,
        error: err,
        detail: one_line(&r.detail, 120),
    })
}

fn msg_of(item: &Item) -> Msg {
    Msg {
        title: item.title.clone(),
        text: item.text.clone(),
        level: item.level.clone(),
        sender: item.sender.clone(),
        tags: item.tags.clone(),
    }
}

/// `_enqueue`: add item; over OUTBOX_MAX the entry with the oldest first attempt that is not being delivered
/// (`delivering`, and keep) goes, with a `dropped` audit record.
fn enqueue(st: &mut State, item: Item, keep: &[String], audit_out: &mut Vec<Audit>) {
    let mut keep: Vec<String> = keep.to_vec();
    keep.extend(st.delivering.iter().cloned());
    st.queue.push(item);
    while st.queue.len() > OUTBOX_MAX {
        let mut cands: Vec<usize> = st
            .queue
            .iter()
            .enumerate()
            .filter(|(_, x)| !keep.contains(&x.id))
            .map(|(i, _)| i)
            .collect();
        if cands.is_empty() {
            cands.push(st.queue.len().saturating_sub(1));
        }
        let mut best: Option<usize> = None;
        for i in cands {
            let f = st.queue.get(i).map(|x| x.first.f());
            let b = best.and_then(|b| st.queue.get(b)).map(|x| x.first.f());
            if best.is_none() || matches!((f, b), (Some(f), Some(b)) if f < b) {
                best = Some(i);
            }
        }
        let Some(i) = best.filter(|i| *i < st.queue.len()) else {
            break;
        };
        let old = st.queue.remove(i);
        audit_out.push(old.audit("dropped", Some("E_NOTIFY_QUEUE_FULL")));
    }
}

/// `_record_result`: delivered or refused leaves the queue, a retryable failure backs off (or joins the queue).
/// The message's hour event moves to now. from_queue: the item was in the queue when a run selected it, so a
/// failed item that is gone now was evicted meanwhile and is queued again with an extra audit line.
fn record_result(
    st: &mut State,
    item: &Item,
    r: &DeliverResult,
    now: f64,
    audit_out: &mut Vec<Audit>,
    from_queue: bool,
) -> &'static str {
    st.count(&item.id, &item.source, &item.sender, now);
    let pos = st.queue.iter().position(|x| x.id == item.id);
    let status;
    if r.ok {
        status = "delivered";
        st.last_delivery = Some(Num::round3(now));
    } else if r.error.as_deref().is_some_and(|e| RETRYABLE.contains(&e)) {
        let tries = item.tries.saturating_add(1).min(INT_MAX);
        status = if tries == 1 { "queued" } else { "failed" };
        #[allow(clippy::cast_precision_loss)] // at most 900
        let next = Num::round3(now + backoff(tries) as f64);
        let entry = Item {
            tries,
            next,
            error: r.error.clone(),
            ..item.clone()
        };
        match pos {
            Some(p) => {
                if let Some(slot) = st.queue.get_mut(p) {
                    *slot = entry;
                }
            }
            None => {
                let again = entry.audit("queued", Some("E_NOTIFY_REQUEUED"));
                let id = entry.id.clone();
                enqueue(st, entry, &[id], audit_out); // never evicts itself
                if from_queue {
                    audit_out.push(again);
                }
            }
        }
    } else {
        status = "refused";
    }
    if (status == "delivered" || status == "refused")
        && let Some(p) = pos
        && p < st.queue.len()
    {
        st.queue.remove(p);
    }
    audit_out.push(item.audit(status, r.error.as_deref()));
    status
}

fn record(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), v.clone()))
        .collect()
}

fn http_status(r: &DeliverResult) -> String {
    r.status
        .map_or_else(|| "None".to_string(), |s| s.to_string())
}

fn with_detail(r: &DeliverResult) -> String {
    if r.detail.is_empty() {
        String::new()
    } else {
        format!(": {}", r.detail)
    }
}

// ------------------------------------------------------------------------------------------------ send

/// `send(profile, key_file, level, title, text, tags, now)`: one agent message. Returns `{"notify":
/// "delivered"|"queued", "id"}`; errors E_NOTIFY_OFF, E_USAGE, E_NOTIFY_KEY, E_NOTIFY_LEVEL, E_NOTIFY_LIMIT,
/// E_NOTIFY_DUPLICATE, E_NOTIFY_SECRET, E_NOTIFY_REFUSED, E_NOTIFY_STATE.
pub fn send(
    profile: &Map<String, Value>,
    key_file: Option<&str>,
    level: &str,
    title: &str,
    text_in: &str,
    tags: &[String],
    now: Option<f64>,
) -> Result<Map<String, Value>, MmError> {
    let Some(cfg) = config(profile)? else {
        return Err(off_error(
            "ask the owner; [notify] enabled = true (NOTIFY.md)",
        ));
    };
    if rank(level).is_none() {
        return Err(MmError::new(
            "E_USAGE",
            "--level must be quiet, normal or ring",
            "mm notify send --level normal ...",
        ));
    }
    let title = one_line(title, TITLE_MAX);
    if title.is_empty() {
        return Err(MmError::new(
            "E_USAGE",
            "--title is required",
            "mm notify send --level normal --title \"...\"",
        ));
    }
    let text_out = one_line(text_in, TEXT_MAX);
    if tags.len() > TAGS_MAX || tags.iter().any(|t| !tag_ok(t)) {
        return Err(MmError::new(
            "E_USAGE",
            format!("at most {TAGS_MAX} tags, each 1 to 32 of A-Z a-z 0-9 _ -"),
            "mm help",
        ));
    }
    let key = key_from_file(key_file);
    let now = now.unwrap_or_else(mm_base::time::now);
    let (base, mid, secret) = {
        let _lock = Lock::acquire()?;
        let grants = read_grants()?;
        let hit = if key.is_some() {
            find_grant(key.as_deref(), &grants)
        } else {
            None
        };
        let Some((name, g)) = hit else {
            return Err(MmError::new(
                "E_NOTIFY_KEY",
                "no valid notify key (missing, unreadable, not granted or revoked)",
                "ask the owner for a grant: mm notify grant NAME; pass --key-file or MM_NOTIFY_KEY_FILE",
            ));
        };
        let name = name.clone();
        let max_level = g
            .get("max_level")
            .and_then(Value::as_str)
            .unwrap_or("quiet")
            .to_string();
        let per_hour = g.get("per_hour").and_then(py_int).unwrap_or(0);
        if rank(level) > rank(&max_level) {
            return Err(MmError::new(
                "E_NOTIFY_LEVEL",
                format!("level {level} is above this grant's max_level {max_level}"),
                format!("use --level {max_level}, or ask the owner to grant more"),
            ));
        }
        let mut st = load_state()?;
        st.prune(now);
        if st.full() {
            return Err(MmError::new(
                "E_NOTIFY_LIMIT",
                format!(
                    "the notify state is full ({HOUR_MAX} messages in the last hour or {RECENT_MAX} in the last {} s, for all senders)",
                    py::float_repr(DUPLICATE_S).trim_end_matches(".0")
                ),
                "wait; the oldest entries leave after one hour",
            ));
        }
        let mid = new_id()?;
        let t = Num::round3(now);
        let base = Item {
            id: mid.clone(),
            source: "agent".into(),
            sender: name.clone(),
            level: level.into(),
            title: title.clone(),
            text: text_out.clone(),
            tags: tags.to_vec(),
            first: t,
            next: t,
            tries: 0,
            error: None,
        };
        if i128::try_from(st.hour_count("agent", &name)).unwrap_or(i128::MAX) >= per_hour {
            let _ = audit(&[base.audit("limited", Some("E_NOTIFY_LIMIT"))], now);
            return Err(MmError::new(
                "E_NOTIFY_LIMIT",
                format!("grant {name} reached its limit of {per_hour} messages per hour"),
                "wait, or ask the owner to raise --per-hour",
            ));
        }
        let digest = sha256_hex(&pyjson::dumps_default(&serde_json::json!([
            name, title, text_out
        ])));
        if st
            .recent
            .iter()
            .any(|e| e.sender == name && e.digest == digest)
        {
            let _ = audit(&[base.audit("duplicate", Some("E_NOTIFY_DUPLICATE"))], now);
            return Err(MmError::new(
                "E_NOTIFY_DUPLICATE",
                format!(
                    "the same message was sent in the last {} s",
                    py::float_repr(DUPLICATE_S).trim_end_matches(".0")
                ),
                "send it only once; change the title or text when something changed",
            ));
        }
        let secret = secret_of(&cfg)?;
        st.count(&mid, "agent", &name, now); // counted in the same write that accepts it
        st.recent.push(crate::state::Recent {
            id: mid.clone(),
            sender: name,
            digest,
            time: t,
        });
        save_state(&st)?;
        (base, mid, secret)
    };
    let r = match deliver_one(&cfg, secret.as_ref(), &msg_of(&base)) {
        Ok(r) => r,
        Err(e) => {
            // a config problem: the same message may go again once it is fixed
            let _lock = Lock::acquire()?;
            let mut st = load_state()?;
            st.recent.retain(|x| x.id != mid);
            save_state(&st)?;
            return Err(e);
        }
    };
    let (status, problem) = {
        let _lock = Lock::acquire()?;
        let t = mm_base::time::now();
        let mut st = load_state()?;
        st.prune(t);
        let mut out = Vec::new();
        let status = record_result(&mut st, &base, &r, t, &mut out, false);
        if status == "refused" {
            st.recent.retain(|x| x.id != mid); // refused: not a duplicate when sent again
        }
        save_state(&st)?;
        (status, audit(&out, t))
    };
    if status == "refused" {
        return Err(MmError::new(
            "E_NOTIFY_REFUSED",
            format!(
                "the service refused the message (HTTP {}){}",
                http_status(&r),
                with_detail(&r)
            ),
            "ask the owner to check [notify] and the secret file; mm notify test",
        ));
    }
    if let Some(p) = problem {
        return Err(p);
    }
    Ok(record(&[
        ("notify", Value::String(status.into())),
        ("id", Value::String(mid)),
    ]))
}

// ------------------------------------------------------------------------------------------------ test

/// `test(profile, level)`: one test message now; never queued. Returns `{"notify": "delivered", "id"}`.
pub fn test(profile: &Map<String, Value>, level: &str) -> Result<Map<String, Value>, MmError> {
    let Some(cfg) = config(profile)? else {
        return Err(off_error("[notify] enabled = true (NOTIFY.md)"));
    };
    if rank(level).is_none() {
        return Err(MmError::new(
            "E_USAGE",
            "--level must be quiet, normal or ring",
            "mm notify test --level normal",
        ));
    }
    {
        let _lock = Lock::acquire()?;
        load_state()?; // a broken state stops here, before any delivery
    }
    let secret = secret_of(&cfg)?;
    let mid = new_id()?;
    let mach = one_line(&mm_base::profile::machine_id(Some(profile)), 80);
    let item = Item {
        id: mid.clone(),
        source: "mm".into(),
        sender: "mm".into(),
        level: level.into(),
        title: "test".into(),
        text: format!("machine-manager test from {mach}"),
        tags: Vec::new(),
        first: Num::Int(0),
        next: Num::Int(0),
        tries: 0,
        error: None,
    };
    let r = deliver_one(&cfg, secret.as_ref(), &msg_of(&item))?;
    let problem = {
        let _lock = Lock::acquire()?;
        let t = mm_base::time::now();
        let mut st = load_state()?;
        st.prune(t);
        st.count(&item.id, &item.source, &item.sender, t); // not counted when the state is full
        if r.ok {
            st.last_delivery = Some(Num::round3(t));
        }
        save_state(&st)?;
        let status = if r.ok {
            "delivered"
        } else if r.error.as_deref() == Some("E_NOTIFY_REFUSED") {
            "refused"
        } else {
            "failed"
        };
        audit(&[item.audit(status, r.error.as_deref())], t)
    };
    if !r.ok {
        return Err(MmError::new(
            r.error.clone().unwrap_or_else(|| "E_NOTIFY_NET".into()),
            format!(
                "test message not delivered (HTTP {}){}",
                http_status(&r),
                with_detail(&r)
            ),
            "check [notify] url/topic and the secret file (NOTIFY.md)",
        ));
    }
    if let Some(p) = problem {
        return Err(p);
    }
    Ok(record(&[
        ("notify", Value::String("delivered".into())),
        ("id", Value::String(mid)),
    ]))
}

// ------------------------------------------------------------------------------------------------ run

/// One alerts.jsonl record.
pub type AlertRecord = Map<String, Value>;

/// A record's seq as Python compares it (a bool is an int).
fn seq_of(r: &AlertRecord) -> i128 {
    match r.get("seq") {
        Some(Value::Bool(b)) => i128::from(*b),
        Some(v) => py_int(v).unwrap_or(0),
        None => 0,
    }
}

/// `mmcore.read_pushed(after_seq, log_file)` with its default tail of 256 KiB (mm-alerts).
fn read_pushed(after_seq: i64, log_file: &Path) -> Vec<AlertRecord> {
    mm_alerts::display::read_pushed(after_seq, log_file, 256 << 10)
}

/// `_alert_snapshot()`: alerts.jsonl.1 then alerts.jsonl as one snapshot, under state/alerts.lock (the lock the
/// AlertStore holds to append and rotate).
fn alert_snapshot() -> Result<Vec<AlertRecord>, MmError> {
    let log = mm_base::paths::path(&["alerts.jsonl"])?;
    let mut old = log.clone().into_os_string();
    old.push(".1");
    let lock_file = mm_base::paths::path(&["state", "alerts.lock"])?;
    let _lock = match mm_base::fs::Locked::new(&lock_file) {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
            return Err(MmError::new(
                "E_NOTIFY_BUSY",
                "the alert log is locked",
                "try again (the timer runs again soon)",
            ));
        }
        Err(_) => {
            return Err(MmError::new(
                "E_NOTIFY_STATE",
                "cannot lock state/alerts.lock",
                "check the data folder",
            ));
        }
    };
    let mut out = read_pushed(-1, Path::new(&old));
    out.extend(read_pushed(-1, &log));
    Ok(out)
}

/// `alert_sequence(recs)`: the records of the current alert sequence, in append order. A record identical to one
/// already read is skipped; a seq lower than the record before it starts a new sequence; another record with the
/// seq of the one before it is skipped.
pub fn alert_sequence(recs: &[AlertRecord]) -> Vec<AlertRecord> {
    let mut out: Vec<AlertRecord> = Vec::new();
    let mut seen: HashMap<i128, String> = HashMap::new();
    for r in recs {
        let seq = seq_of(r);
        let canon = pyjson::dumps(&Value::Object(r.clone()), &pyjson::DumpOpts::sorted());
        if seen.get(&seq) == Some(&canon) {
            continue;
        }
        match out.last().map(seq_of) {
            Some(last) if seq < last => {
                out.clear();
                seen.clear();
            }
            Some(last) if seq == last => continue,
            _ => {}
        }
        out.push(r.clone());
        seen.insert(seq, canon);
    }
    out
}

/// A record value as Python's `x or default` reads it, then `str(x)`.
fn or_str(r: &AlertRecord, keys: &[&str], default: &str) -> String {
    keys.iter()
        .filter_map(|k| r.get(*k))
        .find(|v| py::truthy(v))
        .map_or_else(|| default.to_string(), py::str_of)
}

/// `_alert_message`: (level, title, text) of one alerts.jsonl record, or None when it is not sent.
fn alert_message(
    rec: &AlertRecord,
    cfg: &Config,
    mid_default: &str,
) -> Option<(String, String, String)> {
    let cleared = rec.get("why").and_then(Value::as_str) == Some("cleared");
    let level = if cleared {
        if !cfg.send_cleared {
            return None;
        }
        "quiet"
    } else {
        let lv = rec.get("level").and_then(Value::as_str)?;
        if !cfg.alert_levels.iter().any(|x| x == lv) {
            return None;
        }
        if cfg.ring_levels.iter().any(|x| x == lv) {
            "ring"
        } else {
            "normal"
        }
    };
    let title = one_line(&or_str(rec, &["name", "key"], "alert"), TITLE_MAX);
    let mach = one_line(&or_str(rec, &["machine_id"], mid_default), 80);
    let tail = format!(" (machine {mach})");
    let body = one_line(
        &or_str(rec, &["text"], ""),
        TEXT_MAX.saturating_sub(tail.chars().count()),
    );
    Some((level.to_string(), title, format!("{body}{tail}")))
}

/// The result of `mm notify run`: the exit code and the record (`notify`, then the counts and `cursor`, in
/// Python's key order; `{"notify": "busy"}` when another run holds run.lock).
#[derive(Debug, Clone, PartialEq)]
pub struct RunOutcome {
    /// 0, or 1 when a delivery failed, was queued, refused or dropped.
    pub rc: i32,
    pub record: Map<String, Value>,
}

#[derive(Default)]
struct Counts {
    delivered: i64,
    queued: i64,
    failed: i64,
    refused: i64,
    suppressed: i64,
    dropped: i64,
}

impl Counts {
    fn bump(&mut self, status: &str) {
        let c = match status {
            "delivered" => &mut self.delivered,
            "queued" => &mut self.queued,
            "failed" => &mut self.failed,
            _ => &mut self.refused,
        };
        *c = c.saturating_add(1);
    }

    fn record(&self, notify: &str, cursor: Value) -> Map<String, Value> {
        record(&[
            ("notify", Value::String(notify.into())),
            ("delivered", Value::from(self.delivered)),
            ("queued", Value::from(self.queued)),
            ("failed", Value::from(self.failed)),
            ("refused", Value::from(self.refused)),
            ("suppressed", Value::from(self.suppressed)),
            ("dropped", Value::from(self.dropped)),
            ("cursor", cursor),
        ])
    }
}

/// `run(profile, now)`: the timer's run under notify/run.lock (NOTIFY.md, crash rule).
pub fn run(profile: &Map<String, Value>, now: Option<f64>) -> Result<RunOutcome, MmError> {
    let counts = Counts::default();
    let Some(cfg) = config(profile)? else {
        return Ok(RunOutcome {
            rc: 0,
            record: counts.record("off", Value::Null),
        });
    };
    let Some(_held) = RunLock::try_acquire()? else {
        return Ok(RunOutcome {
            rc: 0,
            record: record(&[("notify", Value::String("busy".into()))]),
        });
    };
    run_held(&cfg, profile, counts, now)
}

fn run_held(
    cfg: &Config,
    profile: &Map<String, Value>,
    mut counts: Counts,
    now: Option<f64>,
) -> Result<RunOutcome, MmError> {
    let start = Instant::now();
    let now = now.unwrap_or_else(mm_base::time::now);
    let mid_default = mm_base::profile::machine_id(Some(profile));
    let mut out: Vec<Audit> = Vec::new();
    let mut problem;
    let (todo, new, selected, secret, seq) = {
        let _lock = Lock::acquire()?;
        let mut st = load_state()?;
        let secret = secret_of(cfg)?;
        st.prune(now);
        st.delivering.clear(); // run.lock is held: a list left by a run that stopped is stale
        let mut keep = Vec::new();
        let mut todo: Vec<Item> = Vec::new();
        for item in std::mem::take(&mut st.queue) {
            if now - item.first.f() > OUTBOX_KEEP_S {
                out.push(item.audit(
                    "dropped",
                    Some(item.error.as_deref().unwrap_or("E_NOTIFY_EXPIRED")),
                ));
            } else {
                if item.next.f() <= now && todo.len() < RUN_DELIVERIES {
                    todo.push(item.clone());
                }
                keep.push(item);
            }
        }
        st.queue = keep;
        let every = alert_sequence(&alert_snapshot()?);
        let last = every.last().map_or(0, seq_of);
        let (mut seq, recs): (i128, Vec<AlertRecord>) = match st.cursor {
            Some(c) if last >= i128::from(c) => (
                i128::from(c),
                every
                    .into_iter()
                    .filter(|r| seq_of(r) > i128::from(c))
                    .collect(),
            ),
            _ => (last, Vec::new()), // the first run, or a new sequence: start at its last record, send no history
        };
        let mut in_hour = i64::try_from(st.hour_count("mm", "mm")).unwrap_or(i64::MAX);
        let mut suppressed = st.suppressed;
        let mut new: Vec<Item> = Vec::new();
        let t = Num::round3(now);
        let item_for = |level: &str, title: String, body: String| -> Result<Item, MmError> {
            Ok(Item {
                id: new_id()?,
                source: "mm".into(),
                sender: "mm".into(),
                level: level.into(),
                title,
                text: body,
                tags: Vec::new(),
                first: t,
                next: t,
                tries: 0,
                error: None,
            })
        };
        let mut room = i64::try_from(HOUR_MAX.saturating_sub(st.hour.len())).unwrap_or(0);
        if suppressed > 0
            && in_hour < cfg.alerts_per_hour
            && room > 0
            && todo.len() < RUN_DELIVERIES
        {
            new.push(item_for(
                "quiet",
                "alerts suppressed".into(),
                format!(
                    "{suppressed} alerts suppressed (machine {})",
                    one_line(&mid_default, 80)
                ),
            )?);
            in_hour = in_hour.saturating_add(1); // the notice takes one slot
            room = room.saturating_sub(1);
            suppressed = 0;
        }
        for r in &recs {
            if todo.len().saturating_add(new.len()) >= RUN_DELIVERIES {
                break;
            }
            seq = seq_of(r);
            let Some((level, title, body)) = alert_message(r, cfg, &mid_default) else {
                continue;
            };
            let item = item_for(&level, title, body)?;
            if in_hour >= cfg.alerts_per_hour || room <= 0 {
                out.push(item.audit("suppressed", Some("E_NOTIFY_LIMIT")));
                counts.suppressed = counts.suppressed.saturating_add(1);
                suppressed = suppressed.saturating_add(1);
                continue;
            }
            in_hour = in_hour.saturating_add(1);
            room = room.saturating_sub(1);
            new.push(item);
        }
        let selected: Vec<String> = todo
            .iter()
            .chain(new.iter())
            .map(|i| i.id.clone())
            .collect();
        st.delivering = selected.clone(); // every queue writer keeps these until the result write
        for item in &new {
            st.count(&item.id, &item.source, &item.sender, now);
            enqueue(&mut st, item.clone(), &selected, &mut out);
        }
        counts.dropped =
            i64::try_from(out.iter().filter(|x| x.status == "dropped").count()).unwrap_or(i64::MAX);
        // a cursor or count beyond the state's bounds is refused by save_state (E_NOTIFY_STATE), as in Python
        st.cursor = Some(i64::try_from(seq).unwrap_or(i64::MAX));
        st.suppressed = suppressed;
        save_state(&st)?; // (c) the one write: queue, cursor, hour events, suppressed count and delivering together
        problem = audit(&out, now);
        (todo, new, selected, secret, seq)
    };
    let mut results: Vec<(Item, DeliverResult)> = Vec::new();
    for item in todo.iter().chain(new.iter()) {
        if start.elapsed().as_secs_f64() > RUN_DEADLINE_S {
            break;
        }
        match deliver_one(cfg, secret.as_ref(), &msg_of(item)) {
            Ok(r) => results.push((item.clone(), r)),
            Err(e) => {
                problem = Some(e); // a config problem: record what was done, then report it
                break;
            }
        }
    }
    if !selected.is_empty() {
        let _lock = Lock::acquire()?;
        let t = mm_base::time::now();
        let mut st = load_state()?;
        st.prune(t);
        let mut out2 = Vec::new();
        for (item, r) in &results {
            let status = record_result(&mut st, item, r, t, &mut out2, true);
            counts.bump(status);
        }
        st.delivering.clear();
        save_state(&st)?;
        if problem.is_none() {
            problem = audit(&out2, t);
        }
    }
    if let Some(p) = problem {
        return Err(p);
    }
    let rc = i32::from(
        counts.queued > 0 || counts.failed > 0 || counts.refused > 0 || counts.dropped > 0,
    );
    let cursor = i64::try_from(seq).map_or(Value::Null, Value::from);
    Ok(RunOutcome {
        rc,
        record: counts.record("run", cursor),
    })
}

// ------------------------------------------------------------------------------------------------ status

/// `status(profile)`: `{"notify", "service", "host", "secret", "cursor", "queued", "last_delivery", "grants"}`.
/// Reads files only; writes none.
pub fn status(profile: &Map<String, Value>) -> Result<Map<String, Value>, MmError> {
    let cfg = config(profile)?;
    let st = if folder(&[])?.is_dir() {
        load_state()?
    } else {
        new_state()
    };
    let host = cfg
        .as_ref()
        .and_then(|c| crate::url::urlsplit(&c.url).ok())
        .and_then(|p| p.hostname())
        .map_or(Value::Null, Value::String);
    let last = st.last_delivery.map_or(Value::Null, |t| {
        Value::String(mm_base::time::now_local(Some(t.f())))
    });
    Ok(record(&[
        (
            "notify",
            Value::String(if cfg.is_some() { "on" } else { "off" }.into()),
        ),
        (
            "service",
            cfg.as_ref()
                .map_or(Value::Null, |c| Value::String(c.service.clone())),
        ),
        ("host", host),
        ("secret", Value::String(secret_state(cfg.as_ref()).into())),
        ("cursor", st.cursor.map_or(Value::Null, Value::from)),
        ("queued", Value::from(st.queue.len())),
        ("last_delivery", last),
        ("grants", Value::from(read_grants()?.len())),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn backoff_capped() {
        assert_eq!(backoff(0), 30);
        assert_eq!(backoff(1), 30);
        assert_eq!(backoff(2), 60);
        assert_eq!(backoff(3), 120);
        assert_eq!(backoff(6), 900);
        assert_eq!(backoff(INT_MAX), 900);
    }

    #[test]
    fn one_line_rules() {
        assert_eq!(one_line("  a \n b\t", 100), "a b");
        assert_eq!(one_line("x|y", 100), "x?y");
        assert_eq!(one_line(&"word ".repeat(40), 20), "word word word wo...");
    }

    #[test]
    fn sequence() {
        let r = |seq: i64, t: &str| json!({"seq": seq, "text": t}).as_object().cloned().unwrap();
        let seqs = |v: Vec<AlertRecord>| v.iter().map(seq_of).collect::<Vec<_>>();
        assert_eq!(
            seqs(alert_sequence(&[
                r(1, "a"),
                r(2, "b"),
                r(2, "b"),
                r(3, "c")
            ])),
            vec![1, 2, 3]
        );
        assert_eq!(
            seqs(alert_sequence(&[
                r(5, "a"),
                r(6, "b"),
                r(1, "x"),
                r(2, "y")
            ])),
            vec![1, 2]
        );
        assert_eq!(
            seqs(alert_sequence(&[r(1, "a"), r(2, "b"), r(2, "other")])),
            vec![1, 2]
        );
        assert_eq!(
            seqs(alert_sequence(&[
                r(1, "a"),
                r(2, "b"),
                r(1, "a"),
                r(3, "c")
            ])),
            vec![1, 2, 3]
        );
    }
}
