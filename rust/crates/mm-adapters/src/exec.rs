// SPDX-License-Identifier: Apache-2.0
//! The outside commands of the adapters come from mm-read: [`Runner`] (`mmread.run`, the seam the tests fake) and
//! `mm_read::run_bounded` (the command pool's bounded reader). This module only re-exports them.

pub use mm_read::{Runner, SystemRunner, run_bounded};

/// Python's universal newlines: `\r\n` and `\r` become `\n`.
pub fn universal_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}
