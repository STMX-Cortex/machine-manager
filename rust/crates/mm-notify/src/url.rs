// SPDX-License-Identifier: Apache-2.0
//! The notify URL rules (`mmnotify_send.validate_url`, `check_url`, `_loopback`) and the part of Python's
//! `urllib.parse.urlsplit` (3.14) they rest on.

use std::net::{Ipv4Addr, Ipv6Addr};

use mm_base::MmError;

/// The longest notify URL.
pub const URL_MAX: usize = 512;

/// A URL split as `urllib.parse.urlsplit` splits it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitUrl {
    /// Lower case; empty when there is none.
    pub scheme: String,
    pub netloc: String,
    pub path: String,
    pub query: String,
    pub fragment: String,
}

/// Python `urlsplit` raised ValueError.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlError;

fn is_scheme_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.'
}

/// `urllib.parse.urlsplit(url)` (Python 3.14): the parts, or the ValueError cases (unbalanced brackets, a
/// bracketed host that is not an IPv6 address or a valid IPvFuture, data around the brackets). The NFKC check of
/// a non-ASCII netloc is not ported: a netloc with a non-ASCII character is an error here.
pub fn urlsplit(url: &str) -> Result<SplitUrl, UrlError> {
    let url = url.trim_start_matches(|c: char| c <= ' ');
    let mut rest: String = url
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let mut scheme = String::new();
    if let Some(i) = rest.find(':')
        && i > 0
        && rest.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
    {
        let head = rest.get(..i).unwrap_or("");
        if head.chars().all(is_scheme_char) {
            scheme = head.to_ascii_lowercase();
            rest = rest.get(i.saturating_add(1)..).unwrap_or("").to_string();
        }
    }
    let mut netloc = String::new();
    if rest.starts_with("//") {
        let body = rest.get(2..).unwrap_or("");
        let delim = body.find(['/', '?', '#']).unwrap_or(body.len());
        netloc = body.get(..delim).unwrap_or("").to_string();
        rest = body.get(delim..).unwrap_or("").to_string();
        let (open, close) = (netloc.contains('['), netloc.contains(']'));
        if open != close {
            return Err(UrlError);
        }
        if open && close {
            check_bracketed_netloc(&netloc)?;
        }
    }
    let mut fragment = String::new();
    if let Some((a, b)) = rest.split_once('#') {
        fragment = b.to_string();
        rest = a.to_string();
    }
    let mut query = String::new();
    if let Some((a, b)) = rest.split_once('?') {
        query = b.to_string();
        rest = a.to_string();
    }
    if !netloc.is_ascii() {
        return Err(UrlError);
    }
    Ok(SplitUrl {
        scheme,
        netloc,
        path: rest,
        query,
        fragment,
    })
}

/// Python `str.rpartition(sep)[2]`.
fn after_last(s: &str, sep: char) -> &str {
    s.rsplit_once(sep).map_or(s, |(_, b)| b)
}

/// Python `str.partition(sep)`: (before, found, after).
fn partition(s: &str, sep: char) -> (&str, bool, &str) {
    match s.split_once(sep) {
        Some((a, b)) => (a, true, b),
        None => (s, false, ""),
    }
}

fn check_bracketed_netloc(netloc: &str) -> Result<(), UrlError> {
    let host_port = after_last(netloc, '@');
    let (before, open, bracketed) = partition(host_port, '[');
    let hostname = if open {
        if !before.is_empty() {
            return Err(UrlError);
        }
        let (h, _, port) = partition(bracketed, ']');
        if !port.is_empty() && !port.starts_with(':') {
            return Err(UrlError);
        }
        h
    } else {
        partition(host_port, ':').0
    };
    check_bracketed_host(hostname)
}

fn check_bracketed_host(hostname: &str) -> Result<(), UrlError> {
    if let Some(rest) = hostname.strip_prefix('v') {
        // Python: re.match(r"\Av[a-fA-F0-9]+\..+\z", hostname)
        let (hex, dot, tail) = partition(rest, '.');
        let ok = !hex.is_empty()
            && hex.chars().all(|c| c.is_ascii_hexdigit())
            && dot
            && !tail.is_empty();
        // `.+` does not match a line feed (none can be here: urlsplit removed them)
        return if ok { Ok(()) } else { Err(UrlError) };
    }
    match ip_address(hostname) {
        Some(Ip::V6(..)) => Ok(()),
        _ => Err(UrlError),
    }
}

/// A Python `ipaddress.ip_address` result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ip {
    V4(Ipv4Addr),
    /// The address, and whether it has a scope (`%zone`).
    V6(Ipv6Addr, bool),
}

/// `ipaddress.ip_address(text)`, or None (ValueError).
fn ip_address(text: &str) -> Option<Ip> {
    if let Ok(a) = text.parse::<Ipv4Addr>() {
        return Some(Ip::V4(a));
    }
    let (addr, sep, scope) = partition(text, '%');
    if sep && (scope.is_empty() || scope.contains('%')) {
        return None;
    }
    addr.parse::<Ipv6Addr>().ok().map(|a| Ip::V6(a, sep))
}

impl SplitUrl {
    fn hostinfo(&self) -> (&str, Option<&str>) {
        let hostinfo = after_last(&self.netloc, '@');
        let (_, open, bracketed) = partition(hostinfo, '[');
        let (host, port) = if open {
            let (h, _, p) = partition(bracketed, ']');
            (h, partition(p, ':').2)
        } else {
            let (h, _, p) = partition(hostinfo, ':');
            (h, p)
        };
        (host, if port.is_empty() { None } else { Some(port) })
    }

    /// `.hostname`: lower case (a `%zone` kept as it is), or None.
    pub fn hostname(&self) -> Option<String> {
        let (h, _) = self.hostinfo();
        if h.is_empty() {
            return None;
        }
        let (a, sep, zone) = partition(h, '%');
        Some(if sep {
            format!("{}%{zone}", a.to_lowercase())
        } else {
            a.to_lowercase()
        })
    }

    /// `.port`: None, the number (0 to 65535), or Err for Python's ValueError.
    pub fn port(&self) -> Result<Option<u16>, UrlError> {
        match self.hostinfo().1 {
            None => Ok(None),
            Some(p) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => {
                let digits = p.trim_start_matches('0');
                if digits.len() > 5 {
                    return Err(UrlError);
                }
                let n: u32 = if digits.is_empty() {
                    0
                } else {
                    digits.parse().map_err(|_| UrlError)?
                };
                u16::try_from(n).map(Some).map_err(|_| UrlError)
            }
            Some(_) => Err(UrlError),
        }
    }

    /// `.username` and `.password` (None when absent).
    pub fn userinfo(&self) -> (Option<String>, Option<String>) {
        match self.netloc.rsplit_once('@') {
            None => (None, None),
            Some((info, _)) => {
                let (u, has_pw, p) = partition(info, ':');
                (
                    Some(u.to_string()),
                    if has_pw { Some(p.to_string()) } else { None },
                )
            }
        }
    }
}

/// `_loopback(host)`: `localhost`, or a loopback IP literal (Python 3.14: an IPv4-mapped loopback IPv6 address
/// counts, and an IPv6 scope is allowed).
pub fn is_loopback(host: &str) -> bool {
    if host == "localhost" {
        return true;
    }
    match ip_address(host) {
        Some(Ip::V4(a)) => a.is_loopback(),
        Some(Ip::V6(a, _)) => {
            a.is_loopback() || a.to_ipv4_mapped().is_some_and(|m| m.is_loopback())
        }
        None => false,
    }
}

fn url_error(what: &str) -> MmError {
    MmError::new(
        "E_PROFILE",
        format!("[notify] url {what}"),
        "use https://HOST[:PORT][/PATH], or http:// only to localhost or a loopback address",
    )
}

/// True when url is a valid notify URL ([`validate_url`]); never fails.
pub fn check_url(url: &str) -> bool {
    validate_url(url).is_ok()
}

/// The url when it is a valid notify URL, else E_PROFILE: 1 to URL_MAX printable ASCII characters without white
/// space or backslash; scheme https, or http only to localhost or a loopback IP literal; a host; no userinfo,
/// query or fragment; a port from 1 to 65535 if one is given. The error never repeats the URL.
pub fn validate_url(url: &str) -> Result<&str, MmError> {
    if url.is_empty() {
        return Err(url_error("must be a non-empty string"));
    }
    if mm_base::py::str_len(url) > URL_MAX {
        return Err(url_error(&format!("is longer than {URL_MAX} characters")));
    }
    // isascii, isprintable, no isspace, no backslash: for ASCII that leaves '!'..='~' but '\\'
    if !url.chars().all(|c| ('!'..='~').contains(&c) && c != '\\') {
        return Err(url_error(
            "must be printable ASCII without spaces or backslashes",
        ));
    }
    if url.contains('?') || url.contains('#') {
        return Err(url_error("must not hold a query or fragment"));
    }
    let parts = urlsplit(url).map_err(|_| url_error("is not a valid URL"))?;
    let port = parts.port().map_err(|_| url_error("is not a valid URL"))?;
    let host = parts.hostname();
    if parts.scheme != "https" && parts.scheme != "http" {
        return Err(url_error("must use https"));
    }
    let (user, password) = parts.userinfo();
    if parts.netloc.contains('@') || user.is_some() || password.is_some() {
        return Err(url_error("must not hold a user name or password"));
    }
    let Some(host) = host else {
        return Err(url_error("needs a host"));
    };
    if port == Some(0) {
        return Err(url_error("has an invalid port"));
    }
    if parts.scheme == "http" && !is_loopback(&host) {
        return Err(url_error(
            "may use http only to localhost or a loopback address",
        ));
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    type Parts = (String, String, Option<String>, Option<u16>, String);

    fn split(u: &str) -> Option<Parts> {
        let p = urlsplit(u).ok()?;
        let port = p.port().ok()?;
        Some((
            p.scheme.clone(),
            p.netloc.clone(),
            p.hostname(),
            port,
            p.path.clone(),
        ))
    }

    #[test]
    fn urlsplit_as_python() {
        let s = |x: &str| x.to_string();
        assert_eq!(
            split("HTTPS://A.b:8080/x"),
            Some((
                s("https"),
                s("A.b:8080"),
                Some(s("a.b")),
                Some(8080),
                s("/x")
            ))
        );
        assert_eq!(
            split("http://[::1]:80/"),
            Some((s("http"), s("[::1]:80"), Some(s("::1")), Some(80), s("/")))
        );
        assert_eq!(split("http://[127.0.0.1]/"), None);
        assert_eq!(split("http://a:+80/"), None);
        assert_eq!(
            split("http://a:/"),
            Some((s("http"), s("a:"), Some(s("a")), None, s("/")))
        );
        assert_eq!(split("http://[v1.x]/").map(|p| p.2), Some(Some(s("v1.x"))));
        assert_eq!(split("https://a:0/").map(|p| p.3), Some(Some(0)));
        assert_eq!(split("https://a:99999/"), None);
        assert_eq!(
            split("https:a"),
            Some((s("https"), s(""), None, None, s("a")))
        );
        assert_eq!(
            split("http://[::1%25x]/").map(|p| p.2),
            Some(Some(s("::1%25x")))
        );
    }

    #[test]
    fn loopback_as_python() {
        for h in [
            "localhost",
            "127.0.0.1",
            "127.9.8.7",
            "::1",
            "::ffff:127.0.0.1",
            "0:0:0:0:0:0:0:1",
            "::01",
            "::1%25x",
        ] {
            assert!(is_loopback(h), "{h}");
        }
        for h in [
            "LOCALHOST",
            "::127.0.0.1",
            "fe80::1%en0",
            "::1%",
            "::00001",
            "127.1",
            "10.0.0.1",
            "example.net",
        ] {
            assert!(!is_loopback(h), "{h}");
        }
    }

    #[test]
    fn notify_url_rules() {
        for u in [
            "https://ntfy.example.net",
            "https://ntfy.example.net/base/",
            "http://127.0.0.1:2586",
            "http://localhost",
            "http://[::1]:8080/x",
            "HTTPS://Example.NET",
        ] {
            assert!(check_url(u), "{u}");
        }
        for u in [
            "",
            "ftp://x",
            "http://example.net",
            "https://u@x",
            "https://x?a=1",
            "https://x#f",
            "https://x y",
            "https://x\\y",
            "https://x:0",
            "https://x:99999",
            "https://",
            "https:x",
            "http://[127.0.0.1]/",
            "https://x\t",
            "https://é.net",
        ] {
            assert!(!check_url(u), "{u}");
        }
        let long = format!("https://x/{}", "a".repeat(600));
        assert!(!check_url(&long));
        assert_eq!(
            validate_url("http://example.net").map_err(|e| e.to_string()),
            Err("E_PROFILE [notify] url may use http only to localhost or a loopback address; fix: use https://HOST[:PORT][/PATH], or http:// only to localhost or a loopback address".to_string())
        );
    }
}
