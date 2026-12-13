use candid::{CandidType, Principal};
use serde::{Deserialize, Serialize};
use shared::types::{AssetId, BalanceDomain, DecimalValue, SeriesId};

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct SetUnderlyingRiskParamsParams {
    /// Underlying identifier, for example `BTC` or `EUR`. Canonicalized to upper case.
    pub underlying: String,
    pub lambda: DecimalValue,
    pub weekend_weight: DecimalValue,
    pub floor_ratio: DecimalValue,
    pub mpor_days: u32,
    /// Collateral asset priced by this underlying's index, if any.
    pub oracle_asset_id: Option<AssetId>,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct SetRiskMultiplierParams {
    pub underlying: String,
    pub k: DecimalValue,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct SetGlobalRiskMultiplierParams {
    pub k: DecimalValue,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug)]
pub struct SetTimelockDurationParams {
    pub duration_ns: u64,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct NewCalendarEvent {
    pub time_ns: u64,
    /// Variance of the event's day as a multiple of an ordinary day.
    pub weight: DecimalValue,
    pub label: String,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct AddCalendarEventsParams {
    pub underlying: String,
    pub events: Vec<NewCalendarEvent>,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct RemoveCalendarEventParams {
    pub underlying: String,
    pub event_id: u64,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct BeginHistoryUploadParams {
    pub underlying: String,
    /// Where the data comes from, for example `FRED` or `Coinbase`.
    pub source: String,
    /// The source's identifier of the series, for example `DEXUSEU`.
    pub series_id: String,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct PricePointInput {
    /// Days since the Unix epoch, UTC.
    pub date: u32,
    /// USD per unit of the underlying.
    pub price: DecimalValue,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct AppendHistoryChunkParams {
    pub upload_id: u64,
    pub points: Vec<PricePointInput>,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct SealHistoryUploadParams {
    pub upload_id: u64,
    /// Hex SHA-256 of the canonical encoding (see `docs/plans/margin-phase-1-implementation.md`,
    /// section 1.3).
    pub sha256_hex: String,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct GetPriceHistoryParams {
    pub underlying: String,
    /// First date to return (inclusive). Defaults to the start of the history.
    pub from_date: Option<u32>,
    /// Maximum number of points. Defaults to 1,000, capped at 5,000.
    pub limit: Option<u32>,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug)]
pub struct ListRiskAuditParams {
    /// First sequence number to return (inclusive). Defaults to 0.
    pub from_seq: Option<u64>,
    /// Maximum number of entries. Defaults to 100, capped at 1,000.
    pub limit: Option<u32>,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug)]
pub struct RiskAdminParams {
    pub principal: Principal,
}

/// Identifies one pending action.
#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug)]
pub struct PendingActionParams {
    pub action_id: u64,
}

/// Identifies one history upload.
#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug)]
pub struct HistoryUploadParams {
    pub upload_id: u64,
}

/// Identifies one underlying.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct UnderlyingParams {
    pub underlying: String,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct ProposeHistoryRemovalParams {
    pub underlying: String,
    /// First date to remove (inclusive), in days since the Unix epoch.
    pub from_date: u32,
    /// Last date to remove (inclusive), in days since the Unix epoch.
    pub to_date: u32,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug)]
pub struct GetHistoryUploadPointsParams {
    pub upload_id: u64,
    /// First date to return (inclusive). Defaults to the start of the upload.
    pub from_date: Option<u32>,
    /// Maximum number of points. Defaults to 1,000, capped at 5,000.
    pub limit: Option<u32>,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct SetIndexParamsParams {
    pub underlying: String,
    /// Symbol of the underlying at the Exchange Rate Canister, quoted against USD.
    pub xrc_symbol: String,
    /// Minimum number of exchanges that must have answered for a rate to be accepted.
    pub min_sources: u32,
    /// Largest move from the current index accepted without confirmation, as a fraction.
    pub jump_limit: DecimalValue,
    /// Age after which the index is stale.
    pub stale_after_ns: u64,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug)]
pub struct SetXrcIndexIntervalParams {
    pub interval_ns: u64,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct SetStaleMultiplierParams {
    pub multiplier: DecimalValue,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug)]
pub struct SetXrcCanisterParams {
    pub canister_id: Principal,
}

/// A decimal that may be negative: `value / 10^decimals`.
#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignedDecimalValue {
    /// The numeric value (mantissa), with its sign.
    pub value: i128,
    /// The number of decimal places (exponent).
    pub decimals: u8,
}

/// A currency and its money-market rate: what `set_money_market_rate` takes and what
/// `get_mark_params` lists. One type for both, since Candid would give them one name anyway.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct MoneyMarketRate {
    /// Currency code, for example `USD` or `BTC`. Canonicalized to upper case.
    pub currency: String,
    /// Annual simple rate as a fraction: `0.04` is 4%. Between -5% and 100%.
    pub rate: SignedDecimalValue,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct SetMarkParamsParams {
    pub underlying: String,
    /// How far from the model forward the book may take the mark of a `Linear` series, as a
    /// fraction.
    pub mark_band: DecimalValue,
    /// How far from the model volatility an implied volatility may lie and still be used, as a
    /// fraction.
    pub iv_band: DecimalValue,
    /// Size, in USD at the model forward, a side of the book must hold for its quote to count.
    pub impact_notional_usd: DecimalValue,
    /// Time constant of the average of the observed basis.
    pub basis_time_constant_ns: u64,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct GetMarksParams {
    /// The ids of the series to mark, at most 100. The field is not called `series_ids`: a
    /// record of that one field already exists under other names, and Candid, which names types
    /// by their shape, would rename those in the interface.
    pub series: Vec<SeriesId>,
}

/// A historical extreme to add to the stress scenarios of an underlying.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct AddStressScenarioParams {
    pub underlying: String,
    /// What happened, for example `BTC, 12 March 2020`. At most 64 characters.
    pub label: String,
    /// The day of the move, in days since the Unix epoch, UTC. Not in the future.
    pub date: u32,
    /// The size of the move as a fraction of the price, applied down and up: `0.4` is 40%.
    /// Between 1% and 95%.
    pub price_move: DecimalValue,
    /// The relative rise of volatility that came with the move: `0.5` is half as much again.
    /// Between 0 and 3.
    pub volatility_shock: DecimalValue,
}

/// A stretch of the price history to add to the stressed periods of an underlying.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct AddStressedPeriodParams {
    pub underlying: String,
    /// What happened, for example `March 2020`. At most 64 characters.
    pub label: String,
    /// First day, in days since the Unix epoch, UTC.
    pub from_date: u32,
    /// Last day, included. Not in the future, and at most 366 days from the first.
    pub to_date: u32,
}

/// A stress scenario or a stressed period of an underlying, by its id.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct StressEntryParams {
    pub underlying: String,
    pub id: u64,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug)]
pub struct GetStressLossesParams {
    /// The balance domain whose positions are stressed.
    pub domain: BalanceDomain,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct SetDefaultFundParamsParams {
    /// Share of every fee paid to the default fund while it is at or above its target, as a
    /// fraction: `0.2` is 20%.
    pub fee_share: DecimalValue,
    /// Share while the fund is below its target, or while the target has no answer. Never below
    /// `fee_share`.
    pub fee_share_below_target: DecimalValue,
    /// Size of the protocol tranche, as a fraction of the target.
    pub protocol_tranche_ratio: DecimalValue,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug)]
pub struct BalanceDomainParams {
    pub domain: BalanceDomain,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug)]
pub struct ListWaterfallRecordsParams {
    /// Id of the first record to return (inclusive). Defaults to 0.
    pub from_id: Option<u64>,
    /// Maximum number of records. Defaults to 100, capped at 1,000.
    pub limit: Option<u32>,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug)]
pub struct ContributeToDefaultFundParams {
    /// The balance domain whose fund receives the contribution, and whose cash pays it.
    pub domain: BalanceDomain,
    /// The contribution, in USD base units.
    pub amount_usd: u128,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct SetLiquidationParamsParams {
    /// Maintenance margin as a fraction of initial margin: `0.8` is 80%.
    pub mm_ratio: DecimalValue,
    /// Time between two beats of re-margining and liquidation.
    pub heartbeat_interval_ns: u64,
    /// Fee on the notional a liquidation step closes, as a fraction.
    pub liquidation_fee: DecimalValue,
    /// How far from the mark a resting order may be priced and still take a step, as a fraction.
    pub liquidation_slippage: DecimalValue,
    /// The discount to the mark at which the default fund takes a step over, as a fraction.
    pub liquidation_discount: DecimalValue,
    /// The share of a position one step closes, as a fraction.
    pub liquidation_step: DecimalValue,
    /// How far the mark moves in favour of the positions an auto-deleveraging reduces, as a
    /// fraction.
    pub adl_price_adjustment: DecimalValue,
}
