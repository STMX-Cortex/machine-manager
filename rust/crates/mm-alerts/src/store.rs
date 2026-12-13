// SPDX-License-Identifier: Apache-2.0
//! The alert store (mmcore.AlertStore): current alerts (alerts-state.json) and the pushed log (alerts.jsonl), with
//! dedupe, bands, repeat, clear and ack.
//!
//! `raise_()` is called for every active condition at each evaluation; `finish()` clears keys not raised in that
//! round. Pushed lines carry a sequence number; the hook and `mm wait` keep a cursor on it. The supervisor, the
//! watchdog and the command line share the files: each change reads, decides and writes under
//! `state/alerts.lock`, and the state file is replaced atomically.

use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::base::{
    self, MmError, Settings, WITHHELD_COMMAND, has_controls, level_rank, mask, mask_keep_quotes,
};
use crate::conditions::Condition;
use crate::display::Record;
use crate::pyfmt::{self, input_err};

/// The keys the supervisor's finish() leaves alone (the watchdog's own keys).
pub const DEFAULT_EXCLUDE: [&str; 3] = ["SELF_STALE", "SELF_UNLOADED", "WD:"];

/// alerts.jsonl moves to alerts.jsonl.1 over this size (S1).
pub const LOG_ROTATE_BYTES: u64 = 4 << 20;

/// The clock of a store (Python `clock=time.time`).
pub type Clock = Box<dyn Fn() -> f64 + Send>;

/// mmcore.AlertStore
pub struct AlertStore {
    s: Settings,
    clock: Clock,
    pub mid: String,
    pub state_file: PathBuf,
    pub log_file: PathBuf,
    pub lock_file: PathBuf,
    pub seen: HashSet<String>,
    pub pushed: Vec<Record>,
}

impl std::fmt::Debug for AlertStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AlertStore")
            .field("mid", &self.mid)
            .field("state_file", &self.state_file)
            .field("seen", &self.seen)
            .field("pushed", &self.pushed.len())
            .finish_non_exhaustive()
    }
}

/// `pattern` matches `key`: a pattern ending in ':' is a prefix; any other pattern is one exact key.
fn under(key: &str, pats: &[&str]) -> bool {
    pats.iter().any(|p| {
        if p.ends_with(':') {
            key.starts_with(p)
        } else {
            key == *p
        }
    })
}

fn obj_mut<'a>(
    st: &'a mut Map<String, Value>,
    k: &str,
) -> Result<&'a mut Map<String, Value>, MmError> {
    match st.get_mut(k) {
        Some(Value::Object(m)) => Ok(m),
        Some(other) => Err(input_err(format!(
            "alerts-state {k} is a {}",
            pyfmt::type_name(other)
        ))),
        None => Err(input_err(format!("alerts-state: KeyError: {k}"))),
    }
}

fn text_of(v: Option<&Value>, what: &str) -> Result<String, MmError> {
    match v {
        Some(Value::String(s)) => Ok(s.clone()),
        _ => Err(input_err(format!("alerts-state: {what} is not a text"))),
    }
}

impl AlertStore {
    /// A store over the data folder `data_dir` (Python: `mmcore.path(...)`), for machine id `mid`, with the
    /// system clock.
    pub fn new(s: Settings, data_dir: &Path, mid: impl Into<String>) -> Self {
        Self {
            s,
            clock: Box::new(base::now),
            mid: mid.into(),
            state_file: data_dir.join("alerts-state.json"),
            log_file: data_dir.join("alerts.jsonl"),
            lock_file: data_dir.join("state").join("alerts.lock"),
            seen: HashSet::new(),
            pushed: Vec::new(),
        }
    }

    /// The same store with another clock (tests, the watchdog's fixed `now`).
    #[must_use]
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// The state file, or a fresh state where Python's read_json gives None (no file, not JSON, not UTF-8,
    /// not an object with "active"). A file that Python reads but the port refuses (E_JSON_NUMBER,
    /// E_JSON_UNICODE) is an error: the caller surfaces it, and nothing is appended, removed or saved.
    fn load(&self) -> Result<Map<String, Value>, MmError> {
        let mut st = match mm_base::fs::read_json_checked(&self.state_file)? {
            Some(Value::Object(m)) if m.contains_key("active") => m,
            _ => {
                let mut m = Map::new();
                m.insert("seq".into(), json!(0));
                m.insert("active".into(), json!({}));
                m.insert("acks".into(), json!({}));
                m
            }
        };
        st.insert("machine_id".into(), Value::String(self.mid.clone()));
        st.insert("schema_version".into(), json!(base::SCHEMA_VERSION));
        Ok(st)
    }

    fn save(&self, st: &Map<String, Value>) -> Result<(), MmError> {
        base::write_atomic(
            &self.state_file,
            &base::dumps(&Value::Object(st.clone()), true),
        )
    }

    /// `st["seq"] += 1`, keeping Python's int or float.
    fn next_seq(st: &mut Map<String, Value>) -> Result<Value, MmError> {
        // `st["seq"] += 1`, exact at any size; True + 1 is the int 2; a float stays a float
        let next = match st.get("seq") {
            Some(Value::Bool(b)) => json!(if *b { 2 } else { 1 }),
            Some(Value::Number(n)) if mm_base::pyjson::is_int(n) => pyfmt::int_add1(n)?,
            Some(Value::Number(n)) => {
                let x = mm_base::pyjson::number_to_f64(n)?;
                mm_base::pyjson::float_value(x + 1.0)?
            }
            Some(other) => {
                return Err(input_err(format!(
                    "alerts-state seq is a {}",
                    pyfmt::type_name(other)
                )));
            }
            None => return Err(input_err("alerts-state: KeyError: seq")),
        };
        st.insert("seq".into(), next.clone());
        Ok(next)
    }

    fn append(
        &mut self,
        st: &mut Map<String, Value>,
        record: Map<String, Value>,
    ) -> Result<Record, MmError> {
        // the local time first: a time that cannot be written (E_TIME) stops the append before any change
        let time = base::now_local((self.clock)())?;
        let seq = Self::next_seq(st)?;
        // alerts.jsonl is read by tools (the hook, `mm wait`): every string masked and cleaned (C-23b); the command
        // keeps its own `|`, and one that holds a control character is withheld (C-17)
        let command = record.get("command").cloned().unwrap_or(Value::Null);
        let mut bare = record;
        bare.insert("command".into(), Value::Null);
        let mut rec = match base::clean_obj(&base::mask_obj(&Value::Object(bare))) {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        rec.insert("seq".into(), seq);
        rec.insert("time".into(), Value::String(time));
        rec.insert("machine_id".into(), Value::String(self.mid.clone()));
        rec.insert("schema_version".into(), json!(base::SCHEMA_VERSION));
        let withheld = pyfmt::truthy(&command) && has_controls(&pyfmt::s(&command));
        rec.insert(
            "command".into(),
            if withheld {
                Value::String(WITHHELD_COMMAND.into())
            } else {
                command
            },
        );
        let line = format!("{}\n", base::dumps(&Value::Object(rec.clone()), true));
        // R7 item 2: never a followed link, never a wait on a FIFO; only a regular file with one link is written
        let mut f =
            mm_base::fs::open_log(&self.log_file).map_err(|e| base::io_err(&self.log_file, &e))?;
        f.write_all(line.as_bytes())
            .map_err(|e| base::io_err(&self.log_file, &e))?;
        drop(f);
        // S1: rotation of its own log, only under the same plain-file rule; a refused rotation moves nothing and is
        // no error
        let _ = mm_base::fs::rotate_over(&self.log_file, LOG_ROTATE_BYTES);
        self.pushed.push(rec.clone());
        Ok(rec)
    }

    /// Start one evaluation round.
    pub fn begin(&mut self) {
        self.seen.clear();
        self.pushed.clear();
    }

    /// One active condition (Python `raise_`). value/band: a number and the step that counts as 'worse by one band'.
    pub fn raise_(&mut self, c: &Condition) -> Result<(), MmError> {
        self.seen.insert(c.key.clone());
        let now = (self.clock)();
        // the text masked part by part, so a mask never takes the closing quote of an agent value; a command the
        // mask would change is withheld, never stored half-masked (R5C-4)
        let text = mask_keep_quotes(&c.text);
        let command = match &c.command {
            Value::String(cmd) if !cmd.is_empty() && mask(cmd) != *cmd => {
                Value::String(WITHHELD_COMMAND.into())
            }
            other => other.clone(),
        };
        let mut cond = c.clone();
        cond.text.clone_from(&text);
        cond.command = command.clone();
        cond.investigate = base::mask_obj(&c.investigate);
        let _lock = base::lock(&self.lock_file)?;
        let mut st = self.load()?;
        let entry = match obj_mut(&mut st, "active")?.get(&c.key) {
            None | Some(Value::Null) => None,
            Some(Value::Object(m)) => Some(m.clone()),
            Some(other) => {
                return Err(input_err(format!(
                    "alerts-state entry is a {}",
                    pyfmt::type_name(other)
                )));
            }
        };
        let acked = obj_mut(&mut st, "acks")?.contains_key(&c.key);
        let r = base::alert_raise(entry.as_ref(), acked, &cond, now, &self.s)?;
        if !r.acked {
            obj_mut(&mut st, "acks")?.shift_remove(&c.key);
        }
        if r.push {
            let mut rec = Map::new();
            rec.insert("key".into(), Value::String(c.key.clone()));
            rec.insert("name".into(), Value::String(c.name.clone()));
            rec.insert("level".into(), Value::String(c.level.clone()));
            rec.insert("text".into(), Value::String(text));
            rec.insert("value".into(), c.value.clone());
            rec.insert("command".into(), command);
            rec.insert("investigate".into(), c.investigate.clone());
            rec.insert(
                "why".into(),
                r.why.clone().map_or(Value::Null, Value::String),
            );
            self.append(&mut st, rec)?;
        }
        obj_mut(&mut st, "active")?.insert(c.key.clone(), Value::Object(r.entry));
        self.save(&st)
    }

    fn cleared_record(key: &str, name: &str) -> Map<String, Value> {
        let mut rec = Map::new();
        rec.insert("key".into(), Value::String(key.into()));
        rec.insert("name".into(), Value::String(name.into()));
        rec.insert("level".into(), Value::String("INFO".into()));
        rec.insert("text".into(), Value::String(format!("cleared: {name}")));
        rec.insert("value".into(), Value::Null);
        rec.insert("command".into(), Value::Null);
        rec.insert("investigate".into(), Value::Null);
        rec.insert("why".into(), Value::String("cleared".into()));
        rec
    }

    /// Clear every active key not raised since begin(): only keys under `scope` (if given), never keys under
    /// `exclude` when no scope is given (pass `&DEFAULT_EXCLUDE` for Python's default).
    pub fn finish(&mut self, scope: Option<&[&str]>, exclude: &[&str]) -> Result<(), MmError> {
        let now = (self.clock)();
        let _lock = base::lock(&self.lock_file)?;
        let mut st = self.load()?;
        let keys: Vec<String> = obj_mut(&mut st, "active")?.keys().cloned().collect();
        for key in keys {
            if self.seen.contains(&key) {
                continue;
            }
            match scope {
                Some(pats) if !under(&key, pats) => continue,
                None if under(&key, exclude) => continue,
                _ => {}
            }
            let entry = match obj_mut(&mut st, "active")?.get(&key) {
                Some(Value::Object(m)) => m.clone(),
                Some(other) => {
                    return Err(input_err(format!(
                        "alerts-state entry is a {}",
                        pyfmt::type_name(other)
                    )));
                }
                None => continue,
            };
            let r = base::alert_absent(&entry, now, &self.s)?;
            if !r.clear {
                obj_mut(&mut st, "active")?.insert(key, Value::Object(r.entry));
                continue;
            }
            let cur = obj_mut(&mut st, "active")?.shift_remove(&key);
            obj_mut(&mut st, "acks")?.shift_remove(&key);
            if r.push_cleared {
                let name = text_of(cur.as_ref().and_then(|c| c.get("name")), "name")?;
                self.append(&mut st, Self::cleared_record(&key, &name))?;
            }
        }
        self.save(&st)
    }

    /// Clear one active key now (for example STOPPED at `mm start`); false when it is not active.
    pub fn clear(&mut self, key: &str) -> Result<bool, MmError> {
        let _lock = base::lock(&self.lock_file)?;
        let mut st = self.load()?;
        let Some(cur) = obj_mut(&mut st, "active")?.shift_remove(key) else {
            return Ok(false);
        };
        obj_mut(&mut st, "acks")?.shift_remove(key);
        let level = text_of(cur.get("level"), "level")?;
        let rank = level_rank(&level)?;
        if rank >= 2 {
            let name = text_of(cur.get("name"), "name")?;
            self.append(&mut st, Self::cleared_record(key, &name))?;
        }
        self.save(&st)?;
        Ok(true)
    }

    /// Silence one active alert until it gets worse; false when it is not active.
    pub fn ack(&mut self, key: &str) -> Result<bool, MmError> {
        let _lock = base::lock(&self.lock_file)?;
        let mut st = self.load()?;
        if !obj_mut(&mut st, "active")?.contains_key(key) {
            return Ok(false);
        }
        let t = (self.clock)();
        obj_mut(&mut st, "acks")?.insert(key.into(), mm_base::pyjson::float_value(t)?);
        self.save(&st)?;
        Ok(true)
    }
}
