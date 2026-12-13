// SPDX-License-Identifier: Apache-2.0
//! https deliveries against a local rustls server with certificates made for the test by the `openssl` command
//! (skipped when it is missing), after test_notify_send.py's 4d.7 cases: a CA-signed certificate for 127.0.0.1
//! and for localhost delivers; a certificate of the same CA for another host name, or one from an unknown CA, is
//! refused before any request byte is sent; a TLS 1.2-only server works.
//!
//! The trust store is the test CA through SSL_CERT_FILE. Setting the environment in this process would need
//! `unsafe`, so the parent test makes the certificates and runs the ignored `tls_child` test in a child process
//! with SSL_CERT_FILE set.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use serde_json::{Map, Value, json};

const CNF: &str = "[req]
distinguished_name = dn
[dn]
[v3_ca]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign,cRLSign
subjectKeyIdentifier = hash
[leaf]
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature,keyEncipherment
extendedKeyUsage = serverAuth
subjectAltName = IP:127.0.0.1,DNS:localhost
[other]
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature,keyEncipherment
extendedKeyUsage = serverAuth
subjectAltName = DNS:other.example
";

fn openssl(dir: &Path, args: &[&str]) -> bool {
    Command::new("openssl")
        .args(args)
        .current_dir(dir)
        .output()
        .is_ok_and(|o| o.status.success())
}

/// ca.pem/ca.key, leaf.pem/leaf.key (127.0.0.1, localhost), other.pem/other.key (other.example), all from ca;
/// rogue.pem/rogue.key: a self-signed CA used as a server certificate. false when openssl is missing or fails.
fn make_certs(dir: &Path) -> bool {
    std::fs::write(dir.join("t.cnf"), CNF).unwrap();
    let ca = [
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-keyout",
        "ca.key",
        "-out",
        "ca.pem",
        "-days",
        "2",
        "-subj",
        "/CN=mm-test-ca",
        "-config",
        "t.cnf",
        "-extensions",
        "v3_ca",
    ];
    let rogue = [
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-keyout",
        "rogue.key",
        "-out",
        "rogue.pem",
        "-days",
        "2",
        "-subj",
        "/CN=127.0.0.1",
        "-config",
        "t.cnf",
        "-extensions",
        "leaf",
    ];
    if !openssl(dir, &ca) || !openssl(dir, &rogue) {
        return false;
    }
    for name in ["leaf", "other"] {
        let key = format!("{name}.key");
        let csr = format!("{name}.csr");
        let pem = format!("{name}.pem");
        let req = [
            "req",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            &key,
            "-out",
            &csr,
            "-subj",
            "/CN=mm-test",
            "-config",
            "t.cnf",
        ];
        let sign = [
            "x509",
            "-req",
            "-in",
            &csr,
            "-CA",
            "ca.pem",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-out",
            &pem,
            "-days",
            "2",
            "-extfile",
            "t.cnf",
            "-extensions",
            name,
        ];
        if !openssl(dir, &req) || !openssl(dir, &sign) {
            return false;
        }
    }
    true
}

#[test]
fn https_delivery_checks_chain_and_name() {
    let dir = std::env::temp_dir().join(format!("mm-c10-tls-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    if !make_certs(&dir) {
        eprintln!("skipped: no usable openssl command");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "tls_child",
            "--ignored",
            "--nocapture",
            "--test-threads",
            "1",
        ])
        .env("SSL_CERT_FILE", dir.join("ca.pem"))
        .env_remove("SSL_CERT_DIR")
        .env("MM_C10_TLS_DIR", &dir)
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("1 passed"), "{text}");
}

/// A TLS server on 127.0.0.1 with the named certificate; it records each request body and answers 200.
fn server(dir: &Path, name: &str, tls12_only: bool) -> (u16, Arc<Mutex<Vec<Vec<u8>>>>) {
    server_with(dir, name, tls12_only, false)
}

/// drip: answer 200 with a 1000-byte body, then send the body one byte every 0.3 s.
fn server_with(
    dir: &Path,
    name: &str,
    tls12_only: bool,
    drip: bool,
) -> (u16, Arc<Mutex<Vec<Vec<u8>>>>) {
    let certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_file_iter(dir.join(format!("{name}.pem")))
            .unwrap()
            .map(Result::unwrap)
            .collect();
    let key = PrivateKeyDer::from_pem_file(dir.join(format!("{name}.key"))).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let versions: &[&rustls::SupportedProtocolVersion] = if tls12_only {
        &[&rustls::version::TLS12]
    } else {
        &[&rustls::version::TLS13, &rustls::version::TLS12]
    };
    let cfg = Arc::new(
        ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(versions)
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .unwrap(),
    );
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    std::thread::spawn(move || {
        for sock in l.incoming() {
            let Ok(sock) = sock else { continue };
            let _ = sock.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let Ok(conn) = ServerConnection::new(cfg.clone()) else {
                continue;
            };
            let mut tls = StreamOwned::new(conn, sock);
            let mut r = BufReader::new(&mut tls);
            let mut len = 0usize;
            let mut ok = false;
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    ok = true;
                    break;
                }
            }
            if !ok {
                continue;
            }
            let mut body = vec![0u8; len];
            if r.read_exact(&mut body).is_err() {
                continue;
            }
            drop(r);
            s2.lock().unwrap().push(body);
            if drip {
                let _ = tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n");
                let _ = tls.flush();
                for _ in 0..30 {
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    if tls.write_all(b"x").and_then(|()| tls.flush()).is_err() {
                        break;
                    }
                }
                continue;
            }
            let _ = tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            tls.conn.send_close_notify();
            let _ = tls.flush();
        }
    });
    (port, seen)
}

fn cfg(url: &str) -> Map<String, Value> {
    json!({"service": "ntfy", "url": url, "topic": "mm-alerts"})
        .as_object()
        .unwrap()
        .clone()
}

fn msg() -> mm_notify::Msg {
    mm_notify::Msg {
        title: "t".into(),
        text: "x".into(),
        level: "normal".into(),
        sender: "mm".into(),
        tags: vec![],
    }
}

#[test]
#[ignore = "run by https_delivery_checks_chain_and_name in a child process with SSL_CERT_FILE"]
fn tls_child() {
    let dir = PathBuf::from(std::env::var("MM_C10_TLS_DIR").unwrap());
    let (port, seen) = server(&dir, "leaf", false);
    let r = mm_notify::deliver(
        &cfg(&format!("https://127.0.0.1:{port}")),
        None,
        &msg(),
        5.0,
    )
    .unwrap();
    assert_eq!(
        (r.ok, r.status, r.detail.as_str()),
        (true, Some(200), "HTTP 200"),
        "{r:?}"
    );
    let r = mm_notify::deliver(
        &cfg(&format!("https://localhost:{port}/base")),
        None,
        &msg(),
        5.0,
    )
    .unwrap();
    assert!(r.ok, "{r:?}");
    assert_eq!(seen.lock().unwrap().len(), 2);
    let body: Value = serde_json::from_slice(&seen.lock().unwrap()[0]).unwrap();
    assert_eq!(body["title"], "[mm] t");
    // the same CA, another host name: refused, no request
    let (port, seen) = server(&dir, "other", false);
    let r = mm_notify::deliver(
        &cfg(&format!("https://127.0.0.1:{port}")),
        None,
        &msg(),
        5.0,
    )
    .unwrap();
    assert_eq!(
        (r.ok, r.status, r.error.as_deref(), r.detail.as_str()),
        (
            false,
            None,
            Some("E_NOTIFY_NET"),
            "TLS certificate not trusted"
        )
    );
    assert!(seen.lock().unwrap().is_empty());
    // a certificate from an unknown CA: refused, no request
    let (port, seen) = server(&dir, "rogue", false);
    let r = mm_notify::deliver(
        &cfg(&format!("https://127.0.0.1:{port}")),
        None,
        &msg(),
        5.0,
    )
    .unwrap();
    assert_eq!(r.detail, "TLS certificate not trusted", "{r:?}");
    assert!(seen.lock().unwrap().is_empty());
    // TLS 1.2 is allowed
    let (port, seen) = server(&dir, "leaf", true);
    let r = mm_notify::deliver(
        &cfg(&format!("https://127.0.0.1:{port}")),
        None,
        &msg(),
        5.0,
    )
    .unwrap();
    assert!(r.ok, "{r:?}");
    assert_eq!(seen.lock().unwrap().len(), 1);
    // R3a B3: a body trickled over TLS ends at the deadline; the service's answer counts
    let (port, _) = server_with(&dir, "leaf", false, true);
    let t = std::time::Instant::now();
    let r = mm_notify::deliver(
        &cfg(&format!("https://127.0.0.1:{port}")),
        None,
        &msg(),
        1.0,
    )
    .unwrap();
    let took = t.elapsed().as_secs_f64();
    assert!(took < 1.8, "{took}");
    assert_eq!(
        (r.ok, r.detail.as_str()),
        (true, "HTTP 200 (response not read in time)"),
        "{r:?}"
    );
}

/// R3a B3 (TLS handshake): a server that starts a long handshake record and then sends one byte every 0.3 s keeps
/// rustls inside its read loop; the deadline still ends the delivery. Needs no certificate: the handshake never
/// completes.
#[test]
fn a_trickled_handshake_cannot_pass_the_deadline() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = l.accept() {
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf); // the ClientHello
            let _ = s.write_all(&[0x16, 0x03, 0x03, 0x40, 0x00]); // a handshake record of 16384 bytes
            for _ in 0..30 {
                std::thread::sleep(std::time::Duration::from_millis(300));
                if s.write_all(&[0x02]).is_err() {
                    break;
                }
            }
        }
    });
    let t = std::time::Instant::now();
    let r = mm_notify::deliver(
        &cfg(&format!("https://127.0.0.1:{port}")),
        None,
        &msg(),
        1.0,
    )
    .unwrap();
    let took = t.elapsed().as_secs_f64();
    assert!(took < 1.8, "{took}");
    assert_eq!(
        (r.ok, r.error.as_deref(), r.detail.as_str()),
        (false, Some("E_NOTIFY_NET"), "timed out"),
        "{r:?}"
    );
}
