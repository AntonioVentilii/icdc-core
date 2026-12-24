use candid::{CandidType, Principal};
use serde::{Deserialize, Serialize};
use shared::{
    constants::USD_DECIMALS,
    types::{Price, SeriesId},
};

use crate::types::user::User;

/// Categories of significant events in the clearing system.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum EventType {
    /// A new order was recorded.
    OrderPlaced,
    /// A trade was matched and executed.
    Executed,
    /// A series was settled.
    Settled,
    /// A position was liquidated due to insufficient margin.
    Liquidated,
    /// Part or all of a position left for another clearing; `qty` is the signed change of the
    /// position and `price` the valuation price of the transfer.
    TransferredOut,
    /// Part or all of a position arrived from another clearing; `qty` is the signed change of
    /// the position and `price` the valuation price of the transfer.
    TransferredIn,
    /// A complete set of a categorical series was redeemed at its value
    /// before settlement. Like a `Settled` event, its `qty` is the signed cash
    /// the redemption realised.
    Redeemed,
    /// The account went through the default waterfall: `qty` is what the waterfall paid to
    /// bring its equity back to zero, once its collateral was counted.
    DefaultCovered,
    /// The account shared a loss in the last step of the default waterfall, as one of the
    /// accounts profitable on the day: `qty` is the signed cash it paid, negative.
    LossShared,
}

impl EventType {
    /// Whether the event realises cash and carries it, signed, in its `qty`:
    /// what the leaderboard sums into realised profit and loss.
    #[must_use]
    pub fn realises_cash(&self) -> bool {
        matches!(self, Self::Settled | Self::Redeemed)
    }

    /// Whether the event belongs in the history an account reads of itself
    /// (`get_trade_history`): everything that changed its positions or its cash. A recorded
    /// order did neither.
    #[must_use]
    pub fn shows_in_account_history(&self) -> bool {
        match self {
            Self::Executed
            | Self::Settled
            | Self::Liquidated
            | Self::TransferredOut
            | Self::TransferredIn
            | Self::Redeemed
            | Self::DefaultCovered
            | Self::LossShared => true,
            Self::OrderPlaced => false,
        }
    }

    /// Whether the `qty` of the event is signed cash that entered or left the account's
    /// balance: the kinds that realise cash, and a share of a loss. The profit of a day, which
    /// the default waterfall reads, is the sum of these.
    #[must_use]
    pub fn carries_cash(&self) -> bool {
        self.realises_cash() || matches!(self, Self::LossShared)
    }
}

/// A recorded event in the clearing system.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct Event {
    /// Identifies what happened in this clearing: the rows of one trade, or of one side of a
    /// position transfer, share it.
    pub event_id: u64,
    /// The principal of the clearing canister.
    pub clearing_id: Principal,
    /// The series ID associated with the event.
    pub series_id: SeriesId,
    /// The user associated with the event.
    pub user: User,
    /// The quantity involved in the event.
    pub qty: i128,
    /// The price at which the event occurred (if applicable).
    pub price: Price,
    /// The type of the event.
    pub event_type: EventType,
    /// Timestamp in nanoseconds since UNIX epoch.
    pub timestamp: u64,
}

/// A single executed trade on a series, as surfaced by the market-wide
/// price-history query.
///
/// Each executed trade emits two [`Event`] rows (one per counterparty) that
/// share the same `event_id`, `price`, and `timestamp`. A price history needs
/// only one point per trade, so this collapses the pair to the trade-level
/// facts a front end plots (`price`/`timestamp` for the sparkline, `qty` for
/// optional volume) without exposing either counterparty's principal in a
/// market-wide read.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SeriesTradePoint {
    /// Id of the trade's [`Event`] rows. Strictly increasing in execution
    /// order, so it doubles as the pagination cursor.
    pub event_id: u64,
    /// Execution price of the trade.
    pub price: Price,
    /// Traded quantity (positive).
    pub qty: i128,
    /// Execution timestamp in nanoseconds since UNIX epoch.
    pub timestamp: u64,
}

impl SeriesTradePoint {
    /// Traded notional of this single trade (`qty · price`) in USD base units
    /// (the `USD_DECIMALS` scale).
    ///
    /// Scales by the decimal *delta* between the price's precision and
    /// `USD_DECIMALS`, so when a series prices in `USD_DECIMALS` (the common
    /// case) the result is exactly `qty · value`, with no intermediate
    /// `×10^USD_DECIMALS` that could clamp before a later divide cancels it.
    /// Saturating, so a pathological trade clamps rather than overflows.
    #[must_use]
    pub fn notional_usd_base(&self) -> i128 {
        let value = i128::try_from(self.price.value()).unwrap_or(i128::MAX);
        let base = self.qty.saturating_mul(value);
        let delta = i32::from(USD_DECIMALS) - i32::from(self.price.decimals());

        if delta >= 0 {
            base.saturating_mul(10_i128.saturating_pow(u32::try_from(delta).unwrap_or(0)))
        } else {
            base / 10_i128.saturating_pow(u32::try_from(-delta).unwrap_or(0))
        }
    }
}

/// Running per-series traded-volume totals, maintained alongside the trade
/// index so a batch volume read stays `O(#series)` instead of scanning each
/// series' tape. A pure projection of the executed rows in `EVENTS` (not
/// persisted), rebuilt on upgrade and folded incrementally on each trade.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SeriesVolumeAggregate {
    /// Cumulative traded notional (Σ `qty · price`) in USD base units.
    pub notional_usd: i128,
    /// Number of executed trades folded in.
    pub trade_count: u64,
}

impl SeriesVolumeAggregate {
    /// Folds one trade's notional (USD base units) into the running totals.
    pub fn record(&mut self, notional_usd: i128) {
        self.notional_usd = self.notional_usd.saturating_add(notional_usd);
        self.trade_count = self.trade_count.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::EventType;

    #[test]
    fn an_account_reads_everything_that_changed_its_positions_or_its_cash() {
        for shown in [
            EventType::Executed,
            EventType::Settled,
            EventType::Liquidated,
            EventType::TransferredOut,
            EventType::TransferredIn,
            EventType::Redeemed,
            EventType::DefaultCovered,
            EventType::LossShared,
        ] {
            assert!(shown.shows_in_account_history(), "{shown:?}");
        }
        assert!(!EventType::OrderPlaced.shows_in_account_history());
    }

    #[test]
    fn a_share_of_a_loss_carries_cash_and_realises_none() {
        assert!(EventType::LossShared.carries_cash());
        assert!(!EventType::LossShared.realises_cash());
        assert!(EventType::Settled.carries_cash() && EventType::Redeemed.carries_cash());
        assert!(!EventType::DefaultCovered.carries_cash());
        assert!(!EventType::Executed.carries_cash());
    }
}
