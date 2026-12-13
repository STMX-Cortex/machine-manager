// SPDX-License-Identifier: Apache-2.0
//! R4-fix item 2 (T7): an off.json or safe.json that holds valid JSON of the wrong shape is a control-file error,
//! never an absent guard. No Python test: a coordinator decision that differs from Python on purpose (Python's
//! off_state()/safe_state() read `[]` or `{"safe": []}` as no record); the port exception is in rust/PORT.md.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use serde_json::json;

type Reader = fn() -> Result<Option<serde_json::Map<String, serde_json::Value>>, mm_base::MmError>;

data_test! {
    fn r4_2_a_control_file_of_the_wrong_shape_is_an_error(data) {
        let readers: [(&str, &str, Reader); 2] = [
            ("off.json", "off", mm_base::settings::off_state),
            ("safe.json", "safe", mm_base::settings::safe_state),
        ];
        for (name, flag, read) in readers {
            let p = data.join(name);
            assert_eq!(read().unwrap(), None, "{name}: no file is the only absent guard");
            // not an object
            for doc in ["[]", "[1]", "\"off\"", "7", "true", "null"] {
                std::fs::write(&p, doc).unwrap();
                assert_eq!(read().unwrap_err().code, "E_CONTROL", "{name} = {doc}: a control-file error, not an absent guard");
            }
            // the flag is not a bool
            for bad in ["[]", "[true]", "{}", "\"yes\"", "\"\"", "1", "0", "1.5", "null"] {
                let doc = format!("{{\"{flag}\": {bad}, \"reason\": \"r\"}}");
                std::fs::write(&p, &doc).unwrap();
                assert_eq!(read().unwrap_err().code, "E_CONTROL", "{name} = {doc}: a control-file error, not an absent guard");
            }
            // an object without the flag
            for doc in ["{}".to_string(), "{\"reason\": \"r\"}".to_string()] {
                std::fs::write(&p, &doc).unwrap();
                assert_eq!(read().unwrap_err().code, "E_CONTROL", "{name} = {doc}: the flag is missing");
            }
            // the right shapes keep their meaning
            std::fs::write(&p, format!("{{\"{flag}\": true, \"reason\": \"r\"}}")).unwrap();
            assert_eq!(read().unwrap().unwrap()[flag], json!(true), "{name}");
            std::fs::write(&p, format!("{{\"{flag}\": false}}")).unwrap();
            assert_eq!(read().unwrap(), None, "{name}: {flag} false");
            std::fs::remove_file(&p).unwrap();
        }
    }
}
