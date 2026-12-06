//! The standard normal density and distribution in fixed point, for the option marks of
//! `docs/risk/margin-model.md`, section 5.2 (phase 3 plan, section 2.1).
//!
//! Nothing here uses floating point: both functions are sums and quotients of [`Fixed`] values, so
//! a mark can be reproduced exactly.

use crate::risk::fixed::{Fixed, FixedError};

/// `1 / sqrt(2 x pi)` at 12 decimals, rounded to the nearest raw unit.
const INV_SQRT_TWO_PI: Fixed = Fixed::from_raw(398_942_280_401);

/// From this distance on, the density and the tail beyond it are zero at 12 decimals (the tail
/// beyond 8 is about `6 x 10^-16`).
const TAIL_CUTOFF: Fixed = Fixed::from_int(8);

/// Up to this distance the tail is computed from the series around zero, beyond it from the
/// continued fraction. The series multiplies the error of the density by its own sum, which grows
/// with the distance, and the continued fraction needs more levels the closer it gets to zero;
/// at 2 both stay below the error bound of [`norm_cdf`].
const SERIES_LIMIT: Fixed = Fixed::from_int(2);

/// Upper bound on the terms of the series; up to [`SERIES_LIMIT`] they vanish at 12 decimals after
/// about 20.
const SERIES_MAX_TERMS: i128 = 64;

/// Levels of the continued fraction. Beyond [`SERIES_LIMIT`] it has converged at 12 decimals
/// after 40.
const FRACTION_LEVELS: i64 = 60;

/// The standard normal density `exp(-x^2 / 2) / sqrt(2 x pi)`, to an absolute error below
/// `10^-11`.
pub fn norm_pdf(x: Fixed) -> Result<Fixed, FixedError> {
    if x <= Fixed::ZERO.checked_sub(TAIL_CUTOFF)? || x >= TAIL_CUTOFF {
        return Ok(Fixed::ZERO);
    }
    let half_square = x.checked_mul(x)?.checked_div_int(2)?;
    Fixed::ZERO
        .checked_sub(half_square)?
        .exp()?
        .checked_mul(INV_SQRT_TWO_PI)
}

/// The standard normal distribution function: the probability that a standard normal variable is
/// at most `x`, to an absolute error below `5 x 10^-11`.
///
/// `norm_cdf(x) + norm_cdf(-x)` is exactly 1, and the result is exactly 0 or 1 from
/// [`TAIL_CUTOFF`] on.
pub fn norm_cdf(x: Fixed) -> Result<Fixed, FixedError> {
    if x <= Fixed::ZERO.checked_sub(TAIL_CUTOFF)? {
        return Ok(Fixed::ZERO);
    }
    if x < Fixed::ZERO {
        upper_tail(Fixed::ZERO.checked_sub(x)?)
    } else {
        Fixed::ONE.checked_sub(upper_tail(x)?)
    }
}

/// The probability that a standard normal variable exceeds `distance`, for `distance >= 0`.
fn upper_tail(distance: Fixed) -> Result<Fixed, FixedError> {
    if distance >= TAIL_CUTOFF {
        return Ok(Fixed::ZERO);
    }
    let density = norm_pdf(distance)?;
    if distance <= SERIES_LIMIT {
        let half = Fixed::ONE.checked_div_int(2)?;
        half.checked_sub(density.checked_mul(series(distance)?)?)
    } else {
        density.checked_div(fraction(distance)?)
    }
}

/// `sum over n >= 0 of x^(2n + 1) / (1 x 3 x ... x (2n + 1))`, which times the density is the
/// probability of falling between 0 and `x`. Every term is positive, so nothing cancels.
fn series(x: Fixed) -> Result<Fixed, FixedError> {
    let square = x.checked_mul(x)?;
    let mut sum = x;
    let mut term = x;
    for n in 1..=SERIES_MAX_TERMS {
        term = term.checked_mul(square)?.checked_div_int(2 * n + 1)?;
        if term == Fixed::ZERO {
            break;
        }
        sum = sum.checked_add(term)?;
    }
    Ok(sum)
}

/// The continued fraction `x + 1 / (x + 2 / (x + 3 / (x + ...)))`, cut at [`FRACTION_LEVELS`] and
/// evaluated from the innermost level out. The density divided by it is the upper tail (Laplace).
fn fraction(x: Fixed) -> Result<Fixed, FixedError> {
    let mut value = x;
    for level in (1..=FRACTION_LEVELS).rev() {
        value = x.checked_add(Fixed::from_int(level).checked_div(value)?)?;
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::{norm_cdf, norm_pdf};
    use crate::risk::fixed::{Fixed, SCALE};

    /// The documented error bound of [`norm_cdf`], `5 x 10^-11`, in raw units.
    const CDF_TOLERANCE: i128 = 50;
    /// The documented error bound of [`norm_pdf`], `10^-11`, in raw units.
    const PDF_TOLERANCE: i128 = 10;

    fn assert_close(actual: Fixed, expected_raw: i128, tolerance_raw: i128) {
        let diff = (actual.raw() - expected_raw).abs();
        assert!(
            diff <= tolerance_raw,
            "expected {expected_raw}, got {}, diff {diff}",
            actual.raw()
        );
    }

    #[test]
    fn the_distribution_matches_reference_values() {
        // (x, N(x)), computed independently with 60 significant digits and rounded to 12
        // decimals. The quantiles -1.959963984540, 0.674489750196 and 1.644853626951 are the
        // 2.5%, 75% and 95% points of statistical tables.
        let cases: [(i128, i128); 16] = [
            (-7_500_000_000_000, 0),
            (-7_000_000_000_000, 1),
            (-6_000_000_000_000, 987),
            (-5_000_000_000_000, 286_652),
            (-4_000_000_000_000, 31_671_242),
            (-3_000_000_000_000, 1_349_898_032),
            (-2_500_000_000_000, 6_209_665_326),
            (-2_000_000_000_001, 22_750_131_948),
            (-2_000_000_000_000, 22_750_131_948),
            (-1_959_963_984_540, 25_000_000_000),
            (-1_000_000_000_000, 158_655_253_931),
            (-500_000_000_000, 308_537_538_726),
            (-1_000_000, 499_999_601_058),
            (100_000_000_000, 539_827_837_277),
            (674_489_750_196, 750_000_000_000),
            (1_644_853_626_951, 950_000_000_000),
        ];
        for (x, expected) in cases {
            assert_close(
                norm_cdf(Fixed::from_raw(x)).unwrap(),
                expected,
                CDF_TOLERANCE,
            );
        }
    }

    #[test]
    fn the_distribution_is_exact_at_zero_and_in_the_far_tails() {
        assert_eq!(norm_cdf(Fixed::ZERO).unwrap(), Fixed::from_raw(SCALE / 2));
        assert_eq!(norm_cdf(Fixed::from_int(8)).unwrap(), Fixed::ONE);
        assert_eq!(norm_cdf(Fixed::from_int(-8)).unwrap(), Fixed::ZERO);
        assert_eq!(norm_cdf(Fixed::from_raw(i128::MAX)).unwrap(), Fixed::ONE);
        assert_eq!(
            norm_cdf(Fixed::from_raw(i128::MIN + 1)).unwrap(),
            Fixed::ZERO
        );
        assert_eq!(norm_cdf(Fixed::from_raw(i128::MIN)).unwrap(), Fixed::ZERO);
    }

    #[test]
    fn the_distribution_is_symmetric_and_does_not_decrease_across_hundredths() {
        // Every hundredth from -8.5 to 8.5, which crosses both switches between the series, the
        // continued fraction and the cutoff.
        let mut previous = Fixed::ZERO;
        for hundredths in -850..=850_i128 {
            let x = Fixed::from_raw(hundredths * SCALE / 100);
            let value = norm_cdf(x).unwrap();
            let mirrored = norm_cdf(Fixed::from_raw(-x.raw())).unwrap();
            assert_eq!(value.checked_add(mirrored).unwrap(), Fixed::ONE);
            assert!(value >= previous, "N fell at {x}");
            assert!(value >= Fixed::ZERO && value <= Fixed::ONE);
            previous = value;
        }
    }

    #[test]
    fn the_density_matches_reference_values() {
        let cases: [(i128, i128); 5] = [
            (0, 398_942_280_401),
            (1_000_000_000_000, 241_970_724_519),
            (-2_000_000_000_000, 53_990_966_513),
            (4_000_000_000_000, 133_830_226),
            (7_000_000_000_000, 9),
        ];
        for (x, expected) in cases {
            assert_close(
                norm_pdf(Fixed::from_raw(x)).unwrap(),
                expected,
                PDF_TOLERANCE,
            );
        }
        assert_eq!(norm_pdf(Fixed::from_int(8)).unwrap(), Fixed::ZERO);
        assert_eq!(norm_pdf(Fixed::from_int(-8)).unwrap(), Fixed::ZERO);
        assert_eq!(norm_pdf(Fixed::from_raw(i128::MAX)).unwrap(), Fixed::ZERO);
    }
}
