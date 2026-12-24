use shared::{constants::USD_DECIMALS, types::Price};

use crate::{
    payoffs::types::RoundingMode,
    types::errors::AmountOverflow,
    utils::amounts::{mul, pow10},
};

/// Which way, and by how many decimal places, a value moves from `source_precision` to
/// `target_decimals`.
enum Shift {
    Up(u32),
    Down(u32),
}

fn shift(target_decimals: u32, source_precision: u32) -> Shift {
    if target_decimals >= source_precision {
        Shift::Up(target_decimals - source_precision)
    } else {
        Shift::Down(source_precision - target_decimals)
    }
}

fn divide(value: u128, factor: u128, mode: RoundingMode) -> u128 {
    match mode {
        RoundingMode::Floor => value / factor,
        RoundingMode::Ceil => value.div_ceil(factor),
    }
}

/// Scales a value from `source_precision` to the target asset decimals.
///
/// # Errors
/// [`AmountOverflow`] when the result, or the power of ten on the way to it, does not fit.
pub(crate) fn scale_price(
    value: u128,
    target_decimals: u32,
    source_precision: u32,
    mode: RoundingMode,
) -> Result<u128, AmountOverflow> {
    match shift(target_decimals, source_precision) {
        Shift::Up(places) => mul(value, pow10(places)?),
        Shift::Down(places) => Ok(divide(value, pow10(places)?, mode)),
    }
}

/// One US dollar in USD base units: what a contract of a Binary or Categorical series pays at most.
pub(crate) fn one_usd() -> u128 {
    10_u128.pow(u32::from(USD_DECIMALS))
}

/// A price in USD base units.
///
/// # Errors
/// [`AmountOverflow`] when it does not fit.
pub(crate) fn price_in_usd(price: &Price, mode: RoundingMode) -> Result<u128, AmountOverflow> {
    scale_price(
        price.value(),
        u32::from(USD_DECIMALS),
        u32::from(price.decimals()),
        mode,
    )
}

#[cfg(test)]
mod tests {
    use super::scale_price;
    use crate::{payoffs::types::RoundingMode, types::errors::AmountOverflow};

    #[test]
    fn scales_up_and_down_with_the_rounding_asked_for() {
        assert_eq!(scale_price(7, 4, 0, RoundingMode::Floor), Ok(70_000));
        assert_eq!(
            scale_price(123_456_789, 4, 4, RoundingMode::Ceil),
            Ok(123_456_789)
        );
        assert_eq!(
            scale_price(123_456_789, 4, 8, RoundingMode::Floor),
            Ok(12_345)
        );
        assert_eq!(
            scale_price(123_456_789, 4, 8, RoundingMode::Ceil),
            Ok(12_346)
        );
        assert_eq!(scale_price(0, 4, 8, RoundingMode::Ceil), Ok(0));
    }

    #[test]
    fn scales_the_largest_values_that_fit() {
        assert_eq!(
            scale_price(u128::MAX, 4, 8, RoundingMode::Floor),
            Ok(u128::MAX / 10_000)
        );
        assert_eq!(
            scale_price(u128::MAX, 4, 8, RoundingMode::Ceil),
            Ok(u128::MAX / 10_000 + 1)
        );
        assert_eq!(
            scale_price(u128::MAX / 10_000, 4, 0, RoundingMode::Ceil),
            Ok(u128::MAX / 10_000 * 10_000)
        );
        assert_eq!(
            scale_price(u128::MAX, 4, 4, RoundingMode::Ceil),
            Ok(u128::MAX)
        );
    }

    #[test]
    fn refuses_what_does_not_fit() {
        // One more than the largest value that fits four more decimals.
        let too_large = u128::MAX / 10_000 + 1;
        assert_eq!(
            scale_price(too_large, 4, 0, RoundingMode::Ceil),
            Err(AmountOverflow)
        );
        // A power of ten beyond `u128`, in either direction.
        assert_eq!(
            scale_price(1, 39, 0, RoundingMode::Ceil),
            Err(AmountOverflow)
        );
        assert_eq!(
            scale_price(1, 0, 39, RoundingMode::Floor),
            Err(AmountOverflow)
        );
    }
}
