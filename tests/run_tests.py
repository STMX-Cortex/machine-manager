#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Run the machine-manager tests: python3 -I tests/run_tests.py [GROUP ...] [--quick]
One result file per group in tests/results/. --quick skips the slow and live groups (for `mm selftest`).
Temporary folders go under MM_TEST_TMP (default: the system temp folder); each test removes its own."""
import glob
import io
import os
from pathlib import Path
import sys
import time
import unittest

HERE = os.path.dirname(os.path.realpath(__file__))
sys.path.insert(0, HERE)

GROUPS = {
    "notify": ["test_notify"],  # mm notify Part A: [notify], grants, send, run, outbox, sent.jsonl (fake server)
    "storage_fleet": ["test_storage_fleet"],  # storage.json, /storage.json, fleet-storage/ caches, exporter reader
    "storage_io": ["test_storage_io"],
    "storage_darwin": ["test_storage_darwin"],
    "storage_linux": ["test_storage_linux"],
    "storage": ["test_storage"],
    "tailscale": ["test_tailscale"],
    "notify_send": ["test_notify_send"],  # mm notify Part B: secret file, URL rules, render, deliver against local fakes
    "dashboards": ["test_dashboards"],
    "monitoring": ["test_monitoring"],
    "metrics": ["test_metrics"],
    "metrics_storage": ["test_metrics_storage"],  # fleet storage families: unknown/stale omission, no sums
    "generic_pools": ["test_generic_pools"],
    "fleet": ["test_fleet"],
    "linux": ["test_linux"],
    "pools": ["test_pools"],
    "red_sys_memory_sign": ["test_red_sys_memory_sign"],  # R-1: system CPU needs a current memory sign for RED
    "red_sys_review": ["test_red_sys_review"],
    "core": ["test_core"],            # T1 parsers, T6 alerts, T7 controller, T10 names, T12 settings, B1 masking
    "usage_rows": ["test_usage_rows", "test_usage_rows_transcript"] + [
        path.stem for path in sorted(Path(HERE).glob("test_usage_rows_review*.py"))
    ],                              # coarse rule items 1-6, transcripts and every review round
    "vectors": ["test_vectors"],      # every vector, the replays (T2-T4), the schemas
    "supervisor": ["test_supervisor"] + [  # T5 tick errors and dry run, T7 slot writes and pause, T12, B2 off, B3 check
        os.path.basename(path)[:-3]
        for path in sorted(glob.glob(os.path.join(HERE, "test_slot_trial*review*.py")))
    ],
    "slot_hysteresis": [path.stem for path in sorted(Path(HERE).glob("test_slot_hysteresis*.py"))],  # raise margin, hold after down, mm on window
    "slot_ceiling": [path.stem for path in sorted(Path(HERE).glob("test_slot_ceiling*.py"))],  # a count above slots.ceiling steps down to it at once; pins, no-write modes, vectors
    "guard_settings": ["test_guard_settings"],  # names.disk_command, slots.red_comp_mb, slots.green_disk_gb
    "pause_readings": ["test_pause_readings"],  # complete growth windows, cap resets and recovery failures
    "pause_max": ["test_pause_max"],  # pause_newest_call.max_minutes: a pause ends after it, never at a critical RED
    "pause_resume_calm": ["test_pause_resume_calm"],  # pause-steady PR-1 to PR-3: a paused call resumes on GREEN or STEADY, and when pausing is turned off
    "watchdog": ["test_watchdog"],    # T5
    "hook": ["test_hook"],            # T9, the 3-line limit, fail-open
    "place": ["test_place"],          # T8
    "deletes": ["test_deletes"],      # T14a-h, T15
    "cleanup_attention": ["test_cleanup_attention"],  # cleanup size warning and worktree keep patterns
    "sandbox_holds": ["test_sandbox_holds"],  # rules 46-48: git, the pause and deletes against agent-written files
    "sandbox_holds_r1": ["test_sandbox_holds_r1"],  # C-10 read-write openers, regular slot file; C-11 markers, DELETES_FAILED
    "sandbox_holds_r2": ["test_sandbox_holds_r2"],  # C-14: QUEUE_FILE_UNREADABLE, list alerts, A1, fresh snapshot, QWAIT
    "sandbox_holds_review": ["test_sandbox_holds_review"],    # review round 1, part C: relative launcher (R10C-1)
    "sandbox_holds_review2": ["test_sandbox_holds_review2"],  # review round 2, part C: R2C-1 to R2C-3
    "sandbox_holds_review3": ["test_sandbox_holds_review3"],  # review round 3, part C: R3C-1 to R3C-3
    "sandbox_holds_r3": ["test_sandbox_holds_r3"],  # C-17, C-19 (2): `mm explain` shows no control character
    "sandbox_holds_review4": ["test_sandbox_holds_review4"],  # review round 4, part C: R4C-1 to R4C-4
    "sandbox_holds_review5": ["test_sandbox_holds_review5"],  # review round 5, part C: R5C-1 to R5C-4
    "sandbox_holds_review6": ["test_sandbox_holds_review6"],  # review round 6, part C: R6C-1, R6C-2
    "sandbox_holds_c22a": ["test_sandbox_holds_c22a"],  # C-22a: a cut never opens a gate
    "sandbox_holds_review7": ["test_sandbox_holds_review7"],  # review of C-24, part C: R7C-1 to R7C-3
    "sandbox_holds_c20": ["test_sandbox_holds_c20"],  # C-20: agent values cleaned and quoted in every output
    "sandbox_holds_c22": ["test_sandbox_holds_c22"],  # C-22 bounded lines, C-23 files hold cleaned agent values
    "consistency": ["test_consistency"],  # queue slots file, pool record alerts, status.json age limits, mm run arguments
    "install": ["test_install"],      # install, stop, start, rollback, init, check (temporary HOME)
    "cli": ["test_cli"],              # golden outputs and limits
    "cli_args": ["test_cli_args"],    # argument validation and bounded, masked usage errors
    "drill": ["test_drill"],          # the drill's stop rules on a fake reader
    "public": ["test_public"],        # no internal names in the public tree
    "recovery": ["test_recovery"],    # R1-R8: restart, self-check, safe mode, paused processes, reboot, ping
    "idle_work": ["test_idle_work"],  # IDLE_WITH_WORK and READY_WORK_STALE: ready_work_dir files, the idle timer
    "resources": ["test_resources"],  # mm resources: rows, files only, facts, cpu_pct, runners, the idle rule, schemas
    "platform": ["test_platform"],    # the platform layer, the Linux path (MM_PLATFORM=linux), fail closed without ps or lsof
    "schedule": ["test_schedule"],    # [schedule]: intervals, the loop's wait, the watchdog plist, W_SCHEDULE, mm settings show
    "live_risks": ["test_live_risks"],  # live risks 1-3: broken off.json/safe.json fail closed, own_files names, paused.json
    "live_risks_review": ["test_live_risks_review"],  # live risks review round 1: parent swap, no slot write, pid range, user fields, mm on folder, no status.json
    "live": ["test_live"],            # T13: the fast readings agree with the macOS commands, here and now
}
SLOW = ("live", "drill")


def main(argv):
    quick = "--quick" in argv
    want = [a for a in argv if not a.startswith("--")] or [g for g in GROUPS if not (quick and g in SLOW)]
    os.makedirs(os.path.join(HERE, "results"), exist_ok=True)
    bad, total = 0, 0
    for g in want:
        buf = io.StringIO()
        suite = unittest.TestSuite()
        for m in GROUPS[g]:
            suite.addTests(unittest.defaultTestLoader.loadTestsFromName(m))
        t0 = time.time()
        res = unittest.TextTestRunner(stream=buf, verbosity=2).run(suite)
        ok = res.wasSuccessful()
        bad += not ok
        total += res.testsRun
        text = "%s %s: %d tests, %d failures, %d errors, %d skipped, %.1f s, at %s\n\n%s" % (
            g, "PASS" if ok else "FAIL", res.testsRun, len(res.failures), len(res.errors), len(res.skipped),
            time.time() - t0, time.strftime("%Y-%m-%d %H:%M:%S"), buf.getvalue())
        with open(os.path.join(HERE, "results", g + ".txt"), "w") as f:
            f.write(text)
        print(text.splitlines()[0])
    print("groups=%d tests=%d failed_groups=%d" % (len(want), total, bad))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
