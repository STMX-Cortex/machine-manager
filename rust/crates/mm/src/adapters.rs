// SPDX-License-Identifier: Apache-2.0
//! The verbs over mm-adapters: hook, watch, wait, snapshot.

use std::path::PathBuf;

use mm_adapters::{PoolAdapter, Queue, hook};
use mm_alerts::evidence::{Bundle, EvidenceHost, EvidenceQueue, Proc};
use mm_base::settings::SettingsFile;
use mm_base::{MmError, paths, py};
use mm_read::Runner as _;
use serde_json::{Map, Value};

use crate::cli::{Args, err, obj_or_empty, read_data_json_checked, say, settings, sub_obj};

/// `mm hook --event EVENT`: ad_deliver_claude.hook_process (never an error, exit 0, ends within 0.8 s).
pub fn hook_verb(args: &[String]) -> i32 {
    hook::hook_process(args)
}

/// `mm watch RUN_ID [--note TEXT] [--pool ID]`: an alert when that CI run ends.
pub fn watch(args: &mut Args, profile: &Map<String, Value>) -> Result<i32, MmError> {
    let note = args.opt_or("--note", "")?;
    let ident = args.opt("--pool")?;
    let Some(run_id) = args.first().map(str::to_string) else {
        return Ok(err(
            "E_USAGE",
            "watch needs a run id",
            "mm watch 123456 --note why",
        ));
    };
    // Python: mmadapters.pools(mmcore.load_profile()): the profile as loaded again
    let _ = profile;
    let configured: Vec<PoolAdapter> = mm_adapters::pools(&mm_base::profile::load_profile(None)?)?;
    let selected: Option<&PoolAdapter> = match &ident {
        Some(id) => match configured.iter().find(|p| p.id() == id) {
            Some(p) => Some(p),
            None => {
                return Ok(err(
                    "E_USAGE",
                    &format!("unknown pool {}", py::repr_str(id)),
                    "use a configured pool id",
                ));
            }
        },
        None if configured.len() > 1 => {
            return Ok(err(
                "E_USAGE",
                "watch needs --pool with multiple pools",
                "mm watch <run-id> --pool <id>",
            ));
        }
        None => configured.first(),
    };
    if let Some(p) = selected
        && !p.supports_watch()
    {
        return Ok(err(
            "E_USAGE",
            &format!(
                "pool {} does not support watched runs",
                py::repr_str(p.id())
            ),
            "use watch with a github-gh pool",
        ));
    }
    let scoped = selected.filter(|p| p.scoped()).map(PoolAdapter::id);
    match mm_adapters::ci_github::watch_add(&run_id, &note, mm_base::time::now(), scoped) {
        Ok(()) => {}
        Err(e) if e.code == "E_VALUE" => {
            return Ok(err("E_USAGE", &e.what, "pass the run's number"));
        }
        Err(e) => return Err(e),
    }
    say(&format!("watch={run_id}"));
    Ok(0)
}

/// `mm wait [--min-level attention|action] [--poll S] [--max-seconds S] [--session ID]`: block until an unseen
/// alert (exit 0), a stale supervisor (3), or the time limit (1).
pub fn wait(args: &mut Args, profile: &Map<String, Value>) -> Result<i32, MmError> {
    let min_level = if args.opt_or("--min-level", "attention")? == "action" {
        3
    } else {
        2
    };
    let poll = args.opt_float("--poll", Some(5.0))?.unwrap_or(5.0);
    let max_s = args.opt_float("--max-seconds", Some(0.0))?.unwrap_or(0.0);
    let session = match args.opt("--session")? {
        Some(s) if !s.is_empty() => Some(s),
        _ => mm_adapters::deliver_claude::recipient(&sub_obj(profile, "delivery")),
    };
    let Some(session) = session.filter(|s| !s.is_empty()) else {
        return Ok(err(
            "E_RECIPIENT",
            "no session id",
            "pass --session ID, or correct the profile's recipient_file",
        ));
    };
    let safe: String = session
        .chars()
        .map(|c| if py::is_alnum(c) || c == '-' { c } else { '_' })
        .collect();
    let pidf = paths::path(&["state", &format!("waiter-{safe}.pid")])?;
    mm_base::fs::write_atomic(&pidf, &format!("{}\n", std::process::id())).map_err(|e| {
        MmError::new(
            "E_WRITE",
            format!("cannot write {}: {}", pidf.to_string_lossy(), e.kind()),
            "check the data folder",
        )
    })?;
    let start = std::time::Instant::now();
    loop {
        let mut st = SettingsFile::new(None, None)?;
        let s = st.load(true).cloned();
        let now = mm_base::time::now();
        if let Some(line) = hook::stale_line(s.as_ref(), now)? {
            say(&line);
            return Ok(3);
        }
        let recs: Vec<_> = hook::take_unseen(&session, min_level, now)?
            .into_iter()
            .filter(|r| r.get("why").and_then(Value::as_str) != Some("cleared"))
            .collect();
        if !recs.is_empty() {
            for line in hook::format_alerts(&recs, hook::MAX_LINES) {
                say(&line);
            }
            return Ok(0);
        }
        if max_s != 0.0 && start.elapsed().as_secs_f64() > max_s {
            say(&format!("alerts=none waited_s={}", py::fmt_g(max_s)));
            return Ok(1);
        }
        // Python time.sleep(poll): a negative, NaN or too large poll raises at the first wait
        let Ok(sleep) = std::time::Duration::try_from_secs_f64(poll) else {
            return Err(MmError::new(
                "E_VALUE",
                format!(
                    "--poll {} is not a usable number of seconds",
                    py::float_repr(poll)
                ),
                "pass --poll 5",
            ));
        };
        std::thread::sleep(sleep);
    }
}

/// The machine side of an evidence bundle: mm-read and mm-plat.
#[derive(Debug, Default, Clone, Copy)]
pub struct Host;

impl EvidenceHost for Host {
    fn read_ps(&self) -> Option<Vec<Proc>> {
        mm_read::read_ps(mm_read::plat(), &mm_read::SystemRunner).map(|ps| {
            ps.into_iter()
                .map(|p| Proc {
                    pid: p.pid,
                    ppid: p.ppid,
                    rss_mb: p.rss_mb,
                    cpu: p.cpu,
                    comm: p.comm,
                })
                .collect()
        })
    }

    fn evidence_argvs(&self) -> Vec<Vec<String>> {
        mm_read::plat().evidence_argvs()
    }

    fn run(&self, argv: &[String], timeout_s: f64) -> (Option<i64>, String) {
        let (rc, out) = mm_read::SystemRunner.run(argv, timeout_s);
        (rc.map(i64::from), out)
    }

    fn platform(&self) -> String {
        mm_read::plat().name().to_string()
    }
}

/// The queue adapter's side of an evidence bundle.
#[derive(Debug)]
pub struct QueueSide<'a>(pub &'a Queue);

impl EvidenceQueue for QueueSide<'_> {
    fn sample_log(&self) -> PathBuf {
        self.0.sample_log()
    }

    fn history_log(&self) -> PathBuf {
        self.0.history_log()
    }

    fn read(&self, now: f64) -> Result<Value, String> {
        self.0
            .read(now)
            .map(|r| r.to_value())
            .map_err(|e| py::oserror_text(&e, None))
    }
}

/// `mm snapshot ID`: an evidence bundle for an active alert now.
pub fn snapshot(args: &Args, profile: &Map<String, Value>) -> Result<i32, MmError> {
    let Some(ident) = args.first() else {
        return Ok(err("E_USAGE", "snapshot needs an alert id", "mm alerts"));
    };
    let stt = obj_or_empty(read_data_json_checked(&["alerts-state.json"])?);
    let active = sub_obj(&stt, "active");
    let Some(a) = mm_alerts::find_alert(&active, ident) else {
        say(&format!("alert=none id={ident}"));
        return Ok(1);
    };
    let dl = mm_adapters::delivery(profile)?;
    let s = settings(true)?;
    let queue = mm_adapters::queue(profile)?;
    let mut rec = a.clone();
    rec.insert("seq".into(), a.get("key").cloned().unwrap_or(Value::Null));
    let qside = queue.as_ref().map(QueueSide);
    let usage = dl.as_ref().and_then(|d| d.usage_file());
    let data = paths::data_dir()?;
    let mid = mm_base::profile::machine_id(Some(profile));
    let b = Bundle {
        rec: &rec,
        now: mm_base::time::now(),
        data_dir: &data,
        machine_id: &mid,
        queue: qside.as_ref().map(|q| q as &dyn EvidenceQueue),
        host: &Host,
        slot: None,
        sizes: None,
        usage_file: usage.as_deref(),
    };
    let d = mm_alerts::evidence::bundle(&b, &s)?;
    say(&format!("evidence={}", d.to_string_lossy()));
    Ok(0)
}
