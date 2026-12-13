// SPDX-License-Identifier: Apache-2.0
//! The child set-up of `subprocess.Popen(start_new_session=True)`, and a spawn that tells a set-up failure from a
//! failure to execute the target (R2a B3).

use std::io;
use std::path::Path;
use std::process::{Child, Command};

#[cfg(unix)]
pub(crate) fn set_new_session(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: `pre_exec` runs the closure in the forked child before exec. The closure only calls setsid(2)
    // through rustix (a direct system call, async-signal-safe) and builds an io::Error from an errno value; it
    // allocates nothing, takes no lock and touches no state shared with the parent's other threads.
    unsafe {
        cmd.pre_exec(|| {
            rustix::process::setsid()
                .map(|_| ())
                .map_err(std::io::Error::from)
        });
    }
}

#[cfg(not(unix))]
pub(crate) fn set_new_session(_cmd: &mut Command) {}

/// Why [`spawn_new_session`] failed.
#[derive(Debug)]
pub enum SpawnError {
    /// The launch itself failed: a pipe or descriptor limit, fork, the working folder, the new session.
    /// Python: `(None, b"", "read command could not start")`.
    Setup(io::Error),
    /// The child was ready but the target could not be executed (missing, not executable, bad format).
    /// Python's reader wrapper reports status 127 for this.
    Exec(io::Error),
}

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SpawnError::Setup(e) => write!(f, "set-up failed: {e}"),
            SpawnError::Exec(e) => write!(f, "exec failed: {e}"),
        }
    }
}

impl std::error::Error for SpawnError {}

const FORKED: u8 = b'F';
const SETUP_FAILED: u8 = b'S';

/// Spawn `cmd` as the leader of a new session, in `cwd` when given (do not also set `Command::current_dir`).
/// The working folder is opened here first, so a missing folder is a set-up failure without a race. A private
/// stage pipe (closed on exec) records whether the child got past fork and set-up; an error after that is an
/// exec failure of the target.
#[cfg(unix)]
pub fn spawn_new_session(cmd: &mut Command, cwd: Option<&Path>) -> Result<Child, SpawnError> {
    use rustix::fs::{Mode, OFlags};
    use std::os::unix::process::CommandExt;
    use std::sync::Arc;

    let dir = match cwd {
        Some(p) => Some(Arc::new(
            rustix::fs::open(
                p,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|e| SpawnError::Setup(e.into()))?,
        )),
        None => None,
    };
    let (stage_r, stage_w) = io::pipe().map_err(SpawnError::Setup)?;
    let stage_w = Arc::new(stage_w);
    let (w, d) = (Arc::clone(&stage_w), dir.clone());
    // SAFETY: `pre_exec` runs the closure in the forked child before exec. The closure makes only direct system
    // calls through rustix (write(2), setsid(2), fchdir(2): async-signal-safe) on descriptors the parent keeps
    // open for the whole spawn (the Arcs live in the Command), and builds an io::Error from an errno value. It
    // allocates nothing, takes no lock and touches no state shared with the parent's other threads.
    unsafe {
        cmd.pre_exec(move || {
            let _ = rustix::io::write(&*w, &[FORKED]);
            let fail = |e: rustix::io::Errno| {
                let _ = rustix::io::write(&*w, &[SETUP_FAILED]);
                io::Error::from(e)
            };
            rustix::process::setsid().map_err(fail)?;
            if let Some(dir) = &d {
                rustix::process::fchdir(&**dir).map_err(fail)?;
            }
            Ok(())
        });
    }
    let spawned = cmd.spawn();
    let err = match spawned {
        Ok(child) => return Ok(child),
        Err(e) => e,
    };
    // The child has exec'd (the pipe closed there) or exited before spawn returned: its bytes are in the pipe.
    let mut marks = [0u8; 2];
    let n = rustix::io::ioctl_fionbio(&stage_r, true)
        .ok()
        .and_then(|()| rustix::io::read(&stage_r, &mut marks).ok());
    let got = marks.get(..n.unwrap_or(0)).unwrap_or(&[]);
    if got.contains(&FORKED) && !got.contains(&SETUP_FAILED) {
        Err(SpawnError::Exec(err))
    } else {
        Err(SpawnError::Setup(err))
    }
}

#[cfg(not(unix))]
pub fn spawn_new_session(cmd: &mut Command, cwd: Option<&Path>) -> Result<Child, SpawnError> {
    if let Some(p) = cwd {
        cmd.current_dir(p);
    }
    cmd.spawn().map_err(SpawnError::Setup)
}
