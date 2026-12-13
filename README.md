# machine-manager

## What

machine-manager watches one build machine (macOS; Linux in a reduced form, see Platforms) and keeps it safe and busy:

1. It reads memory, swap, compressor, load and CPU each tick, every `schedule.tick_s` (10 s), by system calls (sysctl
   and Mach), with no fork. Free disk comes every `schedule.disk_s` (5 min, statvfs), `ps` and the queue every
   `schedule.ps_s` (30 s), and power with the minute tasks every `schedule.minute_s` (1 min; `pmset`, a child process).
   Kernel memory events come from one long-running `log stream` child. The readings are checked against the macOS
   commands at start and every `schedule.readings_check_hours` (24 h); after a `READINGS_MISMATCH`, the fallback
   sampler runs the macOS commands each tick. Each interval is a setting (Settings, Schedules).
2. It classifies the machine as `GREEN`, `STEADY`, `AMBER` or `RED`, and lowers or raises the slot count of a job queue.
3. It answers "where should this job run?" (`mm place`): this machine, a CI pool (GitHub Actions), or wait.
4. It raises one-line alerts and delivers them into one Claude Code session through hooks.
5. It deletes only safe, space-only files behind guards (off by default), and lists everything else with exact commands.
6. It can send its alerts, and messages from agents the owner granted, to the owner's phone (ntfy or Pushover; off by
   default; [NOTIFY.md](NOTIFY.md)).

It is one Rust binary (the workspace in `rust/`; it replaced the first Python implementation). The core knows no
project: a **profile** (TOML) names the paths, and three **adapters** connect a job queue, a CI pool and an alert
delivery. Every decision is a pure function with language-neutral test vectors, so the tool can be ported (PORTING.md).

Safety first: a new install runs in **observe mode**. It reads, alerts and writes `WOULD` lines; it changes nothing.

## Install

```sh
git clone <this repository> ~/machine-manager && cd ~/machine-manager
cargo build --release --locked --manifest-path rust/Cargo.toml -p mm   # rustup reads rust/rust-toolchain.toml
mkdir -p bin && cp rust/target/release/mm bin/mm      # mm finds schemas/, vectors/, profiles/ one folder above bin/
bin/mm init --profile lab1 --dir ~/mm-profiles        # a minimal profile; edit it (see profiles/example.toml)
bin/mm check --profile ~/mm-profiles/lab1.toml          # one line per problem; "check=ok" when clean
bin/mm selftest                                         # the quick test suite
bin/mm install --profile ~/mm-profiles/lab1.toml [--settings my-settings.toml]
```

`mm install` resolves each outside command the profile names (gh, the CI guard, the warm-up, the delete commands)
on your PATH, records it in `install.json`, and gives the LaunchAgents a PATH of those folders plus the system folders.
`mm check` proves each one resolves there (`E_COMMAND`); `mm check --online` also reads GitHub once with gh (`E_GH`).
`mm install` writes two LaunchAgents (`<label_prefix>`: the supervisor, kept alive; `<label_prefix>-watchdog`: every
`schedule.watchdog_s`, 60 s; a change takes effect at the next `mm install`), adds hook entries to the Claude Code settings file named in the profile (a backup first), and records the
install in `~/Library/Application Support/machine-manager/install.json`. It refuses unless `mode.observe = true`.
After its own line it prints `mm check`'s `W_SCHEDULE` timing lines (Settings, Schedules); they never stop it.

### Upgrade

The LaunchAgents and the hooks run the `mm` binary that ran `mm install`, by its full path. To upgrade:

1. `mm stop`
2. `git pull`, then build and copy the binary to `bin/mm` again (Install)
3. `bin/mm check --profile <profile>`
4. `bin/mm install --profile <profile>` (it rewrites the LaunchAgents and the hook entries)
5. `mm status`

Code and live data are apart. The code folder is this repository. The live data folder is
`~/Library/Application Support/machine-manager/<profile>/` (or `--data DIR`, or `MM_DATA`): `status.json`,
`resources.json`, `alerts.jsonl`, `alerts-state.json`, `metrics.csv`, `deletes.log`, `settings.toml`, `off.json`,
`state/`, `evidence/`, `pools/`, `drills/`.

## Platforms

macOS uses system calls for readings and LaunchAgents for its services. Linux uses `/proc`, cgroup memory limits,
and per-user systemd services. Both use the same queue controller, placement, guards, alerts and recovery logic.

On Linux:

1. Available memory is `MemAvailable / MemTotal`, and swap is `SwapTotal - SwapFree` from `/proc/meminfo`.
   cgroup v1 and v2 memory limits, including ancestor limits and delegated mounts, bound the available room and
   reported RAM. Remaining cgroup room is conservative: charged page cache counts as used. An unreadable or malformed
   cgroup bound is unknown, never unlimited. Missing essential readings trigger the existing safe-mode checks.
2. Memory pressure uses kernel PSI `some` and `full` `avg10` percentages. `linux.psi_warn_pct` (default 10) maps
   `some` to warning pressure; `linux.psi_critical_pct` (default 10) maps `full` to critical pressure. If the kernel
   has no `/proc/pressure/memory`, available-memory and swap rules still work. A supported PSI source that fails is
   unknown and blocks automatic recovery/slot increases until healthy. Compressor readings stay `none`; compressor
   rules do not apply. Linux uses its native system CPU samples even when a queue has no macOS sampler log.
3. Process names use executable paths where readable, retaining program aliases. Truncated names cannot hide a
   matching live tool from cleanup guards. Pause/resume records use boot ID and process start ticks. Linux 5.3+ pidfds
   pin signal targets and prevent signalling a recycled PID; without pidfd support pausing fails closed. The existing
   regular-file, write-opener, launcher and process-tree checks still apply. No `ps` or `lsof` means the affected
   delete/trim/pause operations refuse safely.
4. `mm install`, `stop`, `start`, `restart` and `rollback` use `systemctl --user`. The supervisor has automatic restart
   and an after-stop recovery command; an independent watchdog service/timer recovers a stale supervisor. Install
   requires a reachable user manager and observe mode. Units live in `$XDG_CONFIG_HOME/systemd/user/`, else
   `~/.config/systemd/user/`; no root service is installed. Stop failures preserve unit files. `mm run` also works
   in the foreground on machines without systemd, including development containers. `mm drill memory` uses the Linux
   memory capacity and keeps the same preconditions and load limits; running it still needs owner authorization.
5. Data lives in `$XDG_DATA_HOME/machine-manager/<profile>/`, else `~/.local/share/machine-manager/<profile>/`.
   `MM_BASE`, `MM_DATA` and `--data` still override this. Power, the macOS kernel log stream, desktop notifications,
   panic reports and macOS command cross-checks are platform-specific and skipped on Linux; unknown readings are
   not fabricated. Linux memory pressure comes from PSI rather than a kernel log stream.

For a Linux install, use the same `mm init`, `mm check` and `mm install` commands above from a normal user session.
If the service must keep running after logout, the owner can configure systemd user lingering; the tool never
changes login policy. Logs are available through `journalctl --user -u <label>.service` and
`journalctl --user -u <label>-watchdog.service`. The label is `service.label_prefix` in the profile.

`MM_PLATFORM=linux` (or `darwin`) overrides detection for tests; `MM_SYSTEMCTL` and `MM_LAUNCHCTL` replace service
commands with fixtures. Cloud tests never install or start a persistent service.

## Status

```sh
mm status        # at most 5 lines: state, mode, slots; readings; alert counts; why; staleness (+ hygiene line)
mm alerts        # one line per active alert: LEVEL ID text | do: command (agent values cleaned and quoted)
mm explain ID    # one alert in full, with its evidence folder
mm place --kind go-test --shards 4      # place=MACHINE|POOL|WAIT, why= lines, do= lines (never run by the tool)
mm resources     # one line per resource: the machine, every pool, its runners, the usage services
```

Output is plain `key=value` lines; `--json` gives one JSON object. Errors are one line: `E_CODE what; fix: how`.
`mm metrics` is a text-format export for Prometheus; see [METRICS.md](METRICS.md) for its metrics and freshness rules.
`mm serve` hosts `/metrics` and a filtered `/status.json` on loopback. Prometheus configuration, scheduled peer
collection and Linux/macOS service templates are in [MONITORING.md](MONITORING.md).
**Tailscale is the preferred connection method** for machines in different locations, including cloud VMs.
The default [Tailscale setup](TAILSCALE.md) uses `mm tailscale` for OpenSSH tunnels and keeps all monitoring
listeners on loopback; reusable Linux/macOS tunnel service templates are included. It does not auto-install
Tailscale, join a tailnet or change existing connections.

`mm resources` reads files only: the machine from status.json, every other resource from `resources.json` (the
supervisor writes it each tick from every adapter's records), plus the profile and the settings. No reading, no child
process, no network and no adapter, so a launch hook can call it before each agent launch. `--json` gives
`{"resources": [row, ...]}`. Each record follows one contract (`schemas/resource.schema.json`) and gives one row
(`mmdecide.resource_row`, with vectors), whatever the resource; a new kind of resource needs no change here.

Each row's keys, in this order: `resource id [parent] location state [unit total left reserve] [running queued]`, then
the record's own values in the writer's order, then `age_s fresh [why]`. `unit total left reserve` is the capacity in
the resource's own unit and `running queued` the load; each group shows only when the record has it. `age_s` is the age
of the resource's last read (none when never read).

`fresh=yes` when the record's `time` is younger than `other.status_fresh_s` and its last read is no older than the
writer's own limit (`stale_after_s`; none: no read rule). Otherwise `fresh=no`, `state=UNKNOWN`, and `why` starts with
the first reason: `no record time`, `record N s old` (the supervisor is gone), `bad stale_after_s`, `no read` or
`read N s old`. A state word the tool does not know shows `UNKNOWN` (`state word not known`); `state=none` means the
resource has no thresholds. Then comes the writer's own `why`. The values still show on a row that is not fresh, so read
`fresh` and `state` first; only the machine's `idle` and `idle_min` are none unless its status is fresh.

1. `resource=machine` (status.json, mapped when read): `state`, and its reasons as `why` when it is not `GREEN`;
   `unit=slots total` (the queue's slots) `left` (slots not held; below 0 when more are held) `running` (queue calls
   holding slots) `queued` (waiting calls); `cores`, `p_cores`, `e_cores`, `cpu_model`, `ram_mb` (the static facts, read
   once at the supervisor's start), `ram_avail_mb` (free % of `ram_mb`; none without the free reading), `disk_gb_total`,
   `disk_free_gb`, `cpu_pct` (all CPU busy), `idle` (the `IDLE_ROOM` rule: yes, with `idle_min`).
2. `resource=pool` (each configured pool adapter): `unit=minutes`, `total` (`github.included_minutes`), `left`, `reserve`, the
   runs `running` and `queued`, `used_usd`, `allowed_usd`; its read rule is `github.stale_minutes`.
3. `resource=runner` (`parent=` the pool), with the profile's `ci.runner_labels`: `GREEN` online and idle, `STEADY`
   online and busy, `RED` offline, else `UNKNOWN`; `online`, `busy`. When the runner list cannot be read, one row
   `id=runners state=UNKNOWN why="..."`; that never changes the pool's state or its alerts.
4. `resource=service` (`claude`, `codex`; the `delivery` adapter, when the profile names `delivery.usage_state`):
   `used_5h_pct`, `reset_5h`, `used_week_pct`, `reset_week` (epoch seconds); its read rule is the state file's own
   `max_age_seconds`, else `usage.watch_state_max_age_s`. A value the usage rules reject is none, and `why` names the
   reason. `state` is `UNKNOWN` when no value is known, else none. A window the plan does not offer is left out.

A `resources.json` whose `schema_version` is not 1 gives one `resource=file` row (`UNKNOWN`); more than 1000 records
give the first 999 and one `resource=file` row that counts the rest. Plain floats show exactly (`used_usd=0.04`).
`mm resources` ignores a status.json or resources.json with more than 128 object or array levels, including the root.
Outside text (runner names and the like) shows cleaned and quoted as in "Agent-written files", item 6. Exit 0 when the
machine status is fresh, 3 when status.json is missing or not fresh (the rows are still printed), 2 on a usage error. A
supervisor that runs code older than `resources.json` writes none: until it restarts, only the machine row shows.

## Ready work

The machine should be in full use while work for it waits. The profile's `ready_work_dir` names a folder where each
owner of queued work keeps one file, `<owner>.json`: `{"owner": "alpha", "updated": "2026-01-01T10:00:00+00:00",
"ready_units": 120, "next": "build the docs"}`. The supervisor reads the folder every tick; it never writes there.

1. Off: `ready_work_dir` is absent or `""`, or it is an absolute path with nothing at it while `ready_work_owners` is
   empty. No alert, no error. A relative path is always `READY_WORK_STALE:_folder` ("is not an absolute path"); with
   listed owners a missing folder is too ("does not exist"), and then every listed owner is missing. The path must be
   absolute, and on a local disk: a read from a stalled network or FUSE file system blocks, and nothing can stop it.
2. Only direct children named `[A-Za-z0-9][A-Za-z0-9._-]*.json` (at most 64 characters) count; other names are
   ignored. No link is followed. `ready_work_dir` itself (normalized, so a trailing `/` or `/.` changes nothing) must
   be a folder, not a link to one; it is opened once, and each file is opened by name in it, so under such a name a
   link, a folder, a FIFO or anything but a regular file is a bad file. The listing looks at 4096 entries at most;
   of the names not in `ready_work_owners`, the first 64 in sorted order are read.
3. A file is bad when it cannot be read, is over 64 KiB, is not strict JSON (no duplicate keys, NaN or Infinity),
   or `ready_units` is not a whole number from 0 to 10^9, `updated` is not an ISO-8601 time (no zone = local
   time) or is over 5 minutes ahead, or `next` is not a text. A bad file's units count as 0. `owner` missing: the
   file name.
4. Free slots are `would - busy` (at least 0), the numbers `mm status` prints; ready units are the sum over the
   files that are not bad. When both stay above 0 for longer than `ready_work.idle_minutes` (default 15), the
   supervisor raises `IDLE_WITH_WORK` (ACTION). It clears on the next tick when no slot is free or no unit waits.
5. The timer's start is kept in the data folder's `state/ready-work.json`, so a restart does not reset it. The record is
   read again before every write; one that exists but does not read is kept (never overwritten):
   `READY_WORK_STALE:_state`, and the timer runs in memory.
6. `READY_WORK_STALE` (ATTENTION, one alert per file, id `READY_WORK_STALE:<file name without .json>`): a bad file,
   or a file whose `updated` is older than `ready_work.stale_minutes` (default 90; its units still count). The
   folder's own ids start with `_`: `_folder` (the path is not a folder, or is a link), `_list` (it cannot be opened
   or listed), `_more` (over 64 files, or over 4096 entries: the listing stopped), `_state`. Each clears on the next tick its cause is gone.
7. `ready_work_owners` (optional; default `[]`): up to 64 unique names, each a name rule 2 accepts without `.json`
   (anything else is `E_PROFILE`). Each listed owner's `<name>.json` is opened by name, never through the listing or
   its caps; when it is missing, `READY_WORK_STALE:<name>` (ATTENTION; 0 units) until the file is back and good. Files not listed
   count as before.
8. Readings only: the alerts are raised in every mode (act, observe, off, safe, dry run), and nothing acts on them.
   Phone delivery follows `[notify]` `alert_levels` (NOTIFY.md); nothing rings unless the profile says so.

`mm status --json` (and status.json) then has `ready_work`: `{"free", "ready", "idle_minutes", "owners": [{"owner",
"file", "units", "age_min", "state": "ok"|"stale"|"bad"|"missing"}]}` (`schemas/status.schema.json`). `mm serve`'s
`/status.json` does not publish it.

## Machines

A profile can list remote machines whose own `mm` supervisors keep all safety decisions local. Give each remote
profile a `machine_id` matching its entry below, and serve that machine's `status.json` through existing private
HTTP(S) hosting, or `mm serve` over a private tunnel/proxy (MONITORING.md). Prefer
[Tailscale with the supplied SSH tunnel setup](TAILSCALE.md); other authenticated private transports are supported.
HTTPS uses normal certificate verification.
No server, remote agent, or remote service is installed by the collector.

```toml
[[machines]]
id = "linux-worker"
status_url = "https://worker.example.internal/mm/status.json"
ssh_argv = ["ssh", "worker.example.internal"]
start_argv = ["run-queued-job", "--kind", "{kind}", "--shards", "{shards}", "--branch", "{branch}"]
timeout_s = 5
stale_after_s = 60
job_minutes = 40
[machines.kinds]
go-test = 8
py-suite = 4
```

`mm collect` explicitly reads the configured endpoints and atomically writes `fleet.json`. It can be scheduled by
the owner. At most 32 peers are read, four at a time; each request has a hard wall timeout (0.1–30 s) and a 1 MiB
response limit. Redirects, URL credentials, non-HTTP(S) schemes, unsupported schemas, wrong machine ids, nonfinite
numbers and excessive JSON nesting are rejected. Query strings and transport error details never reach the cache
or output. A failed read replaces that peer with UNKNOWN without affecting other peers. Exit 1 means a peer could
not be read; `--json` gives the collected record. No local queue, slot count, settings, process or service is changed.

`mm resources` and `mm place` read only this cache for peers and perform no collection. Both the collection time
and the remote supervisor's source time must be fresh; collecting an old `status.json` does not refresh the machine.
A candidate must report GREEN or STEADY, action mode, known available memory and valid queue counts. Safe, off,
observe and dry modes are not remote placement candidates. A peer without a readable queue (null slots, such as an
observe-only machine) is still collected and monitored, but never placed. Supported kinds and shard limits are explicit per
machine. Queue wait is estimated from its busy/waiting counts and `job_minutes`; local placement wins equal waits.
A fast eligible remote can take work before a pool; a pool is preferred to a remote with a long queue. Machine and
pool ids must be unique, including the local machine id. `--agents`, `--wide` and the configured wide kind keep
checking the local machine because aggregate remote status cannot prove those local safety gates.

Commands come only from the local profile and are printed, never dispatched. `start_argv` may use `{kind}`,
`{shards}`, `{packages}`, `{branch}`, `{sha}`, `{crate}`, `{diff_base}` and `{race}` in its argument words; its
executable is literal. With `ssh_argv`, the complete expanded remote argv is quoted into one SSH command argument,
so branch names and other request values survive both local and remote shell parsing. The SSH transport words
are fixed and contain no request placeholders. Without SSH transport, use a trusted local launcher that preserves
argument boundaries. Direct `ssh` or shell `-c` templates in `start_argv` are rejected. Unreadable or stale peers
never cause a signal, deletion, slot change or recovery action on another machine.

To report whether a fast bulk link (for example a direct cable) to a peer is up, see `[transport]` under Settings.

## Stop

```sh
mm off --reason "maintenance"   # every automatic action off (slot writes, deletes, gate, pause); readings and alerts go on
mm on
mm stop                          # unloads the watchdog, then the supervisor; one STOPPED alert says so
mm start
mm restart [--clear-safe]        # stop, start, wait for a fresh heartbeat: restart=ok pid=N, or one E_RESTART line
```

**Fail closed.** A control file that cannot be used never counts as absent. `off.json` or `safe.json` is used only
when it is a JSON object whose `off` (or `safe`) is `true` or `false`; a missing file is no guard. Anything else (it
cannot be read, a dangling link, invalid JSON, not an object, the flag missing or not a JSON bool, such as `1`,
`"yes"` or `[]`) keeps automatic actions off. The ACTION alert `CONTROL_FILE_BROKEN:off.json` (or `:safe.json`)
names the file and the problem, and `mm status` shows it (`broken=`; `--json`: `broken`, only then). The alert clears when the
file is good again or removed. `mm on` removes both files without reading them; `mm restart --clear-safe` removes
`safe.json` the same way, and both check the guard again: when it is still set (a folder there; it is never deleted
recursively), they print one `E_CLEAR` line and exit 2. The supervisor never writes over a broken file, and a broken
file means no slot write at all, as for `mm off`. The launch gate is an automatic action
too: a broken file opens it, as a real `mm off` or safe mode does, and `CONTROL_FILE_BROKEN` tells the owner.

## Self-recovery

The tool restarts itself, guards against a restart loop, and never leaves a process stopped. Every limit is a
setting (`[self]`, `[safe_mode]`, `[heartbeat]`); every decision is a pure function with vectors (PORTING.md).

1. **Self-check, each tick** (`self_check`). A fault of the tool itself gives a restart: its own memory over
   `self.max_rss_mb`, `self.slow_ticks` ticks over `self.max_tick_s`, or `self.bad_reading_ticks` failed ticks. It logs
   one line, holds a `SELF_RESTART` alert and exits with code 75; launchd starts it again. A fault a restart cannot fix
   gives safe mode: wrong readings for `self.bad_reading_ticks` ticks, a data folder that is not writable or has less
   than `self.min_free_mb` free, or more than `self.max_slot_changes_per_hour` slot changes in an hour. Only the
   changes after the last `mm on` or `mm restart --clear-safe` count, so the changes that tripped safe mode do not
   trip it again at once (the clear record `state/self-check-clear.json`: `cleared_at`, `why`, `was_safe`; written at
   each of the two, also when safe mode was off). The record is written first: when it cannot be written, `mm on` and
   `mm restart --clear-safe` print one `E_CLEAR` line, exit 2 and change nothing (safe mode, the unclean starts and
   the off switch stay; `mm restart` does not restart). A clear record that cannot be read, or holds no valid `cleared_at`,
   is not used: every change of the hour counts, and one `SELF-CHECK clear record unreadable` line goes to
   `decisions.log` and `state/recovery.log`, at most once per 10 min. A `cleared_at` later than now is not used.
2. **Crash-loop guard** (`crash_loop`). A start after a run that did not end by itself (a crash, a kill, a self
   restart) is unclean. At `self.crash_loop_starts` unclean starts in `self.crash_loop_minutes`, safe mode.
3. **Safe mode** (`safe.json`). Automatic actions are off: no slot raise, no delete, no trim, no pause, the launch gate
   open. The slot count is lowered once to at most `safe_mode.slots` (a WOULD line in observe mode); it may still go
   down after that. Readings, alerts and hooks go on. An ACTION alert `SAFE_MODE` names the reason. In safe mode the
   self-check never exits (it raises `SELF_CHECK`). Only `mm on` or `mm restart --clear-safe` ends it. A `safe.json`
   that cannot be used is safe mode on ("Fail closed", above), with no slot write at all; a new safe-mode trip keeps
   that file as it is and writes a `SAFE MODE trip` line to `state/recovery.log`.
4. **Paused processes** (`resume_targets`). The pause writes each pid and its start time to `state/paused.json`
   before its SIGSTOP. Every start, safe mode, turning `pause_newest_call.enabled` off, `mm stop`, `mm rollback` and
   the watchdog (when the supervisor is stale over `self.resume_paused_after_s`) send SIGCONT to each recorded pid
   whose start time still matches. A paused call also continues after a long calm (GREEN or STEADY), and after
   `pause_newest_call.max_minutes` paused (default 0 = no limit). From that time it needs `slots.sustain_samples`
   clear ticks in a row: every memory reading present (free, swap used and total, compressor, kernel pressure,
   compressor segments) in this tick and every sample of the last 60 s used for growth, and no critical reason,
   kernel memorystatus event, growing swap near its total or compressor segments over their limit. The calm span
   needs the same complete memory window. Any other tick starts the relevant count or span again; ticks before
   the cap time, including after a cap change, drop the cap count. A failed start-time read keeps the process record
   for retry and sends no signal to that pid. It writes a `RESUME` line with the reason, and each capped pause raises
   its own `PAUSE_MAX` naming the call (or saying the call was gone). If a call continued but its updated record could
   not be written, the alert says both. A `state/paused.json` that cannot be used (it cannot be read, invalid JSON,
   not an object, a key that is not a pid in 1..2**31-1 or a value that is not a start-time text) names no pid, so
   nothing is continued from it and it is never written over. It counts as "maybe paused": no new pause starts (one
   `PAUSE-REFUSED` line in `decisions.log`), `mm recover-paused` exits 1 with `broken=`, and the ACTION alert
   `PAUSED_FILE_BROKEN` names the problem (from the watchdog while the supervisor is stale or stopped:
   `PAUSED_FILE_BROKEN:paused-file`). The processes it listed may still be stopped: inspect the file, continue them
   by hand (`kill -CONT PID`), then remove it.
5. **The watchdog is watched.** Each watchdog run writes `state/watchdog.stamp`; at `self.watchdog_stale_s` the
   supervisor raises `WATCHDOG_STALE` and restarts the watchdog (installed runs only, once per 10 min).
6. **Mac reboot** (`reboot_check`). At start, a changed `kern.boottime` gives `MAC_REBOOTED`: the uptime, how long the
   tool was down, the state and slots before, new kernel panic report names (names only), and the profile's
   `recovery.expected_jobs` that are not running. Details: `state/reboot-<time>.json`.
7. **Dead-man ping** (off by default). With `heartbeat.url` set, a GET every `heartbeat.every_min` minutes; the log
   names only the host. No network unless the owner sets it.

The tool never reboots the Mac, never deletes in safe mode, and never signals a process except the pause's own
SIGSTOP and SIGCONT.

## Roll back

```sh
mm rollback      # unloads and removes both LaunchAgents and the hook entries (backups first); prints by-hand steps
```

The data folder stays: its alerts and logs are the record. To return to the state before install, restore the
`.bak-before-machine-manager-<time>` copies it names.

## Profile

A TOML file the tool reads and never writes. Only `name` is required; a section left out turns its part off.
`profiles/example.toml` shows every section with made-up paths. Sections: `names` (words in alert texts;
`disk_command`, default none, is the command `DISK_LOW` and `CLEANUP_LIST` name; without it `CLEANUP_LIST` names
`mm cleanup`), `service` (`label_prefix`, default
`com.example.machine-manager`; `rollback_notes`; `path_extra`, folders for the service PATH), `sizes`, `live_tools` (process names of a live build), `memory_guard`
(an external guard's heartbeat), `queue` (adapter `fifo-gates`), `kinds` (machine-only and pool job kinds), `ci`
(adapter `github-gh`, read-only; `runner_labels`, optional: `mm resources` lists the self-hosted runners that carry
every one of these labels, as `runs-on` matches; the list needs admin access to the repository, and a failed read
shows only as the `UNKNOWN` runner record `id=runners`, never a read error or an alert), `delivery` (adapter `claude-code-hook`), `trim` (the guarded cache trim), `deletes`
(`rules`, `cleanup`, `forbidden_parts`, `protected_roots`), `recovery` (`expected_jobs`: `{name, match}` regular
expressions over process command lines, checked after a Mac reboot), `text_line_max` (default 4096, from 256 to
1048576: the longest line any pattern sees, "Agent-written files", item 7), `ready_work_dir` (default `""` = off: the
folder of ready-work files, "Ready work"), `ready_work_owners` (default `[]`: owners whose file must be there),
`hygiene` (the guards of `mm reclaim`, "Worktree and cache hygiene"), `notify` (phone notifications, off unless
`enabled = true`; [NOTIFY.md](NOTIFY.md)). Placeholders: `{data}`, `{user_tmp}`,
`{claude_tmp}`, `~`. The schema is `schemas/profile.schema.json`.

An `own_files` rule (`slot_dir`, default `evidence`; `files`) names folders and files in the data folder. Each name
is used as written, never normalized, and must be made of plain relative parts (`state/decisions.log.1` is fine). An
absolute or empty name, a name with a NUL character, a `..` part (also one that stays inside), a `.` or empty part,
or a link at any part below the data folder is refused: one KEEP line in `deletes.log`, never a delete. The rule's
other names still run, also when one name cannot be checked (a KEEP line for it), and a refused `slot_dir` gives no
slot candidates. A value of the wrong type refuses all its names with one KEEP line: `files` that is not a list (one
text is never read letter by letter), or `slot_dir` or `slot_pattern` that is not a text (then no slot candidates).
The real data folder is opened once per rule without following a link (a link there, or a folder that changed while
it was opened, refuses the whole rule), and every check and delete goes through folder descriptors from it, each
part opened without following a link, so a part swapped for a link after the checks is refused. The data folder and
every folder above it must belong to the owner: those are not checked. A folder candidate that holds a link
anywhere inside is refused (`holds a link`), and a slot that is a link gives a KEEP line. These checks stop wrong
names and links set up beforehand; they cannot stop another process of the same user that moves or replaces files in
the data folder during a delete pass. `mm check` shows the name and type problems as `E_PROFILE`.

Clean-up list rule types (`deletes.cleanup`) are `git_worktrees`, `git_branches`, `stale_children`, `paths` and
`caches` ("Worktree and cache hygiene").
A `git_worktrees` rule may set `keep = ["journal-*"]`: case-sensitive `fnmatch` patterns on each tree folder's
base name. The first matching pattern gives a KEEP item with reason `kept by the profile (keep: <pattern>)`,
no command and no inner cache candidates. An empty list, or no `keep`, preserves the usual merged-and-clean rule.

## Worktree and cache hygiene

Stale git worktrees and bloated caches: found in the cleanup-list pass, alerted, and removed only by `mm reclaim`.
Every key is optional; a profile without them behaves exactly as before (cleanup list, alerts, `mm status`,
`deletes.log`).

Profile keys of a `git_worktrees` rule (`profiles/example.toml` shows each):

- `stale_hours` (number > 0; the example uses 24): a clean tree untouched this long is STALE. Without it the rule
  finds no stale tree (and its other hygiene keys have no effect). With it, `merged_into` is optional.
- `stale_gb` (number > 0): a tree of this size or larger that is not STALE goes into the `large` list and counts
  for `STALE_WORKTREES` ("M over stale_gb"); it never makes a tree eligible.
- `superseded_marker` (a plain file name, no `/`): a tree whose top folder holds a regular file of this name (lstat,
  no link) is superseded: STALE at once. That file, untracked, is not counted as a change, but `git worktree remove`
  (never `--force`) refuses a tree with an untracked file: the marker must be ignored by git (`.gitignore` or
  `info/exclude`), else the tree ends as `KEEP git_failed`.
- `pins_file` (absolute path): a JSON list of absolute paths, or `{"paths": [...]}`: the pin set. A tree equal to,
  under or above a listed path is PINNED (a pin inside a tree pins the tree); a tree related to no path of a
  readable pin set is superseded. A pins file that is missing, unreadable, not JSON or of the wrong shape (a path
  holding a NUL is not absolute) makes every tree of the rule PINNED (fail closed), with that reason.
- `pins` (list of absolute paths): pinned too (added to the pins file's set). An entry that does not expand to an
  absolute path when it is used makes the pin set unknown: every tree of the rule is PINNED (one bad entry never
  drops the others silently).

A dirty tree (uncommitted or untracked changes) is always `KEEP dirty`; there is no option to remove one (git refuses
it anyway). `git worktree remove` also deletes the tree's **ignored** files (local data, `.env` files, build output),
which "clean" does not count: keep such data out of worktrees, or pin or protect the tree. The last check right
before the removal looks again at the tree's top folder only (it still exists and has the same identity), not inside
it: an ignored file created inside the tree after its walk (while `hold_command` or `lsof` runs) is removed by
`git worktree remove` without a protect or `forbidden_parts` check; tracked and untracked changes are still refused
by git.

A `caches` rule: `id` (required), `type = "caches"`, `paths` (absolute folders; a path that is `/`, is or holds the
home folder, or is, holds or lies under the mm data folder, is an error), `max_gb` (at or above: `CACHE_BLOAT`; without it no bloat alert),
`protected` (true: reported, never offered to reclaim), `queue_independent` (true: a busy queue does not hold this
cache), `min_age_hours` (default 1: an entry is offered only when nothing in it changed for this long). Any other key
is an error.

The profile's `[hygiene]` table holds the whole-machine guards of `mm reclaim`: `holds_files` (JSON files of held
roots), `holds_keys` (the list keys in them that hold paths, default none; every key starting with `added` whose
value is an object, or a list of objects, with a list `paths` of absolute paths adds those paths; any other value
of an `added*` key makes the holds file unreadable), `hold_command` (an argument list; the path is appended as the
last word; no shell; exit 0 = not held), `hold_command_timeout_s` (default 10, at most 600) and `protect` (absolute
paths, or `fnmatch` globs, e.g. `/*/kits/*` or `~/kits/*`; every entry, glob or not, starts with `/`, with `~` alone
or `~/`, or with one of the placeholders `{claude_tmp}`, `{data}`, `{code}`, `{user_tmp}`, which are expanded before
matching). A protect path or glob protects the path it names or matches, everything under it and everything above it
(for a glob: a folder above the item matches, or the walk of the item meets an entry that matches). In a protect glob
`*` (and `?`) also matches `/`: `/*/runner-tree` matches `/a/b/runner-tree` at any depth, so a glob protects more
than it seems to, never less; write the literal folders out where that matters. A protect entry that does not expand
to an absolute path when it is used refuses every item (`KEEP protected`, "unusable protect entry"). Every hygiene
path is expanded again where it is used and is never used relative to the current folder (for example `~/...` while
HOME is not absolute): a cache path that does not expand to an absolute path is one `KEEP protected` item ("unusable
cache path"; its entries are never offered; detection counts it as `unknown`), a `pins_file` makes the pin set
unknown (every tree of the rule PINNED), a `holds_files` entry refuses every item of the run (`holds_unreadable`,
exit 3), the `hold_command` program refuses each item (`held_command`), and a stale rule's `repo` or a root is one
`KEEP protected` item (detection counts it as `unknown`, so it raises no alert by itself; its cleanup-list item is a
KEEP item with the reason `protected` and no command). A wrong type, a relative path or glob, an unknown
`{placeholder}` or `~user` (in any hygiene path: `protect`, `pins`, `pins_file`, `holds_files`, `hold_command`, a
cache path), a path whose placeholder expands to a relative path (a path that starts with `{user_tmp}` or `~` is
judged where it is used, as above), `stale_hours <= 0`, a `caches` rule without `id`, or an unknown key in
`[hygiene]` or a `caches` rule is `E_PROFILE` naming the key, on every load and in `mm check`. Every path compare
(holds, pins, protect, the candidates) is case-sensitive, also on a case-insensitive volume: write the paths in their
real case.

Settings (`settings.default.toml`, `[hygiene]`; authority: the owner):
`hygiene.apply_enabled` (default false; false: `mm reclaim --apply` refuses, exit 3, `apply_disabled`),
`hygiene.scheduled` (default false; true with `apply_enabled` and actions on: the supervisor runs the same
`mm reclaim --apply` after each cleanup-list pass, never otherwise), `hygiene.lsof_timeout_s` (default 20, range
1-120 s: one in-use check of one tree or one cache entry), `hygiene.walk_limit_s` (default 60, range 1-600 s) and
`hygiene.walk_max_files` (default 2000000, range 1000-10000000): one size and newest-change walk of one path; a longer
walk is UNKNOWN.

Detection runs inside the cleanup-list pass (`deletes.cleanup_list_hours`), never on the tick, and only reads. For
each worktree the cleanup list accepts (listed by `git worktree list`, its `.git` file checked, not kept by `keep`):
clean (`git status --porcelain`, untracked normal), merged (`merged_into`), locked (`git worktree list --porcelain`),
pinned, superseded, and one bounded walk (no link followed, no `deletes.forbidden_parts` entry entered) for the
newest change and the size (allocated blocks, as `du`). The age of an entry is its newest of mtime and ctime, so a
tree copied or extracted with old mtimes is new. The state, first rule first: PINNED (also an unknown pin set),
LOCKED, DIRTY, STALE at once (superseded), UNKNOWN (no age), STALE (untouched `stale_hours` or longer, the limit
included), else FRESH (a newest change in the future is FRESH). A cache is BLOAT at `max_gb` (10^9 bytes) or more,
UNKNOWN when its walk did not finish. A tree whose walk did not finish is never eligible, so a superseded one is
UNKNOWN too: it counts under `unknown` (not `stale`), raises no alert by itself, and its cleanup-list item is a KEEP
item with the reason `walk_unknown` and no command. A STALE tree that the merged-and-clean rule does not list, and a
BLOAT cache, become cleanup-list items with `kind`, `state`, `immediate`, `newest_age_h` and the command
`mm reclaim --apply --path <p>` (a protected cache: a KEEP item without a command); they never count in
`CLEANUP_LIST`. `deletes-last.json`'s `list` gains `hygiene: {"stale": [[path, gb, age_h]...] (STALE trees), "large":
[[path, gb, age_h]...] (at or over `stale_gb`, not STALE), "bloat": [[path, gb, limit_gb]...], "unknown": [path...]}`.

Alerts (ATTENTION; only with a stale or caches rule): `STALE_WORKTREES` while `stale` or `large` is not empty:
"N stale worktrees, X GB; M over stale_gb; oldest <path> (<age> h); run mm reclaim (dry run)" (X: the GB of the
stale trees; the "M over stale_gb" part only when M > 0; oldest of the stale trees, else of the large ones; value
N + M); `CACHE_BLOAT:<12 hex of the path's sha256>` "cache <path> holds X GB (limit Y GB)" (value: GB). Both say
`mm reclaim`. A path that is only UNKNOWN raises neither. `mm status` then adds its own last line
`hygiene stale_worktrees=N stale_gb=X cache_bloat=M` (from the last pass; `none` before the first), after the at
most 5 usual lines, so it is never cut off.

```sh
mm reclaim                                   # dry run: one line per candidate, nothing deleted
mm reclaim --apply                           # every eligible item (hygiene.apply_enabled = true)
mm reclaim --apply --path /opt/example/worktrees/feature-a   # acts on this candidate only (its real path)
mm reclaim [--apply] [--path P]... [--json]
```

The dry run scans afresh, checks every refusal, and prints `reclaim=WOULD-REMOVE kind=worktree|cache path=<p> gb=<x>
why=<text>` or `reclaim=KEEP kind=... path=<p> why=<reason>` (a cache gives one line per direct entry; `--path` may
name a configured cache folder for all its entries: an empty one gives `reclaim=none` and exit 0, one that is a link
gives `KEEP link` and exit 3). Every candidate of the scan is listed, also with `--path`: only the named ones are
acted on; the others keep their scan verb (`WOULD-REMOVE` or `KEEP`, also with `--apply`) and never change the exit
code, with one exception: any error stops the run, also an error while the checks of an item that `--path` did not
name ran (the items after it, named ones included, end `KEEP error` "not tried", exit 3). One `mm reclaim` runs at a
time, manual or scheduled: each takes an exclusive lock on `state/reclaim.lock` of its data folder without waiting;
while another run holds it, the run does nothing, keeps the old receipt and exits 4 (`reclaim_running`). A lock that
cannot be taken (`state/reclaim.lock` is a folder, a FIFO or a link, or cannot be opened) ends the run with exit 3,
reason `error`, nothing done and no receipt written (the old one is kept). The lock belongs to the data folder: two
runs with different data folders (`--data`, `MM_DATA`) on one profile are not serialised. With `--apply`, each eligible item is checked again right before its
action (a new scan of the item and every refusal), the cheap checks (identity, existence, the queue and its
`.gate.lock`) once more right before the action itself, and then it is acted on. Refusals (a KEEP line in
`deletes.log`, `guard=<reason>: <detail>`), in the order named: `gone` (no refusal for the exit code), `changed`
(st_dev or st_ino differ from the scan, or git no longer lists the tree), `kept` (the rule's `keep` matches the tree
at the re-check), `link` (a link in the path or a `.git` that is not the listed gitdir), `protected` (a `protect` path
or glob, `deletes.forbidden_parts` (also an entry of that name inside the item), `deletes.protected_roots` (also a
protected root or the mm data folder inside the item), a protected cache), `walk_unknown` (the item's bounded walk
did not finish: over `hygiene.walk_max_files`, over `hygiene.walk_limit_s`, or an unreadable entry; the protect
globs and `deletes.forbidden_parts` below it were not checked, so it is never eligible, a superseded tree included),
`holds_unreadable` and `held` (equal to,
under or above a held root), `pinned`, `locked`, `dirty`, `unmerged` (the rule has `merged_into`, HEAD is not in it,
and no upstream of the branch holds HEAD), `fresh` (FRESH; a cache entry younger than `min_age_hours`; an UNKNOWN
age comes from an unfinished walk and is already `walk_unknown`),
`queue_busy` (a busy slot, a held `.gate.lock`, or a queue that cannot be read), `held_command` (exit other than 0, a
timeout or a start error), `in_use_unknown` and `in_use` (a process has its working folder, an open file or a mapping
in the path: `lsof -n -P +D <path>` per tree and per cache entry on macOS (a file entry: `lsof -n -P -- <path>`),
each within `hygiene.lsof_timeout_s`;
`/proc/<pid>/cwd`, `fd` and `maps` on Linux; a timeout, an error, lsof exit 1 with a message on stderr, or an
unreadable entry of one of the user's own processes is `in_use_unknown`). On macOS, an mm that does not run as root
sees only its own user's processes: R2 then covers that user's processes only. A holds file that is missing,
unreadable, not JSON, whose named key is not a list of absolute paths, or whose `added*` key has another shape
refuses every item of the run.

Actions: a worktree goes only by `git -C <repo> worktree remove <path>` (the guarded git of the cleanup list; never
`--force`, never a delete by mm; a failure is `KEEP git_failed`). A cache entry goes only through descriptors, from
the top down: the real cache folder is opened without following a link, the entry is opened at it without following
a link and must have the scan's (st_dev, st_ino), and its contents are walked with `os.fwalk` (no link followed) and
removed with unlink and rmdir at each folder's descriptor; nothing below the cache folder is opened or removed by an
absolute path. A link inside an entry, also one swapped in while the entry is being removed, is neither followed nor
removed (`KEEP link`, with the bytes freed so far); an entry that is only partly removed is `KEEP partial` with the
bytes freed. The cache folder stays. Because the delete works through the open descriptors, an entry (or a folder
inside it) that someone moves out of the cache while mm clears it is still cleared where it now is: only its own
files and folders (the inodes mm opened in the cache), never anything that was not in the cache; the item then ends
`KEEP changed`. Never `git prune`,
`git gc`, a branch deletion or a shell. Bytes are allocated blocks (as `du`), in the dry run and in apply. An error
while an item is handled ends it as `KEEP error` and stops the run (no further action; exit 3); the receipt is always
written, and `mm reclaim` prints no traceback (at worst one `E_RECLAIM` line). Each item is one `deletes.log` line:
`RECLAIMED` (with `bytes=`), `WOULD-RECLAIM` or `KEEP`. The receipt `state/reclaim-last.json` (written atomically;
`--json` prints it): `{"schema": "mm.reclaim-receipt.v1", "time" (epoch seconds), "machine", "mode":
"dry-run"|"apply", "exit", "reason" (null, or the refusal of the whole run: `apply_disabled`, `not_a_candidate`,
`holds_unreadable`, `profile`, `error`; `reclaim_running` and an `error` of the lock are printed and in `--json`
only, the file is not written), "items": [{"kind", "rule", "path", "verb", "reason", "bytes"}],
"freed_bytes"}`; a `KEEP` item's "reason" is the text of its `deletes.log` guard, `<word>: <detail>` (or `<word>`
when there is no detail), whose first word is the stable reason word; the plain `reclaim=KEEP` line shows the word
only. A path that vanished between the scan and the action (also while hold_command or lsof ran) is `KEEP gone`,
which never makes the exit code 3. Exit codes: 0 every eligible item done (also none; a dry run without a refusal of the whole run);
3 a refusal of an item `--path` named (a cache entry that is only `fresh` does not count for `--path <cache>`), an
eligible item refused at its re-check or failed, an error, or a refusal of the whole run (`--path` not a candidate,
`apply_disabled`, a holds file, the profile), also in a dry run; 4 the queue is busy and nothing was done, or another
`mm reclaim` holds `state/reclaim.lock`. A scheduled
run writes the same receipt and lines; a refused run raises no new alert.

## Pools

Use `[[pools]]` for GitHub Actions, fixed capacity, or a resource read by a script. Each entry has an `id` and an
`adapter`. A `github-gh` entry has the same GitHub fields as the existing `[ci]` section (`repo`, `billing_path`,
`guard_argv`, guard arguments and command templates).
Replace `[ci]` with the entries; combining both forms is an error. Existing `[ci]` profiles keep their behavior,
alert keys and files.

```toml
[[pools]]
id = "primary"
adapter = "github-gh"
repo = "example/project"
billing_path = "/organizations/example/settings/billing/usage"
guard_argv = ["/path/to/ci-budget-guard"]
guard_args = { default = ["--kind", "{kind}", "--shards", "{shards}"] }
scratch_command = "prepare-ci-branch {branch}"
reserve_minutes = 300

[[pools]]
id = "secondary"
adapter = "github-gh"
repo = "other-example/project"
billing_path = "/organizations/other-example/settings/billing/usage"
guard_argv = ["/path/to/other-ci-budget-guard"]
guard_args = { default = ["--kind", "{kind}", "--shards", "{shards}"] }
scratch_command = "prepare-other-ci-branch {branch}"
reserve_minutes = 600
```

An id is 1..80 ASCII letters, digits, dots, `-` or `_`, starts with a letter or digit, and is unique without regard
to case. For `github-gh`, optional `included_minutes` and `reserve_minutes` override `github.included_minutes` and
`github.reserve_minutes` for that pool. All other GitHub settings, including stop/near thresholds and read
intervals, inherit the global `[github]` settings. A capacity override does not change those alert thresholds.
Use a budget guard for each pool that enforces the account's actual limits.

Each pool has its own worker, cached read under `state/pools/<id>/`, status (`pools/<id>.json`), and alert keys
(`POOL:<id>:...`). GitHub pools also have watched runs (`state/pools/<id>/watch.json`). A failed or stale pool does not invalidate another
pool's read. `mm resources` shows every configured pool and its runners. `mm place` tries pools in profile order,
checks each pool's reserve and budget-stop alert, and tries the next pool if a guard refuses. It prints only the
selected pool's commands and never dispatches them itself.

With multiple pools, select a GitHub pool when watching a run: `mm watch 123456 --pool secondary --note go-test`.
GitHub placement's printed watch command already includes `--pool`. With one entry the pool is selected automatically.
`mm watch` does not apply to `static` or `command` pools.


### General pool adapters

`static` describes a fixed capacity maintained by the owner. Its `left` defaults to `total`; `mm` does not decrement
it after printing a placement recommendation. Use `command` when actual use needs to be read from another system.
Both use capacity, reserve and job cost in their own `unit` (`credits`, `tasks`, `slots`, or another lower-case word).

```toml
[[pools]]
id = "agent-credits"
adapter = "static"
unit = "credits"
total = 100
left = 80
reserve = 10
job_cost = 2
plan_cost = 1
start_argv = ["agent-submit", "--kind", "{kind}", "--shards", "{shards}"]

[[pools]]
id = "cloud-tasks"
adapter = "command"
unit = "tasks"
reserve = 2
job_cost = 1
read_argv = ["/opt/example/read-cloud-capacity"]
start_argv = ["cloud-submit", "--kind", "{kind}", "--sha", "{sha}"]
timeout_s = 10
max_bytes = 65536
read_interval_s = 60
stale_after_s = 300
```

A job kind must still appear in `[kinds.pool]`, whose value limits the shard count. The job cost is
`plan_cost + shards * job_cost`; `plan_cost` defaults to 0. Optional `job_costs = { go-test = 3 }` overrides
`job_cost` for named kinds. Placement requires enough remaining capacity to stay above the pool's reserve after
that full cost. Costs and capacity are never compared across different units.

`start_argv` is an argument list in the trusted profile. The executable word is literal; its arguments may use
`{kind}`, `{shards}`, `{sha}`, `{branch}`,
`{crate}`, `{diff_base}`, `{race}`, `{packages}`, and `{pool}`. Each filled argument is shell-quoted before display.
A required request value that is missing prevents that placement. `mm place` prints the selected start command;
it never executes it. A read command's output cannot supply or change a start command.

For SSH submission, add `ssh_argv = ["ssh", "build-host"]` and keep `start_argv` as the remote argument list.
`ssh_argv` contains 2..64 fixed nonempty words, starts with an executable whose basename is `ssh`, and allows no
placeholders or control characters. The template fills `start_argv`, quotes it once into a single remote command,
then quotes the SSH transport and that final command for display. A direct `ssh` executable in `start_argv` and
shell `-c` modes are rejected. Other wrappers that interpret arguments as source require explicit care: the
template engine fills arguments, not arbitrary embedded shell snippets.


A `command` script prints one JSON object matching `schemas/pool-read.schema.json`, for example:

```json
{"schema_version":1,"read_time":1800000000,"state":"GREEN","capacity":{"unit":"tasks","total":20,"left":12},"load":{"running":3,"queued":0}}
```

`read_time` is the resource's read time in epoch seconds. It must be fresh, and `capacity.unit` must match the
profile. Total and remaining capacity are finite nonnegative numbers, with `left <= total`; queued and running
counts are nonnegative integers. Supported states are `GREEN`, `STEADY`, `AMBER`, `RED`, and `UNKNOWN`; `why` is an
optional explanation. A stale, malformed, nonfinite, oversized or failed read yields `UNKNOWN` and cannot be placed.
A pool in `RED` or `UNKNOWN` is unavailable for placement.

The supervisor reads command pools in background workers. Placement uses those cached snapshots and never runs
the read script itself. A command pool stays `UNKNOWN` until the first successful supervisor read. Static profile
capacity is available immediately, without a supervisor read.

Read scripts must only report resource status. Each runs in a private child session; timeout, excessive output,
supervisor stop and successful completion clean up its remaining process group. Cleanup never selects a group
from script output or request text. Scripts must not detach background services into another session.

Reads have a time limit (default 10 s, range 0.1..30) and an output limit (default 65536 bytes, range
1024..1048576). `read_cwd` optionally selects the script's working directory. `read_interval_s` defaults to 60 s
(range 1..3600; at most one read is started per supervisor tick), and `stale_after_s` defaults to 300 s
(range 1..86400). A read failure affects only that pool. `mm resources` continues to read cached files without
running scripts or contacting a remote service. Optional `location` defaults to `cloud`.

## Settings

Thresholds and switches live in `settings.default.toml` (every key with its unit). A data folder's `settings.toml`
overrides only the keys it names; an unknown key or a bad value is a problem (`SETTINGS_BAD`), and the last good
values stay in force. The public defaults are safe: `mode.observe = true`, `mode.slot_writes = "off"`,
`deletes.enabled = false`, `launch_gate.enabled = false`, `pause_newest_call.enabled = false`, `banner.enabled = false`.

`mm settings show [KEY|SECTION]` prints the settings in force, one line per key in `settings.default.toml`'s order:
`key=value default=value differs=yes|no`. A bool shows as `true` or `false`; a text setting (`mode.slots_file`,
`heartbeat.url`) is always JSON-quoted, masked and cleaned, and `heartbeat.url` shows only as `<scheme>://<host>/...`;
a choice (`mode.slot_writes`) shows as its bare word; values are as written (`slots.cores=0`, not the core count). A section name shows its keys. It only reads: no file is written and no supervisor is needed. When
`settings.toml` is bad, the first line is its `SETTINGS_BAD` alert line, the values shown are the ones in force (the
last good values, else the defaults), and the exit code is 1. `--json` gives one object, its keys sorted:
`{"in_force": "current"|"last_good"|"none", "problem", "settings": {key: {"value", "default", "differs"}}}`. An
unknown key or section is one `E_USAGE` line (exit 2).

`ready_work.idle_minutes` (default 15, range 5-120) is how long free slots and ready work must last together before
`IDLE_WITH_WORK`; `ready_work.stale_minutes` (default 90, range 15-720) is the age at which a ready-work file is
stale (`READY_WORK_STALE`). Authority: the owner. See "Ready work".

`deletes.cleanup_list_hours` controls how often the clean-up list is refreshed (default 24 h).
`mm cleanup` shows the raw profile inventory. Its `du` sizes, tree and branch suggestions and shared temporary paths
do not contribute to `CLEANUP_LIST`. The alert uses the exact owner-review rows below and measures APFS private
bytes on Data. `deletes.cleanup_attention_gb` makes it ATTENTION at that many GB (10^9 bytes; default 10, range
0-10000, 0 = off; authority: the owner). A nonempty review is also ATTENTION below `disk.cache_action_disk_gb`.
The separate disk warning does not depend on a review.

After checking ownership, readers and open record bindings, the storage manager can publish a local atomic
`state/cleanup-reclaim.json` in the profile's MM data folder, mode 0600. It has `schema_version: 1`, `machine_id`,
integer epoch seconds `measured_at`, and `rows`. Each row has `id`, `owner`, `review_sha256`, `disposition`
(`reviewable` or `approved`), and `leaves`. Each leaf has a canonical absolute `path` on Data and `identity`
as `[dev, ino, uid, mode, nlink, size, mtime_ns, ctime_ns]`. The storage manager removes held rows and refreshes the
feed after checking again. The supervisor samples it every 30 seconds in a background worker. Missing, stale
(10 minutes), duplicate, unreadable, linked or unsupported input cannot supply reclaim bytes. Changed leaves hold
their entire row. Refs, directories and shared Claude temp do not qualify. This feed grants no deletion authority.

System CPU above `slots.red_sys_pct` for `slots.sustain_samples` (defaults 40% and 2 samples) needs a current memory
sign for RED: kernel pressure at least 2, any swap growth in the last 60 s, or compressor growth in the last 60 s
above `slots.red_sys_comp_growth_mb_60s` (default 256 MB). Without a sign, this rule gives AMBER with a
`no memory sign` reason. The owner can set `slots.red_sys_needs_memory_sign = false` in the data folder's
`settings.toml` to restore system CPU alone giving RED. Other RED rules still apply independently.
A compressor over `slots.red_comp_mb` (default 0 = off; range 0-100000 MB) is RED `compressor at N MB (near its
ceiling)`, a critical reason (it pauses the newest call).

status.json older than `other.heartbeat_max_age_s` (default 90 s) is stale: `mm status` says `E_STALE` (it uses 90 s
when it cannot read the settings), the hook says `SELF_STALE`. `mm place` and the launch gate use status.json's state
only while it is younger than `other.status_fresh_s` (default 60 s, range 15-3600); else `mm place` takes one sample
and the gate stays open. `mm drill` keeps its own stricter 30 s, and refuses while `schedule.tick_s` is over 20 s.

GREEN needs load1 strictly below `slots.green_load1_per_core` times the core count (default 0.8, range 0.1-4), as well
as the load5 band. A slot raise needs `slots.raise_green_minutes` of GREEN while enough calls wait and all slots stay
busy. Two rules stop the count from flapping at the AMBER free-memory border: a raise also needs free memory of at
least `slots.amber_free_pct` plus `slots.raise_free_margin_pct` (default 5, range 0-50; 0 = no such check, also when
free memory is unknown; with a margin, unknown free memory gives no raise), and `slots.raise_hold_after_down_minutes`
(default 15, range 0-240; 0 = off) since the last step down. Every hold must pass, so the longest one wins. A raise
that only these two rules refuse writes one `HOLD slots N: raise held: ...` line to `decisions.log` (the free margin,
unknown free memory, or the time since the step down), at most once per 10 min while the same kind of hold lasts.
Steps down, RED, a pin and `mm event` events are not changed by them. Without an active pin, a count that would end
the tick above `slots.ceiling` (after the ceiling is lowered, or when a pin above it ends) goes to the ceiling at once,
in one write, in any state but RED (RED goes to the floor, which is never above the ceiling); the reason is
`above ceiling: N > ceiling M`. It is a step down, so the raise hold follows it. An active pin above the ceiling is
kept until it ends. In safe mode the first tick writes only the safe-mode count, at most `safe_mode.slots`: when that
is above the ceiling, a later tick steps down to the ceiling. A count below `slots.floor` (after the floor is raised)
is not raised to it; only a GREEN raise with demand, or a pin, raises it. A pin (`override.json`, from `mm slots pin`)
is active only while it is an object with a finite number `until` later than now and an integer `slots` (7.0 counts;
a bool or a text does not), clamped to 1-16. Anything else (no `slots`, an `until` that is not a number or not
finite) is no pin: the tick goes on without it, and `SLOT_STATE:pin` (ATTENTION, held 30 min) says
`slot pin invalid: <reason>; override.json is not used, ...` (do: `mm slots unpin`). An ended pin is no pin, and no
alert. The count's last step down and last change follow the tick's final count, also when safe mode lowers it.
The controller's saved times (in
`state/controller.json`) must be finite numbers at most 60 s in the future; null is valid only in the GREEN and
demand spans (`green_since`, `demand_since`), which the controller itself sets to null. An invalid one, a `controller`
that is not an object (also null, `[]`, `false`, `0`, `""`), is repaired on the tick it is read (an invalid last step
down is dropped, so a step down never waits; the GREEN and demand spans restart; any other time becomes now), no raise
follows for one full `slots.raise_hold_after_down_minutes` from then ("raise held: N min since the controller state
was repaired < 15 min"), and `SLOT_STATE` (ATTENTION, held 30 min) says `slot controller state invalid: <keys>; no
raise for one full hold (slots.raise_hold_after_down_minutes)` (`state` for a non-object). Only a real absence of
`state/controller.json` is a first start, with no hold. Anything else that is not a JSON object (a read error, a link,
also a dangling one, which is never followed, not a regular file, bad JSON) is kept: its bytes (for a link, one line
naming its target) go to a new file, `state/controller.json.unreadable` (else `.unreadable.2` to `.unreadable.9`;
created with `O_EXCL|O_NOFOLLOW`, mode 0600, so an existing copy is never replaced and nothing is deleted). A fresh
record then starts with the same full hold before a raise, and `SLOT_STATE` says `state/controller.json unreadable
(<error>), kept as state/<copy>; a fresh record starts, no raise for one full hold
(slots.raise_hold_after_down_minutes)`. While the copy fails, `state/controller.json` is not replaced, no raise is
made (steps down still are), the copy is tried again each tick, and `SLOT_STATE` says `state/controller.json
unreadable (<error>), its copy failed (<error>); the file is kept and not replaced, no raise until the copy works
(tried each tick)`. GREEN also needs free disk of at least `slots.green_disk_gb` (default 0 = follow `disk.recover_gb`; else at
least `slots.red_disk_gb`). `queue.slot_cpu_cores` is the CPU cap per held slot: each call's process tree is counted
once, with one alert per call after two readings over its cap.

### User yield

`[user_yield]` (default off: `enabled = false`) lowers the slot ceiling while a person uses the machine, and ramps
it back up after the person leaves. It changes only the slot count that the slot controller already writes. It never
stops, signals or kills a process, and it writes nothing outside the data folder (no pause file). With
`enabled = false` no probe runs, no command starts and status.json shows
`"user_yield": {"state": "OFF", "cap": null, "reasons": [], "drain_eta_s": null, "since": null,
"last_active_epoch": null}`.

Never run mm with `user_yield` beside another program that also sets the same slot count (for example an older
host script that lowers the slots file while a person works). Two slot owners fight: each one undoes the other.
Stop the other program first, then turn `user_yield` on; never both.

The probes run once per `schedule.ps_s`:

1. Linux monitors: each `/sys/class/drm/card*-*/status` that reads `connected` (at most 64 bytes per file). Screen
   sleep: for each connected monitor mm reads the `dpms` file beside `status` (also at most 64 bytes). `on` (any
   case) is awake; a missing or unreadable `dpms` file is awake too; any other text (`Off`, `Standby`, `Suspend`) is
   asleep. Only awake monitors count for `MONITOR_DRAINING` and `MONITOR_READY`. When at least one monitor is
   connected and every connected monitor sleeps, the machine counts as headless: Linux sessions do not count for that
   tick (`IDLE_FULL`, even with the cable in), but `yield_procs` and `manual_flags` still do. With no connected
   monitor at all, sessions count as before (a remote desktop). With `headless_remote_only = true` and no awake
   monitor (none connected, or all asleep), only remote graphical sessions count (`wayland` or `x11` with `loginctl`
   `Remote=yes`, for example a remote desktop server that starts its own session), with the reason
   `<n> remote session(s)`. Use it when a local desktop session stays open and unlocked on a machine with no
   monitor. SSH logins are `tty` sessions and never count as a person (with either setting); use `yield_procs` or
   `manual_flags` for them. `yield_procs` and `manual_flags` still count.
2. Linux sessions: `loginctl list-sessions` and `loginctl show-session` for each session. A person is a `wayland` or
   `x11` session that is `active`, has class `user`, is not locked, and whose user is not in `ignore_users` and is
   not the user mm runs as, unless `count_own_user = true` (then that user's sessions count too). Lock rule:
   `LockedHint=yes` (any case) means the screen is locked and the session is not a person; a missing `LockedHint`
   (older systemd) means not locked. `loginctl` runs only from `/usr/bin/loginctl`, `/bin/loginctl` or
   `/run/current-system/sw/bin/loginctl` (never from `PATH`).
3. macOS: `/usr/sbin/ioreg` gives the HID idle time and the console session. A person is active when the console
   session is not locked and the idle time is less than `mac_idle_s`.
4. Processes (Linux and macOS): `yield_procs` is a comma list of exact process names. mm compares them with the
   process list it already reads each `schedule.ps_s` (no new command). A name matches the process name, the last
   part of its path, or (Linux) the `ps` name. On Linux only the first 15 bytes are compared, because the kernel cuts
   process names to 15 bytes. Any match is a person (reason `process <name>`). When the process list is not
   available and `yield_procs` is set, the probe `procs` fails (`UNKNOWN`).
5. Manual flags (Linux and macOS): `manual_flags` is a comma list of absolute paths. A path that exists (a file, a
   folder, or a link, even a broken link) is a person (reason `manual flag <path>`). mm only looks; it never creates
   or removes these files. An error other than "not found" (for example no permission) fails the probe
   `manual_flags` (`UNKNOWN`). Use local paths (for example under `/var/tmp` or `/run`): a path on a network mount
   can block mm's tick while the mount does not answer.

The states: `OFF` (feature off), `IDLE_FULL` (no person: no cap), `USER_ACTIVE` (a person: cap `active_slots`, or
`max(1, ceiling - drain_pairs)` when `active_slots` is 0; macOS: `max(1, ceiling - mac_yield_slots)`),
`MONITOR_DRAINING` and `MONITOR_READY` (Linux: a monitor is connected before a login; cap
`max(1, ceiling - drain_pairs)`), and `UNKNOWN` (a probe failed: the `USER_ACTIVE` cap, so the person comes first).
The order: a failed probe (`UNKNOWN`) comes first, then a manual flag, a process or a person (`USER_ACTIVE`, the
platform's `USER_ACTIVE` cap), then the monitor drain, then `IDLE_FULL`.

`last_active_epoch` in the `user_yield` object (status.json and `mm resources --json`) is the time in whole Unix
seconds of the latest tick whose state was `USER_ACTIVE` or `UNKNOWN`, or `null` if there was none. It stays after the
person leaves and over a restart (it is kept in the controller state), and it is `null` while the feature is off. A
reader that wants to know if a person was active since a run started checks `last_active_epoch >= run_start`, and
uses the status record's `time` to see that the record is fresh.
A probe fails when the command is missing, times out (`probe_timeout_s`; all commands of one probe run together get
at most 3 x `probe_timeout_s`), ends with an exit code that is not 0, gives more than 64 KiB, or gives text that does
not parse. More than 64 sessions (for example many SSH or tmux sessions) also give `UNKNOWN`.

The cap is always 1 to `slots.ceiling` and wins over a pin and the ceiling; below `slots.floor` the floor follows the
cap. The count goes down to the cap at once. After the cap ends, the first step up comes one `ramp_up_step_s` later,
then one slot per `ramp_up_step_s`, only in GREEN, up to the count saved when the cap started, never above the
ceiling or a pin. A raise hold from a RED or AMBER step down, or from a repaired controller state, also stops the ramp
until `slots.raise_hold_after_down_minutes` has passed; the saved count stays and the ramp goes on after the hold. A
lowering by the cap itself starts no hold. After the feature is turned off, an old `user_yield` object can stay in the
controller state, and a RED or AMBER step down can still stamp it. This does no harm: nothing reads it while the
feature is off.

`USER_YIELD` (ATTENTION) comes after 3 failed probe runs in a row and clears after a good run; its text names the
probe and its error (masked). `mm explain USER_YIELD` shows what it means and what to check, also when it is not
active. `banner_file` (default `""` = no banner) names a `.txt` file in the data folder (`login-banner.txt`; no `/`, no
leading `.`, not a file mm writes itself). mm writes one plain line there when the state changes (at most once per
60 s otherwise), never through a link. After a failed write the next try waits 60 s. When the feature is turned off,
or on the first tick after a start with the feature off and the file present, mm writes the `IDLE` line once.

| key | default | range | meaning |
| --- | --- | --- | --- |
| `enabled` | `false` | - | the master switch |
| `active_slots` | 0 | 0-16 | Linux cap while a person is active; 0 = `max(1, ceiling - drain_pairs)` |
| `mac_yield_slots` | 2 | 0-8 | macOS: slots to give up while a person is active |
| `mac_idle_s` | 300 | 30-3600 | macOS: idle seconds after which the person counts as away |
| `drain_pairs` | 2 | 0-8 | Linux: slots to give up when a monitor connects before a login (0 = off); must be less than `slots.ceiling` |
| `drain_eta_default_s` | 180 | 0-3600 | the rough drain time shown while draining |
| `ramp_up_step_s` | 60 | 10-3600 | one slot back per this many seconds, GREEN only |
| `ignore_users` | `"greeter,gdm,sddm,lightdm,root"` | - | Linux session users that never count as a person |
| `count_own_user` | `false` | - | Linux: count sessions of the user mm runs as (when the person and mm share an account) |
| `headless_remote_only` | `false` | - | Linux: with no awake monitor, only remote graphical (`Remote=yes`) sessions count |
| `probe_timeout_s` | 5 | 0.5-30 | the time limit of one probe command |
| `banner_file` | `""` | `""` or `^[A-Za-z0-9][A-Za-z0-9_-]{0,58}\.txt$` | the banner file in the data folder |
| `yield_procs` | `""` | at most 32 names of at most 64 bytes | comma list of exact process names; any one running = a person (`""` = off) |
| `manual_flags` | `""` | at most 32 absolute paths, no empty item | comma list of files; any one present = a person (`""` = off) |

### Capacity

`[capacity]` (default off: `enabled = false`) tells a job dispatcher what this machine can take now. It only reports.
It changes no slot count, no slots file, no controller state and no alert. With `enabled = false`, status.json and
`mm resources` stay as they were: no `capacity` key and no line.

One mm, one host entry. Each mm writes only its own machine, as `status.json` -> `capacity.hosts.<host>`. The host
key is `host_name`, or the status record's `machine_id` when `host_name` is `""`. To see several machines, the
dispatcher reads the status of each machine and joins them itself.

The entry gives:

1. `available`: free slots now. It is the smallest of the slot count, the `[user_yield]` cap and the RAM ceiling,
   minus the busy entries. It is never less than 0.
2. `paused`: `true` when the machine state is RED, the tick has no queue record, or the queue record has no slot
   count (`slots unknown`). Then `available` is 0 and both pair lists are empty.
3. `free_p_pairs` and `free_e_pairs`: at most `available` pairs from `p_pairs` and `e_pairs`, copied as you wrote
   them. While a person may use the machine (`USER_ACTIVE`, `MONITOR_DRAINING`, `MONITOR_READY`, `UNKNOWN`), mm drops
   P pairs first (from the end of the list), then E pairs: the fast cores stay with the person. Otherwise mm drops E
   pairs first, then P pairs: the fast cores stay with the work.
4. `max_fsync_slots`: the setting, but not more than the number of offered pairs.
5. `capabilities.tags`: the platform tag (for example `linux-x86_64` or `darwin-arm64`) and `tags`, sorted.
6. `ram`: `available_gb` = machine memory x free % (1 decimal). When `per_slot_gb` is more than 0,
   `ram_ceiling` = busy + floor((`available_gb` - `ram_reserve_gb`) / `per_slot_gb`), at least busy. When that
   floor is more than 1024, `ram_ceiling` is null (no RAM limit).
   `mem_avail_mb` is in the entry only when the memory is known.
7. `reasons`: each limit that is below `slots.ceiling` (the user_yield cap, the RAM ceiling, `slots now`), and
   `machine state RED`, `no queue record` or `slots unknown` when they apply; at most 8.

mm does not know which pairs are in use. Running jobs pin their own CPUs; mm counts busy entries, not pairs. The
pair lists say only how many pairs, and which ones, the dispatcher may give to new jobs.

`mm resources --json` copies the `capacity` object beside `resources`, but only from a fresh status.json whose
`capacity` passes `schemas/capacity.schema.json`. `mm resources` shows one line, for example
`capacity build-host-1: available 3 of 10 (p 0, e 3), user_yield USER_ACTIVE, ram ceiling 6`, or
`capacity unknown: <why>` when the status is stale or the object does not pass the schema.

| key | default | range | meaning |
| --- | --- | --- | --- |
| `enabled` | `false` | - | the master switch |
| `host_name` | `""` | `""` or `^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$` | the host key; `""` = the status record's `machine_id` |
| `p_pairs` | `[]` | each `"a,b"` (two different CPU numbers, 0-9999); at most 64 | performance-core pin pairs, for example `["0,1", "2,3"]` |
| `e_pairs` | `[]` | as `p_pairs` | efficiency-core pin pairs, for example `["8,9"]` |
| `max_fsync_slots` | 1 | 0-64 | most fsync-heavy jobs at once |
| `tags` | `[]` | each `^[a-z0-9][a-z0-9._-]{0,31}$`; at most 16 | extra capability tags, for example `["ext4"]` |
| `per_slot_gb` | 0 | 0-1024 | memory one slot needs; 0 = no RAM ceiling |
| `ram_reserve_gb` | 4 | 0-1024 | memory kept free for the system and the person |

One CPU number in two pairs (in one list, or in `p_pairs` and `e_pairs`) is refused.

### Transport

`[transport]` (default off: `enabled = false`) tells a job dispatcher, for each peer, whether a fast bulk link (for
example a 40 Gb/s cable) answers now. mm reports; the consumer chooses the path. mm moves no data and changes no
route, slot count, alert or notify setting. With `enabled = false`, status.json and `mm resources` stay as they
were: no `transport` key and no line. No probe runs and no thread starts.

How it works:

1. Every `probe_s` seconds (on a supervisor tick; the first tick after a start runs one), mm makes one TCP connect
   to each peer's `address` and `port`, all peers at once, each with the time limit `timeout_ms`. It closes the
   connection at once and sends no byte. The probe runs in every mode (act, observe, off, safe, dry run): it is a
   reading.
2. A peer starts at `UNKNOWN`. After `up_after` good probes in a row it becomes `UP`. After `down_after` failed
   probes in a row it becomes `DOWN`. Each change sets `since`; only a change between `UP` and `DOWN` counts in
   `changes`.
3. While a peer is `UP`, `bulk` is its `fast` label and `tb_connected` is `true`. Otherwise `bulk` is `fallback`
   and `tb_connected` is `false`. A failed probe switches back to `fallback` at once (with `down_after = 1`).
4. `control` is a label only. mm does not probe the control path.

Addresses are IP literals only (IPv4 or IPv6). A host name is a settings error, so no name lookup can block a tick.
The address and the port never appear in status.json or in `mm resources`. A connect error text never reaches an
output. The state is in memory only: a restart starts every peer at `UNKNOWN` with 0 changes. A changed `address`
or `port` starts that peer again at `UNKNOWN`; a removed peer is dropped.

status.json gets `transport` = `{"schema_version": 1, "time": ..., "peers": {"<name>": {"peer", "state", "bulk",
"control", "tb_connected", "probe_ms", "last_probe", "since", "changes"}}}` (`peers` is `{}` with no peers).
`mm resources --json` copies it beside `resources`, but only from a fresh status.json whose `transport` passes
`schemas/transport.schema.json`. `mm resources` shows one line per peer, for example
`transport build-host-1: bulk thunderbolt_40g, UP since 2026-01-01 10:00:00, 3 changes, probe 2 ms`, or
`transport unknown: <why>` when the status is stale or the object does not pass the schema.

```toml
[transport]
enabled = true
fallback = "tailscale"

[[transport.peers]]
name = "build-host-1"      # use the [[machines]] id as the name when the peer is also a fleet machine
address = "192.0.2.10"     # an IP literal; never a host name
port = 22
fast = "thunderbolt_40g"
```

| key | default | range | meaning |
| --- | --- | --- | --- |
| `enabled` | `false` | - | the master switch; `false` = no key, no probe, no thread |
| `probe_s` | 10 | 5-300 | at most one probe round per this many seconds |
| `timeout_ms` | 400 | 50-500 | the connect time limit of one probe |
| `up_after` | 2 | 1-10 | good probes in a row before `UNKNOWN` or `DOWN` becomes `UP` |
| `down_after` | 1 | 1-10 | failed probes in a row before `UNKNOWN` or `UP` becomes `DOWN` |
| `control` | `"tailscale"` | `^[a-z0-9_]{1,32}$` | the control path label (never probed) |
| `fallback` | `"tailscale"` | as `control` | the bulk label while the fast path is not `UP` |
| `peers` | `[]` | at most 8 tables | `[[transport.peers]]` tables (or inline tables) |

Each peer: `name` (required; `^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$`; unique), `address` (required; an IPv4 or IPv6
literal), `port` (1-65535, default 22), `fast` (a label as `control`, default `"fast"`). Other keys are refused.
When the peer is also a `[[machines]]` entry, use its machine id as the name. An IPv6 link-local address (`fe80::`)
has no interface here, so it never connects: use an IPv4 or a routable IPv6 address for a direct cable. `mm settings
show transport` lists the configured peers with their addresses (your own settings, shown on this machine only); a
refused address is quoted, masked, in the settings problem text, as for every other setting.

### Schedules

Every timing in the tool. The supervisor runs one tick every `schedule.tick_s`; each other job runs on the first tick
at or after its interval, so an interval rounds up to whole ticks (at `tick_s` 7, `ps_s` 30 runs every 35 s). Every
span checked once per tick rounds up the same way (`slots.amber_step_interval_s`,
`pause_newest_call.resume_after_green_s`, `slots.raise_green_minutes`, the alert repeats). A changed `settings.toml`
counts from the next tick, the tick's own length from the next wait; no restart is needed, except for
`schedule.watchdog_s`, which takes effect at `mm install`.

| What runs | Setting | Default | Notes |
| --- | --- | --- | --- |
| The tick: memory, swap, compressor, load and CPU readings, the state, the slot controller, the alerts, the pause, the trim's step, the usage state, `status.json`, `resources.json`, the pool's status file, the self-check | `schedule.tick_s` | 10 s | Range 5-30 s (at least 3 samples in the 60 s growth window). Read before each wait. `mm run --tick-seconds N` overrides it (tests; the LaunchAgent does not pass it). |
| Free disk (statvfs) and its trend | `schedule.disk_s` | 300 s | Range 60-600 s. `DISK_LOW` and the RED disk reason wait for it. |
| `ps` and the queue read | `schedule.ps_s` | 30 s | Range 10-60 s. Feeds the slot controller, the pause's newest call, `IDLE_ROOM`, `SLOT_CPU` (two reads over the cap: 2 x `ps_s`) and the trim's drained test (`trim.drained_minutes` rests on these reads). |
| The minute tasks: the queue's history, the memory guard's kills, `mm event` events, power (`pmset`), source ages (`SOURCE_STALE`), the recipient's open tool call, the listed jobs | `schedule.minute_s` | 60 s | Range 10-300 s. |
| A `metrics.csv` row, and `state/counts.json` saved with it | `schedule.metrics_s` | 60 s | Range 10-600 s. An evidence bundle copies the rows of its `evidence.window_minutes`. |
| The readings check: the fast readings against the macOS commands (`READINGS_MISMATCH`) | `schedule.readings_check_hours` | 24 h | Range 1-168 h. Also at each start. macOS only. |
| The watchdog (`mm watchdog`: `SELF_STALE`, the supervisor's restart, the resume of paused calls) | `schedule.watchdog_s` | 60 s | Range 10-600 s, whole seconds: the LaunchAgent's `StartInterval`, written by `mm install`. `mm check` warns when the installed one differs. |
| Folder sizes (`du` of the profile's `[sizes]`) and the `CACHE_5M` share | `disk.sizes_interval_minutes` | 30 min | In a worker thread. |
| The pool read (gh) | `github.read_interval_s` | 600 s | In a worker thread. Its read rule is `github.stale_minutes` (30 min). |
| The watched runs (`mm watch`) | `github.watch_interval_s` | 120 s | Only while a watch is pending. |
| The deletes pass (`WOULD-DELETE` unless deletes are on) | `deletes.interval_minutes` | 180 min | In a worker thread. |
| The cleanup list | `deletes.cleanup_list_hours` | 24 h | With a deletes pass; at most hourly while free disk is under `disk.cache_action_disk_gb`. |
| The dead-man ping | `heartbeat.every_min` | 5 min | Only with `heartbeat.url`. |
| The hook's `INFO WAITER` line (no waiter is live) | `hook.remind_waiter_minutes` | 60 min | Per session. |
| An active alert repeats | `repeat.action_minutes`, `repeat.attention_hours` | 30 min, 3 h | It clears after `repeat.clear_after_minutes` (5 min) absent. |
| The hook | fixed | each event | On each Claude Code event it is entered for (`SessionStart`, `UserPromptSubmit`, `PostToolUse`, `PreToolUse`); 2 s limit. |
| The kernel `log stream` restart | fixed | 60 s | At most once per 60 s (macOS). Kernel events count 30 min for the alert, 2 min for RED. |
| The supervisor's restart of a stale watchdog | fixed | 10 min | At most once per 10 min (installed runs only). |
| `WOULD-PAUSE`, unreadable-slots, `HOLD` (per kind) and unreadable clear-record decision lines; `WOULD-TRIM` | fixed | 10 min; 1 h | At most once per span. |
| The growth windows | fixed | 60 s; 30 min; 6 h | Swap and compressor growth, the memory sign and the pause's readings: 60 s. The swap base: 30 min (samples kept 1900 s). The disk trend: 6 h, from readings at least 30 min apart. |
| The queue sampler's system CPU | fixed | 150 s | Used while its last line is under 150 s old. |
| launchd | fixed | 10 s; 20 s | `ThrottleInterval` (the supervisor's restart) and `ExitTimeOut` (from SIGTERM to the kill). |
| `mm drill memory` | fixed | 30 s; 25 s; 60 s | It trusts status.json up to 30 s old (and refuses while `schedule.tick_s` is over 20 s); 25 s per step; 60 s after its stop. |
| `mm wait`, `mm restart` | fixed | 5 s; 0.25 s | `mm wait --poll` (5 s); `mm restart` polls every 0.25 s within `self.restart_wait_s`. |
| Staleness without settings | fixed | 90 s | `mm status` and the hook use 90 s when they cannot read `other.heartbeat_max_age_s`. |

Counts of ticks, not seconds, so their time scales with `schedule.tick_s`: `self.slow_ticks`, `self.bad_reading_ticks`
(6 ticks: 1 min at 10 s, 3 min at 30 s), the pause cap's `slots.sustain_samples` clear ticks, `SUPERVISOR_ERROR` after
3 failed ticks in a row, and the ticks per state in `state/counts.json`.

`mm check` prints one `W_SCHEDULE <what>; fix: <how>` line for each timing that does not fit
(`mmdecide.timing_warnings`, with vectors). It is a warning: it never fails the check (with no
problem, `check=ok` follows and the exit code is 0), it is never `SETTINGS_BAD`, and it never stops the last good
values. The defaults give none. It reads the settings, not a `--tick-seconds` override. G is the longest status.json
gap of a working supervisor: max(`schedule.tick_s`, `self.max_tick_s`) + `self.max_tick_s`, and at least 1.5 x
`schedule.tick_s` (60 s at the defaults; a tick writes status.json with the time of its start, and the next one starts
after the wait or after a long tick). The checks, in order:

1. `other.heartbeat_max_age_s` under G: a working supervisor reads as stale (`E_STALE`, `SELF_STALE`, a restart).
2. `other.status_fresh_s` under 1.5 x `schedule.tick_s`: `mm place` and the launch gate find status.json old between
   two ticks. Only 1.5 x the tick on purpose: both fail open.
3. With the services (macOS): `self.resume_paused_after_s` under G: the watchdog continues calls a working
   supervisor paused.
4. With the services: `schedule.watchdog_s` over `self.resume_paused_after_s`: a paused call can stay stopped up to
   their sum after the supervisor's last status. The fix names whole seconds (`schedule.watchdog_s` is an int).
5. With the services: `self.watchdog_stale_s` under 1.5 x `schedule.watchdog_s`: `WATCHDOG_STALE` for a watchdog that
   runs on time.
6. With a CI pool: `github.stale_minutes` under 1.5 x `github.read_interval_s`: the pool reads as stale between reads.
   Over 57600 s no `github.stale_minutes` fits (its maximum is 1440), so the fix lowers `github.read_interval_s`.
7. `schedule.ps_s`, `schedule.minute_s` or `schedule.metrics_s` under `schedule.tick_s`: it runs once per tick only.
8. `schedule.metrics_s` over `evidence.window_minutes`: an evidence bundle can hold no metrics row.

On macOS it also says when the installed watchdog's `StartInterval` is not `schedule.watchdog_s` (`mm install` again,
with `mode.observe = true`).

## Agent-written files

Agents may write their own git worktrees (each tree's `.git` file too), the queue's slot and ticket files, and their own
cache folders. Nothing they write there makes the tool run a program, signal a process or delete outside the place the
profile names:

1. **Git.** The cleanup list takes worktrees from the main repository's `git worktree list` (only trees under the
   profile's roots are candidates). It runs git in a tree only when the tree's `.git` is a regular file reading exactly
   `gitdir: <its listed git folder>` (absolute), and then names that folder on git's command line, so git never reads it
   from the tree. Every git call carries `--no-optional-locks -c core.fsmonitor=false -c core.hooksPath=/dev/null`
   and `-c attr.tree=<the empty tree>` (git 2.42 or newer; no filter driver runs on the tree's files), and the status
   skips submodules. Any other tree is a KEEP item with its reason and no command.
2. **The pause.** The slot path must be a regular file (lstat) before lsof runs on it. The pids come from the processes
   that have the newest call's slot file open with write access (lsof, with the time limit
   `pause_newest_call.lsof_timeout_s`), never from its label text; a read-only opener (a waiter's scan) is never paused
   and never named. Each one whose argument list runs the queue's launcher (profile `queue.launcher`, named by its
   absolute path, or by a path relative to that process's working folder; real paths compared) is paused with its
   process tree, as the process list shows it just before the signals (read afresh, never an older reading). Any other
   process is never paused: `PAUSE_REFUSED` names the slot file and its pid. A held slot with no write opener (a
   read-only lock, whose holder lsof cannot show) pauses nothing: `PAUSE_REFUSED` names the slot. A waiter that tries
   a slot has it open read-write for a moment (an accepted limit).
3. **Slot and ticket files.** The queue read and the evidence bundle open each slot and ticket file without following a
   link and without waiting, require a regular file and read at most 4096 bytes. An error costs only that file. A link,
   a FIFO, a socket or any other kind there counts as not held, is never paused through, and raises `SLOT_NOT_A_FILE`
   naming the path. A regular file that cannot be opened or read (mode 000) counts as not held and raises one
   `QUEUE_FILE_UNREADABLE` alert, however many there are: the count and the first 5 paths. Waiting calls raise one
   `QWAIT` alert (the count and the oldest call), never one per ticket.
4. **Links.** Deletes and prunes (`cache_entries`, `command_per_dir`, the cleanup list's commands) check every
   component of the configured folder's path, and of each entry below it, with lstat. A link owned by root (`/tmp`,
   `/var`) is allowed; any other link, or a real path outside the folder, refuses: a KEEP line in `deletes.log` (a KEEP
   item with no command in the cleanup list) and `LINK_SKIPPED` naming the path. Cache entries are deleted through
   folder descriptors opened without following a link, so a folder swapped for a link after the find is never entered.
5. **Markers and failures.** A cache's marker file is opened the same way (no link, no wait, a regular file only, at most
   4096 bytes, invalid UTF-8 replaced): a link, a FIFO or a folder there is no marker. One delete rule that fails never
   stops the others or the cleanup list: its KEEP line in `deletes.log` (`rule=<id>`) and `DELETES_FAILED` name the
   rule and the error. A cleanup list that fails stops no rule: its KEEP line in `deletes.log` (`rule=cleanup_list`)
   and `DELETES_FAILED` name it. A failure of the whole pass (`deletes_job`) means no rule or list result that time:
   `DELETES_FAILED` names `deletes_job` and the error. The cleanup list's alerts (`CLEANUP_LIST`, its `LINK_SKIPPED`
   paths, `DELETES_FAILED` for `cleanup_list`) keep their state until the list runs again
   (`deletes.cleanup_list_hours`), not only until the next deletes pass.
6. **Outputs.** File, folder and ticket names, call labels, paths below agent folders and text read from such files
   reach alert keys and texts, `mm cleanup` and `mm place`. In every output (alert lines, the hook, `mm wait`,
   `mm alerts`, `mm status`, `mm explain`, `mm ack`, `mm cleanup`, `mm place`, `mm resources`, each `--json` form) such
   a value shows cleaned: each control, format or line-separator character (Unicode Cc, Cf, Zl, Zp) and each `|`
   shows as `?`. A plain `key=value` value, an alert id in a line, and such a value inside an alert's text are
   JSON-quoted unless every character is a letter, a digit or one of `._/:@+,~-`. ` | do: ` comes only with the
   alert's own command. A command that would name a value cleaning changes, or that holds a control character, is
   withheld: a line shows `mm explain KEY` (the id shell-quoted when it needs it), `mm explain` shows
   `command=withheld`, `mm cleanup` shows `do=withheld`, and `mm place` gives no commands. Such a value is masked
   before it is quoted, and a text is masked part by part, so a mask never takes a closing quote; a command the mask
   changes is withheld too. The same cleaning holds in every file the tool writes that a person or a tool reads: its
   own logs (`decisions.log`, `errors.log`, `deletes.log`, `events.jsonl`, `alerts.jsonl` and the others: one record
   per line), the evidence bundle (each copied log cleaned line by line, a tab kept only in the tab-separated
   `history.log` and `load.log`; every JSON file with cleaned strings; process names quoted in `ps.txt`) and the
   banner. State files only the tool reads (`alerts-state.json`, `controller.json`, cursor files) may keep raw values;
   every value shown from them is cleaned.
7. **Patterns.** Every regular expression the tool runs over text an agent can make (the mask, the log, ps and
   kernel-line parsers, the profile's patterns over labels, commands, process names and branch names) sees that text
   split at its line feeds, each line cut to the profile's `text_line_max` characters, its end marked `[...cut]`. A URL
   password may hold `/` and `:`; it ends at its `@`, never past the next `://`. A record ends only at a line feed: a
   LINE SEPARATOR, NEL or CR inside a name stays inside its record. A cut never opens a gate: where a pattern decides
   a refusal or a guard, a line too long to see whole counts as a match (the launch gate's `launch_bash_regex`: a
   launch while the machine is RED; `live_tools.path_regexes`: a live run, so a delete or trim waits). Patterns that
   only show, sort or mask text use the cut line. In a kernel suspend line the process name runs to the last
   ` [<pid>] due to `.

## Glossary

States: `GREEN` fine; `STEADY` busy but stable (no raise); `AMBER` slots down one step; `RED` slots to the floor;
`UNKNOWN` no fresh status. Levels: `INFO` (not pushed), `ATTENTION`, `ACTION`. An alert id is its name, plus `:part`
when one name has several alerts. Modes: `act`, `observe` (WOULD lines only), `off` (the off switch), `safe` (safe
mode), `dry` (a test run).

Alerts:
`MEM_RED`, `MEM_AMBER` memory state; `KERNEL_SUSPEND` the kernel suspended a process; `GUARD_KILL` the memory guard
ended a process; `GUARD_DOWN` the memory guard is not alive; `DISK_LOW`, `DISK_TREND` free disk; `CACHE_BIG` the build
cache is large; `TRIM_NEEDED` a trim waits for a drained queue; `TRIM_DONE`, `TRIM_REFUSED` the trim's end;
`CLEANUP_LIST` candidates for a person; `STALE_WORKTREES` stale git worktrees, `CACHE_BLOAT` a cache over its
`max_gb` (both: `mm reclaim`); `CODEX95`, `CODEX98`, `CLAUDE98`, `CLAUDE_PROJ`, `FIVE_H` plan usage;
`CACHE_5M` short prompt-cache writes; `QWAIT` queue calls wait long (one alert: the count and the oldest);
`HEAD_BLOCK` an exclusive call blocks the queue; `PAUSE_REFUSED` the newest call's slot file is held by a process
that is not the queue's launcher, or by a read-only lock; `PAUSE_MAX` a paused call continued (or was gone) after
`pause_newest_call.max_minutes`, one alert for each capped pause;
`SLOT_NOT_A_FILE` a queue slot or ticket path is not a regular file; `LINK_SKIPPED` a delete or prune path goes through
a link; `DELETES_FAILED` a delete rule, the cleanup list or the whole deletes pass failed; `QUEUE_FILE_UNREADABLE`
queue slot or ticket files cannot be opened or read;
`LONG_CALL` a call runs long; `REFUSED` the queue refused a call; `SLOT_CPU` a slot uses much CPU; `IDLE_ROOM` the
queue is idle; `IDLE_WITH_WORK` free slots while ready work waits; `READY_WORK_STALE` a ready-work file is old or bad; `FSEV` the file-event daemon is large; `POWER` on battery; `RESUMED` the machine slept;
`RECIPIENT_WAIT` the recipient waits on one tool call; `JOB_DEAD` a listed job died without a result;
`SOURCE_STALE` a reading source is old; `READINGS_MISMATCH` fast readings disagree with the macOS commands;
`OFF` the off switch is on; `SETTINGS_BAD` the settings file is invalid; `SUPERVISOR_ERROR` ticks fail;
`SELF_STALE` the supervisor is not writing; `SELF_RESTART` the tool restarted itself; `SAFE_MODE` safe mode is on;
`CONTROL_FILE_BROKEN` `off.json` or `safe.json` cannot be used, so actions stay off; `PAUSED_FILE_BROKEN`
`state/paused.json` cannot be used: no pause, no resume from it (from the watchdog, while the supervisor is stale or
stopped: `PAUSED_FILE_BROKEN:paused-file`);
`SELF_CHECK` a self-check fault in safe mode; `SLOT_STATE` the slot controller's saved state was invalid or unreadable and was repaired (`SLOT_STATE:pin`: the pin file is invalid and not used); `USER_YIELD` the user_yield probe failed 3 runs in a
row (state `UNKNOWN`, the cap stays at the `USER_ACTIVE` cap); `WATCHDOG_STALE` the watchdog does not run; `MAC_REBOOTED` the Mac
restarted; `STOPPED` stopped by hand; `GH_FAIL`, `GH_STUCK`, `GH_DONE`, `GH_PACE`
the CI pool; `GUARD_NEAR`, `GUARD_STOP` the CI budget.

Exit codes: 0 ok; 1 nothing found or problems listed; 2 error (one `E_` line); 3 stale; 10 `POOL`; 20 `WAIT`;
75 the supervisor restarts itself (`mm run` only). `mm reclaim` only: 3 refused, 4 the queue is busy.
Error codes: `E_RESTART`, `E_CLEAR`, `E_USAGE`, `E_RANGE`, `E_EXISTS`, `E_PROFILE`, `E_NO_PROFILE`, `E_SETTINGS`, `E_HOOKS`, `E_READINGS`,
`E_RECIPIENT`, `E_STALE`, `E_NO_STATUS`, `E_GATE_RED`, `E_DRILL`, `E_NOT_CACHE`, `E_PLATFORM`, `E_SERVE`, `E_STORAGE`,
`E_NOTIFY_*` ([NOTIFY.md](NOTIFY.md)).

## Roadmap

Today the tool watches each machine locally and can place work across remote machines and configured GitHub,
command and static pools. Multiple-pool configuration, general adapters and read-only machine collection are
implemented (see Pools, General pool adapters and Machines). The rule for each part:
you add any resource with a profile entry, and a new kind of resource needs one adapter file at most.

1. **Any kind of pool: implemented.** `command` reads bounded, schema-checked JSON from a script; `static` describes
   fixed capacity. Both use capacity, reserve and per-job cost in the resource's own unit. `mm place` prints the
   configured start command, and `mm resources` shows the cached resource record. See General pool adapters.
2. **Many machines: implemented.** `[[machines]]`, `mm collect`, cached resource rows and fleet placement read each
   machine's `status.json` over HTTP(S). Safety actions stay local. Live peer hosting and cross-host operation still
   need deployment validation on the owner's machines.
3. **At large scale, a monitor watches and `mm` controls.** The first step, `mm metrics`, exports cached machine,
   peer and resource readings as Prometheus text ([METRICS.md](METRICS.md)). Collection/hosting now has a loopback
   HTTP endpoint, Prometheus scrape configuration and Linux/macOS service templates ([MONITORING.md](MONITORING.md));
   Grafana fleet/resource dashboards, read-only provisioning and ten Prometheus alert rules are provided in
   [GRAFANA.md](GRAFANA.md). Owner deployment, visual checks and actual notification delivery remain.
   Each runs as its own program. Storage export and views are item 4.
   `mm` keeps the decisions: the slots,
   the placement, the guards and the usage meters across the fleet. Monitoring does not acquire control authority.
4. **Storage: shared model, Linux/Mac collectors and fleet export implemented.** [STORAGE.md](STORAGE.md)
   defines device/filesystem/shared-capacity identities, exact byte counts, unknown readings, bounded mount selection,
   a standalone schema and portable tests. `mm storage [--include PATH] [--exclude PATH] [--json]` performs one
   bounded read-only inventory/capacity observation on either platform without changing supervisor state.
   Mac APFS volumes retain separate capacities and share a container identity when proven; capacities are never summed
   into a host or container total. `mm storage io --interval 1 --json` samples cumulative device read/write
   bytes and completed operations twice, with measured byte/operation rates, reset/replacement handling and
   unknown values when continuity cannot be established. Linux uses whole-device sysfs counters; Mac uses IOKit
   driver counters, not per-APFS-volume activity. Keep filesystem capacity separate from device I/O: several mounts
   can share one device or storage pool. Missing or unsupported readings stay unknown.
   **Fleet export (opt-in):** `mm storage record`, run by its own timer/agent (never by the supervisor), writes a
   validated `storage.json`; `mm serve` publishes it at `/storage.json`; a peer's optional `storage_url` lets
   `mm collect` cache it under `fleet-storage/`; `mm metrics` exports `machine_manager_storage_*` families
   ([METRICS.md](METRICS.md)), within an 8 MiB storage text budget. The Storage Grafana dashboard and four storage
   alerts are in [GRAFANA.md](GRAFANA.md). Existing status, fleet.json, metrics and guards still use only the main
   filesystem. Owner deployment and target-host acceptance remain; optional latency/device health later.
5. **Phone notifications: implemented (opt-in).** `mm notify run`, on its own timer/agent (never the supervisor),
   sends mm alerts to ntfy or Pushover with rate limits, retries and a sent log; agents the owner granted send with
   `mm notify send`. One-way, no remote control. See [NOTIFY.md](NOTIFY.md). Owner deployment remains.

## Tests

For Codex Cloud setup and the checks that still need a Mac, see [CLOUD.md](CLOUD.md).

```sh
cd rust
cargo test --locked --workspace                       # every crate, every test (Linux needs lsof, git and ps)
cargo test --locked -p mm-conformance --test vectors  # the language-neutral vectors only
cargo clippy --locked --workspace --all-targets -- -D warnings
MM_PUBLIC_DENY=<your list> cargo test --locked -p mm-tests-core --test public_tree   # add your own private names
```

`mm selftest` runs the quick suite (`cargo test -p mm-decide`) on this checkout.

## Licence

Apache-2.0 (LICENSE).
