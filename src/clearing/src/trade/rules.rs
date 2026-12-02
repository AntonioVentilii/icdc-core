//! The engine's admission rules for orders that open exposure (see
//! [`TradingRules`]): checked on every order path, after the series and the
//! caller's access are known and before any margin is reserved.

use shared::types::{DecimalValue, OutcomeId, PayoffType, Price, Series, TradingRules};

use crate::{
    api::trade::errors::TradeError,
    memory::POSITIONS,
    types::{trade::Side, user::User},
};

/// Checks `user`'s order of `qty` shares on `side` at `price` against the
/// series' trading rules, reading the user's current position from state.
///
/// # Errors
/// [`TradeError::ShareCostBelowFloor`] or [`TradeError::OrderSizeOutOfBounds`].
pub(crate) fn check_trading_rules(
    series: &Series,
    user: User,
    outcome_id: Option<&OutcomeId>,
    side: Side,
    qty: i128,
    price: &Price,
) -> Result<(), TradeError> {
    let Some(rules) = &series.trading_rules else {
        return Ok(());
    };
    let net_qty = POSITIONS.with(|positions| {
        positions
            .borrow()
            .get(&(user, series.series_id.clone(), outcome_id.cloned()))
            .map_or(0, |position| position.net_qty)
    });
    check_order_against_rules(rules, &series.payoff_type, side, qty, price, net_qty)
}

/// Pure core of [`check_trading_rules`].
///
/// An order that only reduces the position the caller already holds (opposite
/// side, no larger than it) opens nothing and passes. So does any order on a
/// payoff other than `Binary` or `Categorical`, where a share does not pay one
/// unit of the payout.
///
/// # Errors
/// [`TradeError::ShareCostBelowFloor`] when a share costs less than the floor;
/// [`TradeError::OrderSizeOutOfBounds`] when the order's size, its notional
/// rounded up to the next whole step, is outside `[min, max]` or more than one
/// share above the notional.
pub(crate) fn check_order_against_rules(
    rules: &TradingRules,
    payoff_type: &PayoffType,
    side: Side,
    qty: i128,
    price: &Price,
    net_qty: i128,
) -> Result<(), TradeError> {
    if !matches!(payoff_type, PayoffType::Binary | PayoffType::Categorical) {
        return Ok(());
    }
    let reduces = match side {
        Side::Buy => net_qty < 0 && qty <= -net_qty,
        Side::Sell => net_qty > 0 && qty <= net_qty,
    };
    if reduces {
        return Ok(());
    }

    // One payout unit is `10^decimals` in the price's own fixed point.
    let unit = 10_u128.checked_pow(u32::from(price.decimals()));
    let share_cost = match side {
        Side::Buy => Some(price.value()),
        Side::Sell => unit.and_then(|unit| unit.checked_sub(price.value())),
    };

    if let Some(floor) = &rules.min_share_cost {
        if !share_cost.is_some_and(|cost| at_least(cost, price.decimals(), floor)) {
            return Err(TradeError::ShareCostBelowFloor {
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
            return Err(TradeError::OrderSizeOutOfBounds {
                min: size.min,
                max: size.max,
                step: size.step,
            });
        }
    }

    Ok(())
}

/// Whether `cost`, a fraction of one payout unit with `decimals` decimals, is at
/// least `floor`. Compared at a common scale, so neither side is rounded.
fn at_least(cost: u128, decimals: u8, floor: &DecimalValue) -> bool {
    let scaled_cost = 10_u128
        .checked_pow(u32::from(floor.decimals))
        .and_then(|scale| cost.checked_mul(scale));
    let scaled_floor = 10_u128
        .checked_pow(u32::from(decimals))
        .and_then(|scale| floor.value.checked_mul(scale));
    match (scaled_cost, scaled_floor) {
        (Some(cost), Some(floor)) => cost >= floor,
        // A cost too large to scale is far above any floor below one unit.
        (None, _) => true,
        (Some(_), None) => false,
    }
}

#[cfg(test)]
mod tests {
    use shared::types::{DecimalValue, OrderSizeRule, PayoffType, Price, TradingRules};

    use super::check_order_against_rules;
    use crate::{api::trade::errors::TradeError, types::trade::Side};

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

    fn check(rules: &TradingRules, side: Side, qty: i128, price: &Price) -> Result<(), TradeError> {
        check_order_against_rules(rules, &PayoffType::Binary, side, qty, price, 0)
    }

    fn is_size_error(result: &Result<(), TradeError>) -> bool {
        matches!(
            result,
            Err(TradeError::OrderSizeOutOfBounds {
                min: 10,
                max: 200,
                step: 10
            })
        )
    }

    #[test]
    fn sizes_on_the_steps_within_the_bounds_pass() {
        // 20 shares at 0.50 commit 10; 400 at 0.50 commit 200.
        assert!(check(&size_only(), Side::Buy, 20, &bps(5_000)).is_ok());
        assert!(check(&size_only(), Side::Buy, 400, &bps(5_000)).is_ok());
        // A sell commits the complement: 25 shares at 0.60 commit 25 * 0.40 = 10.
        assert!(check(&size_only(), Side::Sell, 25, &bps(6_000)).is_ok());
    }

    #[test]
    fn a_size_rounded_down_to_whole_shares_passes() {
        // 30 shares at 0.33 commit 9.90: the call of 10 sized down to whole
        // shares, less than one share (0.33) short of it.
        assert!(check(&size_only(), Side::Buy, 30, &bps(3_300)).is_ok());
        // 606 shares at 0.33 commit 199.98, a call of 200.
        assert!(check(&size_only(), Side::Buy, 606, &bps(3_300)).is_ok());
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
        let below = |result: Result<(), TradeError>| {
            matches!(
                result,
                Err(TradeError::ShareCostBelowFloor { min_share_cost })
                    if min_share_cost == DecimalValue::new(5, 2)
            )
        };
        assert!(below(check(&floor_only(), Side::Buy, 100, &bps(400))));
        // Selling at 0.97 costs the seller 0.03 a share.
        assert!(below(check(&floor_only(), Side::Sell, 100, &bps(9_700))));
    }

    #[test]
    fn a_share_cost_at_or_above_the_floor_passes() {
        assert!(check(&floor_only(), Side::Buy, 100, &bps(500)).is_ok());
        assert!(check(&floor_only(), Side::Sell, 100, &bps(9_500)).is_ok());
        // A price with fewer decimals than the floor is compared exactly.
        assert!(check(&floor_only(), Side::Buy, 100, &Price::new(1, 1)).is_ok());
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
        assert!(check_with(Side::Sell, 7, 9_700, 50).is_ok());
        // Buying back 7 of a 50-share short.
        assert!(check_with(Side::Buy, 7, 300, -50).is_ok());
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
        assert!(
            check_order_against_rules(&rules, &PayoffType::Call, Side::Buy, 1, &long_shot, 0)
                .is_ok()
        );
    }
}
