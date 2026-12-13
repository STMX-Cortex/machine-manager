# Tests not ported 1:1 to mm-tests-core

mm-tests-core holds the Python tests that call the decisions, the core, the alerts and the schedule directly (work
group T2). A test is listed here when it was not ported 1:1, with the reason. "Elsewhere" names the work group whose
crate or test runner covers it. A partly ported test names the part that is not here.

## Other crates (elsewhere)

| Python test | Reason | Elsewhere |
| --- | --- | --- |
| test_core.py: T1Parsers (all 5) | mmread parsers, ad_queue_fifo, ad_deliver_claude.read_usage, ad_ci_github.parse_billing | T3 (mm-plat), T5 (adapters) |
| test_core.py: T10Names (both) | mmread.live_named and real processes | T3 |
| test_core.py: SlotTrialGate (both) | ad_deliver_claude.gate_decision (the launch gate) | T5 |
| test_guard_settings.py: DiskCommandSupervisor, GreenDiskSupervisor | the supervisor's tick | T4 |
| test_guard_settings.py: RedCompressor.test_the_reason_is_critical | mmsuper.critical | T4 |
| test_guard_settings.py: RedCompressor.test_default_keeps_a_steady_large_compressor_amber, the `mmsuper.critical` assertion | mmsuper.critical (the classify part is ported) | T4 |
| test_pause_readings.py: every test but the classify part of test_k4 | the supervisor's pause control and mmrecover | T4 |
| test_pause_max.py: every test but test_range and the classify part of test_hold_back_reasons_match_how_classify_builds_them | real calls under the supervisor; mmsuper.critical, mmsuper.cap_holds | T4 |
| test_schedule.py: Jobs, Loop | the supervisor's jobs and run_loop | T4 |
| test_schedule.py: Watchdog | mminstall (plist, watchdog_interval_lines, timing_context) | C11 |
| test_schedule.py: Drill | mmdrill.preconditions | T4 (mm-jobs) |
| test_schedule.py: Check, Show | `mm check`, `mm settings show` through the command | T1 (CLI tests through MM_BIN) |
| test_slot_trial_review.py: ReviewCallCPU (all 6) | the supervisor's `_proc_facts` | T4 |
| test_slot_trial_review.py: ReviewVectors.test_all_vector_outputs_match_contract | every vector runs in mm-conformance | T1 |
| test_slot_trial_review_r2.py: every test but test_future_demand_... and the legacy part of test_declared_missing_start_... | the supervisor's `_proc_facts` | T4 |
| test_consistency.py: QueueSlotsFile, PoolAlerts, RunArgs | the queue and pool adapters, `mm run` options | T5, C11/T1 |
| test_consistency.py: StatusAge, all but test_status_fresh_s_range | `mm status`, mmplace.machine_view, the launch gate | T1, C11, T5 |
| test_cleanup_attention.py: WorktreeKeep (all 5) | mmdelete.cleanup_list with real git worktrees | T4 (mm-jobs) |
| test_cleanup_attention.py: KeepProfileValidation, the `mminstall.check` part | `mm check` | C11/T1 |
| test_resources.py: Verb, Caps, FilesOnly | the `mm resources` verb | T1 |
| test_resources.py: Verb.test_any_resource_without_a_code_change, the verb's line | the verb (the schema part is ported) | T1 |
| test_resources.py: TickErrorStatus, Tick, QueueIdle.test_idle_room_and_idle_minutes_through_the_supervisor | the supervisor | T4 |
| test_resources.py: LinuxFacts, DarwinFacts, CpuPct.test_all_cpu_busy | mmplat_linux, mmread facts and cpu_pct | T3 |
| test_resources.py: CpuPct.test_a_missing_cpu_pct_changes_no_decision, the mmsuper.memory_readings_present assertion | mmsuper | T4 |
| test_resources.py: Runners, PoolRecord.test_owns_and_the_alert_list_are_unchanged, UsageResets | ad_ci_github, ad_deliver_claude | T5 |

## Values a JSON value cannot hold (documented exceptions, ported)

The JSON rule (rust/PORT.md, JSON numbers; review R1): integers stay exact at any size; NaN, Infinity, -Infinity and
a float beyond the float range are refused with E_JSON_NUMBER where they enter, never read as null or "no file". These
tests now test that documented exception instead of Python equality:

- test_core.py: SlotTrialSettings.test_item1_new_load1_setting_accepts_endpoints_and_rejects_bad_values,
  `float("nan")`, `float("inf")`: `trial_settings_item1_nan_and_inf_are_refused_where_they_enter`. Python passes
  the float to validate (a problem that starts with the key); the port refuses `nan`/`inf` in settings.toml (the
  settings problem `Unsupported TOML number nan at <key>`, the last good settings stay) and `NaN`/`Infinity`/`1e400`
  in JSON (E_JSON_NUMBER).
- test_red_sys_memory_sign.py: RedSysSettings.test_compressor_growth_accepts_range_and_rejects_bad_values,
  `float("nan")`, `float("inf")`: `settings_compressor_growth_nan_and_inf_are_refused_where_they_enter`, the same.
- test_resources.py: Fuzz.test_rows_never_raise: `10 ** 30` and `10 ** 400` are exact ints again (Python equality).
  `float("nan")`, `float("inf")`, `-float("inf")` and the NaN record: the test checks that `pyjson::loads` refuses
  them with E_JSON_NUMBER. Its generator is a seeded splitmix64, not Python's Mersenne Twister: the property (the
  readers never raise; every row is strict JSON) is the same, the sequence of values is not. The
  `ad_deliver_claude.usage_resources` records are T5's.
- No Python test: `off_and_safe_state_refuse_a_number_the_port_cannot_hold` (test_core.rs) checks the checked
  control readers `off_state` and `safe_state` (`fs::read_json_checked`): no file and text that is not JSON give
  None as Python's read_json default does; NaN, Infinity, -Infinity and 1e400 give E_JSON_NUMBER (Python reads a
  float); an exact big int is kept.

## Changed shapes (ported, with a note)

- A Python tuple is a JSON array (`mask_obj`, snapshot values such as `state`, `recipient_wait`, `jobs_dead`).
- test_core.py: T12Settings.test_defaults_are_safe compares `slots.cores` with `getconf _NPROCESSORS_ONLN`, the
  `sysconf(_SC_NPROCESSORS_ONLN)` value that Python's `os.cpu_count()` returns, read outside the code under test.
- test_schedule.py: Evidence.test_a_bundle_holds_every_metrics_row_of_its_window makes its bundle with a test host
  that has no process list and runs no command (`EvidenceHost` in tests/common/mod.rs). The Python test ran the real
  ps and vm_stat; it reads only the bundle's metrics.csv, which the host does not touch.
- The schemas load from the repository's `schemas/` (`mm_alerts::schema::load_from`): a test binary is not under
  an install's `bin/`, so `schema::load` (code_dir) would look in the cargo target folder. Python's mmschema reads
  `<code>/schemas`, the same files.
