// SPDX-License-Identifier: Apache-2.0
//! The ONE table of the port crates' vector functions (PORT.md, Tests). Each crate exposes
//! `pub fn vector(function: &str, input: &Value, s: &Settings) -> Option<Result<Value, MmError>>`
//! (`None` = not this crate's function).
//!
//! The crates are asked in table order and the first claim answers; no claim is "not yet ported". Order matters
//! where two entries claim a function: `replay` needs mm-alerts' evaluator, so the mm-alerts entries come before
//! mm-decide. The test `functions_claimed_twice` lists every function more than one entry claims (only `replay`
//! may be).

use crate::runner::Answer;
use crate::vectors::Vector;
use mm_base::{MmError, Settings};
use serde_json::Value;

/// A crate's vector entry (PORT.md, Tests).
pub type VectorFn = fn(&str, &Value, &Settings) -> Option<Result<Value, MmError>>;

/// One entry: its name and its vector function.
pub type Entry = (&'static str, VectorFn);

/// `replay` (`mmreplay.replay`): mm-decide's replay with mm-alerts' `evaluate` (default names), as the Python
/// calls `mmalerts.evaluate(snap, s, now, active)`. Here until a crate's own `vector` answers it.
fn replay(function: &str, input: &Value, s: &Settings) -> Option<Result<Value, MmError>> {
    (function == "replay")
        .then(|| mm_decide::replay_vector(input, s, &mm_alerts::conditions::evaluate_default))
}

/// Every entry, in the order they are asked.
pub const TABLE: &[Entry] = &[
    ("mm-alerts replay", replay),
    ("mm-alerts", mm_alerts::vector),
    ("mm-decide", mm_decide::vector),
    ("mm-storage", mm_storage::vector),
    ("mm-read", mm_read::vector),
    ("mm-storage-collect", mm_storage_collect::vector),
    ("mm-jobs", mm_jobs::vector),
    ("mm-adapters", mm_adapters::vector),
    ("mm-base", mm_base::vector),
];

/// The names of the entries that claim a vector's function, in table order.
pub fn claims(table: &[Entry], v: &Vector, s: &Settings) -> Vec<&'static str> {
    table
        .iter()
        .filter(|(_, f)| f(&v.function, &v.input, s).is_some())
        .map(|(name, _)| *name)
        .collect()
}

/// The first claim's answer, or `None`; an error names its entry.
pub fn answer(table: &[Entry], v: &Vector, s: &Settings) -> Answer {
    table.iter().find_map(|(name, f)| {
        f(&v.function, &v.input, s).map(|a| a.map_err(|e| format!("{name}: {e}")))
    })
}

/// The answer of the port crates for one vector, with its settings (`Settings::from_flat`).
pub fn call(v: &Vector) -> Answer {
    match Settings::from_flat(v.settings.clone()) {
        Ok(s) => answer(TABLE, v, &s),
        Err(e) => Some(Err(format!("settings {e}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vectors::{default_dir, load_all};
    use serde_json::{Map, json};
    use std::collections::BTreeMap;

    fn vector(function: &str) -> Vector {
        Vector {
            function: function.into(),
            case: "c.json".into(),
            input: json!({}),
            expected: Value::Null,
            settings: Map::new(),
        }
    }

    fn one(function: &str, _i: &Value, _s: &Settings) -> Option<Result<Value, MmError>> {
        (function != "none").then(|| Ok(json!(1)))
    }
    fn two(function: &str, _i: &Value, _s: &Settings) -> Option<Result<Value, MmError>> {
        (function == "both" || function == "two").then(|| Err(MmError::new("E_X", "what", "how")))
    }

    #[test]
    fn the_first_claim_answers() {
        let s = Settings::from_flat(Map::new()).unwrap();
        let table: &[Entry] = &[("one", one), ("two", two)];
        assert_eq!(answer(table, &vector("both"), &s), Some(Ok(json!(1))));
        assert_eq!(answer(table, &vector("none"), &s), None);
        assert_eq!(claims(table, &vector("both"), &s), ["one", "two"]);
        let table: &[Entry] = &[("two", two), ("one", one)];
        assert_eq!(
            answer(table, &vector("two"), &s),
            Some(Err("two: E_X what; fix: how".into()))
        );
    }

    #[test]
    fn entry_names_are_unique() {
        let mut names: Vec<&str> = TABLE.iter().map(|(n, _)| *n).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), TABLE.len());
    }

    /// Every function that more than one entry claims, with the entries in table order: only `replay` may be
    /// (its first entry has the real evaluator).
    #[test]
    fn functions_claimed_twice() {
        let mut twice: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        for v in load_all(&default_dir()).unwrap() {
            let s = Settings::from_flat(v.settings.clone()).unwrap();
            let c = claims(TABLE, &v, &s);
            if c.len() > 1 {
                twice.insert(v.function.clone(), c);
            }
        }
        println!("claimed by more than one entry: {twice:?}");
        assert!(twice.keys().all(|f| f == "replay"), "{twice:?}");
        if let Some(c) = twice.get("replay") {
            assert_eq!(c.first(), Some(&"mm-alerts replay"));
        }
    }

    #[test]
    fn claimed_functions_have_vectors() {
        let all = load_all(&default_dir()).unwrap();
        for f in mm_decide::VECTOR_FUNCTIONS
            .iter()
            .chain(mm_alerts::VECTOR_FUNCTIONS.iter())
        {
            assert!(all.iter().any(|v| v.function == *f), "{f}: no vectors");
        }
    }
}
