// SPDX-License-Identifier: Apache-2.0
//! `mmsuper.Trim`: the guarded cache trim. It starts only with the cache condition, a drained queue (0 busy,
//! 0 tickets, no live tool by name) for trim.drained_minutes, and actions on. It takes an exclusive queue call itself
//! (the queue adapter's exclusive_argv with the cache trim), then warms the cache with an ordinary shared call
//! (profile trim.warm_argv).

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

use mm_base::{MmError, Settings, py};
use serde_json::{Value, json};

use crate::deps::{Host, Obj, QueueAdapter};
use crate::files::{self, dpath, io_err};
use crate::pure::{f_of, fnum, int_of};

/// The shell wrapper that writes the command's exit status to `$MM_RC_FILE` (the argv stays the positional words).
pub const RC_WRAPPER: &str = "\"$@\"; echo $? > \"$MM_RC_FILE\"";

/// The cache trim.
pub struct Trim {
    pub mid: String,
    q: Option<Arc<dyn QueueAdapter>>,
    cfg: Obj,
    live: Obj,
    /// The cache folder (expanded); empty: no trim.
    pub cache: String,
    host: Arc<dyn Host>,
    /// The cache trim program: this program and `__cachetrim` (Err: this program's path is unknown; the trim then
    /// fails, it never runs another program).
    prefix: Result<Vec<String>, MmError>,
    proc_: Option<Child>,
}

impl std::fmt::Debug for Trim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Trim")
            .field("cache", &self.cache)
            .field("mid", &self.mid)
            .finish_non_exhaustive()
    }
}

/// `str(v)` of a settings value.
fn s_text(s: &Settings, key: &str) -> Result<String, MmError> {
    s.get(key)
        .map(py::str_of)
        .ok_or_else(|| MmError::new("E_SETTINGS", format!("missing setting {key}"), "mm check"))
}

impl Trim {
    pub fn new(
        queue: Option<Arc<dyn QueueAdapter>>,
        cfg: Obj,
        live: Obj,
        mid: &str,
        host: Arc<dyn Host>,
        prefix: Result<Vec<String>, MmError>,
    ) -> Self {
        let cache = match cfg.get("cache") {
            Some(Value::String(c)) => mm_base::paths::expand(c, &[]),
            _ => String::new(),
        };
        Self {
            mid: mid.to_string(),
            q: queue,
            cfg,
            live,
            cache,
            host,
            prefix,
            proc_: None,
        }
    }

    fn rc(phase: &str) -> Option<i64> {
        let f = dpath(&["state", &format!("trim-{phase}.rc")]).ok()?;
        let text = std::fs::read_to_string(f).ok()?;
        py::split_ws(&text).first().and_then(|w| py::parse_int(w))
    }

    fn start(
        &mut self,
        st: &mut Obj,
        phase: &str,
        argv: &[String],
        now: f64,
        env_extra: &[(String, String)],
    ) -> Result<(), MmError> {
        let rcf = dpath(&["state", &format!("trim-{phase}.rc")])?;
        let _ = std::fs::remove_file(&rcf);
        let outf = dpath(&["state", &format!("trim-{phase}.out")])?;
        let out = std::fs::File::create(&outf).map_err(|e| io_err(&outf, &e))?;
        let err = out.try_clone().map_err(|e| io_err(&outf, &e))?;
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(RC_WRAPPER)
            .arg("trim")
            .args(argv)
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err))
            .stdin(Stdio::null())
            .envs(mm_base::paths::env_overrides())
            .env("MM_RC_FILE", &rcf)
            .envs(env_extra.iter().map(|(k, v)| (k, v)));
        mm_sys::set_new_session(&mut cmd);
        let p = cmd.spawn().map_err(|e| io_err(Path::new("/bin/sh"), &e))?;
        st.insert(
            "running".into(),
            json!({"phase": phase, "pid": p.id(), "started": fnum(now)?}),
        );
        self.proc_ = Some(p);
        Ok(())
    }

    /// The trim's argv: the cache trim as an exclusive queue call.
    pub fn trim_argv(&self, s: &Settings, deletes_log: &Path) -> Result<Vec<String>, MmError> {
        let mut cmd = self.prefix.clone()?;
        cmd.extend([
            "--cache".to_string(),
            self.cache.clone(),
            "--age".into(),
            s_text(s, "trim.age_minutes")?,
            "--wait".into(),
            s_text(s, "trim.wait_s")?,
            "--log".into(),
            deletes_log.to_string_lossy().into_owned(),
            "--live".into(),
            files::dumps(&Value::Object(self.live.clone())),
            "--machine".into(),
            self.mid.clone(),
        ]);
        if let Some(m) = self.cfg.get("marker_file").filter(|m| py::truthy(m)) {
            cmd.extend([
                "--marker-file".to_string(),
                py::str_of(m),
                "--marker-text".into(),
                self.cfg
                    .get("marker_text")
                    .map_or_else(String::new, py::str_of),
            ]);
        }
        Ok(match &self.q {
            Some(q) => q.exclusive_argv(&cmd),
            None => cmd,
        })
    }

    /// One tick of the trim. `st` is controller.json's `trim` part. Returns `{"event": [name, level, text]}` and/or
    /// `{"needed_min": m}` for the alerts.
    #[allow(clippy::too_many_arguments)]
    pub fn step(
        &mut self,
        st: &mut Obj,
        now: f64,
        s: &Settings,
        cond: bool,
        drained: bool,
        enabled: bool,
        events: &mut Vec<String>,
        deletes_log: &Path,
    ) -> Result<Obj, MmError> {
        let mut out = Obj::new();
        let Some(q) = self.q.clone() else {
            return Ok(out);
        };
        if self.cache.is_empty() {
            return Ok(out);
        }
        if let Some(run) = st.get("running").filter(|r| py::truthy(r)).cloned() {
            if let Some(p) = self.proc_.as_mut() {
                let _ = p.try_wait();
            }
            let phase = run.get("phase").map_or_else(String::new, py::str_of);
            let rc = Self::rc(&phase);
            let pid = int_of(run.get("pid")).unwrap_or(0);
            if rc.is_none() && self.host.pid_alive(pid) {
                return Ok(out);
            }
            st.shift_remove("running");
            let tail = || dpath(&["state", "trim-trim.out"]).map(|f| tail_line(&f));
            if phase == "trim" {
                if rc == Some(0) {
                    events.push("trim".into());
                    st.insert("last_trim".into(), fnum(now)?);
                    st.insert(
                        "event".into(),
                        json!([
                            "TRIM_DONE",
                            "INFO",
                            format!("cache trim done: {}", tail()?),
                            fnum(now)?
                        ]),
                    );
                    if let Some(Value::Array(warm)) =
                        self.cfg.get("warm_argv").filter(|w| py::truthy(w))
                    {
                        let words: Vec<String> = warm
                            .iter()
                            .map(|x| py::str_of(x).replace("{cache}", &self.cache))
                            .collect();
                        let argv = q.shared_argv(&words);
                        self.start(st, "warm", &argv, now, &[])?;
                    }
                } else {
                    st.insert(
                        "event".into(),
                        json!([
                            "TRIM_REFUSED",
                            "ATTENTION",
                            format!(
                                "cache trim refused or failed (rc={}): {}",
                                crate::pure::opt_int(rc),
                                tail()?
                            ),
                            fnum(now)?
                        ]),
                    );
                }
            } else {
                st.insert("warm_rc".into(), rc.map_or(Value::Null, Value::from));
            }
            return Ok(out);
        }
        if let Some(Value::Array(ev)) = st.get("event")
            && let Some(t) = f_of(ev.get(3))
            && now - t < 3600.0
        {
            out.insert(
                "event".into(),
                Value::Array(ev.iter().take(3).cloned().collect()),
            );
        }
        if !cond {
            st.shift_remove("drained_since");
            st.shift_remove("cond_since");
            return Ok(out);
        }
        if !st.contains_key("cond_since") {
            st.insert("cond_since".into(), fnum(now)?);
        }
        if drained {
            if !st.contains_key("drained_since") {
                st.insert("drained_since".into(), fnum(now)?);
            }
            st.insert("last_drained".into(), fnum(now)?);
        } else {
            st.shift_remove("drained_since");
        }
        let last_drained =
            f_of(st.get("last_drained").or_else(|| st.get("cond_since"))).unwrap_or(now);
        if now - last_drained >= s.num("trim.needed_after_minutes")? * 60.0 {
            out.insert("needed_min".into(), fnum((now - last_drained) / 60.0)?);
        }
        let Some(ds) = f_of(st.get("drained_since")) else {
            return Ok(out);
        };
        if now - ds < s.num("trim.drained_minutes")? * 60.0 {
            return Ok(out);
        }
        if !enabled {
            if now - f_of(st.get("would_logged")).unwrap_or(0.0) >= 3600.0 {
                st.insert("would_logged".into(), fnum(now)?);
                files::append(
                    deletes_log,
                    &format!(
                        "{} WOULD-TRIM rule=trim path={} guard=pass: cache condition, drained {} s (actions off) \
                         machine={} v={}",
                        files::now_local(now)?,
                        mm_base::fs::log_path(&self.cache),
                        py::fmt_f(now - ds, 0),
                        self.mid,
                        mm_base::SCHEMA_VERSION
                    ),
                )?;
            }
            return Ok(out);
        }
        let argv = self.trim_argv(s, deletes_log)?;
        let env = q.exclusive_env();
        self.start(st, "trim", &argv, now, &env)?;
        Ok(out)
    }
}

/// `mmsuper._tail(f)`: the last non-empty line of a file, cut to 200 characters and masked; "" when unreadable.
pub fn tail_line(f: &Path) -> String {
    let Ok(bytes) = std::fs::read(f) else {
        return String::new();
    };
    // open(f, newline="") in text mode: strict UTF-8; a decode error is not an OSError in the Python (it raises)
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = mm_base::text::split_lines(&text)
        .into_iter()
        .map(|l| py::strip(l, None))
        .filter(|l| !l.is_empty())
        .collect();
    lines
        .last()
        .map_or_else(String::new, |l| files::mask(py::slice(l, None, Some(200))))
}
