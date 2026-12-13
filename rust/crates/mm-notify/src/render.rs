// SPDX-License-Identifier: Apache-2.0
//! The request of one message (`mmnotify_send.render`): pure, no I/O. ntfy: a JSON publish to the server's base
//! URL. Pushover: a form POST. Texts are masked, cleaned and cut here again; tags that could carry a secret go.

use std::sync::LazyLock;

use mm_base::text;
use mm_base::{MmError, pyjson};
use regex::Regex;
use serde_json::{Map, Value};

use crate::secret::{full, re, secret_value_ok};
use crate::{MSG_LEVELS, PUSHOVER_URL, SENDER_MAX, SERVICES, TAGS_MAX, TEXT_MAX, TITLE_MAX, url};

/// Characters of one text that masking sees (`TEXT_WORK`).
pub const TEXT_WORK: i64 = 4000;
/// Pushover emergency repeat: low, high, default (seconds).
pub const RING_RETRY: (i64, i64, i64) = (30, 3600, 60);
/// Pushover emergency stop: low, high, default (seconds).
pub const RING_EXPIRE: (i64, i64, i64) = (60, 10800, 1800);

static TAG: LazyLock<Option<Regex>> = LazyLock::new(|| re(r"[A-Za-z0-9_-]{1,32}"));
static TOPIC: LazyLock<Option<Regex>> = LazyLock::new(|| re(r"[A-Za-z0-9_-]{1,64}"));

/// A valid ntfy topic: 1 to 64 of A-Z a-z 0-9 _ -.
pub fn topic_ok(t: &str) -> bool {
    full(&TOPIC, t)
}

/// A valid tag: 1 to 32 of A-Z a-z 0-9 _ -.
pub fn tag_ok(t: &str) -> bool {
    full(&TAG, t)
}

/// One message: `{"title", "text", "level", "sender", "tags"}`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Msg {
    pub title: String,
    pub text: String,
    /// quiet, normal or ring (another word is E_USAGE).
    pub level: String,
    pub sender: String,
    pub tags: Vec<String>,
}

/// One HTTP request: the URL, the headers in order, the body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// ntfy priority of a level.
pub fn ntfy_priority(level: &str) -> i64 {
    match level {
        "quiet" => 2,
        "ring" => 5,
        _ => 3,
    }
}

/// Pushover priority of a level.
pub fn pushover_priority(level: &str) -> i64 {
    match level {
        "quiet" => -1,
        "ring" => 2,
        _ => 0,
    }
}

/// `_text(value, limit)`: bounded at a whole word (mmtext.bounded, TEXT_WORK), masked, cleaned, masked and cleaned
/// again (so `Bearer<TAB>secret` is masked), then cut to limit characters.
pub fn clean_text(value: &str, limit: usize) -> String {
    let once = text::clean(&text::mask(&text::bounded(value, TEXT_WORK)), "");
    let twice = text::clean(&text::mask(&once), "");
    twice.chars().take(limit).collect()
}

/// The non-empty string values of a secret, longest first (`_secrets_of`).
pub(crate) fn secrets_of(secret: Option<&Map<String, Value>>) -> Vec<String> {
    let mut out: Vec<String> = secret
        .map(|m| {
            m.values()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    out.sort_by_key(|s| std::cmp::Reverse(s.chars().count()));
    out
}

/// `_tags`: the first TAGS_MAX valid tags; a tag that masking would change, that contains a complete secret
/// value or that is a 6+ character part of one is dropped.
pub fn clean_tags(tags: &[String], secret: Option<&Map<String, Value>>) -> Vec<String> {
    let secrets = secrets_of(secret);
    let mut out = Vec::new();
    for t in tags {
        if !tag_ok(t) || text::mask(t) != *t {
            continue;
        }
        if secrets
            .iter()
            .any(|s| t.contains(s.as_str()) || (t.chars().count() >= 6 && s.contains(t.as_str())))
        {
            continue;
        }
        out.push(t.clone());
        if out.len() == TAGS_MAX {
            break;
        }
    }
    out
}

fn secret_value(secret: Option<&Map<String, Value>>, key: &str) -> Result<Option<String>, MmError> {
    let Some(v) = secret.and_then(|m| m.get(key)) else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    match v.as_str() {
        Some(s) if secret_value_ok(key, s) => Ok(Some(s.to_string())),
        _ => Err(MmError::new(
            "E_NOTIFY_SECRET",
            format!("notify secret {key} is invalid"),
            "correct the secret file",
        )),
    }
}

fn int_in(
    cfg: &Map<String, Value>,
    key: &str,
    (low, high, default): (i64, i64, i64),
) -> Result<i64, MmError> {
    let v = match cfg.get(key) {
        None => Some(i128::from(default)),
        Some(v) => crate::config::py_int(v),
    };
    match v {
        Some(n) if i128::from(low) <= n && n <= i128::from(high) => {
            Ok(i64::try_from(n).unwrap_or(default))
        }
        _ => Err(MmError::new(
            "E_PROFILE",
            format!("[notify] {key} must be a whole number {low}..{high}"),
            format!("correct [notify] {key}"),
        )),
    }
}

fn url_of(v: Option<&Value>) -> Result<String, MmError> {
    match v {
        Some(Value::String(s)) => url::validate_url(s).map(str::to_string),
        _ => url::validate_url("").map(str::to_string),
    }
}

/// Python `urllib.parse.quote_plus(s)` (UTF-8, nothing safe but the unreserved characters).
pub(crate) fn quote_plus(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(char::from(b))
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `urllib.parse.urlencode(fields)`.
pub(crate) fn urlencode(fields: &[(&str, String)]) -> String {
    fields
        .iter()
        .map(|(k, v)| format!("{}={}", quote_plus(k), quote_plus(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// The request of one message. cfg: the `[notify]` map ([`crate::Config::to_map`]); secret: [`crate::read_secret`]'s
/// map or None. The title goes as `[<sender>] <title>` (sender 40, title 100 characters), the text at most 1000.
/// Config problems are E_PROFILE, a missing or invalid secret E_NOTIFY_SECRET, an unknown level E_USAGE.
pub fn render(
    cfg: &Map<String, Value>,
    secret: Option<&Map<String, Value>>,
    msg: &Msg,
) -> Result<Request, MmError> {
    let service = cfg
        .get("service")
        .and_then(Value::as_str)
        .filter(|s| SERVICES.contains(s));
    let Some(service) = service else {
        return Err(MmError::new(
            "E_PROFILE",
            "[notify] service must be ntfy or pushover",
            "correct [notify] service",
        ));
    };
    let level = msg.level.as_str();
    if !MSG_LEVELS.contains(&level) {
        return Err(MmError::new(
            "E_USAGE",
            "notify level must be quiet, normal or ring",
            "pass --level quiet|normal|ring",
        ));
    }
    let title = format!(
        "[{}] {}",
        clean_text(&msg.sender, SENDER_MAX),
        clean_text(&msg.title, TITLE_MAX)
    );
    let body_text = clean_text(&msg.text, TEXT_MAX);
    let (url, headers, body) = if service == "ntfy" {
        let url = url_of(cfg.get("url"))?;
        let topic = cfg
            .get("topic")
            .and_then(Value::as_str)
            .filter(|t| topic_ok(t));
        let Some(topic) = topic else {
            return Err(MmError::new(
                "E_PROFILE",
                "[notify] topic must be 1..64 of A-Z a-z 0-9 _ -",
                "correct [notify] topic",
            ));
        };
        let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
        if let Some(token) = secret_value(secret, "token")? {
            headers.push(("Authorization".to_string(), format!("Bearer {token}")));
        }
        let tags = clean_tags(&msg.tags, secret);
        let mut doc = Map::new();
        doc.insert("topic".into(), Value::String(topic.to_string()));
        doc.insert("title".into(), Value::String(title));
        doc.insert("message".into(), Value::String(body_text));
        doc.insert("priority".into(), Value::from(ntfy_priority(level)));
        doc.insert(
            "tags".into(),
            Value::Array(tags.into_iter().map(Value::String).collect()),
        );
        let body = pyjson::dumps(&Value::Object(doc), &pyjson::DumpOpts::compact());
        (url, headers, body.into_bytes())
    } else {
        let url = match cfg.get("url") {
            None | Some(Value::Null) => PUSHOVER_URL.to_string(),
            v => url_of(v)?,
        };
        let app = secret_value(secret, "app_token")?;
        let user = secret_value(secret, "user_key")?;
        let (Some(app), Some(user)) = (app, user) else {
            return Err(MmError::new(
                "E_NOTIFY_SECRET",
                "pushover needs app_token and user_key",
                "set [notify] secret_file to a file with both keys (NOTIFY.md)",
            ));
        };
        let mut fields: Vec<(&str, String)> = vec![
            ("token", app),
            ("user", user),
            ("title", title),
            ("message", body_text),
            ("priority", pushover_priority(level).to_string()),
        ];
        if level == "ring" {
            fields.push((
                "retry",
                int_in(cfg, "ring_retry_s", RING_RETRY)?.to_string(),
            ));
            fields.push((
                "expire",
                int_in(cfg, "ring_expire_s", RING_EXPIRE)?.to_string(),
            ));
        }
        let headers = vec![(
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        )];
        (url, headers, urlencode(&fields).into_bytes())
    };
    // `_header`: every header value is printable ASCII (the secret rules already make it so)
    if headers
        .iter()
        .any(|(_, v)| !v.chars().all(|c| (' '..='~').contains(&c)))
    {
        return Err(MmError::new(
            "E_NOTIFY_SECRET",
            "unsafe header value",
            "correct the secret file",
        ));
    }
    Ok(Request { url, headers, body })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ntfy_cfg() -> Map<String, Value> {
        json!({"service": "ntfy", "url": "http://127.0.0.1:2586", "topic": "mm-alerts"})
            .as_object()
            .cloned()
            .unwrap()
    }

    #[test]
    fn quote_plus_as_python() {
        assert_eq!(quote_plus("a b/c?d=é~_.-"), "a+b%2Fc%3Fd%3D%C3%A9~_.-");
        assert_eq!(
            urlencode(&[("a", "1 2".into()), ("b&", "x".into())]),
            "a=1+2&b%26=x"
        );
    }

    #[test]
    fn ntfy_request() {
        let msg = Msg {
            title: "t".into(),
            text: "x\ty".into(),
            level: "ring".into(),
            sender: "mm".into(),
            tags: vec!["ci".into(), "bad tag".into()],
        };
        let r = render(&ntfy_cfg(), None, &msg).unwrap();
        assert_eq!(r.url, "http://127.0.0.1:2586");
        assert_eq!(
            r.headers,
            vec![("Content-Type".to_string(), "application/json".to_string())]
        );
        assert_eq!(
            String::from_utf8(r.body).unwrap(),
            r#"{"topic":"mm-alerts","title":"[mm] t","message":"x?y","priority":5,"tags":["ci"]}"#
        );
    }

    #[test]
    fn errors() {
        let msg = Msg {
            level: "loud".into(),
            ..Msg::default()
        };
        assert_eq!(render(&ntfy_cfg(), None, &msg).unwrap_err().code, "E_USAGE");
        let msg = Msg {
            level: "normal".into(),
            ..Msg::default()
        };
        let mut cfg = ntfy_cfg();
        cfg.insert("service".into(), json!("mail"));
        assert_eq!(render(&cfg, None, &msg).unwrap_err().code, "E_PROFILE");
        let mut cfg = ntfy_cfg();
        cfg.insert("service".into(), json!("pushover"));
        assert_eq!(
            render(&cfg, None, &msg).unwrap_err().code,
            "E_NOTIFY_SECRET"
        );
    }
}
