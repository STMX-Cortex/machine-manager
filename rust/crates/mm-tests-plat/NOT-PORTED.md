# mm-tests-plat: what is not ported 1:1, and why

The crate ports the direct-call Python tests for the platform, the readings, storage and Linux. Each Rust test names
its Python source. This file lists the tests, and the cases inside a ported test, that are not ported 1:1.

## Reasons used below

- **CLI**: the test runs `mm` (or `cli.main`). It is a command-line test; T1's `MM_BIN` runs it against the Rust
  binary as it is.
- **Other crate**: the test checks code outside C4/C5/C6 (mmsuper, mmdecide, mmdelete, mmrecover, mminstall,
  mmsystemd, mmevidence, adapters). The test writer of that crate ports it.
- **Not JSON**: the case passes a value that a JSON value (and so the Rust vector entry point) cannot hold: NaN,
  infinity, `10**1000`, `2**64`, or a lone surrogate (`"a\ud800"`). The typed Rust API cannot receive it either.
- **Python mechanism**: the test checks a Python-only mechanism (ctypes, `sys.modules`, the AST of a module, a
  `subprocess` Python worker, `mock` of `os` calls inside a function).
- **JSON Schema**: `assertValid`/`assertRecord` also run `mmschema.validate`. The Rust tests check `valid()` and a
  JSON round trip; the schema half belongs to the schema tests (mmschema, C2).

Where Python patches a limit (`RECORDS_MAX = 1`, `NODES_MAX = 1`, `SYS_ENTRIES = 1`, `MOUNT_LINES = 1`,
`LINE_BYTES = 20`, `PLIST_BYTES = 3`, `MOUNTS_MAX = 2`), the Rust test crosses the real limit with a bigger input
instead. The assertion is the same.

## tests/test_storage.py (storage.rs)

- every `assertValid`: the JSON Schema half (JSON Schema).
- `test_identity_inputs_are_bounded_and_do_not_get_rewritten`: the case `"a\ud800"` (Not JSON).
- `test_invalid_capacity_never_turns_into_zero_or_a_percentage`: the NaN and infinity cases (Not JSON).
- `test_semantic_validation_rejects_bad_counters_and_metadata`: `total_bytes = NaN` (Not JSON).
- `test_record_limits_versions_timestamps_and_unknown_fields`: `time` inf, NaN, `10**1000` (Not JSON).

## tests/test_storage_io.py (storage_io.rs)

- `Arithmetic.test_exact_uint64_counters_reject_coercion_and_overflow`: `MAX_COUNTER + 1` (Not JSON).
- `Arithmetic.test_missing_and_bad_intervals_...`: elapsed inf, NaN, `10**1000` (Not JSON).
- `Records.test_independent_versioned_schema_and_source_timestamps`: the schema half (JSON Schema).
- `Records.test_semantic_validation_...`: `time = NaN` (Not JSON).
- `Mac.test_registry_child_inherits_owned_process_group_and_has_byte_bound`: it replaces `subprocess.Popen`
  (Python mechanism).
- `Collection.test_argument_and_actual_platform_checks_...`: intervals NaN, inf, `10**1000` (Not JSON); interval
  `True` (the Rust interval is a `Num`).
- `Collection.test_real_stuck_worker_times_out_and_next_sample_can_recover`: it runs a Python worker file in place of
  the module (Python mechanism).
- `Collection.test_cli_json_plain_no_runtime_writes_and_unavailable_exit`,
  `Collection.test_cli_invalid_options_are_one_generic_error_line_without_input_echo` (CLI).
- `Collection.test_importing_collectors_does_not_load_ctypes_or_run_commands` (Python mechanism).
- `NativeLinux.test_real_sysfs_counters_and_generation_are_valid`: runs on Linux only; not yet ported (needs the
  real `sample()` on a Linux host).

## tests/test_storage_linux.py (storage_linux.rs)

- every `assertRecord`: the schema half (JSON Schema).
- `Collector.test_bad_arguments_and_unsupported_platform_do_not_spawn`: timeout inf, NaN, `10**1000` (Not JSON);
  timeout `True` (the Rust timeout is an `f64`).
- `Workers.test_a_real_stuck_worker_times_out_and_a_healthy_filesystem_still_reads`,
  `Workers.test_discovery_worker_has_an_overall_deadline`: they run a Python worker file (Python mechanism).
- `Cli.*` (CLI).
- `Native.test_real_root_capacity_matches_native_statvfs`: ported as ranges (no statvfs comparison in the
  collector test).
- The `os.fstat` patches of `Collector.test_probe_device_uses_the_mountinfo_row_and_rejects_a_vanished_mount` and
  `Native.test_device_comes_from_mountinfo_not_a_btrfs_style_subvolume_st_dev`: the Rust probe never calls
  `fstat` (the device comes from mountinfo only). The rest of both tests is ported.

## tests/test_storage_darwin.py (storage_darwin.rs, sys.rs)

- `Collector.test_bad_arguments_and_wrong_platform_do_not_start_workers`: timeout inf, NaN, `10**1000` (Not JSON);
  timeout `True` (the Rust timeout is an `f64`).
- `Workers.test_real_worker_timeout_leaves_budget_for_healthy_mount`: it runs a Python worker file (Python mechanism).
- `Cli.test_actual_platform_dispatch_preserves_linux_and_mac_apis`, `Cli.test_mac_json_plain_and_exit_codes_...` (CLI).
- `Cli.test_import_on_linux_does_not_load_native_ctypes` (Python mechanism).
- `Native.test_real_mount_abi_and_root_capacity_matches_statvfs`: the collector half checks ranges; the exact
  statvfs comparison is in sys.rs.

## tests/test_watchdog.py

- Every test runs `mm watchdog` (CLI). It has no direct-call reading test.

## tests/test_platform.py (platform.rs)

- `LinuxImports.test_every_module_loads_without_ctypes`: the import half (`sys.modules`, every module) is a Python
  mechanism. The in-process half (the Linux sample, no command readings, no readings check) is ported.
- `LinuxParsers.test_the_backends_carry_the_same_names`: Python reads each module's AST. The Rust test asks the
  adapter for the names that a backend lacks; the compiler proves the rest.
- `LinuxCli.*` (CLI).
- `LinuxSkips.test_skipped_parts`: ad_deliver_claude, mminstall, mmrecover, mmdelete, mmsuper, mmevidence (Other
  crate).
- `FailClosedDeletes.*` (mmdelete, cachetrim) and `FailClosedPause.*` (mmsuper, mmrecover) (Other crate).
- `FailClosedReads.test_missing_commands_read_as_unknown`: the `mmrecover.start_time` and
  `mmrecover.missing_jobs` parts (Other crate). The mm-read parts are ported.
- `LinuxParsers.test_proc_stat_cpu` and `test_proc_stat_btime`: the input `None` (the Rust parsers take `&str`; a
  missing file is the caller's `Option`). The text inputs are ported.
- `LinuxParsers.test_unknown_readings_and_no_macos_symbols`: the forbidden words are the Rust ones (`unsafe`,
  `libc::`, the macOS calls of mm-sys), read in mm-plat's linux.rs; Python's words name ctypes.

## tests/test_linux.py (linux.rs)

- `Memory.test_psi_normal_warning_critical_and_invalid`: the `mmdecide.classify` half (Other crate). The parser half
  is ported.
- `Memory.test_supported_but_unreadable_psi_blocks_automation`, `Memory.test_kernel_without_psi_has_no_fabricated_reading`,
  `Memory.test_missing_memory_blocks_pause_release`: mmdecide and mmsuper (Other crate).
- `Memory.test_cgroup_*`: Python replaces `_read` with a dict; the Rust test writes the same files under a root
  folder. In `test_cgroup_delegated_mount_and_zero_or_bad_bounds`, the case "memory.max missing" depends on Python's
  real `os.path.isdir`, which finds no child folder; the Rust case leaves the child folder out.
- `Memory.test_cgroup_availability_and_facts_agree`: Python replaces `cgroup_memory` by `(100, 5)`; the Rust test
  writes cgroup files that give the same bound.
- `Processes.test_pidfd_rechecks_identity_before_signalling`: it replaces `signal.pidfd_send_signal` (Python
  mechanism); the pause path belongs to mmrecover (Other crate).
- `Services.*`: mmsystemd, mminstall, mmsuper, adapters, the CLI (Other crate, CLI).
- `Processes.test_start_ticks_ignore_spaces_and_parentheses_in_comm`: the input `None` (the Rust parser takes
  `&str`). The text inputs are ported.

## tests/test_live.py (live.rs, sys.rs)

- `Live.test_kernel_stream_parses_and_stops`: mmsuper.KernelStream (Other crate).
- `Live.test_live_queue_is_only_read`: ad_queue_fifo (Other crate).

## tests/test_resources.py, its platform parts (facts.rs)

- `LinuxFacts.test_the_supervisor_facts_and_disk_total`: the `mmsuper.machine_facts` half (Other crate).
- `DarwinFacts.test_both_backends_carry_machine_facts`: it reads the module source and compares Python objects
  (Python mechanism); `platform.rs` checks the backend names.
- `CpuPct.test_a_missing_cpu_pct_changes_no_decision`: mmdecide, mmsuper (Other crate).
- `LinuxFacts.test_meminfo` and `test_cpuinfo`: the input `None` (the Rust parsers take `&str`). The text inputs
  are ported.
