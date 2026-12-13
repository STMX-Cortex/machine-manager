// SPDX-License-Identifier: Apache-2.0
//! The schedule checks of `mm check` (mmdecide.status_gap_s, timing_warnings).

use crate::pyfmt::{fmt_d, fmt_g};
use crate::{MmError, Settings};

/// The schedule's intervals that may be set below schedule.tick_s, each with what then runs once per tick only.
pub const UNDER_TICK: [(&str, &str); 3] = [
    ("schedule.ps_s", "ps and the queue read run"),
    ("schedule.minute_s", "the minute tasks run"),
    ("schedule.metrics_s", "the metrics.csv row is written"),
];

/// The settings table's maximum of github.stale_minutes (a fix never names a value the settings refuse).
pub const GITHUB_STALE_MINUTES_MAX: f64 = 1440.0;

/// `mmdecide.status_gap_s`: the longest status.json gap of a working supervisor.
pub fn status_gap_s(s: &Settings) -> Result<f64, MmError> {
    let (t, m) = (s.num("schedule.tick_s")?, s.num("self.max_tick_s")?);
    Ok((t.max(m) + m).max(1.5 * t))
}

/// What `timing_warnings` checks besides the settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TimingContext {
    /// The supervisor and the watchdog run as services (the watchdog's checks).
    pub service: bool,
    /// The profile names a CI pool (the pool's check).
    pub pool: bool,
}

/// `mmdecide.timing_warnings`: `mm check`'s W_SCHEDULE lines, in order.
pub fn timing_warnings(ctx: &TimingContext, s: &Settings) -> Result<Vec<String>, MmError> {
    let mut out: Vec<String> = Vec::new();
    let t = s.num("schedule.tick_s")?;
    let gap = status_gap_s(s)?;
    let gap_why = format!(
        "the longest status.json gap at schedule.tick_s {} and self.max_tick_s {}",
        fmt_g(t),
        fmt_g(s.num("self.max_tick_s")?)
    );
    let hb = s.num("other.heartbeat_max_age_s")?;
    if hb < gap {
        out.push(format!(
            "W_SCHEDULE other.heartbeat_max_age_s {} is under {} s, {}: a working supervisor reads as stale; fix: set \
             other.heartbeat_max_age_s to {} or more",
            fmt_g(hb),
            fmt_g(gap),
            gap_why,
            fmt_g(gap)
        ));
    }
    let fresh = s.num("other.status_fresh_s")?;
    if fresh < 1.5 * t {
        out.push(format!(
            "W_SCHEDULE other.status_fresh_s {} is under {} s (1.5 x schedule.tick_s {}): mm place and the launch gate \
             find status.json old between two ticks; fix: set other.status_fresh_s to {} or more",
            fmt_g(fresh),
            fmt_g(1.5 * t),
            fmt_g(t),
            fmt_g(1.5 * t)
        ));
    }
    if ctx.service {
        let (resume, wd) = (
            s.num("self.resume_paused_after_s")?,
            s.num("schedule.watchdog_s")?,
        );
        if resume < gap {
            out.push(format!(
                "W_SCHEDULE self.resume_paused_after_s {} is under {} s, {}: the watchdog continues calls a working \
                 supervisor paused; fix: set self.resume_paused_after_s to {} or more",
                fmt_g(resume),
                fmt_g(gap),
                gap_why,
                fmt_g(gap)
            ));
        }
        if wd > resume {
            out.push(format!(
                "W_SCHEDULE schedule.watchdog_s {} is over self.resume_paused_after_s {}: a paused call can stay stopped \
                 up to {} s after the supervisor's last status; fix: set schedule.watchdog_s to {} or less",
                fmt_g(wd),
                fmt_g(resume),
                fmt_g(wd + resume),
                fmt_d(resume.floor())?
            ));
        }
        let stale = s.num("self.watchdog_stale_s")?;
        if stale < 1.5 * wd {
            out.push(format!(
                "W_SCHEDULE self.watchdog_stale_s {} is under {} s (1.5 x schedule.watchdog_s {}): the supervisor raises \
                 WATCHDOG_STALE for a watchdog that runs on time; fix: set self.watchdog_stale_s to {} or more",
                fmt_g(stale),
                fmt_g(1.5 * wd),
                fmt_g(wd),
                fmt_g(1.5 * wd)
            ));
        }
    }
    if ctx.pool {
        let (stale_min, read) = (
            s.num("github.stale_minutes")?,
            s.num("github.read_interval_s")?,
        );
        if stale_min * 60.0 < 1.5 * read {
            let need = 1.5 * read / 60.0;
            let fix = if need <= GITHUB_STALE_MINUTES_MAX {
                format!("set github.stale_minutes to {} or more", fmt_g(need))
            } else {
                format!(
                    "set github.read_interval_s to {} or less (github.stale_minutes is at most {})",
                    fmt_g(stale_min * 60.0 / 1.5),
                    fmt_g(GITHUB_STALE_MINUTES_MAX)
                )
            };
            out.push(format!(
                "W_SCHEDULE github.stale_minutes {} is under {} min (1.5 x github.read_interval_s {} s): the pool reads \
                 as stale between two reads; fix: {}",
                fmt_g(stale_min),
                fmt_g(need),
                fmt_g(read),
                fix
            ));
        }
    }
    for (key, what) in UNDER_TICK {
        let v = s.num(key)?;
        if v < t {
            out.push(format!(
                "W_SCHEDULE {key} {} is under schedule.tick_s {}: {what} once per tick, not every {} s; fix: set {key} \
                 to {} or more",
                fmt_g(v),
                fmt_g(t),
                fmt_g(v),
                fmt_g(t)
            ));
        }
    }
    let window_min = s.num("evidence.window_minutes")?;
    let window = window_min * 60.0;
    let metrics = s.num("schedule.metrics_s")?;
    if metrics > window {
        out.push(format!(
            "W_SCHEDULE schedule.metrics_s {} is over evidence.window_minutes {} ({} s): an evidence bundle can hold no \
             metrics.csv row; fix: set schedule.metrics_s to {} or less",
            fmt_g(metrics),
            fmt_g(window_min),
            fmt_g(window),
            fmt_g(window)
        ));
    }
    Ok(out)
}
