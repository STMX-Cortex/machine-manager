// SPDX-License-Identifier: Apache-2.0
//! The adapter: the ONLY place that names the APIs under test (mm-jobs C8, mm-super C7, mm-alerts C2, mm-read C5,
//! mm-adapters C9). Each function has the Python name and meaning; every one is wired to its crate.

use mm_base::settings::Settings;
use serde_json::Value;
use std::path::Path;

/// The process list a deletes pass reads (`procs`): None = ps failed.
pub type Procs = Box<dyn FnMut() -> Option<Vec<Value>> + Send>;

/// One finished deletes pass (`mmdelete.Run` after `all()`).
#[derive(Debug, Clone, Default)]
pub struct RunOut {
    pub lines: Vec<String>,
    pub freed: i64,
    pub would: i64,
    pub link_skipped: Vec<String>,
    /// [rule id, error] of each failed rule.
    pub errors: Vec<(String, String)>,
}

/// The arguments of `mmdelete.Run(s, Ctx(cfg, extra, data), enabled, procs=..., live_spec=..., mid=...)`.
pub struct RunArgs<'a> {
    pub s: &'a Settings,
    /// The profile's deletes section: {rules, cleanup, forbidden_parts, protected_roots}.
    pub cfg: &'a Value,
    /// Placeholder values (`extra`): {t}, {user_tmp}, ...
    pub extra: &'a [(&'a str, &'a str)],
    pub data: &'a Path,
    pub enabled: bool,
    pub procs: Procs,
    pub live_spec: &'a Value,
    pub mid: &'a str,
}

impl std::fmt::Debug for RunArgs<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunArgs").field("cfg", self.cfg).finish()
    }
}

pub mod jobs {
    //! mm-jobs (C8): core/mmdelete.py, core/mmrecover.py, core/mmdrill.py, bin/cachetrim.py.
    use super::*;

    // ---- mmdelete

    fn ok<T>(r: Result<T, mm_jobs::JobError>) -> T {
        r.unwrap_or_else(|e| panic!("{}", mm_jobs::error_text(&e)))
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_string()).collect()
    }

    fn pairs(extra: &[(&str, &str)]) -> Vec<(String, String)> {
        extra
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    fn ps(p: &Path) -> String {
        p.to_string_lossy().into_owned()
    }

    /// A process dict of a test (`{pid, ppid, rss_mb, cpu, comm, ...}`) as mm-read's Proc.
    pub fn proc_of(v: &Value) -> mm_jobs::Proc {
        let mut p = mm_jobs::outside::proc_named(
            v["pid"].as_i64().unwrap_or(0),
            v["comm"].as_str().unwrap_or(""),
        );
        p.ppid = v["ppid"].as_i64().unwrap_or(0);
        p.rss_mb = v["rss_mb"].as_f64().unwrap_or(0.0);
        p.cpu = v["cpu"].as_f64().unwrap_or(0.0);
        if let Some(st) = v.get("start_time") {
            p.start_time = Some(st.as_str().map(String::from));
        }
        p.name_alias = v["name_alias"].as_str().map(String::from);
        p.alias_truncated = v["alias_truncated"].as_bool();
        p.name_truncated = v["name_truncated"].as_bool();
        p
    }

    /// `mmdelete.Run(...).all()`; the log goes to `<data>/deletes.log`.
    pub fn run_all(a: RunArgs<'_>) -> RunOut {
        run_all_faulted(a, None)
    }

    /// `run_all` with the rule `fault_rule` failing as if its rule function raised `RuntimeError(message)` (the
    /// Python tests patch `Run.cache_entries`).
    pub fn run_all_with_fault(a: RunArgs<'_>, fault_rule: &str, message: &str) -> RunOut {
        run_all_faulted(a, Some((fault_rule.to_string(), message.to_string())))
    }

    fn run_all_faulted(a: RunArgs<'_>, fault: Option<(String, String)>) -> RunOut {
        let cfg = a.cfg.as_object().cloned().unwrap_or_default();
        let data = ps(a.data);
        let out = &mm_jobs::SYSTEM;
        let ctx = ok(mm_jobs::delete::Ctx::new(
            out,
            cfg,
            &pairs(a.extra),
            Some(&data),
        ));
        let procs = std::sync::Mutex::new(a.procs);
        let opts = mm_jobs::delete::RunOpts {
            enabled: Some(a.enabled),
            procs: Some(Box::new(move || {
                (procs.lock().unwrap())().map(|v| v.iter().map(proc_of).collect())
            })),
            live_spec: a.live_spec.as_object().cloned(),
            log_file: Some(a.data.join("deletes.log")),
            mid: Some(a.mid.to_string()),
            cache_entries_fault: fault,
            ..Default::default()
        };
        let mut r = ok(mm_jobs::delete::Run::new(a.s, &ctx, out, opts));
        let _ = r.all(None); // an error that goes up after the other rules ran: the checks look at the files
        RunOut {
            lines: r.lines.clone(),
            freed: i64::try_from(r.freed).unwrap(),
            would: i64::try_from(r.would).unwrap(),
            link_skipped: r.link_skipped.clone(),
            errors: r
                .errors
                .iter()
                .map(|(id, e)| {
                    (
                        id.as_str().map_or_else(|| id.to_string(), String::from),
                        e.clone(),
                    )
                })
                .collect(),
        }
    }

    /// `mmdelete.cleanup_list(Ctx(cfg, extra, data), now, sizes)`: the items as JSON objects.
    pub fn cleanup_list(
        cfg: &Value,
        extra: &[(&str, &str)],
        data: &Path,
        now: f64,
        sizes: bool,
    ) -> Vec<Value> {
        let out = &mm_jobs::SYSTEM;
        let cfg = cfg.as_object().cloned().unwrap_or_default();
        let ctx = ok(mm_jobs::delete::Ctx::new(
            out,
            cfg,
            &pairs(extra),
            Some(&ps(data)),
        ));
        ok(mm_jobs::delete::cleanup_list(out, &ctx, now, sizes))
            .into_iter()
            .map(Value::Object)
            .collect()
    }

    /// `Run(s, Ctx(cfg, data=data), enabled=False, procs=lambda: [], log_file=log, mid=mid)`, then
    /// `run.log(verb, rule, path, guard=guard)` for each path: the lines written.
    #[allow(clippy::too_many_arguments)]
    pub fn delete_log_lines(
        s: &Settings,
        cfg: &Value,
        data: &Path,
        log: &Path,
        mid: &str,
        verb: &str,
        rule: &str,
        paths: &[String],
        guard: &str,
    ) -> Vec<String> {
        let out = &mm_jobs::SYSTEM;
        let ctx = ok(mm_jobs::delete::Ctx::new(
            out,
            obj_of(cfg),
            &[],
            Some(&ps(data)),
        ));
        let opts = mm_jobs::delete::RunOpts {
            enabled: Some(false),
            procs: Some(Box::new(|| Some(vec![]))),
            log_file: Some(log.to_path_buf()),
            mid: Some(mid.to_string()),
            ..Default::default()
        };
        let mut r = ok(mm_jobs::delete::Run::new(s, &ctx, out, opts));
        for p in paths {
            ok(r.log(verb, rule, p, None, guard, ""));
        }
        r.lines.clone()
    }

    /// `mmdelete.shell_command(argv)`.
    pub fn shell_command(argv: &[&str]) -> String {
        mm_jobs::delete::shell_command(&strs(argv))
    }

    /// `mmdelete.has_marker(c, marker_file, marker_text)`.
    pub fn has_marker(c: &Path, marker_file: Option<&str>, marker_text: Option<&str>) -> bool {
        mm_jobs::delete::has_marker(
            &mm_jobs::SYSTEM,
            &ps(c),
            marker_file,
            marker_text.unwrap_or(""),
        )
    }

    /// `mmdelete.GIT_GUARDS`.
    pub fn git_guards() -> Vec<String> {
        strs(&mm_jobs::delete::GIT_GUARDS)
    }

    /// `mmdelete.link_refusal(p, root)`.
    pub fn link_refusal(p: &Path, root: Option<&Path>) -> Option<String> {
        mm_jobs::delete::link_refusal(&ps(p), root.map(ps).as_deref())
    }

    /// bin/cachetrim.py (`exe`: the test bin running mm-jobs' cachetrim::main) run as an exclusive call of the
    /// fixture queue (`Queue.exclusive_argv` + `exclusive_env`): (exit code, stdout). Arguments as its flags: --cache --age --wait --poll --log --live --machine
    /// --marker-file --marker-text.
    #[allow(clippy::too_many_arguments)]
    pub fn cachetrim_via_queue(
        exe: &Path,
        queue_cfg: &Value,
        cache: &Path,
        age: &str,
        wait: &str,
        poll: &str,
        log: &Path,
        live: &Value,
        machine: &str,
        marker_file: &str,
        marker_text: &str,
    ) -> (i32, String) {
        let qa = mm_adapters::queue_fifo::Queue::new(&obj_of(queue_cfg))
            .unwrap_or_else(|e| panic!("{e}"));
        let live = mm_base::pyjson::dumps_default(live);
        let cmd = strs(&[
            &ps(exe),
            "--cache",
            &ps(cache),
            "--age",
            age,
            "--wait",
            wait,
            "--poll",
            poll,
            "--log",
            &ps(log),
            "--live",
            &live,
            "--machine",
            machine,
            "--marker-file",
            marker_file,
            "--marker-text",
            marker_text,
        ]);
        let argv = qa.exclusive_argv(&cmd);
        let mut c = std::process::Command::new(&argv[0]);
        c.args(&argv[1..])
            .envs(mm_base::paths::env_overrides())
            .stdin(std::process::Stdio::null());
        for (k, v) in qa.exclusive_env() {
            c.env(k, v.as_str().map_or_else(|| v.to_string(), String::from));
        }
        let out = c.output().unwrap();
        eprint!("{}", String::from_utf8_lossy(&out.stderr)); // shown with a failing test, as Python's r.stderr
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    }

    // ---- mmrecover (the data folder from MM_DATA)

    use mm_jobs::recover as rc;

    fn obj_of(v: &Value) -> serde_json::Map<String, Value> {
        v.as_object().cloned().unwrap_or_default()
    }

    /// `mmrecover.start_time(pid)`.
    pub fn start_time(pid: u32) -> Option<String> {
        rc::start_time(&mm_jobs::SYSTEM, i64::from(pid))
    }
    /// `mmrecover.read_paused()`: {pid: start time}.
    pub fn read_paused() -> serde_json::Map<String, Value> {
        ok(rc::read_paused())
    }
    /// `mmrecover.add_paused(entries)`.
    pub fn add_paused(entries: &[(String, Value)]) {
        ok(rc::add_paused(&entries.iter().cloned().collect()))
    }
    /// `mmrecover.drop_paused(pids)`.
    pub fn drop_paused(pids: &[u32]) {
        let keys: Vec<String> = pids.iter().map(u32::to_string).collect();
        ok(rc::drop_paused(&keys))
    }
    /// `mmrecover.resume_paused(why, now, legacy)`: the pids continued.
    pub fn resume_paused(why: &str, now: Option<f64>, legacy: Option<&Value>) -> Vec<u32> {
        let legacy = legacy.map(obj_of);
        ok(rc::resume_paused(
            &mm_jobs::SYSTEM,
            why,
            now,
            legacy.as_ref(),
        ))
        .into_iter()
        .map(|p| u32::try_from(p).unwrap())
        .collect()
    }
    /// `mmrecover.signal_process(pid, expected, sig)` with a raw signal number: Err("ValueError: ...") for a
    /// refused signal, Err("ProcessLookupError: ...") for a changed identity, Err(other) for an OSError.
    /// mm-jobs takes a `Sig` (Stop or Cont only), so any other number cannot reach it: the Rust type is the refusal
    /// (NOT-PORTED.md); this adapter reports it as the Python's ValueError.
    pub fn signal_process(pid: u32, expected: &str, sig: i32) -> Result<(), String> {
        let s = if sig == mm_jobs::Sig::Stop.raw() {
            mm_jobs::Sig::Stop
        } else if sig == mm_jobs::Sig::Cont.raw() {
            mm_jobs::Sig::Cont
        } else {
            return Err(
                "ValueError: only pause and resume signals are permitted (mm_jobs::Sig)".into(),
            );
        };
        rc::signal_process(&mm_jobs::SYSTEM, i64::from(pid), &Value::from(expected), s)
            .map_err(|e| mm_jobs::error_text(&e))
    }
    /// The Linux backend's `mmplat_linux.signal_process(pid, expected, sig)` (the same refusal rule).
    pub fn signal_process_linux(pid: u32, expected: &str, sig: i32) -> Result<(), String> {
        mm_plat::backend_for(mm_plat::Platform::Linux)
            .signal_process(i64::from(pid), expected, sig)
            .map_err(|e| match e {
                mm_plat::SignalError::NotPermitted => format!("ValueError: {e}"),
                mm_plat::SignalError::Os(_) => format!("OSError: {e}"),
            })
    }
    /// `mmrecover.note_start(now, s)`: (crash_loop result as JSON, unclean, the previous run record).
    pub fn note_start(now: f64, s: &Settings) -> (Value, bool, Value) {
        let n = ok(rc::note_start(&mm_jobs::SYSTEM, now, s));
        (
            n.crash_loop.to_value(),
            n.unclean,
            n.prev.unwrap_or(Value::Null),
        )
    }
    /// `mmrecover.note_clean_exit()`.
    pub fn note_clean_exit() {
        ok(rc::note_clean_exit(&mm_jobs::SYSTEM))
    }
    /// `mmrecover.note_loaded(now)`.
    pub fn note_loaded(now: f64) {
        ok(rc::note_loaded(now))
    }
    /// `mmrecover.start_ref(now)`.
    pub fn start_ref(now: f64) -> Option<f64> {
        ok(rc::start_ref(now))
    }
    /// `mmrecover.starting_status(now, mid)`.
    pub fn starting_status(now: f64, mid: Option<&str>) {
        ok(rc::starting_status(&mm_jobs::SYSTEM, now, mid))
    }
    /// `mmrecover.enter_safe(reason, now, mid)`: the record.
    pub fn enter_safe(reason: &str, now: f64) -> Value {
        Value::Object(ok(rc::enter_safe(reason, now, None)))
    }
    /// `mmrecover.mark_safe_slot_write(text)`.
    pub fn mark_safe_slot_write(text: &str) {
        ok(rc::mark_safe_slot_write(text))
    }
    /// `mmrecover.clear_safe(why)`: the record that was on.
    pub fn clear_safe(why: &str) -> Option<Value> {
        ok(rc::clear_safe(why)).map(Value::Object)
    }
    /// `mmrecover.boot_time()`.
    pub fn boot_time() -> Option<f64> {
        rc::boot_time(&mm_jobs::SYSTEM)
    }
    /// `mmrecover.panic_names(folder)`.
    pub fn panic_names(folder: Option<&Path>) -> Option<Vec<String>> {
        rc::panic_names(&mm_jobs::SYSTEM, folder)
    }
    /// `mmrecover.missing_jobs(expected)`.
    pub fn missing_jobs(expected: &Value) -> Vec<String> {
        rc::missing_jobs(
            &mm_jobs::SYSTEM,
            expected.as_array().map_or(&[][..], Vec::as_slice),
        )
    }
    /// `mmrecover.save_boot(rec)`.
    pub fn save_boot(rec: &Value) {
        ok(rc::save_boot(&obj_of(rec)))
    }
    /// `mmrecover.boot_record()`.
    pub fn boot_record() -> Option<Value> {
        ok(rc::boot_record())
    }
    /// `mmrecover.stamp_watchdog(now)`.
    pub fn stamp_watchdog(now: f64) {
        ok(rc::stamp_watchdog(now))
    }
    /// `mmrecover.watchdog_age(now)`.
    pub fn watchdog_age(now: f64) -> Option<f64> {
        ok(rc::watchdog_age(now))
    }
    /// `mmrecover.ping(url, timeout)`.
    pub fn ping(url: &str, timeout: f64) -> String {
        rc::ping(url, timeout)
    }
    /// `mmrecover.data_facts()`: (writable, free MB).
    pub fn data_facts() -> (bool, Option<f64>) {
        ok(rc::data_facts())
    }

    // ---- mmdrill

    /// The drill's memory holder (`mmdrill.Child` or a test's fake): grow(mb) -> MB held; release().
    pub trait DrillChild: Send {
        fn grow(&mut self, mb: i64) -> Result<i64, DrillFault>;
        fn release(&mut self);
    }

    /// How a fake child's grow ends: an error (Python `RuntimeError(text)`) or Ctrl-C (`KeyboardInterrupt`).
    #[derive(Debug, Clone, PartialEq)]
    pub enum DrillFault {
        Error(String),
        Interrupt,
    }

    /// The injected parts of `mmdrill.run(profile, s, queue, ...)`.
    pub struct DrillArgs<'a> {
        pub profile: &'a serde_json::Map<String, Value>,
        pub s: &'a Settings,
        /// The queue section of the profile (the fixture queue), or None (no queue check).
        pub queue: Option<&'a Value>,
        pub step_mb: i64,
        pub settle_s: f64,
        pub time_limit_s: f64,
        pub reader: Box<dyn FnMut(f64) -> serde_json::Map<String, Value> + 'a>,
        pub child_factory: Box<dyn FnMut() -> Box<dyn DrillChild> + 'a>,
        pub clock: Box<dyn FnMut() -> f64 + 'a>,
        pub sleep: Box<dyn FnMut(f64) + 'a>,
        pub total: f64,
        pub after_s: f64,
        /// The hook-path probe: the alert records a probe session reads; Err = the probe failed.
        pub probe: Box<dyn FnMut() -> Result<Vec<Value>, String> + 'a>,
    }

    impl std::fmt::Debug for DrillArgs<'_> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("DrillArgs")
                .field("step_mb", &self.step_mb)
                .finish()
        }
    }

    /// The adapter's bridge from a test's DrillChild to mm-jobs' Holder. A fake's Ctrl-C (`DrillFault::Interrupt`)
    /// sets the drill's `interrupted` flag (the Rust CLI's SIGINT handler does the same) and keeps the MB held; the
    /// drill stops at its next check. A fake's error is the Python `RuntimeError(text)`.
    struct Bridge {
        c: Box<dyn DrillChild>,
        held: i64,
        flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl mm_jobs::drill::Holder for Bridge {
        fn grow(&mut self, mb: i64) -> Result<i64, mm_jobs::JobError> {
            match self.c.grow(mb) {
                Ok(h) => {
                    self.held = h;
                    Ok(h)
                }
                Err(DrillFault::Error(t)) => Err(mm_jobs::JobError::new("RuntimeError", t)),
                Err(DrillFault::Interrupt) => {
                    self.flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    Ok(self.held)
                }
            }
        }
        fn release(&mut self) {
            self.c.release();
        }
    }

    /// `mmdrill.run(...)`: the result record ({"refused": line} on a refusal; else with "file").
    pub fn drill_run(a: DrillArgs<'_>) -> Value {
        let DrillArgs {
            profile,
            s,
            queue,
            step_mb,
            settle_s,
            time_limit_s,
            mut reader,
            mut child_factory,
            clock,
            sleep,
            total,
            after_s,
            mut probe,
        } = a;
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let q = queue.map(|cfg| ok_mm(mm_adapters::queue_fifo::Queue::new(&obj_of(cfg))));
        let qread = q.as_ref().map(|q| {
            move |now: f64| -> Result<serde_json::Map<String, Value>, mm_jobs::JobError> {
                q.read(now)
                    .map(|r| obj_of(&r.to_value()))
                    .map_err(|e| mm_jobs::JobError::os(&e, None))
            }
        });
        let opts = mm_jobs::drill::DrillOpts {
            step_mb,
            settle_s,
            time_limit_s: serde_json::Number::from_f64(time_limit_s).unwrap(),
            after_s,
            total: Some(total),
        };
        let log = mm_base::paths::path(&["alerts.jsonl"]).unwrap();
        let flag_ref = flag.clone();
        let hooks = mm_jobs::drill::DrillHooks {
            reader: Box::new(move |t| Ok(reader(t))),
            child_factory: Box::new(move || {
                Ok(Box::new(Bridge {
                    c: child_factory(),
                    held: 0,
                    flag: flag_ref.clone(),
                }) as Box<dyn mm_jobs::drill::Holder>)
            }),
            clock,
            sleep,
            pushed: Box::new(move || {
                Ok(mm_alerts::display::read_pushed(
                    0,
                    &log,
                    mm_alerts::display::READ_PUSHED_MAX_BYTES,
                )
                .into_iter()
                .map(Value::Object)
                .collect())
            }),
            probe: Box::new(move |_start| {
                probe().map_err(|e| mm_jobs::JobError::new("RuntimeError", e))
            }),
            interrupted: &flag,
        };
        let qr: Option<&mm_jobs::drill::QueueRead<'_>> =
            qread.as_ref().map(|f| f as &mm_jobs::drill::QueueRead<'_>);
        Value::Object(ok(mm_jobs::drill::run(
            profile,
            s,
            qr,
            &opts,
            &mm_jobs::SYSTEM,
            hooks,
        )))
    }

    fn ok_mm<T>(r: Result<T, mm_base::MmError>) -> T {
        r.unwrap_or_else(|e| panic!("{e}"))
    }

    /// `mmdrill.fill(mb)`.
    pub fn drill_fill(mb: usize) -> Vec<u8> {
        ok(mm_jobs::drill::fill(mb))
    }

    struct RealChild(mm_jobs::drill::Child);

    impl DrillChild for RealChild {
        fn grow(&mut self, mb: i64) -> Result<i64, DrillFault> {
            mm_jobs::drill::Holder::grow(&mut self.0, mb)
                .map_err(|e| DrillFault::Error(mm_jobs::error_text(&e)))
        }
        fn release(&mut self) {
            mm_jobs::drill::Holder::release(&mut self.0);
        }
    }

    /// `mmdrill.Child()`: the real memory holder (mm-jobs' Child running `exe`, which runs `drill::child_main`),
    /// and its pid (the one child of this process that runs `exe`).
    pub fn drill_real_child(exe: &Path) -> (Box<dyn DrillChild>, u32) {
        let c = ok(mm_jobs::drill::Child::spawn(&[ps(exe)]));
        let me = std::process::id().to_string();
        let name = exe.file_name().unwrap().to_string_lossy().into_owned();
        // Linux ps prints at most 15 characters of comm (TASK_COMM_LEN); macOS prints the whole path.
        let short: String = name.chars().take(15).collect();
        let out = std::process::Command::new("/bin/ps")
            .args(["-A", "-o", "pid=,ppid=,comm="])
            .output()
            .unwrap();
        let pid = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let w: Vec<&str> = l.split_whitespace().collect();
                (w.len() >= 3 && w[1] == me && {
                    let comm = w[2..].join(" ");
                    comm.ends_with(&name) || comm == short
                })
                .then(|| w[0].parse().ok())?
            })
            .next()
            .unwrap_or_else(|| panic!("no child running {name}"));
        (Box::new(RealChild(c)), pid)
    }

    /// `mmdrill.STATUS_FRESH_S`.
    pub fn drill_status_fresh_s() -> f64 {
        mm_jobs::drill::STATUS_FRESH_S
    }
}

pub mod read {
    //! mm-read (C5): core/mmread.py.
    use super::*;

    /// `mmread.read_ps()`: [{pid, ppid, rss_mb, cpu, comm}], or None.
    pub fn parse_kernel_line(line: &str) -> Option<Value> {
        mm_read::parse_kernel_line(line)
    }

    /// `mmread.live_named(procs, spec)`: the live tool runs (the spec compiled by mm-jobs' `live_spec`).
    pub fn live_named(procs: &[Value], spec: &Value) -> Vec<Value> {
        let sp = mm_jobs::outside::live_spec(spec.as_object().unwrap())
            .unwrap_or_else(|e| panic!("{}", mm_jobs::error_text(&e)));
        let ps: Vec<mm_read::Proc> = procs.iter().map(super::jobs::proc_of).collect();
        mm_read::live_named(&ps, &sp)
            .iter()
            .map(mm_read::Proc::to_value)
            .collect()
    }

    /// `mmread.parse_ps(text)`.
    pub fn parse_ps(text: &str) -> Vec<Value> {
        mm_read::parse_ps(text)
            .iter()
            .map(mm_read::Proc::to_value)
            .collect()
    }

    /// `mmread.read_ps()`.
    pub fn read_ps() -> Option<Vec<Value>> {
        mm_read::read_ps(mm_read::plat(), &mm_read::SystemRunner)
            .map(|ps| ps.iter().map(mm_read::Proc::to_value).collect())
    }
}

pub mod alerts {
    //! mm-alerts (C2): the AlertStore of core/mmcore.py.
    use super::*;

    /// `st = AlertStore(s, clock); st.begin(); st.raise_(key, name, level, text)` in the data folder.
    /// `st = AlertStore(s); st.begin(); st.raise_(...)` for each (key, name, level, text), with the system clock.
    pub fn raise_many(s: &Settings, conds: &[(&str, &str, &str, &str)]) {
        let data = mm_base::paths::data_dir().unwrap();
        let prof = mm_base::profile::load_profile(None).unwrap();
        let mid = mm_base::profile::machine_id(Some(&prof));
        let mut st = mm_alerts::AlertStore::new(s.clone(), &data, mid);
        st.begin();
        for (key, name, level, text) in conds {
            st.raise_(&mm_alerts::Condition::new(key, name, level, text))
                .unwrap();
        }
    }

    /// `mmalerts.evaluate(snap, s, now)`: the condition dicts.
    pub fn evaluate(snap: &Value, s: &Settings, now: f64) -> Vec<Value> {
        let active = std::collections::BTreeSet::new();
        match mm_alerts::evaluate(snap.as_object().unwrap(), s, now, &active, None) {
            Ok(conds) => conds.iter().map(mm_alerts::Condition::to_value).collect(),
            Err(e) => panic!("mmalerts.evaluate raised: {e}"),
        }
    }

    /// `mmcore.alert_line(rec)`.
    pub fn alert_line(rec: &Value) -> String {
        mm_alerts::alert_line(rec.as_object().unwrap(), mm_alerts::LINE_MAX)
    }

    /// `mmcore.display_id(rec)`.
    pub fn display_id(rec: &Value) -> String {
        mm_alerts::display_id(rec.as_object().unwrap())
    }

    /// `mmschema.validate(v, mmschema.load(name))`: the problems.
    pub fn schema_problems(v: &Value, name: &str) -> Vec<String> {
        let schema =
            mm_alerts::schema::load_from(&crate::code_dir().join("schemas"), name).unwrap();
        mm_alerts::schema::validate(v, &schema).unwrap()
    }

    /// The store's `raise_` of a full condition dict (key, name, level, text, value, band, worse, command,
    /// investigate), then `finish(scope_prefixes=None)` when `finish` is set.
    pub fn store_conditions(s: &Settings, mid: &str, conds: &[Value], finish: bool) {
        let data = mm_base::paths::data_dir().unwrap();
        let mut st = mm_alerts::AlertStore::new(s.clone(), &data, mid);
        st.begin();
        for c in conds {
            st.raise_(&mm_alerts::Condition::from_value(c).unwrap())
                .unwrap();
        }
        if finish {
            st.finish(None, &mm_alerts::DEFAULT_EXCLUDE).unwrap();
        }
    }

    /// The live machine with a test's process list (the Python patches `mmread.read_ps`).
    struct HostWithPs(Vec<mm_alerts::evidence::Proc>);

    impl mm_alerts::evidence::EvidenceHost for HostWithPs {
        fn read_ps(&self) -> Option<Vec<mm_alerts::evidence::Proc>> {
            Some(self.0.clone())
        }
        fn evidence_argvs(&self) -> Vec<Vec<String>> {
            mm_alerts::evidence::EvidenceHost::evidence_argvs(&LiveHost)
        }
        fn run(&self, argv: &[String], timeout_s: f64) -> (Option<i64>, String) {
            mm_alerts::evidence::EvidenceHost::run(&LiveHost, argv, timeout_s)
        }
        fn platform(&self) -> String {
            mm_alerts::evidence::EvidenceHost::platform(&LiveHost)
        }
    }

    /// The live machine for a bundle: what core/mmevidence.py calls directly (`mmread.read_ps`,
    /// `mmread.plat.EVIDENCE_ARGVS`, `mmread.run`, `mmplat.PLATFORM`).
    struct LiveHost;

    impl mm_alerts::evidence::EvidenceHost for LiveHost {
        fn read_ps(&self) -> Option<Vec<mm_alerts::evidence::Proc>> {
            mm_read::read_ps(mm_read::plat(), &mm_read::SystemRunner).map(|ps| {
                ps.into_iter()
                    .map(|p| mm_alerts::evidence::Proc {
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
            mm_plat::backend().evidence_argvs()
        }
        fn run(&self, argv: &[String], timeout_s: f64) -> (Option<i64>, String) {
            let (rc, out) = mm_read::run(argv, timeout_s, None);
            (rc.map(i64::from), out)
        }
        fn platform(&self) -> String {
            mm_plat::platform().name().to_string()
        }
    }

    /// The mm-adapters queue (`ad_queue_fifo.Queue`) as the bundle's queue.
    struct BundleQueue(mm_adapters::queue_fifo::Queue);

    impl mm_alerts::evidence::EvidenceQueue for BundleQueue {
        fn sample_log(&self) -> std::path::PathBuf {
            self.0.sample_log()
        }
        fn history_log(&self) -> std::path::PathBuf {
            self.0.history_log()
        }
        fn read(&self, now: f64) -> Result<Value, String> {
            self.0
                .read(now)
                .map(|r| r.to_value())
                .map_err(|e| mm_jobs::JobError::os(&e, None).msg)
        }
    }

    /// `mmevidence.bundle(rec, s, now, ad_queue_fifo.Queue({"dir": q}))`: the bundle folder (the queue is the
    /// mm-adapters queue; the host is the live one; slot, extra and usage_file as the Python defaults).
    pub fn bundle(
        rec: &Value,
        s: &Settings,
        now: f64,
        queue_dir: Option<&Path>,
    ) -> std::path::PathBuf {
        bundle_on(rec, s, now, queue_dir, &LiveHost)
    }

    /// `bundle` with `mmread.read_ps` replaced by a test's list of {pid, ppid, rss_mb, cpu, comm}.
    pub fn bundle_with_ps(
        rec: &Value,
        s: &Settings,
        now: f64,
        queue_dir: Option<&Path>,
        procs: &[Value],
    ) -> std::path::PathBuf {
        let ps = procs
            .iter()
            .map(|p| mm_alerts::evidence::Proc {
                pid: p["pid"].as_i64().unwrap(),
                ppid: p["ppid"].as_i64().unwrap(),
                rss_mb: p["rss_mb"].as_f64().unwrap(),
                cpu: p["cpu"].as_f64().unwrap(),
                comm: p["comm"].as_str().unwrap().to_string(),
            })
            .collect();
        bundle_on(rec, s, now, queue_dir, &HostWithPs(ps))
    }

    fn bundle_on(
        rec: &Value,
        s: &Settings,
        now: f64,
        queue_dir: Option<&Path>,
        host: &dyn mm_alerts::evidence::EvidenceHost,
    ) -> std::path::PathBuf {
        let data = mm_base::paths::data_dir().unwrap();
        let mid = mm_base::profile::machine_id(None);
        let q = queue_dir.map(|d| {
            let mut cfg = serde_json::Map::new();
            cfg.insert("dir".into(), Value::from(d.to_string_lossy().into_owned()));
            BundleQueue(mm_adapters::queue_fifo::Queue::new(&cfg).unwrap_or_else(|e| panic!("{e}")))
        });
        let r = rec.as_object().cloned().unwrap_or_default();
        let b = mm_alerts::evidence::Bundle {
            rec: &r,
            now,
            data_dir: &data,
            machine_id: &mid,
            queue: q
                .as_ref()
                .map(|x| x as &dyn mm_alerts::evidence::EvidenceQueue),
            host,
            slot: None,
            sizes: None,
            usage_file: None,
        };
        mm_alerts::evidence::bundle(&b, s).unwrap_or_else(|e| panic!("{e}"))
    }

    /// One alert with a fixed clock.
    pub fn raise_one(s: &Settings, now: f64, key: &str, name: &str, level: &str, text: &str) {
        let data = mm_base::paths::data_dir().unwrap();
        let prof = mm_base::profile::load_profile(None).unwrap();
        let mid = mm_base::profile::machine_id(Some(&prof));
        let mut st =
            mm_alerts::AlertStore::new(s.clone(), &data, mid).with_clock(Box::new(move || now));
        st.begin();
        st.raise_(&mm_alerts::Condition::new(key, name, level, text))
            .unwrap();
    }
}

pub mod sup {
    //! mm-super (C7): core/mmsuper.py.
    use super::*;
    use serde_json::Map;
    use std::sync::Arc;

    fn obj(v: &Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap_or_default()
    }

    /// `mmsuper.deletes_job(s, now, enabled, Ctx(cfg, extra, data), with_list, live_spec, mid)`: its result. (The data
    /// folder comes from the paths overrides of the test, as the Python Ctx default does.)
    #[allow(clippy::too_many_arguments)]
    pub fn deletes_job(
        s: &Settings,
        now: f64,
        enabled: bool,
        cfg: &Value,
        extra: &[(&str, &str)],
        _data: &Path,
        with_list: bool,
        live_spec: &Value,
        mid: &str,
    ) -> Value {
        let ctx = mm_super::DeleteCtx {
            cfg: obj(cfg),
            extra: extra
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
        };
        mm_super::jobs::deletes_job(
            &mm_super::RealDeletes::default(),
            s,
            now,
            enabled,
            &ctx,
            with_list,
            &obj(live_spec),
            mid,
        )
        .unwrap_or_else(|e| panic!("deletes_job: {e:?}"))
    }

    /// What `Trim.step` returns: {'needed_min': m} and/or {'event': ...}.
    #[derive(Debug, Clone, Default)]
    pub struct TrimStep {
        pub needed_min: Option<f64>,
        pub event: Option<Value>,
    }

    /// `mmsuper.Trim(state, Queue(queue_cfg), cfg, live_spec, mid)` with its own state dict; the trim command is the
    /// test bin `mm-t4-cachetrim` (the Rust prefix in place of `[sys.executable, "-I", cachetrim.py]`).
    #[derive(Debug)]
    pub struct Trim {
        t: mm_super::Trim,
        st: Map<String, Value>,
    }

    impl Trim {
        pub fn new(queue_cfg: &Value, cfg: &Value, live_spec: &Value, mid: &str) -> Trim {
            let q = mm_adapters::queue_fifo::Queue::new(&obj(queue_cfg))
                .unwrap_or_else(|e| panic!("Queue: {e:?}"));
            let q: Arc<dyn mm_super::QueueAdapter> = Arc::new(mm_super::RealQueue(q));
            let t = mm_super::Trim::new(
                Some(q),
                obj(cfg),
                obj(live_spec),
                mid,
                Arc::new(mm_super::RealHost::default()),
                Ok(vec![super::supervisor::cachetrim_exe()]),
            );
            Trim { t, st: Map::new() }
        }
        /// `step(now, s, cond, drained, enabled, events, deletes_log)`.
        #[allow(clippy::too_many_arguments)]
        pub fn step(
            &mut self,
            now: f64,
            s: &Settings,
            cond: bool,
            drained: bool,
            enabled: bool,
            events: &mut Vec<String>,
            deletes_log: &Path,
        ) -> TrimStep {
            let out = self
                .t
                .step(
                    &mut self.st,
                    now,
                    s,
                    cond,
                    drained,
                    enabled,
                    events,
                    deletes_log,
                )
                .unwrap_or_else(|e| panic!("Trim.step: {e:?}"));
            TrimStep {
                needed_min: out.get("needed_min").and_then(Value::as_number).map(|n| {
                    mm_base::pyjson::number_to_f64(n)
                        .unwrap_or_else(|e| panic!("needed_min: {e:?}"))
                }),
                event: out.get("event").cloned(),
            }
        }
        /// `state["trim"]`.
        pub fn state(&self) -> Map<String, Value> {
            self.st.clone()
        }
    }
}

pub mod supervisor {
    //! mm-super (C7): `mmsuper.Supervisor`, `mmsuper.run_loop`, `mmsuper.Pauser`. Each `on_*`/`set_*` method is a test
    //! hook in place of a Python attribute the tests replace (`sup.deletes.kick = ...`, `sup.gh = ...`).
    //!
    //! The supervisor runs on mm-super's real dependencies, each wrapped by a test type here (mm-super's `Deps`
    //! seams): [`TestHost`] (the real host; it records the commands it runs and takes the reading faults the Python
    //! tests patch into mmread), [`TestRecovery`] (the real mm-jobs recovery; it records each SIGSTOP and SIGCONT),
    //! [`TestDeletes`] (the real deletes; a whole-job fault) and [`TestAdapters`] (the real adapters; a hook after
    //! each queue read).
    use super::*;
    use crate::TempData;
    use mm_base::MmError;
    use mm_super::{Host, Obj, QueueAdapter, Recovery};
    use serde_json::Map;
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard};

    /// `sampler(now, ticks) -> (sample, ticks)`: the sample at `now`.
    pub type Sampler = Box<dyn FnMut(f64) -> Map<String, Value> + Send>;
    pub type Clock = Box<dyn FnMut() -> f64 + Send>;
    /// `boot()`: {boot_time, panics, missing_jobs}.
    pub type Boot = Box<dyn FnMut() -> Value + Send>;

    /// The keyword arguments of `mmsuper.Supervisor(profile, ...)`; `Default` is the tests' usual set
    /// (kernel=False, sizes=False, slow_jobs=False, check_readings=False).
    #[derive(Default)]
    pub struct Opts {
        pub dry_run: bool,
        pub allow_live_slots: bool,
        pub clock: Option<Clock>,
        pub sampler: Option<Sampler>,
        pub sizes: bool,
        pub slow_jobs: bool,
        pub check_readings: bool,
        pub boot: Option<Boot>,
        /// The default sampler raises `RuntimeError(text)` at every call (Python patches `mmread.memory_sample`).
        pub sampler_error: Option<String>,
        /// `mmread.check_readings(t)` replaced: (problems, fast, command).
        pub readings_check: Option<ReadingsCheck>,
        /// `mmread.command_sample` replaced (the fallback sampler after a readings mismatch).
        pub command_sampler: Option<Sampler>,
        /// `mmread.disk_free_gb` replaced by this scripted free disk (GB), so the test disk never decides a state.
        pub disk_free_gb: Option<f64>,
    }

    /// `check_readings(t) -> (problems, fast readings, command readings)`.
    pub type ReadingsCheck =
        Box<dyn FnMut(Option<f64>) -> (Vec<String>, Map<String, Value>, Map<String, Value>) + Send>;

    impl std::fmt::Debug for Opts {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Opts")
                .field("dry_run", &self.dry_run)
                .finish()
        }
    }

    /// The test bin `mm-t4-cachetrim` next to this test binary (Cargo puts bins one folder above `deps/`).
    pub fn cachetrim_exe() -> String {
        let me = std::env::current_exe().unwrap();
        let dir = me.parent().and_then(Path::parent).unwrap();
        dir.join("mm-t4-cachetrim").to_string_lossy().into_owned()
    }

    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A hook given each queue read.
    type ReadHook = Box<dyn FnMut(&Value) + Send>;

    /// What the wrapped dependencies record, and the faults they inject.
    #[derive(Default)]
    struct Hooks {
        commands: Mutex<Vec<Vec<String>>>,
        signals: Mutex<Vec<(u32, String)>>,
        ps_fails: AtomicBool,
        sampler_error: Mutex<Option<String>>,
        readings_check: Mutex<Option<ReadingsCheck>>,
        command_sampler: Mutex<Option<Sampler>>,
        disk_free_gb: Mutex<Option<f64>>,
        job_fault: Mutex<Option<String>>,
        cleanup_fault: Arc<Mutex<Option<String>>>,
        rule_fault: Arc<Mutex<Option<(String, String)>>>,
        after_read: Mutex<Option<ReadHook>>,
    }

    fn runtime_error(msg: &str) -> MmError {
        MmError::new("RuntimeError", msg, "")
    }

    /// mm-read's system runner, recording each argv.
    struct RecRunner<'a>(&'a Hooks);

    impl mm_read::Runner for RecRunner<'_> {
        fn run(&self, argv: &[String], timeout: f64) -> (Option<i32>, String) {
            lock(&self.0.commands).push(argv.to_vec());
            mm_read::SystemRunner.run(argv, timeout)
        }
    }

    /// The real host; the commands it runs through mm-read are recorded (the Python spy on subprocess.Popen).
    struct TestHost {
        real: mm_super::RealHost,
        h: Arc<Hooks>,
    }

    impl Host for TestHost {
        fn kernel_log(&self) -> Option<String> {
            self.real.kernel_log()
        }
        fn pmset(&self) -> Option<String> {
            self.real.pmset()
        }
        fn service(&self) -> Option<String> {
            self.real.service()
        }
        fn platform(&self) -> String {
            self.real.platform()
        }
        fn evidence_argvs(&self) -> Vec<Vec<String>> {
            self.real.evidence_argvs()
        }
        fn parse_kernel_line(&self, line: &str) -> Option<Obj> {
            self.real.parse_kernel_line(line)
        }
        fn memory_sample(
            &self,
            now: f64,
            ticks: Option<Value>,
        ) -> Result<(Obj, Option<Value>), MmError> {
            if let Some(msg) = lock(&self.h.sampler_error).clone() {
                return Err(runtime_error(&msg));
            }
            self.real.memory_sample(now, ticks)
        }
        fn command_sample(
            &self,
            now: f64,
            ticks: Option<Value>,
        ) -> Result<(Obj, Option<Value>), MmError> {
            if let Some(f) = lock(&self.h.command_sampler).as_mut() {
                return Ok((f(now), ticks));
            }
            self.real.command_sample(now, ticks)
        }
        fn check_readings(&self, now: f64) -> Result<Vec<String>, MmError> {
            if let Some(f) = lock(&self.h.readings_check).as_mut() {
                return Ok(f(Some(now)).0);
            }
            self.real.check_readings(now)
        }
        fn disk_free_gb(&self) -> Option<f64> {
            match *lock(&self.h.disk_free_gb) {
                Some(gb) => Some(gb),
                None => self.real.disk_free_gb(),
            }
        }
        fn disk_total_gb(&self) -> Result<Option<f64>, MmError> {
            self.real.disk_total_gb()
        }
        fn machine_facts(&self) -> Result<Value, MmError> {
            self.real.machine_facts()
        }
        fn read_ps(&self) -> Option<Vec<mm_super::Proc>> {
            if self.h.ps_fails.load(Ordering::SeqCst) {
                return None;
            }
            mm_read::read_ps(self.real.plat, &RecRunner(&self.h))
                .map(|v| v.iter().map(mm_super::deps::proc_obj).collect())
        }
        fn run(&self, argv: &[String], timeout_s: f64) -> (Option<i64>, String) {
            lock(&self.h.commands).push(argv.to_vec());
            self.real.run(argv, timeout_s)
        }
        fn parse_pmset(&self, text: &str) -> Option<bool> {
            self.real.parse_pmset(text)
        }
        fn pid_alive(&self, pid: i64) -> bool {
            self.real.pid_alive(pid)
        }
        fn live_named(
            &self,
            procs: &[mm_super::Proc],
            spec: &Obj,
        ) -> Result<Vec<mm_super::Proc>, MmError> {
            self.real.live_named(procs, spec)
        }
        fn file_writers(&self, query: &str, timeout_s: f64) -> Option<Vec<i64>> {
            mm_read::file_writers(self.real.plat, &RecRunner(&self.h), query, timeout_s)
        }
        fn flock_held(&self, path: &Path) -> bool {
            self.real.flock_held(path)
        }
        fn proc_argv(&self, pid: i64) -> Option<Vec<OsString>> {
            self.real.proc_argv(pid)
        }
        fn proc_cwd(&self, pid: i64, timeout_s: f64) -> Option<String> {
            mm_read::proc_cwd(self.real.plat, &RecRunner(&self.h), pid, timeout_s)
        }
        fn proc_interpreter(&self, pid: i64, launcher: &str) -> bool {
            self.real.proc_interpreter(pid, launcher)
        }
        fn kill_children(&self) -> usize {
            self.real.kill_children()
        }
        fn tail(&self, file: &Path, offset: Option<u64>) -> Box<dyn mm_super::TailFile> {
            self.real.tail(file, offset)
        }
        fn descendants(&self, procs: &[mm_super::Proc], root: i64) -> Vec<i64> {
            self.real.descendants(procs, root)
        }
    }

    /// The real recovery (mm-jobs); each SIGSTOP and SIGCONT is recorded (the Python guard around os.kill records
    /// each before it sends).
    struct TestRecovery {
        real: mm_super::RealRecovery,
        h: Arc<Hooks>,
    }

    fn pid_u32(pid: i64) -> u32 {
        u32::try_from(pid).unwrap_or(u32::MAX)
    }

    impl Recovery for TestRecovery {
        fn log(&self, line: &str, now: Option<f64>) -> Result<(), MmError> {
            self.real.log(line, now)
        }
        fn start_time(&self, pid: i64) -> Option<String> {
            self.real.start_time(pid)
        }
        fn read_paused(&self) -> Result<Obj, MmError> {
            self.real.read_paused()
        }
        fn add_paused(&self, entries: &Obj) -> Result<(), MmError> {
            self.real.add_paused(entries)
        }
        fn drop_paused(&self, pids: &[String]) -> Result<(), MmError> {
            self.real.drop_paused(pids)
        }
        fn stop_process(&self, pid: i64, expected: &Value) -> Result<(), MmError> {
            lock(&self.h.signals).push((pid_u32(pid), "SIGSTOP".into()));
            self.real.stop_process(pid, expected)
        }
        fn resume_paused(
            &self,
            why: &str,
            now: Option<f64>,
            legacy: Option<&Obj>,
        ) -> Result<Vec<i64>, MmError> {
            let pids = self.real.resume_paused(why, now, legacy)?;
            lock(&self.h.signals).extend(pids.iter().map(|p| (pid_u32(*p), "SIGCONT".to_string())));
            Ok(pids)
        }
        fn note_start(&self, now: f64, s: &Settings) -> Result<mm_super::StartNote, MmError> {
            self.real.note_start(now, s)
        }
        fn starting_status(&self, now: f64, mid: &str) -> Result<(), MmError> {
            self.real.starting_status(now, mid)
        }
        fn start_ref(&self, now: f64) -> Result<Option<f64>, MmError> {
            self.real.start_ref(now)
        }
        fn note_clean_exit(&self) -> Result<(), MmError> {
            self.real.note_clean_exit()
        }
        fn enter_safe(&self, reason: &str, now: f64, mid: &str) -> Result<(), MmError> {
            self.real.enter_safe(reason, now, mid)
        }
        fn mark_safe_slot_write(&self, text: &str) -> Result<(), MmError> {
            self.real.mark_safe_slot_write(text)
        }
        fn boot_facts(&self, expected_jobs: &[Value]) -> Result<Obj, MmError> {
            self.real.boot_facts(expected_jobs)
        }
        fn boot_record(&self) -> Result<Option<Value>, MmError> {
            self.real.boot_record()
        }
        fn save_boot(&self, rec: &Obj) -> Result<(), MmError> {
            self.real.save_boot(rec)
        }
        fn stamp_watchdog(&self, now: f64) -> Result<(), MmError> {
            self.real.stamp_watchdog(now)
        }
        fn watchdog_age(&self, now: f64) -> Result<Option<f64>, MmError> {
            self.real.watchdog_age(now)
        }
        fn ping(&self, url: &str, timeout_s: f64) -> String {
            self.real.ping(url, timeout_s)
        }
        fn log_ping(&self, result: &str, now: f64) -> Result<(), MmError> {
            self.real.log_ping(result, now)
        }
        fn data_facts(&self) -> Result<(Option<bool>, Option<f64>), MmError> {
            self.real.data_facts()
        }
    }

    /// The real deletes (mm-jobs); a whole-job fault raises as the patched Python `mmdelete.Run` does. The cache trim
    /// runs the test bin.
    struct TestDeletes {
        real: mm_super::RealDeletes,
        h: Arc<Hooks>,
    }

    impl mm_super::Deletes for TestDeletes {
        fn pass(
            &self,
            s: &Settings,
            ctx: &mm_super::DeleteCtx,
            enabled: bool,
            now: f64,
            live_spec: &Obj,
            mid: &str,
            with_list: bool,
        ) -> Result<mm_super::DeletePass, MmError> {
            if let Some(msg) = lock(&self.h.job_fault).clone() {
                return Err(runtime_error(&msg));
            }
            self.real
                .pass(s, ctx, enabled, now, live_spec, mid, with_list)
        }
        /// The real pass with the hygiene part (survey, list items, scheduled reclaim); the same whole-job fault.
        fn pass_hygiene(
            &self,
            s: &Settings,
            ctx: &mm_super::DeleteCtx,
            enabled: bool,
            now: f64,
            live_spec: &Obj,
            mid: &str,
            with_list: bool,
            hygiene: Option<&mm_super::HygieneJob>,
        ) -> Result<mm_super::DeletePass, MmError> {
            if let Some(msg) = lock(&self.h.job_fault).clone() {
                return Err(runtime_error(&msg));
            }
            self.real
                .pass_hygiene(s, ctx, enabled, now, live_spec, mid, with_list, hygiene)
        }
        fn cachetrim_argv(&self) -> Result<Vec<String>, MmError> {
            self.real.cachetrim_argv()
        }
    }

    /// The real adapters; the queue gets a hook after each read.
    struct TestAdapters {
        real: mm_super::RealAdapters,
        h: Arc<Hooks>,
    }

    impl mm_super::Adapters for TestAdapters {
        fn queue(&self, profile: &Obj) -> Result<Option<Arc<dyn QueueAdapter>>, MmError> {
            Ok(self.real.queue(profile)?.map(|inner| {
                Arc::new(TestQueue {
                    inner,
                    h: self.h.clone(),
                }) as Arc<dyn QueueAdapter>
            }))
        }
        fn pools(&self, profile: &Obj) -> Result<Vec<Arc<dyn mm_super::PoolAdapter>>, MmError> {
            self.real.pools(profile)
        }
        fn delivery(
            &self,
            profile: &Obj,
        ) -> Result<Option<Arc<dyn mm_super::DeliveryAdapter>>, MmError> {
            self.real.delivery(profile)
        }
    }

    struct TestQueue {
        inner: Arc<dyn QueueAdapter>,
        h: Arc<Hooks>,
    }

    impl QueueAdapter for TestQueue {
        fn slots_path(&self) -> PathBuf {
            self.inner.slots_path()
        }
        fn history_log(&self) -> PathBuf {
            self.inner.history_log()
        }
        fn sample_log(&self) -> PathBuf {
            self.inner.sample_log()
        }
        fn last_sample(&self, now: f64) -> (Option<Obj>, Option<f64>) {
            self.inner.last_sample(now)
        }
        fn read(&self, now: f64) -> Result<Obj, String> {
            let r = self.inner.read(now);
            if let (Ok(o), Some(f)) = (&r, lock(&self.h.after_read).as_mut()) {
                f(&Value::Object(o.clone()));
            }
            r
        }
        fn parse_history(&self, line: &str) -> Option<Obj> {
            self.inner.parse_history(line)
        }
        fn slot_file(&self, name: &str) -> PathBuf {
            self.inner.slot_file(name)
        }
        fn launcher(&self) -> Vec<String> {
            self.inner.launcher()
        }
        fn runs_launcher(
            &self,
            argv: Option<&[OsString]>,
            cwd: &dyn Fn() -> Option<String>,
        ) -> bool {
            self.inner.runs_launcher(argv, cwd)
        }
        fn exclusive_argv(&self, cmd: &[String]) -> Vec<String> {
            self.inner.exclusive_argv(cmd)
        }
        fn exclusive_env(&self) -> Vec<(String, String)> {
            self.inner.exclusive_env()
        }
        fn shared_argv(&self, cmd: &[String]) -> Vec<String> {
            self.inner.shared_argv(cmd)
        }
        fn records(&self, read: Option<&Value>, s: &Settings, now: f64, part: &str) -> Vec<Value> {
            self.inner.records(read, s, now, part)
        }
    }

    fn deps(h: &Arc<Hooks>) -> mm_super::Deps {
        mm_super::Deps {
            host: Arc::new(TestHost {
                real: mm_super::RealHost::default(),
                h: h.clone(),
            }),
            recovery: Arc::new(TestRecovery {
                real: mm_super::RealRecovery,
                h: h.clone(),
            }),
            deletes: Arc::new(TestDeletes {
                real: mm_super::RealDeletes {
                    cachetrim: Some(vec![cachetrim_exe()]),
                    cleanup_list_fault: h.cleanup_fault.clone(),
                    rule_fault: h.rule_fault.clone(),
                },
                h: h.clone(),
            }),
            adapters: Arc::new(TestAdapters {
                real: mm_super::RealAdapters::default(),
                h: h.clone(),
            }),
            service: Arc::new(mm_super::RealService),
        }
    }

    fn wrap_sampler(mut f: Sampler) -> mm_super::Sampler {
        Box::new(move |t, ticks| Ok((f(t), ticks)))
    }

    /// mm-super's options and the hooks from the test's `Opts` (kernel off, as every Python test passes).
    fn split(o: Opts) -> (mm_super::Options, Arc<Hooks>) {
        let h = Arc::new(Hooks::default());
        *lock(&h.sampler_error) = o.sampler_error;
        *lock(&h.readings_check) = o.readings_check;
        *lock(&h.command_sampler) = o.command_sampler;
        *lock(&h.disk_free_gb) = o.disk_free_gb;
        let clock = o.clock.map(|c| {
            let m = Mutex::new(c);
            Arc::new(move || (lock(&m))()) as mm_super::Clock
        });
        let boot = o.boot.map(|b| {
            let m = Mutex::new(b);
            Box::new(move || match (lock(&m))() {
                Value::Object(v) => Ok(v),
                other => panic!("boot: not an object: {other}"),
            }) as mm_super::BootFn
        });
        let opts = mm_super::Options {
            dry_run: o.dry_run,
            kernel: false,
            allow_live_slots: o.allow_live_slots,
            clock,
            sampler: o.sampler.map(wrap_sampler),
            sizes: o.sizes,
            slow_jobs: o.slow_jobs,
            delete_extra: Vec::new(),
            check_readings: o.check_readings,
            boot,
        };
        (opts, h)
    }

    pub struct Supervisor {
        inner: mm_super::Supervisor,
        h: Arc<Hooks>,
    }

    impl std::fmt::Debug for Supervisor {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Supervisor")
                .field("inner", &self.inner)
                .finish_non_exhaustive()
        }
    }

    fn procs_of(v: &Value) -> Option<Vec<mm_super::Proc>> {
        v.as_array()
            .map(|a| a.iter().filter_map(|p| p.as_object().cloned()).collect())
    }

    impl Supervisor {
        /// `mmsuper.Supervisor(profile, kernel=False, **opts)`.
        pub fn new(profile: &Map<String, Value>, opts: Opts) -> Supervisor {
            let (o, h) = split(opts);
            let inner = mm_super::Supervisor::new(profile.clone(), o, deps(&h))
                .unwrap_or_else(|e| panic!("Supervisor: {e:?}"));
            Supervisor { inner, h }
        }
        /// `sup.tick()`.
        pub fn tick(&mut self) {
            self.inner.tick().unwrap_or_else(|e| panic!("tick: {e:?}"));
        }
        /// `sup.check_self(tick_s, tick_errors)`.
        pub fn check_self(&mut self, tick_s: f64, tick_errors: i64) -> Value {
            self.inner
                .check_self(tick_s, tick_errors)
                .unwrap_or_else(|e| panic!("check_self: {e:?}"))
                .to_value()
        }
        /// `sup.state[key]`.
        pub fn state_get(&self, key: &str) -> Option<Value> {
            self.inner.state.get(key).cloned()
        }
        /// `sup.state[key] = v`.
        pub fn state_set(&mut self, key: &str, v: Value) {
            self.inner.state.insert(key.to_string(), v);
        }
        /// `sup.cache[key]` (the keys the tests read).
        pub fn cache_get(&self, key: &str) -> Option<Value> {
            let c = &self.inner.cache;
            match key {
                "queue" => c.queue.clone().map(Value::Object),
                "procs" => c.procs.clone().map(|p| {
                    p.map_or(Value::Null, |v| {
                        Value::from(v.into_iter().map(Value::Object).collect::<Vec<_>>())
                    })
                }),
                "top_outside" => Some(c.top_outside.clone()),
                "slot_cpu" => Some(c.slot_cpu.clone()),
                "fsev_mb" => Some(c.fsev_mb.clone()),
                other => panic!("cache_get: no adapter for the key {other}"),
            }
        }
        /// `sup.cache[key] = v` (the keys the tests set).
        pub fn cache_set(&mut self, key: &str, v: Value) {
            let c = &mut self.inner.cache;
            match key {
                "queue" => c.queue = v.as_object().cloned(),
                "procs" => c.procs = Some(procs_of(&v)),
                "top_outside" => c.top_outside = v,
                "slot_cpu" => c.slot_cpu = v,
                "fsev_mb" => c.fsev_mb = v,
                other => panic!("cache_set: no adapter for the key {other}"),
            }
        }
        /// `sup.sampler = f`.
        pub fn set_sampler(&mut self, f: Sampler) {
            self.inner.sampler = Some(wrap_sampler(f));
        }
        /// `dict(sup.cache)`: the cache keys the rules read, as a JSON object.
        pub fn cache_value(&self) -> Value {
            let mut m = Map::new();
            for k in ["queue", "procs", "top_outside", "slot_cpu", "fsev_mb"] {
                if let Some(v) = self.cache_get(k) {
                    m.insert(k.to_string(), v);
                }
            }
            Value::Object(m)
        }
        /// `sup.deletes.thread.join(limit)` when a deletes pass runs (the caller bounds the time).
        pub fn join_deletes(&mut self, _limit_s: f64) {
            self.inner.deletes.join();
        }
        /// `sup.deletes.kick = f` (f gets the `enabled` argument and returns whether it started).
        pub fn on_deletes_kick(&mut self, f: Box<dyn FnMut(bool) -> bool + Send>) {
            self.inner.seams.deletes_kick = Some(f);
        }
        /// `sup.bg.kick = f` (the sizes job).
        pub fn on_sizes_kick(&mut self, f: Box<dyn FnMut() -> bool + Send>) {
            self.inner.seams.sizes_kick = Some(f);
        }
        /// `sup.gh = None`.
        pub fn no_gh(&mut self) {
            self.inner.seams.gh = mm_super::GhSeam::Off;
        }
        /// `sup.gh = OneRead(rec)`: one pool read result, then nothing.
        pub fn gh_one_read(&mut self, rec: Value) {
            self.inner.seams.gh = mm_super::GhSeam::OneRead(Some(rec));
        }
        /// `sup._control = lambda *a, **kw: None`.
        pub fn no_control(&mut self) {
            self.inner.seams.no_control = true;
        }
        /// `mmdecide.slot_decide = lambda st, inp, s: {"slots": inp["slots"] + delta, "why": why, "state": {}}`.
        pub fn slot_decide_override(&mut self, delta: i64, why: &str) {
            let why = why.to_string();
            self.inner.seams.slot_decide = Some(Box::new(move |_st, inp, _s| {
                Ok(mm_decide::SlotDecision {
                    slots: Some(inp.slots + delta),
                    why: Some(why.clone()),
                    state: Map::new(),
                })
            }));
        }
        /// `sup._gate_and_pause(now, s, state, reasons, actions_on, safe)` (readings_ok False, the Python default).
        pub fn gate_and_pause(
            &mut self,
            now: f64,
            s: &Settings,
            state: &str,
            reasons: &[&str],
            actions_on: bool,
            safe: Option<&Value>,
        ) {
            let reasons: Vec<String> = reasons.iter().map(|r| (*r).to_string()).collect();
            let safe = safe.map(|v| v.as_object().cloned().unwrap_or_default());
            self.inner
                .gate_and_pause(now, s, state, &reasons, actions_on, safe.as_ref(), false)
                .unwrap_or_else(|e| panic!("gate_and_pause: {e:?}"));
        }
        /// `sup._proc_facts(now)` (with the cache the test set).
        pub fn proc_facts(&mut self, now: f64) {
            self.inner
                .proc_facts(now)
                .unwrap_or_else(|e| panic!("proc_facts: {e:?}"));
        }
        /// A hook after each queue read of a tick, given that read (the Python tests patch `Queue.read` to change the
        /// slot path right after it).
        pub fn after_queue_read(&mut self, f: Box<dyn FnMut(&Value) + Send>) {
            *lock(&self.h.after_read) = Some(f);
        }
        /// The argv of every command the supervisor's host ran so far through mm-read (the Python `GitSpy` on
        /// `subprocess.Popen`; the commands of mm-jobs are not in it).
        pub fn commands_run(&self) -> Vec<Vec<String>> {
            lock(&self.h.commands).clone()
        }
        /// Every SIGSTOP and SIGCONT the supervisor sent so far, as (pid, "SIGSTOP" or "SIGCONT") (the Python guard
        /// around os.kill records them).
        pub fn signals_sent(&self) -> Vec<(u32, String)> {
            lock(&self.h.signals).clone()
        }
        /// From now on the supervisor's process list reads fail (Python patches `mmread.read_ps` to return None).
        pub fn read_ps_fails(&mut self, fails: bool) {
            self.h.ps_fails.store(fails, Ordering::SeqCst);
        }
        /// The deletes rule `rule` fails as if its rule function raised `RuntimeError(message)` (Python patches
        /// `mmdelete.Run.cache_entries`).
        pub fn fault_in_rule(&mut self, rule: &str, message: &str) {
            *lock(&self.h.rule_fault) = Some((rule.to_string(), message.to_string()));
        }
        /// The cleanup list fails with `RuntimeError(message)` (Python patches `mmdelete.cleanup_list`).
        pub fn fault_in_cleanup_list(&mut self, message: &str) {
            *lock(&self.h.cleanup_fault) = Some(message.to_string());
        }
        /// The whole deletes job fails outside any rule with `RuntimeError(message)` (Python patches `mmdelete.Run`).
        pub fn fault_in_deletes_job(&mut self, message: &str) {
            *lock(&self.h.job_fault) = Some(message.to_string());
        }
        /// `sup.settings.load()[key]`.
        pub fn setting(&mut self, key: &str) -> Value {
            self.inner
                .settings
                .load(true)
                .and_then(|s| s.get(key).cloned())
                .unwrap_or_else(|| panic!("setting {key}: no valid settings"))
        }
    }

    /// `mmsuper.Supervisor` built without `__init__` (`object.__new__`): an empty state and the given cache. Rust
    /// has no object without its constructor: this builds one on the test's data folder, then empties its state
    /// and sets the cache.
    pub fn bare(td: &TempData, cache: Map<String, Value>) -> Supervisor {
        let mut sup = Supervisor::new(&td.profile(), Opts::default());
        sup.inner.state = Map::new();
        sup.inner.cache = mm_super::Cache::default();
        for (k, v) in cache {
            sup.cache_set(&k, v);
        }
        sup
    }

    /// `mmsuper.Pauser({}).resume()`: the pids continued (why "green", the Python default).
    pub fn pauser_resume() -> Vec<u32> {
        mm_super::Pauser::new(
            Arc::new(mm_super::RealHost::default()),
            Arc::new(mm_super::RealRecovery),
        )
        .resume("green")
        .unwrap_or_else(|e| panic!("resume: {e:?}"))
        .into_iter()
        .map(pid_u32)
        .collect()
    }

    fn run_with(
        profile: &Map<String, Value>,
        ticks: Option<i64>,
        tick_seconds: f64,
        o: mm_super::Options,
        h: &Arc<Hooks>,
    ) -> i32 {
        let opts = mm_super::RunOptions {
            ticks: ticks.map_or(0, |t| u64::try_from(t).unwrap_or(0)),
            duration: 0.0,
            tick_seconds: Some(tick_seconds),
            sup: o,
        };
        mm_super::run_loop_with(
            profile.clone(),
            opts,
            deps(h),
            Arc::new(AtomicBool::new(false)),
            Arc::new(|rc| panic!("run_loop forced an exit {rc}")),
        )
        .unwrap_or_else(|e| panic!("run_loop: {e:?}"))
    }

    /// `mmsuper.run_loop(profile, ticks, tick_seconds, kernel=False, dry_run)`: its exit code.
    pub fn run_loop(
        profile: &Map<String, Value>,
        ticks: Option<i64>,
        tick_seconds: f64,
        dry_run: bool,
    ) -> i32 {
        let o = mm_super::Options {
            dry_run,
            kernel: false,
            ..Default::default()
        };
        run_with(profile, ticks, tick_seconds, o, &Arc::new(Hooks::default()))
    }

    /// `mmsuper.run_loop(profile, ticks, tick_seconds, kernel=False)` with the Supervisor built from `opts` (Python
    /// patches `Supervisor.__init__` to pass check_readings, slow_jobs and sizes False).
    pub fn run_loop_opts(
        profile: &Map<String, Value>,
        ticks: Option<i64>,
        tick_seconds: f64,
        opts: Opts,
    ) -> i32 {
        let (o, h) = split(opts);
        run_with(profile, ticks, tick_seconds, o, &h)
    }

    /// `mmsuper.EXIT_RESTART`.
    pub fn exit_restart() -> i32 {
        mm_super::EXIT_RESTART
    }
}

pub mod adapters {
    //! mm-adapters (C9): adapters/ad_deliver_claude.py, adapters/ad_queue_fifo.py.
    use super::*;

    /// `ad_queue_fifo.read_queue(q)` (now = the clock).
    pub fn read_queue(q: &Path) -> Value {
        let r = mm_adapters::queue_fifo::read_queue(q, mm_base::time::now(), None, None)
            .unwrap_or_else(|e| panic!("read_queue: {e}"));
        r.to_value()
    }

    /// `ad_queue_fifo.Queue(cfg).kind_of(text)`.
    pub fn kind_of(cfg: &Value, text: &str) -> String {
        let q = mm_adapters::queue_fifo::Queue::new(cfg.as_object().unwrap())
            .unwrap_or_else(|e| panic!("{e}"));
        q.kind_of(text, None)
    }

    /// `ad_queue_fifo.parse_load_line(line, year)`.
    pub fn parse_load_line(line: &str, year: i64) -> Option<Value> {
        mm_adapters::queue_fifo::parse_load_line(Some(line), year).map(|x| x.to_value())
    }

    /// `ad_queue_fifo.parse_history_line(line)`.
    pub fn parse_history_line(line: &str) -> Option<Value> {
        mm_adapters::queue_fifo::parse_history_line(line).map(|x| x.to_value())
    }

    /// `ad_queue_fifo.Queue(cfg).medians()` (max_bytes 2 MiB, the Python default).
    pub fn medians(cfg: &Value) -> Value {
        let q = mm_adapters::queue_fifo::Queue::new(cfg.as_object().unwrap())
            .unwrap_or_else(|e| panic!("{e}"));
        Value::Object(q.medians(2 << 20))
    }

    /// `ad_deliver_claude.banner(text, enabled)` (MM_BANNER_CMD from the mm-base overrides).
    pub fn banner(text: &str, enabled: bool) -> bool {
        mm_adapters::deliver_claude::banner(
            &mm_read::SystemRunner,
            mm_plat::backend(),
            text,
            enabled,
        )
    }

    /// `ad_deliver_claude.format_alerts(recs)`: the hook's lines (MAX_LINES).
    pub fn format_alerts(recs: &[Value]) -> Vec<String> {
        let recs: Vec<mm_alerts::Record> = recs
            .iter()
            .map(|r| r.as_object().cloned().unwrap_or_default())
            .collect();
        mm_adapters::hook::format_alerts(&recs, mm_adapters::hook::MAX_LINES)
    }

    /// `ad_deliver_claude.gate_decision(data, s, now, cfg)`: the denial text, or None.
    pub fn gate_decision(data: &Value, s: &Settings, now: f64, cfg: &Value) -> Option<String> {
        let d = data.as_object().cloned().unwrap_or_default();
        let c = cfg.as_object().cloned().unwrap_or_default();
        mm_adapters::deliver_claude::gate_decision(&d, Some(s), now, &c)
    }
}

pub mod hygiene {
    //! mm-jobs `hygiene` and mm-decide's hygiene decisions (contract H2 14.2): core/mmhygiene.py `run` and `scan`,
    //! mmdecide `worktree_stale`, `cache_bloat`, `reclaim_refusal`, `REFUSAL_ORDER`. [`LsofOutside`] is the real
    //! outside world with another lsof program (the Python tests patch `mmread.plat.LSOF`).
    use super::*;
    use mm_base::MmError;
    use mm_jobs::{JobError, Outside, Proc, Sig};
    use serde_json::Map;

    pub use mm_decide::REFUSAL_ORDER;
    pub use mm_jobs::hygiene::{QueueCall, RunOpts, Seams};

    /// `mmdecide.worktree_stale(f, now)`, its error as it is.
    pub fn worktree_stale_result(
        f: &Map<String, Value>,
        now: f64,
    ) -> Result<Map<String, Value>, MmError> {
        mm_decide::worktree_stale(f, now)
    }

    /// `mmdecide.worktree_stale(f, now)`.
    pub fn worktree_stale(f: &Map<String, Value>, now: f64) -> Map<String, Value> {
        worktree_stale_result(f, now).unwrap_or_else(|e| panic!("worktree_stale: {e:?}"))
    }

    /// `mmdecide.cache_bloat(nbytes, max_gb)`.
    pub fn cache_bloat(nbytes: Option<u64>, max_gb: f64) -> &'static str {
        mm_decide::cache_bloat(nbytes, max_gb)
    }

    /// `mmdecide.reclaim_refusal(f)`.
    pub fn reclaim_refusal(f: &Map<String, Value>) -> Option<Map<String, Value>> {
        mm_decide::reclaim_refusal(f)
    }

    /// `mmhygiene.run(profile, s, ...)` on the real outside world (or `out`): the receipt.
    pub fn run(
        profile: &Map<String, Value>,
        s: &Settings,
        opts: &RunOpts<'_>,
        out: Option<&dyn Outside>,
    ) -> Map<String, Value> {
        let o: &dyn Outside = match out {
            Some(o) => o,
            None => &mm_jobs::SYSTEM,
        };
        mm_jobs::hygiene::run(profile, s, opts, o)
            .unwrap_or_else(|e| panic!("hygiene::run: {}", mm_jobs::error_text(&e)))
    }

    /// `mmhygiene.scan(profile, s, now)` on the real outside world: {stale, large, bloat, unknown}.
    pub fn scan(profile: &Map<String, Value>, s: &Settings, now: f64) -> Map<String, Value> {
        mm_jobs::hygiene::scan(profile, s, now, &mm_jobs::SYSTEM)
            .unwrap_or_else(|e| panic!("hygiene::scan: {}", mm_jobs::error_text(&e)))
    }

    /// The real outside world (mm_jobs::SYSTEM) with `lsof` as the lsof program: `Outside::lsof` names it, and a
    /// command whose program is named `lsof` runs it in place of the system's.
    #[derive(Debug, Clone)]
    pub struct LsofOutside {
        pub lsof: String,
    }

    impl LsofOutside {
        /// `argv` with a program named `lsof` replaced by this lsof.
        fn with_lsof(&self, argv: &[String]) -> Vec<String> {
            let mut argv = argv.to_vec();
            if let Some(first) = argv.first_mut()
                && Path::new(first.as_str())
                    .file_name()
                    .is_some_and(|n| n == "lsof")
            {
                first.clone_from(&self.lsof);
            }
            argv
        }
    }

    impl Outside for LsofOutside {
        fn run(
            &self,
            argv: &[String],
            timeout: f64,
            env: &[(String, String)],
        ) -> (Option<i32>, String) {
            mm_jobs::SYSTEM.run(&self.with_lsof(argv), timeout, env)
        }
        /// The real capture of both streams (the in-use check reads lsof's stderr), with this lsof.
        fn run_full(&self, argv: &[String], timeout: f64) -> mm_jobs::outside::Ran {
            mm_jobs::SYSTEM.run_full(&self.with_lsof(argv), timeout)
        }
        fn read_ps(&self) -> Option<Vec<Proc>> {
            mm_jobs::SYSTEM.read_ps()
        }
        fn live_named(
            &self,
            procs: &[Proc],
            spec: &Map<String, Value>,
        ) -> Result<Vec<Proc>, JobError> {
            mm_jobs::SYSTEM.live_named(procs, spec)
        }
        fn read_regular(&self, path: &Path, limit: usize) -> Option<Vec<u8>> {
            mm_jobs::SYSTEM.read_regular(path, limit)
        }
        fn lsof(&self) -> Option<String> {
            Some(self.lsof.clone())
        }
        fn user_temp_argv(&self) -> Option<Vec<String>> {
            mm_jobs::SYSTEM.user_temp_argv()
        }
        fn service(&self) -> &'static str {
            mm_jobs::SYSTEM.service()
        }
        fn panic_dir(&self) -> Option<String> {
            mm_jobs::SYSTEM.panic_dir()
        }
        fn ps_args_argv(&self) -> Option<Vec<String>> {
            mm_jobs::SYSTEM.ps_args_argv()
        }
        fn ps_lstart_argv(&self, pid: i64) -> Option<Vec<String>> {
            mm_jobs::SYSTEM.ps_lstart_argv(pid)
        }
        fn proc_start(&self, pid: i64) -> Option<String> {
            mm_jobs::SYSTEM.proc_start(pid)
        }
        fn pidfd_signal(&self, pid: i64, expected: Option<&str>, sig: Sig) -> Result<(), JobError> {
            mm_jobs::SYSTEM.pidfd_signal(pid, expected, sig)
        }
        fn kill(&self, pid: i64, sig: Option<Sig>) -> Result<(), JobError> {
            mm_jobs::SYSTEM.kill(pid, sig)
        }
        fn boot_time(&self) -> Option<f64> {
            mm_jobs::SYSTEM.boot_time()
        }
        fn total_mb(&self) -> f64 {
            mm_jobs::SYSTEM.total_mb()
        }
        fn memory_sample(&self, now: f64) -> Map<String, Value> {
            mm_jobs::SYSTEM.memory_sample(now)
        }
    }
}
