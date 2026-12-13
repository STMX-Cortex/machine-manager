// SPDX-License-Identifier: Apache-2.0
//! The caller selects its own Cargo-built mm binary. All paths and service commands are fixtures.
use std::path::Path;
use std::process::Command;

pub fn command(exe: &str, data: &Path) -> Command {
    let overrides = mm_base::paths::env_overrides();
    let setting = |name: &str| {
        overrides
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| Path::new(v))
    };
    let root = data.parent().unwrap();
    assert_eq!(setting("MM_DATA"), Some(data));
    for key in [
        "HOME",
        "MM_BASE",
        "XDG_CONFIG_HOME",
        "MM_LAUNCHCTL",
        "MM_SYSTEMCTL",
    ] {
        assert!(
            setting(key).is_some_and(|p| p.starts_with(root)),
            "{key} must be a fixture"
        );
    }
    let mut cmd = Command::new(exe);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .envs(overrides)
        .env("MM_TEST_CHECK_READINGS", "empty")
        .current_dir(root);
    cmd
}

pub fn run(exe: &str, data: &Path, args: &[&str]) -> (i32, String) {
    let output = command(exe, data).args(args).output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.code().is_some(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.code().unwrap(), stdout)
}
