// SPDX-License-Identifier: Apache-2.0
//! The fetch worker's HTTP client: the part of `urllib.request` + `http.client` that `mmfleet._http` uses.
//!
//! One HTTP/1.1 GET with `Connection: close`: no redirects (a 3xx is an error), no credentials, no decompression;
//! status 200 only; `Content-Length` bounded; chunked bodies decoded. Every error is one [`FleetError`] without the
//! URL. https is TLS 1.2 or newer through rustls, with the chain checked against the system trust store
//! (rustls-native-certs: SSL_CERT_FILE / SSL_CERT_DIR when set) and the host name checked, as Python's default
//! context does. Port decisions (PORT.md exceptions): no proxy from the environment (a direct tailnet connection),
//! and the User-Agent is `machine-manager`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv6Addr, SocketAddr, SocketAddrV6, TcpStream, ToSocketAddrs};
use std::sync::Arc;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::time::Duration;

use mm_base::py;

use crate::fleet::FleetError;
use crate::url;

/// http.client `_MAXLINE`.
const MAX_LINE: usize = 65536;
/// http.client `_MAXHEADERS`.
const MAX_HEADERS: usize = 100;

fn fail(text: &str) -> FleetError {
    FleetError::new(text)
}

/// `[\x00-\x20\x7f]`: http.client refuses these in the request target and the Host value.
fn bad_url_char(c: char) -> bool {
    u32::from(c) <= 0x20 || c == '\x7f'
}

/// Read one line ending in `\n` (at most MAX_LINE + 1 bytes); Err when longer.
fn read_line<R: BufRead>(r: &mut R) -> Result<Vec<u8>, FleetError> {
    let mut line = Vec::new();
    r.by_ref()
        .take(
            u64::try_from(MAX_LINE)
                .unwrap_or(u64::MAX)
                .saturating_add(1),
        )
        .read_until(b'\n', &mut line)
        .map_err(|_| fail("status request failed"))?;
    if line.len() > MAX_LINE {
        return Err(fail("status request failed"));
    }
    Ok(line)
}

/// The response headers: (name, value) with Python's compat32 value rules (leading blanks and the line end off).
fn read_headers<R: BufRead>(r: &mut R) -> Result<Vec<(String, String)>, FleetError> {
    let mut out: Vec<(String, String)> = Vec::new();
    loop {
        let line = read_line(r)?;
        if matches!(line.as_slice(), b"\r\n" | b"\n" | b"") {
            return Ok(out);
        }
        if out.len() >= MAX_HEADERS {
            return Err(fail("status request failed"));
        }
        let text: String = line.iter().map(|b| char::from(*b)).collect(); // iso-8859-1
        if text.starts_with([' ', '\t']) {
            if let Some(last) = out.last_mut() {
                last.1.push_str(text.trim_end_matches(['\r', '\n']));
            }
            continue;
        }
        if let Some((name, value)) = text.split_once(':') {
            let value = value
                .trim_start_matches([' ', '\t'])
                .trim_end_matches(['\r', '\n']);
            out.push((name.to_string(), value.to_string()));
        }
    }
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// One status line: the code, or an error for a line that is not `HTTP/x code ...`.
fn status_code(line: &[u8]) -> Result<u16, FleetError> {
    let text: String = line.iter().map(|b| char::from(*b)).collect();
    let mut words = text.trim_end_matches(['\r', '\n']).splitn(3, ' ');
    let version = words.next().unwrap_or("");
    let code = words.next().unwrap_or("");
    if !version.starts_with("HTTP/") || code.len() != 3 || !code.chars().all(|c| c.is_ascii_digit())
    {
        return Err(fail("invalid HTTP response"));
    }
    let code: u16 = code.parse().map_err(|_| fail("invalid HTTP response"))?;
    if !(100..=999).contains(&code) {
        return Err(fail("invalid HTTP response"));
    }
    Ok(code)
}

/// Up to `want` bytes of a chunked body.
fn read_chunked<R: BufRead>(r: &mut R, want: usize) -> Result<Vec<u8>, FleetError> {
    let mut out = Vec::new();
    loop {
        let line = read_line(r)?;
        let text: String = line.iter().map(|b| char::from(*b)).collect();
        let size_text = text.split(';').next().unwrap_or("").trim();
        let size =
            usize::from_str_radix(size_text, 16).map_err(|_| fail("status request failed"))?;
        if size == 0 {
            return Ok(out);
        }
        let room = want.saturating_sub(out.len());
        let take = size.min(room);
        let mut chunk = vec![0u8; take];
        r.read_exact(&mut chunk)
            .map_err(|_| fail("status request failed"))?;
        out.extend_from_slice(&chunk);
        if out.len() >= want {
            return Ok(out);
        }
        let mut crlf = [0u8; 2];
        r.read_exact(&mut crlf)
            .map_err(|_| fail("status request failed"))?;
    }
}

/// A connection: plain TCP or TLS over TCP.
trait ReadWrite: Read + Write {}

impl<T: Read + Write> ReadWrite for T {}

/// The client settings: ring, TLS 1.3 and 1.2, the trust store's roots (read at each call, as Python makes its
/// context at each call), no client certificate.
fn tls_config() -> Result<Arc<ClientConfig>, FleetError> {
    let mut roots = RootCertStore::empty();
    let found = rustls_native_certs::load_native_certs();
    let _ = roots.add_parsable_certificates(found.certs);
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|_| fail("status request failed"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

/// TLS for `host` (a DNS name or an IP literal) over a connected socket; the handshake completes here, under the
/// socket timeouts, so a refused certificate fails before any request byte is sent.
fn tls_stream(
    sock: TcpStream,
    host: &str,
) -> Result<StreamOwned<ClientConnection, TcpStream>, FleetError> {
    let name = ServerName::try_from(host.to_string()).map_err(|_| fail("invalid status URL"))?;
    let conn =
        ClientConnection::new(tls_config()?, name).map_err(|_| fail("status request failed"))?;
    let mut stream = StreamOwned::new(conn, sock);
    while stream.conn.is_handshaking() {
        match stream.conn.complete_io(&mut stream.sock) {
            Ok((0, 0)) if stream.conn.is_handshaking() => {
                return Err(fail("status request failed"));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Err(fail("status request failed")),
        }
    }
    Ok(stream)
}

/// The socket addresses of a URL host. An IPv6 literal keeps its zone, as Python passes the scoped host to
/// getaddrinfo: a numeric zone is the scope id (`fe80::1%3`), an interface name is that interface's index
/// (`fe80::1%en0`; the system resolver looks it up with if_nametoindex). An unknown interface fails. Other hosts
/// resolve as usual.
pub fn addresses(host: &str, port: u16) -> Result<Vec<SocketAddr>, FleetError> {
    let Some((literal, zone)) = host.split_once('%') else {
        return Ok((host, port)
            .to_socket_addrs()
            .map_err(|_| fail("status request failed"))?
            .collect());
    };
    let ip: Ipv6Addr = literal.parse().map_err(|_| fail("status request failed"))?;
    let scope = if !zone.is_empty() && zone.bytes().all(|b| b.is_ascii_digit()) {
        zone.parse::<u32>()
            .map_err(|_| fail("status request failed"))?
    } else {
        (host, port)
            .to_socket_addrs()
            .map_err(|_| fail("status request failed"))?
            .find_map(|a| match a {
                SocketAddr::V6(v) if *v.ip() == ip && v.scope_id() != 0 => Some(v.scope_id()),
                _ => None,
            })
            .ok_or_else(|| fail("status request failed"))?
    };
    Ok(vec![SocketAddr::V6(SocketAddrV6::new(ip, port, 0, scope))])
}

/// GET `target` (already checked by `mmfleet._url`) with socket timeouts of `timeout_s`; the body, at most
/// `limit` bytes, from a 200 response.
pub fn get(target: &str, timeout_s: f64, limit: usize) -> Result<Vec<u8>, FleetError> {
    if !(timeout_s.is_finite() && timeout_s > 0.0) {
        return Err(fail("invalid timeout"));
    }
    let timeout = Duration::from_secs_f64(timeout_s.min(86_400.0));
    let parsed = url::split(target).map_err(|_| fail("invalid status URL"))?;
    let tls = match parsed.scheme.as_str() {
        "http" => false,
        "https" => true,
        _ => return Err(fail("invalid status URL")),
    };
    let host_header = url::unquote_plus(&parsed.netloc.replace('+', "%2B"));
    let host = parsed
        .hostname()
        .ok_or_else(|| fail("invalid status URL"))?;
    let port = parsed
        .port()
        .map_err(|_| fail("invalid status URL"))?
        .unwrap_or(if tls { 443 } else { 80 });
    let mut selector = parsed.path.clone();
    if !parsed.query.is_empty() {
        selector.push('?');
        selector.push_str(&parsed.query);
    }
    if !selector.is_empty() && !selector.starts_with('/') {
        selector.insert(0, '/');
    }
    if selector.is_empty() {
        selector.push('/');
    }
    if selector.chars().any(bad_url_char) || host_header.chars().any(bad_url_char) {
        return Err(fail("invalid status URL"));
    }
    // The TLS name never holds the zone; the socket address keeps it (scope_id).
    let connect_host = host.split('%').next().unwrap_or("").to_string();
    let addrs = addresses(&host, port)?;
    let mut stream = None;
    for addr in addrs {
        if let Ok(s) = TcpStream::connect_timeout(&addr, timeout) {
            stream = Some(s);
            break;
        }
    }
    let stream = stream.ok_or_else(|| fail("status request failed"))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|_| fail("status request failed"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|_| fail("status request failed"))?;
    let mut stream: Box<dyn ReadWrite> = if tls {
        Box::new(tls_stream(stream, &connect_host)?)
    } else {
        Box::new(stream)
    };
    let request = format!(
        "GET {selector} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: machine-manager\r\n\
         Accept: application/json\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|_| fail("status request failed"))?;
    let mut r = BufReader::new(stream);
    let (code, headers) = loop {
        let code = status_code(&read_line(&mut r)?)?;
        let headers = read_headers(&mut r)?;
        if code != 100 {
            break (code, headers);
        }
    };
    let encoding = header(&headers, "Content-Encoding").unwrap_or("identity");
    if code != 200 || encoding.to_lowercase() != "identity" {
        return Err(fail("invalid HTTP response"));
    }
    let length = header(&headers, "Content-Length");
    if let Some(length) = length {
        let ok = py::isdigit(length)
            && length.chars().all(|c| c.is_ascii_digit())
            && length.trim_start_matches('0').len() <= 20
            && length
                .parse::<u128>()
                .is_ok_and(|n| n <= u128::try_from(limit).unwrap_or(u128::MAX));
        if !ok {
            return Err(fail("status response too large"));
        }
    }
    let want = limit.saturating_add(1);
    let chunked =
        header(&headers, "Transfer-Encoding").is_some_and(|t| t.eq_ignore_ascii_case("chunked"));
    let raw = if chunked {
        read_chunked(&mut r, want)?
    } else {
        let cap = match length.and_then(|l| l.parse::<usize>().ok()) {
            Some(n) => n.min(want),
            None => want,
        };
        let mut raw = Vec::new();
        r.take(u64::try_from(cap).unwrap_or(u64::MAX))
            .read_to_end(&mut raw)
            .map_err(|_| fail("status request failed"))?;
        raw
    };
    if raw.len() > limit {
        return Err(fail("status response too large"));
    }
    Ok(raw)
}
