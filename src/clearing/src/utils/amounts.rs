//! Checked arithmetic on amounts (USD base units, asset base units) and quantities (contracts).
//!
//! Every function returns [`AmountOverflow`] when the result does not fit, and every error enum
//! of a money path converts from it, so a caller writes `add(a, b)?`. Nothing here wraps,
//! saturates upwards or substitutes a figure.

use core::iter::once;

use candid::Nat;
use shared::{
    constants::{BPS_BASE, USD_DECIMALS},
    types::{AssetMetrics, CollateralAssetConfig},
};

use crate::types::errors::AmountOverflow;

/// `10^places`.
pub(crate) fn pow10(places: u32) -> Result<u128, AmountOverflow> {
    10_u128.checked_pow(places).ok_or(AmountOverflow)
}

/// `a + b` for unsigned amounts.
pub(crate) fn add(a: u128, b: u128) -> Result<u128, AmountOverflow> {
    a.checked_add(b).ok_or(AmountOverflow)
}

/// `a * b` for unsigned amounts.
pub(crate) fn mul(a: u128, b: u128) -> Result<u128, AmountOverflow> {
    a.checked_mul(b).ok_or(AmountOverflow)
}

/// The sum of unsigned amounts.
pub(crate) fn sum(amounts: impl IntoIterator<Item = u128>) -> Result<u128, AmountOverflow> {
    amounts.into_iter().try_fold(0, add)
}

/// An unsigned amount as a signed one, for a cash balance or a cashflow.
pub(crate) fn signed(amount: u128) -> Result<i128, AmountOverflow> {
    i128::try_from(amount).map_err(|_| AmountOverflow)
}

/// `a + b` for signed amounts and quantities.
pub(crate) fn add_signed(a: i128, b: i128) -> Result<i128, AmountOverflow> {
    a.checked_add(b).ok_or(AmountOverflow)
}

/// `a - b` for signed amounts and quantities.
pub(crate) fn sub_signed(a: i128, b: i128) -> Result<i128, AmountOverflow> {
    a.checked_sub(b).ok_or(AmountOverflow)
}

/// The value of `qty` contracts at `unit_usd` each, whichever the sign of `qty`. The result also
/// fits a signed amount, because every notional ends in a cash balance or a cashflow.
pub(crate) fn notional(qty: i128, unit_usd: u128) -> Result<u128, AmountOverflow> {
    let value = mul(qty.unsigned_abs(), unit_usd)?;
    signed(value)?;
    Ok(value)
}

/// A reserved margin after it moves by `delta`. A reservation that grows must fit; one that is
/// released stops at zero, as every release of reserved margin does.
pub(crate) fn apply_reserved_delta(reserved: u128, delta: i128) -> Result<u128, AmountOverflow> {
    if delta >= 0 {
        add(reserved, delta.unsigned_abs())
    } else {
        Ok(reserved.saturating_sub(delta.unsigned_abs()))
    }
}

/// `amount` split into `parts` shares that add up to `amount` exactly: each share is the whole
/// quotient and the first one also takes the remainder. No part for `parts == 0`.
pub(crate) fn split_exactly(amount: u128, parts: usize) -> Vec<u128> {
    let Some(count) = u128::try_from(parts).ok().filter(|count| *count > 0) else {
        return Vec::new();
    };
    let share = amount / count;
    once(share + amount % count)
        .chain(once(share).cycle())
        .take(parts)
        .collect()
}

/// `amount x numerator / denominator`, rounded down: a share of an amount. The product is taken
/// on unbounded integers, so what is refused is a result that does not fit, or a denominator of
/// zero.
pub(crate) fn fraction(
    amount: u128,
    numerator: u128,
    denominator: u128,
) -> Result<u128, AmountOverflow> {
    if denominator == 0 {
        return Err(AmountOverflow);
    }
    let share = Nat::from(amount) * Nat::from(numerator) / Nat::from(denominator);
    u128::try_from(share.0).map_err(|_| AmountOverflow)
}

/// What a balance of a collateral asset is worth in USD base units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CollateralValue {
    /// After the asset's haircut: what counts in equity.
    pub usd: u128,
    /// Before the haircut.
    pub pre_haircut_usd: u128,
}

/// Values `amount` base units of a collateral asset, rounding down:
/// `amount x price x (BPS_BASE - haircut) / (BPS_BASE x 10^(asset decimals + price decimals -
/// USD_DECIMALS))`. The products are taken on unbounded integers, so what is refused is a result
/// that does not fit, or a power of ten that does not.
pub(crate) fn collateral_value(
    amount: u128,
    config: &CollateralAssetConfig,
    metric: &AssetMetrics,
) -> Result<CollateralValue, AmountOverflow> {
    let bps_base = u128::from(BPS_BASE);
    let kept_bps = bps_base.saturating_sub(u128::from(metric.haircut_bps));
    let source_decimals = u32::from(config.decimals) + u32::from(metric.price_usd.decimals);
    let target_decimals = u32::from(USD_DECIMALS);

    let gross = Nat::from(amount) * Nat::from(metric.price_usd.value);
    let kept = gross.clone() * Nat::from(kept_bps);
    let (usd, pre_haircut_usd) = if source_decimals >= target_decimals {
        let divisor = Nat::from(pow10(source_decimals - target_decimals)?);
        (
            kept / (Nat::from(bps_base) * divisor.clone()),
            gross / divisor,
        )
    } else {
        let multiplier = Nat::from(pow10(target_decimals - source_decimals)?);
        (
            kept * multiplier.clone() / Nat::from(bps_base),
            gross * multiplier,
        )
    };
    let fit = |value: Nat| u128::try_from(value.0).map_err(|_| AmountOverflow);

    Ok(CollateralValue {
        usd: fit(usd)?,
        pre_haircut_usd: fit(pre_haircut_usd)?,
    })
}

#[cfg(test)]
mod tests {
    use candid::Principal;
    use shared::types::{Asset, AssetMetrics, BalanceDomain, CollateralAssetConfig, DecimalValue};

    use super::{
        add, add_signed, apply_reserved_delta, collateral_value, fraction, mul, notional, pow10,
        signed, split_exactly, sub_signed, sum, CollateralValue,
    };
    use crate::types::errors::AmountOverflow;

    const I128_MAX_UNSIGNED: u128 = i128::MAX.unsigned_abs();

    fn asset(
        decimals: u8,
        price: u128,
        price_decimals: u8,
        haircut_bps: u16,
    ) -> (CollateralAssetConfig, AssetMetrics) {
        (
            CollateralAssetConfig {
                asset_id: "TOKEN".to_owned(),
                asset: Asset::Icrc(Principal::anonymous()),
                symbol: "TOKEN".to_owned(),
                decimals,
                is_enabled: true,
                oracle_id: None,
                allowed_balance_domains: vec![BalanceDomain::Settlement],
            },
            AssetMetrics {
                price_usd: DecimalValue::new(price, price_decimals),
                haircut_bps,
                latest_transfer_fee: None,
                insurance_fee_ratio: None,
                protocol_fee_ratio: None,
                last_updated_ns: None,
            },
        )
    }

    #[test]
    fn unsigned_arithmetic_is_exact_up_to_the_limit_and_refused_past_it() {
        assert_eq!(add(u128::MAX - 1, 1), Ok(u128::MAX));
        assert_eq!(add(u128::MAX, 1), Err(AmountOverflow));
        assert_eq!(mul(u128::MAX / 2, 2), Ok(u128::MAX - 1));
        assert_eq!(mul(u128::MAX / 2 + 1, 2), Err(AmountOverflow));
        assert_eq!(sum([u128::MAX - 3, 1, 2]), Ok(u128::MAX));
        assert_eq!(sum([u128::MAX - 3, 2, 2]), Err(AmountOverflow));
        assert_eq!(sum([]), Ok(0));
        assert_eq!(
            pow10(38),
            Ok(100_000_000_000_000_000_000_000_000_000_000_000_000)
        );
        assert_eq!(pow10(39), Err(AmountOverflow));
    }

    #[test]
    fn signed_arithmetic_is_exact_up_to_the_limits_and_refused_past_them() {
        assert_eq!(add_signed(i128::MAX - 1, 1), Ok(i128::MAX));
        assert_eq!(add_signed(i128::MAX, 1), Err(AmountOverflow));
        assert_eq!(add_signed(i128::MIN, -1), Err(AmountOverflow));
        assert_eq!(sub_signed(i128::MIN + 1, 1), Ok(i128::MIN));
        assert_eq!(sub_signed(i128::MIN, 1), Err(AmountOverflow));
        assert_eq!(sub_signed(0, i128::MIN), Err(AmountOverflow));
        assert_eq!(signed(I128_MAX_UNSIGNED), Ok(i128::MAX));
        assert_eq!(signed(I128_MAX_UNSIGNED + 1), Err(AmountOverflow));
        assert_eq!(signed(u128::MAX), Err(AmountOverflow));
    }

    #[test]
    fn a_notional_fits_a_signed_amount_or_is_refused() {
        assert_eq!(notional(10, 4_000), Ok(40_000));
        assert_eq!(notional(-10, 4_000), Ok(40_000));
        assert_eq!(notional(0, u128::MAX), Ok(0));
        assert_eq!(notional(i128::MAX, 1), Ok(I128_MAX_UNSIGNED));
        assert_eq!(notional(1, I128_MAX_UNSIGNED), Ok(I128_MAX_UNSIGNED));
        // Fits `u128`, not a signed amount.
        assert_eq!(notional(1, I128_MAX_UNSIGNED + 1), Err(AmountOverflow));
        assert_eq!(notional(i128::MIN, 1), Err(AmountOverflow));
        // Fits neither.
        assert_eq!(notional(i128::MAX, 4), Err(AmountOverflow));
        assert_eq!(notional(i128::MAX, u128::MAX), Err(AmountOverflow));
    }

    #[test]
    fn a_reservation_grows_checked_and_is_released_down_to_zero() {
        assert_eq!(apply_reserved_delta(100, 50), Ok(150));
        assert_eq!(apply_reserved_delta(100, -40), Ok(60));
        assert_eq!(apply_reserved_delta(100, -100), Ok(0));
        assert_eq!(apply_reserved_delta(100, -101), Ok(0));
        assert_eq!(apply_reserved_delta(0, i128::MIN), Ok(0));
        assert_eq!(apply_reserved_delta(u128::MAX - 1, 1), Ok(u128::MAX));
        assert_eq!(apply_reserved_delta(u128::MAX, 1), Err(AmountOverflow));
        assert_eq!(
            apply_reserved_delta(u128::MAX, i128::MAX),
            Err(AmountOverflow)
        );
    }

    #[test]
    fn a_fraction_is_rounded_down_and_exact_up_to_the_limit() {
        assert_eq!(fraction(1_000, 1, 3), Ok(333));
        assert_eq!(fraction(999, 2, 3), Ok(666));
        assert_eq!(fraction(0, 5, 7), Ok(0));
        assert_eq!(fraction(u128::MAX, 7, 7), Ok(u128::MAX));
        assert_eq!(fraction(u128::MAX, 1, 2), Ok(u128::MAX / 2));
        assert_eq!(fraction(u128::MAX, 2, 1), Err(AmountOverflow));
        assert_eq!(fraction(1, 1, 0), Err(AmountOverflow));
    }

    #[test]
    fn an_exact_split_adds_up_to_the_amount() {
        assert_eq!(split_exactly(10_000, 3), vec![3_334, 3_333, 3_333]);
        assert_eq!(split_exactly(20_000, 3), vec![6_668, 6_666, 6_666]);
        assert_eq!(split_exactly(30_000, 3), vec![10_000, 10_000, 10_000]);
        assert_eq!(split_exactly(2, 5), vec![2, 0, 0, 0, 0]);
        assert_eq!(split_exactly(7, 1), vec![7]);
        assert_eq!(split_exactly(7, 0), Vec::<u128>::new());
        for amount in [0, 1, 9_999, 10_000, 123_456_789, u128::MAX] {
            for parts in 1..=12 {
                let shares = split_exactly(amount, parts);
                assert_eq!(shares.len(), parts);
                assert_eq!(sum(shares), Ok(amount), "{amount} in {parts}");
            }
        }
    }

    #[test]
    fn collateral_is_valued_at_its_price_after_the_haircut() {
        // 1,000 tokens of 6 decimals at $1.00 with a 10% haircut.
        let (config, metric) = asset(6, 1_000_000, 6, 1_000);
        assert_eq!(
            collateral_value(1_000_000_000, &config, &metric),
            Ok(CollateralValue {
                usd: 9_000_000,
                pre_haircut_usd: 10_000_000
            })
        );
        // Fewer source decimals than USD has: scaled up.
        let (config, metric) = asset(0, 2, 0, 5_000);
        assert_eq!(
            collateral_value(3, &config, &metric),
            Ok(CollateralValue {
                usd: 30_000,
                pre_haircut_usd: 60_000
            })
        );
        // Both figures round down, each from the exact product.
        let (config, metric) = asset(8, 999_999, 6, 1);
        assert_eq!(
            collateral_value(123_456_789, &config, &metric),
            Ok(CollateralValue {
                usd: 12_344,
                pre_haircut_usd: 12_345
            })
        );
    }

    #[test]
    fn a_collateral_value_that_does_not_fit_is_refused() {
        // The products are taken on unbounded integers: a large balance at a large price fits
        // when the decimals bring it back in range.
        let (config, metric) = asset(18, 10_u128.pow(18), 18, 0);
        assert_eq!(
            collateral_value(u128::MAX, &config, &metric).map(|value| value.pre_haircut_usd),
            Ok(u128::MAX / 10_u128.pow(14))
        );
        // The same balance and price with no decimals to divide by.
        let (config, metric) = asset(0, u128::MAX, 0, 0);
        assert_eq!(
            collateral_value(u128::MAX, &config, &metric),
            Err(AmountOverflow)
        );
        // A power of ten beyond `u128` on the way.
        let (config, metric) = asset(255, 1, 255, 0);
        assert_eq!(collateral_value(1, &config, &metric), Err(AmountOverflow));
    }
}
