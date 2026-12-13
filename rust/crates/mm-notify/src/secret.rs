// SPDX-License-Identifier: Apache-2.0
//! The secret file (`mmnotify_send.read_secret`): a strict JSON object in a regular file of this user, mode 0600
//! or stricter, at most SECRET_MAX bytes. Errors never hold file content.

use std::io::Read;
use std::os::unix::fs::MetadataExt;

use mm_base::MmError;
use mm_base::text;
use regex::Regex;
use rustix::fs::{Mode, OFlags};
use serde_json::{Map, Value};
use std::sync::LazyLock;

use crate::SERVICES;

/// The largest secret file, in bytes.
pub const SECRET_MAX: u64 = 4096;

static PUSHOVER_KEY: LazyLock<Option<Regex>> = LazyLock::new(|| re(r"[A-Za-z0-9]{1,64}"));
/// ntfy tokens (`tk_` and 29 letters/digits) and other ntfy-compatible servers' tokens; header-safe.
static NTFY_TOKEN: LazyLock<Option<Regex>> = LazyLock::new(|| re(r"[A-Za-z0-9_-]{1,128}"));

/// A Python `re.fullmatch` pattern (None only if it did not compile, which the tests rule out).
pub(crate) fn re(p: &str) -> Option<Regex> {
    Regex::new(&format!(r"\A(?:{p})\z")).ok()
}

/// `re.fullmatch(pattern, s)` for a pattern made by [`re`].
pub(crate) fn full(rx: &LazyLock<Option<Regex>>, s: &str) -> bool {
    rx.as_ref().is_some_and(|r| r.is_match(s))
}

/// The keys each service's secret file holds.
pub fn secret_keys(service: &str) -> &'static [&'static str] {
    if service == "ntfy" {
        &["token"]
    } else {
        &["app_token", "user_key"]
    }
}

/// True when value is a valid secret value for key (`SECRET_RULES`).
pub fn secret_value_ok(key: &str, value: &str) -> bool {
    match key {
        "token" => full(&NTFY_TOKEN, value),
        "app_token" | "user_key" => full(&PUSHOVER_KEY, value),
        _ => false,
    }
}

fn secret_error(what: &str, path: &str) -> MmError {
    MmError::new(
        "E_NOTIFY_SECRET",
        format!("notify secret file {what}"),
        format!(
            "make {} a regular file you own, mode 0600, as NOTIFY.md shows",
            text::quoted(&text::clean(path, ""))
        ),
    )
}

fn check_stat(m: &std::fs::Metadata, path: &str) -> Result<(), MmError> {
    let ft = m.file_type();
    if ft.is_symlink() {
        return Err(secret_error("is a link", path));
    }
    if !ft.is_file() {
        return Err(secret_error("is not a regular file", path));
    }
    if m.uid() != rustix::process::getuid().as_raw() {
        return Err(secret_error("is not owned by you", path));
    }
    if m.mode() & 0o077 != 0 {
        return Err(secret_error(
            &format!(
                "is readable or writable by others (mode {:o})",
                m.mode() & 0o7777
            ),
            path,
        ));
    }
    if m.size() > SECRET_MAX {
        return Err(secret_error(
            &format!("is larger than {SECRET_MAX} bytes"),
            path,
        ));
    }
    Ok(())
}

/// The secret file as a map: `{"token"}` (ntfy) or `{"app_token", "user_key"}` (pushover); service None takes
/// either set. A regular file (not a link) owned by this uid, no group/other mode bits, at most SECRET_MAX bytes of
/// strict JSON with exactly those keys, each value valid; else E_NOTIFY_SECRET. The file is checked again through
/// the open descriptor (a file swapped between the check and the open is refused).
pub fn read_secret(path: &str, service: Option<&str>) -> Result<Map<String, Value>, MmError> {
    if let Some(s) = service
        && !SERVICES.contains(&s)
    {
        return Err(MmError::new(
            "E_PROFILE",
            "notify service must be ntfy or pushover",
            "correct [notify] service",
        ));
    }
    let path = mm_base::paths::expanduser(path);
    let st = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(secret_error("is missing", &path));
        }
        Err(_) => return Err(secret_error("cannot be read", &path)),
    };
    check_stat(&st, &path)?;
    let fd = rustix::fs::open(
        path.as_str(),
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| secret_error("cannot be opened (a link?)", &path))?;
    let mut f = std::fs::File::from(fd);
    let st2 = f
        .metadata()
        .map_err(|_| secret_error("cannot be read", &path))?;
    if (st2.dev(), st2.ino()) != (st.dev(), st.ino()) {
        return Err(secret_error("changed while it was read", &path));
    }
    check_stat(&st2, &path)?;
    let mut raw = Vec::new();
    (&mut f)
        .take(SECRET_MAX.saturating_add(1))
        .read_to_end(&mut raw)
        .map_err(|_| secret_error("cannot be read", &path))?;
    if raw.len() as u64 > SECRET_MAX {
        return Err(secret_error(
            &format!("is larger than {SECRET_MAX} bytes"),
            &path,
        ));
    }
    let Some(doc) = crate::state::strict_doc(&raw) else {
        return Err(secret_error("is not one strict JSON object", &path));
    };
    let Value::Object(doc) = doc else {
        return Err(secret_error("is not a JSON object", &path));
    };
    let sets: Vec<&[&str]> = match service {
        Some(s) => vec![secret_keys(s)],
        None => vec![secret_keys("ntfy"), secret_keys("pushover")],
    };
    let mut have: Vec<&str> = doc.keys().map(String::as_str).collect();
    have.sort_unstable();
    let fits = sets.iter().any(|s| {
        let mut want = s.to_vec();
        want.sort_unstable();
        want == have
    });
    if !fits {
        let want: Vec<String> = sets
            .iter()
            .map(|s| {
                let mut k = s.to_vec();
                k.sort_unstable();
                format!("{{{}}}", k.join(", "))
            })
            .collect();
        return Err(secret_error(
            &format!("must hold exactly the keys {}", want.join(" or ")),
            &path,
        ));
    }
    for key in &have {
        let ok = doc
            .get(*key)
            .and_then(Value::as_str)
            .is_some_and(|v| secret_value_ok(key, v));
        if !ok {
            return Err(secret_error(&format!("has an invalid {key} value"), &path));
        }
    }
    Ok(doc)
}
