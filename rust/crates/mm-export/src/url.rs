// SPDX-License-Identifier: Apache-2.0
//! The parts of Python's `urllib.parse.urlsplit` (3.14) that the fleet uses: scheme, netloc, path, query,
//! fragment, and the `hostname`, `port`, `username`, `password` properties, with the same `ValueError` cases.
//!
//! Port decision (PORT.md exceptions): a non-ASCII netloc is refused. Python refuses one only when its NFKC form
//! holds `/?#@:`; this port has no normalization table and refuses them all.

use std::net::IpAddr;

/// `urlsplit(url)`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Split {
    pub scheme: String,
    pub netloc: String,
    pub path: String,
    pub query: String,
    pub fragment: String,
}

const SCHEME_CHARS: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789+-.";

/// `urlsplit(url)`; `Err` where Python raises `ValueError`.
pub fn split(url: &str) -> Result<Split, &'static str> {
    // _WHATWG_C0_CONTROL_OR_SPACE: lstrip; _UNSAFE_URL_BYTES_TO_REMOVE: \t \r \n anywhere.
    let url: String = url
        .trim_start_matches(|c: char| u32::from(c) <= 0x20)
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let mut rest = url.as_str();
    let mut out = Split::default();
    if let Some(i) = rest.find(':') {
        let head = rest.get(..i).unwrap_or("");
        if i > 0
            && head.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && head.chars().all(|c| SCHEME_CHARS.contains(c))
        {
            out.scheme = head.to_ascii_lowercase();
            rest = rest.get(i.saturating_add(1)..).unwrap_or("");
        }
    }
    if let Some(after) = rest.strip_prefix("//") {
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        out.netloc = after.get(..end).unwrap_or("").to_string();
        if !out.netloc.is_ascii() {
            return Err("netloc holds non-ASCII characters");
        }
        rest = after.get(end..).unwrap_or("");
        let open = out.netloc.contains('[');
        let close = out.netloc.contains(']');
        if open != close {
            return Err("Invalid IPv6 URL");
        }
        if open && close {
            check_bracketed_netloc(&out.netloc)?;
        }
    }
    let (before_fragment, fragment) = match rest.split_once('#') {
        Some((a, b)) => (a, b),
        None => (rest, ""),
    };
    out.fragment = fragment.to_string();
    let (path, query) = match before_fragment.split_once('?') {
        Some((a, b)) => (a, b),
        None => (before_fragment, ""),
    };
    out.path = path.to_string();
    out.query = query.to_string();
    Ok(out)
}

fn check_bracketed_netloc(netloc: &str) -> Result<(), &'static str> {
    let host_port = rpartition_after(netloc, '@');
    let host = match host_port.split_once('[') {
        Some((before, bracketed)) => {
            if !before.is_empty() {
                return Err("Invalid IPv6 URL");
            }
            let (host, port) = bracketed.split_once(']').unwrap_or((bracketed, ""));
            if !port.is_empty() && !port.starts_with(':') {
                return Err("Invalid IPv6 URL");
            }
            host
        }
        None => host_port.split_once(':').map_or(host_port, |(h, _)| h),
    };
    if let Some(future) = host.strip_prefix('v') {
        // \Av[a-fA-F0-9]+\..+\z
        let ok = future.split_once('.').is_some_and(|(hex, tail)| {
            !hex.is_empty()
                && hex.chars().all(|c| c.is_ascii_hexdigit())
                && !tail.is_empty()
                && !tail.contains('\n')
        });
        return if ok {
            Ok(())
        } else {
            Err("IPvFuture address is invalid")
        };
    }
    match ip_address(host) {
        Some(IpAddr::V6(_)) => Ok(()),
        Some(IpAddr::V4(_)) => Err("An IPv4 address cannot be in brackets"),
        None => Err("does not appear to be an IPv4 or IPv6 address"),
    }
}

/// `ipaddress.ip_address(text)`, with an IPv6 scope id (`%zone`) as Python accepts it.
pub fn ip_address(text: &str) -> Option<IpAddr> {
    match text.split_once('%') {
        Some((addr, zone)) => {
            if zone.is_empty() || zone.contains('%') {
                return None;
            }
            match addr.parse::<IpAddr>().ok()? {
                IpAddr::V6(a) => Some(IpAddr::V6(a)),
                IpAddr::V4(_) => None,
            }
        }
        None => text.parse::<IpAddr>().ok(),
    }
}

/// The text after the last `sep` (all of it when there is none): `s.rpartition(sep)[2]`.
fn rpartition_after(s: &str, sep: char) -> &str {
    s.rsplit_once(sep).map_or(s, |(_, b)| b)
}

impl Split {
    /// `username is not None or password is not None`: the netloc holds `@`.
    pub fn has_userinfo(&self) -> bool {
        self.netloc.contains('@')
    }

    fn hostinfo(&self) -> (&str, Option<&str>) {
        let hostinfo = rpartition_after(&self.netloc, '@');
        let (host, port) = match hostinfo.split_once('[') {
            Some((_, bracketed)) => {
                let (host, after) = bracketed.split_once(']').unwrap_or((bracketed, ""));
                (host, after.split_once(':').map_or("", |(_, p)| p))
            }
            None => hostinfo.split_once(':').unwrap_or((hostinfo, "")),
        };
        (host, (!port.is_empty()).then_some(port))
    }

    /// `hostname`: lower case, None when empty.
    pub fn hostname(&self) -> Option<String> {
        let (host, _) = self.hostinfo();
        if host.is_empty() {
            return None;
        }
        Some(match host.split_once('%') {
            Some((addr, zone)) => format!("{}%{zone}", addr.to_lowercase()),
            None => host.to_lowercase(),
        })
    }

    /// `port`: None when absent; `Err` for a non-number or a port outside 0..65535.
    pub fn port(&self) -> Result<Option<u16>, &'static str> {
        match self.hostinfo().1 {
            None => Ok(None),
            Some(p) => {
                if p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) {
                    return Err("Port could not be cast to integer value");
                }
                let digits = p.trim_start_matches('0');
                if digits.len() > 5 {
                    return Err("Port out of range 0-65535");
                }
                let n: u32 = if digits.is_empty() {
                    0
                } else {
                    digits.parse().map_err(|_| "Port out of range 0-65535")?
                };
                u16::try_from(n)
                    .map(Some)
                    .map_err(|_| "Port out of range 0-65535")
            }
        }
    }
}

/// `urllib.parse.parse_qsl(query)` values that are not empty (keep_blank_values False), percent- and plus-decoded.
pub fn query_values(query: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in query.split('&') {
        if part.is_empty() {
            continue;
        }
        let Some((_, value)) = part.split_once('=') else {
            continue; // strict_parsing False: a field without "=" is ignored
        };
        if value.is_empty() {
            continue;
        }
        out.push(unquote_plus(value));
    }
    out
}

/// `unquote(text.replace("+", " "))` with UTF-8 and errors="replace".
pub fn unquote_plus(text: &str) -> String {
    let text = text.replace('+', " ");
    let b = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0usize;
    while let Some(&c) = b.get(i) {
        if c == b'%' {
            let hex = b.get(i.saturating_add(1)..i.saturating_add(3));
            if let Some(v) = hex
                .and_then(|h| std::str::from_utf8(h).ok())
                .filter(|h| h.chars().all(|c| c.is_ascii_hexdigit()))
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                out.push(v);
                i = i.saturating_add(3);
                continue;
            }
        }
        out.push(c);
        i = i.saturating_add(1);
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_like_python() {
        let s = split("HTTP://User@Host.example:80/a/b?x=1#f").unwrap_or_default();
        assert_eq!(s.scheme, "http");
        assert_eq!(s.netloc, "User@Host.example:80");
        assert_eq!(
            (s.path.as_str(), s.query.as_str(), s.fragment.as_str()),
            ("/a/b", "x=1", "f")
        );
        assert_eq!(s.hostname().as_deref(), Some("host.example"));
        assert_eq!(s.port(), Ok(Some(80)));
        assert!(s.has_userinfo());
        let s = split("http://[::1]:9877/status.json").unwrap_or_default();
        assert_eq!(s.hostname().as_deref(), Some("::1"));
        assert_eq!(s.port(), Ok(Some(9877)));
        assert!(split("http://[::1/").is_err());
        assert!(split("http://[1.2.3.4]/").is_err());
        assert!(split("http://x[::1]/").is_err());
        assert!(split("http://host:abc/").is_ok_and(|s| s.port().is_err()));
        assert!(split("http://host:65536/").is_ok_and(|s| s.port().is_err()));
        assert_eq!(split("http://host:/").map(|s| s.port()), Ok(Ok(None)));
        assert_eq!(split("http:///x").map(|s| s.hostname()), Ok(None));
        assert!(split("http://bücher.example/").is_err());
        assert!(split("http://x/bücher").is_ok());
    }

    #[test]
    fn query() {
        assert_eq!(query_values("a=1&b=&c&d=x%20y+z"), vec!["1", "x y z"]);
    }
}
