// SPDX-License-Identifier: Apache-2.0
//! mm-conformance: the port's test crate (PORT.md, Tests; work group T1).
//!
//! - [`vectors`] loads `vectors/<function>/<case>.json` with `vectors/_settings/base.json` and `settings_over`.
//! - [`compare`] compares a result with the expected value as Python's `==` does after a JSON round trip, and
//!   lists the strict-type differences (warnings, not failures).
//! - [`runner`] runs every vector through a dispatcher and counts pass, fail and not yet ported per function.
//! - [`dispatch`] is the one table of the port crates' `vector` functions.
//!
//! `tests/vectors.rs` runs them all; `MM_PORT_STRICT=1` makes "not yet ported" a failure.
#![forbid(unsafe_code)]

pub mod compare;
pub mod dispatch;
pub mod runner;
pub mod vectors;
