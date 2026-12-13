// SPDX-License-Identifier: Apache-2.0
//! The part of Python's `decimal.Decimal` that `parse_billing` uses, exact: construction from a JSON number's text
//! (exact, no context), addition in the default context (28 significant digits, ROUND_HALF_EVEN, Emax 999999,
//! Emin -999999), `normalize()`, `format(d, "f")` and `str(d)`. No floats anywhere.

/// The default context's precision.
pub const PREC: i64 = 28;
/// The default context's Emax and Emin.
pub const EMAX: i64 = 999_999;
pub const EMIN: i64 = -999_999;
/// The smallest exponent of a subnormal result (Emin - prec + 1).
pub const ETINY: i64 = EMIN - PREC + 1;

/// A finite decimal: (-1)^neg * digits * 10^exp. `digits` holds no leading zero; empty is zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dec {
    pub neg: bool,
    pub digits: Vec<u8>,
    pub exp: i64,
}

/// An addition whose result is beyond Emax (Python raises decimal.Overflow).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overflow;

impl Dec {
    pub fn zero() -> Dec {
        Dec {
            neg: false,
            digits: Vec::new(),
            exp: 0,
        }
    }

    pub fn is_zero(&self) -> bool {
        self.digits.is_empty()
    }

    /// `d < 0`.
    pub fn is_negative(&self) -> bool {
        self.neg && !self.is_zero()
    }

    /// `Decimal(text)` of a JSON number's text (`-?(0|[1-9]\d*)(\.\d+)?([eE][-+]?\d+)?`); None for other text or an
    /// exponent beyond i64.
    pub fn from_json_number(text: &str) -> Option<Dec> {
        let (neg, body) = match text.strip_prefix('-') {
            Some(b) => (true, b),
            None => (false, text),
        };
        let (mant, e) = match body.find(['e', 'E']) {
            Some(at) => (body.get(..at)?, body.get(at.checked_add(1)?..)?),
            None => (body, "0"),
        };
        let e: i64 = e.strip_prefix('+').unwrap_or(e).parse().ok()?;
        let (int, frac) = match mant.find('.') {
            Some(at) => (mant.get(..at)?, mant.get(at.checked_add(1)?..)?),
            None => (mant, ""),
        };
        if int.is_empty() || !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mut digits: Vec<u8> = int
            .bytes()
            .chain(frac.bytes())
            .map(|b| b.saturating_sub(b'0'))
            .collect();
        let lead = digits.iter().take_while(|d| **d == 0).count();
        digits.drain(..lead);
        let flen = i64::try_from(frac.len()).ok()?;
        Some(Dec {
            neg,
            digits,
            exp: e.checked_sub(flen)?,
        })
    }

    fn len(&self) -> i64 {
        i64::try_from(self.digits.len()).unwrap_or(i64::MAX)
    }

    /// The adjusted exponent (the exponent of the first digit).
    pub fn adjusted(&self) -> i64 {
        self.exp.saturating_add(self.len()).saturating_sub(1)
    }

    /// `a + b` in the default context, for two numbers that are not negative (a negative zero counts as zero).
    pub fn add(&self, other: &Dec) -> Result<Dec, Overflow> {
        if self.is_zero() && other.is_zero() {
            return Ok(Dec {
                neg: false,
                digits: Vec::new(),
                exp: self.exp.min(other.exp),
            });
        }
        if self.is_zero() {
            return round_context(&Dec {
                neg: false,
                ..other.clone()
            });
        }
        if other.is_zero() {
            return round_context(&Dec {
                neg: false,
                ..self.clone()
            });
        }
        let (hi, lo) = if self.adjusted() >= other.adjusted() {
            (self, other)
        } else {
            (other, self)
        };
        // A part that lies wholly below the rounding position counts only as a sticky digit there (as libmpdec does).
        let keep = hi.adjusted().saturating_sub(PREC).saturating_sub(1);
        let lo = if lo.adjusted() < keep.saturating_sub(1) {
            Dec {
                neg: false,
                digits: vec![1],
                exp: keep.saturating_sub(2),
            }
        } else {
            lo.clone()
        };
        let exp = hi.exp.min(lo.exp);
        let a = padded(hi, exp);
        let b = padded(&lo, exp);
        let width = a.len().max(b.len());
        let mut sum = vec![0u8; width.saturating_add(1)];
        let mut carry = 0u8;
        for i in 0..width {
            let da = a
                .len()
                .checked_sub(i.saturating_add(1))
                .and_then(|j| a.get(j))
                .copied()
                .unwrap_or(0);
            let db = b
                .len()
                .checked_sub(i.saturating_add(1))
                .and_then(|j| b.get(j))
                .copied()
                .unwrap_or(0);
            let t = da.saturating_add(db).saturating_add(carry);
            if let Some(slot) = sum.get_mut(width.saturating_sub(i)) {
                *slot = t % 10;
            }
            carry = t / 10;
        }
        if let Some(slot) = sum.first_mut() {
            *slot = carry;
        }
        let lead = sum.iter().take_while(|d| **d == 0).count();
        sum.drain(..lead);
        round_context(&Dec {
            neg: false,
            digits: sum,
            exp,
        })
    }

    /// `d.normalize()` (in the default context): trailing zeros gone; zero is `0`.
    pub fn normalize(&self) -> Dec {
        let mut d = match round_context(self) {
            Ok(d) => d,
            Err(Overflow) => self.clone(),
        };
        if d.is_zero() {
            return Dec {
                neg: d.neg,
                digits: Vec::new(),
                exp: 0,
            };
        }
        while d.digits.last() == Some(&0) && d.exp < EMAX {
            d.digits.pop();
            d.exp = d.exp.saturating_add(1);
        }
        d
    }

    /// `format(d, "f")`: fixed notation, all digits.
    pub fn fmt_f(&self) -> String {
        let sign = if self.neg { "-" } else { "" };
        let digits: String = if self.is_zero() {
            "0".to_string()
        } else {
            self.digits
                .iter()
                .map(|d| char::from(b'0'.saturating_add(*d)))
                .collect()
        };
        if self.exp >= 0 {
            let zeros = if self.is_zero() { 0 } else { self.exp };
            return format!(
                "{sign}{digits}{}",
                "0".repeat(usize::try_from(zeros).unwrap_or(0))
            );
        }
        let point = usize::try_from(self.exp.unsigned_abs()).unwrap_or(usize::MAX);
        let n = digits.len();
        if point >= n {
            format!("{sign}0.{}{digits}", "0".repeat(point.saturating_sub(n)))
        } else {
            let (a, b) = digits.split_at(n.saturating_sub(point));
            format!("{sign}{a}.{b}")
        }
    }

    /// `str(d)`: Python's to-sci-string.
    pub fn to_sci(&self) -> String {
        let sign = if self.neg { "-" } else { "" };
        let digits: String = if self.is_zero() {
            "0".to_string()
        } else {
            self.digits
                .iter()
                .map(|d| char::from(b'0'.saturating_add(*d)))
                .collect()
        };
        let n = i64::try_from(digits.len()).unwrap_or(i64::MAX);
        let adjusted = self.exp.saturating_add(n).saturating_sub(1);
        if self.exp <= 0 && adjusted >= -6 {
            if self.exp == 0 {
                return format!("{sign}{digits}");
            }
            let point = usize::try_from(self.exp.unsigned_abs()).unwrap_or(usize::MAX);
            let len = digits.len();
            return if point >= len {
                format!("{sign}0.{}{digits}", "0".repeat(point.saturating_sub(len)))
            } else {
                let (a, b) = digits.split_at(len.saturating_sub(point));
                format!("{sign}{a}.{b}")
            };
        }
        let (first, rest) = digits.split_at(1);
        let dot = if rest.is_empty() { "" } else { "." };
        let esign = if adjusted >= 0 { "+" } else { "" };
        format!("{sign}{first}{dot}{rest}E{esign}{adjusted}")
    }
}

fn padded(d: &Dec, exp: i64) -> Vec<u8> {
    let zeros = usize::try_from(d.exp.saturating_sub(exp)).unwrap_or(0);
    let mut v = d.digits.clone();
    v.extend(std::iter::repeat_n(0u8, zeros));
    v
}

/// Round to the default context: at most PREC digits, no exponent below ETINY, half to even; beyond Emax: Overflow.
fn round_context(d: &Dec) -> Result<Dec, Overflow> {
    let mut out = d.clone();
    if out.is_zero() {
        out.exp = out.exp.max(ETINY);
        return Ok(out);
    }
    let by_prec = out.exp.saturating_add(out.len()).saturating_sub(PREC);
    let target = by_prec.max(ETINY);
    if target > out.exp {
        let drop = usize::try_from(target.saturating_sub(out.exp)).unwrap_or(usize::MAX);
        let n = out.digits.len();
        // The rounding digit (the first discarded one) and the sticky bit (any later discarded digit is not zero),
        // read from the existing digits: never a buffer per discarded position (an exponent can ask for 10^17).
        let (kept, first, rest_nonzero): (Vec<u8>, u8, bool) = match n.checked_sub(drop) {
            Some(split) => {
                let (k, g) = out.digits.split_at(split);
                (
                    k.to_vec(),
                    g.first().copied().unwrap_or(0),
                    g.iter().skip(1).any(|x| *x != 0),
                )
            }
            // every digit lies below the rounding position: the rounding digit is a zero; the digits (no leading
            // zero, not all zero) make the sticky bit
            None => (Vec::new(), 0, true),
        };
        let last_odd = kept.last().is_some_and(|x| x % 2 == 1);
        let up = first > 5 || (first == 5 && (rest_nonzero || last_odd));
        let mut kept = kept;
        if up {
            let mut i = kept.len();
            loop {
                if i == 0 {
                    kept.insert(0, 1);
                    break;
                }
                i = i.saturating_sub(1);
                if let Some(x) = kept.get_mut(i) {
                    if *x == 9 {
                        *x = 0;
                    } else {
                        *x = x.saturating_add(1);
                        break;
                    }
                }
            }
        }
        let lead = kept.iter().take_while(|x| **x == 0).count();
        kept.drain(..lead);
        out.digits = kept;
        out.exp = target;
        // a carry can make PREC + 1 digits: drop the final zero
        if out.len() > PREC {
            out.digits.pop();
            out.exp = out.exp.saturating_add(1);
        }
    }
    if !out.is_zero() && out.adjusted() > EMAX {
        return Err(Overflow);
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn d(t: &str) -> Dec {
        Dec::from_json_number(t).unwrap()
    }

    fn sum(items: &[&str]) -> String {
        let mut acc = Dec::zero();
        for t in items {
            acc = acc.add(&d(t)).unwrap();
        }
        acc.normalize().fmt_f()
    }

    #[test]
    fn huge_negative_exponent_is_bounded() {
        // R3b B4: Python 3.14 `Decimal(0) + Decimal("1e-100000000000000000")` is 0E-1000026, with no allocation
        // per discarded position
        let tiny = d("1e-100000000000000000");
        let r = Dec::zero().add(&tiny).unwrap();
        assert_eq!(r.to_sci(), "0E-1000026");
        assert_eq!(tiny.add(&Dec::zero()).unwrap().to_sci(), "0E-1000026");
        // the same below a kept digit: the tiny part is only a sticky digit
        assert_eq!(
            d("1").add(&tiny).unwrap().to_sci(),
            "1.000000000000000000000000000"
        );
        // exactly at the subnormal edge, half to even
        assert_eq!(
            Dec::zero().add(&d("5e-1000027")).unwrap().to_sci(),
            "0E-1000026"
        );
        assert_eq!(
            Dec::zero().add(&d("6e-1000027")).unwrap().to_sci(),
            "1E-1000026"
        );
    }

    #[test]
    fn sums_as_python() {
        // values from python3: format(sum.normalize(), "f")
        assert_eq!(sum(&["4.8", "4.987e-06"]), "4.800004987");
        assert_eq!(sum(&["1200"]), "1200");
        assert_eq!(sum(&["0"]), "0");
        assert_eq!(sum(&[]), "0");
        assert_eq!(sum(&["1e3"]), "1000");
        assert_eq!(sum(&["0.1", "0.2"]), "0.3");
        assert_eq!(sum(&["1.50", "2.50"]), "4");
        // 28 digits: Decimal(0)+Decimal('1.00000000000000000000000000005') -> 1.000000000000000000000000000
        assert_eq!(sum(&["1.00000000000000000000000000005"]), "1");
        assert_eq!(sum(&["1.00000000000000000000000000015"]), "1");
        assert_eq!(sum(&["1.0000000000000000000000000005"]), "1");
        assert_eq!(
            sum(&["1.0000000000000000000000000015"]),
            "1.000000000000000000000000002"
        );
        assert_eq!(
            sum(&["1.00000000000000000000000000051"]),
            "1.000000000000000000000000001"
        );
        assert_eq!(
            sum(&["99999999999999999999999999995"]),
            "100000000000000000000000000000"
        );
        assert_eq!(
            sum(&["9999999999999999999999999999", "1"]),
            "10000000000000000000000000000"
        );
        assert_eq!(sum(&["1e30", "1e-30"]), "1000000000000000000000000000000");
        let tiny = Dec::zero().add(&d("0.5e-1000000")).unwrap();
        assert_eq!((tiny.digits.clone(), tiny.exp), (vec![5], -1_000_001));
        let gone = Dec::zero().add(&d("1e-1000030")).unwrap();
        assert!(gone.is_zero() && gone.exp == ETINY && gone.normalize().fmt_f() == "0");
        assert_eq!(sum(&["-0", "2"]), "2");
    }

    #[test]
    fn sci_strings() {
        assert_eq!(d("-1").to_sci(), "-1");
        assert_eq!(d("-1.50").to_sci(), "-1.50");
        assert_eq!(d("-1e5").to_sci(), "-1E+5");
        assert_eq!(d("-0.0000001").to_sci(), "-1E-7");
        assert_eq!(d("-0.000001").to_sci(), "-0.000001");
        assert_eq!(d("-12.5e1").to_sci(), "-125");
        assert_eq!(d("-12.5e2").to_sci(), "-1.25E+3");
        assert_eq!(d("-0").to_sci(), "-0");
    }

    #[test]
    fn overflow() {
        assert_eq!(Dec::zero().add(&d("1e1000000")), Err(Overflow));
        assert_eq!(d("1e999999").add(&d("9e999999")), Err(Overflow));
        assert!(d("-0").is_zero() && !d("-0").is_negative());
        assert!(d("-1").is_negative());
    }
}
