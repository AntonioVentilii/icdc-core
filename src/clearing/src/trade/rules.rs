//! The engine's admission rules for orders that open exposure (see
//! [`TradingRules`]): checked on every order path, after the series and the
//! caller's access are known and before any margin is reserved.

use core::cmp::Ordering;

use shared::types::{
    BalanceDomain, DecimalValue, OutcomeId, PayoffType, Price, Series, TradingRules,
};

use crate::{
    memory::{POSITIONS, RISK_STATE},
    types::{
        trade::{
            DeleveragingOnly, QuantityOutOfRange, ShortOptionNeedsMarginEngine, Side,
            TradingRuleViolation,
        },
        user::User,
    },
};

/// The largest quantity, in contracts, that one order, one trade or one mint or redemption of
/// complete sets may carry.
///
/// Amounts are signed 128-bit integers of USD base units, a range of a little over `10^38`. This
/// bound gives the quantity 18 of those digits and leaves 20 for the price of one contract in
/// base units (up to `10^16` USD at `USD_DECIMALS`), so the notional of any admitted request at
/// such a price fits. A price above that, or a sum that outgrows the range, is refused by the
/// checked arithmetic of the path that computes it (`utils/amounts.rs`). A position may grow past
/// this bound through several trades: it limits a request, not a holding.
pub(crate) const MAX_ORDER_QTY: i128 = 10_i128.pow(18);

/// Checks the quantity of an order, a trade or a mint or redemption of complete sets: positive
/// and at most [`MAX_ORDER_QTY`]. Every path that takes a quantity from a caller starts here.
///
/// # Errors
/// The [`QuantityOutOfRange`] that says which bound it broke.
pub(crate) fn check_quantity(qty: i128) -> Result<(), QuantityOutOfRange> {
    if qty <= 0 {
        return Err(QuantityOutOfRange::NotPositive);
    }
    if qty > MAX_ORDER_QTY {
        return Err(QuantityOutOfRange::AboveMaximum { max: MAX_ORDER_QTY });
    }
    Ok(())
}

/// Rejects changes of position that increase exposure on a series in deleveraging-only mode.
/// Each change is a position `(before, after)`; one that does not grow in absolute size is always
/// accepted, so positions can still be reduced or closed while the index is stale.
///
/// # Errors
/// [`DeleveragingOnly`] when a change increases exposure and the series depends on a stale index.
pub(crate) fn check_deleveraging_only(
    series: &Series,
    changes: &[(i128, i128)],
    now_ns: u64,
) -> Result<(), DeleveragingOnly> {
    let increases = changes
        .iter()
        .any(|&(before, after)| after.unsigned_abs() > before.unsigned_abs());
    if !increases {
        return Ok(());
    }
    match RISK_STATE.with(|s| s.borrow().deleveraging_only_series(series, now_ns)) {
        Some(underlying) => Err(DeleveragingOnly { underlying }),
        None => Ok(()),
    }
}

/// Rejects changes of position that open or grow a short `Call` or `Put` while the margin engine
/// is not running. Each change is a position `(before, after)`; `margin_engine_active` is
/// [`margin_engine_active`](crate::risk::margin_engine_active) at every call site.
///
/// A short option is margined by liquidation and risk-based initial margin, and nothing else: no
/// reserve stands in for them. So until they run, a short can only shrink. A long can still be
/// bought, from a holder who is selling one. A Social series moves no cash and is not gated.
///
/// # Errors
/// [`ShortOptionNeedsMarginEngine`] when a change ends more short than it started.
pub(crate) fn check_short_option(
    series: &Series,
    changes: &[(i128, i128)],
    margin_engine_active: bool,
) -> Result<(), ShortOptionNeedsMarginEngine> {
    if margin_engine_active
        || series.balance_domain == BalanceDomain::Social
        || !matches!(series.payoff_type, PayoffType::Call | PayoffType::Put)
    {
        return Ok(());
    }
    let grows_short = changes
        .iter()
        .any(|&(before, after)| after < 0 && after < before);
    if grows_short {
        return Err(ShortOptionNeedsMarginEngine {
            series_id: series.series_id.clone(),
        });
    }
    Ok(())
}

/// Checks `user`'s order of `qty` shares on `side` at `price` against the
/// series' trading rules, reading the user's current position from state.
///
/// Returns whether the rules were applied: `true` when the order opens exposure
/// on a series whose rules cover it and passed them, `false` when no rule
/// applied (no rules, a payoff they do not cover, or an order that only reduces
/// the position).
///
/// # Errors
/// The [`TradingRuleViolation`] the order commits.
pub(crate) fn check_trading_rules(
    series: &Series,
    user: User,
    outcome_id: Option<&OutcomeId>,
    side: Side,
    qty: i128,
    price: &Price,
) -> Result<bool, TradingRuleViolation> {
    let Some(rules) = &series.trading_rules else {
        return Ok(false);
    };
    let net_qty = POSITIONS.with(|positions| {
        positions
            .borrow()
            .get(&(user, series.series_id.clone(), outcome_id.cloned()))
            .map_or(0, |position| position.net_qty)
    });
    check_order_against_rules(rules, &series.payoff_type, side, qty, price, net_qty)
}

/// Pure core of [`check_trading_rules`], with the same return value.
///
/// An order that only reduces the position the caller already holds (opposite
/// side, no larger than it) opens nothing and passes. So does any order on a
/// payoff other than `Binary` or `Categorical`, where a share does not pay one
/// unit of the payout.
///
/// # Errors
/// [`TradingRuleViolation::ShareCostBelowFloor`] when a share costs less than
/// the floor; [`TradingRuleViolation::OrderSizeOutOfBounds`] when the order's
/// size, its notional rounded up to the next whole step, is outside
/// `[min, max]` or more than one share above the notional.
pub(crate) fn check_order_against_rules(
    rules: &TradingRules,
    payoff_type: &PayoffType,
    side: Side,
    qty: i128,
    price: &Price,
    net_qty: i128,
) -> Result<bool, TradingRuleViolation> {
    if !matches!(payoff_type, PayoffType::Binary | PayoffType::Categorical) {
        return Ok(false);
    }
    let reduces = match side {
        Side::Buy => net_qty < 0 && qty <= -net_qty,
        Side::Sell => net_qty > 0 && qty <= net_qty,
    };
    if reduces {
        return Ok(false);
    }

    // One payout unit is `10^decimals` in the price's own fixed point.
    let unit = 10_u128.checked_pow(u32::from(price.decimals()));
    let share_cost = match side {
        Side::Buy => Some(price.value()),
        Side::Sell => unit.and_then(|unit| unit.checked_sub(price.value())),
    };

    if let Some(floor) = &rules.min_share_cost {
        if !share_cost.is_some_and(|cost| at_least(cost, price.decimals(), floor)) {
            return Err(TradingRuleViolation::ShareCostBelowFloor {
                min_share_cost: floor.clone(),
            });
        }
    }

    if let Some(size) = &rules.order_size {
        let within = (|| {
            let unit = unit?;
            let share_cost = share_cost.filter(|cost| *cost > 0)?;
            let notional = qty
                .try_into()
                .ok()
                .and_then(|q: u128| q.checked_mul(share_cost))?;
            let step = size.step.checked_mul(unit)?;
            let rounded = notional.div_ceil(step).checked_mul(step)?;
            let min = size.min.checked_mul(unit)?;
            let max = size.max.checked_mul(unit)?;
            Some(rounded - notional < share_cost && min <= rounded && rounded <= max)
        })();
        if within != Some(true) {
            return Err(TradingRuleViolation::OrderSizeOutOfBounds {
                min: size.min,
                max: size.max,
                step: size.step,
            });
        }
    }

    Ok(true)
}

/// Whether `cost`, a fraction of one payout unit with `decimals` decimals, is at
/// least `floor`. The side with fewer decimals is scaled up to the other's, so
/// neither is rounded; when that scaling overflows, the scaled side exceeds
/// anything the other can hold, which settles the comparison exactly.
fn at_least(cost: u128, decimals: u8, floor: &DecimalValue) -> bool {
    match decimals.cmp(&floor.decimals) {
        Ordering::Equal => cost >= floor.value,
        // The floor is scaled up: if that overflows, no cost reaches it.
        Ordering::Greater => 10_u128
            .checked_pow(u32::from(decimals - floor.decimals))
            .and_then(|scale| floor.value.checked_mul(scale))
            .is_some_and(|scaled_floor| cost >= scaled_floor),
        // The cost is scaled up: if that overflows, it is above any floor.
        Ordering::Less => 10_u128
            .checked_pow(u32::from(floor.decimals - decimals))
            .and_then(|scale| cost.checked_mul(scale))
            .is_none_or(|scaled_cost| scaled_cost >= floor.value),
    }
}

#[cfg(test)]
mod tests {
    use shared::types::{DecimalValue, OrderSizeRule, PayoffType, Price, TradingRules};

    use super::{at_least, check_order_against_rules};
    use crate::types::trade::{Side, TradingRuleViolation};

    /// The values engine `eng_0` sets: sizes 10 to 200 in steps of 10, floor 0.05.
    fn eng_0_rules() -> TradingRules {
        TradingRules {
            order_size: Some(OrderSizeRule {
                min: 10,
                max: 200,
                step: 10,
            }),
            min_share_cost: Some(DecimalValue::new(5, 2)),
        }
    }

    fn size_only() -> TradingRules {
        TradingRules {
            min_share_cost: None,
            ..eng_0_rules()
        }
    }

    fn floor_only() -> TradingRules {
        TradingRules {
            order_size: None,
            ..eng_0_rules()
        }
    }

    /// A price with 4 decimals, given in basis points of one unit.
    fn bps(value: u128) -> Price {
        Price::new(value, 4)
    }

    fn check(
        rules: &TradingRules,
        side: Side,
        qty: i128,
        price: &Price,
    ) -> Result<bool, TradingRuleViolation> {
        check_order_against_rules(rules, &PayoffType::Binary, side, qty, price, 0)
    }

    fn is_size_error(result: &Result<bool, TradingRuleViolation>) -> bool {
        matches!(
            result,
            Err(TradingRuleViolation::OrderSizeOutOfBounds {
                min: 10,
                max: 200,
                step: 10
            })
        )
    }

    #[test]
    fn sizes_on_the_steps_within_the_bounds_pass() {
        // 20 shares at 0.50 commit 10; 400 at 0.50 commit 200.
        assert_eq!(check(&size_only(), Side::Buy, 20, &bps(5_000)), Ok(true));
        assert_eq!(check(&size_only(), Side::Buy, 400, &bps(5_000)), Ok(true));
        // A sell commits the complement: 25 shares at 0.60 commit 25 * 0.40 = 10.
        assert_eq!(check(&size_only(), Side::Sell, 25, &bps(6_000)), Ok(true));
    }

    #[test]
    fn a_size_rounded_down_to_whole_shares_passes() {
        // 30 shares at 0.33 commit 9.90: the call of 10 sized down to whole
        // shares, less than one share (0.33) short of it.
        assert_eq!(check(&size_only(), Side::Buy, 30, &bps(3_300)), Ok(true));
        // 606 shares at 0.33 commit 199.98, a call of 200.
        assert_eq!(check(&size_only(), Side::Buy, 606, &bps(3_300)), Ok(true));
    }

    #[test]
    fn a_size_below_the_minimum_is_refused() {
        // 10 shares at 0.50 commit 5, a call of 10 short by ten shares.
        assert!(is_size_error(&check(
            &size_only(),
            Side::Buy,
            10,
            &bps(5_000)
        )));
    }

    #[test]
    fn a_size_above_the_maximum_is_refused() {
        // 420 shares at 0.50 commit 210.
        assert!(is_size_error(&check(
            &size_only(),
            Side::Buy,
            420,
            &bps(5_000)
        )));
    }

    #[test]
    fn a_size_off_the_step_is_refused() {
        // 30 shares at 0.50 commit 15, five units off any step.
        assert!(is_size_error(&check(
            &size_only(),
            Side::Buy,
            30,
            &bps(5_000)
        )));
        // 39 shares at 0.50 commit 19.50: a whole share (0.50) short of 20.
        assert!(is_size_error(&check(
            &size_only(),
            Side::Buy,
            39,
            &bps(5_000)
        )));
    }

    #[test]
    fn a_share_cost_under_the_floor_is_refused_on_either_side() {
        let below = |result: Result<bool, TradingRuleViolation>| {
            matches!(
                result,
                Err(TradingRuleViolation::ShareCostBelowFloor { min_share_cost })
                    if min_share_cost == DecimalValue::new(5, 2)
            )
        };
        assert!(below(check(&floor_only(), Side::Buy, 100, &bps(400))));
        // Selling at 0.97 costs the seller 0.03 a share.
        assert!(below(check(&floor_only(), Side::Sell, 100, &bps(9_700))));
    }

    #[test]
    fn a_share_cost_at_or_above_the_floor_passes() {
        assert_eq!(check(&floor_only(), Side::Buy, 100, &bps(500)), Ok(true));
        assert_eq!(check(&floor_only(), Side::Sell, 100, &bps(9_500)), Ok(true));
        // A price with fewer decimals than the floor is compared exactly.
        assert_eq!(
            check(&floor_only(), Side::Buy, 100, &Price::new(1, 1)),
            Ok(true)
        );
    }

    #[test]
    fn the_floor_compares_exactly_across_decimals_without_overflow() {
        let floor = DecimalValue::new(5, 2);
        // 0.01 at 39 decimals: scaling the cost up to the floor's 2 decimals
        // is not needed, the floor is scaled to 39 decimals instead.
        assert!(!at_least(10_u128.pow(37), 39, &floor));
        assert!(at_least(5 * 10_u128.pow(37), 39, &floor));
        // A floor that cannot be scaled to the cost's decimals is out of reach.
        assert!(!at_least(u128::MAX, 60, &floor));
        // The cost is scaled up to the floor's decimals.
        assert!(at_least(1, 1, &DecimalValue::new(5, 18)));
        assert!(!at_least(4, 2, &floor));
    }

    #[test]
    fn an_order_that_only_reduces_a_position_is_not_checked() {
        let rules = eng_0_rules();
        // Each order below is 7 shares, far under the minimum size, and pays a
        // share cost under the floor: a sell at 0.97 costs 0.03, a buy at 0.03.
        let check_with = |side: Side, qty: i128, price: u128, net_qty: i128| {
            check_order_against_rules(&rules, &PayoffType::Binary, side, qty, &bps(price), net_qty)
        };
        // Selling 7 of a 50-share long.
        assert_eq!(check_with(Side::Sell, 7, 9_700, 50), Ok(false));
        // Buying back 7 of a 50-share short.
        assert_eq!(check_with(Side::Buy, 7, 300, -50), Ok(false));
        // Selling more than the long flips the position, so it is checked.
        assert!(check_with(Side::Sell, 51, 9_700, 50).is_err());
        // Adding to a position is checked.
        assert!(check_with(Side::Buy, 7, 300, 50).is_err());
    }

    #[test]
    fn rules_apply_to_categorical_but_not_to_option_payoffs() {
        let rules = eng_0_rules();
        let long_shot = bps(300);
        assert!(check_order_against_rules(
            &rules,
            &PayoffType::Categorical,
            Side::Buy,
            1,
            &long_shot,
            0
        )
        .is_err());
        assert_eq!(
            check_order_against_rules(&rules, &PayoffType::Call, Side::Buy, 1, &long_shot, 0),
            Ok(false)
        );
    }
}
