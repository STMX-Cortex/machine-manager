// SPDX-License-Identifier: Apache-2.0
//! IDLE_WITH_WORK and READY_WORK_STALE (tests/test_idle_work.py, a part): the reader of ready_work_dir, the alert
//! texts, the timer record, status.json, and the supervisor's clear on the next tick.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
#![allow(clippy::arithmetic_side_effects)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use common::*;
use mm_base::MmError;
use mm_super::ready::{self, FILES_MAX};
use mm_super::{Options, Supervisor};
use serde_json::{Map, Value, json};

const NOW: f64 = 1_800_000_000.0;
const MIN: f64 = 60.0;

/// `t` (epoch s) as an aware UTC ISO-8601 text.
fn iso(t: f64) -> String {
    let secs = t.floor() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // civil_from_days (H. Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}+00:00",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

struct R {
    d: TempData,
    f: Fakes,
    t: Arc<Mutex<f64>>,
    ready: PathBuf,
}

fn setup() -> R {
    let d = TempData::new();
    d.settings(&[
        ("slots.cores", "10"),
        ("slots.floor", "3"),
        ("slots.ceiling", "10"),
        ("banner.enabled", "false"),
    ]);
    let q = FakeQueue::new(&d.file(&["queue"]), 5);
    {
        let busy: Vec<Value> = (0..2)
            .map(|i| json!({"slot": format!(".slot.{}", i + 1), "pid": null, "mode": "S", "since": NOW, "label": "job"}))
            .collect();
        q.read
            .lock()
            .unwrap()
            .insert("busy".into(), Value::Array(busy));
    }
    let ready = d.root.join("ready");
    std::fs::create_dir_all(&ready).unwrap();
    R {
        f: Fakes::new(Some(q)),
        d,
        t: Arc::new(Mutex::new(NOW)),
        ready,
    }
}

impl R {
    fn put(&self, name: &str, over: Value) {
        let mut d = obj(
            json!({"owner": name, "updated": iso(*self.t.lock().unwrap()), "ready_units": 10,
                               "next": format!("next step of {name}")}),
        );
        for (k, v) in obj(over) {
            d.insert(k, v);
        }
        std::fs::write(
            self.ready.join(format!("{name}.json")),
            mm_base::pyjson::dumps_default(&Value::Object(d)),
        )
        .unwrap();
    }

    fn start(&self, extra: Value) -> Supervisor {
        let tc = Arc::clone(&self.t);
        let o = Options {
            kernel: false,
            sizes: false,
            slow_jobs: false,
            check_readings: false,
            sampler: Some(Box::new(|now, ticks| {
                Ok::<_, MmError>((calm_sample(now), ticks))
            })),
            clock: Some(Arc::new(move || *tc.lock().unwrap())),
            ..Options::default()
        };
        let mut p = json!({"ready_work_dir": self.ready.to_str().unwrap()});
        for (k, v) in obj(extra) {
            p[k] = v;
        }
        let mut s = Supervisor::new(profile(p), o, self.f.deps()).unwrap();
        // `would` = 5 (the Python test's _control), busy = 2: 3 free slots
        s.seams.no_control = true;
        s.state.insert("virtual_slots".into(), json!(5));
        s
    }

    fn tick(&self, s: &mut Supervisor) {
        s.tick().unwrap();
    }

    fn advance(&self, s: &mut Supervisor, seconds: f64) {
        let end = *self.t.lock().unwrap() + seconds;
        while *self.t.lock().unwrap() + MIN <= end + 1e-6 {
            *self.t.lock().unwrap() += MIN;
            s.tick().unwrap();
        }
    }

    fn active(&self, name: &str) -> Map<String, Value> {
        let st = self.d.json(&["alerts-state.json"]);
        st["active"]
            .as_object()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, a)| a["name"] == json!(name))
            .collect()
    }

    fn idle(&self) -> Option<Value> {
        self.active("IDLE_WITH_WORK").values().next().cloned()
    }
}

#[test]
fn raised_after_more_than_idle_minutes_with_its_text() {
    let r = setup();
    r.put(
        "alpha",
        json!({"ready_units": 120, "next": "build the alpha parts"}),
    );
    r.put(
        "beta",
        json!({"ready_units": 20, "next": "build the beta parts"}),
    );
    r.put("gamma", json!({"ready_units": 0}));
    let mut s = r.start(json!({}));
    r.tick(&mut s);
    r.advance(&mut s, 15.0 * MIN);
    assert!(r.idle().is_none(), "exactly idle_minutes is not more");
    r.advance(&mut s, MIN);
    let a = r.idle().expect("IDLE_WITH_WORK");
    assert_eq!(a["level"], json!("ACTION"));
    assert_eq!(
        a["text"],
        json!(
            "3 free slots while 140 ready units wait for 16 min: alpha 120, beta 20 (next: \"build the alpha parts\")"
        )
    );
    let rw = r.d.json(&["status.json"])["ready_work"].clone();
    assert_eq!(
        (rw["free"].clone(), rw["ready"].clone()),
        (json!(3), json!(140))
    );
    assert_eq!(rw["idle_minutes"].as_f64(), Some(16.0));
    assert_eq!(rw["owners"][0]["file"], json!("alpha.json"));
    assert_eq!(
        r.d.json(&["state", "ready-work.json"]),
        json!({"since": NOW}),
        "the timer's start is kept"
    );
    // a free slot taken: the alert clears on the next tick, not after repeat.clear_after_minutes
    s.state.insert("virtual_slots".into(), json!(2));
    r.advance(&mut s, MIN);
    assert!(r.idle().is_none());
    assert!(
        r.d.pushed()
            .iter()
            .any(|p| p["name"] == json!("IDLE_WITH_WORK") && p["why"] == json!("cleared"))
    );
    assert_eq!(
        r.d.json(&["state", "ready-work.json"]),
        json!({"since": null})
    );
}

#[test]
fn the_timer_outlives_a_restart_and_a_broken_record_is_kept() {
    let r = setup();
    r.put("alpha", json!({}));
    let mut s = r.start(json!({}));
    r.tick(&mut s);
    r.advance(&mut s, 10.0 * MIN);
    let mut s = r.start(json!({}));
    r.advance(&mut s, 6.0 * MIN);
    assert!(r.idle().is_some(), "16 min since the first start");
    std::fs::write(r.d.file(&["state", "ready-work.json"]), "{broken").unwrap();
    s.state.insert("virtual_slots".into(), json!(2));
    r.advance(&mut s, MIN);
    assert_eq!(
        r.d.read(&["state", "ready-work.json"]),
        "{broken",
        "kept unchanged"
    );
    let stale = r.active("READY_WORK_STALE");
    assert_eq!(
        stale["READY_STALE:_state"]["text"],
        json!(
            "the idle timer record cannot be read (state/ready-work.json is not strict JSON); the timer runs in \
               memory from this start; move the file away"
        )
    );
}

#[test]
fn a_failed_timer_write_does_not_stop_the_tick() {
    let r = setup();
    r.put("alpha", json!({}));
    let mut s = r.start(json!({}));
    s.seams.fail_write = Some(Box::new(|p: &Path| {
        let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        (n == ready::STATE_NAME || n == "errors.log").then(|| std::io::Error::from_raw_os_error(28))
    }));
    r.tick(&mut s);
    r.advance(&mut s, 16.0 * MIN);
    assert_eq!(r.d.json(&["status.json"])["heartbeat"]["tick"], json!(17));
    assert!(r.idle().is_some(), "the timer runs in memory");
    assert!(!r.d.file(&["state", "ready-work.json"]).exists());
}

#[test]
fn bad_stale_missing_and_more_texts() {
    let r = setup();
    let now = *r.t.lock().unwrap();
    r.put("old", json!({"updated": iso(now - 100.0 * MIN)}));
    std::fs::write(r.ready.join("bad.json"), "{").unwrap();
    std::os::unix::fs::symlink(r.ready.join("old.json"), r.ready.join("link.json")).unwrap();
    std::fs::write(r.ready.join("notes.txt"), "not a name").unwrap();
    let mut s = r.start(json!({"ready_work_owners": ["gone"]}));
    r.tick(&mut s);
    let st = r.active("READY_WORK_STALE");
    let text = |k: &str| st[k]["text"].as_str().unwrap().to_string();
    assert_eq!(
        text("READY_STALE:bad"),
        "ready-work file bad.json is bad: is not strict JSON; its units count as 0"
    );
    assert_eq!(
        text("READY_STALE:link"),
        "ready-work file link.json is bad: is a link (links are not followed); its units count as 0"
    );
    assert_eq!(
        text("READY_STALE:old"),
        "old ready-work file is 100 min old (limit 90)"
    );
    assert_eq!(
        text("READY_STALE:gone"),
        "ready-work file gone.json of listed owner gone is missing; its units count as 0"
    );
    assert_eq!(st.len(), 4, "{st:?}");
    let rw = r.d.json(&["status.json"])["ready_work"].clone();
    assert_eq!(rw["ready"], json!(10), "a stale file's units still count");
    assert_eq!(rw["owners"].as_array().unwrap().len(), 4);
}

#[test]
fn more_than_the_read_limit() {
    let r = setup();
    for i in 0..FILES_MAX + 2 {
        r.put(&format!("o{i:03}"), json!({"ready_units": 1}));
    }
    let mut s = r.start(json!({}));
    r.tick(&mut s);
    let rw = r.d.json(&["status.json"])["ready_work"].clone();
    assert_eq!(rw["ready"], json!(64));
    assert_eq!(
        r.active("READY_WORK_STALE")["READY_STALE:_more"]["text"],
        json!(
            "2 more ready-work files than the 64 read (the first 64 by name, and every listed owner); their \
               units do not count"
        )
    );
    let files: Vec<&str> = rw["owners"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["file"].as_str().unwrap())
        .collect();
    assert!(files.contains(&"o000.json") && !files.contains(&"o064.json"));
}

#[test]
fn the_folder_rules() {
    let r = setup();
    // relative, with a listed owner
    let got = ready::scan(Some("rel/ready"), NOW, 90.0, &["alpha".into()]).unwrap();
    assert_eq!(
        (got.not_folder, got.folder_why.as_deref()),
        (true, Some("is not an absolute path"))
    );
    assert_eq!(got.owners[0].state, "missing");
    // absolute and missing: off without owners, not_folder with
    let none = r.d.root.join("none");
    assert!(ready::scan(none.to_str(), NOW, 90.0, &[]).is_none());
    let got = ready::scan(none.to_str(), NOW, 90.0, &["alpha".into()]).unwrap();
    assert_eq!(got.folder_why.as_deref(), Some("does not exist"));
    // a link, also with a trailing "/." or "/"
    let link = r.d.root.join("link");
    std::os::unix::fs::symlink(&r.ready, &link).unwrap();
    for p in [
        link.to_str().unwrap().to_string(),
        format!("{}/.", link.display()),
        format!("{}/", link.display()),
    ] {
        let got = ready::scan(Some(&p), NOW, 90.0, &[]).unwrap();
        assert_eq!(got.folder_why.as_deref(), Some(ready::LINK_WHY), "{p}");
    }
    // a file
    let file = r.d.root.join("file");
    std::fs::write(&file, "x").unwrap();
    assert_eq!(
        ready::scan(file.to_str(), NOW, 90.0, &[])
            .unwrap()
            .folder_why
            .as_deref(),
        Some("is not a folder")
    );
}

#[test]
fn a_folder_swapped_after_its_open_is_read_pinned() {
    let r = setup();
    r.put("alpha", json!({"ready_units": 5}));
    let evil = r.d.root.join("evil");
    std::fs::create_dir_all(&evil).unwrap();
    std::fs::write(
        evil.join("alpha.json"),
        format!(
            r#"{{"owner": "alpha", "updated": "{}", "ready_units": 999}}"#,
            iso(NOW)
        ),
    )
    .unwrap();
    let mut s = r.start(json!({}));
    let (ready_dir, swapped) = (r.ready.clone(), Arc::new(Mutex::new(false)));
    let sw = Arc::clone(&swapped);
    s.seams.ready_open = Some(Box::new(move |_p: &Path| {
        let mut done = sw.lock().unwrap();
        if !*done {
            let mut orig = ready_dir.clone().into_os_string();
            orig.push("-orig");
            std::fs::rename(&ready_dir, &orig).unwrap();
            std::os::unix::fs::symlink(&evil, &ready_dir).unwrap();
            *done = true;
        }
    }));
    r.tick(&mut s);
    assert!(*swapped.lock().unwrap());
    assert_eq!(r.d.json(&["status.json"])["ready_work"]["ready"], json!(5));
}

#[test]
fn read_file_bad_kinds_and_limits() {
    let r = setup();
    let up = iso(NOW);
    let cases = [
        "{".to_string(),
        "[]".into(),
        format!(r#"{{"updated": "{up}", "ready_units": true}}"#),
        format!(r#"{{"updated": "{up}", "ready_units": 1.0}}"#),
        format!(r#"{{"updated": "{up}", "ready_units": -2}}"#),
        format!(r#"{{"updated": "{up}", "ready_units": "2"}}"#),
        r#"{"updated": "nope", "ready_units": 2}"#.into(),
        r#"{"ready_units": 2}"#.into(),
        r#"{"updated": 5, "ready_units": 2}"#.into(),
        format!(r#"{{"updated": "{}", "ready_units": 2}}"#, iso(NOW + 301.0)),
        format!(r#"{{"updated": "{up}", "ready_units": 2, "next": []}}"#),
        format!(r#"{{"updated": "{up}", "ready_units": 2, "ready_units": 3}}"#),
        format!(
            r#"{{"updated": "{up}", "ready_units": 3, "x": {}{}}}"#,
            "[".repeat(40),
            "]".repeat(40)
        ),
        format!(r#"{{"updated": "{up}", "ready_units": 3, "x": 1e400}}"#),
        format!(r#"{{"updated": "{up}", "ready_units": 10000000000000000000000}}"#),
    ];
    let p = r.d.root.join("alpha.json");
    for raw in cases {
        std::fs::write(&p, &raw).unwrap();
        let rec = ready::read_file(&p, "alpha.json", NOW, 90.0, None);
        assert_eq!(
            (rec.state.as_str(), rec.units, rec.owner.as_str()),
            ("bad", 0, "alpha"),
            "{raw}"
        );
        assert!(rec.why.is_some(), "{raw}");
    }
    std::fs::write(
        &p,
        format!(
            r#"{{"owner": "beta", "updated": "{}", "ready_units": 4}}"#,
            iso(NOW - 30.0 * MIN)
        ),
    )
    .unwrap();
    let rec = ready::read_file(&p, "alpha.json", NOW, 90.0, None);
    assert_eq!(
        (
            rec.state.as_str(),
            rec.units,
            rec.age_min,
            rec.next.as_str(),
            rec.owner.as_str()
        ),
        ("ok", 4, Some(30.0), "", "beta")
    );
    assert_eq!(
        ready::read_file(&p, "alpha.json", NOW, 15.0, None).state,
        "stale"
    );
    std::fs::write(
        &p,
        format!(r#"{{"updated": "{}", "ready_units": 4}}"#, iso(NOW + 300.0)),
    )
    .unwrap();
    assert_eq!(
        ready::read_file(&p, "alpha.json", NOW, 90.0, None).state,
        "ok",
        "exactly 5 min ahead"
    );
    let doc = format!(r#"{{"updated": "{up}", "ready_units": 4}}"#);
    std::fs::write(&p, format!("{doc}{}", " ".repeat(65536 - doc.len()))).unwrap();
    assert_eq!(
        ready::read_file(&p, "alpha.json", NOW, 90.0, None).state,
        "ok",
        "exactly 64 KiB"
    );
    std::fs::write(&p, format!("{doc}{}", " ".repeat(65537 - doc.len()))).unwrap();
    assert_eq!(
        ready::read_file(&p, "alpha.json", NOW, 90.0, None)
            .why
            .as_deref(),
        Some("is over 65536 bytes")
    );
}
