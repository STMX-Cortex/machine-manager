// SPDX-License-Identifier: Apache-2.0
//! The JSON-schema checks the fleet needs (`mmschema.load`, `mmschema.validate`): `mm_alerts::schema` (C2).

use mm_base::MmError;
use serde_json::Value;

/// `mmschema.load(name)`: `<code>/schemas/<name>.schema.json`.
pub fn load(name: &str) -> Result<Value, MmError> {
    mm_alerts::schema::load(name)
}

/// `mmschema.load("profile")["properties"]["machines"]["items"]`.
pub fn machine_item() -> Result<Value, MmError> {
    load("profile")?
        .pointer("/properties/machines/items")
        .cloned()
        .ok_or_else(|| {
            MmError::new(
                "E_SCHEMA",
                "profile schema has no machines items",
                "check MM_CODE",
            )
        })
}

/// `mmschema.validate(value, schema)`: one line per problem (empty: valid).
pub fn validate(value: &Value, schema: &Value) -> Result<Vec<String>, MmError> {
    mm_alerts::schema::validate(value, schema)
}
