# Known differences from the Python (not ported, or ported with a declared limit)

Each item names the crate, the Python it differs from, and why. PORT.md's explicit exceptions are not repeated;
an item that is one of them says which.

## C13: slot hysteresis and IDLE_WITH_WORK (main 45b4bd5)

1. **mm-decide `stamp_ok` / `slot_state_clean`:** a stored time that is an int outside this port's exact int range
   (i128, the PyNum stopgap) is invalid and repaired. Python takes a huge negative int (`-10**50`) as a valid
   stamp; a huge positive one is invalid in both (it is later than now). Repair is the safe side: no raise for one
   hold, a step down never waits.
2. **mm-decide `ready_free`:** `virtual_slots` or `busy` as an int beyond i64 is E_RANGE (PORT.md exception 5);
   the supervisor logs it to errors.log and keeps the last ready_work part. Python computes with the big int.
3. **mm-jobs `read_clear`:** a NaN, an infinity, a float beyond the float range or a lone surrogate anywhere in
   state/self-check-clear.json makes the record unreadable (`self-check-clear.json: ValueError`; PORT.md exception
   1). Python reads such a file and judges only `cleared_at`. The stricter way counts every slot change of the hour.
4. **mm-super `load_state`:** the same JSON input restrictions make state/controller.json unreadable
   (`ValueError`): it is kept as controller.json.unreadable and a fresh record starts (SLOT_STATE). Python reads
   such a file as a dict (PORT.md exception 1).
5. **mm-super errors.log texts of the ready-work feature** (`ready-work ...`, `ready-work state ...`,
   `ready-work clear ...`): the error is written as `CODE('E_CODE what; fix: ...')` (mm-super `err_repr`), not
   Python's `repr(exception)`. The lines are help only; nothing reads them.
6. **mm-super `ready::load_since`:** a data folder that cannot be named is an error text (READY_STALE:_state)
   instead of a raised MMError.

Test seams for the T6 port (not behaviour): `mm_super::ctlfile::patch_keep_copy` (thread-local, ends with its
guard; `mock.patch.object(mmsuper, "keep_copy", ...)` around Supervisor construction and ticks),
`mm_jobs::recover::clear_safe_with(why, now, &dyn ClearIo)` (the clear-record write and `mmrecover.log`),
`Seams.fail_write` (state/ready-work.json and state/errors.log writes), `Seams.ready_open` (runs right after the
ready folder is opened: the folder-swap test), `Recovery::read_clear` (a default method: the real reader).
`mm_super::Options` and `mm_decide::SlotDecision` keep their fields (mm-tests-jobs builds both with exhaustive
literals); the full slot_decide answer is `mm_decide::SlotOutcome` (`held`, `problem`).
