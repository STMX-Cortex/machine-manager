// SPDX-License-Identifier: Apache-2.0
//! `mmstorage_darwin._plist`: delegates to the shared XML plist parser in `mm_read::plist`.

use serde_json::Value;

use crate::fail::{Fail, Res};

/// `_plist(raw, depth_max)` with explicit bounds (`PLIST_BYTES`, `NODES_MAX`).
pub fn parse_plist_with(
    raw: &[u8],
    depth_max: usize,
    bytes_max: usize,
    nodes_max: usize,
) -> Res<Value> {
    mm_read::plist::parse_plist_with(raw, depth_max, bytes_max, nodes_max).map_err(|e| match e {
        mm_read::plist::PlistError::Cut(m) => Fail::Cut(m),
        mm_read::plist::PlistError::Invalid(m) => Fail::Invalid(m),
    })
}
