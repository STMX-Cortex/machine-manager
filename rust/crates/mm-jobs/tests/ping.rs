// SPDX-License-Identifier: Apache-2.0
//! The dead-man ping's GET (review R3b B7) through a fake transport that answers from a script, and two loopback
//! tests (127.0.0.1, a server thread in this test) for the real socket and TLS paths. No test uses the network.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::io::{self, Cursor, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mm_jobs::ping::{self, Net, Stream, Transport, get, redirect_url, target};
use mm_jobs::recover::ping_with;

/// Every request: (host, port, tls, request text).
type Seen = Arc<Mutex<Vec<(String, u16, bool, String)>>>;

/// One scripted answer per connection, in order; every connection and request is recorded.
#[derive(Default)]
struct Fake {
    answers: Mutex<Vec<Result<Vec<u8>, String>>>,
    seen: Seen,
}

struct Conn {
    rd: Cursor<Vec<u8>>,
    wr: Vec<u8>,
    seen: Seen,
    key: (String, u16, bool),
}

impl Read for Conn {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if self.rd.get_ref() == b"TIMEOUT" {
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        self.rd.read(b)
    }
}

impl Write for Conn {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.wr.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        let (h, p, t) = self.key.clone();
        self.seen
            .lock()
            .unwrap()
            .push((h, p, t, String::from_utf8_lossy(&self.wr).into_owned()));
        Ok(())
    }
}

impl Fake {
    fn new(answers: &[&str]) -> Fake {
        Fake {
            answers: Mutex::new(
                answers
                    .iter()
                    .rev()
                    .map(|a| match a.strip_prefix("ERR:") {
                        Some(c) => Err(c.to_string()),
                        None => Ok(a.as_bytes().to_vec()),
                    })
                    .collect(),
            ),
            ..Fake::default()
        }
    }
    fn hosts(&self) -> Vec<(String, u16, bool)> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|(h, p, t, _)| (h.clone(), *p, *t))
            .collect()
    }
}

impl Transport for Fake {
    fn connect(
        &self,
        host: &str,
        port: u16,
        tls: bool,
        _t: Duration,
    ) -> Result<Box<dyn Stream>, String> {
        let a = self
            .answers
            .lock()
            .unwrap()
            .pop()
            .expect("no answer left")?;
        Ok(Box::new(Conn {
            rd: Cursor::new(a),
            wr: Vec::new(),
            seen: self.seen.clone(),
            key: (host.to_string(), port, tls),
        }))
    }
}

const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK";

fn redirect(code: u16, to: &str) -> String {
    format!("HTTP/1.1 {code} Moved\r\nLocation: {to}\r\nContent-Length: 0\r\n\r\n")
}

#[test]
fn https_is_asked_with_tls_and_logged_by_host() {
    let f = Fake::new(&[OK]);
    let r = ping_with("https://hc.example/ping/abc?k=secret", 10.0, &|u, t| {
        get(u, t, &f)
    });
    assert_eq!(r, "host=hc.example status=200");
    let seen = f.seen.lock().unwrap();
    assert_eq!(
        (seen[0].0.as_str(), seen[0].1, seen[0].2),
        ("hc.example", 443, true)
    );
    assert_eq!(
        seen[0].3,
        "GET /ping/abc?k=secret HTTP/1.1\r\nHost: hc.example\r\nAccept-Encoding: identity\r\n\
         User-Agent: Python-urllib/3.14\r\nConnection: close\r\n\r\n"
    );
}

#[test]
fn redirects_follow_urllib() {
    // each redirect code, absolute and relative, http to https
    for code in [301, 302, 303, 307, 308] {
        let a = redirect(code, "https://b.example:8443/x");
        let f = Fake::new(&[&a, OK]);
        assert_eq!(get("http://a.example/", 5.0, &f), Ok(200), "{code}");
        assert_eq!(
            f.hosts(),
            vec![
                ("a.example".into(), 80, false),
                ("b.example".into(), 8443, true)
            ]
        );
    }
    let a = redirect(302, "/next?q=1");
    let f = Fake::new(&[&a, OK]);
    assert_eq!(get("https://a.example/dir/p", 5.0, &f), Ok(200));
    assert!(
        f.seen.lock().unwrap()[1]
            .3
            .starts_with("GET /next?q=1 HTTP/1.1\r\nHost: a.example\r\n")
    );
    let a = redirect(302, "sub/n");
    let f = Fake::new(&[&a, OK]);
    assert_eq!(get("https://a.example/dir/p", 5.0, &f), Ok(200));
    assert!(
        f.seen.lock().unwrap()[1]
            .3
            .starts_with("GET /dir/sub/n HTTP/1.1")
    );
    // the URI header when there is no Location
    let f = Fake::new(&["HTTP/1.1 302 x\r\nURI: /u\r\n\r\n", OK]);
    assert_eq!(get("http://a.example/", 5.0, &f), Ok(200));
    // no target: HTTPError; a refused scheme: HTTPError; another status: HTTPError
    let f = Fake::new(&["HTTP/1.1 302 x\r\n\r\n"]);
    assert_eq!(get("http://a.example/", 5.0, &f), Err("HTTPError".into()));
    let a = redirect(302, "file:///etc/passwd");
    let f = Fake::new(&[&a]);
    assert_eq!(get("http://a.example/", 5.0, &f), Err("HTTPError".into()));
    for st in ["300", "304", "305", "404", "500", "101"] {
        let a = format!("HTTP/1.1 {st} x\r\nLocation: /y\r\n\r\n");
        let f = Fake::new(&[&a]);
        assert_eq!(
            get("http://a.example/", 5.0, &f),
            Err("HTTPError".into()),
            "{st}"
        );
    }
    assert_eq!(
        redirect_url("http://a/b", "http://c"),
        Ok("http://c/".into())
    );
    assert_eq!(
        redirect_url("http://a/b", "/a b"),
        Ok("http://a/a%20b".into())
    );
}

#[test]
fn at_most_ten_redirects_and_four_repeats() {
    // ten different URLs are followed; the eleventh redirect is HTTPError
    let hops: Vec<String> = (1..=10).map(|i| redirect(302, &format!("/r{i}"))).collect();
    let mut script: Vec<&str> = hops.iter().map(String::as_str).collect();
    script.push(OK);
    assert_eq!(get("http://a.example/", 5.0, &Fake::new(&script)), Ok(200));
    let hops: Vec<String> = (1..=11).map(|i| redirect(302, &format!("/r{i}"))).collect();
    let script: Vec<&str> = hops.iter().map(String::as_str).collect();
    assert_eq!(
        get("http://a.example/", 5.0, &Fake::new(&script)),
        Err("HTTPError".into())
    );
    // the same URL: four times followed, the fifth is HTTPError
    let a = redirect(302, "/loop");
    let script = vec![a.as_str(); 5];
    let f = Fake::new(&script);
    assert_eq!(get("http://a.example/", 5.0, &f), Err("HTTPError".into()));
    assert_eq!(f.hosts().len(), 5);
}

#[test]
fn failures_keep_python_classes() {
    let cases: Vec<(&str, &str)> = vec![
        ("ERR:URLError", "URLError"),
        ("", "RemoteDisconnected"),
        ("FOO 200 OK\r\n\r\n", "BadStatusLine"),
        ("HTTP/1.1 99 x\r\n\r\n", "BadStatusLine"),
        ("HTTP/1.1 abc x\r\n\r\n", "BadStatusLine"),
        ("HTTP/2 200 x\r\n\r\n", "UnknownProtocol"),
        ("TIMEOUT", "TimeoutError"),
    ];
    for (answer, class) in cases {
        let f = Fake::new(&[answer]);
        assert_eq!(
            get("http://a.example/", 5.0, &f),
            Err(class.into()),
            "{answer:?}"
        );
    }
    // 100 Continue is skipped
    let f = Fake::new(&["HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 204 No\r\n\r\n"]);
    assert_eq!(get("http://a.example/", 5.0, &f), Ok(204));
    // a line over 65536 bytes; more than 100 header lines
    let long = format!("HTTP/1.1 200 {}\r\n\r\n", "x".repeat(70_000));
    assert_eq!(
        get("http://a.example/", 5.0, &Fake::new(&[&long])),
        Err("LineTooLong".into())
    );
    let many = format!("HTTP/1.1 200 x\r\n{}\r\n", "A: b\r\n".repeat(101));
    assert_eq!(
        get("http://a.example/", 5.0, &Fake::new(&[&many])),
        Err("HTTPException".into())
    );
    // URLs: no scheme, another scheme, no host, a bad port, a control character
    let f = Fake::new(&[]);
    for (u, class) in [
        ("bad", "ValueError"),
        ("ftp://a.example/", "URLError"),
        ("file:///etc/hosts", "URLError"),
        ("http:///x", "URLError"),
        ("http://a.example:abc/", "InvalidURL"),
        ("http://u:p@a.example/", "InvalidURL"),
        ("http://a.example:70000/", "URLError"),
        ("http://a.example:-1/", "URLError"),
        ("http://a.example:99999999999999999999/", "URLError"),
        ("http://a.example/a b", "InvalidURL"),
    ] {
        assert_eq!(get(u, 5.0, &f), Err(class.into()), "{u}");
    }
    assert!(f.hosts().is_empty());
    assert_eq!(target("http://a.example:+81/").unwrap().port, 81);
    assert_eq!(target("http://a.example:8_1/").unwrap().port, 81);
    assert_eq!(target("http://a.example:/").unwrap().port, 80);
    let t = target("http://[::1]:8080/p#frag").unwrap();
    assert_eq!(
        (
            t.host.as_str(),
            t.port,
            t.host_header.as_str(),
            t.selector.as_str()
        ),
        ("::1", 8080, "[::1]:8080", "/p")
    );
}

/// A loopback server that answers one connection with `answer` and returns what it read.
fn serve_once(answer: &'static [u8]) -> (u16, std::thread::JoinHandle<Vec<u8>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut got = vec![0u8; 4096];
        let n = s.read(&mut got).unwrap_or(0);
        got.truncate(n);
        let _ = s.write_all(answer);
        got
    });
    (port, h)
}

#[test]
fn loopback_plain_and_tls() {
    // plain http on the real socket path
    let (port, h) = serve_once(b"HTTP/1.1 204 No Content\r\n\r\n");
    assert_eq!(
        get(&format!("http://127.0.0.1:{port}/p"), 5.0, &Net),
        Ok(204)
    );
    let req = String::from_utf8(h.join().unwrap()).unwrap();
    assert!(
        req.starts_with(&format!("GET /p HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n")),
        "{req}"
    );
    // https to a server that speaks no TLS: the handshake fails, URLError (as urllib wraps it)
    let (port, h) = serve_once(b"HTTP/1.1 200 OK\r\n\r\n");
    assert_eq!(
        get(&format!("https://127.0.0.1:{port}/"), 5.0, &Net),
        Err("URLError".into())
    );
    let hello = h.join().unwrap();
    assert_eq!(hello.first(), Some(&0x16), "a TLS handshake record");
    // nothing listens: URLError
    let port = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    assert_eq!(
        get(&format!("http://127.0.0.1:{port}/"), 2.0, &Net),
        Err("URLError".into())
    );
    // the TLS settings build from the trust store
    assert!(ping::client_config().is_ok());
}
