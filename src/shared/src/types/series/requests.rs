//! What a caller sends to register, fork or edit a series, and what the registry answers.

use candid::CandidType;
use serde::{Deserialize, Serialize};

use super::{Outcome, PayoffType, Series, SeriesId};
use crate::{
    constants::{DEFAULT_SOCIAL_MAX_PER_HOUR, DEFAULT_SOCIAL_MAX_PER_USER},
    impl_from_result,
    types::{
        description::Description, domain::BalanceDomain, engine::EngineId, groups::TradingAccess,
        payout::PayoutUnit, price::Price, resolution::Resolution,
    },
};

/// Errors that can occur during series-related operations.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum SeriesError {
    /// Returned when attempting to add a series that already exists.
    SeriesAlreadyExists,
    /// Returned when the provided title exceeds the maximum allowed length.
    TitleTooLong,
    /// Returned when the provided description exceeds the maximum allowed length.
    DescriptionTooLong,
    /// Returned when the resolution clause is empty (a non-empty clause is compulsory).
    ResolutionClauseEmpty,
    /// Returned when the resolution clause exceeds the maximum allowed length.
    ResolutionClauseTooLong,
    /// Returned when the caller may not change the metadata of a series.
    Unauthorized,
    /// Returned when the provided payout unit is not supported by the protocol.
    UnsupportedPayoutUnit,
    /// Social reward title exceeds limit.
    RewardTitleTooLong,
    /// Social reward description exceeds limit.
    RewardDescriptionTooLong,
    /// Social reward icon URL exceeds limit.
    RewardIconUrlTooLong,
    /// Social markets must have `Restricted` trading access.
    SocialMarketMustBeRestricted,
    /// Social markets require a `NonMonetary` payout unit.
    SocialMarketRequiresNonMonetaryPayout,
    /// The caller has exceeded the hourly social market creation limit.
    SocialRateLimitExceeded,
    /// The caller has reached the maximum number of social markets allowed per user.
    SocialMaxPerUserReached,
    /// The source series specified in a fork does not exist.
    SourceSeriesNotFound,
    /// Forked series must have `Restricted` trading access.
    ForkMustBeRestricted,
    /// The caller has reached the maximum number of forks for this source series.
    ForkLimitReached,
    /// The specified Engine does not exist or the caller does not hold the required role on it.
    EngineRoleNotHeld,
    /// Non-controller callers must specify an `engine_id` for non-social markets.
    EngineIdRequired,
    /// The provided locale tag is not a valid BCP 47 shape or exceeds the length limit.
    InvalidLocale,
    /// Returned when the targeted series does not exist.
    SeriesNotFound,
    /// A `Linear` series requires a `settlement_cap`.
    LinearRequiresSettlementCap,
    /// A `Linear` series must not define categorical `outcomes`.
    LinearRejectsOutcomes,
    /// A `Linear` series must not define a `strike`: the forward rate is the
    /// trade price, not a series-fixed strike.
    LinearRejectsStrike,
    /// `settlement_cap` was provided on a non-`Linear` series.
    SettlementCapOnlyForLinear,
    /// The provided `settlement_cap` is not strictly positive.
    InvalidSettlementCap,
    /// The provided `start_ns` is at or before the registry's current time.
    ///
    /// A series that is already live must be registered with `start_ns: None`,
    /// which is the single canonical encoding of "tradeable immediately".
    /// Allowing a past start would let the same market exist under two ids.
    StartNotInFuture,
    /// The provided `start_ns` is at or after `expiry_ns`, leaving no window in
    /// which the series could ever be traded.
    StartNotBeforeExpiry,
}

/// Input parameters for registering a new derivative series.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct AddSeriesParams {
    /// The underlying asset ticker (case-insensitive, e.g., "ICP").
    pub underlying: String,
    /// The balance domain this series belongs to.
    pub balance_domain: BalanceDomain,
    /// Expiry timestamp in nanoseconds since UNIX epoch.
    pub expiry_ns: u64,
    /// Optional timestamp at which trading opens. See [`Series::start_ns`].
    ///
    /// Omit (`None`) for a series that is tradeable immediately. When set, it
    /// must be strictly in the future and strictly before `expiry_ns`.
    pub start_ns: Option<u64>,
    /// The payoff model for the series.
    pub payoff_type: PayoffType,
    /// The option strike price, if applicable.
    pub strike: Option<Price>,
    /// Upper settlement bound for `Linear` series (forwards/NDF/futures).
    /// Compulsory for `Linear`, `None` otherwise. See `Series::settlement_cap`.
    pub settlement_cap: Option<Price>,
    /// The number of decimals used for prices and strikes in this series.
    pub price_precision: u8,
    /// The unit in which the contract payoff is expressed.
    pub payout_unit: PayoutUnit,
    /// The price oracle identifier (case-insensitive, e.g., "Coingecko").
    pub oracle_source: String,
    /// A short, descriptive title for the series.
    pub title: String,
    /// A detailed description of the series.
    pub description: Description,
    /// The settlement terms describing how this market resolves.
    /// Compulsory: every new series must state how it settles.
    pub resolution: Resolution,
    /// The defined outcomes for categorical markets (ordered).
    pub outcomes: Option<Vec<Outcome>>,
    /// An optional icon URL for the market.
    pub icon_url: Option<String>,
    /// An optional banner URL for the market.
    pub banner_url: Option<String>,
    /// Initial trading access policies for the new series. A social market must be
    /// `Restricted`.
    ///
    /// Controls who may submit orders on this market once it is registered.
    /// Pass `[Restricted { groups: [g1, g2, ...] }]` to limit trading to
    /// members of those groups.
    ///
    /// An empty list means `[Open]`, except for a social market, which is refused
    /// without a `Restricted` policy.
    /// Policies can be updated after creation via `update_trading_access`.
    pub trading_access: Vec<TradingAccess>,
    /// The Engine on whose behalf this series is created.
    /// Controllers may omit this (`None`), and so may anyone who creates a social
    /// market. Any other caller must provide a valid `EngineId` on which they
    /// hold the `Creator` role.
    pub engine_id: Option<EngineId>,
    /// Optional [BCP 47](https://www.rfc-editor.org/info/bcp47) locale tag for
    /// `title`, `description`, and any `outcomes[].title`/`description`.
    ///
    /// When `None`, consumers should assume the default locale `"en"`.
    /// Translations are never stored on-chain and are the responsibility of
    /// the consumer.
    pub locale: Option<String>,
}

/// Input parameters for forking (cloning) an existing series into a restricted circle.
///
/// The forked series inherits all defining parameters from the source series but
/// gets a distinct ID (via the `forked_from` hash component) and carries a reference
/// back to the original.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct ForkSeriesParams {
    /// The source series to fork.
    pub source_series_id: SeriesId,
    /// Optional title override. Falls back to the source series title.
    pub title: Option<String>,
    /// Optional description override. Falls back to the source series description.
    pub description: Option<Description>,
    /// Optional resolution override. Falls back to the source series resolution.
    pub resolution: Option<Resolution>,
    /// Trading access policies for the forked series. Must be `Restricted`.
    pub trading_access: Vec<TradingAccess>,
    /// The Engine on whose behalf this fork is created.
    /// Controllers may omit this (`None`), and so may anyone who forks a social
    /// market. Any other caller must provide a valid `EngineId` on which they
    /// hold the `Creator` role.
    pub engine_id: Option<EngineId>,
    /// Optional locale override. Falls back to the source series locale when
    /// `None`. See `Series.locale` for the full semantics.
    pub locale: Option<String>,
}

/// The result of an [`add_series`] operation.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum AddSeriesResult {
    /// Successfully registered the series with the returned [`SeriesId`].
    Ok(SeriesId),
    /// Failed to register the series.
    Err(SeriesError),
}

impl_from_result!(AddSeriesResult, SeriesId, SeriesError);

/// Input parameters for [`update_series_metadata`](../../registry/index.html).
///
/// Edits only **non-critical, non-identity** fields of an existing series.
/// `title`, `resolution`, and every field that feeds the `series_id` hash
/// (underlying, start, expiry, payoff, strike, settlement cap, precision, payout
/// unit, outcomes, oracle source, balance domain) are intentionally **not** editable: changing
/// them would either break the series' identity or rewrite the terms a market
/// already trades on.
///
/// Each field follows a tri-state convention so a single call can leave some
/// fields untouched, set others, and clear nullable ones:
///
/// - `None` → leave the current value unchanged.
/// - `Some(value)` → replace with `value`.
/// - For the `Option<Option<_>>` fields, `Some(None)` → clear the field to `null` (e.g. remove a
///   banner).
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct UpdateSeriesMetadataParams {
    /// The series to update.
    pub series_id: SeriesId,
    /// New plain/markdown/html description. `None` leaves it unchanged.
    pub description: Option<Description>,
    /// New icon URL. `None` leaves it unchanged; `Some(None)` clears it.
    pub icon_url: Option<Option<String>>,
    /// New banner URL. `None` leaves it unchanged; `Some(None)` clears it.
    pub banner_url: Option<Option<String>>,
    /// New [BCP 47](https://www.rfc-editor.org/info/bcp47) locale tag. `None`
    /// leaves it unchanged; `Some(None)` clears it; `Some(Some(tag))` validates
    /// and sets it.
    pub locale: Option<Option<String>>,
}

/// The result of an `update_series_metadata` operation.
///
/// The success payload is boxed because [`Series`] is far larger than
/// [`SeriesError`]; candid serializes `Box<Series>` identically to `Series`.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum UpdateSeriesResult {
    /// Successfully updated; returns the series in its new state.
    Ok(Box<Series>),
    /// Failed to update the series.
    Err(SeriesError),
}

impl From<Result<Series, SeriesError>> for UpdateSeriesResult {
    fn from(value: Result<Series, SeriesError>) -> Self {
        match value {
            Ok(v) => UpdateSeriesResult::Ok(Box::new(v)),
            Err(e) => UpdateSeriesResult::Err(e),
        }
    }
}

/// Configurable rate limits for social (non-monetary) market creation.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SocialLimits {
    /// Maximum social markets any single user may create within a rolling hour.
    pub max_per_hour: u64,
    /// Maximum total social markets any single user may create (lifetime).
    pub max_per_user: u64,
}

impl Default for SocialLimits {
    fn default() -> Self {
        Self {
            max_per_hour: DEFAULT_SOCIAL_MAX_PER_HOUR,
            max_per_user: DEFAULT_SOCIAL_MAX_PER_USER,
        }
    }
}
