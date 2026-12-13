// SPDX-License-Identifier: Apache-2.0
//! Every vector in `vectors/` against the port crates (PORTING.md, Vectors).
//!
//! A wrong answer, an error or a panic in a function that a crate claims is a failure. The table lists, per
//! function, the vectors that pass, fail and are not yet ported, and the strict-type warnings.
//! `MM_PORT_STRICT=1`: a function no crate claims is also a failure (the final port passes every vector so).
//! `cargo test -p mm-conformance --test vectors -- --nocapture` shows the table.

use mm_conformance::{dispatch, runner, vectors};

#[test]
fn every_vector() {
    let dir = vectors::default_dir();
    let all = vectors::load_all(&dir).unwrap_or_else(|e| panic!("{e}"));
    assert!(!all.is_empty(), "no vectors in {}", dir.display());
    let report = runner::run(&all, &dispatch::call);
    let strict = std::env::var("MM_PORT_STRICT").is_ok_and(|v| v == "1");
    println!("{}", report.table());
    assert!(
        !report.failed(strict),
        "vectors fail (strict={strict}):\n{}",
        report.table()
    );
}
