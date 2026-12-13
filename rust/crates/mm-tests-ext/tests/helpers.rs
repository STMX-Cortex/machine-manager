// SPDX-License-Identifier: Apache-2.0
//! Self-tests of the shared helpers (the fake HTTP server, form decoding, child runs), so that a failing ported test
//! points at the code under test, not at a helper.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::io::{Read, Write};
use std::net::TcpStream;

use mm_tests_ext::{
    FakeHttp, TempDir, form_first, is_child, parse_qs, parts, reply, run_child, unquote_plus,
};
use serde_json::json;

#[test]
fn fake_http_records_the_request_and_replies() {
    let f = FakeHttp::start(reply(201, b"hello", &[("X-A", "b")]));
    let mut s = TcpStream::connect(("127.0.0.1", f.port)).unwrap();
    s.write_all(
        b"POST /p/q HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer t\r\nContent-Length: 3\r\n\r\nabc",
    )
    .unwrap();
    let mut got = String::new();
    s.read_to_string(&mut got).unwrap();
    assert!(got.starts_with("HTTP/1.0 201 "), "{got}");
    assert!(got.contains("X-A: b\r\n"));
    assert!(got.ends_with("\r\n\r\nhello"));
    let reqs = f.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(
        (reqs[0].method.as_str(), reqs[0].path.as_str()),
        ("POST", "/p/q")
    );
    assert_eq!(reqs[0].header("authorization"), Some("Bearer t"));
    assert_eq!(reqs[0].body, b"abc");
    assert_eq!(f.posts().len(), 1);
}

#[test]
fn forms_decode_as_python_does() {
    assert_eq!(unquote_plus("a+b%26c%3D%E2%98%83"), "a b&c=\u{2603}");
    let q = parse_qs(b"token=a&title=x%26y&title=z&e=");
    assert_eq!(
        q[1],
        (
            "title".to_string(),
            vec!["x&y".to_string(), "z".to_string()]
        )
    );
    assert_eq!(
        serde_json::Value::Object(form_first(b"a=1&b=")),
        json!({"a": "1", "b": ""})
    );
    assert_eq!(
        parts("abcdefg", 6),
        vec!["abcdef".to_string(), "bcdefg".to_string()]
    );
}

#[test]
fn child_runs_see_their_environment() {
    const NAME: &str = "child_runs_see_their_environment";
    if is_child(NAME) {
        assert_eq!(std::env::var("MM_T5_PROBE").unwrap(), "yes");
        assert!(std::env::var("MM_T5_GONE").is_err());
        return;
    }
    let d = TempDir::new("helpers");
    let (ok, out) = run_child(
        NAME,
        &[("MM_T5_PROBE", "yes".into())],
        &["MM_T5_GONE"],
        Some(d.path()),
    );
    assert!(ok, "{out}");
}

mm_tests_ext::data_test!(
    /// TempData: the child sees its own data folder, the test profile and settings, and the fake gh logs calls.
    temp_data_child_has_its_environment,
    env = [("MM_T5_EXTRA", "{root}/x")],
    |t| {
        assert_eq!(std::env::var("MM_DATA").unwrap(), t.data.display().to_string());
        assert_eq!(std::env::var("MM_T5_EXTRA").unwrap(), t.root.join("x").display().to_string());
        assert_eq!(t.s().int("slots.cores").unwrap(), 10);
        assert_eq!(t.profile()["ci"]["adapter"], "github-gh");
        let gh = std::env::var("MM_GH").unwrap();
        let out = std::process::Command::new(&gh).args(["api", "x"]).status().unwrap();
        assert!(!out.success());
        assert_eq!(t.gh_calls(), vec!["api x".to_string()]);
        t.write_settings(&[("slots.cores", json!(8))]);
        assert_eq!(t.s().int("slots.cores").unwrap(), 8);
    }
);

#[test]
fn shlex_split_reads_shlex_quote() {
    use mm_tests_ext::{shlex_quote, shlex_split};
    let words = ["a b", "it's", "", "x;y", "$HOME", "\"q\""];
    let line: Vec<String> = words.iter().map(|w| shlex_quote(w)).collect();
    assert_eq!(shlex_split(&line.join(" ")), words);
    assert_eq!(
        shlex_split(r#"ssh "a \"b\" c" d\ e"#),
        vec!["ssh", "a \"b\" c", "d e"]
    );
}

/// tests/storage_fixtures.py: the fixtures are valid records with the documented envelope.
#[test]
fn storage_fixtures_are_valid() {
    use mm_tests_ext::fx;
    let snap = fx::snapshot();
    assert!(mm_storage::model::valid(&snap["capacity"]));
    assert!(mm_storage::io::valid(&snap["io"]));
    let mut keys: Vec<&String> = snap.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "capacity",
            "io",
            "kind",
            "machine_id",
            "schema_version",
            "time"
        ]
    );
    assert_eq!(snap["time"], json!(fx::NOW));
    assert_eq!(snap["io"]["devices"].as_array().unwrap().len(), 5);
    assert!(fx::device_id("idle").len() > 8);
    let unknown = fx::io_record(fx::MID, fx::NOW, &[], "UNKNOWN", Some("truncated"));
    assert_eq!(unknown["state"], "UNKNOWN");
}

/// The HTTP client sends http.client's request line and headers and parses the reply; HEAD has no body.
#[test]
fn http_client_sends_and_parses() {
    let f = mm_tests_ext::FakeHttp::start(reply(200, b"ok\n", &[("Allow", "GET, HEAD")]));
    let r = mm_tests_ext::http_request("127.0.0.1", f.port, "GET", "/-/healthy", &[]);
    assert_eq!((r.status, r.body.as_slice()), (200, b"ok\n".as_slice()));
    assert_eq!(r.header("Allow"), Some("GET, HEAD"));
    let h = mm_tests_ext::http_request("127.0.0.1", f.port, "HEAD", "/m", &[("Host", "evil")]);
    assert_eq!(h.body, b"");
    let reqs = f.requests();
    assert_eq!(
        reqs[0].header("host"),
        Some(format!("127.0.0.1:{}", f.port).as_str())
    );
    assert_eq!(reqs[0].header("accept-encoding"), Some("identity"));
    assert_eq!(reqs[1].header("host"), Some("evil"));
    let dir = TempDir::new("helpers");
    dir.write("a/b.txt", b"x", 0o600);
    assert_eq!(
        mm_tests_ext::file_tree(dir.path())
            .into_keys()
            .collect::<Vec<_>>(),
        ["a/b.txt"]
    );
}
