// SPDX-License-Identifier: Apache-2.0
use std::fs::{self, File, Permissions};
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct Link(PathBuf);

impl Link {
    pub fn new(target: &Path, path: &Path) -> Self {
        symlink(target, path).unwrap();
        Self(path.to_owned())
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[derive(Debug)]
pub struct ReadOnly<'a>(&'a Path, Permissions);

impl<'a> ReadOnly<'a> {
    pub fn new(path: &'a Path) -> Self {
        let original = fs::metadata(path).unwrap().permissions();
        fs::set_permissions(path, Permissions::from_mode(original.mode() & !0o222)).unwrap();
        Self(path, original)
    }
}

impl Drop for ReadOnly<'_> {
    fn drop(&mut self) {
        let _ = fs::set_permissions(self.0, self.1.clone());
    }
}

#[allow(clippy::panic)]
pub fn require_denied(test: &str, probe: io::Result<()>, undo: impl FnOnce() -> io::Result<()>) {
    match probe {
        Err(e) => assert_eq!(e.kind(), io::ErrorKind::PermissionDenied, "{test}: {e}"),
        Ok(()) => {
            undo().unwrap();
            panic!("R7 FIXTURE UNAVAILABLE {test}");
        }
    }
}

pub fn probe_create(test: &str, path: &Path) {
    require_denied(test, File::create_new(path).map(drop), || {
        fs::remove_file(path)
    });
}
