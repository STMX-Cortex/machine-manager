// SPDX-License-Identifier: Apache-2.0
//! One delivery (`mmnotify_send.deliver`): render, one POST under one deadline, and the result. Never an error for a
//! network or HTTP problem: those are results. Config problems are errors as [`crate::render`] gives them.

use std::time::{Duration, Instant};

use mm_base::MmError;
use mm_base::text;
use serde_json::{Map, Value};

use crate::render::{Msg, render, secrets_of};

/// The longest result detail.
pub const DETAIL_MAX: usize = 120;
/// The longest total timeout of one delivery, in seconds.
pub const TIMEOUT_MAX: f64 = 30.0;

/// The result of one delivery: 2xx ok; 4xx E_NOTIFY_REFUSED (not retried); 3xx (never followed), 5xx and other
/// codes E_NOTIFY_HTTP; DNS, connect, proxy, TLS, timeout and broken answers E_NOTIFY_NET (status None).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliverResult {
    pub ok: bool,
    pub status: Option<u16>,
    /// None, "E_NOTIFY_HTTP", "E_NOTIFY_NET" or "E_NOTIFY_REFUSED".
    pub error: Option<String>,
    /// Fixed words and numbers only (never the server's reason phrase or body, a secret or the request), at most
    /// DETAIL_MAX characters.
    pub detail: String,
}

/// `_detail`: secret values replaced first (longest first, before any cut), then cleaned, masked, cut.
pub fn detail(text_in: &str, secret: Option<&Map<String, Value>>) -> String {
    let mut t = text_in.to_string();
    for v in secrets_of(secret) {
        t = t.replace(&v, "***");
    }
    text::clean(&text::mask(&text::clean(&t, "")), "")
        .chars()
        .take(DETAIL_MAX)
        .collect()
}

fn result(
    ok: bool,
    status: Option<u16>,
    error: Option<&str>,
    d: &str,
    secret: Option<&Map<String, Value>>,
) -> DeliverResult {
    DeliverResult {
        ok,
        status,
        error: error.map(str::to_string),
        detail: detail(d, secret),
    }
}

/// Send one message. timeout_s (above 0, at most 30) bounds the whole call; no request byte is sent after it.
/// A bad timeout_s is E_PROFILE; other config problems are errors as [`render`] gives them.
pub fn deliver(
    cfg: &Map<String, Value>,
    secret: Option<&Map<String, Value>>,
    msg: &Msg,
    timeout_s: f64,
) -> Result<DeliverResult, MmError> {
    if !timeout_s.is_finite() || timeout_s <= 0.0 || timeout_s > TIMEOUT_MAX {
        return Err(MmError::new(
            "E_PROFILE",
            "[notify] timeout_s must be a number above 0 and at most 30",
            "correct [notify] timeout_s",
        ));
    }
    let req = render(cfg, secret, msg)?;
    let wait = Duration::try_from_secs_f64(timeout_s).unwrap_or(Duration::from_secs(30));
    let deadline = Instant::now()
        .checked_add(wait)
        .unwrap_or_else(Instant::now);
    let (status, note) = match crate::http::send(&req.url, &req.headers, &req.body, deadline) {
        Ok(x) => x,
        Err(e) => {
            return Ok(result(
                false,
                None,
                Some("E_NOTIFY_NET"),
                &e.detail(),
                secret,
            ));
        }
    };
    Ok(match status {
        200..=299 => result(true, Some(status), None, &note, secret),
        300..=399 => result(
            false,
            Some(status),
            Some("E_NOTIFY_HTTP"),
            &format!("HTTP {status} redirect not followed"),
            secret,
        ),
        400..=499 => result(
            false,
            Some(status),
            Some("E_NOTIFY_REFUSED"),
            &format!("HTTP {status} refused"),
            secret,
        ),
        500..=599 => result(
            false,
            Some(status),
            Some("E_NOTIFY_HTTP"),
            &format!("HTTP {status} server error"),
            secret,
        ),
        _ => result(
            false,
            Some(status),
            Some("E_NOTIFY_HTTP"),
            &format!("HTTP {status} unexpected status"),
            secret,
        ),
    })
}
