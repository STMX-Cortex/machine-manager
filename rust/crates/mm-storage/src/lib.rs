// SPDX-License-Identifier: Apache-2.0
//! mm-storage: the pure storage model of machine-manager (PORT.md, work group C4).
//!
//! A port of `core/mmstorage.py` ([`model`]) and `core/mmstorage_io.py` ([`io`]). Pure functions only: no file
//! system, command or clock (STORAGE.md, `schemas/storage.schema.json`, `schemas/storage-io.schema.json`).
//! Where the Python takes free-form decoded JSON (the validators, the I/O snapshots), these functions take
//! [`serde_json::Value`]; where it builds a record from known parts, they take typed values.
#![forbid(unsafe_code)]

pub mod io;
pub mod model;
pub mod num;
pub mod uuid;
mod vector;

use std::fmt;

pub use vector::{vector, vector_value};

/// A Python `ValueError` raised by the storage model; the text is the Python message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageError(pub &'static str);

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for StorageError {}
