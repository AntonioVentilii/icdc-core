use candid::CandidType;
use serde::{Deserialize, Serialize};

use crate::types::DecimalValue;

/// Admission rules an engine applies to the orders that open exposure on its
/// series, on top of the margin check every order passes.
///
/// Set on the [`Engine`](crate::types::Engine) by its admins and copied into each
/// [`Series`](crate::types::Series) the engine creates, so a series keeps the
/// rules it was listed with. They apply to `Binary` and `Categorical` series,
/// where one share pays one unit of the payout; other payoffs ignore them.
/// Every rule is optional and an engine that sets none trades as before.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TradingRules {
    /// Bounds on what an opening order commits.
    pub order_size: Option<OrderSizeRule>,
    /// The lowest share cost an opening order may pay (the price on a buy, its
    /// complement on a sell), as a fraction of one payout unit. A floor of
    /// `0.05` caps what a winning share returns at 20 times its cost.
    pub min_share_cost: Option<DecimalValue>,
}

/// Bounds on the notional of an opening order, in whole units of the series'
/// payout: the quantity times what one share costs the caller.
///
/// Orders are sized in whole shares, so a notional rarely lands on a multiple of
/// `step` exactly. It is read as the next multiple of `step` at or above it,
/// which must fall within `[min, max]` and be less than one share away.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct OrderSizeRule {
    /// The smallest size, a positive multiple of `step`.
    pub min: u128,
    /// The largest size, a multiple of `step` not below `min`.
    pub max: u128,
    /// The increment sizes come in; positive.
    pub step: u128,
}

/// Why a set of [`TradingRules`] was refused.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum TradingRulesError {
    /// `step` is zero.
    ZeroStep,
    /// `min` is zero.
    ZeroMin,
    /// `min` is above `max`.
    MinAboveMax,
    /// `min` or `max` is not a multiple of `step`.
    BoundOffStep,
    /// The share cost floor is not strictly between zero and one payout unit,
    /// or carries more decimals than [`MAX_SHARE_COST_DECIMALS`].
    ShareCostFloorOutOfRange,
}

/// The most decimals a share cost floor may carry, so it scales without
/// overflow against any order price.
pub const MAX_SHARE_COST_DECIMALS: u8 = 18;

impl TradingRules {
    /// Checks that every rule set is coherent.
    ///
    /// # Errors
    /// The first [`TradingRulesError`] found.
    pub fn validate(&self) -> Result<(), TradingRulesError> {
        if let Some(size) = &self.order_size {
            size.validate()?;
        }
        if let Some(floor) = &self.min_share_cost {
            let in_range = floor.decimals <= MAX_SHARE_COST_DECIMALS
                && floor.value > 0
                && floor.value < 10_u128.pow(u32::from(floor.decimals));
            if !in_range {
                return Err(TradingRulesError::ShareCostFloorOutOfRange);
            }
        }
        Ok(())
    }
}

impl OrderSizeRule {
    fn validate(&self) -> Result<(), TradingRulesError> {
        if self.step == 0 {
            return Err(TradingRulesError::ZeroStep);
        }
        if self.min == 0 {
            return Err(TradingRulesError::ZeroMin);
        }
        if self.min > self.max {
            return Err(TradingRulesError::MinAboveMax);
        }
        if !self.min.is_multiple_of(self.step) || !self.max.is_multiple_of(self.step) {
            return Err(TradingRulesError::BoundOffStep);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{OrderSizeRule, TradingRules, TradingRulesError};
    use crate::types::DecimalValue;

    fn size(min: u128, max: u128, step: u128) -> TradingRules {
        TradingRules {
            order_size: Some(OrderSizeRule { min, max, step }),
            min_share_cost: None,
        }
    }

    fn floor(value: u128, decimals: u8) -> TradingRules {
        TradingRules {
            order_size: None,
            min_share_cost: Some(DecimalValue::new(value, decimals)),
        }
    }

    #[test]
    fn accepts_coherent_rules() {
        assert_eq!(size(10, 200, 10).validate(), Ok(()));
        assert_eq!(size(10, 10, 10).validate(), Ok(()));
        assert_eq!(floor(5, 2).validate(), Ok(()));
        assert_eq!(
            TradingRules {
                order_size: None,
                min_share_cost: None
            }
            .validate(),
            Ok(())
        );
    }

    #[test]
    fn refuses_incoherent_sizes() {
        assert_eq!(
            size(10, 200, 0).validate(),
            Err(TradingRulesError::ZeroStep)
        );
        assert_eq!(size(0, 200, 10).validate(), Err(TradingRulesError::ZeroMin));
        assert_eq!(
            size(20, 10, 10).validate(),
            Err(TradingRulesError::MinAboveMax)
        );
        assert_eq!(
            size(15, 200, 10).validate(),
            Err(TradingRulesError::BoundOffStep)
        );
        assert_eq!(
            size(10, 205, 10).validate(),
            Err(TradingRulesError::BoundOffStep)
        );
    }

    #[test]
    fn refuses_a_floor_outside_the_unit_interval() {
        for (value, decimals) in [(0, 2), (100, 2), (150, 2), (1, 19)] {
            assert_eq!(
                floor(value, decimals).validate(),
                Err(TradingRulesError::ShareCostFloorOutOfRange),
                "{value}e-{decimals}"
            );
        }
    }
}
