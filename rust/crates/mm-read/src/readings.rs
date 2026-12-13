// SPDX-License-Identifier: Apache-2.0
//! `mmread`'s readings: the fast sample from the backend, the macOS command cross-check, disk space.

use mm_base::py::fmt_f;
use mm_plat::Plat;
use serde_json::{Map, Value};

use crate::parse::{parse_loadavg, parse_memory_pressure, parse_swapusage, parse_vm_stat};
use crate::{Runner, opt_num};

fn diffs(prev: Option<&[i64]>, cur: Option<&[i64]>) -> Option<(Vec<i64>, i64)> {
    let (prev, cur) = (
        prev.filter(|p| !p.is_empty())?,
        cur.filter(|c| !c.is_empty())?,
    );
    let d: Vec<i64> = cur
        .iter()
        .zip(prev.iter())
        .map(|(c, p)| c.saturating_sub(*p))
        .collect();
    let total = d.iter().fold(0i64, |a, v| a.saturating_add(*v));
    Some((d, total))
}

/// `sys_pct(prev, cur)`: system CPU % between two `cpu_ticks()` readings (top's "sys").
pub fn sys_pct(prev: Option<&[i64]>, cur: Option<&[i64]>) -> Option<f64> {
    let (d, total) = diffs(prev, cur)?;
    if total <= 0 {
        return None;
    }
    Some(*d.get(1)? as f64 * 100.0 / total as f64)
}

/// `cpu_pct(prev, cur)`: all-CPU busy %: 100 minus the idle share (the third value on every backend).
pub fn cpu_pct(prev: Option<&[i64]>, cur: Option<&[i64]>) -> Option<f64> {
    let (d, total) = diffs(prev, cur)?;
    if total <= 0 {
        return None;
    }
    Some(100.0 - *d.get(2)? as f64 * 100.0 / total as f64)
}

/// `memory_sample(t, prev_ticks)`: one fast sample and its CPU ticks. Keys: t, the backend's memory part, load1,
/// load5, sys_pct, cpu_pct.
pub fn memory_sample(
    plat: &dyn Plat,
    t: Value,
    prev_ticks: Option<&[i64]>,
) -> (Map<String, Value>, Option<Vec<i64>>) {
    let mut s = Map::new();
    s.insert("t".into(), t);
    for (k, v) in plat.memory_readings() {
        s.insert(k, v);
    }
    let load = mm_sys::loadavg();
    s.insert("load1".into(), opt_num(load.map(|l| l[0])));
    s.insert("load5".into(), opt_num(load.map(|l| l[1])));
    let ticks = plat.cpu_ticks();
    s.insert(
        "sys_pct".into(),
        opt_num(sys_pct(prev_ticks, ticks.as_deref())),
    );
    s.insert(
        "cpu_pct".into(),
        opt_num(cpu_pct(prev_ticks, ticks.as_deref())),
    );
    (s, ticks)
}

fn argv(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_string()).collect()
}

/// `command_readings()`: the same facts from the macOS commands (memory_pressure, sysctl vm.swapusage, vm_stat,
/// sysctl vm.loadavg); empty where the platform has no such commands.
pub fn command_readings(plat: &dyn Plat, runner: &dyn Runner) -> Map<String, Value> {
    let mut out = Map::new();
    if !plat.command_readings() {
        return out;
    }
    let (rc, t) = runner.run(&argv(&["/usr/bin/memory_pressure", "-Q"]), 20.0);
    out.insert(
        "free_pct".into(),
        opt_num(if rc == Some(0) {
            parse_memory_pressure(&t)
        } else {
            None
        }),
    );
    let (rc, t) = runner.run(&argv(&["/usr/sbin/sysctl", "vm.swapusage"]), 10.0);
    let su = if rc == Some(0) {
        parse_swapusage(&t)
    } else {
        None
    };
    out.insert("swap_total_mb".into(), opt_num(su.map(|s| s.0)));
    out.insert("swap_used_mb".into(), opt_num(su.map(|s| s.1)));
    let (rc, t) = runner.run(&argv(&["/usr/bin/vm_stat"]), 10.0);
    let d = if rc == Some(0) {
        parse_vm_stat(&t)
    } else {
        Map::new()
    };
    let comp = match (
        d.get("Pages occupied by compressor")
            .and_then(Value::as_i64),
        d.get("page_size").and_then(Value::as_i64),
    ) {
        (Some(pages), Some(size)) => {
            Some(i128::from(pages).saturating_mul(i128::from(size)) as f64 / 1_048_576.0) // exact: two i64 fit
        }
        _ => None,
    };
    out.insert("comp_mb".into(), opt_num(comp));
    let (rc, t) = runner.run(&argv(&["/usr/sbin/sysctl", "vm.loadavg"]), 10.0);
    let la = if rc == Some(0) {
        parse_loadavg(&t)
    } else {
        None
    };
    out.insert("load1".into(), opt_num(la.map(|l| l.0)));
    out.insert("load5".into(), opt_num(la.map(|l| l.1)));
    out
}

/// `CHECK_LIMITS`' keys, in order.
pub const CHECK_KEYS: [&str; 5] = [
    "free_pct",
    "swap_total_mb",
    "swap_used_mb",
    "comp_mb",
    "load5",
];

/// `CHECK_LIMITS[key](cmd)`: the largest gap between a fast reading and its command that is still the same fact.
pub fn check_limit(key: &str, cmd: &Map<String, Value>) -> f64 {
    let or0 = |k: &str| {
        cmd.get(k)
            .and_then(Value::as_f64)
            .filter(|v| *v != 0.0)
            .unwrap_or(0.0)
    };
    match key {
        "swap_used_mb" => (0.01 * or0("swap_total_mb")).max(1.0),
        "comp_mb" => (0.01 * or0("comp_mb")).max(4.0),
        _ => 1.0,
    }
}

/// `compare_readings(fast, cmd)`, pure: the keys whose fast value differs from the command value beyond the limit
/// (a missing fast value counts; a missing command value is skipped).
pub fn compare_readings(fast: &Map<String, Value>, cmd: &Map<String, Value>) -> Vec<String> {
    let mut bad = Vec::new();
    for k in CHECK_KEYS {
        let Some(b) = cmd.get(k).filter(|v| !v.is_null()).and_then(Value::as_f64) else {
            continue; // the command failed: nothing to compare
        };
        let a = fast.get(k).and_then(Value::as_f64);
        let differs = a.is_none_or(|a| (a - b).abs() > check_limit(k, cmd));
        if differs {
            let fast_text = a.map_or_else(|| "none".to_string(), |a| fmt_f(a, 1));
            bad.push(format!("{k} fast={fast_text} command={}", fmt_f(b, 1)));
        }
    }
    bad
}

/// `check_readings(t)`: one fast sample against the commands: (problems, fast, cmd).
pub fn check_readings(
    plat: &dyn Plat,
    runner: &dyn Runner,
    t: Value,
) -> (Vec<String>, Map<String, Value>, Map<String, Value>) {
    let (fast, _) = memory_sample(plat, t, None);
    let cmd = command_readings(plat, runner);
    (compare_readings(&fast, &cmd), fast, cmd)
}

/// `command_sample(t, prev_ticks)`: the fallback sampler: the commands' values over the fast sample.
pub fn command_sample(
    plat: &dyn Plat,
    runner: &dyn Runner,
    t: Value,
    prev_ticks: Option<&[i64]>,
) -> (Map<String, Value>, Option<Vec<i64>>) {
    let (mut s, ticks) = memory_sample(plat, t, prev_ticks);
    for (k, v) in command_readings(plat, runner) {
        if !v.is_null() {
            s.insert(k, v);
        }
    }
    (s, ticks)
}

fn statvfs_gb(
    plat: &dyn Plat,
    volume: Option<&str>,
    pick: impl Fn(&rustix::fs::StatVfs) -> u64,
) -> Option<f64> {
    let volume = volume
        .filter(|v| !v.is_empty())
        .unwrap_or(plat.data_volume());
    let st = rustix::fs::statvfs(volume).ok()?;
    Some(u128::from(pick(&st)).saturating_mul(u128::from(st.f_frsize)) as f64 / 1e9) // exact: two u64 fit
}

/// `disk_free_gb(volume)`: free GB (10^9 bytes) for an unprivileged user (default: the data volume).
pub fn disk_free_gb(plat: &dyn Plat, volume: Option<&str>) -> Option<f64> {
    statvfs_gb(plat, volume, |st| st.f_bavail)
}

/// `disk_total_gb(volume)`: total GB (10^9 bytes) of the volume (default: the data volume).
pub fn disk_total_gb(plat: &dyn Plat, volume: Option<&str>) -> Option<f64> {
    statvfs_gb(plat, volume, |st| st.f_blocks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Canned;
    impl Runner for Canned {
        fn run(&self, argv: &[String], _timeout: f64) -> (Option<i32>, String) {
            let a: Vec<&str> = argv.iter().map(String::as_str).collect();
            let out = match a.as_slice() {
                ["/usr/bin/memory_pressure", "-Q"] => "System-wide memory free percentage: 70%\n",
                ["/usr/sbin/sysctl", "vm.swapusage"] => {
                    "vm.swapusage: total = 2048.00M  used = 512.00M  free = 1536.00M\n"
                }
                ["/usr/bin/vm_stat"] => {
                    "Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPages occupied by compressor: 64000.\n"
                }
                ["/usr/sbin/sysctl", "vm.loadavg"] => "vm.loadavg: { 1.50 2.25 3.00 }\n",
                _ => return (None, String::new()),
            };
            (Some(0), out.to_string())
        }
    }

    #[test]
    fn cpu_shares() {
        let a = [100, 100, 800, 0, 0, 0, 0, 0];
        let b = [150, 150, 850, 0, 50, 0, 0, 0];
        assert_eq!(sys_pct(Some(&a), Some(&b)), Some(25.0));
        assert_eq!(cpu_pct(Some(&a), Some(&b)), Some(75.0));
        assert_eq!(sys_pct(None, Some(&b)), None);
        assert_eq!(sys_pct(Some(&[]), Some(&b)), None);
        assert_eq!(sys_pct(Some(&b), Some(&b)), None);
    }

    #[test]
    fn command_readings_and_compare() {
        let darwin = mm_plat::backend_for(mm_plat::Platform::Darwin);
        let cmd = command_readings(darwin, &Canned);
        assert_eq!(
            Value::Object(cmd.clone()),
            json!({"free_pct": 70.0, "swap_total_mb": 2048.0, "swap_used_mb": 512.0, "comp_mb": 1000.0, "load1": 1.5, "load5": 2.25})
        );
        let linux = mm_plat::backend_for(mm_plat::Platform::Linux);
        assert!(command_readings(linux, &Canned).is_empty());
        let mut fast = cmd.clone();
        fast.insert("free_pct".into(), json!(72));
        fast.insert("comp_mb".into(), json!(1011.0));
        fast.insert("swap_used_mb".into(), Value::Null);
        assert_eq!(
            compare_readings(&fast, &cmd),
            [
                "free_pct fast=72.0 command=70.0",
                "swap_used_mb fast=none command=512.0",
                "comp_mb fast=1011.0 command=1000.0"
            ]
        );
        let (s, _) = command_sample(darwin, &Canned, json!(5), None);
        assert_eq!(s.get("free_pct"), Some(&json!(70.0)));
        assert_eq!(s.keys().next().map(String::as_str), Some("t"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn live_sample_and_disk() {
        let d = mm_plat::backend_for(mm_plat::Platform::Darwin);
        let (s, ticks) = memory_sample(d, json!(1.0), None);
        assert!(ticks.is_some());
        let keys: Vec<&str> = s.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "t",
                "free_pct",
                "swap_total_mb",
                "swap_used_mb",
                "comp_mb",
                "pressure",
                "seg_pct",
                "load1",
                "load5",
                "sys_pct",
                "cpu_pct"
            ]
        );
        assert!(disk_free_gb(d, None).is_some_and(|g| g > 0.0));
        assert!(disk_total_gb(d, Some("/")).is_some_and(|g| g > 0.0));
        assert_eq!(disk_free_gb(d, Some("/nonexistent/volume")), None);
    }
}
