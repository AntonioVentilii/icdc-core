use candid::{CandidType, Deserialize, Principal};
use serde::Serialize;
use shared::{
    impl_from_result,
    types::{Price, SeriesId},
};

use crate::{
    api::trade::errors::TradeError,
    types::{
        event::SeriesTradePoint,
        novation::{
            OutgoingTransfer, OutgoingTransferStatus, PositionTransferError, PositionTransferOffer,
            TransferAnswer,
        },
    },
};

/// Outcome of a matched trade submission.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum SubmitMatchedTradeResult {
    /// Returns `true` if the trade was successfully processed.
    Ok(bool),
    /// Failed to submit or match the trade.
    Err(TradeError),
}
impl_from_result!(SubmitMatchedTradeResult, bool, TradeError);

/// What a clearing answers to a transfer offered by another clearing.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum AcceptPositionTransferResult {
    /// The answer, given once and kept: the legs are in this clearing's book, or it holds
    /// nothing of the transfer and never will.
    Ok(TransferAnswer),
    /// Nothing was decided; the caller may ask again.
    Err(PositionTransferError),
}
impl_from_result!(
    AcceptPositionTransferResult,
    TransferAnswer,
    PositionTransferError
);

/// A transfer whose legs leave this clearing, as its operator sees it.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct PositionTransferView {
    /// The clearing the legs go to.
    pub destination: Principal,
    /// What was offered to it.
    pub offer: PositionTransferOffer,
    /// Where the transfer stands.
    pub status: OutgoingTransferStatus,
    /// When it was prepared (nanoseconds since the UNIX epoch).
    pub prepared_at_ns: u64,
    /// When it was committed or aborted.
    pub resolved_at_ns: Option<u64>,
    /// Why the last call to the destination brought no answer, while the transfer is prepared.
    pub last_error: Option<String>,
}

impl From<&OutgoingTransfer> for PositionTransferView {
    fn from(transfer: &OutgoingTransfer) -> Self {
        Self {
            destination: transfer.destination,
            offer: transfer.offer.clone(),
            status: transfer.status.clone(),
            prepared_at_ns: transfer.prepared_at_ns,
            resolved_at_ns: transfer.resolved_at_ns,
            last_error: transfer.last_error.clone(),
        }
    }
}

/// Outcome of a call on a transfer whose legs leave this clearing.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum PositionTransferResult {
    /// Where the transfer stands after the call.
    Ok(Box<PositionTransferView>),
    /// The call did nothing.
    Err(PositionTransferError),
}

impl From<Result<PositionTransferView, PositionTransferError>> for PositionTransferResult {
    fn from(value: Result<PositionTransferView, PositionTransferError>) -> Self {
        match value {
            Ok(view) => Self::Ok(Box::new(view)),
            Err(e) => Self::Err(e),
        }
    }
}

/// A page of executed trades scoped to a single series.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, Default)]
pub struct SeriesTradeHistoryPage {
    /// Executed trades for the series in this page, one point per trade, ordered
    /// by `event_id` ascending (i.e. execution order).
    pub items: Vec<SeriesTradePoint>,
    /// When `Some`, pass back as `start_after` to fetch the next page (it is the
    /// `event_id` of the last trade returned). `None` means the last page has
    /// been returned.
    pub next_cursor: Option<u64>,
}

/// One aggregated price-history candle: every executed trade on a series whose
/// timestamp falls in a single fixed-width bucket, summarized into the
/// open/high/low/close + volume a chart plots.
///
/// `close` is the bucket's consensus the front end maps to a 0..1 YES
/// probability (the last trade price in the bucket); `open`/`high`/`low` let it
/// draw candles. `high` and `low` compare the values as written, so they hold only
/// while the prices of the series use the same decimals.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SeriesPriceCandle {
    /// Start of the bucket (ns since the Unix epoch); see
    /// [`PriceHistoryInterval::bucket_start`]. Candles are returned ascending by
    /// this field.
    pub bucket_start_ns: u64,
    /// Price of the first trade in the bucket (earliest timestamp, ties broken
    /// by execution order).
    pub open: Price,
    /// Highest trade price in the bucket.
    pub high: Price,
    /// Lowest trade price in the bucket.
    pub low: Price,
    /// Price of the last trade in the bucket (latest timestamp, ties broken by
    /// execution order): the consensus a sparkline/chart plots.
    pub close: Price,
    /// Total traded quantity in the bucket (sum of each trade's positive `qty`).
    pub volume: i128,
    /// Number of executed trades in the bucket.
    pub trade_count: u64,
}

/// A series' executed-trade history aggregated into fixed-width time buckets.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, Default)]
pub struct SeriesPriceHistory {
    /// Buckets that contain at least one trade, ascending by `bucket_start_ns`.
    /// Empty buckets are omitted (the series simply had no trades then), so a
    /// young or untraded market returns an empty vector rather than fabricated
    /// points.
    pub candles: Vec<SeriesPriceCandle>,
}

/// One series' cumulative market-wide traded volume.
///
/// `volume` is the traded *notional*, i.e. the sum over executed trades of
/// `qty · price` (the value that changed hands), in USD base units (the
/// `USD_DECIMALS` scale), not a contract count. `trade_count` is the number of
/// executed trades. An untraded or unknown series totals zero on both.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct SeriesTradedVolume {
    /// The series these totals are for (echoes the requested id).
    pub series_id: SeriesId,
    /// Cumulative traded notional (sum of `qty · price`) in USD base units.
    pub volume: i128,
    /// Number of executed trades on the series.
    pub trade_count: u64,
}
