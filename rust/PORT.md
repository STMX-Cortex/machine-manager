# machine-manager in Rust: port rules

The Python code is the reference. `vectors/` and `schemas/` are the contract (`PORTING.md`). The Rust version must do
the same thing, with the same files, output lines and exit codes, except for the few documented exceptions below
(Explicit exceptions). It adds no feature and fixes no behaviour on its own; a found Python bug is reported to the
coordinator, not changed silently.

The semantic reference is **Python 3.14 with Unicode 16.0.0**: the character tables, the Python oracles and their
generators (`crates/mm-base/tests/gen/`, which refuse any other Python) follow it. An older Python (3.11 has
Unicode 14) can give other answers for newly assigned characters (for example U+11F50 KAWI DIGIT ZERO: `isdigit`,
`int()`, mask word boundaries); the port follows 3.14.

## Workspace

- `rust/` is a Cargo workspace; every crate is in `rust/crates/<name>/` and joins by the `crates/*` glob.
- Only the coordinator edits `rust/Cargo.toml` (members, `[workspace.dependencies]`, lints). A crate uses
  `dep = { workspace = true }`. Ask for a new third-party crate in your report.
- `Cargo.lock` is committed; versions change only by the coordinator.
- Every `.rs` file starts with `// SPDX-License-Identifier: Apache-2.0`.
- No home paths, e-mail addresses, real ids or private names in any file (the `public` test scans the tree).

## Safety and errors

- Every crate has `#![forbid(unsafe_code)]`, except `mm-sys`. `mm-sys` holds every foreign call (macOS sysctl, mach,
  statfs, IOKit, the password database) behind a safe API, with a `// SAFETY:` comment on each `unsafe` block.
- Program code never panics: `unwrap`, `expect`, `panic!`, `todo!`, `unimplemented!` are denied (tests may use
  them). Avoid indexing that can fail; use `get`.
- **Arithmetic:** Python's integers do not overflow and do not clamp. Where a Rust value can overflow, use checked
  arithmetic and return an error (`MmError`, for example E_RANGE) on overflow. Saturate only where the Python itself
  clamps (`min`/`max`). The kind of a number (int or float) is separate from whether it fits a native type.
- An error is a value. `mm_base::MmError { code, what, fix }` prints as `E_CODE what; fix: fix`, the same line as
  Python's `MMError`. Where Python catches an exception and goes on, Rust matches the error and goes on in the same
  place, with the same result.
- **Checked counterparts:** where a Python operation can raise, mm-base has a checked function that returns
  `MmError`: `py::round_checked` (E_RANGE `rounded value too large to represent`), `time::now_local_checked`
  (E_TIME with Python's text), `fs::read_json_checked`, `paths::install_record_checked`. The fixed infallible
  functions stay, with their precondition documented (`py::round` gives inf on overflow; `time::now_local` gives
  the E_TIME line, never a substitute date). Use the checked one for a value from outside. Do not invent another
  sentinel or error per crate.
- **Child processes (R4 B4):** a command with one result runs through mm-read: `run`, `run_overlay`,
  `run_bounded`, `run_capture` or `run_capture_env` (the last two with an environment overlay, Python's
  `env=dict(os.environ, **env)`). Their deadline covers the exit and the end of the pipes, and no reader thread
  outlives the call. Rule R8: the only process-group kill (killpg) is in `mm-read/src/run.rs` (`run_bounded`'s
  owned group). The children that live longer than one call are Explicit exception 9.
- A long-running loop (the supervisor) catches a failed step the way the Python does. A panic in a job is caught at
  the job boundary (`std::panic::catch_unwind`) and logged; it never stops the loop.

## JSON numbers and strings (the rule)

```text
JSON integers keep exact decimal values; use serde_json with arbitrary_precision and preserve_order.
mm-base keeps integer and float kinds; it never formats an integer token through f64.
Checked numeric conversions return MmError on overflow; rounding or saturation never replaces an exact integer value.
Reject NaN, Infinity, -Infinity, and overflowing float tokens with E_JSON_NUMBER; reject equivalent TOML or computed values clearly.
Never change these errors to null or "file missing"; control readers surface the error and refuse automatic action.
```

- An unpaired surrogate escape (`"\ud800"`, a lone low surrogate) is rejected with E_JSON_UNICODE and its
  position; a valid pair is decoded. Python keeps the lone surrogate; a Rust `String` cannot, and a replacement
  character could merge two keys. Never repair it.
- Use `mm_base::pyjson`: `is_int` / `value_is_int` (the kind: a float's text has `.`, `e` or `E`),
  `number_text` (Python `str`), `number_to_f64` (Python `float()`, E_JSON_NUMBER for an int too large),
  `number_to_i64` (E_RANGE beyond i64), `int_value`, `int_value_from_text`, `float_value` (E_JSON_NUMBER for NaN and
  the infinities; `json!(f64::NAN)` is already null and must not be used for a computed float). Do not test
  `as_i64().is_some()` as a proxy for "is an int".
- **Strict readers** (`object_pairs_hook` refusing a repeated key, `parse_constant` refusing NaN and the
  infinities: mmnotify, mmfleet, mmprometheus, mmstorage_linux) use `pyjson::loads_strict`: E_JSON_DUPLICATE
  `duplicate key` when the object closes, E_JSON_CONSTANT `nonfinite number` where the constant stands, in Python's
  order; the reader maps the code to its own Python text. Never a serde visitor of its own.
- Python's int-to-str limit applies: an int token of more than 4300 digits is an error (E_JSON, Python's text).
- **Control reads:** a guard or control file (`off.json`, `safe.json`, a record that stops an action) is read with
  `fs::read_json_control`: Ok(None) ONLY when the file does not exist; an unreadable file (E_READ), text that is
  not UTF-8 or not JSON (E_JSON) and the port's restrictions are Err, and the caller keeps the actions blocked.
  Python reads all of these as absent (a Python bug for a guard; `settings::off_state` / `safe_state` use the
  control read). **Checked reads:** `fs::read_json_checked` gives Ok(None) where Python's `read_json` gives its
  default and Err for the port's restrictions only; `fs::read_json` (None for every failure) is for readers
  without a guard.

## Same behaviour as Python: known traps

- **JSON out:** use `mm_base::pyjson` (it matches `json.dumps`: separators, `ensure_ascii`, key order, float text,
  `sort_keys`, `indent`). Never write a file or output line with `serde_json::to_string` directly.
- **Numbers:** a Python float prints as `repr` (`1.0`, `1e+16`, `inf`); use `mm_base::py::float_repr`.
  `round()` rounds half to even (`mm_base::py::round`, `round_checked`). `//` and `%` floor toward minus infinity
  (`div_euclid` is not the same for a negative divisor; use `mm_base::py::floor_div`, `py::modulo`). JSON keeps
  int and float apart: `1` and `1.0` are written as Python writes them.
- **Strings:** Python counts code points, not bytes: use `chars()`, and `mm_base::py::slice` for `s[a:b]`.
  `str.split()`, `strip()`, `isspace()` use Python's whitespace set (it includes `\x1c`-`\x1f`):
  use `mm_base::py::split_ws`, `py::strip`, `py::is_space`. `int(str)` skips a smaller set (not `\x1c`-`\x1f`):
  use `py::parse_int` (i64), `py::int_parse(s, base)` (exact at any size, base 10 or 16) and `py::parse_float`
  (`float(str)`: underscores, `inf`/`nan` words, no hex). `isdigit()` is Unicode-aware. `str.casefold()` is
  `py::casefold` (the full folding: `ß` -> `ss`).
- **Bytes to text:** `decode("utf-8", "surrogateescape")` is `py::decode_surrogateescape`: Python's lone surrogate
  for a byte that is not UTF-8 becomes `py::SURROGATE_STAND_IN` (U+200B, one per byte; not printable, not white
  space, refused where Python refuses Cs). Keep the raw bytes where identity or the byte length matters.
- **Regex:** `re.match` anchors at the start only; `fullmatch` anchors both ends; Python `$` also matches before a
  final `\n` (write `\n?\z` or strip first). The `regex` crate has no look-around: rewrite the logic by hand,
  with a comment that names the Python pattern. Python `\d`, `\w`, `\s` are Unicode-aware and differ from the regex
  crate's: use `py::space_class`, `py::decimal_class`, `py::is_word`. IGNORECASE adds `İ ı ſ K` to `[A-Z]`.
- **Dicts:** Python dicts keep insertion order. Use `indexmap` / `serde_json::Map` (preserve_order) where order
  reaches the output. `dict.get(k)` is a missing value, not an error.
- **Missing values:** a reading that Python may hold as `None` is `Option<T>`. Never use a default value where the
  Python keeps `None`.
- **Value types:** where the Python passes an unvalidated value on as it is (a profile's `machine_id = 123` stays a
  number in `stamp`), keep its type; do not convert it to a string.
- **Time:** `time.time()` is a float of seconds; local time text uses `mm_base::time::now_local` (`jiff`).
- **Host facts:** `os.cpu_count()` is the system's logical CPU count (`mm_sys::cpu_count`, through
  `settings::cpu_count`), not the parallelism this process may use (affinity, cgroups).
- **Home folders:** `~` is HOME, else the password database; `~user` is that account's home
  (`mm_sys::passwd_home`, through `paths::expanduser`); an unknown account leaves the text. Never a shell.
- **Path identity:** `paths::realpath` follows Python's order: each symlink is resolved before a following `..`;
  never normalize `..` away first (`abspath` and `normpath` are lexical and are not identity).
- **Environment:** `--data` and `--profile` set overrides in mm-base (`paths::set_env`; setting the process
  environment is `unsafe` in Rust 2024). Read the environment with `paths::env_var`, and give every child command
  `paths::env_overrides()` (`Command::envs`). Never read `MM_*` with `std::env` directly.
- **Files:** atomic writes, modes, locks and `O_NOFOLLOW` as in `mmcore` (`mm_base::fs`); never follow a link where
  the Python refuses one. `write_atomic_mode` (exact mode) and `write_atomic` (0o666 less the umask, as Python's
  `open(.., "w")`) both use a new random exclusive no-follow temporary file. For `write_atomic` this is a
  deliberate hardening: the Python writer opens a fixed `.<name>.<pid>.tmp` and follows a link there (on the
  Python bug list, not fixed in Python now). Neither writer fsyncs the folder after the rename.

## Explicit exceptions (the only allowed differences)

1. **JSON input restrictions:** NaN, the infinities and floats beyond the float range (E_JSON_NUMBER), and unpaired
   surrogates (E_JSON_UNICODE), as above. TOML `nan` and `inf` are an error too (`Unsupported TOML number nan at
   <key>`), never null.
2. **Parser diagnostics:** the wording of a TOML or UTF-8 decoding error comes from the Rust parser, not from
   tomllib or Python's codec. The outer error code (E_PROFILE, the settings problem), the file, a useful location
   (`(at line L, column C)`; a column can reflect each parser's error span), the rejection and the last-good
   settings fallback stay as in Python. This covers wording only, never an accepted value that changes type,
   becomes null or is lost.
3. **Mask entropy order:** the long-random-word rule sums its entropy in first-seen character order; Python sums
   over a set in random order. The 4.2 threshold is unchanged, without an epsilon; agreement at the last bit of
   that threshold cannot be promised even between two Python runs.
4. **Local time range:** `now_local_checked` formats the years -9999..9999 (jiff); Python on a 64-bit host
   formats later years too. Outside that range it is E_TIME, never a substitute date.
5. **Integer ranges in typed fields:** a field held as i64 (for example `bytes` and `v` of a deletes.log line) is
   E_RANGE beyond i64, where Python would keep a big integer. Values held as JSON stay exact at any size.
   A text parser drops a row or key whose i64 field is beyond i64: a pid or ppid in `ps`/lsof/`/proc` text,
   `MemInfo` sizes, `/proc/stat` cpu ticks. Parsers that give JSON, a float or text keep the exact int.
6. **Non-finite numbers in command text:** `nan`, `inf` or a decimal beyond the float range in a command's output
   (ps `%cpu`, memory_pressure, sysctl, PSI) is invalid input: the row is dropped or the reading is unknown, as for
   other unparseable text. Python keeps the float (and writes `NaN` into JSON); Rust never turns it into null.
7. **PYTHON_CPU_COUNT:** a Python interpreter setting, not an mm setting. The Rust binary ignores it; the Linux
   backend's core count is the host's online CPUs. The mm setting `slots.cores` is the override.
8. **Control files (R4 B2, shortened at R6):** Python (main d0fe3fe) now also keeps the actions off for an
   off.json or safe.json that cannot be used, so only the API differs: Rust `off_state`/`safe_state` return
   E_CONTROL (also for a dangling link), Python returns a record. The supervisor, `mm status` (`broken=`), the
   launch hook and the alert CONTROL_FILE_BROKEN give Python's answers. A NaN, an infinity or a lone surrogate there
   makes the file broken in Rust and valid in Python (exception 1).
9. **Long-lived children outside mm-read (R4 B4, coordinator decision):** exactly these 4 start a process without
   mm-read, as the Python does with a plain `Popen`. None of them sends a group kill (R8 holds).
   - `mm-super/src/kernel.rs` (`KernelStream::ensure`), the one approved streaming reader: `log stream` runs as
     long as the supervisor and is read line by line. Ended by `KernelStop::stop` from the serve stop path
     (`mm-super/src/run.rs`, the `Stopper`): SIGTERM to its own pid (Python `proc.terminate()`).
   - `mm-super/src/trim.rs` (`Trim::start`): the background cache trim in its own session, output to a file,
     polled across ticks by its rc file and pid (Python's `Popen(..., start_new_session=True)`). Nothing kills
     it: `Trim::step` reaps it (`try_wait`) when it ends; the trim ends at its own `--wait` limit.
   - `mm-jobs/src/drill.rs` (`Child::spawn`): the drill's memory holder, a pipe held for the drill's whole life.
     Ended by `Holder::release` (also on `Drop`) at any stop or error: SIGKILL to its own pid, then a wait.
   - `mm-storage-collect/src/io_darwin.rs` (`registry_with`): `ioreg`, without its own time limit, in the process
     group of the I/O sample worker, as Python's `_registry` ("inherit the outer bounded worker's process
     group"). The worker runs only bounded: `io_collect::collect` -> `HostIo::snapshot` -> `common::run_worker`
     -> `crate::run::run_bounded` -> `mm_read::run_bounded` (`io_collect::SAMPLE_TIMEOUT` 2 s, its own session);
     the worker process (`mm __storage-worker io --sample`, routed by `mm/src/lib.rs` -> `io_collect::worker_main` -> `io_darwin::sample`)
     starts `ioreg`, and `run_bounded`'s group kill at the deadline and at its end also ends `ioreg`. Inside,
     `registry_with` kills (its own pid) and waits for `ioreg` when it has not ended.

10. **Earlier accepted differences (C1-C15, R1-R5, by area):**
   - Network (C8, C10, C12): no proxy from the environment for fleet fetches and the health ping (on macOS no
     system proxy settings either); a non-ASCII host is refused (no NFKC); an IPv6 zone must be numeric; the
     User-Agent is "machine-manager"; ftp/file/data URLs give URLError; a redirect body is not read; a fleet worker
     descendant that keeps stdout open times out at the wall timeout (Python waits for EOF).
   - Processes (C2, C5, C7, T4): a ps snapshot with a pid that is its own ancestor is E_EVIDENCE (Python loops); a
     kernel.jsonl line with a refused number fails the bundle; run_capture always captures stderr, and after a
     timeout the drain stops at 5 s; pid_alive counts an unknown error as alive; the kernel log stream is decoded
     with replacement characters; a drill Ctrl-C stops at the drill's next check.
   - CLI (C11, R5): one E_ line and exit 2 where Python ends in a traceback (E_STATUS, E_WRITE, E_PLACE, E_VALUE,
     E_SAME_FILE, `slots pin` without N, `drill --step-mb` beyond 64 bits = E_RANGE, a non-UTF-8 argument =
     E_USAGE before any write, a binary plist = E_PLIST); `mm check` has no E_PYTHON/W_PYTHON; the plist is read as
     XML only; the systemd timer value is ASCII digits; fleet and storage fetches and the cache trim are hidden
     verbs of this binary (the trim is E_EXE when this program's path cannot be found); after SIGINT the stop path
     marks the run clean; 3 Python tests stay Python-only (rust/CLI-TESTS.md). `mm on` deletes a malformed off.json
     without reading it, as Python.
   - Files and deletes (C8, R3b): names that are not UTF-8 are never listed or deleted; deletes go only through
     folders held open before discovery; a candidate on another file system is refused; protected roots also
     compare device+inode; an app rule's `command` must be a list; read_path_file gives None for non-UTF-8; bool
     values in starts.json are dropped. R4 B7: a profile live_tools that is not a table is refused by every
     live-tool check.
   - Numbers and parsing (C1, C9, R4 item 5): mm-decide holds ints in i128 (beyond: E_RANGE); fromisoformat takes no
     ISO week dates and drops fractional-second offsets; non-finite queue numbers make the row invalid (Python
     writes NaN); regex \b \B are not translated (not used).
   - Hardening (R1 S1, R2a B1/S3): exclusive temp files; a regular-file check on log reads; a sysctl retry.
   - Queue launcher (C9): the queue's own script runs with MM_PYTHON, else `python3 -I`; mm itself needs no Python.
   - Test generators may write {T} and {UID} placeholders in recorded Python output.
11. **Deletes, data folder and slot pins (R6, parity with main PR #17 and #18):**
   - own_files verifies the data folder ONCE at the start of every delete pass (open, fstat, canonicalize, UTF-8,
     no U+FFFD in the configured path, lstat with the same device+inode), and uses only that fd. A refusal FAILS
     the pass (DataFolderRefused; DELETES_FAILED:deletes_job): no rule runs, no state file is written, nothing is
     created, and the one KEEP line (rule `-`, or the rule id / `?` when own_files sees a changed folder) is in the
     result only, with " (not in deletes.log: the data folder is refused, the pass failed)". Python acts on the
     env-bytes path, writes state for an empty pass, prints shape lines first and raises FileNotFoundError at the
     log. A folder swapped before the open stays the accepted same-user risk (Python too).
   - deletes.log is written and rotated only through that fd, and only to a regular file with one link
     (O_NONBLOCK); otherwise one "not written" error that reaches DELETES_FAILED (Python raises out of the pass).
   - A slot name that is not UTF-8 is never deleted (a KEEP line); matching and sorting use Python's surrogateescape
     code points; logs show one \udcXX per raw byte. DeleteLine.path shows that text, path_bytes keeps the bytes; the
     reader keeps other lone surrogates as a JSON error. When the open fails, the KEEP path may show U+FFFD. macOS
     logs show the folder's on-disk case. "delete failed" shows the full path (Python: the name); with several
     recent entries the reason can name another entry than Python's.
   - override.json: a lone surrogate escape gives no override (exception 1; the count can only go to the ceiling);
     more than 1 MiB of non-finite places or 200,000 non-finite numbers is an invalid pin (Python reads it).
12. **State and log hardening (R7, Rust stricter; review closed on 151ee9d, local only):**
   - deletes_job writes `state/cleanup-list.json` and `state/deletes-last.json` only through the data-folder fd that
     the pass verified. It names `state` under that verified path and looks up no configuration after the
     verification. `state` is opened without following a link and made when missing; a link, or a folder that cannot
     be opened, is an error and no state is written; a stable non-folder `state` is EEXIST (FileExistsError), as in
     Python. The result time is checked before any state I/O. Python writes by path and follows links.
   - The previous `deletes-last.json` is read through that fd, and only when it is a regular file: a link, a FIFO or a
     device is "no previous record", and no read waits. Its text is read by a typed outcome. Text that Python's
     json.loads refuses (a syntax error met before any parser limit) is "no previous record". A complete text with a
     NaN, an infinity, an out-of-range float or a lone surrogate fails the job with the first such value's
     E_JSON_NUMBER or E_JSON_UNICODE. When the 900-container depth limit comes before any syntax error, the job fails
     with the first restricted value before the limit, else with the depth limit's error. A failing job keeps the
     file. Only this reader uses the syntax-first mode (`loads_syntax_first`); it builds one diagnostic, for the
     returned error only.
   - `append_line` and the alerts.jsonl append open with O_NOFOLLOW|O_NONBLOCK and write only to a regular file with
     one link (fstat on the opened handle); anything else is an error and nothing is written. When the open fails and
     the final name is not a regular file with one link (a link, a dangling link, a folder, a socket, a device), the
     error is `<file name> is not a regular file with one link`; a FIFO with no reader stays ENXIO; other open errors
     stay the OS error. Rotation happens only between such files: in `append_line` a refused `.1` is an error; for
     alerts it rotates nothing and is no error. Python follows links and blocks on a FIFO with no reader.
   - pyjson Listed mode counts a listed pointer's exact length from the borrowed keys before it builds it, and builds
     no pointer or duplicate-key prefix above LISTED_BYTES_MAX. At exactly the cap, a repeated key removes only its own
     entry. The length for duplicate-key removal is counted only when a key replaces a value. Values and errors are
     unchanged.
   - Test-only: the log-open probe `with_log_open_boundary` / `LogOpenFlags` (doc(hidden)) exists only with the
     non-default mm-base feature `r7-log-open-probe`, forwarded only by mm-tests-core for its target
     `r7_log_open_flags` (required-features). The ordinary build has no probe. `open_log` binds one `LOG_OPEN` value,
     which the probe observes. The probe's scope guard drops the callback only after the thread-local borrow ends.
     Feature-on jobs: that target, clippy (macOS and the Linux target) and the mm-base lib tests; never
     `--all-features`.
   - Accepted limits (named in .claude/rust-port/contracts/R7.md): the other JSON readers keep the 900-container
     depth limit (Python 3.14.6 accepts deeper input) and an early restriction before a malformed suffix. The R2-14
     controls bind one diagnostic and its returned error; the rendering phase was checked by source review on
     151ee9d (recheck it if that code changes). Path substitution before acquisition, temporary-name and publication
     faults, rotation and link-count races, the other path writers and locks, and latency beyond local FIFOs stay
     outside the proof.
   - Native Linux: the R7 tests and R6's 12 Linux cases are OWED. R7 has macOS runs and Linux-target clippy and
     feature graphs only.
13. **Worktree and cache hygiene (H2, `mm reclaim`, core/mmhygiene.py):**
   - The queue read of R1 (`queue_busy`) is the fifo-gates adapter's read (`.gate.lock`, the `.slot.N` files, the
     tickets in `queue/`), ported inside `mm-jobs/src/hygiene.rs` with the same texts, because mm-jobs does not
     depend on mm-adapters (adding the dependency changes Cargo.lock). Only `fifo-gates` is known there, as in the
     registry; a kind pattern is checked with the Rust regex syntax, as in mm-adapters.
   - The cache-entry delete (`delete::clear_entry_at`, `mm-jobs/src/clear_at.rs`) walks by descriptors only
     (openat with O_NOFOLLOW|O_DIRECTORY, fstatat without following, unlinkat), as Python's fwalk-based delete. An
     entry whose name is not UTF-8 is left in place and the item ends KEEP partial (exception 10: such names are
     never deleted). The `after_entry` seam (called per folder handed to the delete, with its depth) is Rust only.
     Contract H2R2-1: right before acting on a folder's names (unlink in the first pass, rmdir in the second), Rust
     looks at every folder from the entry down to it again (fstatat without following, at the parent's
     descriptor; same (st_dev, st_ino) as when opened). A link in place of one = KEEP link; moved, removed or
     replaced = KEEP partial; nothing in that folder is touched. Python checks only when fwalk opens a folder, so
     it goes on inside a folder it already entered after that folder moves. Rust is stricter there. A link met in a
     listing is never stat-followed to sort it (H2R2-8). It goes with the other names and stays KEEP link either way.
   - lsof goes through `Outside::run_full` (required on every `Outside` impl; captures stdout and stderr). The Linux
     /proc scan reads files and shows a name that is not UTF-8 with U+FFFD.
   - Linux /proc scan (contract H2R2-7): a same-UID process restricted by PR_SET_DUMPABLE=0 or ptrace_may_access
     (`systemd --user`, `(sd-pam)`, `sshd-session`) returns EACCES on `/proc/<pid>/{cwd,fd,maps}` even when the
     entry is owned by this user. Rust reads cwd, fd and maps independently and skips PermissionDenied on another
     process while still reading its remaining readable entries; Python's `proc_paths` refuses the whole scan there
     (`in_use_unknown`). An unreadable entry of mm's own process, or any non-PermissionDenied error on a same-UID
     process, still refuses, as in Python. A scan limit that is not a finite number refuses the scan (and a walk limit
     that is not finite makes the walk UNKNOWN); Python waits without a limit (unreachable: the settings table bounds
     both).
   - A holds or pins file with a NaN, an infinity or a lone surrogate is "not JSON (JSONDecodeError)" (exception 1;
     Python reads it and then refuses it as "not a list of absolute paths"); one nested beyond the 900-container
     limit is "not JSON (JSONDecodeError)" where Python says RecursionError. Both refuse (holds_unreadable, pin set
     unknown), as in Python.
   - `RunOpts.allow_dirty` is accepted and ignored, as Python's `allow_dirty`; `mm reclaim --allow-dirty` is an
     unknown word (E_USAGE), as in bin/mm (its RECLAIM_USAGE has no --allow-dirty).
   - `mm status`: a `hygiene.bloat` value of deletes-last.json that is a true number or bool counts 0 (Python's
     `len()` raises).

## Data shapes

- Use typed structs (serde) where the Python reads fixed keys; keep its tolerance (`.get` with a default, a wrong
  type treated as missing) explicit. Use `serde_json::Value` only where the Python passes free-form data on.
- The settings are a flat `section.key` map (`mm_base::settings::Settings`); a getter returns `Result`, so a missing
  key is an error, not a panic.

## Tests

- Standard Rust tests only (no mutation testing). Unit tests next to the code; the shared test crate `mm-conformance`
  runs every vector in `vectors/` (compare after a JSON round trip; numbers compare by value) and the CLI tests.
- A crate exposes its vector functions with `pub fn vector(function: &str, input: &Value, s: &Settings) ->
  Option<Result<Value, MmError>>` (`None` = not this crate's function). The input shapes are in
  `tests/vector_functions.py`.
- **Python oracles are unmodified:** a generator writes Python's real result, with the kinds explicit (an int as
  its exact text, a float as its repr, an error or the port's declared rejection as a tag). Never rewrite Python's
  result to fit the port (no text replacement). A comparison of numbers by value cannot show `1` against `1.0` or an
  exact int above 2**53: add byte-level serialization checks and kind checks beside it. With `arbitrary_precision`,
  `Value ==` compares number text (`1e+16` is not `1e16`): compare numbers by kind and value.
- Edge cases left out before the shared boundary was defined (T2's NOT-PORTED list) are restored at the checked
  API boundary.
- Every test runs without network, without the live mm, and only in its own temporary folder.
