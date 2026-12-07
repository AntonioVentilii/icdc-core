use crate::payoffs::types::RoundingMode;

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
pub(crate) fn scale_price(
    value: u128,
    target_decimals: u32,
    source_precision: u32,
    mode: RoundingMode,
) -> u128 {
    match shift(target_decimals, source_precision) {
        Shift::Up(places) => value * 10_u128.pow(places),
        Shift::Down(places) => divide(value, 10_u128.pow(places), mode),
    }
}

/// [`scale_price`] for a value that moves cash as it is: `None` when the result, or the power of
/// ten on the way to it, does not fit.
pub(crate) fn checked_scale_price(
    value: u128,
    target_decimals: u32,
    source_precision: u32,
    mode: RoundingMode,
) -> Option<u128> {
    match shift(target_decimals, source_precision) {
        Shift::Up(places) => value.checked_mul(10_u128.checked_pow(places)?),
        Shift::Down(places) => Some(divide(value, 10_u128.checked_pow(places)?, mode)),
    }
}

#[cfg(test)]
mod tests {
    use super::{checked_scale_price, scale_price};
    use crate::payoffs::types::RoundingMode;

    #[test]
    fn checked_scaling_agrees_with_scaling_where_it_fits() {
        for (value, target, source) in [
            (0, 4, 8),
            (1, 4, 8),
            (123_456_789, 4, 8),
            (123_456_789, 4, 4),
            (7, 4, 0),
            (u128::MAX, 4, 8),
            (u128::MAX / 10_000, 4, 0),
        ] {
            assert_eq!(
                checked_scale_price(value, target, source, RoundingMode::Floor),
                Some(scale_price(value, target, source, RoundingMode::Floor))
            );
            assert_eq!(
                checked_scale_price(value, target, source, RoundingMode::Ceil),
                Some(scale_price(value, target, source, RoundingMode::Ceil))
            );
        }
    }

    #[test]
    fn checked_scaling_refuses_what_does_not_fit() {
        // One more than the largest value that fits four more decimals.
        let too_large = u128::MAX / 10_000 + 1;
        assert_eq!(
            checked_scale_price(too_large, 4, 0, RoundingMode::Ceil),
            None
        );
        // A power of ten beyond `u128`, in either direction.
        assert_eq!(checked_scale_price(1, 39, 0, RoundingMode::Ceil), None);
        assert_eq!(checked_scale_price(1, 0, 39, RoundingMode::Floor), None);
    }
}
