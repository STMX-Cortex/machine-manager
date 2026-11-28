# SPDX-License-Identifier: Apache-2.0
"""Phase A, slice 1: a help request never acts (A1a), unknown words are refused before any action (A1b), `mm place`
enforces its request schema (A4a) and every usage error is one clean line (A4b). The test names carry the case IDs.

Each case runs mm as its own process with --data in the test's temporary folder and a disposable profile. Fake
launchctl, systemctl, gh and guard commands log every call. Help and refusal cases record every entry under the test's
folder (data, profile, home with its LaunchAgents, XDG config with its systemd units, MM_BASE, working folder): names,
kinds, modes, sizes, times and hashes, before and after, and require no difference and no logged call.
The U5 self-check (S1-09) parses the real argument lists mm writes or prints and passes them to bin/mm's
check_argv in a child process.
Round 2 (contract section 8): S1-19 to S1-27; check_argv gets each list itself and must leave it as it was (S1-26).
Round 3 (contract section 9): S1-28 to S1-33, S1-24 with a repeated --minutes.
Round 4 (contract section 10): S1-34 to S1-37, an open secret value past the shown words; S1-33b and S1-38 (section 9,
added 16:45).
Round 5 (contract section 11, R5-3): S1-39 to S1-44, a quoted value of a secret flag, in both spellings.
Round 6 (contract section 12): S1-45 to S1-55, masking across cuts and before the selected argument positions."""
import ast
import contextlib
import glob
import hashlib
import importlib
import json
import os
import plistlib
import re
import shlex
import shutil
import signal
import stat
import subprocess
import sys
import threading
import time
import unittest

import mmtest
from mmtest import MM, TempData, mmcore

RUN_TIMEOUT = 15  # s; a base command that does not end (serve, wait, selftest) is stopped with its process group
ERROR = re.compile(r"^E_[A-Z_]+ .+; fix: .+$")
SESSION = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee"
CALLS = "calls"  # the folder of the fakes' call logs: left out of the before/after record, checked on its own
# Run bin/mm with sys.executable set to argv[1] (tests/test_install.py's way): `mm selftest` then runs that program.
AS_PYTHON = ("import runpy, sys; sys.executable = sys.argv[1]; sys.argv = [sys.argv[2]] + sys.argv[3:]; "
             "runpy.run_path(sys.argv[0], run_name='__main__')")
_HELP = []


def help_text():
    """What `mm help` prints (H2: every help request prints the same)."""
    if not _HELP:
        r = subprocess.run(MM + ["help"], capture_output=True, text=True, timeout=RUN_TIMEOUT)
        assert r.returncode == 0 and r.stdout.startswith("mm - machine-manager"), r
        _HELP.append(r.stdout)
    return _HELP[0]


def tree(root):
    """Every entry under root but CALLS: kind, mode, size, modification time, and a file's hash or a link's target."""
    out = {".": os.lstat(root).st_mtime_ns}
    for folder, dirs, files in os.walk(root):
        if folder == root:
            dirs[:] = [d for d in dirs if d != CALLS]
        for name in dirs + files:
            p = os.path.join(folder, name)
            st = os.lstat(p)
            rec = (stat.S_IFMT(st.st_mode), stat.S_IMODE(st.st_mode), st.st_size, st.st_mtime_ns)
            if stat.S_ISREG(st.st_mode):
                with open(p, "rb") as f:
                    rec += (hashlib.sha256(f.read()).hexdigest(),)
            elif stat.S_ISLNK(st.st_mode):
                rec += (os.readlink(p),)
            out[os.path.relpath(p, root)] = rec
    return out


def tree_diff(before, after):
    return (["added " + k for k in sorted(set(after) - set(before))] +
            ["removed " + k for k in sorted(set(before) - set(after))] +
            ["changed " + k for k in sorted(set(before) & set(after)) if before[k] != after[k]])


def what(line):
    """The `what` part of an `E_CODE what; fix: how` line."""
    return line.split(" ", 1)[1].rsplit("; fix: ", 1)[0]


# A shown word as printed: bare characters and quoted parts (with their escapes), glued, so a `...` next to a quote
# belongs to its word
SHOWN_WORD = re.compile(r'(?:"(?:[^"\\]|\\.)*"|[^\s"])+')


def shown_words(text):
    """The words of text as printed (SHOWN_WORD); None when a quote is left open."""
    if SHOWN_WORD.sub("", text).strip():
        return None
    return SHOWN_WORD.findall(text)


def synthetic_secrets():
    """The suite's synthetic secrets and their planted parts (tests/test_core.py, B1Masking)."""
    test_core = importlib.import_module("test_core")
    return test_core.B1Masking.SECRETS, test_core.B1Masking.PLANTED


def split_after_line_break():
    """S1-19: [(argv, parts that must not show)]; a secret split across two words, the first word ending in a line
    feed (values from the masking fixtures)."""
    secrets, _ = synthetic_secrets()
    password = next(s for s in secrets if s.startswith("--password ")).split(" ", 1)[1]
    token = next(s for s in secrets if " Bearer " in s).rsplit(" ", 1)[1]
    return [(["on", "--password\n", password], ["hunter2", "planted"]),
            (["stop", "Bearer\n", token], ["planted", "token.value", "123456"]),
            (["status", "password=\n", password], ["hunter2", "planted"])]


class Args(TempData):
    """A fixture machine: a disposable profile, a fresh GREEN status, two active alerts, a recipient session, and
    fakes for every outside command a verb could run."""

    def setUp(self):
        super().setUp()
        self.write_settings(**{"slots.cores": 10, "slots.floor": 3, "slots.ceiling": 10, "self.restart_wait_s": 5})
        self.queue_dir()
        self.cwd = os.path.join(self.root, "cwd")
        os.makedirs(self.cwd)
        os.makedirs(os.path.join(self.root, CALLS))
        self.profiles = os.path.join(self.root, "profiles")
        os.makedirs(self.profiles)
        self.profile_file = os.path.join(self.profiles, "test.toml")
        shutil.copy(mmtest.PROFILE, self.profile_file)
        os.environ["MM_PROFILE"] = self.profile_file
        ok = '[ "$1" = "--version" ] && { echo "gh version 0.0 (fake)"; exit 0; }\nexit 1\n'
        self._env.setdefault("MM_GUARD", os.environ.get("MM_GUARD"))
        os.environ.update(MM_LAUNCHCTL=self.fake("launchctl"), MM_SYSTEMCTL=self.fake("systemctl"),
                          MM_GH=self.fake("gh", ok), MM_GUARD=self.fake("guard", 'echo "fits: 120 of 50000 minutes"\n'))
        with open(os.path.join(self.data, "recipient.md"), "w") as f:
            f.write("# agent state\n\nSession: %s\n" % SESSION)
        self.status("GREEN")
        self.alert("DISK_LOW", "ACTION", "disk 35 GB free < 40 GB", command="mm cleanup")
        self.alert("MEM", "ATTENTION", "memory AMBER: free 45% < 50%", command="mm status", name="MEM_AMBER")

    def alert(self, key, level, text, command=None, name=None):
        st = mmcore.AlertStore(self.s(), mid="test-machine")
        st.begin()
        st.raise_(key, name or key, level, text, command=command)

    def fake(self, name, tail="exit 0\n"):
        """A fake command that logs each call (its arguments) to CALLS/<name>.txt."""
        p = os.path.join(self.root, "fake-" + name)
        with open(p, "w") as f:
            f.write('#!/bin/sh\necho "$@" >> %s\n%s' % (shlex.quote(os.path.join(self.root, CALLS, name + ".txt")), tail))
        os.chmod(p, stat.S_IRWXU)
        return p

    def calls(self):
        """{fake name: [logged calls]} for each fake that was called."""
        out = {}
        for p in glob.glob(os.path.join(self.root, CALLS, "*.txt")):
            with open(p) as f:
                lines = f.read().splitlines()
            if lines:
                out[os.path.basename(p)[:-4]] = lines
        return out

    def forget_calls(self):
        for p in glob.glob(os.path.join(self.root, CALLS, "*.txt")):
            os.remove(p)

    def status(self, state, reasons=("ok",), free=80):
        mmcore.write_atomic(os.path.join(self.data, "status.json"), json.dumps(mmcore.stamp(
            {"kind": "machine", "time": time.time(), "state": state, "reasons": list(reasons), "mode": "observe",
             "slots": 5, "slots_would": 5, "busy": 0, "waiting": 0, "disk_gb": 107.2,
             "readings": {"free_pct": free, "swap_used_mb": 0, "comp_mb": 100, "pressure": 1, "load5": 1.5,
                          "sys_pct": 5.0}}, mid="test-machine")))

    def mm_run(self, *args, data=True, env=None, unset=(), stdin=subprocess.DEVNULL, timeout=RUN_TIMEOUT, cmd=None):
        """mm as its own process (in its own process group, stopped with it at the timeout), from a working folder
        inside the test folder. data: --data DIR first. Returns (rc or "timeout", stdout, stderr)."""
        e = dict(os.environ)
        e.update(env or {})
        for k in unset:
            e.pop(k, None)
        argv = (cmd or MM) + (["--data", self.data] if data else []) + list(args)
        p = subprocess.Popen(argv, cwd=self.cwd, env=e, stdin=stdin, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                             text=True, start_new_session=True)
        try:
            out, err = p.communicate(timeout=timeout)
            return p.returncode, out, err
        except subprocess.TimeoutExpired:
            with contextlib.suppress(ProcessLookupError):
                os.killpg(p.pid, signal.SIGKILL)
            try:
                out, err = p.communicate(timeout=5)
            except subprocess.TimeoutExpired:  # a child outside the group still holds the pipes
                out, err = "", ""
            return "timeout", out, err

    def assert_unchanged(self, before, label):
        self.assertEqual(tree_diff(before, tree(self.root)), [], "%s: no file or folder change" % (label,))
        self.assertEqual(self.calls(), {}, "%s: no service manager, gh or guard call" % (label,))

    def assert_help(self, *args, **kw):
        """A help request: the text of `mm help`, exit 0, nothing on stderr, no change, no call."""
        text = help_text()
        before = tree(self.root)
        rc, out, err = self.mm_run(*args, **kw)
        self.assertEqual((rc, out, err), (0, text, ""), "%s: HELP and exit 0" % (args,))
        self.assert_unchanged(before, args)

    def assert_usage(self, *args, **kw):
        """A refusal: exit 2, one physical `E_USAGE what; fix: how` line, no change, no call. Returns the line."""
        before = tree(self.root)
        rc, out, err = self.mm_run(*args, **kw)
        self.assertEqual(rc, 2, (args, out, err))
        self.assert_one_line(out, args)
        self.assertTrue(out.startswith("E_USAGE "), (args, out))
        self.assertEqual(err, "", args)
        self.assert_unchanged(before, args)
        return out[:-1]

    def check_argv(self, argvs):
        """bin/mm's check_argv on each argument list (CHECK), in a child process with no usable profile or data
        folder; also requires that it changed no file and no environment variable."""
        self.forget_calls()  # the calls of the fixture steps before
        before = tree(self.root)
        env = dict(os.environ, MM_PROFILE=os.path.join(self.profiles, "missing.toml"),
                   MM_DATA=os.path.join(self.root, "no-data"))
        p = subprocess.run([sys.executable, "-I", "-B", "-c", CHECK, os.path.join(mmtest.BIN, "mm")], cwd=self.cwd, env=env,
                           input=json.dumps(argvs), capture_output=True, text=True, timeout=RUN_TIMEOUT)
        self.assertEqual(p.returncode, 0, p.stderr[-2000:])
        res = json.loads(p.stdout)
        self.assertTrue(res["env_same"], "check_argv changes no environment variable")
        self.assertEqual(res["changed"], [], "S1-26: check_argv changes no list it gets")
        self.assert_unchanged(before, "check_argv")
        return dict(zip(map(tuple, argvs), res["results"]))

    def assert_one_line(self, out, label):
        self.assertTrue(out.endswith("\n") and len(out.splitlines()) == 1 and "\r" not in out, (label, out))
        self.assertRegex(out[:-1], ERROR, label)

    def assert_short_words(self, line, label):
        """E2: every shown word of the line's `what` part has at most 80 characters, its quotes and `...` included.
        Returns the shown words."""
        words = shown_words(what(line))
        self.assertIsNotNone(words, (label, "a quote left open", line[:200]))
        self.assertEqual([w for w in words if len(w) > 80], [], (label, line[:300]))
        return words

    def assert_cut_word(self, words, label, quoted=False):
        """The long word is shown cut: one shown word with `...`, at least 20 characters long (quoted: in quotes)."""
        cut = [w for w in words if "..." in w]
        self.assertEqual(len(cut), 1, (label, words))
        self.assertGreaterEqual(len(cut[0]), 20, (label, cut))
        if quoted:
            self.assertTrue(cut[0].startswith('"'), (label, cut))


# ------------------------------------------------------------------------------------------------ A1a: help never acts

class Help(Args):
    def test_s1_01_on_help_changes_nothing(self):
        """Fails on the base commit: `on --help` removes off.json and ends safe mode."""
        mmcore.write_atomic(os.path.join(self.data, "off.json"), json.dumps(
            mmcore.stamp({"off": True, "since": "2026-11-28 10:00:00", "reason": "owner"}, mid="test-machine")))
        mmcore.write_atomic(os.path.join(self.data, "safe.json"), json.dumps(
            mmcore.stamp({"safe": True, "since": "2026-11-28 10:00:00", "reason": "unclean starts"}, mid="test-machine")))
        self.assert_help("on", "--help")
        self.assertTrue(os.path.exists(os.path.join(self.data, "off.json")))
        self.assertTrue(os.path.exists(os.path.join(self.data, "safe.json")))

    def test_s1_02_off_help_writes_no_off_file(self):
        """Fails on the base commit: each form writes off.json (the last one with the reason "--help")."""
        for args in (["off", "--help"], ["off", "-h"], ["off", "--reason", "x", "--help"], ["off", "--reason", "--help"]):
            self.assert_help(*args)
            self.assertFalse(os.path.exists(os.path.join(self.data, "off.json")), args)

    def test_s1_03_service_verbs_help_makes_no_service_call(self):
        """Fails on the base commit: the verbs run launchctl (systemctl on the Linux path) and write files."""
        platforms = [{}] + ([{"MM_PLATFORM": "linux"}] if mmtest.mmplat.DARWIN else [])
        for env in platforms:
            for args in (["rollback", "--help"], ["install", "--help"], ["stop", "--help"], ["start", "--help"],
                         ["restart", "--help"], ["restart", "--clear-safe", "--help"]):
                self.assert_help(*args, env=env)

    def test_s1_04_owner_verbs_help_changes_nothing(self):
        """Fails on the base commit: a pin, an unpin, an ack, an event, a watch, a drill folder; init and cleanup
        print their own output."""
        mmcore.write_atomic(os.path.join(self.data, "override.json"), json.dumps(
            mmcore.stamp({"slots": 4, "until": time.time() + 3600, "reason": "pinned by hand"}, mid="test-machine")))
        for args in (["slots", "pin", "4", "--minutes", "60", "--help"], ["slots", "unpin", "--help"], ["cleanup", "--help"],
                     ["drill", "memory", "--help"], ["ack", "DISK_LOW", "--help"], ["init", "--help"],
                     ["event", "timing-failure", "--help"], ["watch", "1", "--help"]):
            self.assert_help(*args)
        self.assertEqual(sorted(os.listdir(self.cwd)), [], "init made no profile")

    def test_s1_05_every_other_verb_help_changes_nothing(self):
        """Fails on the base commit: each verb runs (or refuses) instead of printing HELP. mm runs with sys.executable
        set to a fake Python that logs its call, so a selftest that runs is one logged call (never the suite)."""
        as_fake = MM[:2] + ["-c", AS_PYTHON, self.fake("python", "exit 1\n"), MM[-1]]
        for verb in ("snapshot", "status", "alerts", "explain", "resources", "collect", "place", "wait", "check",
                     "selftest", "settings", "metrics", "serve", "notify", "storage", "tailscale", "recover-paused",
                     "watchdog", "run", "bogus"):
            for word in ("--help", "-h"):
                self.assert_help(verb, word, cmd=as_fake)

    def test_s1_05_hook_help_exits_at_once_without_reading_input(self):
        """Fails on the base commit: the hook reads its input and prints no HELP. The time limit allows a slow Python
        start; the proof that no input is read is the unchanged file offset below."""
        text = help_text()
        before = tree(self.root)
        p = subprocess.Popen(MM + ["--data", self.data, "hook", "--help"], cwd=self.cwd, stdin=subprocess.PIPE,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
        stop = threading.Timer(RUN_TIMEOUT, lambda: os.killpg(p.pid, signal.SIGKILL))
        t0 = time.monotonic()
        stop.start()
        try:
            out = p.stdout.read()  # its standard input stays open and unwritten until it ends
            p.wait()
        finally:
            stop.cancel()
            p.stdin.close()
            err = p.stderr.read()
            p.stderr.close()
            p.stdout.close()
        self.assertLess(time.monotonic() - t0, 10.0, "hook --help exits promptly")
        self.assertEqual((p.returncode, out.decode(), err.decode()), (0, text, ""))
        self.assert_unchanged(before, "hook --help")
        # standard input as a regular file: a read moves the shared offset
        f = os.path.join(self.root, "hook-input.json")
        with open(f, "w") as fh:
            json.dump({"session_id": SESSION, "hook_event_name": "PostToolUse"}, fh)
        before = tree(self.root)
        with open(f, "rb") as fh:
            rc, out, err = self.mm_run("hook", "--help", stdin=fh)
            offset = os.lseek(fh.fileno(), 0, os.SEEK_CUR)
        self.assertEqual((rc, out, err, offset), (0, text, "", 0), "HELP, and no byte of the input read")
        self.assert_unchanged(before, "hook --help with input")

    def test_s1_05b_help_in_a_global_option_value(self):
        """Fails on the base commit: --help becomes the data folder (stop) or the profile (on)."""
        self.assert_help("stop", "--data", "--help", data=False)
        self.assert_help("on", "--profile", "--help", data=False)

    def test_s1_06_help_without_a_usable_profile(self):
        """Fails on the base commit: E_NO_PROFILE or E_PROFILE, exit 2."""
        bad = os.path.join(self.profiles, "broken.toml")
        with open(bad, "w") as f:
            f.write("name = [unclosed\n")
        self.assert_help("on", "--help", unset=("MM_PROFILE",))
        self.assert_help("on", "--help", env={"MM_PROFILE": os.path.join(self.profiles, "missing.toml")})
        self.assert_help("on", "--help", env={"MM_PROFILE": bad})

    def test_h4_no_verb_and_help_forms_stay(self):
        """Passes on the base commit (H4)."""
        text = help_text()
        for args in (["help"], ["-h"], ["--help"]):
            self.assertEqual(self.mm_run(*args, data=False), (0, text, ""), args)
        self.assertEqual(self.mm_run(data=False), (2, text, ""), "no verb")


# ------------------------------------------------------------------------------------------------ A1b: unknown words

NEW_REFUSAL = re.compile(r"^E_USAGE mm (\S+(?: \S+)?) does not take (.+); fix: mm help$")
# S1-24: (argv, the option given twice); A, B, P and Q are relative, so a command that acted would make them in the
# test's working folder
GIVEN_TWICE = [(["status", "--data", "A", "--data", "B"], "--data"), (["status", "--profile", "P", "--profile", "Q"], "--profile"),
               (["status", "--json", "--json"], "--json"), (["off", "--reason", "a", "--reason", "b"], "--reason"),
               (["restart", "--clear-safe", "--clear-safe"], "--clear-safe"),
               (["slots", "pin", "4", "--minutes", "5", "--minutes", "6"], "--minutes")]
# Round 3 (contract section 9). S1-29: where a second --json stands; D is relative, as A, B, P and Q above
JSON_TWICE = [["--json", "--json", "status"], ["slots", "--json", "--json", "unpin"], ["slots", "unpin", "--json", "--json"],
              ["status", "--json", "--data", "D", "--json"], ["explain", "DISK_LOW", "--json", "--json"],
              ["stop", "--reason", "--json", "--json"]]
# S1-30: the last copy has no value; S1-31: one copy with no value
LAST_COPY_NO_VALUE = [(["off", "--reason", "a", "--reason"], "--reason"), (["status", "--data", "A", "--data"], "--data"),
                      (["status", "--profile", "P", "--profile"], "--profile")]
ONCE_NO_VALUE = [(["off", "--reason"], "--reason"), (["status", "--data"], "--data"), (["status", "--profile"], "--profile")]
# S1-33: one --json in each place stays valid
ONE_JSON = [["--json", "status"], ["status", "--json"], ["resources", "--json"], ["--json", "--profile", "P", "check"]]
# S1-33b (section 9, added 16:45): a --json that is the value of --data / --profile is no repeat
JSON_AS_VALUE = [["status", "--data", "--json", "--json"], ["status", "--profile", "--json", "--json"]]


class Refusals(Args):
    def test_s1_07_unknown_words_are_refused(self):
        """Fails on the base commit: each command acts or reads and ignores the extra word."""
        mmcore.write_atomic(os.path.join(self.data, "override.json"), json.dumps(
            mmcore.stamp({"slots": 4, "until": time.time() + 3600, "reason": "pinned by hand"}, mid="test-machine")))
        cases = [(["on", "extra"], "on"), (["on", "--reason", "x"], "on"), (["rollback", "now"], "rollback"),
                 (["install", "extra"], "install"), (["stop", "extra"], "stop"), (["start", "extra"], "start"),
                 (["restart", "extra"], "restart"), (["off", "extra"], "off"), (["slots", "unpin", "extra"], "slots"),
                 (["status", "extra"], "status"), (["alerts", "extra"], "alerts"),
                 (["explain", "DISK_LOW", "extra"], "explain"), (["ack", "DISK_LOW", "extra"], "ack"),
                 (["cleanup", "extra"], "cleanup"), (["check", "extra"], "check"),
                 (["recover-paused", "extra"], "recover-paused"), (["watchdog", "extra"], "watchdog")]
        for args, verb in cases:
            line = self.assert_usage(*args)
            m = NEW_REFUSAL.match(line)  # U6: the form of a new refusal
            self.assertTrue(m, (args, line))
            self.assertIn(m.group(1), (verb, " ".join(args[:2])), (args, line))
            self.assertEqual(m.group(2), " ".join(args[-2:]) if args == ["on", "--reason", "x"] else args[-1], line)

    def test_s1_15_global_option_without_value_or_twice(self):
        """Fails on the base commit: status prints its lines (a missing value is ignored; the last --data wins)."""
        a, b = os.path.join(self.root, "A"), os.path.join(self.root, "B")
        self.assert_usage("status", "--data", data=False)
        self.assert_usage("status", "--data", a, "--data", b, data=False)
        self.assert_usage("status", "--profile", data=False)
        self.assertFalse(os.path.exists(a) or os.path.exists(b))

    def test_s1_24_option_given_twice(self):
        """Fails on the base commit: each command runs (the last --data or --profile wins, the repeat is ignored).
        R2-4: the message names the option. Round 3 adds the repeated --minutes of `slots pin`: no pin."""
        for args, option in GIVEN_TWICE:
            line = self.assert_usage(*args, data=option != "--data")
            self.assertEqual(line, "E_USAGE %s given twice; fix: mm help" % option, args)
        self.assertEqual(sorted(os.listdir(self.cwd)), [], "no data folder or profile made from A, B, P or Q")
        self.assertFalse(os.path.exists(os.path.join(self.data, "override.json")), "no pin")

    def test_s1_28_second_json_is_no_reason_value(self):
        """Fails on the base commit: the first --json is the global, the second the reason, and off writes off.json.
        R3-1: the second --json is a repeat; main prints what check_argv returns for the same words."""
        args = ["off", "--reason", "--json", "--json"]
        line = self.assert_usage(*args)
        self.assertEqual(line, "E_USAGE --json given twice; fix: mm help")
        self.assertFalse(os.path.exists(os.path.join(self.data, "off.json")), "no off.json")
        argvs = [["--data", self.data] + args, args]
        got = self.check_argv(argvs)
        for a in argvs:
            self.assertEqual(got[tuple(a)], line, a)

    def test_s1_29_second_json_wherever_it_stands(self):
        """Fails on the base commit: each command runs (stop calls the service manager) or reports another error. R3-1."""
        for args in JSON_TWICE:
            line = self.assert_usage(*args, data="--data" not in args)
            self.assertEqual(line, "E_USAGE --json given twice; fix: mm help", args)
        self.assertEqual(sorted(os.listdir(self.cwd)), [], "no data folder made from D")

    def test_s1_30_last_copy_without_value_is_given_twice(self):
        """Fails on the base commit: off reports a missing value, status runs. R3-2: the repeat wins."""
        for args, option in LAST_COPY_NO_VALUE:
            line = self.assert_usage(*args, data=option != "--data")
            self.assertEqual(line, "E_USAGE %s given twice; fix: mm help" % option, args)
        self.assertEqual(sorted(os.listdir(self.cwd)), [], "no data folder or profile made from A or P")

    def test_s1_31_one_copy_without_value_still_needs_a_value(self):
        """Must stay (rounds 1 and 2, S1-15): one option with no value is `... needs a value`, never "given twice".
        On the base commit only off refuses (`--reason needs a value`); status runs."""
        for args, option in ONCE_NO_VALUE:
            line = self.assert_usage(*args, data=option != "--data")
            self.assertTrue(what(line).endswith("needs a value"), (args, line))
            self.assertIn(option, what(line), args)
            self.assertNotIn("given twice", line, args)

    def test_s1_33_one_json_in_each_place_stays_valid(self):
        """Fails on the base commit: bin/mm has no check_argv. R3-3: a single --json passes the table."""
        argvs = ONE_JSON + [["--data", "fixture-dir"] + a for a in ONE_JSON]
        got = self.check_argv(argvs)
        self.assertEqual({a: r for a, r in got.items() if r is not None}, {})

    def test_s1_33b_json_as_data_or_profile_value_is_no_repeat(self):
        """Fails on the base commit: bin/mm has no check_argv. The first --json is the path of --data / --profile, the
        second the only global flag."""
        got = self.check_argv(JSON_AS_VALUE + [["--data", "fixture-dir"] + JSON_AS_VALUE[1]])
        self.assertEqual({a: r for a, r in got.items() if r is not None}, {})

    def test_s1_33b_json_as_data_or_profile_value_runs(self):
        """Passes on the base commit: the table lets both forms through. status reads the data folder `./--json` and
        prints JSON; the profile `--json` is a profile name, so mm looks for profiles/--json.toml and reports it missing.
        Each form brings its own --data (data=False: the helper adds no other global option)."""
        rc, out, err = self.mm_run("--data", self.data, *JSON_AS_VALUE[1], data=False)
        self.assertEqual((rc, err), (2, ""), (out, err))
        self.assertTrue(out.startswith("E_PROFILE ") and "--json.toml" in out, out)
        self.assertNotIn("E_USAGE", out)
        shutil.copytree(self.data, os.path.join(self.cwd, "--json"))
        rc, out, err = self.mm_run(*JSON_AS_VALUE[0], data=False)
        self.assertEqual((rc, err), (0, ""), (out, err))
        self.assertEqual(json.loads(out)["state"], "GREEN", out)

    def test_u3_repeated_option_and_bad_value(self):
        """U3. Fails on the base commit: off, slots pin and watch take the first value and ignore the repeat. The place,
        stop and event forms already give E_USAGE there."""
        for args in (["off", "--reason", "a", "--reason", "b"], ["slots", "pin", "4", "--minutes", "60", "--minutes", "30"],
                     ["watch", "123456", "--note", "a", "--note", "b"], ["place", "--kind", "go-test", "--kind", "py-suite"],
                     ["place", "--shards"], ["place", "--shards", "x"], ["stop", "--reason"],
                     ["event", "timing-failure", "--note"]):
            self.assert_usage(*args)

    def test_u6_strict_verbs_keep_their_messages(self):
        """Passes on the base commit: the verbs that were strict keep their own refusal text."""
        line = self.assert_usage("metrics", "extra")
        self.assertEqual(line, "E_USAGE metrics accepts no arguments or --json; fix: mm metrics [--profile FILE] [--data DIR]")
        line = self.assert_usage("run", "extra")
        self.assertEqual(line, "E_USAGE mm run does not take extra; fix: mm help")

    def test_s1_16_allowed_repeated_options(self):
        """Passes on the base commit: repeated --include/--exclude and --tag are accepted."""
        rc, out, err = self.mm_run("storage", "--include", "/", "--include", self.root, "--exclude", self.data)
        self.assertIn(rc, (0, 1), (out, err))
        self.assertTrue(out.startswith("storage="), out)
        self.assertNotIn("E_USAGE", out)
        rc, out, err = self.mm_run("notify", "send", "--key-file", os.path.join(self.root, "agent.key"), "--level", "normal",
                                "--title", "build done", "--text", "all green", "--tag", "a", "--tag", "b")
        self.assertEqual((rc, out, err), (2, "E_NOTIFY_OFF phone notifications are off in this profile; fix: "
                                             "ask the owner; [notify] enabled = true (NOTIFY.md)\n", ""))


# ------------------------------------------------------------------------------------------------ U4: the hook

class HookWords(Args):
    def hook(self, *args):
        data = json.dumps({"session_id": SESSION, "hook_event_name": "PostToolUse"})
        p = subprocess.run(MM + list(args), cwd=self.cwd, input=data, capture_output=True, text=True, timeout=RUN_TIMEOUT)
        return p.returncode, p.stdout, p.stderr

    def test_s1_10_hook_keeps_exit_0_and_its_output(self):
        """Passes on the base commit: the hook shows the unseen alerts and exits 0, extra words or not."""
        other = os.path.join(self.root, "other-data")
        for args in (["hook", "--event", "PostToolUse", "extra", "--data", self.data],
                     ["hook", "--event", "PostToolUse", "extra", "--data", other, "--data", self.data]):
            self.assert_base_hook_output(args)
        self.assertFalse(os.path.exists(other))

    def test_s1_25_hook_with_a_global_option_without_value(self):
        """Passes on the base commit: a --data with no value is left to the hook, which shows the unseen alerts of the
        data folder in MM_DATA and exits 0."""
        self.assert_base_hook_output(["hook", "--event", "PostToolUse", "--data"])

    def test_s1_32_help_and_hook_win_over_json_twice(self):
        """Fails on the base commit (the help form: off writes off.json with the reason "--json"); the hook form passes
        there. R3-3: a help request wins over the repeat; the hook keeps exit 0 and its output."""
        self.assert_help("off", "--reason", "--json", "--json", "--help")
        self.assertFalse(os.path.exists(os.path.join(self.data, "off.json")), "no off.json")
        self.assert_base_hook_output(["hook", "--event", "PostToolUse", "--json", "--json"])

    def test_s1_38_json_twice_before_the_hook_verb(self):
        """Fails on the base commit: main takes the second --json as the verb (`E_USAGE unknown verb`, exit 2), and
        bin/mm has no check_argv. R3-3 for a repeat before the verb:
        exit 0 and no E_USAGE line, at main and in check_argv; not the base-output check of S1-10, S1-25, S1-32."""
        args = ["--json", "--json", "hook", "--event", "PostToolUse"]
        rc, out, err = self.hook(*args)
        self.assertEqual(rc, 0, (out, err))
        self.assertNotIn("E_USAGE", out + err)
        got = self.check_argv([args])
        self.assertIsNone(got[tuple(args)])

    def assert_base_hook_output(self, args):
        """The output of the base commit: the two unseen alerts once, then nothing; exit 0 both times."""
        rc, out, err = self.hook(*args)
        self.assertEqual((rc, err), (0, ""), args)
        ctx = json.loads(out)["hookSpecificOutput"]
        self.assertEqual(ctx["hookEventName"], "PostToolUse")
        self.assertIn("ACTION DISK_LOW disk 35 GB free < 40 GB | do: mm cleanup", ctx["additionalContext"], args)
        self.assertIn("ATTENTION MEM_AMBER memory AMBER: free 45% < 50% | do: mm status", ctx["additionalContext"])
        rc, out, err = self.hook(*args)
        self.assertEqual((rc, out, err), (0, "", ""), "seen alerts are not shown again")
        self.clear_seen()

    def clear_seen(self):
        for p in glob.glob(os.path.join(self.data, "state", "*")):
            if "seen" in os.path.basename(p) or "cursor" in os.path.basename(p):
                os.remove(p)


# ------------------------------------------------------------------------------------------------ A4a: place bounds

PLACE_RULES = {"--shards": "E_USAGE --shards must be 1 or more; fix: mm help",
               "--agents": "E_USAGE --agents must be 0 or more; fix: mm help",
               "--kind": "E_USAGE --kind must not be empty; fix: mm help"}


class PlaceBounds(Args):
    def busy_pool_machine(self):
        """RED: a pool kind goes to the pool, so a valid request reads the guard."""
        self.status("RED", ["free 30% < 35%"], free=30)
        mmcore.write_atomic(os.path.join(self.data, "state", "github.json"),
                            json.dumps({"time": time.time(), "billing": {"minutes": 1000}}))

    def test_s1_11_place_out_of_bounds(self):
        """Fails on the base commit: each request is placed (and the guard is read for go-test)."""
        self.busy_pool_machine()
        for args in (["--shards", "0"], ["--shards", "-1"], ["--agents", "-1"], ["--kind", ""],
                     ["--kind", "go-test", "--shards", "0"], ["--kind", "go-test", "--shards", "-1"],
                     ["--kind", "go-test", "--agents", "-1"]):
            line = self.assert_usage("place", *args)
            self.assertEqual(line, PLACE_RULES[args[-2]], args)

    def test_s1_12_place_boundaries_unchanged(self):
        """Passes on the base commit."""
        cases = [(["--shards", "1"], 0, "MACHINE"), (["--agents", "0"], 0, "MACHINE"), (["--agents", "1"], 0, "GO")]
        for args, want_rc, want in cases:
            rc, out, err = self.mm_run("place", *args)
            self.assertEqual((rc, out.split()[0], err), (want_rc, "place=" + want, ""), args)
        self.busy_pool_machine()
        cases = [(["--kind", "go-test", "--shards", "1"], 10, "POOL"), (["--agents", "0"], 20, "WAIT"),
                 (["--agents", "1"], 20, "WAIT"), (["--kind", "go-test", "--agents", "0"], 10, "POOL")]
        for args, want_rc, want in cases:
            rc, out, err = self.mm_run("place", *args)
            self.assertEqual((rc, out.split()[0], err), (want_rc, "place=" + want, ""), args)
        self.assertTrue(self.calls().get("guard"), "the pool requests read the guard")

    def test_s1_12_existing_place_fixtures_unchanged(self):
        """Passes on the base commit: the existing place fixtures (tests/test_place.py) run in the `place` group, not
        inside this test's process; this test checks only that the group runs them."""
        import run_tests
        self.assertIn("test_place", run_tests.GROUPS["place"])

    def test_s1_18_place_bounds_before_profile_and_data(self):
        """Fails on the base commit: E_PROFILE (the profile is read first)."""
        gone = os.path.join(self.root, "no-data")
        for args in (["--shards", "0"], ["--agents", "-1"], ["--kind", ""]):
            before = tree(self.root)
            rc, out, err = self.mm_run("place", *args, "--data", gone, data=False,
                                    env={"MM_PROFILE": os.path.join(self.profiles, "missing.toml")})
            self.assertEqual((rc, out, err), (2, PLACE_RULES[args[0]] + "\n", ""), args)
            self.assertFalse(os.path.exists(gone), "the data folder is still absent")
            self.assert_unchanged(before, args)


# ------------------------------------------------------------------------------------------------ A4b: one clean line

# Round 4 (contract section 10, R4-1): a quoted value with a secret name that does not close inside the 5 shown words.
# Each piece is a marker that occurs nowhere else in the line.
PIECES = ["zqaa1", "zqbb2", "zqcc3", "zqdd4", "zqee5", "zqff6", "zqgg7"]


def open_values():
    """S1-34: [argv] for `on` and 7 words, the value opening in the first and closing in the last (not shown): double
    and single quotes; the names PASSWORD, TOKEN, API_KEY, and `--password=`, which the named-value rule takes quoted."""
    return [["on", name + quote + PIECES[0]] + PIECES[1:-1] + [PIECES[-1] + quote]
            for name in ("PASSWORD=", "TOKEN=", "API_KEY=", "--password=") for quote in ('"', "'")]


# S1-35: a quote that never closes (3 words); S1-36: a value that closes inside the shown words, then a plain word
NEVER_CLOSED = [["on", 'TOKEN="zqaa1', "zqbb2", "zqcc3"], ["on", "TOKEN='zqaa1", "zqbb2", "zqcc3"]]
CLOSED_VALUE = ["on", 'PASSWORD="zqaa1', 'zqbb2"', "visible-word"]

# Round 5 (contract section 11, R5-3): a quoted value of one of the 7 secret flags. The words go to mm as separate
# words, the quote characters inside them; each word of a value is its own marker (PIECES).
SECRET_FLAGS = ("--token", "--password", "--passphrase", "--secret", "--api-key", "--key", "--auth")
VISIBLE = "visible-word"
# VISIBLE as it is: bare, bounded by a space or the line's punctuation (a quote is no bound)
BARE_VISIBLE = re.compile(r"(?<![^\s,;:.()\[\]])" + VISIBLE + r"(?![^\s,;:.()\[\]])")
# Two rows of S1-39 as the contract writes them (flag_cases must build the same words)
S1_39_ROWS = [["on", '--key="zqaa1', 'zqbb2"', "visible-word"], ["on", "--key", '"zqaa1', 'zqbb2"', "visible-word"]]


def flag_words(name, quote, pieces, joined):
    """A quoted value of flag name, each piece its own word, the quotes inside the first and the last word:
    `--NAME="p1`, ..., `pN"` (joined) or `--NAME`, `"p1`, ..., `pN"`."""
    words = [quote + pieces[0]] + list(pieces[1:])
    words[-1] += quote
    return [name + "=" + words[0]] + words[1:] if joined else [name] + words


def flag_cases():
    """R5-3: {case ID: [argv]} for S1-39 to S1-43, with double and with single quotes."""
    quotes, spellings = ('"', "'"), (True, False)
    return {
        "S1-39": [["on"] + flag_words(n, q, PIECES[:2], j) + [VISIBLE]
                  for n in SECRET_FLAGS for q in quotes for j in spellings],
        "S1-40": [["on"] + flag_words(n, q, PIECES[:3], True) + [VISIBLE, "x5", "x6"]
                  for n in ("--key", "--api-key", "--password") for q in quotes],
        "S1-41": [["on"] + flag_words(n, q, PIECES[:6], False) for n in ("--key", "--token") for q in quotes],
        "S1-42": [a for n in ("--key", "--password") for a in (["on", n, PIECES[0], VISIBLE],
                                                               ["on", n + "=" + PIECES[0], VISIBLE])],
        "S1-43": [["on"] + flag_words("--label", q, ["plain1", "plain2"], True) + [VISIBLE] for q in quotes],
    }


def cut_value_cases(short=False):
    """S1-45: the same three openings with both quote kinds, with the filler as one value piece."""
    lengths = (20,) if short else (590, 598, 600, 601, 700, 2000)
    for length in lengths:
        fill = "y" * length
        for quote in ('"', "'"):
            for opening in (["PASSWORD=" + quote + fill], ["--key=" + quote + fill], ["--key", quote + fill]):
                yield ["on"] + opening + [PIECES[1] + quote, VISIBLE], (fill, PIECES[1])
    if not short:
        for length in (590, 700):
            yield ["on", "y" * length + ' PASSWORD="zqaa1', 'zqbb2"', VISIBLE], PIECES[:2]


def round6_cases():
    password, password_end = 'PASSWORD="zqaa1', 'zqbb2"'
    token, token_end = "TOKEN='zqaa1", "zqbb2'"
    long_password = 'PASSWORD="' + "y" * 700
    return {
        "S1-45": [["explain", "some-id", "y" * n + " " + password, password_end,
                   "third-word", "fourth-word", "fifth-word", "sixth-word", "seventh-word"] for n in (600, 601)],
        "S1-46": [args for verb in ("explain", "ack", "snapshot")
                  for args in ([verb, password, password_end], [verb, token, token_end, "x"])],
        "S1-47": [["off", "--reason", password, password_end], ["wait", "--min-level", password, password_end],
                  ["slots", "pin", "4", "--minutes", password, password_end], ["place", "--kind", password, password_end]],
        "S1-48": [["--data", password, password_end], ["--profile", token, token_end, "status"],
                  ["status", "--data", '--key="zqaa1', password_end]],
        "S1-49": [["explain", "some-id", "extra-word"], ["off", "--reason", "plain-reason", "extra-word"],
                  ["--data", "some-folder", "extra-verb"]],
        "S1-51": [["explain", long_password, password_end, VISIBLE], ["--data", long_password, password_end]],
        "S1-52": [["explain", "some-id", "zqrep", 'TOKEN="zqaa1', "zqrep", password_end],
                  ["explain", 'TOKEN="zqaa1', "zqrep", password_end, "zqrep"]],
        "S1-53": [["--data", start, "slots", "pin", "4", "--minutes", end]
                  for start, end in ((password, password_end), (token, token_end))],
        "S1-55": [["explain", "some-id", "y" * 700, "z" * 700, "third-word", "fourth-word", "fifth-word",
                   "sixth-word", "seventh-word"]],
    }


GUARDED_MAIN = r'''
import json, os, runpy, sys
root, unread = json.loads(sys.argv[1])
sys.argv = sys.argv[2:]

def reject(event, path):
    print("unexpected filesystem access (%s): %s" % (event, path), file=sys.stderr)
    raise AssertionError(event)

def ignore_path(path):
    return path is None or isinstance(path, int)

def check_read(event, path):
    if not ignore_path(path):
        absolute = os.path.abspath(os.fsdecode(path))
        if any(absolute == p or absolute.startswith(p + os.sep) for p in unread):
            reject(event, absolute)

def check_write(event, path):
    if root is not None and not ignore_path(path):
        absolute = os.path.realpath(os.fsdecode(path))
        if absolute != root and not absolute.startswith(root + os.sep):
            reject(event, absolute)

def audit(event, args):
    if event == "open":
        path, _, flags = args
        check_read(event, path)
        if flags & (os.O_WRONLY | os.O_RDWR | os.O_CREAT | os.O_TRUNC | os.O_APPEND):
            check_write(event, path)
    elif event in ("os.listdir", "os.scandir"):
        check_read(event, args[0])
    elif event in ("os.mkdir", "os.remove", "os.rmdir", "os.chmod", "os.chown", "os.utime", "os.truncate"):
        check_read(event, args[0])
        check_write(event, args[0])
    elif event in ("os.rename", "os.link", "os.symlink"):
        for path in args[:2]:
            check_read(event, path)
            check_write(event, path)
    elif root is not None and event in ("subprocess.Popen", "os.system", "os.exec", "os.posix_spawn"):
        reject(event, args[0])

def checked_stat(stat):
    def check(path, *args, **kw):
        check_read(stat.__name__, path)
        return stat(path, *args, **kw)
    return check

os.stat, os.lstat = checked_stat(os.stat), checked_stat(os.lstat)
sys.addaudithook(audit)
runpy.run_path(sys.argv[0], run_name="__main__")
'''


class CleanLines(Args):
    def secrets(self):
        return synthetic_secrets()

    def test_s1_13_secret_and_line_break_in_an_unknown_word(self):
        """Fails on the base commit: on, stop and status act; place prints the word unmasked over two lines."""
        secrets, planted = self.secrets()
        for verb in ("place", "on", "stop", "status"):
            for secret in secrets:
                line = self.assert_usage(verb, "word\n" + secret)
                self.assertTrue(line.endswith("; fix: mm help"), line)
                for part in planted:
                    self.assertNotIn(part, line, (verb, secret))

    def test_s1_17_secret_split_across_two_words(self):
        """Fails on the base commit: as S1-13; place shows the token, which only the joined words show as a secret."""
        for verb in ("place", "on", "stop", "status"):
            for words, parts in ((["Bearer", "planted.token.value.123456"], ["planted", "token.value", "123456"]),
                                 (["--password", "hunter2-planted"], ["hunter2", "planted"])):
                line = self.assert_usage(verb, *words)
                for part in parts:
                    self.assertNotIn(part, line, (verb, words))

    def test_s1_14_many_words_and_a_long_word(self):
        """Fails on the base commit: all seven words, and the 500 characters, are shown."""
        line = self.assert_usage("place", "a", "b", "c", "d", "e", "f", "g")
        shown = re.findall(r"(?<![\w-])[a-g](?![\w-])", what(line))
        self.assertEqual(shown, ["a", "b", "c", "d", "e"], line)
        self.assertIn("and 2 more", line)
        long_word = "y" * 500
        for args in (["place", long_word], ["place", "--shards", long_word], [long_word]):
            line = self.assert_usage(*args)
            words = self.assert_short_words(line, args[:-1])
            self.assert_cut_word(words, args[:-1])
            self.assertTrue(any("y" * 20 in w for w in words), (args[:-1], line[:120]))

    def test_s1_19_split_secret_after_a_line_break(self):
        """Fails on the base commit: on, stop and status act and ignore the words. R2-1: the line feed is a space for
        the masking, so the rule that needs both words sees them."""
        for args, parts in split_after_line_break():
            line = self.assert_usage(*args)
            for part in parts:
                self.assertNotIn(part, line, args[:2])

    def test_s1_20_settings_show_unknown_word_is_one_clean_line(self):
        """Fails on the base commit: the 500-character word is shown whole. R2-2."""
        secrets, planted = self.secrets()
        line = self.assert_usage("settings", "show", "y" * 500)
        self.assert_cut_word(self.assert_short_words(line, "settings show"), "settings show")
        for secret in secrets:
            line = self.assert_usage("settings", "show", secret)
            self.assert_short_words(line, secret[:8])
            for part in planted:
                self.assertNotIn(part, line, secret[:8])

    def test_r2_2_settings_show_short_word_as_before(self):
        """Passes on the base commit: a short plain word prints as before."""
        line = self.assert_usage("settings", "show", "nope")
        self.assertEqual(line, "E_USAGE no setting or section nope; fix: mm settings show, or mm settings show SECTION")

    def test_s1_21_every_shown_word_at_most_80_characters(self):
        """Fails on the base commit: on acts, and place shows each word whole. Each word that the line shows (quotes and
        `...` included) has at most 80 characters, also when quoting or escapes make it longer than its letters."""
        for word, quoted in (("y" * 500, False), (("long word " * 50).strip(), True), ("é" * 500, True)):
            for args in (["on", word], ["place", word]):
                label = (args[0], word[:10])
                line = self.assert_usage(*args)
                if args[0] == "on":
                    self.assertTrue(NEW_REFUSAL.match(line), (label, line[:120]))
                self.assert_cut_word(self.assert_short_words(line, label), label, quoted)

    def test_s1_22_seven_unknown_words_in_the_does_not_take_form(self):
        """Fails on the base commit: on ignores the words and acts."""
        line = self.assert_usage("on", "a", "b", "c", "d", "e", "f", "g")
        m = NEW_REFUSAL.match(line)
        self.assertTrue(m, line)
        self.assertEqual(re.findall(r"(?<![\w-])[a-g](?![\w-])", m.group(2)), ["a", "b", "c", "d", "e"], line)
        self.assertTrue(m.group(2).endswith(" and 2 more"), line)

    def test_s1_23_and_n_more_counted_from_the_input(self):
        """Fails on the base commit: on ignores the words and acts. R2-3: a mask that takes words in does not lower
        the count."""
        key = "-----BEGIN RSA PRIVATE" + " KEY-----\nabc"  # in two pieces: no source line holds the key shape
        line = self.assert_usage("on", key, "x", "y")
        self.assertTrue(NEW_REFUSAL.match(line), line)
        self.assertNotRegex(line, r"\band \d+ more\b", "3 input words: nothing more to show")
        extra = ["fourth-word", "fifth-word", "sixth-word", "seventh-word", "eighth-word"]
        long_line = self.assert_usage("on", key, "x", "y", *extra)
        self.assertTrue(NEW_REFUSAL.match(long_line), long_line)
        self.assertIn(" and 3 more;", long_line, "8 input words")
        for part in ("BEGIN", "-----", "abc", "sixth-word", "seventh-word", "eighth-word"):
            self.assertNotIn(part, line)
            self.assertNotIn(part, long_line)

    def test_e1_unknown_verb_and_bad_value_one_clean_line(self):
        """Fails on the base commit: an unknown verb and a bad option value are shown unmasked (as repr)."""
        secrets, planted = self.secrets()
        for secret in secrets:
            for args in (["word\n" + secret], ["place", "--shards", "1\n" + secret], ["place", "--agents", "x\r\n" + secret]):
                line = self.assert_usage(*args)
                for part in planted:
                    self.assertNotIn(part, line, args)

    def assert_no_piece(self, line, args):
        for piece in PIECES:
            self.assertNotIn(piece, line, (args, line))

    def test_s1_34_open_value_past_the_shown_words(self):
        """Fails on the base commit: on ignores the words and acts. R4-1: every shown word of the open value is masked;
        `and 2 more` is counted from the 7 input words. assert_usage requires exit 2, one E_USAGE line, an empty
        standard error."""
        for args in open_values():
            line = self.assert_usage(*args)
            self.assert_no_piece(line, args)
            self.assertIn(" and 2 more", line, args)

    def test_s1_35_value_that_never_closes(self):
        """Fails on the base commit: on ignores the words and acts. R4-1: no piece of the open value shows."""
        for args in NEVER_CLOSED:
            self.assert_no_piece(self.assert_usage(*args), args)

    def test_s1_36_value_that_closes_inside_the_shown_words(self):
        """Fails on the base commit: on ignores the words and acts. R4-1: the closed value is masked as today, and the
        word after it shows as it is."""
        line = self.assert_usage(*CLOSED_VALUE)
        self.assert_no_piece(line, CLOSED_VALUE)
        self.assertIn("***", what(line), line)
        self.assertRegex(what(line), r"(?:^| )visible-word(?: |$)", line)

    def test_s1_37_main_prints_what_check_argv_returns_for_open_values(self):
        """Fails on the base commit: bin/mm has no check_argv. The S1-27 form for the lists of S1-34 to S1-36."""
        argvs = [["--data", self.data] + a for a in open_values() + NEVER_CLOSED + [CLOSED_VALUE]]
        got = self.check_argv(argvs)
        for a in argvs:
            self.assertIsNotNone(got[tuple(a)], a[2:])
            rc, out, err = self.mm_run(*a, data=False)
            self.assertEqual((rc, out, err), (2, got[tuple(a)] + "\n", ""), a[2:])

    def assert_flag_line(self, args, hidden, stars=True, **kw):
        """R5-3: no word of hidden in standard output or in standard error (each searched for); exit 2, one E_USAGE
        line, nothing on standard error, no change, no call; `***` in the line (stars; how the mask shows is free).
        Returns the line."""
        before = tree(self.root)
        rc, out, err = self.mm_run(*args, **kw)
        for piece in hidden:
            self.assertNotIn(piece, out, (args, "standard output", out))
            self.assertNotIn(piece, err, (args, "standard error", err))
        self.assertEqual(rc, 2, (args, out, err))
        self.assert_one_line(out, args)
        self.assertTrue(out.startswith("E_USAGE "), (args, out))
        self.assertEqual(err, "", args)
        self.assert_unchanged(before, args)
        if stars:
            self.assertIn("***", out, (args, out))
        return out[:-1]

    def test_s1_39_quoted_flag_value_closing_in_a_shown_word(self):
        """Fails on the base commit: on ignores the words and acts. R5-3: the 7 secret flags, `--NAME="zqaa1 zqbb2"`
        and `--NAME "zqaa1 zqbb2"`, double and single quotes: the value is masked through its closing quote, and the
        next word shows as it is."""
        cases = flag_cases()["S1-39"]
        self.assertEqual(len(cases), 28)
        for row in S1_39_ROWS:
            self.assertIn(row, cases)
        for args in cases:
            line = self.assert_flag_line(args, PIECES[:2])
            self.assertRegex(line, BARE_VISIBLE, args)

    def test_s1_40_three_word_flag_value_then_more_words(self):
        """Fails on the base commit: on ignores the words and acts. R5-3 with the 5-word limit: `and 1 more` counted
        from the 6 input words."""
        for args in flag_cases()["S1-40"]:
            line = self.assert_flag_line(args, PIECES[:3])
            self.assertRegex(line, BARE_VISIBLE, args)
            self.assertIn(" and 1 more", line, args)

    def test_s1_41_flag_value_closing_past_the_shown_words(self):
        """Fails on the base commit: on ignores the words and acts. R5-3, R4-1: the close is not shown, so every shown
        word from the value's start shows masked; `and 2 more` counted from the 7 input words."""
        for args in flag_cases()["S1-41"]:
            line = self.assert_flag_line(args, PIECES[:6])
            self.assertIn(" and 2 more", line, args)

    def test_s1_42_unquoted_flag_value_masked_as_before(self):
        """Must stay (round 4 code); fails on the base commit: on ignores the words and acts. A value with no quote is
        masked as today; the next word shows as it is."""
        for args in flag_cases()["S1-42"]:
            line = self.assert_flag_line(args, PIECES[:1], stars=False)
            self.assertRegex(line, BARE_VISIBLE, args)

    def test_s1_43_other_flag_shown_as_before(self):
        """Must stay (round 4 code); fails on the base commit: on ignores the words and acts. A flag that is not one of
        the 7 names is shown as today."""
        for args in flag_cases()["S1-43"]:
            line = self.assert_flag_line(args, (), stars=False)
            for word in ("plain1", "plain2"):
                self.assertIn(word, line, args)
            self.assertRegex(line, BARE_VISIBLE, args)

    def test_s1_44_main_prints_what_check_argv_returns_for_flag_values(self):
        """Fails on the base commit: bin/mm has no check_argv. The S1-27 form for the lists of S1-39 to S1-43."""
        argvs = [["--data", self.data] + a for case in flag_cases().values() for a in case]
        got = self.check_argv(argvs)
        for a in argvs:
            self.assertIsNotNone(got[tuple(a)], a[2:])
            rc, out, err = self.mm_run(*a, data=False)
            self.assertEqual((rc, out, err), (2, got[tuple(a)] + "\n", ""), a[2:])

    def round6_argv(self, args):
        # Keep the global-option rows as written. In the --profile row MM_DATA already points into the fixture.
        return args if "--data" in args or "--profile" in args else ["--data", self.data] + args

    def guarded_main(self, args, *, no_read=False, writes_inside=False):
        """Watch named global paths and filesystem writes during main, in its own process."""
        unread = []
        cwd = os.path.realpath(self.cwd)
        if no_read and "--data" in args:
            unread.append(os.path.join(cwd, args[args.index("--data") + 1]))
        if no_read and "--profile" in args:
            name = args[args.index("--profile") + 1]
            unread.extend((os.path.join(cwd, name), os.path.join(mmtest.CODE, "profiles", name + ".toml")))
        root = os.path.realpath(self.root) if writes_inside else None
        return [sys.executable, "-I", "-B", "-c", GUARDED_MAIN, json.dumps((root, unread)), MM[-1]]

    def selected_words(self, line, *, more=None):
        text = what(line)
        if not text.startswith("unknown verb "):
            refusal = NEW_REFUSAL.fullmatch(line)
            self.assertIsNotNone(refusal, line)
            text = refusal.group(2)
        else:
            text = text.removeprefix("unknown verb ")
        if more is not None:
            suffix = " and %d more" % more
            self.assertTrue(text.endswith(suffix), line)
            text = text.removesuffix(suffix)
        words = shown_words(text)
        self.assertIsNotNone(words, line)
        self.assertLessEqual(len(words), 5, line)
        for word in words:
            self.assertLessEqual(len(word), 80, line)
        return words

    def test_s1_45_cut_word_keeps_later_value_hidden(self):
        """Fails on the base commit: on ignores the words and acts."""
        for args, hidden in cut_value_cases():
            with self.subTest(args=args):
                line = self.assert_flag_line(self.round6_argv(args), hidden, stars=False, data=False)
                self.selected_words(line)

    def test_s1_45_short_value_keeps_the_next_word(self):
        """Must stay after rounds 4 and 5. Fails on the base commit because on acts."""
        for args, hidden in cut_value_cases(short=True):
            with self.subTest(args=args):
                line = self.assert_flag_line(self.round6_argv(args), hidden, stars=False, data=False)
                self.assertIn(VISIBLE, self.selected_words(line), line)

    def test_s1_45_cut_at_space_keeps_the_complete_token(self):
        """At the cut, a complete token can still be shortened for display. An unfinished token uses the cut mark."""
        for at_space, args in zip((True, False), round6_cases()["S1-45"]):
            with self.subTest(at_space=at_space):
                line = self.assert_flag_line(self.round6_argv(args), PIECES[:2], data=False)
                words = self.selected_words(line, more=2)
                self.assertEqual(len(words), 5, line)
                first = words[0].replace('"', "")
                if at_space:
                    self.assertRegex(first, r"^y+\.\.\.$", line)
                else:
                    self.assertEqual(first, "[...cut]", line)
                self.assertEqual(words[1].strip('"'), "***", line)

    def test_s1_46_secret_opens_in_an_accepted_positional_word(self):
        for args in round6_cases()["S1-46"]:
            with self.subTest(args=args):
                line = self.assert_flag_line(self.round6_argv(args), PIECES[:2], data=False)
                self.assertEqual(len(self.selected_words(line)), len(args) - 2, line)

    def test_s1_47_secret_opens_in_an_accepted_option_value(self):
        for args in round6_cases()["S1-47"]:
            with self.subTest(args=args):
                self.assert_flag_line(self.round6_argv(args), PIECES[:2], data=False)

    def test_s1_48_secret_opens_in_a_global_option_value(self):
        for args in round6_cases()["S1-48"]:
            with self.subTest(args=args):
                self.assert_flag_line(args, PIECES[:2], stars=False, data=False,
                                      cmd=self.guarded_main(args, no_read=True))

    def test_s1_49_ordinary_accepted_word_leaves_the_extra_word_visible(self):
        """Must stay from the earlier rounds. On the base, explain and off ignore the extra word."""
        for args in round6_cases()["S1-49"]:
            with self.subTest(args=args):
                line = self.assert_flag_line(self.round6_argv(args), (), stars=False, data=False)
                self.assertIn(args[-1], self.selected_words(line), line)

    def test_s1_50_main_prints_what_check_argv_returns_for_round6_refusals(self):
        argvs = [self.round6_argv(a) for short in (False, True) for a, _ in cut_value_cases(short)]
        argvs += [self.round6_argv(a) for case, rows in round6_cases().items() if case != "S1-55" for a in rows]
        got = self.check_argv(argvs)  # Also checks that each argv list was left unchanged.
        for args in argvs:
            line = got[tuple(args)]
            if line is not None:
                with self.subTest(args=args):
                    rc, out, err = self.mm_run(*args, data=False)
                    self.assertEqual((rc, out, err), (2, line + "\n", ""))

    def test_s1_51_cut_in_an_accepted_word_masks_the_value_fragment(self):
        for args in round6_cases()["S1-51"]:
            with self.subTest(args=args):
                argv = self.round6_argv(args)
                line = self.assert_flag_line(argv, ("y" * 700, PIECES[1]), data=False,
                                             cmd=self.guarded_main(args, no_read=True))
                words = self.selected_words(line)
                self.assertTrue(words, line)
                self.assertEqual(words[0].strip('"'), "***", line)

    def test_s1_52_equal_words_are_masked_at_their_own_positions(self):
        a, b = round6_cases()["S1-52"]
        with self.subTest(row="a"):
            line = self.assert_flag_line(self.round6_argv(a), PIECES[:2], data=False)
            words = self.selected_words(line)
            self.assertEqual(len(words), 4, line)
            self.assertEqual(words[0], "zqrep", line)
            self.assertEqual(words[2].strip('"'), "***", line)
            self.assertEqual(line.count("zqrep"), 1, line)
        with self.subTest(row="b"):
            line = self.assert_flag_line(self.round6_argv(b), PIECES[:2], data=False)
            words = self.selected_words(line)
            self.assertEqual(len(words), 3, line)
            self.assertEqual(words[0].strip('"'), "***", line)
            self.assertNotIn("zqrep", words[1], line)

    def test_s1_53_bad_typed_value_is_masked_from_original_argv(self):
        for args in round6_cases()["S1-53"]:
            with self.subTest(args=args):
                line = self.assert_flag_line(args, PIECES[:2], data=False, cmd=self.guarded_main(args, no_read=True))
                self.assertRegex(what(line), r"^--minutes .*\*\*\*", line)

    def test_s1_54_handler_usage_masks_the_unknown_setting_key(self):
        data = 'PASSWORD="zqaa1'
        os.mkdir(os.path.join(self.cwd, data))
        args = ["--data", data, "settings", "show", PIECES[1] + '"']
        line = self.assert_flag_line(args, PIECES[:2], data=False, cmd=self.guarded_main(args, writes_inside=True))
        self.assertRegex(what(line), r"^no setting or section .*\*\*\*", line)

    def test_s1_55_display_limits_count_only_selected_words(self):
        args, = round6_cases()["S1-55"]
        line = self.assert_flag_line(self.round6_argv(args), (), stars=False, data=False)
        self.assertEqual(len(self.selected_words(line, more=2)), 5, line)
        for word in (args[1], *args[-2:]):
            self.assertNotIn(word, line)


# ------------------------------------------------------------------------------------------------ S1-08: valid forms

def lines_of(out):
    return out.rstrip("\n").split("\n") if out else []


class ValidForms(Args):
    """Every form in HELP that runs without a live machine: the output and exit code of the base commit. Values that
    change from run to run (times, paths of this test) are matched by pattern."""

    def form(self, args, rc, want, **kw):
        got_rc, out, err = self.mm_run(*args, **kw)
        self.assertEqual((got_rc, err), (rc, ""), (args, out, err))
        got = lines_of(out)
        if callable(want):
            want(got)
            return got
        self.assertEqual(len(got), len(want), (args, got))
        for line, w in zip(got, want):
            if isinstance(w, re.Pattern):
                self.assertRegex(line, w, args)
            else:
                self.assertEqual(line, w, args)
        return got

    def test_s1_08_agent_verbs(self):
        """Passes on the base commit."""
        self.form(["status"], 0, ["state=GREEN mode=observe slots=5 would=5 busy=0 waiting=0 machine=test-machine",
                                  "free_pct=80 swap_mb=0 comp_mb=100 pressure=1 load5=1.5 sys_pct=5 disk_gb=107.2",
                                  "action=1 attention=1 info=0 top=DISK_LOW,MEM_AMBER"])
        self.form(["status", "--json"], 0, lambda got: self.assertEqual(json.loads(got[0])["state"], "GREEN"))
        self.form(["alerts"], 0, ["ACTION DISK_LOW disk 35 GB free < 40 GB | do: mm cleanup",
                                  "ATTENTION MEM_AMBER memory AMBER: free 45% < 50% | do: mm status"])
        self.form(["explain", "DISK_LOW"], 0, [re.compile(r'^id=DISK_LOW level=ACTION since="[^"]+" count=1 acked=no$'),
                                               'text="disk 35 GB free < 40 GB"', 'command="mm cleanup"'])
        self.form(["explain", "NOPE"], 1, ["alert=none id=NOPE"])
        self.form(["place", "--kind", "go-test", "--shards", "2", "--agents", "0"], 0,
                  lambda got: self.assertEqual(got[0], "place=MACHINE candidate=test-machine"))
        self.form(["place", "--wide"], 0, lambda got: self.assertEqual(got[0], "place=MACHINE candidate=test-machine"))
        self.form(["wait", "--min-level", "attention"], 0, ["ACTION DISK_LOW disk 35 GB free < 40 GB | do: mm cleanup",
                                                            "ATTENTION MEM_AMBER memory AMBER: free 45% < 50% | do: mm status"])
        for i, args in enumerate((["wait"], ["wait", "--min-level", "action"])):
            self.alert("NEW%d" % i, "ACTION", "new %d" % i)  # an unseen alert: the waiter returns at once
            self.form(args, 0, ["ACTION NEW%d new %d" % (i, i)])
        self.form(["resources"], 0, lambda got: self.assertTrue(got[0].startswith("resource=machine id=test-machine "),
                                                                got))
        self.form(["collect"], 0, ["collected=0 unavailable=0"])
        self.form(["metrics"], 0, lambda got: self.assertTrue(any(l.startswith("# HELP ") for l in got), got[:3]))
        self.form(["settings", "show", "slots.floor"], 0, ["slots.floor=3 default=2 differs=yes"])
        self.form(["settings", "show", "slots"], 0, lambda got: self.assertTrue(
            len(got) > 3 and all(l.startswith("slots.") for l in got), got))
        self.form(["settings", "show"], 0, lambda got: self.assertGreater(len(got), 50))
        self.form(["tailscale", "--peer", "peer.example.ts.net", "--user", "agent", "--port", "19877", "--dry-run"], 0,
                  [re.compile(r"^tunnel=planned status_url=\S+$"), re.compile(r"^argv=")])
        self.form(["notify", "send", "--key-file", os.path.join(self.root, "agent.key"), "--level", "quiet",
                   "--title", "T", "--text", "x", "--tag", "ci"], 2,
                  ["E_NOTIFY_OFF phone notifications are off in this profile; fix: ask the owner; [notify] enabled = true "
                   "(NOTIFY.md)"])
        self.form(["ack", "DISK_LOW"], 0, ["acked=yes id=DISK_LOW"])

    def test_s1_08_owner_verbs(self):
        """Passes on the base commit."""
        self.form(["off", "--reason", "maintenance"], 0, [re.compile(r"^actions=off since=\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d$")])
        self.form(["off"], 0, [re.compile(r"^actions=off since=\S+$")])
        self.form(["on"], 0, ["actions=on"])
        self.form(["slots", "pin", "4", "--minutes", "60", "--reason", "hold"], 0, [re.compile(r"^pin=4 until=\S+$")])
        self.form(["slots", "unpin"], 0, ["pin=none"])
        self.form(["cleanup"], 1, ["cleanup=none reason=no_list_yet"])
        self.form(["event", "timing-failure", "--note", "slow test"], 0, ["event=timing-failure recorded=yes"])
        self.form(["event", "timing-failure"], 0, ["event=timing-failure recorded=yes"])
        self.form(["watch", "123456", "--note", "x"], 0, ["watch=123456"])
        self.form(["watch", "123457"], 0, ["watch=123457"])
        self.form(["snapshot", "NOPE"], 1, ["alert=none id=NOPE"])
        self.form(["drill", "memory"], 2, ["E_DRILL memory guard not alive; fix: start the memory guard first"])
        self.form(["notify", "grants"], 1, ["grants=none"])
        self.form(["notify", "status"], 0, ["notify=off service=none host=none secret=none cursor=none queued=0 "
                                            "last_delivery=none grants=0"])
        self.form(["notify", "revoke", "agent1"], 1, ["revoked=no grant=agent1 reason=not_found"])

    def test_s1_08_setup_verbs(self):
        """Passes on the base commit (install, stop, start, restart and rollback against the fake service manager)."""
        d = os.path.join(self.root, "lab-profiles")
        self.form(["init", "--profile", "lab1", "--dir", d], 0,
                  ["profile=%s data=%s" % (os.path.join(d, "lab1.toml"), self.data),
                   'next="edit the profile, then mm check --profile %s, then mm install --profile %s"'
                   % ((os.path.join(d, "lab1.toml"),) * 2)])
        check = [sys.executable, "-I", os.path.join(mmtest.FIX, "check-command.py")]
        self.form(["check"], 0, lambda got: self.assertEqual(mmtest.without_platform(got), ["check=ok"]), cmd=check)
        self.form(["check", "--online"], 1, lambda got: self.assertTrue(
            mmtest.without_platform(got) and all(l.startswith("E_") for l in mmtest.without_platform(got)), got),
            cmd=check)
        self.form(["recover-paused"], 0, ['resumed=""'])
        unit = "units=3" if not mmtest.mmplat.DARWIN else "plists=2"
        self.form(["install"], 0, lambda got: self.assertRegex(got[0], r"^installed=yes data=\S+ hooks=\S+ python=\S+ %s$"
                                                               % unit))
        sup, wd = "com.example.machine-manager-test", "com.example.machine-manager-test-watchdog"
        self.form(["stop", "--reason", "test"], 0, ["%s=rc0 %s=rc0" % (wd, sup)])
        self.form(["stop"], 0, ["%s=rc0 %s=rc0" % (wd, sup)])
        self.form(["start"], 0, ["%s=rc0 %s=rc0" % (sup, wd)])
        self.form(["restart"], 2, [re.compile(r"^E_RESTART no fresh heartbeat in 5 s; fix: ")])
        self.form(["restart", "--clear-safe"], 2, [re.compile(r"^E_RESTART no fresh heartbeat in 5 s; fix: ")])
        self.form(["watchdog"], 1, [re.compile(r"^problems=[1-9]\d*( problem=\S.*)?$")])
        self.form(["rollback"], 0, lambda got: self.assertEqual(got[-1], "restart_by_hand=restart the old guard by hand"))


# ------------------------------------------------------------------------------------------------ S1-09: U5 self-check

CHECK = r'''
import importlib.machinery, importlib.util, json, os, sys
loader = importlib.machinery.SourceFileLoader("mm_cli", sys.argv[1])
mod = importlib.util.module_from_spec(importlib.util.spec_from_loader("mm_cli", loader))
loader.exec_module(mod)
argvs = json.load(sys.stdin)
env = dict(os.environ)
out, changed = [], []
for a in argvs:
    before = list(a)
    out.append(mod.check_argv(a))  # the list itself, as main passes it
    if a != before:
        changed.append([before, a])
print(json.dumps({"results": out, "env_same": dict(os.environ) == env, "changed": changed}))
'''

# Fixture values for the placeholders of HELP, fix: texts and commands
PLACEHOLDERS = {"ID": "DISK_LOW", "KEY": "slots.floor", "SECTION": "slots", "NAME": "agent1", "<name>": "lab1",
                "<file>": "lab1.toml", "<run-id>": "123456", "<id>": "ci:example/project", "%d": "4", "%s": "x",
                "FILE": "fixture.toml", "DIR": "fixture-dir", "PATH": "/fixture/path", "SEC": "1", "N": "4", "M": "60",
                "K": "go-test", "TEXT": "why", "RUN_ID": "123456", "EVENT": "PostToolUse", "L": "normal", "T": "title",
                "F": "fixture.key", "PEER": "peer.example.ts.net", "USER": "agent"}

# Every form in HELP, with fixture values: an optional part with and without it, each alternative.
HELP_FORMS = [
    ["status"], ["alerts"], ["explain", "DISK_LOW"], ["ack", "DISK_LOW"],
    ["place", "--kind", "go-test"], ["place", "--kind", "go-test", "--shards", "4", "--wide", "--agents", "2"],
    ["wait"], ["wait", "--min-level", "attention"], ["wait", "--min-level", "action"],
    ["resources"], ["collect"], ["metrics"],
    ["serve"], ["serve", "--bind", "127.0.0.1", "--port", "9877"], ["serve", "--bind", "::1"],
    ["storage"], ["storage", "--include", "/a", "--exclude", "/b"], ["storage", "io"], ["storage", "io", "--interval", "1"],
    ["storage", "record"], ["storage", "record", "--include", "/a", "--exclude", "/b", "--interval", "1"],
    ["tailscale", "--peer", "peer.example.ts.net", "--user", "agent"],
    ["tailscale", "--peer", "peer.example.ts.net", "--user", "agent", "--port", "19877", "--dry-run"],
    ["settings", "show"], ["settings", "show", "slots.floor"], ["settings", "show", "slots"],
    ["notify", "send", "--key-file", "fixture.key", "--level", "quiet", "--title", "T"],
    ["notify", "send", "--key-file", "fixture.key", "--level", "ring", "--title", "T", "--text", "x", "--tag", "ci"],
    ["off"], ["off", "--reason", "why"], ["on"],
    ["slots", "pin", "4", "--minutes", "60"], ["slots", "pin", "4", "--minutes", "60", "--reason", "why"],
    ["slots", "unpin"], ["cleanup"], ["event", "timing-failure"], ["event", "timing-failure", "--note", "why"],
    ["watch", "123456"], ["watch", "123456", "--note", "why"], ["snapshot", "DISK_LOW"], ["drill", "memory"],
    ["notify", "grant", "agent1"], ["notify", "grant", "agent1", "--max-level", "normal", "--per-hour", "5"],
    ["notify", "revoke", "agent1"], ["notify", "grants"], ["notify", "test"], ["notify", "status"], ["notify", "run"],
    ["init", "--profile", "lab1"], ["init", "--profile", "lab1", "--dir", "fixture-dir"], ["check"], ["check", "--online"],
    ["install"], ["install", "--settings", "fixture.toml"],
    ["stop"], ["start"], ["restart"], ["restart", "--clear-safe"], ["rollback"], ["selftest"],
    ["run"], ["run", "--dry-run"], ["watchdog"], ["hook", "--event", "PostToolUse"],
    ["help"], ["-h"], ["--help"],
    ["status", "--json"], ["status", "--profile", "fixture.toml", "--data", "fixture-dir"],
]

# Forms documented outside HELP (U7): README, STORAGE.md, NOTIFY.md, TAILSCALE.md, MONITORING.md
DOC_FORMS = [
    ["storage", "--include", "/mnt/archive", "--exclude", "/mnt/scratch", "--json"],
    ["storage", "--include", "/a", "--include", "/b", "--exclude", "/c", "--exclude", "/d"],
    ["storage", "io", "--interval", "1", "--json"], ["storage", "io", "--json"],
    ["storage", "record", "--include", "/a", "--include", "/b", "--exclude", "/c", "--interval", "1", "--json"],
    ["notify", "send", "--key-file", "fixture.key", "--level", "normal", "--title", "PR 12 needs your decision",
     "--text", "...", "--tag", "ci", "--tag", "ops"],
    ["notify", "grant", "ci-bot", "--max-level", "quiet", "--per-hour", "5"], ["notify", "revoke", "ci-bot"],
    ["notify", "test", "--level", "ring"],
    ["off", "--reason", "maintenance"], ["wait", "--poll", "5"], ["run", "--tick-seconds", "10"],
    ["watch", "123456", "--pool", "secondary", "--note", "go-test"], ["explain", "KEY"],
    ["check", "--profile", "fixture.toml"], ["init", "--profile", "lab1", "--dir", "fixture-dir"],
    ["install", "--profile", "fixture.toml", "--settings", "my-settings.toml"],
    ["tailscale", "--peer", "HOST.TAILNET.ts.net", "--user", "USER", "--port", "19877", "--dry-run", "--json"],
    ["place", "--kind", "go-test", "--shards", "4"], ["metrics", "--profile", "fixture.toml", "--data", "fixture-dir"],
]

# Text in a fix: or command that names mm but is no command line (a segment of prose), with the reason
NOT_COMMANDS = {"mm with python3.11 or newer": "names the program, not a verb",
                "mm notify makes it again": "names the notify feature"}
PROSE = re.compile(r" (again|first|never|undoes|in the foreground)\b.*$")


def mm_argv_of(words, prefix):
    """The mm words of a service or hook argument list: after prefix (python, -I, bin/mm), else None."""
    words = list(words)
    while words and re.fullmatch(r"[A-Z_]+=.*", words[0]):
        words.pop(0)  # VAR=value words before the command
    return words[len(prefix):] if words[:len(prefix)] == prefix else None


def commands_in(text):
    """The mm command lines inside a fix: text or a command: split at `;`, `, then`, `, or`, `(`, `)`; each segment
    from `mm `; trailing prose cut; [optional] parts with and without; placeholders as fixture values."""
    out = []
    for seg in re.split(r";|, then |, or |\(|\)| then ", text):
        i = seg.find("mm ")
        if i < 0 or (i > 0 and seg[i - 1] not in " :"):
            continue
        seg = seg[i:].strip()
        if seg in NOT_COMMANDS:
            continue
        seg = PROSE.sub("", seg)
        variants = [seg]
        while any("[" in v for v in variants):
            variants = [w for v in variants for w in ((re.sub(r"\[([^\]]*)\]", r"\1", v, count=1),
                                                       re.sub(r" ?\[[^\]]*\]", "", v, count=1)) if "[" in v else (v,))]
        for v in variants:
            words = shlex.split(v.replace('"..."', "x"))[1:]  # a quoted "..." is a value; a bare ... leaves words out
            while words and words[-1] == "...":
                words.pop()
            out.append([PLACEHOLDERS.get(w, w) for w in words])
    return out


def literal_texts(node):
    """The literal text of a string expression (a % or + of literals; a format value as its %s)."""
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        return [node.value]
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Mod):
        return literal_texts(node.left)
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add):
        return ["".join(p) for p in zip(literal_texts(node.left), literal_texts(node.right))] or []
    if isinstance(node, ast.IfExp):
        return literal_texts(node.body) + literal_texts(node.orelse)
    if isinstance(node, ast.BoolOp):
        return [t for v in node.values for t in literal_texts(v)]
    return []


def source_fixes_and_commands():
    """(file, text) for each fix (err()/MMError's third argument) and alert command (command=, "command": ...)
    in bin/mm, core/ and adapters/."""
    files = [os.path.join(mmtest.BIN, "mm")] + sorted(glob.glob(os.path.join(mmtest.CODE, "core", "*.py")) +
                                                      glob.glob(os.path.join(mmtest.CODE, "adapters", "*.py")))
    out = set()
    for f in files:
        with open(f) as fh:
            t = ast.parse(fh.read())
        for n in ast.walk(t):
            texts = []
            if isinstance(n, ast.Call):
                name = getattr(n.func, "id", None) or getattr(n.func, "attr", None)
                if name in ("err", "MMError") and len(n.args) >= 3:
                    texts += literal_texts(n.args[2])
                texts += [s for k in n.keywords if k.arg in ("command", "fix") for s in literal_texts(k.value)]
            elif isinstance(n, ast.Dict):
                texts += [s for k, v in zip(n.keys, n.values) if isinstance(k, ast.Constant) and k.value == "command"
                          for s in literal_texts(v)]
            out.update((os.path.relpath(f, mmtest.CODE), s) for s in texts if re.search(r"(^|[ :(])mm [a-z]", s))
    return sorted(out)


class SelfCheck(Args):
    def assert_pass(self, sources):
        """sources: [(where, argv)]; every argv passes the table."""
        sources = [(w, a) for w, a in sources if a is not None]
        self.assertTrue(sources)
        got = self.check_argv([a for _, a in sources])
        refused = [(w, a, got[tuple(a)]) for w, a in sources if got[tuple(a)] is not None]
        self.assertEqual(refused, [], "a command that mm writes or prints is never refused by mm")

    def installed(self, env):
        """Run `mm install` against the fake service manager; the service files and the hooks file it wrote."""
        rc, out, err = self.mm_run("install", env=env)
        self.assertEqual((rc, err), (0, ""), out)
        agents = os.path.join(self.root, "home", "Library", "LaunchAgents")
        units = os.path.join(self.root, "config", "systemd", "user")
        files = sorted(glob.glob(os.path.join(agents, "*.plist")) + glob.glob(os.path.join(units, "*.service")))
        return files, os.path.join(self.data, "claude-settings.json")

    def service_sources(self):
        import mminstall
        prefix = mminstall.mm_argv()
        out = []
        platforms = ([{}] if mmtest.mmplat.DARWIN else []) + [{"MM_PLATFORM": "linux"}]
        for env in platforms:
            files, hooks = self.installed(env)
            self.assertTrue(files, env)
            for f in files:
                if f.endswith(".plist"):
                    with open(f, "rb") as fh:
                        out.append((f, mm_argv_of(plistlib.load(fh)["ProgramArguments"], prefix)))
                    continue
                with open(f) as fh:
                    for line in fh.read().splitlines():
                        if line.startswith(("ExecStart=", "ExecStopPost=")):
                            words = [w.replace("$$", "$").replace("%%", "%") for w in shlex.split(line.split("=", 1)[1])]
                            out.append((f + " " + line.split("=", 1)[0], mm_argv_of(words, prefix)))
            with open(hooks) as fh:
                doc = json.load(fh)
            out += [("hook " + h["command"][-40:], mm_argv_of(shlex.split(h["command"]), prefix))
                    for groups in doc["hooks"].values() for g in groups for h in g["hooks"] if mminstall.is_ours(h["command"])]
            self.mm_run("rollback", env=env)
        stops = [w for w, a in out if " ExecStopPost" in w]
        self.assertTrue(stops, "the systemd supervisor unit has ExecStopPost")
        self.assertIn(["recover-paused"], [a for w, a in out if " ExecStopPost" in w])
        self.assertEqual(len([w for w in out if w[0].startswith("hook ")]), 4 * len(platforms))
        return out

    def template_sources(self):
        prefix = ["/ABS/PYTHON3", "-I", "/ABS/MACHINE_MANAGER/bin/mm"]
        out = []
        for f in sorted(glob.glob(os.path.join(mmtest.CODE, "monitoring", "**", "*"), recursive=True)):
            if f.endswith(".plist"):
                with open(f, "rb") as fh:
                    words = plistlib.load(fh)["ProgramArguments"]
                out.append((f, mm_argv_of(words, prefix)))
            elif f.endswith(".service"):
                with open(f) as fh:
                    for line in fh.read().splitlines():
                        if line.startswith("ExecStart="):
                            out.append((f, mm_argv_of(shlex.split(line.split("=", 1)[1]), prefix)))
        self.assertGreaterEqual(len([a for _, a in out if a]), 6, "the monitoring and tunnel templates run mm")
        return out

    def printed_sources(self):
        """The do= lines of a POOL placement (mm words only), the next= line of mm init, explain fallbacks."""
        out = []
        self.status("RED", ["free 30% < 35%"], free=30)
        mmcore.write_atomic(os.path.join(self.data, "state", "github.json"),
                            json.dumps({"time": time.time(), "billing": {"minutes": 1000}}))
        rc, text, _ = self.mm_run("place", "--kind", "go-test", "--shards", "4", "--sha", "0123456789abcdef")
        self.assertEqual(rc, 10, text)
        dos = [shlex.split(json.loads(l[3:])) for l in lines_of(text) if l.startswith("do=")]
        mm_dos = [w[1:] for w in dos if w[0] == "mm"]
        self.assertTrue(mm_dos, dos)
        out += [("place do=", [PLACEHOLDERS.get(x, x) for x in w]) for w in mm_dos]
        rc, text, _ = self.mm_run("init", "--profile", "lab1", "--dir", os.path.join(self.root, "lab-profiles"))
        nxt = [json.loads(l[5:]) for l in lines_of(text) if l.startswith("next=")]
        self.assertEqual(len(nxt), 1, text)
        out += [("init next=", a) for a in commands_in(nxt[0])]
        for key in ("LONG_CALL", "QWAIT:job-1", "SLOT_STATE:pin"):
            line = mmcore.alert_line({"level": "ATTENTION", "key": key, "name": key.split(":")[0], "text": "t " * 60,
                                      "command": "/opt/q/run " + "--flag " * 40})
            self.assertIn("| do: mm explain ", line)
            out.append(("alert_line " + key, shlex.split(line.split("| do: ", 1)[1])[1:]))
            out.append(("explain_hint " + key,
                        shlex.split(mmcore.explain_hint({"key": key, "name": key.split(":")[0]}))[1:]))
        return out

    def scoped_watch_sources(self):
        """The generated `watch --pool` line: a POOL placement with two pools in the profile (tests/test_pools.py's
        profile and readings)."""
        import mmadapters
        test_pools = importlib.import_module("test_pools")
        multi = test_pools.Pools.cli_profile(self)
        for pool in mmadapters.pools(mmcore.load_profile(multi)):
            mmcore.write_atomic(pool.cache_file(), json.dumps(test_pools.reading(time.time())))
        self.status("RED", ["free 30% < 35%"], free=30)
        rc, text, err = self.mm_run("place", "--kind", "go-test", "--json", env={"MM_PROFILE": multi})
        self.assertEqual(rc, 10, text + err)
        watch = shlex.split(json.loads(text)["commands"][-1])
        self.assertIn("--pool", watch)
        return [("place watch --pool", [PLACEHOLDERS.get(x, x) for x in watch[1:]])]

    def test_s1_09_commands_mm_writes_or_prints_pass_the_table(self):
        """Fails on the base commit: bin/mm has no check_argv."""
        sources = [("HELP", a) for a in HELP_FORMS]
        sources += [(w, a) for w, t in source_fixes_and_commands() for a in commands_in(t)]
        sources += self.service_sources() + self.template_sources() + self.printed_sources() + self.scoped_watch_sources()
        self.assert_pass(sources)

    def test_s1_09_help_forms_cover_every_help_verb(self):
        """Passes on the base commit: HELP_FORMS names each verb (and sub-command) HELP shows."""
        named = set()
        for m in re.finditer(r"\bmm ([a-z][a-z-]*)", help_text()):
            named.add(m.group(1))
        have = {a[0] for a in HELP_FORMS}
        self.assertEqual(sorted(named - have), [])
        for sub in ("grant", "revoke", "grants", "test", "status", "run", "send"):
            self.assertIn(["notify", sub], [a[:2] for a in HELP_FORMS])

    def test_s1_09_rejects_what_the_table_does_not_allow(self):
        """Fails on the base commit (no check_argv). The same table refuses unknown words and passes help requests."""
        got = self.check_argv([["on", "extra"], ["status", "--data"], ["place", "--shards", "0"], ["on", "--help"],
                               ["stop", "--data", "--help"], ["bogus", "--help"], ["hook", "--event", "X", "extra"],
                               ["status"]])
        self.assertEqual(got[("on", "extra")], "E_USAGE mm on does not take extra; fix: mm help")
        self.assertTrue(got[("status", "--data")].startswith("E_USAGE "), got)
        self.assertEqual(got[("place", "--shards", "0")], PLACE_RULES["--shards"])
        for a in (("on", "--help"), ("stop", "--data", "--help"), ("bogus", "--help"), ("hook", "--event", "X", "extra"),
                  ("status",)):
            self.assertIsNone(got[a], a)

    def test_u7_documented_forms_pass_the_table(self):
        """Fails on the base commit: bin/mm has no check_argv."""
        self.assert_pass([("docs", a) for a in DOC_FORMS])

    def test_s1_26_check_argv_changes_no_list(self):
        """Fails on the base commit: bin/mm has no check_argv. The helper (check_argv above) gives each list itself and
        compares it with a copy made before the call; here it gets every case list of the suite."""
        argvs = suite_case_lists()
        self.assertGreater(len(argvs), 100)
        self.check_argv(argvs)

    def test_s1_27_main_prints_what_check_argv_returns(self):
        """Fails on the base commit: bin/mm has no check_argv."""
        argvs = [["--data", self.data] + a for a in REFUSED_BY_MAIN]
        got = self.check_argv(argvs)
        for a in argvs:
            self.assertIsNotNone(got[tuple(a)], a[2:])
            rc, out, err = self.mm_run(*a, data=False)
            self.assertEqual((rc, out, err), (2, got[tuple(a)] + "\n", ""), a[2:])


# S1-27: refused command lines of different verbs (a strict verb, a place bound, a repeat, an unknown verb)
REFUSED_BY_MAIN = [["on", "extra"], ["stop", "extra"], ["status", "--json", "--json"], ["place", "--shards", "0"],
                   ["alerts", "extra"], ["explain", "DISK_LOW", "extra"], ["off", "--reason", "a", "--reason", "b"],
                   ["restart", "--clear-safe", "--clear-safe"], ["metrics", "extra"], ["run", "extra"],
                   ["slots", "unpin", "extra"], ["bogus\nverb"]]


def literal_lists():
    """Every list or tuple of string literals in this file: the case lists of the suite (and some other word lists,
    which do no harm as input)."""
    with open(os.path.abspath(__file__)) as f:
        t = ast.parse(f.read())
    return [[e.value for e in n.elts] for n in ast.walk(t) if isinstance(n, (ast.List, ast.Tuple)) and n.elts
            and all(isinstance(e, ast.Constant) and isinstance(e.value, str) for e in n.elts)]


def suite_case_lists():
    """S1-26: every case list of the suite, as written and after --data DIR, with the lists built at run time
    (synthetic secrets, place's bounds, the help words after each verb)."""
    secrets, _ = synthetic_secrets()
    written = literal_lists()
    lists = written + [a for a, _ in split_after_line_break()] + [a for a, _ in GIVEN_TWICE] + REFUSED_BY_MAIN
    lists += [a for case in flag_cases().values() for a in case]
    lists += [a for short in (False, True) for a, _ in cut_value_cases(short)]
    lists += [a for case in round6_cases().values() for a in case]
    lists += [[verb, "word\n" + s] for verb in ("place", "on", "stop", "status") for s in secrets]
    lists += [a for s in secrets for a in (["word\n" + s], ["place", "--shards", "1\n" + s],
                                           ["place", "--agents", "x\r\n" + s], ["settings", "show", s])]
    lists += [["place"] + a for a in written if a[0] in PLACE_RULES]
    lists += [a + [word] for a in written for word in ("--help", "-h")]
    lists += [["on", "y" * 500], ["place", "y" * 500], ["settings", "show", "y" * 500], [], ["hook"]]
    return [a for x in lists for a in (list(x), ["--data", "fixture-dir"] + list(x))]


if __name__ == "__main__":
    unittest.main()
