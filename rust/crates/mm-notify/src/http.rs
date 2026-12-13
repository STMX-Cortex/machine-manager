// SPDX-License-Identifier: Apache-2.0
//! One HTTP POST under one wall deadline (`mmnotify_send._send` and its helpers), on std sockets.
//!
//! No redirects (a 3xx is returned as it is; no Location is read), at most RESPONSE_MAX + 1 body bytes read, no
//! request byte sent after the deadline. Python's watchdog thread is not needed here: every socket operation gets
//! the time left until the deadline as its timeout, so a server that trickles bytes cannot hold a call past it, and
//! no other descriptor is ever touched. Plain http goes only to a loopback host (the URL rules) and never through a
//! proxy; https may use an `http://` CONNECT proxy from the environment.

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::url::{is_loopback, urlsplit};

/// Bytes read from a response body.
pub(crate) const RESPONSE_MAX: usize = 64 << 10;
/// http.client's longest status, header or chunk-size line.
const MAXLINE: usize = 65536;
/// http.client's most header lines.
const MAXHEADERS: usize = 100;

/// A failed delivery on the network: the classes `_net_detail` tells apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NetError {
    Timeout,
    CertUntrusted,
    Tls,
    Dns,
    Proxy,
    Refused,
    /// http.client's HTTPException: no valid HTTP answer.
    BadHttp,
    Reset,
    /// Another OSError: its Python class name.
    Os(&'static str),
}

impl NetError {
    /// `_net_detail`: fixed words.
    pub(crate) fn detail(&self) -> String {
        match self {
            NetError::Timeout => "timed out".into(),
            NetError::CertUntrusted => "TLS certificate not trusted".into(),
            NetError::Tls => "TLS error".into(),
            NetError::Dns => "DNS lookup failed".into(),
            NetError::Proxy => "proxy failed".into(),
            NetError::Refused => "connection refused".into(),
            NetError::BadHttp => "no valid HTTP answer".into(),
            NetError::Reset => "connection reset".into(),
            NetError::Os(name) => format!("network error ({name})"),
        }
    }
}

/// An io::Error as Python's OSError subclass would be classified.
pub(crate) fn from_io(e: &io::Error) -> NetError {
    use io::ErrorKind as K;
    match e.kind() {
        K::TimedOut | K::WouldBlock => NetError::Timeout,
        K::ConnectionRefused => NetError::Refused,
        K::ConnectionReset => NetError::Reset,
        K::ConnectionAborted => NetError::Os("ConnectionAbortedError"),
        K::BrokenPipe => NetError::Os("BrokenPipeError"),
        K::PermissionDenied => NetError::Os("PermissionError"),
        K::Interrupted => NetError::Os("InterruptedError"),
        K::NotFound => NetError::Os("FileNotFoundError"),
        K::UnexpectedEof => NetError::BadHttp,
        _ => NetError::Os("OSError"),
    }
}

/// The time left until the deadline, or Timeout (`_remaining`).
pub(crate) fn remaining(deadline: Instant) -> Result<Duration, NetError> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(NetError::Timeout)
    } else {
        Ok(left)
    }
}

/// A connection for the request and the response: every socket read and write under it is bounded by the
/// delivery's deadline ([`DeadlineSock`]).
pub(crate) trait Conn: Read + Write + Send {}

/// A connected socket under one absolute deadline (R3a B3). Before EACH socket read or write it sets the time left
/// as that operation's timeout, and at the deadline it fails with TimedOut without touching the socket. rustls
/// reads and writes through it, so its own loops (the handshake's `complete_io`, a record read in pieces) cannot
/// outlast the deadline: a server that trickles bytes gets at most the time left, never a fresh timeout per byte.
/// No request byte is written after the deadline (contract 4d.4).
#[derive(Debug)]
pub(crate) struct DeadlineSock {
    sock: TcpStream,
    deadline: Instant,
}

impl DeadlineSock {
    pub(crate) fn new(sock: TcpStream, deadline: Instant) -> DeadlineSock {
        DeadlineSock { sock, deadline }
    }

    fn left(&self) -> io::Result<Duration> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            Err(io::Error::new(io::ErrorKind::TimedOut, "deadline"))
        } else {
            Ok(left)
        }
    }
}

/// A socket timeout (EAGAIN on a timed-out read or write) is the deadline.
fn timed(r: io::Result<usize>) -> io::Result<usize> {
    match r {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) =>
        {
            Err(io::Error::new(io::ErrorKind::TimedOut, "deadline"))
        }
        r => r,
    }
}

impl Read for DeadlineSock {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.left()?;
        self.sock.set_read_timeout(Some(left))?;
        timed(self.sock.read(buf))
    }
}

impl Write for DeadlineSock {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let left = self.left()?;
        self.sock.set_write_timeout(Some(left))?;
        timed(self.sock.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.left()?;
        self.sock.flush()
    }
}

impl Conn for DeadlineSock {}

/// The https proxy of the environment: (host, port, Proxy-Authorization value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Proxy {
    pub host: String,
    pub port: u16,
    pub auth: Option<String>,
}

/// `urllib.request.getproxies_environment()`: `<scheme>_proxy` variables, any case; a lower-case name wins over
/// the others, an empty lower-case one removes the scheme; HTTP_PROXY is ignored under CGI (REQUEST_METHOD).
pub(crate) fn env_proxies(vars: &[(String, String)]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let set = |out: &mut Vec<(String, String)>, k: String, v: Option<String>| {
        out.retain(|(n, _)| *n != k);
        if let Some(v) = v {
            out.push((k, v));
        }
    };
    for (name, value) in vars {
        let lower = name.to_lowercase();
        if !value.is_empty()
            && let Some(scheme) = lower.strip_suffix("_proxy")
        {
            set(&mut out, scheme.to_string(), Some(value.clone()));
        }
    }
    if vars.iter().any(|(n, _)| n == "REQUEST_METHOD") {
        out.retain(|(n, _)| n != "http");
    }
    for (name, value) in vars {
        if let Some(stem) = name.strip_suffix("_proxy") {
            let scheme = stem.to_lowercase();
            set(
                &mut out,
                scheme,
                if value.is_empty() {
                    None
                } else {
                    Some(value.clone())
                },
            );
        }
    }
    out
}

/// `urllib.request.proxy_bypass_environment(host, proxies)`: the `no` entry (no_proxy) names the host.
pub(crate) fn proxy_bypass(host: &str, proxies: &[(String, String)]) -> bool {
    let Some(no_proxy) = proxies
        .iter()
        .find(|(k, _)| k == "no")
        .map(|(_, v)| v.as_str())
    else {
        return false;
    };
    if no_proxy == "*" {
        return true;
    }
    let host = host.to_lowercase();
    // _splitport: re.fullmatch('(.*):([0-9]*)', host)
    let hostonly = match host.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => h.to_string(),
        _ => host.clone(),
    };
    for name in no_proxy.split(',') {
        let name = mm_base::py::strip(name, None);
        if name.is_empty() {
            continue;
        }
        let name = name.trim_start_matches('.').to_lowercase();
        if hostonly == name || host == name {
            return true;
        }
        let dotted = format!(".{name}");
        if hostonly.ends_with(&dotted) || host.ends_with(&dotted) {
            return true;
        }
    }
    false
}

/// `urllib.parse.unquote`: %XX sequences decoded as UTF-8, invalid bytes replaced.
fn unquote(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0usize;
    while let Some(&c) = b.get(i) {
        let hex = |j: usize| b.get(j).and_then(|x| char::from(*x).to_digit(16));
        match (c, hex(i.saturating_add(1)), hex(i.saturating_add(2))) {
            (b'%', Some(h), Some(l)) => {
                out.push(u8::try_from(h.saturating_mul(16).saturating_add(l)).unwrap_or(0));
                i = i.saturating_add(3);
            }
            _ => {
                out.push(c);
                i = i.saturating_add(1);
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Standard base64 with padding.
fn base64(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let ch = |n: u32| char::from(*A.get(usize::try_from(n & 63).unwrap_or(0)).unwrap_or(&b'A'));
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b0 = u32::from(*chunk.first().unwrap_or(&0));
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ch(n >> 18));
        out.push(ch(n >> 12));
        out.push(if chunk.len() > 1 { ch(n >> 6) } else { '=' });
        out.push(if chunk.len() > 2 { ch(n) } else { '=' });
    }
    out
}

/// `_proxy_for(host)`: the https proxy the environment names for host, or None. Only http:// proxies.
/// (Python on macOS also reads the system proxy settings when no proxy variable is set; not ported.)
pub(crate) fn proxy_for(host: &str, vars: &[(String, String)]) -> Result<Option<Proxy>, NetError> {
    let proxies = env_proxies(vars);
    let Some(value) = proxies
        .iter()
        .find(|(k, _)| k == "https")
        .map(|(_, v)| v.clone())
    else {
        return Ok(None);
    };
    if proxy_bypass(host, &proxies) {
        return Ok(None);
    }
    let full = if value.contains("://") {
        value
    } else {
        format!("http://{value}")
    };
    let parts = urlsplit(&full).map_err(|_| NetError::Proxy)?;
    let port = parts.port().map_err(|_| NetError::Proxy)?;
    let port = match port {
        None | Some(0) => 80,
        Some(p) => p,
    };
    let Some(phost) = parts.hostname().filter(|_| parts.scheme == "http") else {
        return Err(NetError::Proxy);
    };
    let auth = match parts.userinfo() {
        (Some(u), p) => {
            let pair = format!("{}:{}", unquote(&u), unquote(&p.unwrap_or_default()));
            Some(format!("Basic {}", base64(pair.as_bytes())))
        }
        _ => None,
    };
    Ok(Some(Proxy {
        host: phost,
        port,
        auth,
    }))
}

fn env_vars() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

/// A numeric address of a host name, as getaddrinfo(AI_NUMERICHOST) gives it (an IPv6 scope must be a number).
fn numeric(host: &str, port: u16) -> Option<SocketAddr> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Some(SocketAddr::new(ip, port));
    }
    let (addr, scope) = host.split_once('%')?;
    let ip: std::net::Ipv6Addr = addr.parse().ok()?;
    let scope: u32 = scope.parse().ok()?;
    Some(SocketAddr::V6(std::net::SocketAddrV6::new(
        ip, port, 0, scope,
    )))
}

/// `_route`: (proxy, addresses). A loopback literal needs no lookup and never a proxy. Otherwise the proxy choice
/// and the DNS lookup run in a helper thread that is waited for until the deadline at most; a late answer is
/// dropped and never leads to a connection.
fn route(
    host: &str,
    port: u16,
    tls: bool,
    deadline: Instant,
) -> Result<(Option<Proxy>, Vec<SocketAddr>), NetError> {
    let loop_host = is_loopback(host);
    if loop_host {
        if let Some(a) = numeric(host, port) {
            return Ok((None, vec![a]));
        }
        if host != "localhost" {
            return Err(NetError::Dns);
        }
    }
    let (tx, rx) = mpsc::channel();
    let host_owned = host.to_string();
    let vars = env_vars();
    let spawned = std::thread::Builder::new()
        .name("mm-notify-lookup".into())
        .spawn(move || {
            let answer = (|| {
                let proxy = if tls && !loop_host {
                    proxy_for(&host_owned, &vars)?
                } else {
                    None
                };
                let target = match &proxy {
                    Some(p) => (p.host.clone(), p.port),
                    None => (host_owned.clone(), port),
                };
                let addrs: Vec<SocketAddr> = (target.0.as_str(), target.1)
                    .to_socket_addrs()
                    .map_err(|_| NetError::Dns)?
                    .collect();
                Ok((proxy, addrs))
            })();
            let _ = tx.send(answer);
        });
    if spawned.is_err() {
        return Err(NetError::Os("RuntimeError"));
    }
    match rx.recv_timeout(remaining(deadline)?) {
        Ok(answer) => answer,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(NetError::Timeout),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(NetError::Dns),
    }
}

/// `_connect`: the first address that connects; a timeout ends the attempt at once.
fn connect(addrs: &[SocketAddr], deadline: Instant) -> Result<TcpStream, NetError> {
    let mut last = NetError::Os("OSError");
    for a in addrs {
        match TcpStream::connect_timeout(a, remaining(deadline)?) {
            Ok(s) => return Ok(s),
            Err(e) => {
                let n = from_io(&e);
                if n == NetError::Timeout {
                    return Err(n);
                }
                last = n;
            }
        }
    }
    Err(last)
}

/// A buffered reader over a connection, every read bounded by the deadline.
struct Wire<'a> {
    conn: &'a mut dyn Conn,
    buf: Vec<u8>,
    pos: usize,
    deadline: Instant,
    eof: bool,
}

impl Wire<'_> {
    fn fill(&mut self) -> Result<bool, NetError> {
        if self.pos < self.buf.len() {
            return Ok(true);
        }
        if self.eof {
            return Ok(false);
        }
        remaining(self.deadline)?;
        let mut chunk = vec![0u8; 8192];
        loop {
            match self.conn.read(&mut chunk) {
                Ok(0) => {
                    self.eof = true;
                    return Ok(false);
                }
                Ok(n) => {
                    chunk.truncate(n);
                    self.buf = chunk;
                    self.pos = 0;
                    return Ok(true);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                // a TLS peer that closes without close_notify: an end of file (Python's suppress_ragged_eofs)
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    self.eof = true;
                    return Ok(false);
                }
                Err(e) => return Err(from_io(&e)),
            }
        }
    }

    /// `readline(limit)`: up to and with the next line feed, at most limit bytes.
    fn readline(&mut self, limit: usize) -> Result<Vec<u8>, NetError> {
        let mut out = Vec::new();
        while out.len() < limit && self.fill()? {
            let avail = self.buf.get(self.pos..).unwrap_or(&[]);
            let room = limit.saturating_sub(out.len());
            let take = avail
                .iter()
                .take(room)
                .position(|b| *b == b'\n')
                .map(|i| i.saturating_add(1));
            let n = take.unwrap_or(avail.len().min(room));
            out.extend_from_slice(avail.get(..n).unwrap_or(&[]));
            self.pos = self.pos.saturating_add(n);
            if take.is_some() {
                break;
            }
        }
        Ok(out)
    }

    /// Up to n bytes (fewer only at the end of the stream).
    fn read_upto(&mut self, n: usize) -> Result<Vec<u8>, NetError> {
        let mut out = Vec::new();
        while out.len() < n && self.fill()? {
            let avail = self.buf.get(self.pos..).unwrap_or(&[]);
            let k = avail.len().min(n.saturating_sub(out.len()));
            out.extend_from_slice(avail.get(..k).unwrap_or(&[]));
            self.pos = self.pos.saturating_add(k);
        }
        Ok(out)
    }

    /// `_safe_read(n)`: exactly n bytes, else BadHttp (IncompleteRead).
    fn exact(&mut self, n: usize) -> Result<Vec<u8>, NetError> {
        let out = self.read_upto(n)?;
        if out.len() < n {
            Err(NetError::BadHttp)
        } else {
            Ok(out)
        }
    }
}

/// The parts of a response head the body read needs.
struct Head {
    status: u16,
    chunked: bool,
    length: Option<usize>,
}

/// http.client's `begin()`: the status line (100 Continue answers skipped), at most 100 header lines, the
/// version, Transfer-Encoding and Content-Length.
fn read_head(w: &mut Wire<'_>) -> Result<Head, NetError> {
    let status = loop {
        let line = w.readline(MAXLINE.saturating_add(1))?;
        if line.len() > MAXLINE || line.is_empty() {
            return Err(NetError::BadHttp);
        }
        let text: String = line.iter().map(|b| char::from(*b)).collect();
        let words = mm_base::py::split_ws(&text);
        let (version, code) = match (words.first(), words.get(1)) {
            (Some(v), Some(c)) => (*v, *c),
            _ => return Err(NetError::BadHttp),
        };
        if !version.starts_with("HTTP/") {
            return Err(NetError::BadHttp);
        }
        if code.len() != 3 || !code.chars().all(|c| c.is_ascii_digit()) || code.starts_with('0') {
            return Err(NetError::BadHttp);
        }
        let status: u16 = code.parse().map_err(|_| NetError::BadHttp)?;
        if status != 100 {
            if !(version == "HTTP/1.0" || version == "HTTP/0.9" || version.starts_with("HTTP/1.")) {
                return Err(NetError::BadHttp);
            }
            break status;
        }
        loop {
            let skip = w.readline(MAXLINE.saturating_add(1))?;
            if skip.len() > MAXLINE {
                return Err(NetError::BadHttp);
            }
            if skip.iter().all(|b| b.is_ascii_whitespace()) {
                break;
            }
        }
    };
    let mut headers: Vec<(String, String)> = Vec::new();
    loop {
        let line = w.readline(MAXLINE.saturating_add(1))?;
        if line.len() > MAXLINE {
            return Err(NetError::BadHttp);
        }
        if line == b"\r\n" || line == b"\n" || line.is_empty() {
            break;
        }
        if headers.len() >= MAXHEADERS {
            return Err(NetError::BadHttp);
        }
        let text: String = line.iter().map(|b| char::from(*b)).collect();
        if let Some((k, v)) = text.split_once(':') {
            headers.push((
                k.trim().to_ascii_lowercase(),
                mm_base::py::strip(v, None).to_string(),
            ));
        } else {
            headers.push((String::new(), String::new()));
        }
    }
    let get = |k: &str| {
        headers
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    };
    let chunked = get("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked"));
    let mut length = if chunked {
        None
    } else {
        get("content-length")
            .and_then(mm_base::py::parse_int)
            .and_then(|n| usize::try_from(n).ok())
    };
    if status == 204 || status == 304 || (100..200).contains(&status) {
        length = Some(0);
    }
    Ok(Head {
        status,
        chunked,
        length,
    })
}

/// Python `int(line, 16)` of a chunk-size line (white space, `0x`, `_` between digits); a negative size is an error.
fn chunk_size(line: &[u8]) -> Option<usize> {
    let line = match line.iter().position(|b| *b == b';') {
        Some(i) => line.get(..i).unwrap_or(&[]),
        None => line,
    };
    let text: String = line.iter().map(|b| char::from(*b)).collect();
    let t = mm_base::py::strip(&text, None);
    let t = t.strip_prefix('+').unwrap_or(t);
    let t = t
        .strip_prefix("0x")
        .or_else(|| t.strip_prefix("0X"))
        .unwrap_or(t);
    if t.is_empty() || t.starts_with('_') || t.ends_with('_') || t.contains("__") {
        return None;
    }
    let digits: String = t.chars().filter(|c| *c != '_').collect();
    usize::from_str_radix(&digits, 16).ok()
}

/// `response.read(amt)`: the body bytes (at most amt).
fn read_body(w: &mut Wire<'_>, head: &Head, amt: usize) -> Result<usize, NetError> {
    if head.chunked {
        let mut got = 0usize;
        let mut first = true;
        loop {
            if !first {
                w.exact(2)?;
            }
            first = false;
            let line = w.readline(MAXLINE.saturating_add(1))?;
            if line.len() > MAXLINE {
                return Err(NetError::BadHttp);
            }
            let size = chunk_size(&line).ok_or(NetError::BadHttp)?;
            if size == 0 {
                loop {
                    let t = w.readline(MAXLINE.saturating_add(1))?;
                    if t.len() > MAXLINE {
                        return Err(NetError::BadHttp);
                    }
                    if t.is_empty() || t == b"\r\n" || t == b"\n" {
                        break;
                    }
                }
                return Ok(got);
            }
            let want = amt.saturating_sub(got);
            if want <= size {
                w.exact(want)?;
                return Ok(got.saturating_add(want));
            }
            w.exact(size)?;
            got = got.saturating_add(size);
        }
    }
    let n = match head.length {
        Some(l) => l.min(amt),
        None => amt,
    };
    Ok(w.read_upto(n)?.len())
}

/// The request head as http.client writes it: request line, Host, Accept-Encoding, Content-Length, the headers.
fn request_head(
    host: &str,
    port: u16,
    default_port: u16,
    path: &str,
    headers: &[(String, String)],
    len: usize,
) -> String {
    let h = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let host_value = if port == default_port {
        h
    } else {
        format!("{h}:{port}")
    };
    let mut out = format!(
        "POST {path} HTTP/1.1\r\nHost: {host_value}\r\nAccept-Encoding: identity\r\nContent-Length: {len}\r\n"
    );
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    out
}

/// `_tunnel`: a CONNECT through the proxy; anything but 200 is a proxy failure.
fn tunnel(
    sock: &mut DeadlineSock,
    host: &str,
    port: u16,
    auth: Option<&str>,
    deadline: Instant,
) -> Result<(), NetError> {
    let authority = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let mut lines = vec![
        format!("CONNECT {authority} HTTP/1.1"),
        format!("Host: {authority}"),
    ];
    if let Some(a) = auth {
        lines.push(format!("Proxy-Authorization: {a}"));
    }
    let req = format!("{}\r\n\r\n", lines.join("\r\n"));
    remaining(deadline)?;
    sock.write_all(req.as_bytes()).map_err(|e| from_io(&e))?;
    let mut w = Wire {
        conn: sock,
        buf: Vec::new(),
        pos: 0,
        deadline,
        eof: false,
    };
    match read_head(&mut w) {
        Ok(h) if h.status == 200 => Ok(()),
        Ok(_) | Err(NetError::BadHttp) => Err(NetError::Proxy),
        Err(e) => Err(e),
    }
}

/// `_send`: one POST; (status, note) for any HTTP answer, 3xx included. Network failures and the deadline are
/// errors; the deadline is checked right before the request is sent.
pub(crate) fn send(
    url: &str,
    headers: &[(String, String)],
    body: &[u8],
    deadline: Instant,
) -> Result<(u16, String), NetError> {
    let parts = urlsplit(url).map_err(|_| NetError::Os("InvalidURL"))?;
    let host = parts.hostname().ok_or(NetError::Os("InvalidURL"))?;
    let tls = parts.scheme == "https";
    let default_port = if tls { 443 } else { 80 };
    let port = match parts.port().map_err(|_| NetError::Os("InvalidURL"))? {
        None | Some(0) => default_port,
        Some(p) => p,
    };
    let (proxy, addrs) = route(&host, port, tls, deadline)?;
    let mut sock = DeadlineSock::new(connect(&addrs, deadline)?, deadline);
    let path = if parts.path.is_empty() {
        "/".to_string()
    } else {
        parts.path.clone()
    };
    let late = |e: NetError| {
        if Instant::now() >= deadline {
            NetError::Timeout
        } else {
            e
        }
    };
    if let Some(p) = &proxy {
        tunnel(&mut sock, &host, port, p.auth.as_deref(), deadline).map_err(late)?;
    }
    let mut conn: Box<dyn Conn> = if tls {
        crate::tls::wrap(sock, &host, deadline).map_err(late)?
    } else {
        Box::new(sock)
    };
    let head = request_head(&host, port, default_port, &path, headers, body.len());
    let mut wire_bytes = head.into_bytes();
    wire_bytes.extend_from_slice(body);
    remaining(deadline)?; // the last check before any request byte is sent (DeadlineSock checks each write too)
    conn.write_all(&wire_bytes).map_err(|e| late(from_io(&e)))?;
    conn.flush().map_err(|e| late(from_io(&e)))?;
    let mut w = Wire {
        conn: conn.as_mut(),
        buf: Vec::new(),
        pos: 0,
        deadline,
        eof: false,
    };
    let head = read_head(&mut w).map_err(late)?;
    if Instant::now() >= deadline {
        return Err(NetError::Timeout);
    }
    let mut note = format!("HTTP {}", head.status);
    match read_body(&mut w, &head, RESPONSE_MAX.saturating_add(1)) {
        Ok(n) if n > RESPONSE_MAX => {
            note.push_str(&format!(" (response cut at {RESPONSE_MAX} bytes)"))
        }
        Ok(_) => {}
        Err(_) if Instant::now() >= deadline => note.push_str(" (response not read in time)"),
        Err(_) => note.push_str(" (response not read)"),
    }
    Ok((head.status, note))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(a, b)| ((*a).to_string(), (*b).to_string()))
            .collect()
    }

    #[test]
    fn proxies_as_urllib() {
        let p = env_proxies(&vars(&[
            ("HTTPS_PROXY", "http://a:1"),
            ("https_proxy", "http://b:2"),
        ]));
        assert_eq!(p, vec![("https".to_string(), "http://b:2".to_string())]);
        let p = env_proxies(&vars(&[("HTTPS_PROXY", "http://a:1"), ("https_proxy", "")]));
        assert!(p.is_empty());
        let p = env_proxies(&vars(&[("HTTP_PROXY", "x"), ("REQUEST_METHOD", "GET")]));
        assert!(p.is_empty());
        let np = vars(&[("no", "example.net, .local,,x.org:8080")]);
        assert!(proxy_bypass("api.example.net", &np));
        assert!(proxy_bypass("example.net", &np));
        assert!(proxy_bypass("a.local", &np));
        assert!(!proxy_bypass("example.org", &np));
        assert!(proxy_bypass("anything", &vars(&[("no", "*")])));
        let got = proxy_for(
            "x.net",
            &vars(&[("https_proxy", "u%40:p%3A@Proxy.Example:3128")]),
        )
        .unwrap()
        .unwrap();
        assert_eq!(got.host, "proxy.example");
        assert_eq!(got.port, 3128);
        assert_eq!(
            got.auth.as_deref(),
            Some(format!("Basic {}", base64(b"u@:p:")).as_str())
        );
        assert_eq!(
            proxy_for("x.net", &vars(&[("https_proxy", "https://p:1")])),
            Err(NetError::Proxy)
        );
        assert_eq!(proxy_for("x.net", &vars(&[])), Ok(None));
    }

    #[test]
    fn base64_and_chunks() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(chunk_size(b"1a\r\n"), Some(26));
        assert_eq!(chunk_size(b"0x10;ext\r\n"), Some(16));
        assert_eq!(chunk_size(b"zz\r\n"), None);
        assert_eq!(unquote("a%2Fb%zz"), "a/b%zz");
    }

    #[test]
    fn head_as_http_client() {
        let h = request_head(
            "127.0.0.1",
            8080,
            80,
            "/",
            &[("Content-Type".into(), "application/json".into())],
            2,
        );
        assert_eq!(
            h,
            "POST / HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nAccept-Encoding: identity\r\nContent-Length: 2\r\nContent-Type: application/json\r\n\r\n"
        );
        let h = request_head("::1", 443, 443, "/x", &[], 0);
        assert!(h.starts_with("POST /x HTTP/1.1\r\nHost: [::1]\r\n"));
    }
}
