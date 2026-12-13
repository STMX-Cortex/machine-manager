// SPDX-License-Identifier: Apache-2.0
//! `mmsuper.run_loop`: the supervisor's life.
//!
//! At start: the unclean-start count (mmrecover.note_start); at 3 in 15 min, safe mode. Each tick: the tick, then the
//! self-check, then the wait to tick_wait_s after the tick's start. Ends with 0 when stopped (SIGTERM) or done, and
//! with EXIT_RESTART when the self-check asks for a restart. A SIGTERM is a planned stop, so it is clean whatever
//! comes next: the run is marked clean at once, the wait between ticks ends at once, and a tick that does not end in
//! self.stop_deadline_s is cut: its commands are killed, paused processes continued, and the process ends.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mm_alerts::conditions::cond;
use mm_base::settings::SettingsFile;
use mm_base::{MmError, Settings, py};
use serde_json::Value;

use crate::deps::{Deps, Obj};
use crate::files::{self, dpath};
use crate::kernel::KernelStop;
use crate::pure::{err_repr, head, tick_wait_s};
use crate::supervisor::{Options, Supervisor, fallback_settings};
use crate::worker::panic_text;
use crate::{EXIT_RESTART, STOP_DEADLINE_S, TICK_ERRORS_ALERT};

/// The arguments of `mm run`.
#[derive(Debug, Default)]
pub struct RunOptions {
    /// Stop after this many ticks (0: no limit).
    pub ticks: u64,
    /// Stop after this many seconds (0: no limit).
    pub duration: f64,
    /// `--tick-seconds` (None: schedule.tick_s).
    pub tick_seconds: Option<f64>,
    /// The Supervisor's options (dry run, kernel stream, live slots, test seams).
    pub sup: Options,
}

/// What ends the process at the stop deadline (`os._exit(0)`; tests pass a fake).
pub type ExitFn = Arc<dyn Fn(i32) + Send + Sync>;

/// The state the SIGTERM watcher shares with the loop.
struct Stop {
    /// Set by SIGTERM (signal-hook) or by a test.
    term: Arc<AtomicBool>,
    /// Set in the loop's final part: a SIGTERM from here on needs no deadline.
    ending: AtomicBool,
    /// The SIGTERM was handled (the run marked clean, the deadline started).
    handled: AtomicBool,
    /// The loop has ended: no forced exit.
    done: AtomicBool,
    deadline_bits: AtomicU64,
    kernel: Mutex<Option<KernelStop>>,
}

impl Stop {
    fn now(&self) -> bool {
        self.term.load(Ordering::SeqCst) || self.ending.load(Ordering::SeqCst)
    }
}

/// `mmsuper.run_loop` with SIGTERM registered (signal-hook) and the real exit.
pub fn run_loop(profile: Obj, opts: RunOptions, deps: Deps) -> Result<i32, MmError> {
    let term = Arc::new(AtomicBool::new(false));
    // first: a SIGTERM during the start still ends clean
    let id = signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&term))
        .map_err(|e| MmError::new("E_SIGNAL", format!("SIGTERM handler: {e}"), "report this"))?;
    let r = run_loop_with(
        profile,
        opts,
        deps,
        term,
        Arc::new(|code| std::process::exit(code)),
    );
    signal_hook::low_level::unregister(id);
    r
}

fn watcher(stop: Arc<Stop>, deps: Deps, exit: ExitFn) {
    let tick = Duration::from_millis(50);
    loop {
        if stop.done.load(Ordering::SeqCst) {
            return;
        }
        if stop.term.load(Ordering::SeqCst) && !stop.ending.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(tick);
    }
    stop.handled.store(true, Ordering::SeqCst);
    let _ = deps.recovery.note_clean_exit();
    let deadline_s = f64::from_bits(stop.deadline_bits.load(Ordering::SeqCst));
    let t0 = Instant::now();
    while t0.elapsed().as_secs_f64() < deadline_s {
        if stop.done.load(Ordering::SeqCst) {
            return; // the end came in time
        }
        std::thread::sleep(tick);
    }
    if stop.done.load(Ordering::SeqCst) {
        return;
    }
    // the tick did not end after a SIGTERM: end now (the run is already marked clean)
    let killed = deps.host.kill_children();
    // Python: try/finally os._exit(0): an error on the way out still ends the process
    let _ = deps.recovery.log(
        &format!(
            "STOP deadline: the tick did not end in {} s after SIGTERM; killed {killed} commands; exit",
            py::fmt_g(deadline_s)
        ),
        None,
    );
    if let Some(k) = stop.kernel.lock().ok().and_then(|g| g.clone()) {
        k.stop();
    }
    let _ = deps.recovery.resume_paused("exit", None, None);
    exit(0);
}

/// One piece of the wait: Python `min(0.2, max(0.0, left))` (NaN gives 0). Never more than 0.2 s, so a SIGTERM
/// is seen within that time.
pub fn wait_piece(left: f64) -> Duration {
    let s = if left > 0.0 {
        left.min(WAIT_PIECE_S)
    } else {
        0.0
    };
    Duration::try_from_secs_f64(s).unwrap_or(Duration::ZERO)
}

/// The longest single sleep of the wait between ticks (Python: 0.2 s).
pub const WAIT_PIECE_S: f64 = 0.2;

fn errors_log(line: &str) {
    if let Ok(p) = dpath(&["state", "errors.log"]) {
        let _ = files::append(&p, &files::mask(line));
    }
}

/// A step's error: its text (`str(e)`) and its log form (`repr(e)`).
fn caught<T>(r: std::thread::Result<Result<T, MmError>>) -> Result<T, (String, String)> {
    match r {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err((e.to_string(), err_repr(&e))),
        Err(p) => {
            let t = panic_text(p.as_ref());
            Err((t.clone(), format!("Panic({})", py::repr_str(&t))))
        }
    }
}

/// The loop, with the stop flag and the exit given (tests set `term` themselves and pass a fake exit).
pub fn run_loop_with(
    profile: Obj,
    opts: RunOptions,
    deps: Deps,
    term: Arc<AtomicBool>,
    exit: ExitFn,
) -> Result<i32, MmError> {
    let stop = Arc::new(Stop {
        term,
        ending: AtomicBool::new(false),
        handled: AtomicBool::new(false),
        done: AtomicBool::new(false),
        deadline_bits: AtomicU64::new(STOP_DEADLINE_S.to_bits()),
        kernel: Mutex::new(None),
    });
    {
        let (s2, d2, e2) = (Arc::clone(&stop), deps.clone(), Arc::clone(&exit));
        std::thread::Builder::new()
            .name("mm-sigterm".into())
            .spawn(move || watcher(s2, d2, e2))
            .map_err(|e| {
                MmError::new("E_THREAD", format!("SIGTERM watcher: {e}"), "report this")
            })?;
    }
    let r = run_inner(&profile, opts, &deps, &stop);
    stop.done.store(true, Ordering::SeqCst);
    r
}

fn run_inner(
    profile: &Obj,
    opts: RunOptions,
    deps: &Deps,
    stop: &Arc<Stop>,
) -> Result<i32, MmError> {
    let st0 = SettingsFile::new(None, None)
        .ok()
        .and_then(|mut f| f.load(true).cloned())
        .unwrap_or_else(Settings::defaults);
    let deadline = st0.num("self.stop_deadline_s").unwrap_or(STOP_DEADLINE_S);
    stop.deadline_bits
        .store(deadline.to_bits(), Ordering::SeqCst);
    let mid = mm_base::profile::machine_id(Some(profile));
    let note = deps.recovery.note_start(mm_base::time::now(), &st0)?;
    // a heartbeat at once: the watchdog sees a live start
    deps.recovery.starting_status(mm_base::time::now(), &mid)?;
    let window = py::fmt_g(st0.num("self.crash_loop_minutes")?);
    if note.safe {
        deps.recovery.enter_safe(
            &format!(
                "{} unclean starts in {window} min (crash loop)",
                note.starts.len()
            ),
            mm_base::time::now(),
            &mid,
        )?;
    }
    if note.unclean {
        deps.recovery.log(
            &format!(
                "START after an unclean end ({} unclean starts inside {window} min)",
                note.starts.len()
            ),
            None,
        )?;
    }
    let RunOptions {
        ticks,
        duration,
        tick_seconds,
        sup: sup_opts,
    } = opts;
    let t0 = Instant::now();
    let mut code = 0;
    let mut ended = false;
    let mut sup: Option<Supervisor> = None;
    let body = (|| -> Result<(), MmError> {
        let s = Supervisor::new(profile.clone(), sup_opts, deps.clone())?;
        if let (Some(k), Ok(mut g)) = (&s.kernel, stop.kernel.lock()) {
            *g = Some(k.stopper());
        }
        let sup = sup.insert(s);
        let mut n: u64 = 0;
        let mut errors: i64 = 0;
        // Python's time.monotonic() as f64 seconds: the wait's end stays a float, so any finite interval
        // (1e300 too) waits in pieces and never becomes a Duration
        let base = Instant::now();
        let mono = || base.elapsed().as_secs_f64();
        while !stop.now() {
            let start = mono();
            match caught(catch_unwind(AssertUnwindSafe(|| sup.tick()))) {
                Ok(()) => errors = 0,
                Err((text, repr)) => {
                    // one bad tick must not end the loop; status.json says why
                    errors = errors.saturating_add(1);
                    let _ = sup.status(
                        mm_base::time::now(),
                        "UNKNOWN",
                        &["tick error".into()],
                        None,
                        None,
                        &format!("tick error: {}", head(&text, 200)),
                        None,
                    );
                    errors_log(&format!("{} {repr}", mm_base::time::now_local(None)));
                    if errors == TICK_ERRORS_ALERT {
                        let _ = (|| -> Result<(), MmError> {
                            let mut st = mm_alerts::AlertStore::new(
                                fallback_settings(),
                                &mm_base::paths::data_dir()?,
                                &sup.mid,
                            );
                            st.begin();
                            let mut c = cond(
                                "SUPERVISOR_ERROR",
                                "SUPERVISOR_ERROR",
                                "ACTION",
                                format!("ticks fail {errors} times in a row: {repr}"),
                            );
                            c.command = Value::String("mm explain SUPERVISOR_ERROR".into());
                            st.raise_(&c)
                        })();
                    }
                }
            }
            let tick_s = mono() - start;
            let action = match caught(catch_unwind(AssertUnwindSafe(|| {
                sup.check_self(tick_s, errors)
            }))) {
                Ok(r) => r.action,
                Err((_, repr)) => {
                    // the self-check must never end the loop by itself failing
                    errors_log(&format!(
                        "{} self-check {repr}",
                        mm_base::time::now_local(None)
                    ));
                    "ok".into()
                }
            };
            if action == "restart" {
                code = EXIT_RESTART;
                break;
            }
            n = n.saturating_add(1);
            if (ticks != 0 && n >= ticks)
                || (duration != 0.0 && t0.elapsed().as_secs_f64() >= duration)
            {
                break;
            }
            let end = start + tick_wait_s(tick_seconds, sup.settings.values.as_ref(), &st0)?;
            // a SIGTERM ends the wait at once
            while !stop.now() && mono() < end {
                std::thread::sleep(wait_piece(end - mono()));
            }
        }
        ended = true;
        Ok(())
    })();
    // the end: a SIGTERM from here on needs no deadline
    stop.ending.store(true, Ordering::SeqCst);
    deps.host.kill_children();
    if let Some(k) = sup.as_ref().and_then(|s| s.kernel.as_ref()) {
        k.stop();
    }
    // Python's finally: an error here replaces the body's (and the run is then not marked clean)
    let fin = (|| -> Result<(), MmError> {
        if code == 0 {
            deps.recovery.resume_paused("exit", None, None)?;
        }
        if ended && code == 0 {
            deps.recovery.note_clean_exit()?;
        }
        Ok(())
    })();
    fin?;
    body.map(|()| code)
}
