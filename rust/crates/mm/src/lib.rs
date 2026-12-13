// SPDX-License-Identifier: Apache-2.0
//! `mm`: the machine-manager command (bin/mm), the setup part (core/mminstall.py) and the CLI side of placement
//! (core/mmplace.py). Output: plain `key=value` lines; --json for programs.
//!
//! Exit codes: 0 ok; 1 nothing found or problems listed; 2 usage error or failure (one `E_<CODE> what; fix: how`
//! line); 3 the supervisor is stale (wait); 10 place=POOL; 20 place=WAIT.
#![forbid(unsafe_code)]

pub mod adapters;
pub mod agent;
pub mod check;
pub mod cli;
pub mod compat;
pub mod drill;
pub mod export;
pub mod install;
pub mod notify;
pub mod owner;
pub mod place;
pub mod reclaim;
pub mod services;
pub mod setup;
pub mod signals;

use cli::{Args, err, say};
use mm_base::MmError;

/// `mm help` (bin/mm HELP, byte for byte).
pub const HELP: &str = r#"mm - machine-manager. Global: --profile FILE|NAME, --data DIR, --json.
Agents:
  mm status                 state, slots, memory, disk, alerts (at most 5 lines)
  mm alerts                 active alerts, one line each
  mm explain ID             one alert in full: text, command, evidence folder
  mm ack ID                 silence an alert until it gets worse
  mm place --kind K [--shards N] [--wide] [--agents N]
                            where a job should run: MACHINE, POOL or WAIT
  mm wait [--min-level attention|action]   block until an unseen alert (run it under a monitor)
  mm resources              one line per resource: machine, pools, runners, services (files only)
  mm collect                collect remote machine statuses into the local fleet cache
  mm metrics                Prometheus metrics from cached snapshots (files only)
  mm serve [--bind 127.0.0.1|::1] [--port 9877]   loopback /metrics and /status.json hosting
  mm storage [io|record] [--include PATH] [--exclude PATH] [--interval SEC]   see STORAGE.md
  mm tailscale --peer PEER --user USER [--port N] [--dry-run]   SSH tunnel; TAILSCALE.md
  mm settings show [KEY|SECTION]   the settings in force, each with its default (read-only)
  mm notify send --key-file F --level quiet|normal|ring --title T [--text T] [--tag T]   NOTIFY.md
Owner:
  mm off [--reason TEXT] | mm on      every automatic action off or on; on also ends safe mode
  mm slots pin N --minutes M [--reason TEXT] | mm slots unpin
  mm cleanup                delete candidates for a person, with exact commands (nothing is deleted)
  mm event timing-failure [--note TEXT] | mm watch RUN_ID [--note TEXT]   an alert when a run ends
  mm snapshot ID            an evidence bundle for an alert now
  mm reclaim [--apply] [--path P]...   stale worktrees, old cache entries (dry run unless --apply)
  mm drill memory           a controlled memory load test (refuses unless the queue is empty)
  mm notify grant NAME [--max-level L] [--per-hour N] | revoke NAME | grants | test | status | run
Setup:
  mm init --profile NAME [--dir DIR] | mm check [--online] | mm install [--settings FILE]
  mm stop | mm start | mm restart [--clear-safe] | mm rollback | mm selftest
Internal (launchd and hooks): mm run [--dry-run] | mm watchdog | mm hook --event EVENT
Exit: 0 ok, 1 none or problems, 2 error, 3 stale, 10 POOL, 20 WAIT."#;

/// `main(argv)` under bin/mm's `__main__`: an MmError is its one line and exit 2.
/// The process entry: every argument must be UTF-8 text. A path that is not would change its target when decoded
/// (R5 B2), so a non-UTF-8 argument is refused before dispatch: one E_USAGE line, exit 2, nothing written.
pub fn main_os(argv: &[std::ffi::OsString]) -> i32 {
    let mut words = Vec::with_capacity(argv.len());
    for (i, a) in argv.iter().enumerate() {
        match a.to_str() {
            Some(w) => words.push(w.to_string()),
            None => {
                return err(
                    "E_USAGE",
                    &format!("argument {} is not valid UTF-8", i.saturating_add(1)),
                    "pass paths and words as UTF-8 text",
                );
            }
        }
    }
    main(&words)
}

pub fn main(argv: &[String]) -> i32 {
    match run(argv) {
        Ok(rc) => rc,
        Err(e) => {
            say(&e.to_string());
            2
        }
    }
}

/// bin/mm `main(argv)`: the same order of checks.
pub fn run(argv: &[String]) -> Result<i32, MmError> {
    // The hidden verbs: worker processes this binary starts in place of Python's `sys.executable <script>`
    // (coordinator decision 1). They take their arguments as given.
    if let Some((verb, rest)) = argv.split_first()
        && verb.starts_with("__")
    {
        return Ok(hidden(verb, rest));
    }
    let mut argv = Args(mm_base::profile::take_data_arg(argv));
    let as_json = argv.flag("--json");
    if argv.is_empty() || matches!(argv.first(), Some("help" | "-h" | "--help")) {
        say(HELP);
        return Ok(if argv.is_empty() { 2 } else { 0 });
    }
    let verb = argv.0.remove(0);
    let mut args = argv;
    let v = verb.as_str();
    if v == "init" {
        return setup::init(&mut args);
    }
    if v == "hook" {
        return Ok(adapters::hook_verb(&args.0));
    }
    if v == "tailscale" {
        return export::tailscale(&mut args, as_json);
    }
    if let Some(refused) = mm_plat::refusal(v) {
        say(&refused);
        return Ok(2);
    }
    let profile = mm_base::profile::load_profile(None)?;
    match v {
        "storage" => return export::storage(&args, as_json, &profile),
        "settings" => return agent::settings_show(&args, as_json, &profile),
        "metrics" => return export::metrics(&args, as_json, &profile),
        "serve" => return export::serve(&mut args, as_json, &profile),
        "notify" => return notify::cmd_notify(&mut args, as_json, &profile),
        _ => {}
    }
    let state = mm_base::paths::path(&["state"])?;
    std::fs::create_dir_all(&state).map_err(|e| {
        MmError::new(
            "E_WRITE",
            format!("cannot make {}: {}", state.to_string_lossy(), e.kind()),
            "check that the data folder is writable",
        )
    })?;
    match v {
        "status" => agent::status_for(as_json, Some(&profile)),
        "alerts" => agent::alerts(as_json),
        "explain" => agent::explain(&args, as_json, &profile),
        "ack" => agent::ack(&args),
        "place" => place::cmd_place(&mut args, as_json, &profile),
        "wait" => adapters::wait(&mut args, &profile),
        "resources" => agent::resources(&args, as_json, &profile),
        "collect" => export::collect(&args, as_json, &profile),
        "off" | "on" => owner::off_on(&mut args, v == "on", &profile),
        "slots" => owner::slots(&mut args, &profile),
        "cleanup" => owner::cleanup(as_json),
        "reclaim" => reclaim::cmd_reclaim(&mut args, as_json, &profile),
        "event" => owner::event(&mut args),
        "watch" => adapters::watch(&mut args, &profile),
        "snapshot" => adapters::snapshot(&args, &profile),
        "drill" => drill::cmd_drill(&mut args, as_json, &profile),
        "check" => check::cmd_check(&mut args, as_json, &profile),
        "selftest" => setup::selftest(),
        "restart" => services::restart(&mut args, &profile),
        "install" => services::install(&mut args, &profile),
        "stop" => services::stop(&mut args, &profile),
        "start" => services::start(&profile),
        "rollback" => services::rollback(&profile),
        "run" => setup::run(&mut args, profile),
        "recover-paused" => services::recover_paused(),
        "watchdog" => setup::watchdog(&mut args, &profile),
        _ => Ok(err(
            "E_USAGE",
            &format!("unknown verb {}", mm_base::py::repr_str(v)),
            "mm help",
        )),
    }
}

/// Route one hidden verb (`__<name>`); an unknown one is an E_USAGE line.
fn hidden(verb: &str, args: &[String]) -> i32 {
    match verb {
        mm_storage_collect::common::WORKER_VERB => export::storage_worker(args),
        "__cachetrim" => mm_jobs::cachetrim::cachetrim_main(args),
        mm_jobs::drill::CHILD_VERB => mm_jobs::drill::drill_child_main(args),
        export::FLEET_FETCH_VERB => export::fetch_worker(false, args),
        export::STORAGE_FETCH_VERB => export::fetch_worker(true, args),
        _ => err(
            "E_USAGE",
            &format!("unknown verb {}", mm_base::py::repr_str(verb)),
            "mm help",
        ),
    }
}
