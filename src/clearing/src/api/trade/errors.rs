use candid::CandidType;
use serde::{Deserialize, Serialize};
use shared::types::{BalanceDomain, DecimalValue, SeriesId};

use crate::{
    account::reassignment::ReassignmentConflict,
    payoffs::PayoffError,
    types::{
        errors::{AmountOverflow, CommonError},
        novation::PositionInTransfer,
        trade::{
            DeleveragingOnly, OpenInterestCapReached, OrderId, PostTradeMarginError,
            QuantityOutOfRange, ShortOptionNeedsMarginEngine, TradingRuleViolation,
        },
        user::User,
    },
};

/// Errors occurring during trade submission or matching.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum TradeError {
    /// A common error occurred.
    Common(CommonError),
    /// The specified series was not found in the registry.
    SeriesNotFound(SeriesId),
    /// The user has insufficient margin to open or maintain the position.
    InsufficientMargin {
        /// The user whose margin is insufficient.
        user: User,
        /// Current margin balance.
        balance: u128,
        /// Required margin for the trade.
        required: u128,
    },
    /// Failed to communicate with the registry canister.
    RegistryError(String),
    /// The specified order was not found.
    OrderNotFound(OrderId),
    /// The caller is not the creator of the order.
    NotOrderCreator,
    /// The trade would violate the no-arbitrage principle (e.g., sum of outcome prices > 1.0).
    ArbitrageLimitExceeded {
        /// The current sum of best bids across all outcomes.
        sum_usd: u128,
        /// The hard limit (usually 1.0 USD).
        limit_usd: u128,
    },
    /// A user tried to trade with themselves.
    SelfTradingNotAllowed,
    /// The trade names the default fund's account as a party. Only the clearing itself moves
    /// that account.
    DefaultFundAccount,
    /// The caller is not authorized to trade on this restricted series.
    ///
    /// Returned when a series carries `TradingAccess::Restricted` policies
    /// and the caller is not a member of any of the referenced groups.
    /// The caller should check `is_trading_authorized` on the registry
    /// or contact the group creator to be added as a member.
    NotAuthorizedToTrade,
    /// The series has an active or finalised settlement plan, so no new
    /// trades, orders, or transfers can be initiated on it.
    ///
    /// Returned whenever a trade-initiating path sees an entry in
    /// `SETTLEMENT_PLANS` for the series. Once a series is settled it is
    /// economically closed: positions are gone, winners' cash is booked,
    /// and opening a new position could only create unbacked exposure.
    SeriesAlreadySettled(SeriesId),
    /// A `Linear` (forward/NDF/future) order price exceeds the series
    /// settlement cap. The agreed forward rate must stay within `[0, cap]` so
    /// the short leg is fully collateralized under the bounded-linear model.
    PriceExceedsSettlementCap {
        /// The submitted order price, scaled to USD base units.
        price_usd: u128,
        /// The series settlement cap, scaled to USD base units.
        cap_usd: u128,
    },
    /// The series is scheduled and its trading window has not opened yet, so no
    /// trades, orders, or transfers can be initiated on it.
    ///
    /// Returned whenever a trade-initiating path sees a series whose `start_ns`
    /// is still in the future. Carries the open so the caller can render a
    /// countdown or retry at the right moment instead of polling blindly.
    SeriesNotStarted {
        /// The series that is not yet open.
        series_id: SeriesId,
        /// The timestamp (nanoseconds since the UNIX epoch) at which it opens.
        start_ns: u64,
    },
    /// The account this call would mutate is being, or has just been, reassigned
    /// to another principal.
    ///
    /// Returned when a call that was suspended at an await straddles an
    /// `admin_reassign_account`: resuming it would recreate state under a
    /// principal whose account has moved. The caller should retry with the
    /// principal that now owns the account.
    AccountUnderReassignment {
        /// The principal whose account is being, or has just been, reassigned.
        user: User,
    },
    /// The series' trading window has closed, so no new exposure can be opened
    /// on it.
    ///
    /// Returned to exposure-opening paths only. Redeeming a complete set stays
    /// available after expiry, because it only releases exposure that already
    /// exists and settlement may not run for some time after the window closes.
    SeriesExpired {
        /// The series whose window has closed.
        series_id: SeriesId,
        /// The timestamp (nanoseconds since the UNIX epoch) at which it closed.
        expiry_ns: u64,
    },
    /// The order would open exposure with a size outside the series' trading
    /// rules. The size is the order's notional (quantity times what one share
    /// costs the caller) rounded up to the next whole `step`; it must lie in
    /// `[min, max]` and be less than one share above the notional. All three
    /// bounds are in whole units of the series' payout.
    OrderSizeOutOfBounds {
        /// The smallest size allowed.
        min: u128,
        /// The largest size allowed.
        max: u128,
        /// The increment sizes come in.
        step: u128,
    },
    /// The order would open exposure at a share cost (the price on a buy, its
    /// complement on a sell) below the series' floor, so a winning share would
    /// return more than the rules allow.
    ShareCostBelowFloor {
        /// The lowest share cost allowed, as a fraction of one payout unit.
        min_share_cost: DecimalValue,
    },
    /// The price index of the series' underlying is stale: only trades and orders that reduce
    /// a position are accepted until it is fresh again.
    DeleveragingOnly {
        /// The underlying whose index is stale.
        underlying: String,
    },
    /// The account is in liquidation in this balance domain: its equity is below its
    /// maintenance margin, and until it is back at it only the clearing places, fills or
    /// cancels its orders.
    AccountInLiquidation {
        /// The balance domain the account is being liquidated in.
        domain: BalanceDomain,
    },
    /// The trade would raise the Cover 2 requirement of the series' balance domain above the
    /// default fund plus the protocol tranche (the open interest cap).
    OpenInterestCapReached {
        /// The requirement the trade would leave, in USD base units.
        requirement_usd: u128,
        /// The default fund plus the protocol tranche, in USD base units.
        resources_usd: u128,
    },
    /// The trade or order would open or grow a short `Call` or `Put` position. A seller of
    /// options is margined by liquidation and risk-based initial margin
    /// (`docs/risk/margin-model.md`, phases 5 and 6), which are not active yet: until they are,
    /// a short option position can only be reduced or closed.
    ShortOptionRequiresMarginEngine {
        /// The option series.
        series_id: SeriesId,
    },
    /// The position this call would change is held by a position transfer to another clearing
    /// that waits for its answer. It is free again as soon as the transfer commits or aborts.
    PositionInTransfer(PositionInTransfer),
    /// The quantity of an order, a trade or a complete set is above the largest the clearing
    /// accepts in one request (`MAX_ORDER_QTY` in `src/clearing/src/trade/rules.rs`). Split it
    /// into several requests.
    QuantityExceedsMaximum {
        /// The largest quantity accepted, in contracts.
        max: i128,
    },
}

impl From<PositionInTransfer> for TradeError {
    fn from(held: PositionInTransfer) -> Self {
        Self::PositionInTransfer(held)
    }
}

impl From<AmountOverflow> for TradeError {
    fn from(overflow: AmountOverflow) -> Self {
        Self::Common(overflow.into())
    }
}

impl From<PayoffError> for TradeError {
    /// A figure that does not fit is [`CommonError::MathOverflow`]; anything else says the series
    /// and the request do not go together.
    fn from(error: PayoffError) -> Self {
        Self::Common(match error {
            PayoffError::MathError(_) => CommonError::MathOverflow,
            other => CommonError::Internal(format!("Payoff calculation failed: {other:?}")),
        })
    }
}

impl From<QuantityOutOfRange> for TradeError {
    fn from(violation: QuantityOutOfRange) -> Self {
        match violation {
            QuantityOutOfRange::NotPositive => Self::Common(CommonError::InvalidInput(
                "Quantity must be positive".to_owned(),
            )),
            QuantityOutOfRange::AboveMaximum { max } => Self::QuantityExceedsMaximum { max },
        }
    }
}

impl From<ShortOptionNeedsMarginEngine> for TradeError {
    fn from(violation: ShortOptionNeedsMarginEngine) -> Self {
        Self::ShortOptionRequiresMarginEngine {
            series_id: violation.series_id,
        }
    }
}

impl From<OpenInterestCapReached> for TradeError {
    fn from(reached: OpenInterestCapReached) -> Self {
        Self::OpenInterestCapReached {
            requirement_usd: reached.requirement_usd,
            resources_usd: reached.resources_usd,
        }
    }
}

impl From<DeleveragingOnly> for TradeError {
    fn from(violation: DeleveragingOnly) -> Self {
        Self::DeleveragingOnly {
            underlying: violation.underlying,
        }
    }
}

impl From<TradingRuleViolation> for TradeError {
    fn from(violation: TradingRuleViolation) -> Self {
        match violation {
            TradingRuleViolation::OrderSizeOutOfBounds { min, max, step } => {
                Self::OrderSizeOutOfBounds { min, max, step }
            }
            TradingRuleViolation::ShareCostBelowFloor { min_share_cost } => {
                Self::ShareCostBelowFloor { min_share_cost }
            }
        }
    }
}

impl From<ReassignmentConflict> for TradeError {
    fn from(conflict: ReassignmentConflict) -> Self {
        Self::AccountUnderReassignment {
            user: conflict.user,
        }
    }
}

impl From<PostTradeMarginError> for TradeError {
    fn from(error: PostTradeMarginError) -> Self {
        match error {
            PostTradeMarginError::InsufficientMargin {
                user,
                balance,
                required,
            } => Self::InsufficientMargin {
                user,
                balance,
                required,
            },
            PostTradeMarginError::MathOverflow => Self::Common(CommonError::MathOverflow),
        }
    }
}
