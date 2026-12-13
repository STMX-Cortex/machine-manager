// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_sandbox_holds_r1.py: review round 1 on rules 47 and 48 (C-10, C-11, C-12).
//! C-10: read-only openers of a slot file are never paused and raise no PAUSE_REFUSED; a write-access opener that is
//! not the launcher is named. C-12: a slot or ticket path that is not a regular file counts as not held, raises
//! SLOT_NOT_A_FILE, and lsof never runs on it. C-11: has_marker never crashes or hangs on an agent-made marker; one
//! failing delete rule stops nothing else; DELETES_FAILED names the rule (or `cleanup_list`) and the error.
//! Code: mm-jobs (C8), the supervisor (C7). Python's guard around os.kill has no Rust form: NOT-PORTED.md.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::api::{RunArgs, RunOut, jobs};
use mm_tests_jobs::holds::*;
use mm_tests_jobs::*;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

// ------------------------------------------------------------------------------------------------ C-10: the pause

// from tests/test_sandbox_holds_r1.py: ReadOnlyOpeners.test_the_launchers_own_read_only_scan_is_never_paused
#[test]
fn the_launchers_own_read_only_scan_is_never_paused() {
    let mut r = R1Pause::new("r1_scan_never_paused");
    let call = r.call();
    let scan = r.launcher_scan();
    r.tick_red(None);
    r.assert_not_paused(&[scan]);
    r.assert_paused_exactly(call);
    r.assert_no_refusal();
}

// from tests/test_sandbox_holds_r1.py: ReadOnlyOpeners.test_a_read_only_opener_that_is_not_the_launcher_raises_no_refusal
#[test]
fn a_read_only_opener_that_is_not_the_launcher_raises_no_refusal() {
    let mut r = R1Pause::new("r1_reader_no_refusal");
    let call = r.call();
    let rd = r.reader();
    r.tick_red(None);
    r.assert_not_paused(&[rd]);
    r.assert_paused_exactly(call);
    r.assert_no_refusal();
}

// from tests/test_sandbox_holds_r1.py: ReadOnlyOpeners.test_a_read_write_impostor_is_named_and_a_reader_beside_it_is_not
#[test]
fn a_read_write_impostor_is_named_and_a_reader_beside_it_is_not() {
    let mut r = R1Pause::new("r1_impostor_named");
    let call = r.call();
    let rd = r.reader();
    let imp = r.impostor(IMPOSTOR, "impostor");
    r.tick_red(None);
    r.assert_not_paused(&[rd, imp]);
    r.assert_paused_exactly(call);
    r.assert_refusal_names(&[imp], &[rd]);
}

// from tests/test_sandbox_holds_r1.py: ReadOnlyOpeners.test_a_write_only_impostor_is_named
#[test]
fn a_write_only_impostor_is_named() {
    let mut r = R1Pause::new("r1_write_only_impostor");
    let call = r.call();
    let imp = r.impostor(IMPOSTOR_WRITE_ONLY, "impostor-w");
    r.tick_red(None);
    r.assert_not_paused(&[imp]);
    r.assert_paused_exactly(call);
    r.assert_refusal_names(&[imp], &[]);
}

// from tests/test_sandbox_holds_r1.py: ReadOnlyOpeners.test_an_impostor_with_a_read_only_and_a_read_write_descriptor_is_still_named
#[test]
fn an_impostor_with_a_read_only_and_a_read_write_descriptor_is_still_named() {
    let mut r = R1Pause::new("r1_two_fds_impostor");
    let call = r.call();
    let imp = r.impostor(IMPOSTOR_TWO_FDS, "impostor2");
    r.tick_red(None);
    r.assert_not_paused(&[imp]);
    r.assert_paused_exactly(call);
    r.assert_refusal_names(&[imp], &[]);
}

// from tests/test_sandbox_holds_r1.py: ReadOnlyOpeners.test_a_launcher_scan_beside_a_holder_that_is_not_the_launcher_is_never_paused
#[test]
fn a_launcher_scan_beside_a_holder_that_is_not_the_launcher_is_never_paused() {
    let mut r = R1Pause::new("r1_scan_beside_holder");
    let slot = s(&r.slot());
    let h =
        r.p.start(&[PYTHON, "-I", "-c", HOLDER, &slot, "S SELF go test ./x"]);
    let sp = r.slot();
    wait_until(
        || flock_held(&sp) && r.p.label() == format!("S {h} go test ./x"),
        Duration::from_secs(10),
        "the holder to hold the slot",
    );
    let scan = r.launcher_scan();
    r.tick_red(None);
    r.assert_nothing_paused(&[h, scan]);
    r.assert_refusal_names(&[h], &[scan]);
}

// ------------------------------------------------------------------------------------------------ C-12: slot paths

/// `lsof_on_slot(spy)`: the lsof commands that name the slot path (as given or resolved).
fn lsof_on_slot(r: &R1Pause, commands: &[Vec<String>]) -> Vec<Vec<String>> {
    let slot = r.slot();
    let forms = [
        s(&slot),
        s(&slot.parent().map(real).unwrap().join(".slot.1")),
    ];
    commands
        .iter()
        .filter(|c| {
            c.first()
                .is_some_and(|a| Path::new(a).file_name().is_some_and(|n| n == "lsof"))
                && c.iter().any(|w| forms.contains(w))
        })
        .cloned()
        .collect()
}

/// `move_slot_away()`: the held slot file renamed into the test folder.
fn move_slot_away(slot: &Path, t: &Path) -> PathBuf {
    let held = t.join("held-slot");
    fs::rename(slot, &held).unwrap();
    held
}

/// `swap_after_the_read(swap)`: right after the first queue read that sees .slot.1 busy, `swap` runs once.
fn swap_after_the_read(
    swap: impl FnOnce() + Send + 'static,
) -> impl FnOnce(&mut mm_tests_jobs::api::supervisor::Supervisor) + Send + 'static {
    move |sup| {
        let mut swap = Some(swap);
        sup.after_queue_read(Box::new(move |out: &Value| {
            let busy = out["busy"]
                .as_array()
                .is_some_and(|b| b.iter().any(|x| x["slot"] == ".slot.1"));
            if busy && let Some(f) = swap.take() {
                f();
            }
        }));
    }
}

// from tests/test_sandbox_holds_r1.py: SlotPathNotARegularFile.test_a_link_planted_at_the_slot_path_before_the_call_pauses_nothing
#[test]
fn a_link_planted_at_the_slot_path_before_the_call_pauses_nothing() {
    let mut r = R1Pause::new("r1_link_before_call");
    let target = r.t().join("agent-slot");
    write(&target, "");
    let slot = r.slot();
    r.p.b.link(&target, &slot);
    let call = r.call();
    let ticked = r.tick_red(None);
    r.assert_nothing_paused(&[call]);
    assert_eq!(
        lsof_on_slot(&r, &ticked.commands),
        Vec::<Vec<String>>::new(),
        "lsof never runs on a slot path that is a link"
    );
    r.assert_slot_not_a_file(&slot);
}

// from tests/test_sandbox_holds_r1.py: SlotPathNotARegularFile.test_a_slot_swapped_for_a_link_after_the_read_pauses_nothing_and_alerts
#[test]
fn a_slot_swapped_for_a_link_after_the_read_pauses_nothing_and_alerts() {
    let mut r = R1Pause::new("r1_swap_link");
    let call = r.call();
    let (slot, t) = (r.slot(), r.t());
    r.p.b.links.push(slot.clone()); // removed by path before the folder
    let sl = slot.clone();
    let ticked = r.tick_red_with(
        3,
        None,
        swap_after_the_read(move || {
            let held = move_slot_away(&sl, &t);
            std::os::unix::fs::symlink(held, &sl).unwrap();
        }),
    );
    assert!(slot.is_symlink(), "the swap ran");
    r.assert_nothing_paused(&[call]);
    assert_eq!(
        lsof_on_slot(&r, &ticked.commands),
        Vec::<Vec<String>>::new(),
        "lsof never runs on a slot path that is a link"
    );
    r.assert_slot_not_a_file(&slot);
}

// from tests/test_sandbox_holds_r1.py: SlotPathNotARegularFile.test_a_slot_swapped_for_a_fifo_after_the_read_pauses_nothing_and_alerts
#[test]
fn a_slot_swapped_for_a_fifo_after_the_read_pauses_nothing_and_alerts() {
    let mut r = R1Pause::new("r1_swap_fifo");
    let call = r.call();
    let (slot, t) = (r.slot(), r.t());
    let sl = slot.clone();
    let ticked = r.tick_red_with(
        3,
        Some(fifo_unblocker(slot.clone())),
        swap_after_the_read(move || {
            move_slot_away(&sl, &t);
            mkfifo(&sl);
        }),
    );
    assert!(lexists(&slot) && !slot.is_file(), "the swap ran");
    r.assert_nothing_paused(&[call]);
    assert_eq!(
        lsof_on_slot(&r, &ticked.commands),
        Vec::<Vec<String>>::new(),
        "lsof never runs on a slot path that is a FIFO"
    );
    r.assert_slot_not_a_file(&slot);
}

// from tests/test_sandbox_holds_r1.py: SlotPathNotARegularFile.test_a_fifo_at_the_slot_path_held_read_write_by_the_launcher_pauses_nothing
#[test]
fn a_fifo_at_the_slot_path_held_read_write_by_the_launcher_pauses_nothing() {
    let mut r = R1Pause::new("r1_fifo_held_by_launcher");
    let call = r.call();
    let fifo = r.t().join("agent-fifo");
    mkfifo(&fifo);
    let (l, f) = (s(&r.launcher_path), s(&fifo));
    let opener = r.started_ready(&[PYTHON, "-I", &l, "--fifo", &f], "fifo");
    let (slot, t) = (r.slot(), r.t());
    let sl = slot.clone();
    r.tick_red_with(
        3,
        Some(fifo_unblocker(slot.clone())),
        swap_after_the_read(move || {
            move_slot_away(&sl, &t);
            fs::rename(&fifo, &sl).unwrap();
        }),
    );
    r.assert_nothing_paused(&[call, opener]);
    r.assert_slot_not_a_file(&slot);
}

// ------------------------------------------------------------------------------------------------ C-12: queue FIFOs

fn open_rw_nonblock(p: &Path) -> fs::File {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(p)
        .unwrap()
}

// from tests/test_sandbox_holds_r1.py: QueueReadWithAFifo.test_a_fifo_at_an_idle_slot_path_hangs_no_tick
#[test]
fn a_fifo_at_an_idle_slot_path_hangs_no_tick() {
    let mut r = R1Pause::new("r1_idle_fifo_slot");
    let call = r.call();
    let fifo = r.p.q.join(".slot.2");
    mkfifo(&fifo);
    r.tick_red(Some(fifo_unblocker(fifo.clone())));
    r.assert_paused_exactly(call);
    r.assert_slot_not_a_file(&fifo);
}

// from tests/test_sandbox_holds_r1.py: QueueReadWithAFifo.test_a_fifo_at_an_idle_slot_path_with_a_writer_does_not_stop_the_pause
#[test]
fn a_fifo_at_an_idle_slot_path_with_a_writer_does_not_stop_the_pause() {
    let mut r = R1Pause::new("r1_idle_fifo_slot_writer");
    let call = r.call();
    let fifo = r.p.q.join(".slot.2");
    mkfifo(&fifo);
    let fd = open_rw_nonblock(&fifo); // the agent's writer, held open
    r.tick_red(None);
    drop(fd);
    r.assert_paused_exactly(call);
    r.assert_slot_not_a_file(&fifo);
}

// from tests/test_sandbox_holds_r1.py: QueueReadWithAFifo.test_a_ticket_that_is_a_link_counts_as_not_held_and_alerts
#[test]
fn a_ticket_that_is_a_link_counts_as_not_held_and_alerts() {
    let mut r = R1Pause::new("r1_ticket_link");
    let call = r.call();
    let target = r.t().join("agent-ticket");
    let tg = s(&target);
    let h =
        r.p.start(&[PYTHON, "-I", "-c", HOLDER, &tg, "S SELF go test ./x"]);
    wait_until(
        || flock_held(&target),
        Duration::from_secs(10),
        "the holder to lock its file",
    );
    let tpath = r.p.q.join("queue").join(format!("{}-{h}", time_ns()));
    let ticket = r.p.b.link(&target, &tpath);
    r.tick_red(None);
    r.assert_not_paused(&[h]);
    r.assert_paused_exactly(call);
    r.assert_slot_not_a_file(&ticket);
}

// from tests/test_sandbox_holds_r1.py: QueueReadWithAFifo.test_a_fifo_ticket_hangs_no_tick
#[test]
fn a_fifo_ticket_hangs_no_tick() {
    let mut r = R1Pause::new("r1_fifo_ticket");
    let call = r.call();
    let fifo =
        r.p.q
            .join("queue")
            .join(format!("{}-{}", time_ns(), std::process::id()));
    mkfifo(&fifo);
    r.tick_red(Some(fifo_unblocker(fifo.clone())));
    r.assert_paused_exactly(call);
    r.assert_slot_not_a_file(&fifo);
}

// ------------------------------------------------------------------------------------------------ C-11: markers

fn bytes(data: &'static [u8]) -> impl Fn(&Path) {
    move |p| fs::write(p, data).unwrap()
}

fn fifo_maker(p: &Path) {
    mkfifo(p)
}

// from tests/test_sandbox_holds_r1.py: HasMarker.test_invalid_utf8_without_the_marker_text_is_no_marker
#[test]
fn invalid_utf8_without_the_marker_text_is_no_marker() {
    let b = Base::new("r1_marker_bad_utf8");
    let (c, _) = marker_cache(&b.t, "c", Some(&bytes(b"\xff\xfe\x80 not a cache\n")));
    assert!(!check_marker(&c, MARKER_LIMIT_S, None));
}

// from tests/test_sandbox_holds_r1.py: HasMarker.test_invalid_utf8_around_the_marker_text_still_finds_it
#[test]
fn invalid_utf8_around_the_marker_text_still_finds_it() {
    let b = Base::new("r1_marker_utf8_around");
    let (c, _) = marker_cache(
        &b.t,
        "c",
        Some(&bytes(
            b"\xff\xfe This directory holds cached Go build artifacts.\n\x80",
        )),
    );
    assert!(
        check_marker(&c, MARKER_LIMIT_S, None),
        "errors are replaced, so the valid marker text is found"
    );
}

// from tests/test_sandbox_holds_r1.py: HasMarker.test_a_fifo_readme_without_a_writer_is_no_marker_and_no_hang
#[test]
fn a_fifo_readme_without_a_writer_is_no_marker_and_no_hang() {
    let b = Base::new("r1_marker_fifo");
    let (c, _) = marker_cache(&b.t, "c", Some(&fifo_maker));
    assert!(!check_marker(
        &c,
        MARKER_LIMIT_S,
        Some(fifo_unblocker(c.join("README")))
    ));
}

// from tests/test_sandbox_holds_r1.py: HasMarker.test_a_fifo_readme_with_a_silent_writer_is_no_marker_and_no_hang
#[test]
fn a_fifo_readme_with_a_silent_writer_is_no_marker_and_no_hang() {
    let b = Base::new("r1_marker_fifo_writer");
    let (c, _) = marker_cache(&b.t, "c", Some(&fifo_maker));
    let fd = std::sync::Arc::new(std::sync::Mutex::new(Some(open_rw_nonblock(
        &c.join("README"),
    )))); // never writes
    let fd2 = fd.clone();
    let got = check_marker(
        &c,
        MARKER_LIMIT_S,
        Some(Box::new(move || drop(fd2.lock().unwrap().take()))),
    );
    drop(fd.lock().unwrap().take());
    assert!(!got);
}

// from tests/test_sandbox_holds_r1.py: HasMarker.test_a_link_readme_to_a_real_marker_file_is_no_marker
#[test]
fn a_link_readme_to_a_real_marker_file_is_no_marker() {
    let mut b = Base::new("r1_marker_link");
    let realf = b.t.join("real-readme");
    write(&realf, "This directory holds cached Go build artifacts.\n");
    let c = cache_at(&b.t.join("c"));
    fs::remove_file(c.join("README")).unwrap();
    b.link(&realf, &c.join("README"));
    assert!(
        !check_marker(&c, MARKER_LIMIT_S, None),
        "the marker is opened without following a link"
    );
}

// from tests/test_sandbox_holds_r1.py: HasMarker.test_a_link_readme_to_a_fifo_is_no_marker_and_no_hang
#[test]
fn a_link_readme_to_a_fifo_is_no_marker_and_no_hang() {
    let mut b = Base::new("r1_marker_link_fifo");
    let fifo = b.t.join("fifo");
    mkfifo(&fifo);
    let c = cache_at(&b.t.join("c"));
    fs::remove_file(c.join("README")).unwrap();
    b.link(&fifo, &c.join("README"));
    assert!(!check_marker(
        &c,
        MARKER_LIMIT_S,
        Some(fifo_unblocker(fifo))
    ));
}

// from tests/test_sandbox_holds_r1.py: HasMarker.test_a_folder_named_readme_is_no_marker
#[test]
fn a_folder_named_readme_is_no_marker() {
    let b = Base::new("r1_marker_folder");
    let (c, _) = marker_cache(&b.t, "c", Some(&|p: &Path| fs::create_dir(p).unwrap()));
    assert!(!check_marker(&c, MARKER_LIMIT_S, None));
}

// from tests/test_sandbox_holds_r1.py: HasMarker.test_an_unreadable_readme_is_no_marker
#[test]
fn an_unreadable_readme_is_no_marker() {
    let b = Base::new("r1_marker_unreadable");
    let (c, _) = marker_cache(
        &b.t,
        "c",
        Some(&bytes(b"This directory holds cached Go build artifacts.\n")),
    );
    let readme = c.join("README");
    fs::set_permissions(&readme, fs::Permissions::from_mode(0o000)).unwrap();
    let got = check_marker(&c, MARKER_LIMIT_S, None);
    fs::set_permissions(&readme, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(!got);
}

// from tests/test_sandbox_holds_r1.py: HasMarker.test_a_huge_readme_with_the_marker_at_the_start_is_found
#[test]
fn a_huge_readme_with_the_marker_at_the_start_is_found() {
    let b = Base::new("r1_marker_huge");
    let huge = |p: &Path| {
        fs::write(p, b"This directory holds cached Go build artifacts.\n").unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(p)
            .unwrap()
            .set_len(64 << 20)
            .unwrap(); // sparse
    };
    let (c, _) = marker_cache(&b.t, "c", Some(&huge));
    assert!(check_marker(&c, MARKER_LIMIT_S, None));
}

// from tests/test_sandbox_holds_r1.py: HasMarker.test_marker_text_after_the_first_4096_bytes_is_not_read
#[test]
fn marker_text_after_the_first_4096_bytes_is_not_read() {
    let b = Base::new("r1_marker_after_4096");
    let text = format!("{} Go build\n", "\u{e9}".repeat(2100)); // 4200 bytes before the marker text
    let (c, _) = marker_cache(
        &b.t,
        "c",
        Some(&move |p: &Path| fs::write(p, text.as_bytes()).unwrap()),
    );
    assert!(!check_marker(&c, MARKER_LIMIT_S, None));
}

// from tests/test_sandbox_holds_r1.py: HasMarker.test_a_character_cut_at_the_4096_byte_limit_is_no_error
#[test]
fn a_character_cut_at_the_4096_byte_limit_is_no_error() {
    let b = Base::new("r1_marker_cut_char");
    let head = b"Go build cache\n";
    let mut data = head.to_vec();
    data.extend(std::iter::repeat_n(b'a', 4095 - head.len()));
    data.extend("\u{e9}".repeat(10).as_bytes()); // byte 4096 falls inside a two-byte character
    let (c, _) = marker_cache(
        &b.t,
        "c",
        Some(&move |p: &Path| fs::write(p, &data).unwrap()),
    );
    assert!(check_marker(&c, MARKER_LIMIT_S, None));
}

// ------------------------------------------------------------------------------------------------ C-11: rules go on

/// `DeleteRulesGoOn.run_all(rules)`: a Run (lsof timeout 60, no processes) within the time limit; a rule's error
/// after the other rules ran is left to the deletes checks (RunOut.errors).
fn run_all_within(
    b: &Base,
    rules: Vec<Value>,
    unblock: Option<Box<dyn FnOnce() + Send>>,
    fault: Option<(&str, &str)>,
) -> RunOut {
    let cfg = b.cfg(&rules, &[]);
    let (t, data) = (s(&b.t), b.td.data.clone());
    let fault = fault.map(|(r, m)| (r.to_string(), m.to_string()));
    run_within(
        move || {
            let st = base_settings(&[("deletes.lsof_timeout_s", json!(60))]);
            let lv = live();
            let a = RunArgs {
                s: &st,
                cfg: &cfg,
                extra: &[("t", &t), ("user_tmp", &t)],
                data: &data,
                enabled: true,
                procs: Box::new(|| Some(vec![])),
                live_spec: &lv,
                mid: "m1",
            };
            match &fault {
                Some((rule, msg)) => jobs::run_all_with_fault(a, rule, msg),
                None => jobs::run_all(a),
            }
        },
        Duration::from_secs(STEP_LIMIT_S),
        unblock,
    )
}

// from tests/test_sandbox_holds_r1.py: DeleteRulesGoOn.test_a_link_readme_stops_the_cache_rule_from_deleting
#[test]
fn a_link_readme_stops_the_cache_rule_from_deleting() {
    let mut b = Base::new("r1_rules_link_readme");
    let realf = b.t.join("real-readme");
    write(&realf, "This directory holds cached Go build artifacts.\n");
    let (c, files) = marker_cache(&b.t, "c", None);
    fs::remove_file(c.join("README")).unwrap();
    b.link(&realf, &c.join("README"));
    run_all_within(&b, vec![cache_rule("S5", &c)], None, None);
    assert_kept(&files);
}

// from tests/test_sandbox_holds_r1.py: DeleteRulesGoOn.test_an_invalid_utf8_readme_in_one_rule_does_not_stop_the_next
#[test]
fn an_invalid_utf8_readme_in_one_rule_does_not_stop_the_next() {
    let b = Base::new("r1_rules_bad_utf8");
    let (bad, _) = marker_cache(&b.t, "bad", Some(&bytes(b"\xff\xfe\x80 agent text\n")));
    let (good, files) = marker_cache(&b.t, "good", None);
    b.run_rules(&[cache_rule("S5a", &bad), cache_rule("S5b", &good)]); // the reviewer's reproduction
    assert_gone(&files);
}

// from tests/test_sandbox_holds_r1.py: DeleteRulesGoOn.test_a_fifo_readme_in_one_rule_does_not_hang_the_pass
#[test]
fn a_fifo_readme_in_one_rule_does_not_hang_the_pass() {
    let b = Base::new("r1_rules_fifo_readme");
    let (bad, _) = marker_cache(&b.t, "bad", Some(&fifo_maker));
    let (good, files) = marker_cache(&b.t, "good", None);
    let unblock = fifo_unblocker(bad.join("README"));
    run_all_within(
        &b,
        vec![cache_rule("S5a", &bad), cache_rule("S5b", &good)],
        Some(unblock),
        None,
    );
    assert_gone(&files);
}

// from tests/test_sandbox_holds_r1.py: DeleteRulesGoOn.test_an_error_in_one_rule_does_not_stop_the_later_rules
#[test]
fn an_error_in_one_rule_does_not_stop_the_later_rules() {
    let b = Base::new("r1_rules_error");
    let (faulty, kept) = marker_cache(&b.t, "faulty", None);
    let (good, files) = marker_cache(&b.t, "good", None);
    let r = run_all_within(
        &b,
        vec![cache_rule("FAULTY", &faulty), cache_rule("S5b", &good)],
        None,
        Some(("FAULTY", "planted fault 7f3a")),
    );
    assert_gone(&files);
    assert_kept(&kept);
    assert!(
        r.lines.iter().any(|l| mm_base::fs::parse_delete_line(l)
            .unwrap()
            .is_some_and(|d| d.verb == "DELETE")
            && l.contains("rule=S5b")),
        "{:?}",
        r.lines
    );
}

// ------------------------------------------------------------------------------------------------ C-11: DELETES_FAILED

fn failed_alerts(td: &TempData) -> Vec<Value> {
    td.alert_records()
        .into_iter()
        .filter(|a| a["name"] == "DELETES_FAILED")
        .collect()
}

fn cleanup_list_written(td: &TempData) -> bool {
    td.data.join("state").join("cleanup-list.json").exists()
}

// from tests/test_sandbox_holds_r1.py: DeletesFailedAlert.test_a_failing_rule_raises_deletes_failed_and_the_rest_still_runs
#[test]
fn a_failing_rule_raises_deletes_failed_and_the_rest_still_runs() {
    let b = Base::new("r1_failed_rule");
    let (faulty, kept) = marker_cache(&b.t, "faulty", None);
    let (good, files) = marker_cache(&b.t, "good", None);
    supervise(
        &b.td,
        &[cache_rule("FAULTY", &faulty), cache_rule("S5b", &good)],
        3,
        None,
        |sup| sup.fault_in_rule("FAULTY", "planted fault 7f3a"),
    );
    assert_gone(&files);
    assert_kept(&kept);
    assert!(
        cleanup_list_written(&b.td),
        "the cleanup list still runs after a failing rule"
    );
    let got = failed_alerts(&b.td);
    assert!(!got.is_empty(), "a DELETES_FAILED alert");
    assert!(got.iter().all(|a| a["level"] == "ATTENTION"), "{got:?}");
    let text = texts(&got);
    assert!(text.contains("FAULTY"), "the alert names the rule");
    assert!(
        text.contains("planted fault 7f3a"),
        "the alert names the error"
    );
}

// from tests/test_sandbox_holds_r1.py: DeletesFailedAlert.test_a_failing_cleanup_list_raises_deletes_failed
#[test]
fn a_failing_cleanup_list_raises_deletes_failed() {
    let b = Base::new("r1_failed_cleanup_list");
    let (good, files) = marker_cache(&b.t, "good", None);
    supervise(&b.td, &[cache_rule("S5b", &good)], 3, None, |sup| {
        sup.fault_in_cleanup_list("planted cleanup fault 9c1e")
    });
    assert_gone(&files);
    let got = failed_alerts(&b.td);
    assert!(!got.is_empty(), "a DELETES_FAILED alert");
    assert!(got.iter().all(|a| a["level"] == "ATTENTION"), "{got:?}");
    let text = texts(&got);
    assert!(
        text.contains("cleanup_list"),
        "the alert names cleanup_list in place of a rule id"
    );
    assert!(
        text.contains("planted cleanup fault 9c1e"),
        "the alert names the error"
    );
}

// from tests/test_sandbox_holds_r1.py: DeletesFailedAlert.test_an_agent_made_readme_is_no_failure_and_stops_nothing
#[test]
fn an_agent_made_readme_is_no_failure_and_stops_nothing() {
    let b = Base::new("r1_agent_readme_no_failure");
    let (bad, _) = marker_cache(&b.t, "bad", Some(&bytes(b"\xff\xfe\x80 agent text\n")));
    let (good, files) = marker_cache(&b.t, "good", None);
    supervise(
        &b.td,
        &[cache_rule("S5a", &bad), cache_rule("S5b", &good)],
        3,
        None,
        |_| {},
    );
    assert_gone(&files);
    assert!(cleanup_list_written(&b.td), "the cleanup list still runs");
    assert_eq!(
        failed_alerts(&b.td),
        Vec::<Value>::new(),
        "an agent-made README is no error of the deletes"
    );
}
