// SPDX-License-Identifier: Apache-2.0
//! A small part of a Python standard module that no port crate holds: urllib.parse.urlsplit for
//! `mm settings show heartbeat.url`.

/// `"%s://%s/..." % (u.scheme, u.hostname or "?")` of `urllib.parse.urlsplit(v)`; "?" where urlsplit raises
/// ValueError (an unbalanced IPv6 bracket).
pub fn url_scheme_host(v: &str) -> String {
    // urlsplit: leading C0 controls and spaces stripped; tab, CR and LF removed
    let v: String = v
        .trim_start_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let (scheme, rest) = match v.find(':') {
        Some(i)
            if i > 0
                && v.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && v.get(..i).is_some_and(|s| {
                    s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
                }) =>
        {
            (
                v.get(..i).unwrap_or("").to_ascii_lowercase(),
                v.get(i.saturating_add(1)..).unwrap_or(""),
            )
        }
        _ => (String::new(), v.as_str()),
    };
    let mut host: Option<String> = None;
    if let Some(r) = rest.strip_prefix("//") {
        let end = r.find(['/', '?', '#']).unwrap_or(r.len());
        let netloc = r.get(..end).unwrap_or("");
        if netloc.contains('[') != netloc.contains(']') {
            return "?".to_string();
        }
        let hp = netloc.rsplit_once('@').map_or(netloc, |(_, h)| h);
        let h = if let Some(b) = hp.strip_prefix('[') {
            b.split(']').next().unwrap_or("")
        } else {
            hp.split(':').next().unwrap_or("")
        };
        if !h.is_empty() {
            host = Some(h.to_lowercase());
        }
    }
    format!("{scheme}://{}/...", host.as_deref().unwrap_or("?"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            url_scheme_host("https://User:pw@Example.COM:8443/x?y"),
            "https://example.com/..."
        );
        assert_eq!(url_scheme_host("no-scheme"), "://?/...");
        assert_eq!(url_scheme_host("http://[::1]:80/"), "http://::1/...");
        assert_eq!(url_scheme_host("http://[::1/"), "?");
    }
}
