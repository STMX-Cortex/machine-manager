// SPDX-License-Identifier: Apache-2.0
//! mmcore.SlotController (a stateful wrapper of the pure mmdecide.slot_decide) and mmcore.write_slots.

use std::path::Path;

use serde_json::{Map, Value};

use crate::base::{self, MmError, Settings};

pub use crate::base::SlotInput;

/// mmcore.SlotController: the controller's state dict is kept here between decisions.
#[derive(Debug, Clone)]
pub struct SlotController {
    s: Settings,
    pub st: Map<String, Value>,
    /// The last refused raise's text (`self.held`), or None.
    pub held: Option<String>,
}

impl SlotController {
    /// A controller with its saved state (anything but a dict starts empty).
    pub fn new(s: Settings, state: Option<&Value>) -> Self {
        let st = match state {
            Some(Value::Object(m)) => m.clone(),
            _ => Map::new(),
        };
        Self { s, st, held: None }
    }

    /// One decision: (the new slot count or None, why or None). The state is replaced by the decision's state;
    /// `held` keeps the decision's refused raise (`inp.free_pct` is the free memory, None = unknown).
    pub fn decide(&mut self, inp: &SlotInput) -> Result<(Option<i64>, Option<String>), MmError> {
        let st = Value::Object(std::mem::take(&mut self.st));
        let r = match base::slot_decide_value(Some(&st), inp, &self.s) {
            Ok(r) => r,
            Err(e) => {
                if let Value::Object(m) = st {
                    self.st = m;
                }
                return Err(e);
            }
        };
        self.st = r.decision.state;
        self.held = r.held;
        Ok((r.decision.slots, r.decision.why))
    }
}

/// mmcore.write_slots: `<n>\n` to `<target>.new`, then a rename onto target.
pub fn write_slots(target: &Path, n: i64) -> Result<(), MmError> {
    let mut tmp = target.as_os_str().to_owned();
    tmp.push(".new");
    let tmp = std::path::PathBuf::from(tmp);
    std::fs::write(&tmp, format!("{n}\n")).map_err(|e| base::io_err(&tmp, &e))?;
    std::fs::rename(&tmp, target).map_err(|e| base::io_err(target, &e))
}
