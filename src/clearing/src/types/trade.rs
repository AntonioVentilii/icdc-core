use candid::{CandidType, Deserialize};
use serde::Serialize;
use shared::types::{BalanceDomain, DecimalValue, OutcomeId, Price, SeriesId};

use crate::types::{errors::AmountOverflow, user::User};

/// A unique identifier for a matched trade.
#[derive(
    CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash,
)]
pub struct TradeId(String);
impl From<String> for TradeId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

/// A unique identifier for a limit order.
#[derive(
    CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash,
)]
pub struct OrderId(String);
impl From<String> for OrderId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

/// A unique identifier for a position transfer operation.
#[derive(
    CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash,
)]
pub struct TransferId(String);
impl From<String> for TransferId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

/// Represents the side of an order or trade.
#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Buy,
    Sell,
}

/// Represents a limit order stored in the clearing canister.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct LimitOrder {
    pub order_id: OrderId,
    pub creator: User,
    pub series_id: SeriesId,
    pub outcome_id: Option<OutcomeId>,
    pub side: Side,
    /// Number of Series Units (contracts), where 1 unit represents exposure to 1.0 of the
    /// underlying asset. This value must always be positive; the direction (buy/long vs
    /// sell/short) is determined by the `side` field.
    pub qty: i128,
    /// Limit price in the precision defined by the associated series (`series.price_precision`).
    pub price: Price,
    /// Amount blocked in collateral (denominated in USD base units, see `USD_DECIMALS`).
    pub blocked_margin_usd: u128,
    /// The balance domain this order belongs to.
    pub balance_domain: BalanceDomain,
    /// `Some(true)` when the order opened exposure on placement and passed the
    /// series' trading rules for its whole quantity. Otherwise (no rules, or it
    /// only reduced the maker's position then, or it was placed before the field
    /// existed) each fill is checked against the rules and the maker's position
    /// at fill time.
    pub vetted_by_rules: Option<bool>,
}

/// A change of position that would increase exposure on a series whose price index is stale
/// (deleveraging-only mode, `docs/risk/margin-model.md` section 5.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeleveragingOnly {
    /// The underlying whose index is stale.
    pub underlying: String,
}

/// A trade that would raise the Cover 2 requirement of its balance domain above what stands
/// behind it (the open interest cap, `docs/risk/margin-model.md` section 10.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenInterestCapReached {
    /// The requirement the trade would leave, in USD base units.
    pub requirement_usd: u128,
    /// The default fund plus the protocol tranche, in USD base units.
    pub resources_usd: u128,
}

/// A change of position that would open or grow a short `Call` or `Put` while the margin engine
/// is not running (`docs/risk/margin-model.md`, section 15: a seller is margined by liquidation
/// and risk-based initial margin, phases 5 and 6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortOptionNeedsMarginEngine {
    /// The option series.
    pub series_id: SeriesId,
}

/// Why the quantity of an order, a trade or a complete set was refused
/// (`check_quantity` in `src/clearing/src/trade/rules.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuantityOutOfRange {
    /// Zero or negative.
    NotPositive,
    /// Above the largest quantity one request may carry.
    AboveMaximum {
        /// The largest quantity accepted, in contracts.
        max: i128,
    },
}

/// Why an order broke the series' trading rules (see
/// [`TradingRules`](shared::types::TradingRules)).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TradingRuleViolation {
    /// The order's size is outside `[min, max]` or off the step.
    OrderSizeOutOfBounds {
        /// The smallest size allowed.
        min: u128,
        /// The largest size allowed.
        max: u128,
        /// The increment sizes come in.
        step: u128,
    },
    /// The share cost is below the floor.
    ShareCostBelowFloor {
        /// The lowest share cost allowed.
        min_share_cost: DecimalValue,
    },
}

/// Why an account cannot carry the reserved margin a trade, or a position transfer, leaves it
/// with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PostTradeMarginError {
    /// The equity after the trade does not cover the reserved margin.
    InsufficientMargin {
        /// The account.
        user: User,
        /// Its equity after the trade, floored at zero.
        balance: u128,
        /// The reserved margin it would carry.
        required: u128,
    },
    /// A figure of the check does not fit.
    MathOverflow,
}

impl From<AmountOverflow> for PostTradeMarginError {
    fn from(_: AmountOverflow) -> Self {
        Self::MathOverflow
    }
}
