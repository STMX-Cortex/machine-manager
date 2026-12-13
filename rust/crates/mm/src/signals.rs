// SPDX-License-Identifier: Apache-2.0
//! SIGINT and SIGTERM for `mm serve` (Python: the server stops, then exit 0).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use mm_export::serve::Stopper;

/// Connect SIGINT and SIGTERM to the server's stopper: a watcher thread stops the server when either arrives.
/// When a handler cannot be registered, that signal keeps its default action.
pub fn stop_on_signals(stopper: Stopper) {
    let flag = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        let _ = signal_hook::flag::register(sig, Arc::clone(&flag));
    }
    std::thread::spawn(move || {
        while !flag.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(50));
        }
        stopper.stop();
    });
}
