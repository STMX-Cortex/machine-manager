# What mm-tests-parity does not port 1:1

This crate ports tests/test_slot_hysteresis.py (105 test methods) and tests/test_idle_work.py (89 test methods) from
main 45b4bd5. Every Python test method has one Rust case, named `<class>_<method>` and marked
`// from tests/<file>: Class.test_name`. The CLI cases run the port's `mm` (test bin `mm-t6-mm`, the same
`mm::main_os` entry point) with the test's data folder as its environment and a fake launchctl.

## Counts

- unittest runs 118 hysteresis tests = 105 test methods + 13 inherited runs. SupervisorReview (7 own) inherits
  SupervisorHour's 3 tests; ControllerFileShapes (8 own) inherits SupervisorReview's 10 (its 7 + the 3). The
  subclasses add helpers only (build, tick_until, path, held_full_hold, failing_copy) and override no setUp or
  helper the inherited tests use, so those 13 runs repeat a test on the same fixture. Each method is ported once.
  subTest blocks (21) run inside their method and are ported inside it; no hysteresis test skips (2 darwin_only
  tests run on the Mac and are ignored elsewhere, as in Python).
- `fixture_pyrandom_matches_cpython` is a Rust-only check of the fixture (CPython's Mersenne Twister, for `jitter`).

## Values a Rust JSON value cannot hold

- test_slot_hysteresis BadLastDown.BAD and `test_other_invalid_times_become_now`: the subcases NaN, inf and -inf of
  a controller state handed to slot_decide directly are left out (a `serde_json::Value` holds no NaN or infinity).
  The other bad values (a text, a bool, a list, a dict, NOW + 1e9, 10 ** 400 as a big integer) are kept. A NaN read
  from a file is the readers' case (read_clear, the ready-work files, the timer record): those tests keep it.

## Python mechanisms with another Rust form

- `mock.patch.object(...)` of module functions (mmsuper.keep_copy, mmcore.write_atomic for one file name,
  mmcore.append_line for errors.log, mmrecover.log, os.open for the ready-work folder): fault guards in
  `src/api.rs` (`faults::*`), which use C13's test seams.
- `sup.queue.read = ...`, `mmread.disk_free_gb = ...`, the `_control` that sets `virtual_slots = would`: the test
  wrappers of the supervisor's dependencies in `src/api.rs` (`sup::Opts`). The replaced `_control` is the
  supervisor's `no_control` seam plus `virtual_slots` set before each tick.
- IdleRule `test_no_automatic_action` and Owners `test_a_missing_listed_file_alerts_and_clears_next_tick`: Python
  records os.kill/os.killpg, Pauser.pause/resume and Trim._start through mocks. The Rust cases record every SIGSTOP,
  SIGCONT and child kill that the supervisor's recovery and host send, every command its host runs (no `cachetrim`),
  and the deletes kicks (none).
- GoodFiles `test_folder_link_and_fifo_named_json_are_bad`: Python's SIGALRM guard is a watchdog thread that, after
  30 s, opens the FIFO read-write so a blocked open ends, then fails the test.
- `skipTest` (root reads a mode-000 file, the schema checker has no uniqueItems): the case prints why and returns.
- `darwin_only` (`mm restart --clear-safe`): `#[cfg_attr(not(target_os = "macos"), ignore)]`.
