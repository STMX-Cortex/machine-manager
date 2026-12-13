// SPDX-License-Identifier: Apache-2.0
//! The machine state (mmdecide.py "the Mac state"): `linux_sample` and `classify`.

use crate::pyfmt::{arith, fmt_d, fmt_f, fmt_g, input_error, number, truthy};
use crate::{MmError, Settings};
use serde_json::{Map, Value};

/// `bool(s[key])` (a missing key is an error, as `s[key]` raises).
pub(crate) fn s_truthy(s: &Settings, key: &str) -> Result<bool, MmError> {
    s.get(key).map(truthy).ok_or_else(|| {
        MmError::new(
            "E_SETTINGS",
            format!("setting {key} missing"),
            "mm settings show",
        )
    })
}

/// One memory sample, as classify reads it. A reading that is missing, null, a bool or not a number is None
/// (mmdecide's `get`). `linux` is the truth of `sample.get("linux")`; `psi_supported` of
/// `sample.get("psi_supported", 1)`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sample {
    pub t: f64,
    pub free_pct: Option<f64>,
    pub swap_used_mb: Option<f64>,
    pub swap_total_mb: Option<f64>,
    pub comp_mb: Option<f64>,
    pub pressure: Option<f64>,
    pub seg_pct: Option<f64>,
    pub load1: Option<f64>,
    pub load5: Option<f64>,
    pub sys_pct: Option<f64>,
    pub psi_some_pct: Option<f64>,
    pub psi_full_pct: Option<f64>,
    pub linux: bool,
    pub psi_supported: bool,
}

impl Sample {
    /// From a sample dict. `t` must be a number (Python's arithmetic on `x["t"]` raises otherwise).
    pub fn from_map(d: &Map<String, Value>) -> Result<Sample, MmError> {
        let t = d
            .get("t")
            .and_then(arith)
            .ok_or_else(|| input_error("sample t is missing or not a number"))?;
        let g = |k: &str| d.get(k).and_then(number);
        Ok(Sample {
            t,
            free_pct: g("free_pct"),
            swap_used_mb: g("swap_used_mb"),
            swap_total_mb: g("swap_total_mb"),
            comp_mb: g("comp_mb"),
            pressure: g("pressure"),
            seg_pct: g("seg_pct"),
            load1: g("load1"),
            load5: g("load5"),
            sys_pct: g("sys_pct"),
            psi_some_pct: g("psi_some_pct"),
            psi_full_pct: g("psi_full_pct"),
            linux: d.get("linux").is_some_and(truthy),
            psi_supported: d.get("psi_supported").is_none_or(truthy),
        })
    }

    /// From a JSON value (it must be a dict).
    pub fn from_value(v: &Value) -> Result<Sample, MmError> {
        Sample::from_map(
            v.as_object()
                .ok_or_else(|| input_error("a sample is not an object"))?,
        )
    }

    fn reading(&self, k: Reading) -> Option<f64> {
        match k {
            Reading::FreePct => self.free_pct,
            Reading::SwapUsed => self.swap_used_mb,
            Reading::SwapTotal => self.swap_total_mb,
            Reading::Comp => self.comp_mb,
            Reading::Pressure => self.pressure,
            Reading::Load1 => self.load1,
            Reading::Load5 => self.load5,
            Reading::SysPct => self.sys_pct,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Reading {
    FreePct,
    SwapUsed,
    SwapTotal,
    Comp,
    Pressure,
    Load1,
    Load5,
    SysPct,
}

/// The Linux PSI pressure level (4, 2 or 1), or None when either PSI reading is not a number in 0..100.
fn psi_level(some: Option<f64>, full: Option<f64>, s: &Settings) -> Result<Option<i64>, MmError> {
    let valid = |x: Option<f64>| x.filter(|v| v.is_finite() && (0.0..=100.0).contains(v));
    let (Some(some), Some(full)) = (valid(some), valid(full)) else {
        return Ok(None);
    };
    Ok(Some(if full >= s.num("linux.psi_critical_pct")? {
        4
    } else if some >= s.num("linux.psi_warn_pct")? {
        2
    } else {
        1
    }))
}

/// `mmdecide.linux_sample`: a Linux sample gets `pressure` from its PSI readings (null when they are unusable); any
/// other sample comes back unchanged. Unknown keys are kept, in their order.
pub fn linux_sample(
    sample: &Map<String, Value>,
    s: &Settings,
) -> Result<Map<String, Value>, MmError> {
    let mut out = sample.clone();
    if !sample.get("linux").is_some_and(truthy) {
        return Ok(out);
    }
    let g = |k: &str| sample.get(k).and_then(number);
    let p = psi_level(g("psi_some_pct"), g("psi_full_pct"), s)?;
    out.insert("pressure".into(), p.map_or(Value::Null, Value::from));
    Ok(out)
}

fn linux_typed(x: &Sample, s: &Settings) -> Result<Sample, MmError> {
    if !x.linux {
        return Ok(x.clone());
    }
    let p = psi_level(x.psi_some_pct, x.psi_full_pct, s)?;
    Ok(Sample {
        pressure: p.map(|v| v as f64),
        ..x.clone()
    })
}

/// The answer of `classify`: `[state, reasons, complete]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classified {
    pub state: String,
    pub reasons: Vec<String>,
    /// False when an essential reading is missing (then no alert is raised).
    pub complete: bool,
}

impl Classified {
    fn new(state: &str, reasons: Vec<String>, complete: bool) -> Classified {
        Classified {
            state: state.into(),
            reasons,
            complete,
        }
    }
    /// The vector form `[state, reasons, complete]`.
    pub fn to_value(&self) -> Value {
        Value::Array(vec![
            Value::from(self.state.clone()),
            Value::from(self.reasons.clone()),
            Value::Bool(self.complete),
        ])
    }
}

/// `mmdecide.classify`: the machine state from recent memory samples (oldest first).
pub fn classify(
    window: &[Sample],
    s: &Settings,
    disk_gb: Option<f64>,
    kernel_event: bool,
) -> Result<Classified, MmError> {
    if window.is_empty() {
        return Ok(Classified::new(
            "UNKNOWN",
            vec!["no readings".into()],
            false,
        ));
    }
    let window = window
        .iter()
        .map(|x| linux_typed(x, s))
        .collect::<Result<Vec<_>, _>>()?;
    let (Some(cur), Some(first)) = (window.last(), window.first()) else {
        return Ok(Classified::new(
            "UNKNOWN",
            vec!["no readings".into()],
            false,
        ));
    };
    let n = s.num("slots.sustain_samples")?;

    let growth = |k: Reading, seconds: f64| -> Option<f64> {
        let t1 = cur.t;
        let vals: Vec<f64> = window
            .iter()
            .filter(|x| t1 - x.t <= seconds + 1.0)
            .filter_map(|x| x.reading(k))
            .collect();
        let now_v = cur.reading(k)?;
        if vals.len() < 2 {
            return None;
        }
        let head = vals.get(..vals.len().saturating_sub(1)).unwrap_or(&[]);
        let low = head.iter().copied().fold(f64::INFINITY, f64::min);
        Some(now_v - low)
    };
    let sustained = |k: Reading, limit: f64| -> bool {
        let span = (n - 1.0) * 60.0;
        if first.t > cur.t - span + 1.0 {
            return false;
        }
        let pts: Vec<Option<f64>> = window
            .iter()
            .filter(|x| cur.t - x.t <= span + 1.0)
            .map(|x| x.reading(k))
            .collect();
        (pts.len() as f64) >= n && pts.iter().all(|v| v.is_some_and(|v| v > limit))
    };

    let mut red: Vec<String> = Vec::new();
    let mut amber: Vec<String> = Vec::new();
    let (free, pressure) = (cur.free_pct, cur.pressure);
    if let Some(p) = pressure
        && p >= 4.0
    {
        red.push(format!("kernel pressure {} (critical)", fmt_d(p)?));
    }
    let red_free = s.num("slots.red_free_pct")?;
    if let Some(f) = free
        && f < red_free
    {
        red.push(format!("free {}% < {}%", fmt_f(f, 0), fmt_g(red_free)));
    }
    if let Some(g) = growth(Reading::SwapUsed, 60.0)
        && g > s.num("slots.red_swap_growth_mb_60s")?
    {
        red.push(format!("swap +{} MB in 60 s", fmt_f(g, 0)));
    }
    let comp_growth = growth(Reading::Comp, 60.0);
    if let Some(g) = comp_growth
        && g > s.num("slots.red_comp_growth_mb_60s")?
    {
        red.push(format!("compressor +{} MB in 60 s", fmt_f(g, 0)));
    }
    if let Some(seg) = cur.seg_pct
        && seg > s.num("slots.red_segments_pct")?
    {
        red.push(format!("compressor segments {}% of limit", fmt_f(seg, 0)));
    }
    let (used, total) = (cur.swap_used_mb, cur.swap_total_mb);
    let g60 = growth(Reading::SwapUsed, 60.0);
    if let (Some(u), Some(t)) = (used, total)
        && t != 0.0
        && u / t * 100.0 > s.num("slots.red_swap_used_of_total_pct")?
        && g60.is_some_and(|g| g != 0.0 && g > 0.0)
    {
        red.push(format!(
            "swap {} of {} MB and growing",
            fmt_f(u, 0),
            fmt_f(t, 0)
        ));
    }
    let red_sys = s.num("slots.red_sys_pct")?;
    if sustained(Reading::SysPct, red_sys) {
        let reason = format!("system CPU > {}% in {} samples", fmt_g(red_sys), fmt_d(n)?);
        let memory_sign = pressure.is_some_and(|p| p >= 2.0)
            || g60.is_some_and(|g| g > 0.0)
            || match comp_growth {
                Some(g) => g > s.num("slots.red_sys_comp_growth_mb_60s")?,
                None => false,
            };
        if !s_truthy(s, "slots.red_sys_needs_memory_sign")? || memory_sign {
            red.push(reason);
        } else {
            amber.push(reason + ", no memory sign");
        }
    }
    let load1_limit = s.num("slots.red_load1_per_core")? * s.num("slots.cores")?;
    if sustained(Reading::Load1, load1_limit) {
        red.push(format!(
            "load1 > {} in {} samples",
            fmt_g(load1_limit),
            fmt_d(n)?
        ));
    }
    if kernel_event {
        red.push("kernel memorystatus event (no paging space or suspending)".into());
    }
    if let Some(d) = disk_gb {
        let limit = s.num("slots.red_disk_gb")?;
        if d < limit {
            red.push(format!("disk {} GB < {} GB", fmt_f(d, 0), fmt_g(limit)));
        }
    }
    let red_comp = s.num("slots.red_comp_mb")?; // 0: off
    if red_comp != 0.0
        && let Some(c) = cur.comp_mb
        && c > red_comp
    {
        red.push(format!(
            "compressor at {} MB (near its ceiling)",
            fmt_f(c, 0)
        ));
    }

    if pressure.is_some_and(|p| p >= 2.0) && red.is_empty() {
        amber.push(format!(
            "kernel pressure {} (warn)",
            fmt_d(pressure.unwrap_or(0.0))?
        ));
    }
    let amber_free = s.num("slots.amber_free_pct")?;
    if let Some(f) = free
        && f < amber_free
    {
        amber.push(format!("free {}% < {}%", fmt_f(f, 0), fmt_g(amber_free)));
    }
    let amber_swap = s.num("slots.amber_swap_growth_mb_30m")?;
    let g30 = growth(Reading::SwapUsed, 1800.0);
    if let Some(g) = g30
        && g > amber_swap
    {
        amber.push(format!("swap +{} MB over its 30-min base", fmt_f(g, 0)));
    }
    if let Some(c) = cur.comp_mb
        && c > s.num("slots.amber_comp_mb")?
    {
        amber.push(format!("compressor {} MB", fmt_f(c, 0)));
    }
    let l5 = cur.load5;
    let amber_load5 = s.num("slots.amber_load5")?;
    if let Some(l) = l5
        && l > amber_load5
    {
        amber.push(format!("load5 {} > {}", fmt_f(l, 1), fmt_g(amber_load5)));
    }
    let amber_sys = s.num("slots.amber_sys_pct")?;
    if sustained(Reading::SysPct, amber_sys) {
        amber.push(format!(
            "system CPU > {}% in {} samples",
            fmt_g(amber_sys),
            fmt_d(n)?
        ));
    }

    let keys: &[Reading] = if cur.linux {
        if cur.psi_supported {
            &[
                Reading::FreePct,
                Reading::SwapTotal,
                Reading::SwapUsed,
                Reading::Load1,
                Reading::Load5,
                Reading::Pressure,
            ]
        } else {
            &[
                Reading::FreePct,
                Reading::SwapTotal,
                Reading::SwapUsed,
                Reading::Load1,
                Reading::Load5,
            ]
        }
    } else {
        &[
            Reading::FreePct,
            Reading::SwapUsed,
            Reading::Comp,
            Reading::Load1,
            Reading::Load5,
        ]
    };
    let complete = keys.iter().all(|k| cur.reading(*k).is_some());
    if !red.is_empty() {
        return Ok(Classified::new("RED", red, complete));
    }
    if !amber.is_empty() {
        return Ok(Classified::new("AMBER", amber, complete));
    }
    let mut green_fail: Vec<String> = Vec::new();
    let green_free = s.num("slots.green_free_pct")?;
    if free.is_none_or(|f| f < green_free) {
        green_fail.push(format!("free below {}%", fmt_g(green_free)));
    }
    if g30.is_some_and(|g| g >= amber_swap) {
        green_fail.push("swap grew".into());
    }
    let green_load5 = s.num("slots.green_load5")?;
    if l5.is_none_or(|l| l >= green_load5) {
        green_fail.push(format!("load5 not under {}", fmt_g(green_load5)));
    }
    let green_load1 = s.num("slots.green_load1_per_core")? * s.num("slots.cores")?;
    if cur.load1.is_none_or(|l| l >= green_load1) {
        green_fail.push(format!("load1 not under {}", fmt_g(green_load1)));
    }
    let green_sys = s.num("slots.green_sys_pct")?;
    if cur.sys_pct.is_some_and(|v| v >= green_sys) {
        green_fail.push(format!("system CPU not under {}%", fmt_g(green_sys)));
    }
    let gd = s.num("slots.green_disk_gb")?;
    let green_disk = if gd != 0.0 {
        gd
    } else {
        s.num("disk.recover_gb")?
    }; // 0 follows disk.recover_gb
    if disk_gb.is_some_and(|d| d < green_disk) {
        green_fail.push(format!("disk under {} GB", fmt_g(green_disk)));
    }
    if !green_fail.is_empty() || !complete {
        let r = if green_fail.is_empty() {
            vec!["readings incomplete".to_string()]
        } else {
            green_fail
        };
        return Ok(Classified::new("STEADY", r, complete));
    }
    Ok(Classified::new(
        "GREEN",
        vec!["all readings in the green band".into()],
        complete,
    ))
}
