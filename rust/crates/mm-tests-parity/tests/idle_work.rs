// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_idle_work.py (main 45b4bd5): IDLE_WITH_WORK and READY_WORK_STALE, free slots while ready
//! work waits, and the ready-work files behind it.
//!
//! Through the supervisor's own tick (a fake clock, a calm sampler, a fixed queue read and a fixed `would`),
//! `mm status --json` and `mm explain` (the port's `mm` as the test bin `mm-t6-mm`). Owners are fake names (alpha,
//! beta, gamma). Each test names its Python source: `// from tests/test_idle_work.py: Class.test_name`.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::float_cmp
)]

use mm_tests_parity::api::sup::{Opts, Supervisor, TestClock};
use mm_tests_parity::api::{self, decide, f, faults, num, ready, recover, schema};
use mm_tests_parity::*;
use serde_json::{Map, Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

/// `NOW = mmtest.at("2026-11-06 10:00")`.
static NOW: LazyLock<f64> = LazyLock::new(|| at("2026-11-06 10:00"));

fn now0() -> f64 {
    *NOW
}

const HEAD: &str = "machine_id = \"test-machine\"\n";

/// `IDLE_TEXT`.
static IDLE_TEXT: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^(\d+) free slots? while (\d+) ready units? wait for (\d+) min: (.*)$")
        .unwrap()
});

/// One field of a ready-work document: a value, or DROP (the key is left out).
#[derive(Debug, Clone)]
enum Fld {
    V(Value),
    Drop,
}

fn v(x: Value) -> Fld {
    Fld::V(x)
}

/// `Base` of test_idle_work.py: a data folder, the test profile with ready_work_dir, a fixed queue read (slots 5,
/// `busy` busy rows) and a fixed `would`.
struct Base {
    td: TempData,
    ready: PathBuf,
    t: TestClock,
    would: Arc<Mutex<i64>>,
    busy: Arc<Mutex<usize>>,
    sup: Option<Supervisor>,
}

impl Base {
    /// `ready_value`: ready_work_dir in the profile, a name under the test root; None leaves the key out.
    fn new(name: &str, ready_value: Option<&str>) -> Base {
        let td = temp_data(name);
        td.queue_dir(5);
        td.write_settings(&machine(&[]));
        let ready = td.root.join("ready");
        fs::create_dir_all(&ready).unwrap();
        let b = Base {
            ready,
            t: TestClock::new(now0()),
            would: Arc::new(Mutex::new(5)),
            busy: Arc::new(Mutex::new(2)),
            sup: None,
            td,
        };
        let value = ready_value.map(|rv| s(&b.td.root.join(rv)));
        b.set_profile(value.as_deref(), "");
        b
    }

    fn t(&self) -> f64 {
        self.t.get()
    }

    fn set_would(&self, w: i64) {
        *self.would.lock().unwrap() = w;
    }

    fn set_busy(&self, n: usize) {
        *self.busy.lock().unwrap() = n;
    }

    fn would(&self) -> i64 {
        *self.would.lock().unwrap()
    }

    fn busy(&self) -> usize {
        *self.busy.lock().unwrap()
    }

    /// `set_profile(value, extra="")`: the test profile with `ready_work_dir = <value>` (and `extra`).
    fn set_profile(&self, value: Option<&str>, extra: &str) {
        let mut text = read(&profile_file());
        assert!(text.contains(HEAD));
        if let Some(value) = value {
            text = text.replacen(
                HEAD,
                &format!("{HEAD}ready_work_dir = {}\n", dumps(&json!(value))),
                1,
            );
        }
        if !extra.is_empty() {
            text = text.replacen(HEAD, &format!("{HEAD}{extra}"), 1);
        }
        let p = self.td.root.join("profile.toml");
        fs::write(&p, text).unwrap();
        self.td.use_profile(&p);
    }

    /// `put(name, **over)`: <ready>/<name>.json, a good document (owner = name, updated = now, 10 units) with `over`.
    fn put(&self, name: &str, over: &[(&str, Fld)]) -> PathBuf {
        let mut d = Map::new();
        d.insert("owner".into(), json!(name));
        d.insert("updated".into(), json!(iso(self.t(), "aware")));
        d.insert("ready_units".into(), json!(10));
        d.insert("next".into(), json!(format!("next step of {name}")));
        for (k, x) in over {
            match x {
                Fld::V(val) => {
                    d.insert((*k).to_string(), val.clone());
                }
                Fld::Drop => {
                    d.remove(*k);
                }
            }
        }
        self.put_raw(name, dumps(&Value::Object(d)).as_bytes())
    }

    /// `put(name, raw=raw)`.
    fn put_raw(&self, name: &str, raw: &[u8]) -> PathBuf {
        let p = self.ready.join(format!("{name}.json"));
        fs::write(&p, raw).unwrap();
        p
    }

    /// `start(**kw)`: the supervisor with the fixed queue read and the fixed `would`.
    fn start(&mut self, dry_run: bool) {
        let busy = self.busy.clone();
        let queue_read = Box::new(move |now: f64, _real: Map<String, Value>| {
            let n = *busy.lock().unwrap();
            let rows: Vec<Value> = (0..n)
                .map(|i| json!({"slot": format!(".slot.{}", i + 1), "pid": null, "mode": "S", "since": f(now),
                                "label": "job"}))
                .collect();
            json!({"slots": 5, "tickets": [], "busy": rows})
                .as_object()
                .unwrap()
                .clone()
        });
        let sup = Supervisor::new(
            &self.td.profile(),
            Opts {
                clock: Some(self.t.clone()),
                sampler: Some(Box::new(|t| sample_of(&[], t))),
                dry_run,
                disk_free_gb: Some(500.0),
                queue_read: Some(queue_read),
                would: Some(self.would.clone()),
                ..Opts::default()
            },
        );
        self.sup = Some(sup);
    }

    fn sup(&mut self) -> &mut Supervisor {
        self.sup.as_mut().unwrap()
    }

    /// `tick(n=1, step=MIN)`: n ticks, `step` seconds apart; the clock stands on the last tick's time.
    fn tick_n(&mut self, n: usize, step: f64) {
        if self.sup.is_none() {
            self.start(false);
        }
        for i in 0..n {
            self.sup().tick();
            if i + 1 < n {
                self.t.add(step);
            }
        }
    }

    fn tick(&mut self) {
        self.tick_n(1, MIN);
    }

    /// `advance(seconds, step=MIN)`: a tick every `step` seconds until `seconds` have passed.
    fn advance(&mut self, seconds: f64) {
        let end = self.t() + seconds;
        while self.t() + MIN <= end + 1e-6 {
            self.t.add(MIN);
            self.sup().tick();
        }
    }

    fn active_all(&self) -> Map<String, Value> {
        mm_base::fs::read_json(&self.td.path(&["alerts-state.json"]))
            .and_then(|v| v.get("active").and_then(Value::as_object).cloned())
            .unwrap_or_default()
    }

    /// `active(name)`.
    fn active(&self, name: &str) -> Map<String, Value> {
        self.active_all()
            .into_iter()
            .filter(|(_, a)| a["name"] == name)
            .collect()
    }

    /// `idle()`: the one active IDLE_WITH_WORK, or None.
    fn idle(&self) -> Option<Value> {
        let got = self.active("IDLE_WITH_WORK");
        assert!(got.len() <= 1, "{got:?}");
        got.into_iter().next().map(|(_, a)| a)
    }

    /// `stale()`: the active READY_WORK_STALE alerts by key.
    fn stale(&self) -> Map<String, Value> {
        self.active("READY_WORK_STALE")
    }

    fn stale_keys(&self) -> Vec<String> {
        let mut k: Vec<String> = self.stale().keys().cloned().collect();
        k.sort();
        k
    }

    fn stale_texts(&self) -> Vec<String> {
        self.stale()
            .values()
            .map(|a| a["text"].as_str().unwrap_or("").to_string())
            .collect()
    }

    /// `status()`.
    fn status(&self) -> Value {
        mm_base::fs::read_json(&self.td.path(&["status.json"])).unwrap_or_else(|| json!({}))
    }

    fn rw(&self) -> Value {
        self.status()["ready_work"].clone()
    }

    fn rw_ready(&self) -> Option<i64> {
        self.rw()["ready"].as_i64()
    }

    /// `{o["owner"]: o["units"]}` of the status part.
    fn units_by_owner(&self) -> Vec<(String, i64)> {
        let mut out: Vec<(String, i64)> = self.rw()["owners"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|o| {
                (
                    o["owner"].as_str().unwrap_or("").to_string(),
                    o["units"].as_i64().unwrap_or(-1),
                )
            })
            .collect();
        out.sort();
        out
    }

    /// `{o["file"]: o}` of the status part.
    fn owners_by_file(&self) -> Map<String, Value> {
        self.rw()["owners"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|o| (o["file"].as_str().unwrap_or("").to_string(), o))
            .collect()
    }

    fn state_of(&self, file: &str) -> Option<(String, i64)> {
        self.owners_by_file().get(file).map(|o| {
            (
                o["state"].as_str().unwrap_or("").to_string(),
                o["units"].as_i64().unwrap_or(-1),
            )
        })
    }

    fn remove_data(&self, rel: &str) {
        let p = self.td.path(&[rel]);
        if lexists(&p) {
            fs::remove_file(&p).unwrap();
        }
    }
}

/// `{"slots.cores": 10, "slots.floor": 3, "slots.ceiling": 10, "banner.enabled": False, **over}`.
fn machine<'a>(over: &[(&'a str, Value)]) -> Vec<(&'a str, Value)> {
    let mut all: Vec<(&'a str, Value)> = vec![
        ("slots.cores", json!(10)),
        ("slots.floor", json!(3)),
        ("slots.ceiling", json!(10)),
        ("banner.enabled", json!(false)),
    ];
    all.extend(over.iter().cloned());
    all
}

fn text_of(a: &Value) -> String {
    a["text"].as_str().unwrap_or("").to_string()
}

fn is_root() -> bool {
    rustix::process::geteuid().is_root()
}

fn set_mode(p: &Path, mode: u32) {
    fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
}

/// `{k: v for k, v in profile.items() if not k.startswith("_")}`.
fn profile_doc(p: &Map<String, Value>) -> Value {
    Value::Object(
        p.iter()
            .filter(|(k, _)| !k.starts_with('_'))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    )
}

// ------------------------------------------------------------------------------------------ settings and profile

// from tests/test_idle_work.py: Settings.test_defaults_and_ranges
#[test]
fn settings_defaults_and_ranges() {
    let d = api::settings::defaults();
    assert_eq!(
        (
            num(&d["ready_work.idle_minutes"]),
            num(&d["ready_work.stale_minutes"])
        ),
        (Some(15.0), Some(90.0))
    );
    let mut base = api::settings::defaults();
    for (k, x) in [
        ("slots.cores", 10),
        ("slots.floor", 3),
        ("slots.ceiling", 10),
    ] {
        base.insert(k.into(), json!(x));
    }
    let cases: [(&str, Vec<Value>, Vec<Value>); 2] = [
        (
            "ready_work.idle_minutes",
            vec![json!(5), json!(15), json!(120)],
            vec![
                json!(4),
                json!(121),
                json!(0),
                json!(-1),
                json!("15"),
                json!(true),
            ],
        ),
        (
            "ready_work.stale_minutes",
            vec![json!(15), json!(90), json!(720)],
            vec![json!(14), json!(721), json!(0), json!("90"), json!(true)],
        ),
    ];
    for (key, good, bad) in cases {
        for x in good {
            let mut flat = base.clone();
            flat.insert(key.into(), x.clone());
            assert_eq!(
                api::settings::validate(&flat),
                Vec::<String>::new(),
                "{key}={x}"
            );
        }
        for x in bad {
            let mut flat = base.clone();
            flat.insert(key.into(), x.clone());
            assert!(!api::settings::validate(&flat).is_empty(), "{key}={x}");
        }
    }
}

// from tests/test_idle_work.py: Settings.test_settings_schema_file_lists_both
#[test]
fn settings_settings_schema_file_lists_both() {
    let props = schema::load("settings")["properties"].clone();
    let range = |k: &str| (num(&props[k]["minimum"]), num(&props[k]["maximum"]));
    assert_eq!(range("ready_work.idle_minutes"), (Some(5.0), Some(120.0)));
    assert_eq!(range("ready_work.stale_minutes"), (Some(15.0), Some(720.0)));
}

// from tests/test_idle_work.py: SettingsFile.test_out_of_range_takes_the_settings_error_path
#[test]
fn settings_file_out_of_range_takes_the_settings_error_path() {
    let mut b = Base::new("t6-idle-settings-bad", Some("ready"));
    b.td.write_settings(&machine(&[("ready_work.idle_minutes", json!(4))]));
    let (problem, _) = api::settings::load_file();
    assert!(
        problem
            .as_deref()
            .is_some_and(|p| p.contains("ready_work.idle_minutes")),
        "{problem:?}"
    );
    b.tick();
    assert!(
        b.active_all().contains_key("SETTINGS_BAD"),
        "{:?}",
        b.active_all().keys().collect::<Vec<_>>()
    );
}

// from tests/test_idle_work.py: SettingsFile.test_settings_show
#[test]
fn settings_file_settings_show() {
    let b = Base::new("t6-idle-settings-show", Some("ready"));
    let r = mm(&b.td, &["settings", "show", "ready_work"], &[]);
    assert_eq!(r.rc, 0, "{}{}", r.stdout, r.stderr);
    assert!(r.stdout.contains("ready_work.idle_minutes"), "{}", r.stdout);
    assert!(
        r.stdout.contains("ready_work.stale_minutes"),
        "{}",
        r.stdout
    );
}

// from tests/test_idle_work.py: SettingsFile.test_profile_schema_takes_the_key
#[test]
fn settings_file_profile_schema_takes_the_key() {
    let b = Base::new("t6-idle-profile-schema", Some("ready"));
    let prof = b.td.profile();
    assert_eq!(
        prof.get("ready_work_dir").and_then(Value::as_str),
        Some(s(&b.ready).as_str())
    );
    let doc = profile_doc(&prof);
    let sch = schema::load("profile");
    assert_eq!(schema::validate(&doc, &sch), Vec::<String>::new());
    let mut bad = doc.clone();
    bad["ready_work_dir"] = json!(5);
    assert!(!schema::validate(&bad, &sch).is_empty());
}

// ------------------------------------------------------------------------------------------------ off / not a folder

// from tests/test_idle_work.py: OffWhenAbsent.test_no_key_no_alerts_no_status_part
#[test]
fn off_when_absent_no_key_no_alerts_no_status_part() {
    let mut b = Base::new("t6-idle-off-absent", None);
    b.put("alpha", &[("ready_units", v(json!(50)))]);
    b.tick_n(20, MIN);
    assert_eq!((b.idle(), b.stale()), (None, Map::new()));
    assert!(b.status().get("ready_work").is_none());
    assert_eq!(b.status()["state"], "GREEN");
}

// from tests/test_idle_work.py: OffWhenEmpty.test_empty_value_is_off
#[test]
fn off_when_empty_empty_value_is_off() {
    let mut b = Base::new("t6-idle-off-empty", Some("ready"));
    b.set_profile(Some(""), "");
    b.put("alpha", &[("ready_units", v(json!(50)))]);
    b.tick_n(20, MIN);
    assert_eq!((b.idle(), b.stale()), (None, Map::new()));
    assert!(b.status().get("ready_work").is_none());
}

// from tests/test_idle_work.py: OffWhenMissingFolder.test_missing_folder_is_off_and_no_error
#[test]
fn off_when_missing_folder_missing_folder_is_off_and_no_error() {
    let mut b = Base::new("t6-idle-off-missing", Some("no-such-folder"));
    b.tick_n(20, MIN);
    assert_eq!((b.idle(), b.stale()), (None, Map::new()));
    assert!(b.status().get("ready_work").is_none());
    let errs = b.td.path(&["state", "errors.log"]);
    assert!(
        !(errs.exists() && read(&errs).to_lowercase().contains("ready")),
        "{}",
        read(&errs)
    );
}

// from tests/test_idle_work.py: NotAFolder.test_a_file_gives_one_attention_alert
#[test]
fn not_a_folder_a_file_gives_one_attention_alert() {
    let mut b = Base::new("t6-idle-not-folder", Some("a-file"));
    fs::write(b.td.root.join("a-file"), "{}").unwrap();
    b.tick_n(20, MIN);
    let got = b.stale();
    assert_eq!(got.len(), 1, "{got:?}");
    let a = got.values().next().unwrap();
    assert_eq!(a["level"], "ATTENTION");
    assert!(
        text_of(a).contains("ready_work_dir is not a folder"),
        "{}",
        text_of(a)
    );
    assert_eq!(b.idle(), None);
}

// from tests/test_idle_work.py: TildeExpansion.test_tilde_and_placeholders_expand
#[test]
fn tilde_expansion_tilde_and_placeholders_expand() {
    let mut b = Base::new("t6-idle-tilde", Some("ready"));
    let home = mm_base::paths::env_var("HOME").unwrap();
    let home_ready = Path::new(&home).join("rw");
    fs::create_dir_all(&home_ready).unwrap();
    b.ready = home_ready.clone();
    b.set_profile(Some("~/rw"), "");
    let prof = b.td.profile();
    assert_eq!(
        api::profile::expand(prof["ready_work_dir"].as_str().unwrap()),
        s(&home_ready)
    );
    b.put("alpha", &[("ready_units", v(json!(7)))]);
    b.tick();
    let rw = b.rw();
    assert!(!rw.is_null(), "a ~ path names the folder under HOME");
    assert_eq!(rw["ready"], 7);
}

// ------------------------------------------------------------------------------------------------ good and stale files

fn good(name: &str) -> Base {
    Base::new(name, Some("ready"))
}

// from tests/test_idle_work.py: GoodFiles.test_status_part_and_no_stale_alert
#[test]
fn good_files_status_part_and_no_stale_alert() {
    let mut b = good("t6-idle-good-status");
    b.put("alpha", &[("ready_units", v(json!(120)))]);
    b.put("beta", &[("ready_units", v(json!(20)))]);
    b.tick();
    let rw = b.rw();
    assert_eq!(
        (rw["free"].as_i64(), rw["ready"].as_i64()),
        (Some(3), Some(140))
    );
    assert_eq!(
        b.units_by_owner(),
        vec![("alpha".to_string(), 120), ("beta".to_string(), 20)]
    );
    for o in rw["owners"].as_array().unwrap() {
        for k in ["owner", "units", "age_min", "state"] {
            assert!(o.get(k).is_some(), "{k}: {o}");
        }
        assert_eq!(o["state"], "ok");
        assert!(o["age_min"].is_number(), "{o}");
        assert!(num(&o["age_min"]).unwrap() < 1.0, "{o}");
    }
    assert_eq!(b.stale(), Map::new());
    assert_eq!(
        schema::validate(&b.status(), &schema::load("status")),
        Vec::<String>::new()
    );
}

// from tests/test_idle_work.py: GoodFiles.test_mm_status_json_shows_ready_work
#[test]
fn good_files_mm_status_json_shows_ready_work() {
    let mut b = good("t6-idle-good-cli");
    b.put("alpha", &[("ready_units", v(json!(120)))]);
    b.put("beta", &[("ready_units", v(json!(20)))]);
    b.tick();
    let r = mm(&b.td, &["status", "--json"], &[]);
    assert!(matches!(r.rc, 0 | 3), "{}{}", r.stdout, r.stderr); // 3: the fixed clock is far from real time
    let obj: Value = serde_json::from_str(&r.stdout).unwrap();
    let rw = &obj["ready_work"];
    assert_eq!(
        (rw["free"].as_i64(), rw["ready"].as_i64()),
        (Some(3), Some(140))
    );
    let mut owners: Vec<&str> = rw["owners"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["owner"].as_str().unwrap())
        .collect();
    owners.sort_unstable();
    assert_eq!(owners, vec!["alpha", "beta"]);
}

// from tests/test_idle_work.py: GoodFiles.test_owner_missing_or_not_a_string_uses_the_file_stem
#[test]
fn good_files_owner_missing_or_not_a_string_uses_the_file_stem() {
    let mut b = good("t6-idle-good-stem");
    b.put(
        "alpha",
        &[("owner", Fld::Drop), ("ready_units", v(json!(3)))],
    );
    b.put(
        "beta",
        &[("owner", v(json!(17))), ("ready_units", v(json!(4)))],
    );
    b.put(
        "gamma",
        &[("owner", v(json!("delta"))), ("ready_units", v(json!(5)))],
    );
    b.tick();
    assert_eq!(
        b.units_by_owner(),
        vec![
            ("alpha".to_string(), 3),
            ("beta".to_string(), 4),
            ("delta".to_string(), 5)
        ]
    );
    assert_eq!(b.stale(), Map::new());
}

// from tests/test_idle_work.py: GoodFiles.test_zero_units_is_good
#[test]
fn good_files_zero_units_is_good() {
    let mut b = good("t6-idle-good-zero");
    b.put("alpha", &[("ready_units", v(json!(0)))]);
    b.tick();
    assert_eq!(b.stale(), Map::new());
    assert_eq!(b.rw_ready(), Some(0));
}

// from tests/test_idle_work.py: GoodFiles.test_naive_time_is_local_and_utc_is_understood
#[test]
fn good_files_naive_time_is_local_and_utc_is_understood() {
    let mut b = good("t6-idle-good-naive");
    b.put(
        "alpha",
        &[("updated", v(json!(iso(b.t() - 10.0 * MIN, "naive"))))],
    );
    b.put(
        "beta",
        &[("updated", v(json!(iso(b.t() - 20.0 * MIN, "utc"))))],
    );
    b.tick();
    let ages: Map<String, Value> = b.rw()["owners"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| {
            (
                o["owner"].as_str().unwrap().to_string(),
                o["age_min"].clone(),
            )
        })
        .collect();
    assert!(
        (num(&ages["alpha"]).unwrap() - 10.0).abs() <= 1.0,
        "{ages:?}"
    );
    assert!(
        (num(&ages["beta"]).unwrap() - 20.0).abs() <= 1.0,
        "{ages:?}"
    );
    assert_eq!(b.stale(), Map::new());
}

// from tests/test_idle_work.py: GoodFiles.test_up_to_five_minutes_ahead_is_good
#[test]
fn good_files_up_to_five_minutes_ahead_is_good() {
    let mut b = good("t6-idle-good-ahead");
    b.put(
        "alpha",
        &[("updated", v(json!(iso(b.t() + 4.0 * MIN, "aware"))))],
    );
    b.tick();
    assert_eq!(b.stale(), Map::new());
    assert_eq!(b.rw_ready(), Some(10));
}

// from tests/test_idle_work.py: GoodFiles.test_only_direct_json_children_count
#[test]
fn good_files_only_direct_json_children_count() {
    let mut b = good("t6-idle-good-direct");
    b.put("alpha", &[("ready_units", v(json!(5)))]);
    let up = iso(b.t(), "aware");
    let doc = |owner: &str| {
        dumps(&json!({"owner": owner, "updated": up, "ready_units": 99, "next": "n"}))
    };
    fs::write(b.ready.join("notes.txt"), doc("x")).unwrap();
    fs::create_dir_all(b.ready.join("sub")).unwrap();
    fs::write(b.ready.join("sub").join("beta.json"), doc("beta")).unwrap();
    fs::create_dir_all(b.ready.join(".hidden")).unwrap();
    b.tick();
    let rw = b.rw();
    assert_eq!(rw["ready"], 5);
    let owners: Vec<&str> = rw["owners"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["owner"].as_str().unwrap())
        .collect();
    assert_eq!(owners, vec!["alpha"]);
    assert_eq!(
        b.stale(),
        Map::new(),
        "names that are not *.json are ignored, not bad"
    );
}

/// Runs `step`; if it has not returned after 30 s, the FIFO is opened read-write (so a blocked open ends) and the
/// test fails (the Python SIGALRM guard: "the tick blocked on a FIFO").
fn within_30s_or_unblock(fifo: &Path, step: impl FnOnce()) {
    let done = Arc::new(AtomicBool::new(false));
    let hung = Arc::new(AtomicBool::new(false));
    let (d, h, p) = (done.clone(), hung.clone(), fifo.to_path_buf());
    let guard = std::thread::spawn(move || {
        for _ in 0..300 {
            if d.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        h.store(true, Ordering::SeqCst);
        mm_tests_jobs::fifo_unblocker(p)();
    });
    step();
    done.store(true, Ordering::SeqCst);
    guard.join().unwrap();
    assert!(!hung.load(Ordering::SeqCst), "the tick blocked on a FIFO");
}

// from tests/test_idle_work.py: GoodFiles.test_folder_link_and_fifo_named_json_are_bad
#[test]
fn good_files_folder_link_and_fifo_named_json_are_bad() {
    // Decision (review): ready files follow no link; a link, FIFO, folder or other non-regular file is bad.
    let mut b = good("t6-idle-good-nonregular");
    b.put("alpha", &[("ready_units", v(json!(5)))]);
    fs::create_dir_all(b.ready.join("folder.json")).unwrap();
    let outside = b.td.root.join("outside.json");
    fs::write(
        &outside,
        dumps(
            &json!({"owner": "gamma", "updated": iso(b.t(), "aware"), "ready_units": 99,
                                      "next": "n"}),
        ),
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside, b.ready.join("gamma.json")).unwrap(); // a link out of the folder
    std::os::unix::fs::symlink(b.ready.join("alpha.json"), b.ready.join("inside.json")).unwrap(); // in it
    std::os::unix::fs::symlink("alpha.json", b.ready.join("relative.json")).unwrap(); // a relative link in it
    let fifo = b.ready.join("pipe.json");
    mkfifo(&fifo);
    within_30s_or_unblock(&fifo, || b.tick());
    let rw = b.rw();
    assert_eq!(
        rw["ready"], 5,
        "no link is followed: alpha is counted once, the outside file never"
    );
    for n in [
        "folder.json",
        "gamma.json",
        "inside.json",
        "relative.json",
        "pipe.json",
    ] {
        assert_eq!(
            b.state_of(n),
            Some(("bad".to_string(), 0)),
            "{n}: {:?}",
            b.owners_by_file()
        );
    }
    assert_eq!(b.state_of("alpha.json"), Some(("ok".to_string(), 5)));
    let texts = b.stale_texts().join(" ");
    assert_eq!(b.stale().len(), 5, "{:?}", b.stale());
    for n in [
        "folder.json",
        "gamma.json",
        "inside.json",
        "relative.json",
        "pipe.json",
    ] {
        assert!(texts.contains(n), "{n}: {texts}");
    }
}

// from tests/test_idle_work.py: GoodFiles.test_a_parent_swapped_for_a_link_is_never_read
#[test]
fn good_files_a_parent_swapped_for_a_link_is_never_read() {
    // The folder is opened once (a pinned fd); swapping its path for a link right after that is never followed.
    let mut b = good("t6-idle-good-swap");
    b.put("alpha", &[("ready_units", v(json!(5)))]);
    let evil = b.td.root.join("evil");
    fs::create_dir_all(&evil).unwrap();
    fs::write(
        evil.join("alpha.json"),
        dumps(&json!({"owner": "alpha", "updated": iso(b.t(), "aware"),
                                                     "ready_units": 99, "next": "n"})),
    )
    .unwrap();
    let swapped = Arc::new(AtomicBool::new(false));
    let (sw, ready) = (swapped.clone(), b.ready.clone());
    b.start(false);
    {
        let _hook = faults::after_ready_folder_open(Box::new(move || {
            if !sw.swap(true, Ordering::SeqCst) {
                fs::rename(&ready, format!("{}-orig", s(&ready))).unwrap();
                std::os::unix::fs::symlink(&evil, &ready).unwrap();
            }
        }));
        b.sup().tick();
    }
    assert!(
        swapped.load(Ordering::SeqCst),
        "the folder is opened through a pinned folder fd"
    );
    assert_eq!(
        b.rw()["ready"],
        5,
        "the pinned folder is read, not the link's target"
    );
}

// from tests/test_idle_work.py: GoodFiles.test_exactly_64_kib_is_good
#[test]
fn good_files_exactly_64_kib_is_good() {
    let mut b = good("t6-idle-good-64k");
    let doc = dumps(
        &json!({"owner": "alpha", "updated": iso(b.t(), "aware"), "ready_units": 6, "next": "n"}),
    );
    let pad = " ".repeat(65536 - doc.len());
    b.put_raw("alpha", format!("{doc}{pad}").as_bytes());
    assert_eq!(
        fs::metadata(b.ready.join("alpha.json")).unwrap().len(),
        65536
    );
    b.tick();
    assert_eq!(b.stale(), Map::new());
    assert_eq!(b.rw_ready(), Some(6));
}

// from tests/test_idle_work.py: StaleFiles.test_stale_file_alerts_and_its_units_count
#[test]
fn stale_files_stale_file_alerts_and_its_units_count() {
    let mut b = good("t6-idle-stale-count");
    b.put(
        "alpha",
        &[
            ("ready_units", v(json!(30))),
            ("updated", v(json!(iso(b.t() - 100.0 * MIN, "aware")))),
        ],
    );
    b.put("beta", &[("ready_units", v(json!(5)))]);
    b.tick();
    let got = b.stale();
    assert_eq!(got.len(), 1, "{got:?}");
    let a = got.values().next().unwrap();
    assert_eq!(a["level"], "ATTENTION");
    assert!(
        text_of(a).contains("alpha ready-work file is 100 min old (limit 90)"),
        "{}",
        text_of(a)
    );
    assert_eq!(b.rw_ready(), Some(35));
}

// from tests/test_idle_work.py: StaleFiles.test_at_the_limit_is_not_stale
#[test]
fn stale_files_at_the_limit_is_not_stale() {
    let mut b = good("t6-idle-stale-limit");
    b.put(
        "alpha",
        &[("updated", v(json!(iso(b.t() - 90.0 * MIN, "aware"))))],
    );
    b.tick();
    assert_eq!(b.stale(), Map::new());
}

// from tests/test_idle_work.py: StaleFiles.test_the_limit_follows_the_setting
#[test]
fn stale_files_the_limit_follows_the_setting() {
    let mut b = good("t6-idle-stale-setting");
    b.td.write_settings(&machine(&[("ready_work.stale_minutes", json!(30))]));
    b.put(
        "alpha",
        &[("updated", v(json!(iso(b.t() - 31.0 * MIN, "aware"))))],
    );
    b.tick();
    let texts = b.stale_texts();
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(texts[0].contains("(limit 30)"), "{}", texts[0]);
}

// from tests/test_idle_work.py: StaleFiles.test_owners_clear_independently
#[test]
fn stale_files_owners_clear_independently() {
    let mut b = good("t6-idle-stale-independent");
    b.put(
        "alpha",
        &[("updated", v(json!(iso(b.t() - 100.0 * MIN, "aware"))))],
    );
    b.put(
        "beta",
        &[("updated", v(json!(iso(b.t() - 120.0 * MIN, "aware"))))],
    );
    b.tick();
    let got = b.stale();
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(
        got.keys().any(|k| k.contains("alpha")) && got.keys().any(|k| k.contains("beta")),
        "{got:?}"
    );
    b.t.add(MIN);
    b.put("alpha", &[]); // fresh again
    b.tick();
    let got = b.stale();
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(text_of(got.values().next().unwrap()).contains("beta"));
}

// from tests/test_idle_work.py: StaleFiles.test_a_stale_file_ages_while_time_passes
#[test]
fn stale_files_a_stale_file_ages_while_time_passes() {
    let mut b = good("t6-idle-stale-ages");
    b.put(
        "alpha",
        &[("updated", v(json!(iso(b.t() - 80.0 * MIN, "aware"))))],
    );
    b.tick();
    assert_eq!(b.stale(), Map::new());
    b.advance(11.0 * MIN);
    let texts = b.stale_texts();
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(texts[0].contains("91 min old"), "{}", texts[0]);
}

// from tests/test_idle_work.py: StaleFiles.test_explain
#[test]
fn stale_files_explain() {
    let mut b = good("t6-idle-stale-explain");
    b.put(
        "alpha",
        &[("updated", v(json!(iso(b.t() - 100.0 * MIN, "aware"))))],
    );
    b.tick();
    let r = mm(&b.td, &["explain", "READY_WORK_STALE"], &[]);
    assert_eq!(r.rc, 0, "{}{}", r.stdout, r.stderr);
    assert!(r.stdout.contains("level=ATTENTION"), "{}", r.stdout);
    assert!(
        r.stdout.contains("alpha ready-work file is 100 min old"),
        "{}",
        r.stdout
    );
}

/// `BadFiles.KINDS` (in the Python dict order) and `write_kind(kind)`: the path written.
const BAD_KINDS: [&str; 17] = [
    "not_json",
    "empty",
    "array",
    "units_missing",
    "units_bool",
    "units_float",
    "units_string",
    "units_negative",
    "units_null",
    "updated_missing",
    "updated_not_a_time",
    "updated_number",
    "next_not_a_string",
    "far_future",
    "nan_units",
    "duplicate_keys",
    "too_big",
];

fn write_kind(b: &Base, kind: &str) -> PathBuf {
    let name = format!("bad_{kind}");
    let up = iso(b.t(), "aware");
    let raw_named = |tpl: &str| {
        tpl.replace("\"x\"", &dumps(&json!(name)))
            .replace("%s", &up)
    };
    match kind {
        "not_json" => b.put_raw(&name, b"{not json"),
        "empty" => b.put_raw(&name, b""),
        "array" => b.put_raw(&name, b"[1, 2]"),
        "units_missing" => b.put(&name, &[("ready_units", Fld::Drop)]),
        "units_bool" => b.put(&name, &[("ready_units", v(json!(true)))]),
        "units_float" => b.put(&name, &[("ready_units", v(f(5.0)))]),
        "units_string" => b.put(&name, &[("ready_units", v(json!("5")))]),
        "units_negative" => b.put(&name, &[("ready_units", v(json!(-1)))]),
        "units_null" => b.put(&name, &[("ready_units", v(Value::Null))]),
        "updated_missing" => b.put(&name, &[("updated", Fld::Drop)]),
        "updated_not_a_time" => b.put(&name, &[("updated", v(json!("yesterday")))]),
        "updated_number" => b.put(&name, &[("updated", v(json!(1_762_419_600)))]),
        "next_not_a_string" => b.put(&name, &[("next", v(json!(5)))]),
        // 6 min ahead at the tick below
        "far_future" => b.put(&name, &[("updated", v(json!(iso(b.t() + 7.0 * MIN, "aware"))))]),
        "nan_units" => b.put_raw(
            &name,
            raw_named("{\"owner\": \"x\", \"updated\": \"%s\", \"ready_units\": NaN, \"next\": \"n\"}").as_bytes(),
        ),
        "duplicate_keys" => b.put_raw(
            &name,
            raw_named("{\"owner\": \"x\", \"updated\": \"%s\", \"ready_units\": 5, \"ready_units\": 7, \"next\": \"n\"}")
                .as_bytes(),
        ),
        "too_big" => {
            let doc = dumps(&json!({"owner": name, "updated": up, "ready_units": 5, "next": "n"}));
            let pad = " ".repeat(65537 - doc.len());
            b.put_raw(&name, format!("{doc}{pad}").as_bytes())
        }
        other => panic!("no kind {other}"),
    }
}

// from tests/test_idle_work.py: BadFiles.test_each_bad_kind
#[test]
fn bad_files_each_bad_kind() {
    let mut b = good("t6-idle-bad-kinds");
    for kind in BAD_KINDS {
        for e in fs::read_dir(&b.ready).unwrap().flatten() {
            fs::remove_file(e.path()).unwrap();
        }
        b.put("alpha", &[("ready_units", v(json!(4)))]);
        let path = write_kind(&b, kind);
        b.t.add(MIN);
        b.tick();
        let got = b.stale();
        assert_eq!(got.len(), 1, "{kind}: {got:?}");
        let a = got.values().next().unwrap();
        assert_eq!(a["level"], "ATTENTION", "{kind}");
        let base = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            text_of(a).contains(&base),
            "{kind}: the text names the file: {}",
            text_of(a)
        );
        assert!(
            !got.keys().cloned().collect::<String>().contains("alpha"),
            "{kind}: the good owner has no alert"
        );
        assert_eq!(
            b.rw_ready(),
            Some(4),
            "{kind}: a bad file's units count as 0"
        );
    }
}

// from tests/test_idle_work.py: BadFiles.test_bad_text_names_a_reason
#[test]
fn bad_files_bad_text_names_a_reason() {
    let mut b = good("t6-idle-bad-reason");
    b.put("beta", &[("ready_units", v(json!(-3)))]);
    b.tick();
    let a = b.stale().values().next().cloned().unwrap();
    let text = text_of(&a);
    assert!(text.contains("beta.json"), "{text}");
    let rest = text.replace("beta.json", "");
    assert!(
        rest.trim_matches(|c| c == ' ' || c == ':').chars().count() > 5,
        "a reason follows the file name"
    );
}

// from tests/test_idle_work.py: BadFiles.test_unreadable_file
#[test]
fn bad_files_unreadable_file() {
    if is_root() {
        eprintln!("skipped: root reads a mode-000 file");
        return;
    }
    let mut b = good("t6-idle-bad-unreadable");
    let p = b.put("beta", &[("ready_units", v(json!(9)))]);
    set_mode(&p, 0);
    b.put("alpha", &[("ready_units", v(json!(4)))]);
    b.tick();
    set_mode(&p, 0o600);
    let got = b.stale();
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(text_of(got.values().next().unwrap()).contains("beta.json"));
    assert_eq!(b.rw_ready(), Some(4));
}

// from tests/test_idle_work.py: BadFiles.test_bad_file_clears_when_repaired
#[test]
fn bad_files_bad_file_clears_when_repaired() {
    let mut b = good("t6-idle-bad-repaired");
    b.put_raw("beta", b"{");
    b.tick();
    assert_eq!(b.stale().len(), 1);
    b.t.add(MIN);
    b.put("beta", &[("ready_units", v(json!(2)))]);
    b.tick();
    assert_eq!(b.stale(), Map::new());
}

// from tests/test_idle_work.py: BadFiles.test_bad_files_do_not_raise_idle_alone
#[test]
fn bad_files_bad_files_do_not_raise_idle_alone() {
    let mut b = good("t6-idle-bad-noidle");
    b.put("beta", &[("ready_units", v(json!(-5)))]);
    b.put_raw("gamma", b"nope");
    b.tick();
    b.advance(20.0 * MIN);
    assert_eq!(b.idle(), None, "bad files count 0 units: no ready work");
}

// ------------------------------------------------------------------------------------------------ the idle rule

/// `IdleRule.setUp`: alpha 120 ("build the alpha parts"), beta 20 ("build the beta parts"), gamma 0.
fn idle_rule(name: &str) -> Base {
    let b = good(name);
    b.put(
        "alpha",
        &[
            ("ready_units", v(json!(120))),
            ("next", v(json!("build the alpha parts"))),
        ],
    );
    b.put(
        "beta",
        &[
            ("ready_units", v(json!(20))),
            ("next", v(json!("build the beta parts"))),
        ],
    );
    b.put("gamma", &[("ready_units", v(json!(0)))]);
    b
}

/// `IdleRule.keep_fresh()`.
fn keep_fresh(b: &Base) {
    for (n, u) in [("alpha", 120), ("beta", 20)] {
        b.put(
            n,
            &[
                ("ready_units", v(json!(u))),
                ("next", v(json!(format!("build the {n} parts")))),
            ],
        );
    }
}

fn idle_text(b: &Base) -> String {
    text_of(
        &b.idle()
            .unwrap_or_else(|| panic!("no IDLE_WITH_WORK: {:?}", b.active_all())),
    )
}

fn idle_minutes_of(text: &str) -> String {
    IDLE_TEXT.captures(text).unwrap_or_else(|| panic!("{text}"))[3].to_string()
}

fn next_re(want: &str) -> regex::Regex {
    regex::Regex::new(&format!(r#"\(next: "?{}"?\)$"#, regex::escape(want))).unwrap()
}

// from tests/test_idle_work.py: IdleRule.test_raised_after_more_than_idle_minutes
#[test]
fn idle_rule_raised_after_more_than_idle_minutes() {
    let mut b = idle_rule("t6-idle-rule-raised");
    b.tick();
    let t0 = b.t();
    assert_eq!(b.idle(), None);
    b.advance(15.0 * MIN);
    assert_eq!(b.t() - t0, 15.0 * MIN);
    assert_eq!(
        b.idle(),
        None,
        "exactly idle_minutes is not more than idle_minutes"
    );
    b.advance(MIN);
    let a = b.idle().unwrap();
    assert_eq!(a["level"], "ACTION");
    let text = text_of(&a);
    let m = IDLE_TEXT
        .captures(&text)
        .unwrap_or_else(|| panic!("{text}"));
    assert_eq!((&m[1], &m[2], &m[3]), ("3", "140", "16"));
    assert!(m[4].starts_with("alpha 120, beta 20"), "{}", &m[4]);
    assert!(!text.contains("gamma"), "owners with 0 units are not named");
    assert!(next_re("build the alpha parts").is_match(&text), "{text}");
    assert!(!text.contains("build the beta parts"));
}

// from tests/test_idle_work.py: IdleRule.test_owner_order_is_by_units
#[test]
fn idle_rule_owner_order_is_by_units() {
    let mut b = idle_rule("t6-idle-rule-order");
    b.put(
        "alpha",
        &[("ready_units", v(json!(3))), ("next", v(json!("a")))],
    );
    b.put(
        "beta",
        &[("ready_units", v(json!(50))), ("next", v(json!("b")))],
    );
    b.tick();
    b.advance(16.0 * MIN);
    let text = idle_text(&b);
    assert!(text.contains("beta 50, alpha 3"), "{text}");
    assert!(next_re("b").is_match(&text), "{text}");
}

// from tests/test_idle_work.py: IdleRule.test_next_text_is_at_most_120_characters
#[test]
fn idle_rule_next_text_is_at_most_120_characters() {
    let mut b = idle_rule("t6-idle-rule-next120");
    b.put(
        "alpha",
        &[
            ("ready_units", v(json!(120))),
            ("next", v(json!("x".repeat(300)))),
        ],
    );
    b.tick();
    b.advance(16.0 * MIN);
    let text = idle_text(&b);
    let m = regex::Regex::new(r"\(next: (.*)\)$")
        .unwrap()
        .captures(&text)
        .map(|c| c[1].to_string());
    let m = m.unwrap_or_else(|| panic!("{text}"));
    assert!(m.trim_matches('"').chars().count() <= 120, "{m}");
    assert!(m.starts_with("xxxxx"), "{m}");
}

// from tests/test_idle_work.py: IdleRule.test_idle_minutes_follows_the_setting
#[test]
fn idle_rule_idle_minutes_follows_the_setting() {
    let mut b = idle_rule("t6-idle-rule-setting");
    b.td.write_settings(&machine(&[("ready_work.idle_minutes", json!(5))]));
    b.tick();
    b.advance(5.0 * MIN);
    assert_eq!(b.idle(), None);
    b.advance(MIN);
    assert!(b.idle().is_some());
}

// from tests/test_idle_work.py: IdleRule.test_the_start_time_holds_across_a_restart
#[test]
fn idle_rule_the_start_time_holds_across_a_restart() {
    let mut b = idle_rule("t6-idle-rule-restart");
    b.tick();
    b.advance(10.0 * MIN);
    assert_eq!(b.idle(), None);
    b.sup = None; // a new supervisor on the same data folder: the start time is not reset
    b.t.add(MIN);
    b.tick();
    b.advance(4.0 * MIN);
    assert_eq!(b.idle(), None, "15 min since the start");
    b.advance(MIN);
    assert!(
        b.idle().is_some(),
        "16 min since the start, 5 min after the restart"
    );
}

// from tests/test_idle_work.py: IdleRule.test_restart_while_raised_keeps_the_minutes
#[test]
fn idle_rule_restart_while_raised_keeps_the_minutes() {
    let mut b = idle_rule("t6-idle-rule-restart-raised");
    b.tick();
    b.advance(20.0 * MIN);
    assert!(b.idle().is_some());
    b.sup = None;
    b.t.add(MIN);
    b.tick();
    let text = idle_text(&b);
    assert_eq!(
        idle_minutes_of(&text),
        "21",
        "a restart does not clear it: {text}"
    );
}

// from tests/test_idle_work.py: IdleRule.test_a_break_restarts_the_timer
#[test]
fn idle_rule_a_break_restarts_the_timer() {
    let mut b = idle_rule("t6-idle-rule-break");
    b.tick();
    b.advance(10.0 * MIN);
    b.set_would(b.busy() as i64); // free == 0 for one tick
    b.advance(MIN);
    b.set_would(5);
    b.advance(MIN);
    let t1 = b.t();
    b.advance(15.0 * MIN);
    assert_eq!(b.idle(), None, "the timer starts again at {t1}");
    b.advance(MIN);
    assert!(b.idle().is_some());
}

// from tests/test_idle_work.py: IdleRule.test_clears_when_free_is_zero
#[test]
fn idle_rule_clears_when_free_is_zero() {
    let mut b = idle_rule("t6-idle-rule-clear-free");
    b.tick();
    b.advance(16.0 * MIN);
    assert!(b.idle().is_some());
    b.set_would(b.busy() as i64);
    b.advance(MIN);
    assert_eq!(b.idle(), None);
    let pushed: Vec<Value> =
        b.td.pushed()
            .into_iter()
            .filter(|r| r["name"] == "IDLE_WITH_WORK")
            .collect();
    assert_eq!(
        pushed.last().map(|r| r["why"].clone()),
        Some(json!("cleared")),
        "{pushed:?}"
    );
}

// from tests/test_idle_work.py: IdleRule.test_clears_when_ready_is_zero
#[test]
fn idle_rule_clears_when_ready_is_zero() {
    let mut b = idle_rule("t6-idle-rule-clear-ready");
    b.tick();
    b.advance(16.0 * MIN);
    assert!(b.idle().is_some());
    b.put("alpha", &[("ready_units", v(json!(0)))]);
    b.put("beta", &[("ready_units", v(json!(0)))]);
    b.advance(MIN);
    assert_eq!(b.idle(), None);
}

// from tests/test_idle_work.py: IdleRule.test_clears_when_files_go_bad
#[test]
fn idle_rule_clears_when_files_go_bad() {
    let mut b = idle_rule("t6-idle-rule-clear-bad");
    b.tick();
    b.advance(16.0 * MIN);
    assert!(b.idle().is_some());
    b.put_raw("alpha", b"{");
    b.put("beta", &[("ready_units", v(json!(-1)))]);
    b.advance(MIN);
    assert_eq!(b.idle(), None, "bad files count 0 units");
}

// from tests/test_idle_work.py: IdleRule.test_free_zero_never_raises
#[test]
fn idle_rule_free_zero_never_raises() {
    let mut b = idle_rule("t6-idle-rule-free0");
    b.set_would(5);
    b.set_busy(5);
    b.tick();
    b.advance(30.0 * MIN);
    assert_eq!(b.idle(), None);
    assert_eq!(b.rw()["free"], 0);
}

// from tests/test_idle_work.py: IdleRule.test_ready_zero_never_raises
#[test]
fn idle_rule_ready_zero_never_raises() {
    let mut b = idle_rule("t6-idle-rule-ready0");
    b.put("alpha", &[("ready_units", v(json!(0)))]);
    b.put("beta", &[("ready_units", v(json!(0)))]);
    b.tick();
    b.advance(30.0 * MIN);
    assert_eq!(b.idle(), None);
    assert_eq!(b.rw_ready(), Some(0));
}

// from tests/test_idle_work.py: IdleRule.test_busy_over_would_is_zero_free
#[test]
fn idle_rule_busy_over_would_is_zero_free() {
    let mut b = idle_rule("t6-idle-rule-busy-over");
    b.set_would(3);
    b.set_busy(5);
    b.tick();
    assert_eq!(b.rw()["free"], 0, "free = max(0, would - busy)");
    b.advance(30.0 * MIN);
    assert_eq!(b.idle(), None);
}

// from tests/test_idle_work.py: IdleRule.test_free_uses_would_not_the_slot_file
#[test]
fn idle_rule_free_uses_would_not_the_slot_file() {
    let mut b = idle_rule("t6-idle-rule-would");
    b.set_would(4); // the queue's slot file says 5
    b.set_busy(1);
    b.tick();
    assert_eq!(b.rw()["free"], 3);
    b.advance(16.0 * MIN);
    let text = idle_text(&b);
    assert!(text.starts_with("3 free slot"), "{text}");
}

// from tests/test_idle_work.py: IdleRule.test_one_free_slot
#[test]
fn idle_rule_one_free_slot() {
    let mut b = idle_rule("t6-idle-rule-one");
    b.set_would(3);
    b.set_busy(2);
    b.tick();
    b.advance(16.0 * MIN);
    let text = idle_text(&b);
    assert!(text.starts_with("1 free slot"), "{text}");
}

// from tests/test_idle_work.py: IdleRule.test_stale_files_still_count_for_idle
#[test]
fn idle_rule_stale_files_still_count_for_idle() {
    let mut b = idle_rule("t6-idle-rule-stale");
    b.put(
        "alpha",
        &[
            ("ready_units", v(json!(120))),
            ("updated", v(json!(iso(b.t() - 200.0 * MIN, "aware")))),
        ],
    );
    b.tick();
    b.advance(16.0 * MIN);
    let text = idle_text(&b);
    assert!(text.contains("alpha 120"), "{text}");
    assert!(b.stale_texts().iter().any(|t| t.contains("alpha")));
}

// from tests/test_idle_work.py: IdleRule.test_explain_and_status_json
#[test]
fn idle_rule_explain_and_status_json() {
    let mut b = idle_rule("t6-idle-rule-explain");
    b.tick();
    b.advance(16.0 * MIN);
    let r = mm(&b.td, &["explain", "IDLE_WITH_WORK"], &[]);
    assert_eq!(r.rc, 0, "{}{}", r.stdout, r.stderr);
    assert!(r.stdout.contains("level=ACTION"), "{}", r.stdout);
    assert!(
        r.stdout.contains("3 free slots while 140 ready units"),
        "{}",
        r.stdout
    );
    let r = mm(&b.td, &["status", "--json"], &[]);
    let obj: Value = serde_json::from_str(&r.stdout).unwrap();
    let rw = &obj["ready_work"];
    assert_eq!(
        (rw["free"].as_i64(), rw["ready"].as_i64()),
        (Some(3), Some(140))
    );
    assert_eq!(
        schema::validate(&b.status(), &schema::load("status")),
        Vec::<String>::new()
    );
}

// from tests/test_idle_work.py: IdleRule.test_raised_in_off_observe_and_dry_run
#[test]
fn idle_rule_raised_in_off_observe_and_dry_run() {
    let mut b = idle_rule("t6-idle-rule-modes");
    for mode in ["off", "observe", "dry", "safe"] {
        for rel in ["off.json", "safe.json", "alerts-state.json"] {
            b.remove_data(rel);
        }
        for rel in ["controller.json", ready::STATE_NAME] {
            let p = b.td.path(&["state", rel]);
            if p.exists() {
                fs::remove_file(&p).unwrap();
            }
        }
        b.td.write_settings(&machine(&[("mode.observe", json!(mode == "observe"))]));
        if mode == "off" {
            write(
                &b.td.path(&["off.json"]),
                dumps(&json!({"off": true, "since": "x", "reason": "test"})),
            );
        }
        if mode == "safe" {
            recover::enter_safe("test", b.t());
        }
        b.t.add(3600.0);
        keep_fresh(&b);
        b.start(mode == "dry");
        b.tick();
        b.advance(16.0 * MIN);
        assert!(b.idle().is_some(), "{mode}");
        if mode == "safe" {
            assert_eq!(b.status()["mode"], "safe");
        }
    }
}

// from tests/test_idle_work.py: IdleRule.test_no_automatic_action
#[test]
fn idle_rule_no_automatic_action() {
    // Partial port: Python records os.kill/os.killpg, Pauser.pause/resume and Trim._start through mocks. The Rust
    // case records every SIGSTOP/SIGCONT and child kill the supervisor's recovery and host send, every command its
    // host runs, and the deletes kicks (NOT-PORTED.md).
    let mut b = idle_rule("t6-idle-rule-noaction");
    let slots = b.td.path(&["queue", "slots"]);
    let before = read(&slots);
    b.start(false);
    b.sup().record_deletes_kicks();
    b.tick();
    b.advance(20.0 * MIN);
    assert!(b.idle().is_some());
    assert_eq!(
        b.sup().control_calls,
        21,
        "the slot controller runs once a tick, as always"
    );
    let would = b.would();
    assert_eq!(
        b.sup().state_get("virtual_slots"),
        Some(json!(would)),
        "would is not raised for ready work"
    );
    assert_eq!(
        b.sup().signals_sent(),
        Vec::<(i64, String)>::new(),
        "no pause, kill or resume"
    );
    assert_eq!(b.sup().deletes_kicks(), 0, "no delete");
    let trims: Vec<Vec<String>> = b
        .sup()
        .commands_run()
        .into_iter()
        .filter(|c| c.iter().any(|w| w.contains("cachetrim")))
        .collect();
    assert_eq!(trims, Vec::<Vec<String>>::new(), "no trim");
    assert_eq!(read(&slots), before);
    let text = read(&b.td.path(&["state", "decisions.log"]));
    assert!(!text.contains("IDLE_WITH_WORK"), "{text}");
    assert!(!text.to_lowercase().contains("ready"), "{text}");
}

// ------------------------------------------------------------------------------------------------ the timer record

/// `TimerRecord.setUp`: alpha with 8 units; the record path.
fn timer(name: &str) -> (Base, PathBuf) {
    let b = good(name);
    b.put("alpha", &[("ready_units", v(json!(8)))]);
    let record = b.td.path(&["state", ready::STATE_NAME]);
    (b, record)
}

// from tests/test_idle_work.py: TimerRecord.test_the_record_holds_the_start
#[test]
fn timer_record_the_record_holds_the_start() {
    let (mut b, _) = timer("t6-idle-timer-start");
    b.tick();
    let t0 = b.t();
    assert_eq!(ready::load_since(), (Some(t0), None));
    b.set_would(b.busy() as i64);
    b.advance(MIN);
    assert_eq!(ready::load_since(), (None, None), "free == 0: no start");
}

// from tests/test_idle_work.py: TimerRecord.test_an_unreadable_record_is_not_no_record
#[test]
fn timer_record_an_unreadable_record_is_not_no_record() {
    let (mut b, record) = timer("t6-idle-timer-unreadable");
    fs::write(&record, "{broken").unwrap();
    let (since, err) = ready::load_since();
    assert_eq!(since, None);
    assert!(err.is_some_and(|e| !e.is_empty()));
    b.tick();
    let got = b.stale();
    assert_eq!(b.stale_keys(), vec!["READY_STALE:_state"], "{got:?}");
    assert!(text_of(&got["READY_STALE:_state"]).contains("cannot be read"));
    b.advance(16.0 * MIN);
    assert!(
        b.idle().is_some(),
        "the timer runs in memory from this start"
    );
    assert_eq!(
        read(&record),
        "{broken",
        "the bad record is kept, not overwritten"
    );
    fs::remove_file(&record).unwrap();
    b.advance(MIN);
    assert_eq!(
        b.stale(),
        Map::new(),
        "the error clears once the record is gone"
    );
}

// from tests/test_idle_work.py: TimerRecord.test_damaged_after_start_is_kept_and_alerts
#[test]
fn timer_record_damaged_after_start_is_kept_and_alerts() {
    let (mut b, record) = timer("t6-idle-timer-damaged");
    b.tick();
    b.advance(5.0 * MIN);
    fs::write(&record, "{broken").unwrap();
    b.set_would(b.busy() as i64); // since changes (to null): the supervisor wants to write the record
    b.advance(MIN);
    b.set_would(5);
    b.advance(MIN);
    assert_eq!(
        read(&record),
        "{broken",
        "the damaged record is kept unchanged"
    );
    assert!(b.stale().contains_key("READY_STALE:_state"));
}

// from tests/test_idle_work.py: TimerRecord.test_a_failed_timer_write_does_not_stop_the_tick
#[test]
fn timer_record_a_failed_timer_write_does_not_stop_the_tick() {
    let (mut b, _) = timer("t6-idle-timer-writefail");
    {
        let _fault = faults::write_atomic_no_space(ready::STATE_NAME);
        b.tick();
        b.advance(16.0 * MIN);
    }
    assert_eq!(
        b.status()["heartbeat"]["tick"],
        17,
        "every tick ran to its end"
    );
    assert!(b.idle().is_some(), "the timer runs in memory");
}

// from tests/test_idle_work.py: TimerRecord.test_restart_after_a_zero_ready_reset
#[test]
fn timer_record_restart_after_a_zero_ready_reset() {
    let (mut b, _) = timer("t6-idle-timer-reset");
    b.tick();
    b.advance(10.0 * MIN);
    b.put("alpha", &[("ready_units", v(json!(0)))]);
    b.advance(MIN);
    assert_eq!(
        ready::load_since(),
        (None, None),
        "ready == 0 resets the saved start"
    );
    b.sup = None;
    b.put("alpha", &[("ready_units", v(json!(8)))]);
    b.t.add(MIN);
    b.tick();
    b.advance(15.0 * MIN);
    assert_eq!(
        b.idle(),
        None,
        "the timer starts again after the reset, not at the first start"
    );
    b.advance(MIN);
    assert!(b.idle().is_some());
}

// from tests/test_idle_work.py: TimerRecord.test_record_shapes
#[test]
fn timer_record_record_shapes() {
    let (_b, record) = timer("t6-idle-timer-shapes");
    for raw in [
        "{\"since\": \"x\"}",
        "{\"since\": true}",
        "[]",
        "{\"since\": NaN}",
        "null",
    ] {
        fs::write(&record, raw).unwrap();
        let (since, err) = ready::load_since();
        assert_eq!(since, None, "{raw}");
        assert!(err.is_some_and(|e| !e.is_empty()), "{raw}");
    }
    // '{"since": %r}' % NOW: the float's repr
    let now_text = mm_base::py::float_repr(now0());
    for (raw, want) in [
        ("{\"since\": null}".to_string(), None),
        (format!("{{\"since\": {now_text}}}"), Some(now0())),
    ] {
        fs::write(&record, &raw).unwrap();
        assert_eq!(ready::load_since(), (want, None), "{raw}");
    }
    fs::remove_file(&record).unwrap();
    assert_eq!(ready::load_since(), (None, None));
}

// from tests/test_idle_work.py: TimerRecord.test_a_link_as_record_is_an_error
#[test]
fn timer_record_a_link_as_record_is_an_error() {
    let (b, record) = timer("t6-idle-timer-link");
    let target = b.td.root.join("elsewhere.json");
    fs::write(
        &target,
        format!("{{\"since\": {}}}", mm_base::py::float_repr(now0())),
    )
    .unwrap();
    std::os::unix::fs::symlink(&target, &record).unwrap();
    let (since, err) = ready::load_since();
    assert_eq!(since, None);
    assert!(err.is_some_and(|e| !e.is_empty()));
}

// ------------------------------------------------------------------------------------------------ pure parts

// from tests/test_idle_work.py: Pure.test_ready_free
#[test]
fn pure_ready_free() {
    for (would, busy, want) in [
        (Some(5), 2, 3),
        (Some(5), 5, 0),
        (Some(3), 5, 0),
        (Some(0), 0, 0),
        (None, 0, 0),
        (Some(1), 0, 1),
    ] {
        assert_eq!(decide::ready_free(would, busy), want, "{would:?} {busy}");
    }
}

// from tests/test_idle_work.py: Pure.test_ready_since
#[test]
fn pure_ready_since() {
    let now = now0();
    assert_eq!(decide::ready_since(None, 2, 10, now), Some(now));
    assert_eq!(
        decide::ready_since(Some(now - 60.0), 2, 10, now),
        Some(now - 60.0)
    );
    assert_eq!(decide::ready_since(Some(now - 60.0), 0, 10, now), None);
    assert_eq!(decide::ready_since(Some(now - 60.0), 2, 0, now), None);
}

// from tests/test_idle_work.py: Pure.test_evaluate_boundary_and_text
#[test]
fn pure_evaluate_boundary_and_text() {
    let s = base_settings(&[]);
    let rw = json!({"free": 3, "ready": 140, "idle_minutes": 15.0, "not_folder": false, "folder": "/f", "more": 0,
                    "state_error": null,
                    "owners": [{"file": "beta.json", "stem": "beta", "owner": "beta", "units": 20, "age_min": 1.0,
                                "state": "ok", "why": null, "next": "beta next"},
                               {"file": "alpha.json", "stem": "alpha", "owner": "alpha", "units": 120,
                                "age_min": 1.0, "state": "stale", "why": null, "next": "alpha next"}]});
    let names = |rw: &Value| -> Vec<Value> {
        api::alerts::evaluate(&json!({"ready_work": rw}), &s, now0())
            .into_iter()
            .filter(|c| c["name"] == "IDLE_WITH_WORK")
            .collect()
    };
    assert_eq!(
        names(&rw),
        Vec::<Value>::new(),
        "15.0 min is not more than 15"
    );
    let got = names(&with_keys(&rw, &[("idle_minutes", json!(17.0))]));
    assert_eq!(got.len(), 1);
    assert_eq!(got[0]["level"], "ACTION");
    let text = text_of(&got[0]);
    assert!(
        text.starts_with("3 free slots while 140 ready units wait for 17 min: alpha 120, beta 20"),
        "{text}"
    );
    assert!(next_re("alpha next").is_match(&text), "{text}");
    assert_eq!(
        names(&with_keys(
            &rw,
            &[("idle_minutes", json!(17.0)), ("free", json!(0))]
        )),
        Vec::<Value>::new()
    );
    assert_eq!(
        names(&with_keys(
            &rw,
            &[("idle_minutes", json!(17.0)), ("ready", json!(0))]
        )),
        Vec::<Value>::new()
    );
}

fn with_keys(d: &Value, over: &[(&str, Value)]) -> Value {
    let mut d = d.clone();
    for (k, x) in over {
        d[*k] = x.clone();
    }
    d
}

// from tests/test_idle_work.py: ReadFile.test_bad_kinds_give_state_bad_and_zero_units
#[test]
fn read_file_bad_kinds_give_state_bad_and_zero_units() {
    let td = temp_data("t6-idle-readfile-bad");
    let up = iso(now0(), "aware");
    let ahead = iso(now0() + 301.0, "aware");
    let raws = [
        "{".to_string(),
        "[]".to_string(),
        format!("{{\"updated\": \"{up}\", \"ready_units\": true}}"),
        format!("{{\"updated\": \"{up}\", \"ready_units\": 1.0}}"),
        format!("{{\"updated\": \"{up}\", \"ready_units\": -2}}"),
        format!("{{\"updated\": \"{up}\", \"ready_units\": \"2\"}}"),
        "{\"updated\": \"nope\", \"ready_units\": 2}".to_string(),
        "{\"ready_units\": 2}".to_string(),
        "{\"updated\": 5, \"ready_units\": 2}".to_string(),
        format!("{{\"updated\": \"{ahead}\", \"ready_units\": 2}}"),
        format!("{{\"updated\": \"{up}\", \"ready_units\": 2, \"next\": []}}"),
        format!("{{\"updated\": \"{up}\", \"ready_units\": 2, \"ready_units\": 3}}"),
    ];
    for raw in raws {
        let p = td.root.join("alpha.json");
        fs::write(&p, &raw).unwrap();
        let rec = ready::read_file(&p, "alpha.json", now0(), 90.0);
        assert_eq!(
            (
                rec["state"].as_str(),
                rec["units"].as_i64(),
                rec["owner"].as_str()
            ),
            (Some("bad"), Some(0), Some("alpha")),
            "{raw}: {rec}"
        );
        assert!(
            rec["why"].as_str().is_some_and(|w| !w.is_empty()),
            "{raw}: {rec}"
        );
    }
}

// from tests/test_idle_work.py: ReadFile.test_good_and_stale
#[test]
fn read_file_good_and_stale() {
    let td = temp_data("t6-idle-readfile-good");
    let p = td.root.join("beta.json");
    fs::write(&p, dumps(&json!({"owner": "beta", "updated": iso(now0() - 30.0 * MIN, "aware"), "ready_units": 4})))
        .unwrap();
    let rec = ready::read_file(&p, "beta.json", now0(), 90.0);
    assert_eq!(
        (
            rec["state"].as_str(),
            rec["units"].as_i64(),
            num(&rec["age_min"]),
            rec["next"].as_str()
        ),
        (Some("ok"), Some(4), Some(30.0), Some(""))
    );
    let rec = ready::read_file(&p, "beta.json", now0(), 15.0);
    assert_eq!(
        (rec["state"].as_str(), rec["units"].as_i64()),
        (Some("stale"), Some(4))
    );
    fs::write(
        &p,
        dumps(&json!({"owner": "beta", "updated": iso(now0() + 300.0, "aware"), "ready_units": 4})),
    )
    .unwrap();
    assert_eq!(
        ready::read_file(&p, "beta.json", now0(), 90.0)["state"],
        "ok",
        "exactly 5 min ahead is good"
    );
}

// from tests/test_idle_work.py: ReadFile.test_over_64_kib
#[test]
fn read_file_over_64_kib() {
    let td = temp_data("t6-idle-readfile-big");
    let doc = dumps(&json!({"updated": iso(now0(), "aware"), "ready_units": 4}));
    let p = td.root.join("alpha.json");
    fs::write(&p, format!("{doc}{}", " ".repeat(65537 - doc.len()))).unwrap();
    let rec = ready::read_file(&p, "alpha.json", now0(), 90.0);
    assert_eq!(
        (rec["state"].as_str(), rec["units"].as_i64()),
        (Some("bad"), Some(0))
    );
}

// from tests/test_idle_work.py: ManyFiles.test_more_than_the_read_limit
#[test]
fn many_files_more_than_the_read_limit() {
    let mut b = good("t6-idle-many");
    for i in 0..ready::FILES_MAX + 2 {
        b.put(&format!("o{i:03}"), &[("ready_units", v(json!(1)))]);
    }
    b.tick();
    let rw = b.rw();
    assert_eq!(rw["ready"].as_u64(), Some(ready::FILES_MAX as u64));
    let got = b.stale();
    assert!(
        got.contains_key("READY_STALE:_more"),
        "reserved _ prefix: never an owner's stem: {got:?}"
    );
    assert_eq!(got["READY_STALE:_more"]["level"], "ATTENTION");
    let files: Vec<String> = b.owners_by_file().keys().cloned().collect();
    assert_eq!(files.len(), ready::FILES_MAX);
    for i in [ready::FILES_MAX, ready::FILES_MAX + 1] {
        assert!(
            !files.contains(&format!("o{i:03}.json")),
            "the files past the limit by name are left out"
        );
    }
    assert!(files.contains(&"o000.json".to_string()));
}

// from tests/test_idle_work.py: MoreBadFiles.test_more_bad_kinds
#[test]
fn more_bad_files_more_bad_kinds() {
    let mut b = good("t6-idle-morebad");
    let up = iso(b.t(), "aware");
    let kinds: Vec<(&str, Vec<u8>)> = vec![
        (
            "utf8.json",
            [
                b"{\"owner\": \"\xff\xfe\", \"updated\": \"".as_slice(),
                up.as_bytes(),
                b"\", \"ready_units\": 3}",
            ]
            .concat(),
        ),
        (
            "deep.json",
            format!(
                "{{\"updated\": \"{up}\", \"ready_units\": 3, \"x\": {}{}}}",
                "[".repeat(40),
                "]".repeat(40)
            )
            .into_bytes(),
        ),
        // valid, under 64 KiB
        (
            "deeper.json",
            format!(
                "{{\"updated\": \"{up}\", \"ready_units\": 3, \"x\": {}{}}}",
                "[".repeat(30000),
                "]".repeat(30000)
            )
            .into_bytes(),
        ),
        (
            "inf.json",
            format!("{{\"updated\": \"{up}\", \"ready_units\": Infinity}}").into_bytes(),
        ),
        (
            "nan.json",
            format!("{{\"updated\": \"{up}\", \"ready_units\": 3, \"x\": NaN}}").into_bytes(),
        ),
        (
            "neginf.json",
            format!("{{\"updated\": \"{up}\", \"ready_units\": 3, \"x\": -Infinity}}").into_bytes(),
        ),
        (
            "over.json",
            format!(
                "{{\"updated\": \"{up}\", \"ready_units\": {}}}",
                1_000_000_001u64
            )
            .into_bytes(),
        ),
    ];
    for (n, data) in &kinds {
        fs::write(b.ready.join(n), data).unwrap();
    }
    fs::write(
        b.ready.join("max.json"),
        format!(
            "{{\"updated\": \"{up}\", \"ready_units\": {}}}",
            1_000_000_000u64
        ),
    )
    .unwrap();
    b.tick();
    for (n, _) in &kinds {
        assert_eq!(
            b.state_of(n),
            Some(("bad".to_string(), 0)),
            "{n}: {:?}",
            b.state_of(n)
        );
    }
    assert_eq!(
        b.state_of("max.json"),
        Some(("ok".to_string(), 1_000_000_000)),
        "10**9 units is accepted"
    );
    assert_eq!(b.rw_ready(), Some(1_000_000_000));
    assert_eq!(b.stale().len(), kinds.len(), "{:?}", b.stale_keys());
}

// from tests/test_idle_work.py: MoreBadFiles.test_an_unlistable_folder
#[test]
fn more_bad_files_an_unlistable_folder() {
    if is_root() {
        eprintln!("skipped: root lists a mode-000 folder");
        return;
    }
    let mut b = good("t6-idle-unlistable");
    b.put("alpha", &[("ready_units", v(json!(5)))]);
    set_mode(&b.ready, 0);
    b.tick();
    b.advance(16.0 * MIN);
    let got = b.stale();
    set_mode(&b.ready, 0o700);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got.values().next().unwrap()["level"], "ATTENTION");
    assert_eq!(b.idle(), None, "nothing could be read: no ready work");
    assert_eq!(b.rw_ready(), Some(0));
    b.advance(MIN);
    assert_eq!(
        b.stale(),
        Map::new(),
        "it clears on the next tick once the folder lists"
    );
}

// from tests/test_idle_work.py: MoreBadFiles.test_two_files_with_one_owner_keep_separate_alerts
#[test]
fn more_bad_files_two_files_with_one_owner_keep_separate_alerts() {
    let mut b = good("t6-idle-oneowner");
    b.put(
        "alpha",
        &[
            ("owner", v(json!("alpha"))),
            ("updated", v(json!(iso(b.t() - 100.0 * MIN, "aware")))),
        ],
    );
    b.put(
        "beta",
        &[("owner", v(json!("alpha"))), ("ready_units", v(json!(-1)))],
    );
    b.tick();
    assert_eq!(b.stale().len(), 2, "{:?}", b.stale());
    b.t.add(MIN);
    b.put(
        "beta",
        &[("owner", v(json!("alpha"))), ("ready_units", v(json!(1)))],
    );
    b.tick();
    let got = b.stale();
    assert_eq!(
        got.len(),
        1,
        "the repaired file's alert clears; the stale one stays"
    );
    assert!(text_of(got.values().next().unwrap()).contains("alpha ready-work file is 101 min old"));
}

// from tests/test_idle_work.py: FleetStatus.test_fleet_validates_a_status_with_ready_work
#[test]
fn fleet_status_fleet_validates_a_status_with_ready_work() {
    let mut b = good("t6-idle-fleet");
    b.put("alpha", &[("ready_units", v(json!(7)))]);
    b.put_raw("beta", b"{"); // a bad-owner entry: units 0, age_min null
    b.tick();
    let st = b.status();
    let owners = b.owners_by_file();
    assert_eq!(
        (
            owners["beta.json"]["state"].as_str(),
            owners["beta.json"]["units"].as_i64()
        ),
        (Some("bad"), Some(0))
    );
    assert!(owners["beta.json"]["age_min"].is_null());
    let (id, url) = ("test-machine", "http://127.0.0.1:9/status.json");
    let got = api::fleet::validate_status(&st, id, 90, url, now0() + 1.0).unwrap();
    assert_eq!(got["ready_work"]["ready"], 7);
    let raw = dumps(&st);
    let strict = api::fleet::strict_json(raw.as_bytes());
    assert_eq!(
        api::fleet::validate_status(&strict, id, 90, url, now0() + 1.0).unwrap()["ready_work"]["free"],
        3
    );
    let mut bad: Value = serde_json::from_str(&raw).unwrap();
    bad["ready_work"]["owners"][0]["units"] = json!("7");
    assert!(api::fleet::validate_status(&bad, id, 90, url, now0() + 1.0).is_err());
}

// from tests/test_idle_work.py: ProfileType.test_not_a_string_is_a_profile_error
#[test]
fn profile_type_not_a_string_is_a_profile_error() {
    let b = good("t6-idle-profile-type");
    let text = read(&profile_file()).replacen(HEAD, &format!("{HEAD}ready_work_dir = 5\n"), 1);
    let p = b.td.root.join("profile-bad.toml");
    fs::write(&p, text).unwrap();
    assert_eq!(api::profile::load(&p).err().as_deref(), Some("E_PROFILE"));
}

// ------------------------------------------------------------------------------------------------ ready_work_owners
// Contract addendum (2026-11-06): listed owners are expected as <name>.json (by file stem); a missing one is
// READY_STALE:<name>. Coordinator rule: listed owners' files are looked at even past the FILES_MAX cap.

/// `Owners.owners(names)`.
fn owners(b: &Base, names: &[&str]) {
    b.set_profile(
        Some(&s(&b.td.root.join("ready"))),
        &format!("ready_work_owners = {}\n", dumps(&json!(names))),
    );
}

// from tests/test_idle_work.py: Owners.test_absent_or_empty_list_is_todays_rule
#[test]
fn owners_absent_or_empty_list_is_todays_rule() {
    let mut b = good("t6-idle-owners-empty");
    for names in [None, Some(Vec::<&str>::new())] {
        match &names {
            None => b.set_profile(Some(&s(&b.td.root.join("ready"))), ""),
            Some(n) => owners(&b, n),
        }
        b.put("alpha", &[("ready_units", v(json!(4)))]);
        b.sup = None;
        b.tick();
        assert_eq!(b.stale(), Map::new(), "{names:?}");
        assert_eq!(b.rw_ready(), Some(4), "{names:?}");
    }
}

// from tests/test_idle_work.py: Owners.test_a_missing_listed_file_alerts_and_clears_next_tick
#[test]
fn owners_a_missing_listed_file_alerts_and_clears_next_tick() {
    let mut b = good("t6-idle-owners-missing");
    owners(&b, &["alpha", "beta"]);
    b.put("alpha", &[("ready_units", v(json!(4)))]);
    b.start(false);
    b.sup().record_deletes_kicks();
    b.tick();
    let got = b.stale();
    assert_eq!(b.stale_keys(), vec!["READY_STALE:beta"], "{got:?}");
    assert_eq!(got["READY_STALE:beta"]["level"], "ATTENTION");
    assert_eq!(got["READY_STALE:beta"]["name"], "READY_WORK_STALE");
    assert_eq!(b.rw_ready(), Some(4), "a missing file counts 0 units");
    b.advance(20.0 * MIN);
    assert!(b.stale().contains_key("READY_STALE:beta"));
    b.put("beta", &[("ready_units", v(json!(3)))]);
    b.advance(MIN);
    assert_eq!(
        b.stale(),
        Map::new(),
        "it clears on the next tick once the file is present and good"
    );
    assert_eq!(b.rw_ready(), Some(7));
    // Python records os.kill/killpg, Pauser.pause and Trim._start; here the signals, the deletes kicks and the
    // trim commands (NOT-PORTED.md).
    assert_eq!(
        b.sup().signals_sent(),
        Vec::<(i64, String)>::new(),
        "a missing file never pauses or kills"
    );
    assert_eq!(b.sup().deletes_kicks(), 0, "a missing file never deletes");
    assert!(
        !b.sup()
            .commands_run()
            .iter()
            .any(|c| c.iter().any(|w| w.contains("cachetrim"))),
        "a missing file never trims"
    );
}

// from tests/test_idle_work.py: Owners.test_a_listed_owner_with_a_link_bad_or_stale_file_has_the_same_key
#[test]
fn owners_a_listed_owner_with_a_link_bad_or_stale_file_has_the_same_key() {
    let mut b = good("t6-idle-owners-kinds");
    owners(&b, &["beta"]);
    let outside = b.td.root.join("outside.json");
    fs::write(
        &outside,
        dumps(
            &json!({"owner": "beta", "updated": iso(b.t(), "aware"), "ready_units": 9,
                                      "next": "n"}),
        ),
    )
    .unwrap();
    for kind in ["link", "bad", "stale"] {
        let p = b.ready.join("beta.json");
        if lexists(&p) {
            fs::remove_file(&p).unwrap();
        }
        match kind {
            "link" => std::os::unix::fs::symlink(&outside, &p).unwrap(),
            "bad" => fs::write(&p, "{").unwrap(),
            _ => fs::write(
                &p,
                dumps(&json!({"updated": iso(b.t() - 200.0 * MIN, "aware"), "ready_units": 2})),
            )
            .unwrap(),
        }
        b.t.add(MIN);
        b.tick();
        let got = b.stale();
        assert_eq!(b.stale_keys(), vec!["READY_STALE:beta"], "{kind}: {got:?}");
        assert_eq!(got["READY_STALE:beta"]["level"], "ATTENTION", "{kind}");
        let want = if kind == "stale" { 2 } else { 0 };
        assert_eq!(b.rw_ready(), Some(want), "{kind}");
    }
}

// from tests/test_idle_work.py: Owners.test_a_listed_owner_is_seen_past_the_file_cap
#[test]
fn owners_a_listed_owner_is_seen_past_the_file_cap() {
    let mut b = good("t6-idle-owners-cap");
    for i in 0..70 {
        b.put(&format!("o{i:03}"), &[("ready_units", v(json!(1)))]);
    }
    b.put("zeta", &[("ready_units", v(json!(5)))]); // sorts after every o### file: past the cap by name
    owners(&b, &["zeta", "zmissing"]);
    b.tick();
    assert_eq!(
        b.state_of("zeta.json"),
        Some(("ok".to_string(), 5)),
        "a listed owner's file is looked at past the cap"
    );
    let got = b.stale();
    assert!(!got.contains_key("READY_STALE:zeta"), "{got:?}");
    assert!(got.contains_key("READY_STALE:zmissing"), "{got:?}");
    assert!(got.contains_key("READY_STALE:_more"), "{got:?}");
}

// from tests/test_idle_work.py: Owners.test_matching_is_by_file_stem_not_by_json_owner
#[test]
fn owners_matching_is_by_file_stem_not_by_json_owner() {
    let mut b = good("t6-idle-owners-stem");
    owners(&b, &["alpha"]);
    b.put(
        "beta",
        &[("owner", v(json!("alpha"))), ("ready_units", v(json!(6)))],
    ); // says alpha; its stem is beta
    b.tick();
    assert_eq!(
        b.stale_keys(),
        vec!["READY_STALE:alpha"],
        "alpha.json is missing"
    );
    assert_eq!(
        b.rw_ready(),
        Some(6),
        "beta.json still counts as an unlisted file"
    );
}

// from tests/test_idle_work.py: Owners.test_unlisted_files_still_count
#[test]
fn owners_unlisted_files_still_count() {
    let mut b = good("t6-idle-owners-unlisted");
    owners(&b, &["alpha"]);
    b.put("alpha", &[("ready_units", v(json!(1)))]);
    b.put("gamma", &[("ready_units", v(json!(9)))]);
    b.tick();
    assert_eq!(b.stale(), Map::new());
    assert_eq!(b.rw_ready(), Some(10));
}

/// `OwnersProfile.load(value)`: the profile with ready_work_dir "{data}/ready" and `ready_work_owners = <value>`.
fn load_owners(td: &TempData, value: &str) -> Result<Map<String, Value>, String> {
    let text = read(&profile_file()).replacen(
        HEAD,
        &format!("{HEAD}ready_work_dir = \"{{data}}/ready\"\nready_work_owners = {value}\n"),
        1,
    );
    let p = td.root.join("profile-owners.toml");
    fs::write(&p, text).unwrap();
    api::profile::load(&p)
}

// from tests/test_idle_work.py: OwnersProfile.test_good_lists
#[test]
fn owners_profile_good_lists() {
    let td = temp_data("t6-idle-owners-good");
    let sixty_four: Vec<String> = (0..64).map(|i| format!("n{i:02}")).collect();
    let lists: Vec<Vec<String>> = vec![
        vec![],
        vec!["alpha".into()],
        vec!["builder-a".into(), "b.2".into(), "C_3".into()],
        sixty_four,
    ];
    for names in lists {
        let got =
            load_owners(&td, &dumps(&json!(names))).unwrap_or_else(|e| panic!("{names:?}: {e}"));
        assert_eq!(
            got.get("ready_work_owners"),
            Some(&json!(names)),
            "{:?}",
            &names[..names.len().min(3)]
        );
    }
}

// from tests/test_idle_work.py: OwnersProfile.test_bad_lists_are_profile_errors
#[test]
fn owners_profile_bad_lists_are_profile_errors() {
    let td = temp_data("t6-idle-owners-bad");
    let n65: Vec<String> = (0..65).map(|i| format!("n{i:02}")).collect();
    let bad = [
        "\"alpha\"".to_string(),
        "5".into(),
        "true".into(),
        "[1]".into(),
        "[\"alpha\", 2]".into(),
        "[[\"alpha\"]]".into(),
        "[\"\"]".into(),
        "[\"-alpha\"]".into(),
        "[\"_more\"]".into(),
        "[\".hidden\"]".into(),
        "[\"a/b\"]".into(),
        "[\"a b\"]".into(),
        "[\"alpha.json/../x\"]".into(),
        "[\"alpha\", \"alpha\"]".into(),
        dumps(&json!(n65)),
        dumps(&json!(["x".repeat(65)])),
    ];
    for value in bad {
        let head: String = value.chars().take(40).collect();
        assert_eq!(
            load_owners(&td, &value).err().as_deref(),
            Some("E_PROFILE"),
            "{head}"
        );
    }
}

// from tests/test_idle_work.py: OwnersProfile.test_profile_schema_takes_the_list
#[test]
fn owners_profile_profile_schema_takes_the_list() {
    let td = temp_data("t6-idle-owners-schema");
    let prof = load_owners(&td, &dumps(&json!(["alpha", "beta"]))).unwrap();
    assert_eq!(
        schema::validate(&profile_doc(&prof), &schema::load("profile")),
        Vec::<String>::new()
    );
}

// ------------------------------------------------------------------------------------------------ re-check of 8e8f84d

/// `FolderLinkForms.setUp`: root/real with alpha.json (99 units) and the link root/lnk -> real.
fn folder_links(name: &str) -> Base {
    let b = good(name);
    let target = b.td.root.join("real");
    fs::create_dir_all(&target).unwrap();
    fs::write(
        target.join("alpha.json"),
        dumps(&json!({"owner": "alpha", "updated": iso(b.t(), "aware"),
                                                       "ready_units": 99, "next": "n"})),
    )
    .unwrap();
    std::os::unix::fs::symlink(&target, b.td.root.join("lnk")).unwrap();
    b
}

// from tests/test_idle_work.py: FolderLinkForms.test_link_with_slash_or_dot_is_not_a_folder
#[test]
fn folder_link_forms_link_with_slash_or_dot_is_not_a_folder() {
    let mut b = folder_links("t6-idle-links-forms");
    for form in ["lnk", "lnk/", "lnk/."] {
        for rel in ["alerts-state.json", "status.json"] {
            b.remove_data(rel);
        }
        b.set_profile(Some(&format!("{}/{form}", s(&b.td.root))), "");
        b.sup = None;
        b.tick();
        let got = b.stale();
        assert_eq!(
            b.stale_keys(),
            vec!["READY_STALE:_folder"],
            "{form}: {got:?}"
        );
        assert!(
            text_of(&got["READY_STALE:_folder"]).contains("is a link (links are not followed)"),
            "{form}"
        );
        let rw = b.rw();
        assert_eq!(rw.get("owners"), Some(&json!([])), "{form}");
        assert_eq!(
            rw.get("ready"),
            Some(&json!(0)),
            "{form}: the link's target is never read"
        );
    }
}

// from tests/test_idle_work.py: FolderLinkForms.test_a_real_folder_with_a_trailing_slash_works
#[test]
fn folder_link_forms_a_real_folder_with_a_trailing_slash_works() {
    let mut b = folder_links("t6-idle-links-slash");
    b.put("alpha", &[("ready_units", v(json!(4)))]);
    for form in ["/", "/./"] {
        b.set_profile(Some(&format!("{}{form}", s(&b.ready))), "");
        b.sup = None;
        b.tick();
        assert_eq!(b.stale(), Map::new(), "{form}");
        assert_eq!(b.rw_ready(), Some(4), "{form}");
    }
}

// from tests/test_idle_work.py: FolderLinkForms.test_a_relative_path_is_not_a_folder
#[test]
fn folder_link_forms_a_relative_path_is_not_a_folder() {
    let mut b = folder_links("t6-idle-links-relative");
    fs::create_dir_all(b.td.root.join("rel")).unwrap();
    b.set_profile(Some("rel"), "");
    b.tick();
    let got = b.stale();
    assert_eq!(b.stale_keys(), vec!["READY_STALE:_folder"], "{got:?}");
    assert!(text_of(&got["READY_STALE:_folder"]).contains("is not an absolute path"));
    assert_eq!(b.idle(), None);
}

// from tests/test_idle_work.py: WriteFailures.test_timer_and_errors_log_writes_fail_and_the_tick_finishes
#[test]
fn write_failures_timer_and_errors_log_writes_fail_and_the_tick_finishes() {
    let mut b = good("t6-idle-writefail");
    b.put("alpha", &[("ready_units", v(json!(8)))]);
    {
        let _w = faults::write_atomic_no_space(ready::STATE_NAME);
        let _a = faults::append_line_no_space("errors.log");
        b.tick();
        b.advance(16.0 * MIN);
    }
    assert_eq!(
        b.status()["heartbeat"]["tick"],
        17,
        "every tick ran to its end"
    );
    assert!(b.idle().is_some(), "the timer runs in memory");
}

// from tests/test_idle_work.py: ManyEntries.test_listed_owners_found_past_4096_entries
#[test]
fn many_entries_listed_owners_found_past_4096_entries() {
    let mut b = good("t6-idle-4096");
    for i in 0..4100 {
        fs::write(b.ready.join(format!("n{i:05}.txt")), "").unwrap();
    }
    b.put("zeta", &[("ready_units", v(json!(5)))]);
    owners(&b, &["zeta", "gone"]);
    b.tick();
    assert_eq!(b.state_of("zeta.json"), Some(("ok".to_string(), 5)));
    let got = b.stale();
    assert!(
        got.contains_key("READY_STALE:_more"),
        "the listing stops at 4,096 entries: {got:?}"
    );
    let more = text_of(&got["READY_STALE:_more"]);
    assert!(
        more.starts_with("the folder listing stopped after 4096 entries"),
        "{more}"
    );
    assert!(got.contains_key("READY_STALE:gone"));
    assert!(!got.contains_key("READY_STALE:zeta"));
}

// from tests/test_idle_work.py: MissingOwnerText.test_exact_text_and_status_schema
#[test]
fn missing_owner_text_exact_text_and_status_schema() {
    let mut b = good("t6-idle-missing-text");
    b.set_profile(
        Some(&s(&b.td.root.join("ready"))),
        "ready_work_owners = [\"beta\"]\n",
    );
    b.put("alpha", &[("ready_units", v(json!(2)))]);
    b.tick();
    let a = b.stale()["READY_STALE:beta"].clone();
    assert_eq!(
        text_of(&a),
        "ready-work file beta.json of listed owner beta is missing; its units count as 0"
    );
    let st = b.status();
    assert_eq!(b.state_of("beta.json"), Some(("missing".to_string(), 0)));
    let sch = schema::load("status");
    assert_eq!(schema::validate(&st, &sch), Vec::<String>::new());
    let mut bad = st.clone();
    for o in bad["ready_work"]["owners"].as_array_mut().unwrap() {
        if o["file"] == "beta.json" {
            o["state"] = json!("gone");
            break;
        }
    }
    assert!(
        !schema::validate(&bad, &sch).is_empty(),
        "the state enum is closed"
    );
}

/// `SCHEMA_LIMITS`: the repo's schema checker has uniqueItems and maxItems.
fn schema_limits() -> bool {
    !schema::validate(
        &json!(["a", "a"]),
        &json!({"type": "array", "uniqueItems": true}),
    )
    .is_empty()
        && !schema::validate(&json!(["a", "b"]), &json!({"type": "array", "maxItems": 1}))
            .is_empty()
}

// from tests/test_idle_work.py: OwnersSchema.test_profile_schema_rejects_duplicates_and_65_names
#[test]
fn owners_schema_profile_schema_rejects_duplicates_and_65_names() {
    if !schema_limits() {
        eprintln!("skipped: the repo's schema checker has no uniqueItems/maxItems (mmschema)");
        return;
    }
    let prop = schema::load("profile")["properties"]["ready_work_owners"].clone();
    assert_eq!(
        schema::validate(&json!(["alpha", "beta"]), &prop),
        Vec::<String>::new()
    );
    assert!(!schema::validate(&json!(["alpha", "alpha"]), &prop).is_empty());
    let n65: Vec<String> = (0..65).map(|i| format!("n{i:02}")).collect();
    assert!(!schema::validate(&json!(n65), &prop).is_empty());
}

// ------------------------------------------------------------------------------------------------ Addendum 2
// With listed owners, a set ready_work_dir that is missing or relative is not "feature off": READY_STALE:_folder and
// READY_STALE:<name> "is missing" (0 units) for every listed owner. With no listed owners a missing folder stays off.

fn profile_with(b: &Base, path: &str, names: &[&str]) {
    b.set_profile(
        Some(path),
        &format!("ready_work_owners = {}\n", dumps(&json!(names))),
    );
}

/// `ListedOwnersNeedTheFolder.check(want_folder_text)`.
fn check_listed(b: &Base, want_folder_text: &str) {
    let got = b.stale();
    assert_eq!(
        b.stale_keys(),
        vec![
            "READY_STALE:_folder",
            "READY_STALE:alpha",
            "READY_STALE:beta"
        ],
        "{got:?}"
    );
    assert!(
        text_of(&got["READY_STALE:_folder"]).contains(want_folder_text),
        "{}",
        text_of(&got["READY_STALE:_folder"])
    );
    for n in ["alpha", "beta"] {
        let a = &got[&format!("READY_STALE:{n}")];
        assert_eq!(a["level"], "ATTENTION");
        assert!(text_of(a).contains("is missing"), "{}", text_of(a));
    }
    let rw = b.rw();
    assert!(!rw.is_null(), "the feature is on");
    assert_eq!(rw["ready"], 0, "missing owners count 0 units");
    assert_eq!(b.idle(), None);
}

// from tests/test_idle_work.py: ListedOwnersNeedTheFolder.test_a_missing_folder_with_listed_owners
#[test]
fn listed_owners_need_the_folder_a_missing_folder_with_listed_owners() {
    let mut b = good("t6-idle-listed-missing");
    let missing = b.td.root.join("not-made-yet");
    profile_with(&b, &s(&missing), &["alpha", "beta"]);
    b.tick();
    check_listed(&b, "does not exist");
    b.advance(20.0 * MIN);
    check_listed(&b, "does not exist");
    fs::create_dir_all(&missing).unwrap();
    for n in ["alpha", "beta"] {
        fs::write(
            missing.join(format!("{n}.json")),
            dumps(&json!({"owner": n, "updated": iso(b.t() + MIN, "aware"),
                                                                   "ready_units": 2, "next": "n"})),
        )
        .unwrap();
    }
    b.advance(MIN);
    assert_eq!(
        b.stale(),
        Map::new(),
        "all clear on the next tick once the folder and files are there"
    );
    assert_eq!(b.rw_ready(), Some(4));
}

// from tests/test_idle_work.py: ListedOwnersNeedTheFolder.test_a_relative_folder_with_listed_owners
#[test]
fn listed_owners_need_the_folder_a_relative_folder_with_listed_owners() {
    let mut b = good("t6-idle-listed-relative");
    fs::create_dir_all(b.td.root.join("rel")).unwrap();
    profile_with(&b, "rel", &["alpha", "beta"]);
    b.tick();
    check_listed(&b, "is not an absolute path");
}

// from tests/test_idle_work.py: ListedOwnersNeedTheFolder.test_an_unset_folder_with_listed_owners_stays_off
#[test]
fn listed_owners_need_the_folder_an_unset_folder_with_listed_owners_stays_off() {
    let mut b = good("t6-idle-listed-unset");
    profile_with(&b, "", &["alpha", "beta"]);
    b.tick();
    b.advance(20.0 * MIN);
    assert_eq!((b.idle(), b.stale()), (None, Map::new()));
    assert!(b.status().get("ready_work").is_none());
}

// from tests/test_idle_work.py: ListedOwnersNeedTheFolder.test_a_missing_folder_without_listed_owners_stays_off
#[test]
fn listed_owners_need_the_folder_a_missing_folder_without_listed_owners_stays_off() {
    let mut b = good("t6-idle-listed-none");
    let missing = s(&b.td.root.join("not-made-yet"));
    for names in [None, Some(Vec::<&str>::new())] {
        match &names {
            None => b.set_profile(Some(&missing), ""),
            Some(n) => profile_with(&b, &missing, n),
        }
        b.sup = None;
        b.tick();
        b.advance(20.0 * MIN);
        assert_eq!((b.idle(), b.stale()), (None, Map::new()), "{names:?}");
        assert!(b.status().get("ready_work").is_none(), "{names:?}");
    }
}
