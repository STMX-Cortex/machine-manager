# What mm-tests-jobs does not port 1:1

This crate ports the direct-call tests of test_deletes, test_recovery, test_drill, test_supervisor,
test_pause_resume_calm and every test_sandbox_holds* file. Of their 280 Python tests, 234 have a Rust case (each
names its source: `// from tests/test_X.py: Class.test_name`). The 46 below have none; then come the partial ports
and the Python mechanisms that have no Rust form.

## 1. CLI tests (they run the `mm` program; they belong to the CLI test crate)

| Python file | Class.test | Why |
| --- | --- | --- |
| test_recovery | R1Restart: all 5 (`restart_stops_starts_and_waits_for_a_fresh_heartbeat`, `restart_without_a_fresh_heartbeat_is_one_error_line`, `restart_retries_a_load_that_fails_right_after_the_unload`, `restart_says_so_when_a_load_keeps_failing`, `restart_clear_safe_ends_safe_mode`) | `mm restart` |
| test_recovery | R2SelfCheck: `own_memory_over_the_limit_restarts_with_a_held_alert`, `a_fault_a_restart_cannot_fix_gives_safe_mode` | the supervisor process under `mm run` and its restart |
| test_recovery | R3SafeMode: `three_unclean_starts_in_15_minutes_give_safe_mode_and_no_exit_loop` | repeated `mm run` starts |
| test_recovery | R4Paused: `watchdog_continues_paused_processes_of_a_stale_supervisor_only`, `stop_and_rollback_continue_paused_processes` | `mm watchdog`, `mm stop`, `mm rollback` |
| test_recovery | R5Watchdog: `watchdog_run_writes_its_stamp` | `mm watchdog` |
| test_recovery | C1StartGrace: all 5 | `mm run`, `mm status`, SIGTERM to the `mm` process |
| test_recovery | C2Commands: all 3 | `mm install`, `mm check` (and the service path) |
| test_recovery | C4Loads: all 4 | `mm install`, `mm watchdog` |
| test_recovery | C5CleanStop: `sigterm_in_a_hung_tick_marks_clean_at_once_and_ends_by_the_deadline`, `the_plist_gives_launchd_time_and_check_finds_an_old_plist` | SIGTERM to `mm run`; `mm install`/`mm check` |
| test_drill | Drill: `cli_refuses_with_one_line` | `mm drill` |
| test_supervisor | TickErrorsAndDryRun: `dry_run_writes_only_in_its_data_folder` | `mm run --dry-run` |
| test_sandbox_holds_c20 | AlertOutputsShowOnlyCleanedValues (3), HookAndWaitShowOnlyCleanedValues `hook_and_wait_lines`, CleanupShowsOnlyCleanedValues, PlaceShowsOnlyCleanedValues | `mm alerts/explain/status/ack/hook/wait/cleanup/place` |
| test_sandbox_holds_c22 | FilesHoldCleanedAgentValues: `events_note_is_cleaned` | `mm event --note` |
| test_sandbox_holds_c22a | LaunchGateFailsClosedOnACut (all 7), LaunchGateWithoutAPattern `a_long_command_passes` | `mm hook --event PreToolUse` (the gate itself, `gate_decision`, is ported) |
| test_sandbox_holds_r3 | ExplainShowsNoControls: `an_alert_with_controls_in_key_text_and_command`, `a_command_with_any_one_control_is_withheld_and_a_clean_one_is_shown` | `mm explain` |
| test_sandbox_holds_review4 | AlertsJsonShowsNoControls (R4C-2), CleanupListShowsOneLinePerItem (R4C-3) | `mm alerts --json`, `mm cleanup` |

## 2. Partial ports (the direct-call half is here)

- test_recovery C6RealSlots `observe_mode_shows_the_real_count_and_the_decision`: the `mm status` line and the
  JSON Schema half are CLI checks.
- test_recovery R4Paused `the_record_is_written_before_the_sigstop`: the order "record, then SIGSTOP" needs the
  Python spy on `signal_process`; the Rust case checks the result (every stopped pid is in the record).
- test_recovery R8Never `signal_transports_reject_every_other_signal_before_any_process_access`: mm-jobs takes a
  `Sig` (Stop or Cont only), so the Rust type is the refusal; the case checks that the adapter refuses every other
  number and that this test's own sleep stays running (Python mocks pidfd_open, start_time and os.kill instead).
- test_recovery R8Never `no_reboot_shutdown_or_other_signal` and `only_the_pause_stops_and_only_the_record_continues`:
  a scan of the Rust program sources replaces the Python AST scan.
- test_drill `fill_is_not_compressible`: the zlib half needs a compressor crate (none in the workspace); the
  no-repeated-page half is here.
- test_supervisor ActFromTheRealFile `the_switch_to_act_starts_from_the_file_...`: without its last `mm status` line.
- test_sandbox_holds_r3 `head_block_and_unreadable_file_alerts_from_a_real_queue_read`: without the `mm explain` part.
- test_sandbox_holds_c22a ProfileSetsTheLimit small/large: without the hook halves.

## 3. Python mechanisms with no Rust form

- The os.kill guard (Python patches os.kill to refuse a signal to any process the test did not start, and to
  record SIGSTOP/SIGCONT): Rust cannot patch a libc call. The record comes from the supervisor hook
  `signals_sent()`; the guard's safety comes from the fixtures, which only ever start their own processes.
- GitSpy (Python patches subprocess.Popen to see every command): `commands_run()` records the commands the
  supervisor's host runs through mm-read (its runner wrapped). The cases that use it ask only "did lsof run on the
  slot", which goes through that host. Commands that mm-jobs runs itself are not in the record.
- The Python patches of mmread (`memory_sample`, `check_readings`, `command_sample`, `disk_free_gb`, `read_ps`),
  of `mmdelete.Run` (the whole deletes job) and of `Queue.read`: the adapter wraps mm-super's `Deps` seams
  (TestHost, TestRecovery, TestDeletes, TestAdapters in src/api.rs). Each wrapper calls the real dependency and
  only records, or injects the patched fault.
- `object.__new__(mmsuper.Supervisor)` (SlotTrialCallCPU): Rust has no object without its constructor. `bare()`
  builds a Supervisor on the test's data folder, then empties its state and sets the cache, as the Python does.

## 3c. The R8 scan over the Rust sources

The Python scan reads the program (core/), never its tests, and allows Popen methods (`p.kill()`,
`p.terminate()`); it forbids raw `os.kill` with any signal but SIGSTOP, SIGCONT and 0. The Rust scan reads every
`src/` file of the program crates without a trailing `#[cfg(test)]` module or a `tests.rs` file. It allows one
`kill_process(..., SIGTERM)`: mm-super kernel.rs `terminate(c: &mut Option<Child>)`, the Rust form of
`KernelStream.stop`'s `self.proc.terminate()` (Rust's `Child` has no terminate). It lists every violation at once.

## 4. Worktree and cache hygiene (H2): test_hygiene_*.py → tests/hygiene_*.rs

The 7 hygiene files have 187 Python tests: 183 written out, plus the 4 V3-T3 cases that V5T1LateSwapInsideTheWalk
inherits and reruns. Of these, 178 have a Rust case (`// from tests/test_hygiene_X.py: Class.test_name`); the 9 below
have none. hygiene_decide.rs adds 5 Rust-only cases (the REFUSAL_ORDER constant, the first-word rule, and the shared
vectors of worktree_stale, cache_bloat and reclaim_refusal). The in-process cases call contract 14.2
(`mm_decide::{worktree_stale, cache_bloat, reclaim_refusal, REFUSAL_ORDER}`, `mm_jobs::hygiene::{run, scan}`); the CLI
cases run the `mm-r6-jobs-fixture` program.

| Python file | Class.test | Why |
| --- | --- | --- |
| test_hygiene_v3 | V3T3ClearEntryAt: all 8 (`matching_identities_clear_the_child_and_keep_the_top`, `top_identity_differs`, `child_identity_differs`, `child_that_is_a_link_at_the_top`, `child_that_is_gone`, `forbidden_name_inside`, `refuse_hit_inside`, `link_deeper_inside_is_kept_with_reason_link`) | These are direct unit cases of `mmdelete.clear_entry_at(top, name, want, top_ident, forbidden_parts, refuse, max_entries)`. Contract 14.2 gives that helper no Rust signature, so there is nothing to call. The same refusals are covered through `hygiene::run`: a link at the top (`v3t6_cache_path_that_is_a_link_is_kept_link`), a link deeper inside (`v2t6_child_holding_a_link_deeper_is_kept`), a forbidden part and a protected root inside a child (`v2t7_protected_root_and_forbidden_part_in_cache_children`), a protect glob inside (`v2t3_glob_above_a_match_in_a_cache_child`), and the identity changes (V2-T2, V3-T3, V5-T1). |
| test_hygiene_v2 | V2T8KeepAtRecheck.test_tree_that_matches_keep_at_the_recheck_is_kept | The seam adds `keep = ["old-*"]` to the loaded profile in memory and on disk. `hygiene::run` borrows the profile as `&Map`, and `before_action` gets only the item, so a Rust seam cannot change the profile in memory. A change on disk alone would test something else (whether the re-check reads the file again), which the contract does not fix. |

### 4a. Partial ports

- V2T8CleanupListStub.test_stub_without_the_hygiene_keyword: the Python test replaces `mmdelete.cleanup_list` with
  a stub of today's signature (no `hygiene` keyword). Rust has no keyword arguments and no patching, so that half
  is not ported. `v2t8_no_hygiene_rule_no_hygiene_part` ports the rest: with no stale rule and no caches rule, the
  supervisor's deletes pass writes `list.errors == []` and no hygiene part.
- T27 list part (`t27_worktree_list_part_and_file_are_todays`): the Python test mocks `du_bytes` to get exact
  sizes. The Rust case uses the real `du`. It checks that the bytes are integers and that their sum agrees, not
  exact values.
- Every `subTest` loop is a plain loop. The case is named in the assertion message, so the first failing case ends
  the test.

### 4b. Python mechanisms and their Rust form

- The `os.fwalk` wrapped inside `mmdelete.clear_entry_at` (`ClearSpy` V3-T3, `LateClearSpy` V5-T1) becomes
  `Seams::after_entry(path, n)`, through `swap_in_walk` and `SwapPoint` in src/hygiene.rs. The early point swaps at
  the first entry that is the parent folder or lies directly in it. The late point swaps at the entry equal to the
  target. The test assumes `after_entry` is called only inside the clear helper's walk, with absolute paths, and does
  not use `n`. A walk that reports entries in another form fails the test with "the swap happened inside the
  helper's walk": the depth semantics of `after_entry` are not fixed by 14.2.
- The wrapped `mmhygiene.queue_busy` that detects a call from `last_check` by frame inspection (V5-T4, V7-T3)
  becomes `Seams::queue_read` with `QueueCall::LastCheck`.
- The fake `lsof` program (V2T7Lsof) becomes `api::hygiene::LsofOutside`, an `Outside` that hands every call to
  `mm_jobs::SYSTEM`, except that it names the fake as the lsof program. It runs on macOS only (Linux reads /proc)
  and skips elsewhere. If `Outside` gains a required method, LsofOutside must add it.
- `mock.patch.dict(os.environ, {"HOME": ...})` and `os.chdir` (V3-T2, V5-T2, V7-T4) become `home_in`: mm-base's
  HOME override plus `set_current_dir`, both restored on drop. The tests rely on TempData's process-wide lock, so no
  other test runs while the current folder is changed.
- The V3-T4 slot taker (a thread, two FIFOs and the `release` cleanup) keeps the same mechanism: a std thread,
  `/usr/bin/mkfifo`, and a `Release` guard that unblocks the thread and waits up to 5 s.
- Python's direct `mmhygiene.scan(profile, settings, now)` calls become `api::hygiene::scan`, which panics on a
  `JobError`.
