// SPDX-License-Identifier: Apache-2.0
//! Service control against tests/data/service_cases.json (tests/gen/gen_service.py on core/mminstall.py): a fake
//! launchctl/systemctl in a temporary folder records its argv; HOME and XDG_CONFIG_HOME point into the folder. No
//! real service is asked.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

mod common;

use common::{Fake, Tmp};
use mm_jobs::service;
use serde_json::{Value, json};

const CASES: &str = include_str!("data/service_cases.json");

#[test]
fn service_cases_match_python() {
    let all: Value = serde_json::from_str(CASES).unwrap();
    let t = Tmp::new("svc");
    let root = std::fs::canonicalize(&t.path)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let fake = format!("{root}/fake");
    mm_base::paths::set_env("HOME", &root);
    mm_base::paths::set_env("XDG_CONFIG_HOME", &format!("{root}/cfg"));
    mm_base::paths::set_env("MM_LAUNCHCTL", &fake);
    mm_base::paths::set_env("MM_SYSTEMCTL", &fake);
    let uid = rustix::process::getuid().as_raw();
    for c in all["cases"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        for e in std::fs::read_dir(&root).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                std::fs::remove_dir_all(&p).unwrap();
            } else {
                std::fs::remove_file(&p).unwrap();
            }
        }
        std::fs::write(&fake, all["fake"].as_str().unwrap()).unwrap();
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        for k in ["rc", "print_rc", "active_rc", "boot_n"] {
            let v = c.get(k).and_then(Value::as_i64).unwrap_or(0);
            std::fs::write(format!("{root}/{k}"), format!("{v}\n")).unwrap();
        }
        let units = format!("{root}/cfg/systemd/user");
        std::fs::create_dir_all(&units).unwrap();
        for f in c
            .get("files")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            std::fs::write(format!("{units}/{}", f.as_str().unwrap()), "").unwrap();
        }
        let out = Fake {
            service: Some(if c["service"] == "systemd" {
                "systemd"
            } else {
                "launchd"
            }),
            ..Fake::default()
        };
        let mmerr = |e: mm_base::MmError| json!({"error": ["MMError", e.to_string()]});
        let mut got = match c["fn"].as_str().unwrap() {
            "labels" => match service::labels(c["profile"].as_object().unwrap()) {
                Ok((a, b)) => json!({"result": [a, b]}),
                Err(e) => json!({"error": [e.class, e.msg]}),
            },
            "is_loaded" => {
                service::is_loaded(&out, "sup").map_or_else(mmerr, |r| json!({"result": r}))
            }
            "unload" => service::unload(&out, "sup").map_or_else(mmerr, |r| json!({"result": r})),
            "kickstart" => json!({"result": service::kickstart(&out, "sup")}),
            "bootstrap" => service::bootstrap_with(&out, "sup", 3, &mut |_| {}, 0.0)
                .map_or_else(mmerr, |r| json!({"result": r})),
            "launchctl" => {
                let (rc, o) = service::launchctl(&out, &["print", "x"]);
                json!({"result": [rc, o]})
            }
            other => panic!("{other}"),
        };
        let calls = std::fs::read_to_string(format!("{root}/calls")).unwrap_or_default();
        got["calls"] = json!(
            calls
                .replace(&root, "{T}")
                .replace(&format!("gui/{uid}"), "gui/{UID}")
        );
        assert_eq!(got, c["expect"], "{name}");
    }
}

#[test]
fn entry_points_answer() {
    // argparse: the required --cache and --log are missing: exit 2 at once, nothing touched
    assert_eq!(mm_jobs::cachetrim::cachetrim_main(&[]), 2);
    assert_eq!(mm_jobs::drill::CHILD_VERB, "__drill-child");
    let argv = mm_jobs::drill::child_argv().unwrap();
    assert_eq!(argv.len(), 2);
    assert_eq!(argv[1], "__drill-child");
}
