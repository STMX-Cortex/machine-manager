// SPDX-License-Identifier: Apache-2.0
//! Python numbers as the storage model sees them: an `int` or a finite `float`, compared exactly.
//!
//! Python compares an `int` with a `float` by exact value (no rounding); [`Num::cmp_exact`] does the same.

use std::cmp::Ordering;

use mm_base::pyjson;
use serde_json::Value;

use crate::StorageError;

/// A JSON number that Python reads as `int` (any size this crate meets) or `float`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Num {
    /// A Python `int`.
    Int(i128),
    /// A Python `float`; [`Num::from_value`] only gives finite ones.
    Float(f64),
}

/// 2**53 - 1: the default upper bound of `_number`.
pub const SAFE_INT_MAX: Num = Num::Int(9_007_199_254_740_991);

impl Num {
    /// `type(value) in (int, float)`: a JSON number (never a bool). `None` for anything else.
    ///
    /// An int is read exactly from its decimal text, at any size up to the i128 range; an int beyond that range
    /// (outside every bound of this model, so never valid) is also `None`, never a float. A float is
    /// `float(text)`; one outside the float range (Python reads it as an infinity, never finite) is `None` too.
    pub fn from_value(value: &Value) -> Option<Num> {
        let Value::Number(n) = value else { return None };
        if pyjson::is_int(n) {
            return pyjson::number_text(n).parse::<i128>().ok().map(Num::Int);
        }
        pyjson::number_to_f64(n).ok().map(Num::Float)
    }

    /// The JSON value, keeping `int` and `float` apart: an int as its exact decimal text (any i128), a float as
    /// `pyjson::float_value`. A non-finite float is an error (a `Value` cannot hold it; never `null`).
    pub fn to_value(self) -> Result<Value, StorageError> {
        match self {
            Num::Int(i) => int_value(i),
            Num::Float(f) => {
                pyjson::float_value(f).map_err(|_| StorageError("a number that is not finite"))
            }
        }
    }

    /// True for a finite value (`math.isfinite`); an int is always finite.
    pub fn is_finite(self) -> bool {
        match self {
            Num::Int(_) => true,
            Num::Float(f) => f.is_finite(),
        }
    }

    /// Exact comparison, as Python compares `int` and `float`. `None` when a float is NaN.
    pub fn cmp_exact(self, other: Num) -> Option<Ordering> {
        match (self, other) {
            (Num::Int(a), Num::Int(b)) => Some(a.cmp(&b)),
            (Num::Float(a), Num::Float(b)) => a.partial_cmp(&b),
            (Num::Int(a), Num::Float(b)) => cmp_int_float(a, b),
            (Num::Float(a), Num::Int(b)) => cmp_int_float(b, a).map(Ordering::reverse),
        }
    }
}

/// An exact JSON int from an i128 (`pyjson::int_value_from_text`).
pub fn int_value(i: i128) -> Result<Value, StorageError> {
    pyjson::int_value_from_text(&i.to_string())
        .map_err(|_| StorageError("an int that JSON cannot hold"))
}

/// 2**127 as a float (exact).
const TWO_127: f64 = 170_141_183_460_469_231_731_687_303_715_884_105_728.0;

fn cmp_int_float(i: i128, f: f64) -> Option<Ordering> {
    if f.is_nan() {
        return None;
    }
    if f >= TWO_127 {
        return Some(Ordering::Less);
    }
    if f < -TWO_127 {
        return Some(Ordering::Greater);
    }
    let floor = f.floor();
    // floor is integral and inside [-2**127, 2**127), so the conversion is exact.
    let fl = floor as i128;
    Some(match i.cmp(&fl) {
        Ordering::Less => Ordering::Less,
        Ordering::Greater => Ordering::Greater,
        Ordering::Equal if f > floor => Ordering::Less,
        Ordering::Equal => Ordering::Equal,
    })
}

/// Python `_number(value, low, high)`: an int or a finite float with `low <= value <= high` (exact).
pub fn in_range(value: Num, low: Num, high: Num) -> bool {
    value.is_finite()
        && matches!(
            value.cmp_exact(low),
            Some(Ordering::Greater | Ordering::Equal)
        )
        && matches!(
            value.cmp_exact(high),
            Some(Ordering::Less | Ordering::Equal)
        )
}

/// [`in_range`] for a JSON value: false for anything that is not a number (bools included).
pub fn value_in_range(value: &Value, low: Num, high: Num) -> bool {
    Num::from_value(value).is_some_and(|n| in_range(n, low, high))
}

/// Python `type(value) is int and low <= value <= high` for a JSON value.
pub fn int_in(value: &Value, low: i128, high: i128) -> Option<i128> {
    match Num::from_value(value) {
        Some(Num::Int(i)) if (low..=high).contains(&i) => Some(i),
        _ => None,
    }
}

/// Python true division `a / b` of two ints, correctly rounded (half to even), for `1 <= b <= 512`.
/// `None` outside that divisor range.
pub fn int_true_div(a: u64, b: u64) -> Option<f64> {
    if !(1..=512).contains(&b) {
        return None;
    }
    if a == 0 {
        return Some(0.0);
    }
    // q = floor(a * 2**64 / b) has at least 55 bits (a >= 1, b <= 2**9), so a sticky bit in bit 0 lies below the
    // rounding position: the u128 -> f64 conversion (round half to even) then rounds the exact quotient.
    let num = u128::from(a) << 64;
    let den = u128::from(b);
    let q = num.checked_div(den)?;
    let r = num.checked_rem(den)?;
    let q = if r == 0 { q } else { q | 1 };
    Some(q as f64 * TWO_NEG_64)
}

/// 2**-64 (exact).
const TWO_NEG_64: f64 = 1.0 / 18_446_744_073_709_551_616.0;
