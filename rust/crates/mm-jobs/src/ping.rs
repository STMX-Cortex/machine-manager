// SPDX-License-Identifier: Apache-2.0
//! The dead-man ping's GET: `urllib.request.urlopen(Request(url, method="GET"), timeout=t)` as `mmrecover.ping`
//! uses it (review R3b B7). The answer is the final status (2xx), or the Python exception class of the failure.
//!
//! - http and https; https is TLS 1.2 or 1.3 with the certificate chain checked against the system's trust store
//!   and the host name (or IP address) checked against the certificate (rustls, rustls-native-certs; the same
//!   settings as mm-notify's TLS, copied, as Python's `ssl.create_default_context()`).
//! - Redirects as urllib's HTTPRedirectHandler: 301, 302, 303, 307 and 308 with a `Location` (or `URI`) header;
//!   only to http, https, ftp or a relative URL; at most 10 different URLs and each at most 4 times; any other
//!   status outside 200-299 is HTTPError.
//! - `timeout` limits each socket step (connect, each send, each receive), as a Python socket timeout does.
//! - Errors before the request is sent (DNS, connect, TLS handshake, send) are URLError, as urllib wraps them;
//!   errors while the answer is read keep their own class (TimeoutError, RemoteDisconnected, BadStatusLine, ...).
//!
//! Port differences (in the C8 report): no proxy from the environment; ftp, file and data URLs give URLError;
//! the body of a redirect answer is not read before the next request.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

/// urllib's HTTPRedirectHandler.max_redirections.
pub const MAX_REDIRECTIONS: usize = 10;
/// urllib's HTTPRedirectHandler.max_repeats.
pub const MAX_REPEATS: usize = 4;
/// http.client's longest status or header line.
pub const MAXLINE: usize = 65536;
/// http.client's most header lines.
pub const MAXHEADERS: usize = 100;
/// urllib's User-Agent for the reference Python (3.14).
pub const USER_AGENT: &str = "Python-urllib/3.14";

/// A connected byte stream (plain TCP or TLS).
pub trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

/// How a request reaches a server (tests give a fake one; no test uses the network).
pub trait Transport {
    /// Connect to `host:port`, with TLS (certificate and host name checked) when `tls`; each socket step limited
    /// to `timeout`. Err: the Python exception class (URLError for every network or TLS failure).
    fn connect(
        &self,
        host: &str,
        port: u16,
        tls: bool,
        timeout: Duration,
    ) -> Result<Box<dyn Stream>, String>;
}

/// The real network.
#[derive(Debug, Clone, Copy, Default)]
pub struct Net;

/// The TLS client settings: ring, TLS 1.3 and 1.2, the trust store's roots (SSL_CERT_FILE / SSL_CERT_DIR when
/// set, else the platform's), no client certificate. Read at each call, as Python makes its context at each call.
pub fn client_config() -> Result<Arc<ClientConfig>, String> {
    let mut roots = RootCertStore::empty();
    let found = rustls_native_certs::load_native_certs();
    let _ = roots.add_parsable_certificates(found.certs);
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|_| "URLError".to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

/// A TLS stream whose end without close_notify reads as the end (Python's `suppress_ragged_eofs`).
struct Tls(StreamOwned<ClientConnection, TcpStream>);

impl Read for Tls {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(0),
            r => r,
        }
    }
}

impl Write for Tls {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl Transport for Net {
    fn connect(
        &self,
        host: &str,
        port: u16,
        tls: bool,
        timeout: Duration,
    ) -> Result<Box<dyn Stream>, String> {
        let url_error = |_| "URLError".to_string();
        // socket.create_connection: each address in turn, each with the timeout
        let addrs: Vec<_> = (host, port).to_socket_addrs().map_err(url_error)?.collect();
        let mut sock = None;
        for a in &addrs {
            if let Ok(s) = TcpStream::connect_timeout(a, timeout) {
                sock = Some(s);
                break;
            }
        }
        let sock = sock.ok_or_else(|| "URLError".to_string())?;
        sock.set_read_timeout(Some(timeout)).map_err(url_error)?;
        sock.set_write_timeout(Some(timeout)).map_err(url_error)?;
        if !tls {
            return Ok(Box::new(sock));
        }
        let name = ServerName::try_from(host.to_string()).map_err(|_| "URLError".to_string())?;
        let conn =
            ClientConnection::new(client_config()?, name).map_err(|_| "URLError".to_string())?;
        let mut stream = StreamOwned::new(conn, sock);
        while stream.conn.is_handshaking() {
            match stream.conn.complete_io(&mut stream.sock) {
                Ok((0, 0)) if stream.conn.is_handshaking() => return Err("URLError".into()),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Err("URLError".into()),
            }
        }
        Ok(Box::new(Tls(stream)))
    }
}

/// The class of an error while the answer is read (http.client and the socket module).
fn read_class(e: &io::Error) -> String {
    if e.get_ref()
        .is_some_and(|x| x.downcast_ref::<rustls::Error>().is_some())
    {
        return "SSLError".into();
    }
    match e.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => "TimeoutError",
        io::ErrorKind::ConnectionReset => "ConnectionResetError",
        io::ErrorKind::ConnectionAborted => "ConnectionAbortedError",
        io::ErrorKind::BrokenPipe => "BrokenPipeError",
        _ => "OSError",
    }
    .into()
}

/// `urllib.parse.unquote(s)`: %XX decoded, the bytes read as UTF-8 (a bad sequence: U+FFFD).
fn unquote(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0usize;
    while let Some(&c) = b.get(i) {
        let hex = |k: usize| b.get(k).and_then(|h| char::from(*h).to_digit(16));
        if c == b'%'
            && let (Some(h), Some(l)) = (hex(i.saturating_add(1)), hex(i.saturating_add(2)))
        {
            out.push(u8::try_from(h.saturating_mul(16).saturating_add(l)).unwrap_or(0));
            i = i.saturating_add(3);
            continue;
        }
        out.push(c);
        i = i.saturating_add(1);
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The scheme of a URL as urllib.parse reads it (lower case), and the rest; None without a valid scheme.
fn split_scheme(url: &str) -> Option<(String, &str)> {
    let i = url.find(':')?;
    let scheme = url.get(..i)?;
    let valid = scheme
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    valid.then(|| {
        (
            scheme.to_ascii_lowercase(),
            url.get(i.saturating_add(1)..).unwrap_or(""),
        )
    })
}

/// One parsed request target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub tls: bool,
    pub host: String,
    pub port: u16,
    /// The `Host` header value (http.client: the port only when it is not the default).
    pub host_header: String,
    /// Path and query, never empty.
    pub selector: String,
}

/// `Request(url)` and `HTTPConnection(host)`: the target, or the class Python raises (ValueError for no scheme,
/// URLError for another scheme or no host, InvalidURL for a bad port or a control character).
pub fn target(url: &str) -> Result<Target, String> {
    // Request.full_url: the fragment goes first
    let url = url.split('#').next().unwrap_or("");
    let Some((scheme, rest)) = split_scheme(url) else {
        return Err("ValueError".into());
    };
    let tls = match scheme.as_str() {
        "http" => false,
        "https" => true,
        _ => return Err("URLError".into()),
    };
    let Some(after) = rest.strip_prefix("//") else {
        return Err("URLError".into());
    };
    let end = after.find(['/', '?']).unwrap_or(after.len());
    let netloc = unquote(after.get(..end).unwrap_or(""));
    if netloc.is_empty() {
        return Err("URLError".into());
    }
    let selector = match after.get(end..).unwrap_or("") {
        "" => "/".to_string(),
        s => s.to_string(),
    };
    // http.client's _validate_host and _validate_path
    let bad = |s: &str| s.chars().any(|c| c <= ' ' || c == '\u{7f}');
    if bad(&netloc) || bad(&selector) {
        return Err("InvalidURL".into());
    }
    // HTTPConnection._get_hostport (urllib keeps a user:password@ part in the host)
    let default: u16 = if tls { 443 } else { 80 };
    let (i, j) = (netloc.rfind(':'), netloc.rfind(']'));
    let (mut host, port) = match i {
        Some(i) if j.is_none_or(|j| i > j) => {
            let ps = netloc.get(i.saturating_add(1)..).unwrap_or("");
            let port = if ps.is_empty() {
                default
            } else {
                // Python's int(): a sign, `_` between digits, white space; no int: InvalidURL
                let Some(v) = mm_base::py::int_parse(ps, 10) else {
                    return Err("InvalidURL".into());
                };
                // a port outside 0-65535: getaddrinfo fails, and urllib wraps that (URLError)
                v.as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                    .ok_or_else(|| "URLError".to_string())?
            };
            (netloc.get(..i).unwrap_or("").to_string(), port)
        }
        _ => (netloc.clone(), default),
    };
    if let Some(h) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        host = h.to_string();
    }
    let shown = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.clone()
    };
    let host_header = if port == default {
        shown
    } else {
        format!("{shown}:{port}")
    };
    Ok(Target {
        tls,
        host,
        port,
        host_header,
        selector,
    })
}

/// The request bytes (http.client: the request line, Host, Accept-Encoding, then urllib's headers).
pub fn request_bytes(t: &Target) -> Vec<u8> {
    format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nAccept-Encoding: identity\r\nUser-Agent: {USER_AGENT}\r\nConnection: close\r\n\r\n",
        t.selector, t.host_header
    )
    .into_bytes()
}

/// One line of at most MAXLINE bytes (http.client's `readline(_MAXLINE + 1)`); Err: LineTooLong or a read error.
fn read_line(r: &mut dyn BufRead) -> Result<Vec<u8>, String> {
    let mut line = Vec::new();
    let limit = u64::try_from(MAXLINE.saturating_add(1)).unwrap_or(u64::MAX);
    r.take(limit)
        .read_until(b'\n', &mut line)
        .map_err(|e| read_class(&e))?;
    if line.len() > MAXLINE {
        return Err("LineTooLong".into());
    }
    Ok(line)
}

/// The status and the first Location (or URI) header of one answer (http.client's `begin()`).
pub fn read_answer(r: &mut dyn BufRead) -> Result<(u16, Option<String>), String> {
    loop {
        let line = read_line(r)?;
        if line.is_empty() {
            return Err("RemoteDisconnected".into());
        }
        let text: String = line.iter().map(|b| char::from(*b)).collect();
        let mut words = text.split_whitespace();
        let (version, status) = (words.next().unwrap_or(""), words.next());
        if !version.starts_with("HTTP/") {
            return Err("BadStatusLine".into());
        }
        let status: u16 = match status.map(str::parse::<u16>) {
            Some(Ok(s)) if (100..=999).contains(&s) => s,
            _ => return Err("BadStatusLine".into()),
        };
        // the headers (email's parser; Python reads the names case-insensitively)
        let mut location: Option<String> = None;
        let mut uri: Option<String> = None;
        let mut count = 0usize;
        loop {
            let h = read_line(r)?;
            if h.is_empty() || h == b"\r\n" || h == b"\n" {
                break;
            }
            count = count.saturating_add(1);
            if count > MAXHEADERS {
                return Err("HTTPException".into());
            }
            let h: String = h.iter().map(|b| char::from(*b)).collect();
            if let Some((name, value)) = h.split_once(':') {
                let value = value.trim().to_string();
                match name.trim().to_ascii_lowercase().as_str() {
                    "location" if location.is_none() => location = Some(value),
                    "uri" if uri.is_none() => uri = Some(value),
                    _ => {}
                }
            }
        }
        if status == 100 {
            continue;
        }
        if version != "HTTP/1.0" && version != "HTTP/0.9" && !version.starts_with("HTTP/1.") {
            return Err("UnknownProtocol".into());
        }
        return Ok((status, location.or(uri)));
    }
}

/// `quote(url, encoding="iso-8859-1", safe=string.punctuation)` of a header value (each char one latin-1 byte).
fn quote_location(s: &str) -> Result<String, String> {
    let mut out = String::new();
    for c in s.chars() {
        let b = u8::try_from(u32::from(c)).map_err(|_| "UnicodeEncodeError".to_string())?;
        if b.is_ascii_alphanumeric() || b.is_ascii_punctuation() {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    Ok(out)
}

/// RFC 3986 remove_dot_segments (urljoin's path step).
fn remove_dots(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let segs: Vec<&str> = path.split('/').collect();
    let last = segs.len().saturating_sub(1);
    for (k, s) in segs.iter().enumerate() {
        match *s {
            "." => {
                if k == last {
                    out.push("");
                }
            }
            ".." => {
                if out.len() > 1 {
                    out.pop();
                }
                if k == last {
                    out.push("");
                }
            }
            other => out.push(other),
        }
    }
    let j = out.join("/");
    if path.starts_with('/') && !j.starts_with('/') {
        format!("/{j}")
    } else {
        j
    }
}

/// `urljoin(base, url)` for an http(s) base.
fn urljoin(base: &str, url: &str) -> String {
    if url.is_empty() {
        return base.to_string();
    }
    let (bscheme, brest) = split_scheme(base).unwrap_or_default();
    if let Some((scheme, rest)) = split_scheme(url) {
        if scheme != bscheme || rest.starts_with("//") {
            return url.to_string();
        }
        return urljoin(base, rest);
    }
    let bafter = brest.strip_prefix("//").unwrap_or(brest);
    let bend = bafter.find(['/', '?', '#']).unwrap_or(bafter.len());
    let bnet = bafter.get(..bend).unwrap_or("");
    let bpath_q = bafter.get(bend..).unwrap_or("");
    let bpath = bpath_q.split(['?', '#']).next().unwrap_or("");
    if url.starts_with("//") {
        return format!("{bscheme}:{url}");
    }
    let joined = if url.starts_with('/') {
        remove_dots(url)
    } else if url.starts_with('?') || url.starts_with('#') {
        let bq = bpath_q.split('#').next().unwrap_or("");
        if url.starts_with('#') {
            format!("{bq}{url}")
        } else {
            format!("{bpath}{url}")
        }
    } else {
        let dir = match bpath.rfind('/') {
            Some(i) => bpath.get(..=i).unwrap_or("/"),
            None => "/",
        };
        let (p, tail) = match url.find(['?', '#']) {
            Some(i) => (url.get(..i).unwrap_or(""), url.get(i..).unwrap_or("")),
            None => (url, ""),
        };
        format!("{}{tail}", remove_dots(&format!("{dir}{p}")))
    };
    format!("{bscheme}://{bnet}{joined}")
}

/// The next URL of a redirect (HTTPRedirectHandler.http_error_302), or HTTPError for a scheme it refuses.
pub fn redirect_url(cur: &str, location: &str) -> Result<String, String> {
    let scheme = split_scheme(location).map(|(s, _)| s).unwrap_or_default();
    if !matches!(scheme.as_str(), "http" | "https" | "ftp" | "") {
        return Err("HTTPError".into());
    }
    let mut loc = location.to_string();
    // urlparse: a netloc without a path gets "/"
    if let Some(after) = split_scheme(location)
        .map(|(_, r)| r)
        .or(Some(location))
        .and_then(|r| r.strip_prefix("//"))
        && !after.is_empty()
        && !after.contains('/')
    {
        let (net, tail) = match after.find(['?', '#']) {
            Some(i) => (after.get(..i).unwrap_or(""), after.get(i..).unwrap_or("")),
            None => (after, ""),
        };
        let head = location
            .get(..location.len().saturating_sub(after.len()))
            .unwrap_or("");
        loc = format!("{head}{net}/{tail}");
    }
    Ok(urljoin(cur, &quote_location(&loc)?))
}

/// One request and its answer's (status, location).
fn once(
    url: &str,
    timeout: Duration,
    net: &dyn Transport,
) -> Result<(u16, Option<String>), String> {
    let t = target(url)?;
    let mut s = net.connect(&t.host, t.port, t.tls, timeout)?;
    s.write_all(&request_bytes(&t))
        .and_then(|()| s.flush())
        .map_err(|_| "URLError".to_string())?;
    let mut r = BufReader::new(s);
    read_answer(&mut r)
}

/// `urlopen(Request(url, method="GET"), timeout=timeout).status`: the final 2xx status after the redirects, or
/// the class of the Python exception.
pub fn get(url: &str, timeout: f64, net: &dyn Transport) -> Result<u16, String> {
    let timeout =
        Duration::try_from_secs_f64(timeout.max(0.001)).unwrap_or(Duration::from_secs(30));
    let mut visited: HashMap<String, usize> = HashMap::new();
    let mut cur = url.to_string();
    loop {
        let (status, location) = once(&cur, timeout, net)?;
        if (200..300).contains(&status) {
            return Ok(status);
        }
        if !matches!(status, 301 | 302 | 303 | 307 | 308) {
            return Err("HTTPError".into());
        }
        let Some(loc) = location else {
            return Err("HTTPError".into());
        };
        let new = redirect_url(&cur, &loc)?;
        let n = visited.get(&new).copied().unwrap_or(0);
        if n >= MAX_REPEATS || visited.len() >= MAX_REDIRECTIONS {
            return Err("HTTPError".into());
        }
        visited.insert(new.clone(), n.saturating_add(1));
        cur = new;
    }
}
