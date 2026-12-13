// SPDX-License-Identifier: Apache-2.0
//! https peers (`mm collect` status and storage fetches) against a local rustls server, with certificates made for
//! the test by the `openssl` command (skipped when it is missing): a CA-signed certificate for 127.0.0.1 and for
//! localhost is read; a certificate of the same CA for another host name, or one from an unknown CA, is refused
//! before any request byte is sent; a TLS 1.2-only server works.
//!
//! The trust store is the test CA through SSL_CERT_FILE. Setting the environment in this process would need
//! `unsafe`, so the parent test makes the certificates and runs the ignored `tls_child` test in a child process
//! with SSL_CERT_FILE set (as mm-notify's tls test does).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)] // test code (PORT.md)

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use mm_export::fleet::{self, FleetError};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};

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
fn https_fetch_checks_chain_and_name() {
    let dir = std::env::temp_dir().join(format!("mm-c12-tls-{}", std::process::id()));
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
        .env("MM_C12_TLS_DIR", &dir)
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

/// A TLS server on 127.0.0.1 with the named certificate; it records each request line and answers 200 "ok".
fn server(dir: &Path, name: &str, tls12_only: bool) -> (u16, Arc<Mutex<Vec<String>>>) {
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
            let mut first = String::new();
            if r.read_line(&mut first).unwrap_or(0) == 0 {
                continue;
            }
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
            }
            drop(r);
            s2.lock().unwrap().push(first.trim_end().to_string());
            let _ = tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            tls.conn.send_close_notify();
            let _ = tls.flush();
        }
    });
    (port, seen)
}

#[test]
#[ignore = "run by https_fetch_checks_chain_and_name in a child process with SSL_CERT_FILE"]
fn tls_child() {
    let dir = PathBuf::from(std::env::var("MM_C12_TLS_DIR").unwrap());
    let (port, seen) = server(&dir, "leaf", false);
    assert_eq!(
        fleet::http_get(&format!("https://127.0.0.1:{port}/status.json"), 5.0, 100),
        Ok(b"ok".to_vec())
    );
    assert_eq!(
        fleet::http_get(&format!("https://localhost:{port}/storage.json"), 5.0, 100),
        Ok(b"ok".to_vec())
    );
    assert_eq!(
        *seen.lock().unwrap(),
        ["GET /status.json HTTP/1.1", "GET /storage.json HTTP/1.1"]
    );
    // the same CA, another host name: refused, no request
    let (port, seen) = server(&dir, "other", false);
    assert_eq!(
        fleet::http_get(&format!("https://127.0.0.1:{port}/status.json"), 5.0, 100),
        Err(FleetError::new("status request failed"))
    );
    assert!(seen.lock().unwrap().is_empty());
    // a certificate from an unknown CA: refused, no request
    let (port, seen) = server(&dir, "rogue", false);
    assert!(fleet::http_get(&format!("https://127.0.0.1:{port}/status.json"), 5.0, 100).is_err());
    assert!(seen.lock().unwrap().is_empty());
    // plain HTTP to a TLS port fails; TLS 1.2 is allowed
    assert!(fleet::http_get(&format!("http://127.0.0.1:{port}/status.json"), 2.0, 100).is_err());
    let (port, seen) = server(&dir, "leaf", true);
    assert_eq!(
        fleet::http_get(&format!("https://127.0.0.1:{port}/status.json"), 5.0, 100),
        Ok(b"ok".to_vec())
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
    // the worker path (mm collect's child process) reads https too
    let req = format!("{{\"url\": \"https://localhost:{port}/status.json\", \"timeout\": 5}}");
    assert_eq!(fleet::worker_main(req.as_bytes()), Ok(b"ok".to_vec()));
}
