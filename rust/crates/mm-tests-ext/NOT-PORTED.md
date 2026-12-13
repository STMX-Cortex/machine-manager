# mm-tests-ext: what is not ported 1:1, and why

The crate ports the direct-call Python tests for notify, the adapters, metrics, monitoring, dashboards, fleet,
storage fleet, install and Tailscale. Each Rust test names its Python source in its doc comment. This file lists the
tests, and the cases inside a ported test, that are not ported 1:1.

## Reasons used below

- **CLI**: the test runs `mm` as a process (or `cli.main` in-process). T1's `MM_BIN` runs it against the Rust binary.
- **Python mechanism**: the test patches a Python internal (`mock.patch` of `os`, `socket`, `ssl`, `http.client`),
  uses an audit hook, `sys.modules`, or `os.dup2` inside a patched call. Rust has no equal hook; where a black-box
  check of the same rule exists, the Rust test keeps it and this file says what was dropped.
- **Other crate**: the test checks code outside C9/C10/C12 (mmsuper, mmplace, mmalerts, mminstall). The test writer
  of that crate ports it.

## Environment

Rust 2024 makes `std::env::set_var` unsafe and this crate forbids unsafe code. A test that needs its own environment
(proxy variables, `SSL_CERT_FILE`, `MM_PROFILE`, `HOME`) runs its body in a child run of the same test binary
(`mm_tests_ext::run_child`). TLS servers are `openssl s_server` processes on 127.0.0.1 that answer one whole HTTP
request with `200 ok`, as the Python fake HTTPS server does; when the `openssl` command is missing the test prints
`skipped:` and passes, as the Python test skips.

## tests/test_notify_send.py (notify_send.rs)

- `ReadSecret.test_other_owner_is_refused`: Python fakes another uid with `mock.patch("os.getuid")`. The Rust test
  reads `/etc/hosts` (a regular file root owns) instead; same assertion. Skipped when the tests run as root.
- `ReadSecret.test_regular_file_swapped_at_open_is_refused`, `test_symlink_swapped_at_open_is_refused` (4d.7, A22):
  they swap the file inside the module's own `os.open` call (Python mechanism). Not ported.
- `RenderNtfy.test_render_does_no_network`: Python patches the socket calls. The Rust test renders with the URL of a
  live loopback fake, which must see no request.
- `Deliver.test_oversize_body_read_is_at_most_65537_bytes`, `test_reads_that_raise_are_counted_and_bounded` (A21,
  A27): the byte counts inside `http.client.HTTPResponse` are a Python mechanism. The Rust tests keep the result,
  the status and the time bound (`deliver_oversize_body_is_capped_and_still_counts`,
  `deliver_reads_that_raise_are_bounded`).
- `Deliver.test_no_late_send_after_a_timeout` (4d.4, 4e.4, A25): it slows `socket.connect` and `socket.getaddrinfo`
  with mock (Python mechanism). Not ported; its control (`test_no_late_send_control_without_delay`) is.
- `Deliver.test_watchdog_never_shuts_down_a_reused_descriptor` (4e.3, A26): `os.dup2` inside a patched
  `socket.recv_into` (Python mechanism). Not ported.
- `Deliver.test_deliver_reads_no_profile`: Python traps `mmcore.load_profile`. The Rust child run names a damaged
  profile in `MM_PROFILE` (and an empty `HOME`); deliver must still succeed.
- `ImportSideEffects.test_import_and_use_write_nothing_and_touch_no_network_or_profile`: the audit hook (every
  open, socket and process call) is a Python mechanism. The Rust child run keeps the observable half: the uses
  (check_url, read_secret, render) with HOME, MM_DATA, MM_BASE, MM_PROFILE and XDG folders in a temporary root
  change nothing in that root (`use_writes_nothing`).
- `render` and `deliver` take a typed `mm_notify::Msg`. The test adapter reads the Python msg dict as `render()`
  does: a non-dict is `{}`, a non-string level is no level (E_USAGE), a non-list `tags` is `[]`, non-string tags are
  dropped. Python's `str()` of a non-string title, text or sender is not mapped; no ported test uses it.
- The random inputs (`random.Random(28)`, `(29)`, `(4)`) come from a small fixed generator (`mm_tests_ext::Rng`);
  the cases are properties, so other random words test the same rule.

## tests/test_notify.py

- 80 of 82 tests are CLI tests (T1). The census counts 2 as direct: `SupervisorPath.test_supervisor_and_watchdog_do_
  not_import_notify` (Python `sys.modules`: Python mechanism) and one `Round4` test that reads `mmnotify.RECENT_MAX`
  and `HOUR_MAX` as constants and then runs `mm notify` (CLI).

## TempData

Python's `mmtest.TempData` sets MM_DATA, MM_BASE, MM_PROFILE, HOME, XDG_CONFIG_HOME, MM_SYSTEMCTL and MM_GH (a fake gh
that fails every call but `--version`) per test. `mm_tests_ext::data_test!` does the same in a child run; its fake
gh also logs each call, so "gh_run was called once" (a mock in Python) is a count of the log's lines.
Python patches `Pool.guard`; the Rust tests set `MM_GUARD` (the adapter runs it when set) to `/usr/bin/true` or to
a fake guard script.

## tests/test_pools.py (pools.rs)

- `test_invalid_or_ambiguous_config_refuses_before_workers`: the `float("nan")` and `float("inf")` cases (not JSON).
- `test_worker_job_reads_and_watches_do_not_cross_pools`, `test_watch_metadata_added_during_read_survives_status_
  update`: they replace `ad_ci_github.read_all` with a function (Python mechanism). Not ported.
- `test_deep_watch_cache_recovers_without_breaking_the_pool_read`: the `load_watch` half is ported
  (`deep_watch_cache_loads_as_empty`); the `job` half replaces `read_all` (Python mechanism).
- `test_malformed_watch_state_cannot_break_other_pool_or_supervisor`, `test_supervisor_writes_each_status_and_keeps_
  alerts_separate`, `test_missing_one_pool_does_not_stale_the_other`, `test_malformed_snapshot_does_not_stop_healthy_
  pool_or_machine_status`, `test_deep_or_oversized_cache_does_not_break_initialization_or_healthy_pool`,
  `test_deep_legacy_cache_and_watch_file_do_not_break_supervisor`, `test_failed_worker_does_not_discard_successful_
  other_pool_read`: they build `mmsuper.Supervisor` with a fixed clock, a calm sampler and a patched
  `mmread.disk_free_gb` (Other crate: mm-super, and Python mechanism). They can be ported when mm-super offers
  those test hooks.
- `test_watch_cli_requires_pool_and_saves_only_selected_watch`, `test_place_cli_uses_second_pool_when_first_is_over_
  reserve`: CLI.

## tests/test_generic_pools.py (generic_pools.rs)

Python's read commands are `python -c` snippets; the Rust tests use `/bin/sh -c` lines with the same output, exit
code and timing. `10**400` and `NaN` are written as raw JSON text (as json.dumps writes them).
`mmplace.place` takes `now`; the Rust `mm::place::place` reads the clock itself. The tests pass `time.time()`, so
both are the same moment.

- `test_static_places_in_own_units_and_does_not_run_start_command`: Python's start command is `python -c` (an
  interpreter, not a shell). A `sh -c` start command is refused by the profile rule (Python and Rust), so the Rust
  test uses a script that would write the marker; same assertions.

- `test_invalid_config_fails_before_reader_runs`: the `total=inf` and `job_cost=nan` cases (not JSON).
- `test_oversized_cache_timestamp_does_not_block_other_pools_or_tick`,
  `test_deep_and_oversized_on_disk_cache_cannot_poison_supervisor_or_placement`: the placement halves are ported;
  the `mmsuper.Supervisor` ticks are not (Other crate: mm-super with test hooks).
- `test_supervisor_writes_generic_status_and_resource_schema`: Supervisor (Other crate).
- `test_command_caches_valid_state_and_placement_only_reads_cache`: Python counts `run_bounded` calls with a mock;
  the Rust reader logs each run to a file instead (same assertion).
- `test_command_status_survives_group_cleanup_and_early_stdout_close`: the result is ported; the count of group
  cleanups patches `mmread._kill_owned_group` (Python mechanism).
- `test_group_cleanup_rejects_an_unregistered_process`: patches `os.killpg` (Python mechanism).
- `test_watch_rejects_generic_pool`: CLI.

## tests/test_usage_rows*.py (usage_rows.rs)

The usage file holds raw JSON text for values a serde value cannot hold (`10**400`, NaN, Infinity, an integer of
4301 digits: Python's default `int_max_str_digits` plus one). Schemas load from the checkout's `schemas/`.

- test_usage_rows.py: every test that calls `tick_state` (a `mmsuper.Supervisor` tick with a fixed clock and
  sampler, `mmread.read_ps`, `disk_free_gb` and `run` patched): `test_item3_*` (6 tests), `test_item4_projection_is_
  not_rescued_by_a_current_five_hour_row`, `test_item4_current_weekly_projection_survives_unknown_siblings`,
  `test_item5_current_high_rows_publish_existing_alerts_without_stale_sources`, `test_item6_existing_outer_state_age_
  still_marks_whole_source_stale` (Other crate: mm-super with test hooks). In `test_item5_current_ok_and_cached_rows_
  preserve_percentages_and_no_stale_sources`, `test_item5_optional_reset_and_derived_age_do_not_invalidate_current_
  rows` and `test_item6_unreadable_or_malformed_state_marks_the_whole_source_stale` the read halves are ported and the
  tick halves are not.
- test_usage_rows_review.py: `test_cached_snapshot_cannot_raise_at_the_reset_second`, `test_cached_snapshot_cannot_
  raise_after_read_age_expires`, `test_current_row_is_recovered_at_the_clock_allowance_boundary`, `test_threshold_
  reload_cannot_push_a_new_action_from_an_expired_cached_row`, `test_stale_source_keys_are_fixed_and_display_is_
  bounded`: Supervisor ticks with a patched `mmalerts.evaluate` (Other crate and Python mechanism).
- test_usage_rows_review_r2.py: the digit limit is Python's (4300); the Rust test uses 4301 digits, the same input
  Python refuses to convert.
- test_usage_rows_review_r4.py `test_object_timestamp_is_skipped_and_sizes_job_keeps_good_lines` and
  test_usage_rows_transcript.py `test_sizes_job_keeps_disk_sizes_with_a_recent_matching_transcript`,
  `test_sizes_job_keeps_disk_sizes_and_good_lines_for_each_unexpected_shape`, `test_many_unexpected_lines_preserve_
  following_messages_and_sizes`, `test_recursive_decoder_failure_skips_deep_line_and_preserves_sizes`:
  `mmsuper.sizes_job` with `mmread.run` (du) and `time.time` patched (Other crate and Python mechanism). Their
  cache_5m halves are covered by `unexpected_shapes_are_skipped_and_other_lines_still_count`. The deep line is 2000
  levels (Python: twice its recursion limit); the recursive-decoder case is a Python mechanism.

## tests/test_metrics.py (metrics.rs)

- `test_unknown_invalid_and_nonfinite_measurements_are_not_zero`: the `comp_mb` NaN and `sys_pct` 10**1000 readings
  are not JSON values; the Rust test leaves those keys out (their series must still be absent).
- `test_unpaired_unicode_surrogates_cannot_break_utf8_exposition`: a Rust string cannot hold a lone surrogate.
- `test_cli_exits_and_usage_errors`, `test_missing_status_does_not_create_a_state_directory`: CLI.
- `test_cli_uses_no_commands_network_or_adapter_and_writes_no_files`: `cli.main` in-process with patched `mmread.run`,
  `subprocess.Popen` and `mmfleet.fetch` (CLI and Python mechanism).
- `test_supervisor_snapshot_includes_available_segment_reading`: Supervisor (Other crate).

## tests/test_metrics_storage.py (metrics_storage.rs)

All 29 cases are ported. Two gaps inside them:

- `test_malformed_rows_are_skipped_without_inventing_values`: the device row with `read_ops_per_s=nan` and the snapshot
  with `time=inf` are not JSON values (the JSON rule rejects them on read); the Rust test keeps every other row and
  snapshot.
- `test_fixtures_pass_the_storage_validators_and_envelope_rules`: the optional `mmstorage_fleet.valid(snap)` check
  belongs to storage_fleet.rs.

The Python tests patch `STORAGE_TEXT_BYTES` and `RESPONSE_TEXT_BYTES` with `mock.patch.object`. The Rust tests pass
the same values through `api::render_limited` (tests/common/export_api.rs); C12 needs a test hook that takes them.

## tests/test_monitoring.py (monitoring.rs)

- `test_cli_rejects_invalid_bind_port_json_and_unknown_args_before_starting`, `test_cli_reports_bind_failure_without_paths`,
  `test_real_foreground_cli_sigterm_shutdown_and_no_state_creation`: CLI (`mm serve`).
- `test_requests_do_not_collect_sample_spawn_or_write`: the mocks of `mmfleet.collect`, `subprocess.Popen`,
  `socket.getfqdn` and `mmcore.write_atomic` are a Python mechanism; the Rust test keeps the black-box check (every
  file under the data folder is byte for byte the same after the requests).
- `test_response_limit_and_errors_do_not_disclose_internal_details`: `mmprometheus.export` raising `OSError` and
  `MMError` become one hook error kind (`Err(text)`); both texts are checked.

The server clock (`mmserve.time.time`), `CONNECTION_WALL_S` and the export replacement are C12 test hooks
(`Serve::set_now`, `ServeHooks`, tests/common/export_api.rs).

## tests/test_dashboards.py (dashboards.rs)

All 6 cases are ported; 5 read only the shipped files and run now.

## tests/test_tailscale.py (tailscale.rs)

- `test_exec_replaces_wrapper_and_propagates_fixed_argv`: patches `os.execv` (Python mechanism); without the patch
  the call would start the real `/usr/bin/ssh`, which the T5 rules forbid.
- `test_cli_dry_run_is_json_and_needs_no_profile_or_runtime_files`, `test_cli_rejects_bad_options_before_network`,
  `test_cli_missing_ssh_is_one_error_line`, `test_foreground_cli_exec_needs_no_profile_or_file_changes`: CLI
  (`mm tailscale`).
- `test_real_openssh_parses_options_without_connecting` is ported but ignored by default: it runs `ssh -G` (parse
  only, no connection), and the T5 rules run no real ssh. Run it by name with `--ignored`.
- `tunnel` takes JSON values in the adapter so the None, True, 19877.0 and "19877" inputs stay; a typed Rust API
  rejects those kinds at compile time.

## tests/test_fleet.py (fleet.rs)

- `test_collect_cli_never_creates_or_rewrites_last_good_settings`,
  `test_cli_collect_resources_and_remote_placement_use_only_profile_commands`: CLI (`mm collect`, `mm resources`,
  `mm place`).
- `test_configuration_rejects_ambiguous_ids_and_unsafe_urls`: the `timeout_s=nan` config is not a JSON value (the
  profile reader must reject a TOML `nan` before it reaches `configs`); the other 13 configs are kept.
- `test_cached_views_and_resources_do_not_perform_network_reads`: the mocks of `mmfleet.collect`,
  `urllib.request.build_opener` and `subprocess.Popen` are a Python mechanism; the results are checked.
- `test_fetch_worker_deadline_kills_and_reaps_without_putting_url_in_argv`: the Popen mock's kill and communicate
  counts are a Python mechanism. The Rust test is a black box instead: a loopback server that never answers, the
  fetch fails within 5 s, and `ps` never shows the URL token in a process argv.
- NaN and Infinity in a status body stay: `blob()` writes the bare `NaN` / `Infinity` tokens Python writes.

FleetPlacement (8 cases) runs now against mm-decide (C1).

## tests/test_storage_fleet.py (storage_fleet.rs)

The module constants the tests read are written in the Rust test with their Python values (ATTEMPT, PEER_ERROR,
SNAPSHOT_BYTES, CACHE_BYTES, STORAGE_FRESH_S, KEYS, MAX_PEERS). `SNAPSHOT_BYTES`, `READ_DEADLINE_S` and
`time.monotonic` patches become adapter parameters (C12 test hooks: tests/common/export_api.rs).

- Record (6 cases: `test_complete_record_writes_owner_only_file_and_exits_0`,
  `test_json_prints_the_snapshot_and_default_interval_is_one_second`, `test_partial_or_unknown_is_written_with_exit_1`,
  `test_usage_errors_exit_2_before_any_collection_or_write`, `test_invalid_selection_and_write_failure_exit_2`,
  `test_existing_storage_commands_write_nothing`): CLI (`mm storage record`, with patched collectors).
- `test_cli_plain_lines_json_output_and_fleet_json_are_unchanged`: CLI (`mm collect`).
- `test_attempt_marker_failure_fetches_nothing_and_exits_1`: the `mm collect` half is CLI; the library half is ported
  with a folder at the marker path instead of a patched `write_atomic`.
- `test_marker_unlink_failure_fetches_nothing`: ported with a folder at the marker path instead of a patched
  `os.unlink`.
- `test_marker_write_failure_after_unlink_leaves_no_peer_fresh`: needs an unlink that works and a write that fails in
  the same folder; only a patched `write_atomic` gives that (Python mechanism).
- `test_worker_checks_freshness_with_the_clock_after_the_response`: `worker_main` with a patched `mmfleet._http` and
  clock is a Python mechanism; the `worker_output` and collector halves are ported.
- `test_wide_json_is_rejected_in_the_worker_not_parsed_by_the_collector`: the `json.loads` spy and the `_strict_json`
  mock are a Python mechanism; the result (no cached snapshot) is ported.
- `test_mode_write_removes_its_temp_file_on_failure_and_default_path_is_unchanged`: a folder at the target makes the
  rename fail instead of a patched `os.replace`; so the target exists afterwards (as that folder), and the Python
  `assertFalse(target.exists())` is not checked.
- `test_checked_documents_are_reused_until_the_file_changes`: the results are ported; the `valid` call counts are a
  Python mechanism.
- `test_io_failure_is_not_remembered_and_never_breaks_the_scrape`: patches `os.fstat` and `os.fdopen` (Python
  mechanism).
- `test_reuse_is_bounded`: checks the private `_CHECKED` cache and `_remember` (Python internals).
- `test_reader_is_read_only`: the mocks are a Python mechanism; the black-box check (no file under the root changes)
  is ported.
- `test_host_rule_and_no_writes_or_collection`: the collect/write mocks are a Python mechanism; the data files are
  checked byte for byte.
- `test_unreadable_storage_never_hides_legacy_metrics`: patches `exported_snapshots` to raise (Python mechanism).
- `test_envelope_keys_identity_and_time_are_rejected` (`time=nan`) and
  `test_profile_storage_keys_are_optional_and_validated` (`storage_stale_after_s=nan`): NaN is not a JSON value.

## tests/test_install.py (install.rs)

- `test_backups_never_overwrite` is ported against the mm crate's `install::backup`.
- `Interpreter.test_interpreter_problems`: the E_PYTHON/W_PYTHON check of the Python interpreter has no Rust equal;
  the Rust `mm` runs no interpreter (decision 2026-11-06 12:27 item 1; mm `check.rs`). Not ported.
- The other 8 cases run `mm install` / `mm rollback` (CLI: T1).
