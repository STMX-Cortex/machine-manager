// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_pools.py (multiple pools: core/mmadapters.py, adapters/ad_ci_github.py; crate mm-adapters,
//! C9; placement: mmplace; the profile schema: mmschema).
//!
//! Each test runs in a TempData child run (`data_test!`). Python replaces `ad_ci_github.gh_run` with a failing mock;
//! here the TempData fake gh fails every call and logs it. Python replaces `Pool.guard`; here `MM_GUARD` names a
//! fake guard script (the adapter runs MM_GUARD when it is set). NOT-PORTED.md lists the Supervisor tests and the
//! ones that replace `read_all`.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_ext::{TempData, data_test, now};
use serde_json::{Map, Value, json};

/// The adapter: the only place that names the mm-adapters (and placement, schema) API. Unwired functions panic.
mod api {
    use mm_adapters::PoolAdapter;
    use mm_base::{MmError, Settings};
    use serde_json::{Map, Value, json};
    use std::path::PathBuf;

    fn opt(read: &Value) -> Option<&Value> {
        (!read.is_null()).then_some(read)
    }

    /// `ad_ci_github.CACHE_BYTES`.
    pub const CACHE_BYTES: usize = 2 << 20;

    /// One pool adapter (`ad_ci_github.Pool`). `read` arguments are a snapshot dict or Null (None).
    #[derive(Debug)]
    pub struct Pool(PoolAdapter);

    impl Pool {
        pub fn id(&self) -> String {
            self.0.id().to_string()
        }
        pub fn scoped(&self) -> bool {
            self.0.scoped()
        }
        pub fn cache_file(&self) -> PathBuf {
            self.0.cache_file().unwrap()
        }
        pub fn watch_file(&self) -> PathBuf {
            self.0.watch_file().unwrap()
        }
        /// `load_cache()`: the dict or Null.
        pub fn load_cache(&self) -> Value {
            self.0.load_cache().unwrap_or(Value::Null)
        }
        /// `load_watch()`: the dict.
        pub fn load_watch(&self) -> Value {
            match &self.0 {
                PoolAdapter::Github(p) => Value::Object(p.load_watch()),
                PoolAdapter::Generic(_) => panic!("load_watch: not a GitHub pool"),
            }
        }
        /// `settings(s)`: the pool's view of the settings.
        pub fn settings(&self, s: &Settings) -> Settings {
            self.0.settings(s)
        }
        /// `minutes_left(s, now)`: (minutes or None, why).
        pub fn minutes_left(&self, s: &Settings, now: f64) -> (Option<f64>, String) {
            match &self.0 {
                PoolAdapter::Github(p) => {
                    let (m, why) = p
                        .minutes_left(&mm_adapters::exec::SystemRunner, s, now)
                        .unwrap();
                    (m.map(|v| v.as_f64().unwrap()), why)
                }
                PoolAdapter::Generic(_) => panic!("minutes_left: not a GitHub pool"),
            }
        }
        /// `status(read, s, now)`.
        pub fn status(&self, read: &Value, s: &Settings, now: f64) -> Value {
            self.0.status(opt(read), s, now, &[]).unwrap()
        }
        /// `resources(read, s, now)`.
        pub fn resources(&self, read: &Value, s: &Settings, now: f64) -> Vec<Value> {
            self.0.resources(opt(read), s, now).unwrap()
        }
        /// `conditions(read, s, now, mmalerts._c, owner)`: each condition as its dict.
        pub fn conditions(&self, read: &Value, s: &Settings, now: f64, owner: &str) -> Vec<Value> {
            self.0
                .conditions(opt(read), s, now, owner)
                .unwrap()
                .into_iter()
                .map(|c| {
                    json!({"key": c.key, "name": c.name, "level": c.level, "text": c.text, "value": c.value,
                           "band": c.band, "worse": c.worse, "command": c.command, "investigate": c.investigate})
                })
                .collect()
        }
        pub fn good_keys(&self, read: &Value) -> Vec<String> {
            self.0.good_keys(opt(read))
        }
        pub fn owns(&self, key: &str) -> bool {
            self.0.owns(key)
        }
    }

    /// `ad_ci_github.pools(profile)` (through the registry).
    pub fn pools(profile: &Map<String, Value>) -> Result<Vec<Pool>, MmError> {
        mm_adapters::pools(profile).map(|v| v.into_iter().map(Pool).collect())
    }

    /// `ad_ci_github.pool(profile)`.
    pub fn pool(profile: &Map<String, Value>) -> Result<Option<Pool>, MmError> {
        mm_adapters::pool(profile).map(|p| p.map(Pool))
    }

    /// `ad_ci_github.watch_file(pool_id)`.
    pub fn watch_file(pool_id: Option<&str>) -> PathBuf {
        mm_adapters::ci_github::watch_file(pool_id).unwrap()
    }

    /// `mmplace.place(req, s, profile, pool=pools, now=now)`: the placement record.
    pub fn place(
        req: &Value,
        s: &Settings,
        profile: &Map<String, Value>,
        pools: &[Pool],
        now: f64,
    ) -> Value {
        // mm::place reads the clock itself; the tests pass time.time(), so `now` is the same moment.
        let _ = now;
        let req = req.as_object().expect("a request dict");
        let adapters: Vec<PoolAdapter> = pools.iter().map(|p| p.0.clone()).collect();
        match mm::place::place(req, s, profile, None, &adapters) {
            Ok(rec) => Value::Object(rec),
            Err(e) => panic!("mmplace.place raised {}: {}", e.code, e.what),
        }
    }

    /// `mmschema.validate(doc, mmschema.load(name))`: the problems.
    pub fn schema_validate(doc: &Value, name: &str) -> Vec<String> {
        let schema =
            mm_alerts::schema::load_from(&mm_tests_ext::code_dir().join("schemas"), name).unwrap();
        mm_alerts::schema::validate(doc, &schema).unwrap()
    }
}

/// `reading(now, used, gross)`.
fn reading(now: f64, used: i64, gross: i64) -> Value {
    json!({"time": now, "errors": {}, "billing": {"minutes": used, "gross": gross},
           "runs": {"in_progress": 1, "queued": 2}, "watched": {}})
}

/// `config(ident, **over)`: the profile's [ci] without pool_id, with id and the overrides.
fn config(t: &TempData, ident: &str, over: &[(&str, Value)]) -> Value {
    let mut cfg = t.profile()["ci"].as_object().unwrap().clone();
    cfg.remove("pool_id");
    cfg.insert("id".into(), json!(ident));
    for (k, v) in over {
        cfg.insert(k.to_string(), v.clone());
    }
    Value::Object(cfg)
}

/// `profile_pools(*configs)`: [ci] emptied, [[pools]] = configs (default: one and two).
fn profile_pools(t: &TempData, configs: Option<Vec<Value>>) -> Map<String, Value> {
    let mut p = t.profile();
    p.insert("ci".into(), json!({}));
    let configs = configs.unwrap_or_else(|| vec![config(t, "one", &[]), config(t, "two", &[])]);
    p.insert("pools".into(), Value::Array(configs));
    p
}

fn adapters(t: &TempData, configs: Option<Vec<Value>>) -> Vec<api::Pool> {
    api::pools(&profile_pools(t, configs)).unwrap()
}

fn write_read(t: &TempData, pool: &api::Pool, now: f64, used: i64, gross: i64) -> Value {
    let data = reading(now, used, gross);
    t.write(&pool.cache_file(), &data.to_string());
    data
}

/// `status(state)`: the machine's status.json.
fn status(t: &TempData, now: f64, state: &str) {
    let doc =
        json!({"time": now, "state": state, "reasons": ["busy"], "readings": {"free_pct": 30}});
    t.write(&t.path(&["status.json"]), &doc.to_string());
}

fn included(t: &TempData) -> f64 {
    t.s().num("github.included_minutes").unwrap()
}

data_test!(
    /// test_pools.py Pools.test_future_github_cache_is_unknown_and_does_not_supply_budget
    future_github_cache_is_unknown_and_does_not_supply_budget,
    |t| {
        t.queue_dir(3);
        let now = now();
        let pool = &adapters(&t, None)[0];
        let future = reading(now + 3600.0, 100, 0);
        t.write(&pool.cache_file(), &future.to_string());
        assert_eq!(pool.minutes_left(&t.s(), now).0, None);
        assert_eq!(t.gh_calls().len(), 1, "one gh call: {:?}", t.gh_calls());
        assert_eq!(pool.status(&future, &t.s(), now)["state"], "UNKNOWN");
        assert_eq!(pool.resources(&future, &t.s(), now)[0]["state"], "UNKNOWN");
        let found = pool.conditions(&future, &t.s(), now, "owner");
        assert!(found.iter().any(|c| c["name"] == "SOURCE_STALE"), "{found:?}");
        let skewed = reading(now + 5.0, 100, 0);
        t.write(&pool.cache_file(), &skewed.to_string());
        assert_eq!(pool.minutes_left(&t.s(), now).0, Some(included(&t) - 100.0));
    }
);

data_test!(
    /// test_pools.py Pools.test_config_normalization_and_schema
    config_normalization_and_schema,
    |t| {
        t.queue_dir(3);
        let cfg = config(&t, "build-a", &[("reserve_minutes", json!(42)), ("included_minutes", json!(500))]);
        let p = profile_pools(&t, Some(vec![cfg]));
        let raw: Map<String, Value> =
            p.iter().filter(|(k, _)| !k.starts_with('_') && *k != "ci").map(|(k, v)| (k.clone(), v.clone())).collect();
        assert_eq!(api::schema_validate(&Value::Object(raw), "profile"), Vec::<String>::new());
        let pools = api::pools(&p).unwrap();
        assert_eq!(pools.iter().map(api::Pool::id).collect::<Vec<_>>(), vec!["build-a"]);
        let ps = pools[0].settings(&t.s());
        assert_eq!(ps.num("github.reserve_minutes").unwrap(), 42.0);
        assert_eq!(ps.num("github.included_minutes").unwrap(), 500.0);
        assert_eq!(api::pool(&p).unwrap().unwrap().id(), "build-a");
    }
);

data_test!(
    /// test_pools.py Pools.test_invalid_or_ambiguous_config_refuses_before_workers. The NaN and infinity cases are
    /// not JSON values (NOT-PORTED.md).
    invalid_or_ambiguous_config_refuses_before_workers,
    |t| {
        t.queue_dir(3);
        let c = |id: &str, over: &[(&str, Value)]| config(&t, id, over);
        let cases: Vec<Value> = vec![
            json!([c("same", &[]), c("same", &[])]),
            json!([c("Build", &[]), c("build", &[])]),
            json!([c("../outside", &[])]),
            json!([c("has:colon", &[])]),
            json!([c("bad", &[("reserve_minutes", json!(-1))])]),
            json!([{"id": "missing", "adapter": "github-gh"}]),
            json!({"id": "not-a-list"}),
        ];
        for configs in cases {
            let mut p = profile_pools(&t, None);
            p.insert("pools".into(), configs.clone());
            let e = api::pools(&p).err().unwrap_or_else(|| panic!("accepted: {configs}"));
            assert_eq!(e.code, "E_PROFILE", "{configs}");
        }
        let mut p = profile_pools(&t, None);
        p.insert("ci".into(), t.profile()["ci"].clone());
        assert!(api::pools(&p).is_err());
    }
);

data_test!(
    /// test_pools.py Pools.test_legacy_paths_and_keys_stay_unchanged
    legacy_paths_and_keys_stay_unchanged,
    |t| {
        t.queue_dir(3);
        let now = now();
        let pool = api::pool(&t.profile()).unwrap().unwrap();
        assert!(!pool.scoped());
        assert_eq!(pool.cache_file(), t.path(&["state", "github.json"]));
        assert_eq!(pool.watch_file(), api::watch_file(None));
        assert_eq!(pool.watch_file(), t.path(&["state", "gh-watch.json"]));
        assert_eq!(
            pool.good_keys(&reading(now, 100, 0)),
            vec!["SOURCE_STALE:gh", "SOURCE_STALE:gh-runs", "SOURCE_STALE:gh-billing"]
        );
        assert!(pool.owns("GUARD"));
    }
);

data_test!(
    /// test_pools.py Pools.test_pool_budgets_snapshots_alert_keys_and_resources_are_isolated
    pool_budgets_snapshots_alert_keys_and_resources_are_isolated,
    |t| {
        t.queue_dir(3);
        let now = now();
        let pools = adapters(
            &t,
            Some(vec![
                config(&t, "one", &[("included_minutes", json!(500)), ("reserve_minutes", json!(40))]),
                config(&t, "two", &[("included_minutes", json!(900)), ("reserve_minutes", json!(80))]),
            ]),
        );
        let (first, second) = (&pools[0], &pools[1]);
        let a = write_read(&t, first, now, 100, 1);
        let b = write_read(&t, second, now, 200, 0);
        assert_eq!(first.minutes_left(&t.s(), now).0, Some(400.0));
        assert_eq!(second.minutes_left(&t.s(), now).0, Some(700.0));
        let cond = first.conditions(&a, &t.s(), now, "owner");
        let keys: Vec<&str> = cond.iter().map(|c| c["key"].as_str().unwrap()).collect();
        assert!(keys.contains(&"POOL:one:GUARD"), "{keys:?}");
        assert!(keys.iter().all(|k| first.owns(k) && !second.owns(k)), "{keys:?}");
        assert!(!first.owns("GUARD_KILL"));
        assert_eq!(first.good_keys(&a)[0], "POOL:one:SOURCE_STALE:gh");
        let mut rows = first.resources(&a, &t.s(), now);
        rows.extend(second.resources(&b, &t.s(), now));
        let got: Vec<(Value, Value)> = rows.iter().map(|x| (x["id"].clone(), x["capacity"]["reserve"].clone())).collect();
        assert_eq!(got, vec![(json!("one"), json!(40)), (json!("two"), json!(80))]);
    }
);

/// A fake guard: the first call refuses, every later one fits; each call is one line in guard-calls.log.
const GUARD_SCRIPT: &str = "#!/bin/sh\nd=$(dirname \"$0\")\necho \"$*\" >> \"$d/guard-calls.log\"\n\
n=$(wc -l < \"$d/guard-calls.log\")\nif [ \"$n\" -le 1 ]; then echo refused; exit 1; fi\necho fits\nexit 0\n";

data_test!(
    /// test_pools.py Pools.test_placement_tries_next_guard_and_prints_only_selected_pool_commands. Python patches
    /// Pool.guard to refuse pool one; here MM_GUARD refuses its first call.
    placement_tries_next_guard_and_prints_only_selected_pool_commands,
    env = [("MM_GUARD", "{root}/guard")],
    |t| {
        t.queue_dir(3);
        t.script("guard", GUARD_SCRIPT);
        let now = now();
        let pools = adapters(&t, None);
        for p in &pools {
            write_read(&t, p, now, 100, 0);
        }
        status(&t, now, "RED");
        let req = json!({"kind": "go-test", "shards": 1, "sha": "abcd"});
        let rec = api::place(&req, &t.s(), &profile_pools(&t, None), &pools, now);
        let calls = std::fs::read_to_string(t.root.join("guard-calls.log")).unwrap();
        assert_eq!(calls.lines().count(), 2, "{calls}");
        assert_eq!((rec["place"].clone(), rec["candidate"].clone()), (json!("POOL"), json!("two")));
        let cmds = rec["commands"].as_array().unwrap();
        assert!(cmds.last().unwrap().as_str().unwrap().ends_with("--pool two"), "{cmds:?}");
    }
);

data_test!(
    /// test_pools.py Pools.test_pool_reserve_and_active_stop_do_not_block_the_other_pool (guard: /usr/bin/true)
    pool_reserve_and_active_stop_do_not_block_the_other_pool,
    env = [("MM_GUARD", "/usr/bin/true")],
    |t| {
        t.queue_dir(3);
        let now = now();
        let pools = adapters(
            &t,
            Some(vec![
                config(&t, "one", &[("reserve_minutes", json!(2900))]),
                config(&t, "two", &[("reserve_minutes", json!(5))]),
            ]),
        );
        for p in &pools {
            write_read(&t, p, now, 100, 0);
        }
        status(&t, now, "RED");
        let rec = api::place(&json!({"kind": "go-test", "shards": 1}), &t.s(), &profile_pools(&t, None), &pools, now);
        assert_eq!(rec["candidate"], "two");
        let active = json!({"active": {"POOL:one:GUARD": {"name": "GUARD_STOP"}}});
        t.write(&t.path(&["alerts-state.json"]), &active.to_string());
        let pools = adapters(&t, None);
        let rec = api::place(&json!({"kind": "go-test"}), &t.s(), &profile_pools(&t, None), &pools, now);
        assert_eq!(rec["candidate"], "two");
    }
);

data_test!(
    /// test_pools.py Pools.test_malformed_billing_cache_does_not_block_placement_on_other_pool
    malformed_billing_cache_does_not_block_placement_on_other_pool,
    env = [("MM_GUARD", "/usr/bin/true")],
    |t| {
        t.queue_dir(3);
        let now = now();
        let pools = adapters(&t, None);
        write_read(&t, &pools[1], now, 100, 0);
        let mut bad = reading(now, 100, 0);
        bad["time"] = json!("broken");
        t.write(&pools[0].cache_file(), &bad.to_string());
        status(&t, now, "RED");
        let rec = api::place(&json!({"kind": "go-test", "shards": 1}), &t.s(), &profile_pools(&t, None), &pools, now);
        assert_eq!((rec["place"].clone(), rec["candidate"].clone()), (json!("POOL"), json!("two")));
    }
);

fn deep() -> Vec<u8> {
    let mut v = b"{\"nested\":".to_vec();
    v.extend(std::iter::repeat_n(b'[', 2000));
    v.push(b'0');
    v.extend(std::iter::repeat_n(b']', 2000));
    v.push(b'}');
    v
}

data_test!(
    /// test_pools.py Pools.test_deep_or_oversized_pool_cache_is_unavailable_without_blocking_other_placement
    deep_or_oversized_pool_cache_is_unavailable_without_blocking_other_placement,
    env = [("MM_GUARD", "/usr/bin/true")],
    |t| {
        t.queue_dir(3);
        let now = now();
        let pools = adapters(&t, None);
        write_read(&t, &pools[1], now, 100, 0);
        status(&t, now, "RED");
        let invalid: Vec<Vec<u8>> = vec![
            deep(),
            vec![b' '; api::CACHE_BYTES + 1],
            br#"{"time":1,"time":2}"#.to_vec(),
            br#"{"time":NaN}"#.to_vec(),
            b"\xff".to_vec(),
        ];
        for raw in invalid {
            let f = pools[0].cache_file();
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(&f, &raw).unwrap();
            let what = String::from_utf8_lossy(&raw[..raw.len().min(40)]).into_owned();
            assert_eq!(pools[0].load_cache(), Value::Null, "{what}");
            assert_eq!(
                pools[0].status(&pools[0].load_cache(), &t.s(), now)["state"],
                "UNKNOWN",
                "{what}"
            );
            let rec = api::place(
                &json!({"kind": "go-test", "shards": 1}),
                &t.s(),
                &profile_pools(&t, None),
                &pools,
                now,
            );
            assert_eq!(
                (rec["place"].clone(), rec["candidate"].clone()),
                (json!("POOL"), json!("two")),
                "{what}"
            );
        }
    }
);

data_test!(
    /// test_pools.py Pools.test_deep_watch_cache_recovers_without_breaking_the_pool_read: the load_watch half. The
    /// job half replaces read_all (NOT-PORTED.md).
    deep_watch_cache_loads_as_empty,
    |t| {
        t.queue_dir(3);
        let pool = &adapters(&t, None)[0];
        let path = pool.watch_file();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, deep()).unwrap();
        assert_eq!(pool.load_watch(), json!({}));
    }
);
