# The Python CLI tests against the Rust binary

`tests/mmtest.py` reads env `MM_BIN`. When it is set, every `TempData.mm(...)` run and every run through `mmtest.MM`
starts that executable in place of `python3 -I bin/mm`, `MM_CODE` names this checkout, and `mm check` runs it
directly with `MM_TEST_CHECK_READINGS=empty` (the port's equal of the Python stable-readings shim
`tests/fixtures/check-command.py`). When it is not set, nothing changes.

```sh
# build the port's mm binary first (through the port's cargo wrapper)
MM_BIN=rust/target/debug/mm nice -n 10 python3 -I tests/run_tests.py cli hook place watchdog
```

## How the counts were made

`python3 -I rust/tools/cli_test_census.py [--classes] [--json]` puts each of the 1235 tests that unittest loads from
`tests/test_*.py` in one group. It reads the test's method and the helpers it calls (static analysis; it runs no
test). Fixture writers and output checkers (`mmcore.write_atomic`, `stamp`, `AlertStore`, `Settings`, `read_json`,
`now_local`, `Locked`, `mmschema.load`/`validate`) do not count as code under test. Run it again when tests change.

| Group | Meaning | Tests |
| --- | --- | ---: |
| cli | runs mm as a process; no Python code under test: tests the Rust binary as it is | 192 |
| mixed | runs mm as a process and also calls Python code under test | 38 |
| inproc | runs mm only in-process (`load_cli().main([...])`, often with mocks): needs a process run first | 23 |
| direct | never runs mm: calls Python functions (they need Rust ports or the vectors) | 982 |

## Files that run mm

A `launch` note means the file starts mm in its own way, so `MM_BIN` does not reach those runs yet.

| File | Tests | cli | mixed | inproc | direct | Classes that are all `cli` | Launch |
| --- | ---: | ---: | ---: | ---: | ---: | --- | --- |
| test_cli.py | 9 | 9 | 0 | 0 | 0 | Golden | |
| test_hook.py | 21 | 21 | 0 | 0 | 0 | Gate, Hook, Waiter | |
| test_place.py | 10 | 10 | 0 | 0 | 0 | Place | |
| test_watchdog.py | 6 | 6 | 0 | 0 | 0 | Watchdog | |
| test_platform.py | 26 | 6 | 0 | 0 | 20 | LinuxCli | |
| test_schedule.py | 29 | 9 | 0 | 0 | 20 | Show | |
| test_sandbox_holds_c22a.py | 23 | 8 | 2 | 0 | 13 | LaunchGateFailsClosedOnACut, LaunchGateWithoutAPattern | |
| test_sandbox_holds_c20.py | 7 | 2 | 5 | 0 | 0 | PlaceShowsOnlyCleanedValues | |
| test_sandbox_holds_c22.py | 11 | 1 | 0 | 0 | 10 | | |
| test_sandbox_holds_r3.py | 3 | 0 | 3 | 0 | 0 | | |
| test_sandbox_holds_review4.py | 6 | 0 | 2 | 0 | 4 | | |
| test_recovery.py | 51 | 12 | 11 | 0 | 28 | C2Commands (2 of 3), C4Loads (4 of 6), R1Restart (4 of 5) | |
| test_resources.py | 42 | 5 | 7 | 2 | 28 | Verb (5 of 11) | bin/mm in-process; runpy |
| test_linux.py | 33 | 6 | 2 | 0 | 25 | Services (6 of 15) | |
| test_consistency.py | 12 | 3 | 1 | 1 | 7 | StatusAge (2 of 5), RunArgs (1 of 3) | bin/mm in-process |
| test_metrics.py | 23 | 2 | 0 | 1 | 20 | Export (2 of 23) | bin/mm in-process |
| test_monitoring.py | 19 | 1 | 0 | 2 | 16 | Hosting (1 of 19) | bin/mm in-process |
| test_fleet.py | 32 | 1 | 1 | 0 | 30 | Collection (1 of 24) | |
| test_generic_pools.py | 25 | 1 | 0 | 0 | 24 | GenericPools (1 of 25) | |
| test_supervisor.py | 30 | 1 | 1 | 0 | 28 | TickErrorsAndDryRun (1 of 2) | |
| test_drill.py | 11 | 0 | 1 | 0 | 10 | | |
| test_pools.py | 21 | 0 | 2 | 0 | 19 | | |
| test_notify.py | 82 | 80 | 0 | 0 | 2 | 12 of 14 classes (not Round4, SupervisorPath) | runpy time shift (22 skip under `MM_BIN`) |
| test_install.py | 10 | 8 | 0 | 0 | 2 | Interpreter (2 of 3), Setup (6 of 7) | `mmtest.MM` as a Python argv |
| test_tailscale.py | 11 | 0 | 0 | 4 | 7 | | bin/mm in-process |
| test_storage_fleet.py | 44 | 0 | 0 | 8 | 36 | | bin/mm in-process |
| test_storage_io.py | 47 | 0 | 0 | 2 | 45 | | bin/mm in-process |
| test_storage_linux.py | 37 | 0 | 0 | 2 | 35 | | bin/mm in-process |
| test_storage_darwin.py | 37 | 0 | 0 | 1 | 36 | | bin/mm in-process |

The other 33 files (517 tests) never run mm: test_cleanup_attention, test_core, test_dashboards, test_deletes,
test_guard_settings, test_live, test_metrics_storage, test_notify_send, test_pause_max, test_pause_readings,
test_pause_resume_calm, test_public, test_red_sys_memory_sign, test_red_sys_review, test_sandbox_holds,
test_sandbox_holds_r1, test_sandbox_holds_r2, test_sandbox_holds_review, test_sandbox_holds_review2 to 3 and 5 to 7,
test_slot_trial_review, test_slot_trial_review_r2, test_storage, test_usage_rows and its 5 review/transcript files,
test_vectors.

## Result under `MM_BIN`

Every verb is ported. The 29 groups of the files above pass under `MM_BIN`, except the 3 Python-only tests below.

## What still keeps a `cli` test on the Python binary

1. **test_notify.py (80 tests).** Its plain runs use `mmtest.mm_argv`, so `MM_BIN` reaches them. Its time-shift
   runs (`offset=`) patch Python's `time.time()` through `runpy`; under `MM_BIN` they set the port's clock hook
   `MM_TEST_TIME_OFFSET_S` (seconds added to the wall clock, `mm_base::time::now`) instead, so they run too. The
   loaded-module test keeps only its "sends nothing" part under `MM_BIN`.
2. **Python-only (3 tests).** They test the Python interpreter that the LaunchAgents and hooks start, so they fail
   under `MM_BIN` on purpose: `test_install.Interpreter.test_check_and_install_warn_on_a_versioned_interpreter` and
   `test_old_python_refused_and_the_hook_stays_silent` (they run `mmtest.MM` under another Python; the Rust `mm
   check` has no E_PYTHON/W_PYTHON lines), and `test_consistency.RunArgs.test_installed_argument_lists_parse` (it
   wants the plist's `ProgramArguments[2]` to be bin/mm; the Rust LaunchAgents start the Rust binary). The other 8
   test_install tests pass under `MM_BIN`.
3. **`mm check` (test_install, test_notify, test_platform, test_recovery, test_schedule).** Under `MM_BIN`,
   `tests/mmtest.py` sets `MM_TEST_CHECK_READINGS=empty`: the port's check_readings then gives `([], {}, {})`, as the
   Python shim `tests/fixtures/check-command.py` does.
4. **mixed tests (38).** They run the Rust binary, but the same test also calls Python code under test (for
   example `mmsuper.Supervisor` writes a file, then `mm status` reads it). They are useful under `MM_BIN`: the
   Python half makes the input, the Rust binary must read it the same way.
5. **inproc tests (23).** They call `bin/mm`'s `main()` in the test process and often mock Python modules (no child
   process, no reading). They test the command line but cannot reach another executable until rewritten as process
   runs; the mocks have no Rust equivalent.
