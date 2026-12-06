//! Fixed-point arithmetic for the risk engine.
//!
//! [`Fixed`] is a signed 128-bit integer scaled by `10^12`. Multiplication and division truncate
//! toward zero, every operation is checked, and nothing here uses floating point, so any figure the
//! risk engine publishes can be reproduced exactly from public inputs (see
//! `docs/risk/margin-model.md`, section 7.7).

use core::fmt;

use candid::CandidType;
use serde::{Deserialize, Serialize};
use shared::types::DecimalValue;

/// Number of decimals carried by [`Fixed`].
pub const DECIMALS: u8 = 12;

/// `10^DECIMALS`: the raw value of `1.0`.
pub const SCALE: i128 = 1_000_000_000_000;

/// `ln(2)` at 21 decimals, so that subtracting a multiple of it in [`Fixed::exp`] loses nothing at
/// 12 decimals.
const LN_2_WIDE: i128 = 693_147_180_559_945_309_417;

/// Raw units of [`LN_2_WIDE`] per raw unit of [`Fixed`]: `10^(21 - 12)`.
const LN_2_WIDE_PER_RAW: i128 = 1_000_000_000;

/// `ln(2)` at 12 decimals, rounded to the nearest raw unit.
const LN_2_RAW: i128 = (LN_2_WIDE + LN_2_WIDE_PER_RAW / 2) / LN_2_WIDE_PER_RAW;

/// Upper bound on the terms of the `atanh` series in [`Fixed::ln`]; the series converges long
/// before.
const LN_SERIES_MAX_TERMS: i128 = 64;

/// Upper bound on the terms of the Taylor series in [`Fixed::exp`]. Its argument is at most `ln(2)
/// / 2` in magnitude, so the terms vanish at 12 decimals after about 14.
const EXP_SERIES_MAX_TERMS: i128 = 32;

/// Below this argument [`Fixed::exp`] is zero at 12 decimals (`e^-32` is about `1.3 x 10^-14`).
const EXP_ZERO_BELOW: Fixed = Fixed::from_int(-32);

/// Errors raised by fixed-point operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixedError {
    /// The result does not fit in 128 bits.
    Overflow,
    /// Division by zero.
    DivisionByZero,
    /// Logarithm of a value that is not strictly positive.
    NonPositiveLog,
    /// Square root or unsigned conversion of a negative value.
    Negative,
}

impl fmt::Display for FixedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::Overflow => "fixed-point overflow",
            Self::DivisionByZero => "fixed-point division by zero",
            Self::NonPositiveLog => "logarithm of a non-positive value",
            Self::Negative => "negative value where a non-negative one is required",
        };
        f.write_str(text)
    }
}

/// A signed fixed-point number with 12 decimals.
#[derive(
    CandidType,
    Serialize,
    Deserialize,
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
)]
pub struct Fixed(i128);

impl Fixed {
    pub const ONE: Self = Self(SCALE);
    pub const ZERO: Self = Self(0);

    /// Wraps a raw value, already scaled by `10^12`.
    #[must_use]
    pub const fn from_raw(raw: i128) -> Self {
        Self(raw)
    }

    /// The raw value, scaled by `10^12`.
    #[must_use]
    pub const fn raw(self) -> i128 {
        self.0
    }

    /// The integer `n` as a fixed-point number.
    #[must_use]
    pub const fn from_int(n: i64) -> Self {
        Self(n as i128 * SCALE)
    }

    /// `num / den` as a fixed-point number, truncated toward zero.
    pub fn from_ratio(num: i128, den: i128) -> Result<Self, FixedError> {
        if den == 0 {
            return Err(FixedError::DivisionByZero);
        }
        num.checked_mul(SCALE)
            .and_then(|scaled| scaled.checked_div(den))
            .map(Self)
            .ok_or(FixedError::Overflow)
    }

    /// Converts a [`DecimalValue`], truncating digits beyond 12 decimals.
    pub fn from_decimal(value: &DecimalValue) -> Result<Self, FixedError> {
        let mantissa = i128::try_from(value.value).map_err(|_| FixedError::Overflow)?;
        Self::from_scaled(mantissa, value.decimals)
    }

    /// `mantissa / 10^decimals`, which may be negative, truncating digits beyond 12 decimals
    /// toward zero.
    pub fn from_scaled(mantissa: i128, decimals: u8) -> Result<Self, FixedError> {
        let decimals = u32::from(decimals);
        let own = u32::from(DECIMALS);
        if decimals <= own {
            let factor = 10_i128
                .checked_pow(own - decimals)
                .ok_or(FixedError::Overflow)?;
            mantissa
                .checked_mul(factor)
                .map(Self)
                .ok_or(FixedError::Overflow)
        } else {
            let factor = 10_i128
                .checked_pow(decimals - own)
                .ok_or(FixedError::Overflow)?;
            Ok(Self(mantissa / factor))
        }
    }

    /// Converts to a [`DecimalValue`] with 12 decimals. Fails on negative values.
    pub fn to_decimal(self) -> Result<DecimalValue, FixedError> {
        u128::try_from(self.0)
            .map(|value| DecimalValue::new(value, DECIMALS))
            .map_err(|_| FixedError::Negative)
    }

    pub fn checked_add(self, other: Self) -> Result<Self, FixedError> {
        self.0
            .checked_add(other.0)
            .map(Self)
            .ok_or(FixedError::Overflow)
    }

    pub fn checked_sub(self, other: Self) -> Result<Self, FixedError> {
        self.0
            .checked_sub(other.0)
            .map(Self)
            .ok_or(FixedError::Overflow)
    }

    /// `self x other`, truncated toward zero.
    pub fn checked_mul(self, other: Self) -> Result<Self, FixedError> {
        self.0
            .checked_mul(other.0)
            .map(|product| Self(product / SCALE))
            .ok_or(FixedError::Overflow)
    }

    /// `self / other`, truncated toward zero.
    pub fn checked_div(self, other: Self) -> Result<Self, FixedError> {
        Self::from_ratio(self.0, other.0)
    }

    /// `self / n` for an integer `n`, truncated toward zero.
    pub fn checked_div_int(self, n: i128) -> Result<Self, FixedError> {
        if n == 0 {
            return Err(FixedError::DivisionByZero);
        }
        self.0.checked_div(n).map(Self).ok_or(FixedError::Overflow)
    }

    /// The absolute value.
    pub fn checked_abs(self) -> Result<Self, FixedError> {
        self.0.checked_abs().map(Self).ok_or(FixedError::Overflow)
    }

    /// The floor of the exact square root. Fails on negative values.
    pub fn sqrt(self) -> Result<Self, FixedError> {
        let raw = u128::try_from(self.0).map_err(|_| FixedError::Negative)?;
        let scale = u128::try_from(SCALE).map_err(|_| FixedError::Overflow)?;
        let radicand = raw.checked_mul(scale).ok_or(FixedError::Overflow)?;
        let root = isqrt(radicand);
        i128::try_from(root)
            .map(Self)
            .map_err(|_| FixedError::Overflow)
    }

    /// The natural logarithm, for strictly positive values.
    ///
    /// The argument is reduced to `m` in `[1, 2)` by powers of two, then `ln(m) = 2 x atanh((m - 1)
    /// / (m + 1))` is summed until its terms vanish at 12 decimals. Absolute error stays below
    /// `10^-10` for the price ratios the engine works with.
    pub fn ln(self) -> Result<Self, FixedError> {
        if self.0 <= 0 {
            return Err(FixedError::NonPositiveLog);
        }

        let mut exponent: i128 = 0;
        let mut mantissa = self.0;
        while mantissa >= 2 * SCALE {
            mantissa /= 2;
            exponent += 1;
        }
        while mantissa < SCALE {
            mantissa *= 2;
            exponent -= 1;
        }

        let m = Self(mantissa);
        let y = m
            .checked_sub(Self::ONE)?
            .checked_div(m.checked_add(Self::ONE)?)?;
        let y2 = y.checked_mul(y)?;

        let mut sum = y;
        let mut power = y;
        let mut denominator: i128 = 1;
        while denominator < 2 * LN_SERIES_MAX_TERMS {
            power = power.checked_mul(y2)?;
            if power.0 == 0 {
                break;
            }
            denominator += 2;
            sum = sum.checked_add(power.checked_div_int(denominator)?)?;
        }

        let ln_m = Self(sum.0.checked_mul(2).ok_or(FixedError::Overflow)?);
        let ln_power = exponent
            .checked_mul(LN_2_RAW)
            .map(Self)
            .ok_or(FixedError::Overflow)?;
        ln_m.checked_add(ln_power)
    }

    /// The exponential `e^self`.
    ///
    /// The argument is split as `k x ln(2) + r` with `r` in `[-ln(2) / 2, ln(2) / 2]`, `e^r` is
    /// summed as a Taylor series until its terms vanish at 12 decimals, and the result is scaled
    /// by `2^k`, rounding to the nearest raw unit when `k` is negative. The error stays below
    /// `10^-11` in absolute terms for a negative argument and in relative terms for a positive
    /// one. Fails with [`FixedError::Overflow`] when the result does not fit.
    pub fn exp(self) -> Result<Self, FixedError> {
        if self < EXP_ZERO_BELOW {
            return Ok(Self::ZERO);
        }
        let wide = self
            .0
            .checked_mul(LN_2_WIDE_PER_RAW)
            .ok_or(FixedError::Overflow)?;
        let k = wide
            .checked_add(LN_2_WIDE / 2)
            .ok_or(FixedError::Overflow)?
            .div_euclid(LN_2_WIDE);
        let r = Self((wide - k * LN_2_WIDE) / LN_2_WIDE_PER_RAW);

        let mut sum = Self::ONE;
        let mut term = Self::ONE;
        for n in 1..=EXP_SERIES_MAX_TERMS {
            term = term.checked_mul(r)?.checked_div_int(n)?;
            if term.0 == 0 {
                break;
            }
            sum = sum.checked_add(term)?;
        }

        let power = u32::try_from(k.unsigned_abs())
            .ok()
            .and_then(|exponent| 2_i128.checked_pow(exponent))
            .ok_or(FixedError::Overflow)?;
        if k >= 0 {
            sum.0
                .checked_mul(power)
                .map(Self)
                .ok_or(FixedError::Overflow)
        } else {
            Ok(Self((sum.0 + power / 2) / power))
        }
    }
}

impl fmt::Display for Fixed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.0 < 0 { "-" } else { "" };
        let magnitude = self.0.unsigned_abs();
        let scale = SCALE.unsigned_abs();
        write!(f, "{sign}{}.{:012}", magnitude / scale, magnitude % scale)
    }
}

/// Floor of the square root of `n`, by Newton iteration on integers.
fn isqrt(n: u128) -> u128 {
    if n < 2 {
        return n;
    }
    let mut x = n;
    let mut y = x.div_ceil(2);
    while y < x {
        x = y;
        y = x.midpoint(n / x);
    }
    x
}

#[cfg(test)]
mod tests {
    use shared::types::DecimalValue;

    use super::{Fixed, FixedError, SCALE};

    fn approx(actual: Fixed, expected_raw: i128, tolerance_raw: i128) {
        let diff = (actual.raw() - expected_raw).abs();
        assert!(
            diff <= tolerance_raw,
            "expected {expected_raw}, got {}, diff {diff}",
            actual.raw()
        );
    }

    #[test]
    fn division_of_the_minimum_by_minus_one_overflows() {
        assert_eq!(
            Fixed::from_raw(i128::MIN).checked_div_int(-1),
            Err(FixedError::Overflow)
        );
    }

    #[test]
    fn decimal_round_trip_and_truncation() {
        let price = Fixed::from_decimal(&DecimalValue::new(10_500_000, 2)).unwrap();
        assert_eq!(price, Fixed::from_int(105_000));
        // Digits beyond 12 decimals are truncated.
        let tiny = Fixed::from_decimal(&DecimalValue::new(1_999, 15)).unwrap();
        assert_eq!(tiny.raw(), 1);
        assert_eq!(
            Fixed::from_raw(1_500_000_000_000).to_decimal().unwrap(),
            DecimalValue::new(1_500_000_000_000, 12)
        );
        assert_eq!(Fixed::from_int(-1).to_decimal(), Err(FixedError::Negative));
    }

    #[test]
    fn scaled_values_keep_their_sign() {
        assert_eq!(
            Fixed::from_scaled(-25, 3).unwrap(),
            Fixed::from_raw(-25_000_000_000)
        );
        assert_eq!(Fixed::from_scaled(4, 0).unwrap(), Fixed::from_int(4));
        // Digits beyond 12 decimals are truncated toward zero.
        assert_eq!(Fixed::from_scaled(-1_999, 15).unwrap().raw(), -1);
        assert_eq!(Fixed::from_scaled(i128::MAX, 0), Err(FixedError::Overflow));
    }

    #[test]
    fn mul_and_div_truncate_toward_zero() {
        let third = Fixed::ONE.checked_div(Fixed::from_int(3)).unwrap();
        assert_eq!(third.raw(), 333_333_333_333);
        let negative_third = Fixed::from_int(-1).checked_div(Fixed::from_int(3)).unwrap();
        assert_eq!(negative_third.raw(), -333_333_333_333);
        let product = Fixed::from_raw(1_500_000_000_000)
            .checked_mul(Fixed::from_raw(2_500_000_000_000))
            .unwrap();
        assert_eq!(product, Fixed::from_raw(3_750_000_000_000));
        assert_eq!(
            Fixed::ONE.checked_div(Fixed::ZERO),
            Err(FixedError::DivisionByZero)
        );
        assert_eq!(
            Fixed::from_raw(i128::MAX).checked_mul(Fixed::from_int(2)),
            Err(FixedError::Overflow)
        );
    }

    #[test]
    fn sqrt_is_floor_of_exact_root() {
        assert_eq!(Fixed::from_int(4).sqrt().unwrap(), Fixed::from_int(2));
        assert_eq!(Fixed::ZERO.sqrt().unwrap(), Fixed::ZERO);
        // sqrt(2) = 1.414213562373095...
        assert_eq!(Fixed::from_int(2).sqrt().unwrap().raw(), 1_414_213_562_373);
        // sqrt(0.0001) = 0.01
        assert_eq!(
            Fixed::from_raw(SCALE / 10_000).sqrt().unwrap(),
            Fixed::from_raw(SCALE / 100)
        );
        assert_eq!(Fixed::from_int(-1).sqrt(), Err(FixedError::Negative));
    }

    #[test]
    fn ln_matches_known_values() {
        approx(Fixed::from_int(2).ln().unwrap(), 693_147_180_560, 2);
        // ln(10) = 2.302585092994046
        approx(Fixed::from_int(10).ln().unwrap(), 2_302_585_092_994, 10);
        // ln(0.5) = -0.693147180559945
        approx(
            Fixed::from_raw(SCALE / 2).ln().unwrap(),
            -693_147_180_560,
            2,
        );
        // ln(1.01) = 0.009950330853168
        approx(
            Fixed::from_raw(1_010_000_000_000).ln().unwrap(),
            9_950_330_853,
            10,
        );
        // ln(0.99) = -0.010050335853501
        approx(
            Fixed::from_raw(990_000_000_000).ln().unwrap(),
            -10_050_335_854,
            10,
        );
        assert_eq!(Fixed::ONE.ln().unwrap(), Fixed::ZERO);
        assert_eq!(Fixed::ZERO.ln(), Err(FixedError::NonPositiveLog));
    }

    #[test]
    fn exp_matches_known_values() {
        // (x, e^x), computed independently with 60 significant digits and rounded to 12 decimals.
        let cases: [(i128, i128); 9] = [
            (SCALE, 2_718_281_828_459),
            (-SCALE, 367_879_441_171),
            (SCALE / 2, 1_648_721_270_700),
            (-30_000_000_000, 970_445_533_549),
            (10 * SCALE, 22_026_465_794_806_717),
            (-20 * SCALE, 2_061),
            (1_000_000, 1_000_001_000_001),
            (40 * SCALE, 235_385_266_837_019_985_407_899_910_749),
            (-27_500_000_000_000, 1),
        ];
        for (x, expected) in cases {
            // 10^-11, absolute for a negative argument and relative for a positive one.
            let tolerance = (expected / 100_000_000_000).max(10);
            approx(Fixed::from_raw(x).exp().unwrap(), expected, tolerance);
        }
        assert_eq!(Fixed::ZERO.exp().unwrap(), Fixed::ONE);
    }

    #[test]
    fn exp_vanishes_far_below_zero_and_overflows_far_above() {
        assert_eq!(Fixed::from_int(-33).exp().unwrap(), Fixed::ZERO);
        assert_eq!(Fixed::from_raw(i128::MIN).exp().unwrap(), Fixed::ZERO);
        // e^60 still fits in 128 bits at 12 decimals; e^61 does not.
        assert!(Fixed::from_int(60).exp().is_ok());
        assert_eq!(Fixed::from_int(61).exp(), Err(FixedError::Overflow));
        assert_eq!(Fixed::from_raw(i128::MAX).exp(), Err(FixedError::Overflow));
    }

    #[test]
    fn exp_undoes_ln() {
        for raw in [1_000, SCALE / 3, SCALE, 1_080_000_000_000, 97_531 * SCALE] {
            let value = Fixed::from_raw(raw);
            let round_trip = value.ln().unwrap().exp().unwrap();
            // The error of ln, below 10^-10, becomes a relative error of the same size.
            approx(round_trip, raw, raw / 10_000_000_000 + 2);
        }
    }

    #[test]
    fn checked_abs_drops_the_sign() {
        assert_eq!(
            Fixed::from_int(-3).checked_abs().unwrap(),
            Fixed::from_int(3)
        );
        assert_eq!(
            Fixed::from_int(3).checked_abs().unwrap(),
            Fixed::from_int(3)
        );
        assert_eq!(
            Fixed::from_raw(i128::MIN).checked_abs(),
            Err(FixedError::Overflow)
        );
    }

    #[test]
    fn display_prints_twelve_decimals() {
        assert_eq!(
            Fixed::from_raw(1_500_000_000_000).to_string(),
            "1.500000000000"
        );
        assert_eq!(
            Fixed::from_raw(-250_000_000_000).to_string(),
            "-0.250000000000"
        );
    }
}
