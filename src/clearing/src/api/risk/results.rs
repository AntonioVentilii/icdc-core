use candid::{CandidType, Principal};
use serde::{Deserialize, Serialize};
use shared::{
    impl_from_result,
    types::{AssetId, BalanceDomain, DecimalValue, SeriesId},
};

use super::{
    errors::{MarkError, RiskError, StressError},
    params::{MoneyMarketRate, SignedDecimalValue},
};
use crate::risk::{
    default_fund::WaterfallCause, index::IndexAttempt, liquidation::BeatReport,
    waterfall::ContributionError,
};

macro_rules! risk_result {
    ($name:ident, $ok:ty) => {
        #[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
        pub enum $name {
            Ok($ok),
            Err(RiskError),
        }
        impl From<Result<$ok, RiskError>> for $name {
            fn from(res: Result<$ok, RiskError>) -> Self {
                match res {
                    Ok(v) => Self::Ok(v),
                    Err(e) => Self::Err(e),
                }
            }
        }
    };
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum RiskUnitResult {
    Ok,
    Err(RiskError),
}
impl From<Result<(), RiskError>> for RiskUnitResult {
    fn from(res: Result<(), RiskError>) -> Self {
        match res {
            Ok(()) => Self::Ok,
            Err(e) => Self::Err(e),
        }
    }
}

risk_result!(RiskIdResult, u64);
risk_result!(RiskIdsResult, Vec<u64>);
risk_result!(RiskCountResult, u32);
risk_result!(RiskChangeResult, RiskChangeView);
risk_result!(VolatilityResult, VolatilityView);
risk_result!(PriceHistoryResult, Vec<PricePointView>);
risk_result!(RiskGovernanceResult, RiskGovernanceView);
risk_result!(UnderlyingRiskParamsResult, Vec<UnderlyingRiskParamsView>);
risk_result!(CalendarEventsResult, Vec<CalendarEventView>);
risk_result!(PendingActionsResult, Vec<PendingActionView>);
risk_result!(IndexResult, Box<IndexView>);
risk_result!(IndicesResult, Vec<IndexView>);
risk_result!(PriceParamsResult, PriceParamsView);
risk_result!(MarksResult, Vec<SeriesMarkView>);
risk_result!(MarkSettingsResult, MarkSettingsView);
risk_result!(StressLibraryResult, Vec<UnderlyingStressLibraryView>);

/// Whether a requested change took effect or waits behind the timelock.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum RiskChangeView {
    Applied,
    Pending {
        action_id: u64,
        executable_at_ns: u64,
    },
}

/// One entry of the public risk audit log.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct RiskAuditEntryView {
    pub seq: u64,
    pub time_ns: u64,
    pub caller: Principal,
    pub description: String,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct RiskGovernanceView {
    pub risk_admins: Vec<Principal>,
    pub global_k: DecimalValue,
    pub timelock_duration_ns: u64,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct UnderlyingRiskParamsView {
    pub underlying: String,
    pub lambda: DecimalValue,
    pub weekend_weight: DecimalValue,
    pub floor_ratio: DecimalValue,
    pub mpor_days: u32,
    pub k: DecimalValue,
    pub oracle_asset_id: Option<AssetId>,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct CalendarEventView {
    pub id: u64,
    pub time_ns: u64,
    pub weight: DecimalValue,
    pub label: String,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum PendingActionKindView {
    LowerRiskMultiplier {
        underlying: String,
        from: DecimalValue,
        to: DecimalValue,
    },
    LowerGlobalRiskMultiplier {
        from: DecimalValue,
        to: DecimalValue,
    },
    ChangeTimelockDuration {
        from_ns: u64,
        to_ns: u64,
    },
    ActivateHistoryUpload {
        upload_id: u64,
    },
    RemoveHistoryPoints {
        underlying: String,
        from_date: u32,
        to_date: u32,
        expected_sha256: String,
    },
    AddRiskAdmin {
        principal: Principal,
    },
    ChangeIndexParams {
        underlying: String,
        from: IndexParamsView,
        to: IndexParamsView,
    },
    ChangeXrcIndexInterval {
        from_ns: u64,
        to_ns: u64,
    },
    ChangeMoneyMarketRate {
        currency: String,
        from: SignedDecimalValue,
        to: SignedDecimalValue,
    },
    ChangeMarkParams {
        underlying: String,
        from: MarkParamsView,
        to: MarkParamsView,
    },
    RemoveStressScenario {
        underlying: String,
        scenario: StressScenarioView,
    },
    RemoveStressedPeriod {
        underlying: String,
        period: StressedPeriodView,
    },
    ChangeDefaultFundParams {
        from: DefaultFundParamsView,
        to: DefaultFundParamsView,
    },
    ChangeLiquidationParams {
        from: LiquidationParamsView,
        to: LiquidationParamsView,
    },
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct PendingActionView {
    pub id: u64,
    pub action: PendingActionKindView,
    pub proposed_by: Principal,
    pub proposed_at_ns: u64,
    pub executable_at_ns: u64,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum HistoryUploadStatusView {
    Open,
    Sealed { action_id: u64 },
    Activated { activated_at_ns: u64 },
    Cancelled,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct HistoryUploadView {
    pub id: u64,
    pub underlying: String,
    pub source: String,
    pub series_id: String,
    pub point_count: u32,
    pub first_date: Option<u32>,
    pub last_date: Option<u32>,
    pub sha256: Option<String>,
    pub status: HistoryUploadStatusView,
    pub created_by: Principal,
    pub created_at_ns: u64,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct PricePointView {
    pub date: u32,
    pub price: DecimalValue,
}

/// Daily volatility per unit of volatility time.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct VolatilityView {
    pub underlying: String,
    pub sigma_ewma: DecimalValue,
    /// Long-run volatility over the whole history. Absent while the estimate is provisional.
    pub sigma_long_run: Option<DecimalValue>,
    /// `max(sigma_ewma, floor_ratio x sigma_long_run)`. Absent while the estimate is provisional.
    pub sigma_used: Option<DecimalValue>,
    /// True while the history holds fewer than 250 returns: the EWMA is published, but there is no
    /// long-run volatility and no floor yet.
    pub is_provisional: bool,
    pub returns: u32,
    pub last_date: u32,
    pub mpor_days: u32,
    /// Volatility time over the next `mpor_days` days, including weekends and calendar events.
    pub mpor_volatility_time: DecimalValue,
    /// `k x global_k x stale_factor`, the last being `stale_multiplier` while the underlying's
    /// index is stale.
    pub k_effective: DecimalValue,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct IndexParamsView {
    pub xrc_symbol: String,
    pub min_sources: u32,
    pub jump_limit: DecimalValue,
    pub stale_after_ns: u64,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct IndexValueView {
    /// USD per unit of the underlying.
    pub price: DecimalValue,
    /// When the source observed the price.
    pub observed_at_ns: u64,
    /// Number of exchanges that answered.
    pub sources: u32,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexStatusView {
    Live,
    /// Live, with a move beyond the jump limit waiting for confirmation.
    JumpPending,
    /// Never accepted, or older than `stale_after` (a jump held unconfirmed does not refresh it).
    Stale,
}

/// The price index of an underlying.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct IndexView {
    pub underlying: String,
    pub params: IndexParamsView,
    pub status: IndexStatusView,
    pub value: Option<IndexValueView>,
    /// A move beyond the jump limit, waiting for confirmation.
    pub pending_jump: Option<IndexValueView>,
    pub last_attempt: Option<IndexAttempt>,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct PriceParamsView {
    pub xrc_canister: Principal,
    pub xrc_index_interval_ns: u64,
    pub stale_multiplier: DecimalValue,
}

/// How the book of an underlying's series may move their marks.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct MarkParamsView {
    /// How far from the model forward the book may take the mark of a `Linear` series.
    pub mark_band: DecimalValue,
    /// How far from the model volatility an implied volatility may lie and still be used.
    pub iv_band: DecimalValue,
    /// Size, in USD at the model forward, a side of the book must hold for its quote to count.
    pub impact_notional_usd: DecimalValue,
    /// Time constant of the average of the observed basis.
    pub basis_time_constant_ns: u64,
}

/// The mark parameters in force for an underlying: its own, or the defaults.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct UnderlyingMarkParamsView {
    pub underlying: String,
    pub params: MarkParamsView,
}

/// Everything marks are configured with.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct MarkSettingsView {
    pub rates: Vec<MoneyMarketRate>,
    pub underlyings: Vec<UnderlyingMarkParamsView>,
}

/// Where a mark comes from.
#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkSourceView {
    /// The carry-adjusted forward, or Black-76 on it with the model volatility.
    Model,
    /// The mid of the book of a liquid `Linear` series, within `mark_band` of the model.
    Book,
    /// Black-76 with the volatility implied by both quotes of the book, within `iv_band` of the
    /// model's.
    BookImplied,
}

/// What a mark carries beyond its price, by payoff.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum MarkDetailView {
    Linear {
        /// The mark liquidation reads: `forward x (1 + basis_average)`.
        liquidation_mark: DecimalValue,
        /// The exponential average of the basis the book was observed at, as a fraction of the
        /// forward.
        basis_average: SignedDecimalValue,
    },
    Option {
        /// The volatility the price uses, daily, per unit of volatility time.
        volatility: DecimalValue,
        /// Volatility time to expiry, in days.
        volatility_time: DecimalValue,
        /// The value today of one USD paid at expiry.
        discount: DecimalValue,
    },
}

/// The mark of a series: its price for margin, profit and loss, and liquidation. Published, not
/// yet consumed.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct MarkView {
    /// When the mark was computed.
    pub time_ns: u64,
    /// The index value the mark is built on, in USD per unit of the underlying.
    pub index: DecimalValue,
    /// The index is stale: the mark stands on its last value.
    pub index_stale: bool,
    /// The carry-adjusted model forward.
    pub forward: DecimalValue,
    /// The mark, in USD per unit of the underlying.
    pub mark: DecimalValue,
    pub source: MarkSourceView,
    /// The price at which the bids hold the impact notional, if they do.
    pub impact_bid: Option<DecimalValue>,
    /// The price at which the asks hold the impact notional, if they do.
    pub impact_ask: Option<DecimalValue>,
    pub detail: MarkDetailView,
}

/// A mark, or the reason there is none.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum MarkResult {
    Ok(Box<MarkView>),
    Err(MarkError),
}

/// The answer of `get_marks` for one series.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct SeriesMarkView {
    pub series_id: SeriesId,
    pub mark: MarkResult,
}

/// A historical extreme of an underlying (`docs/risk/margin-model.md`, section 8.2).
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct StressScenarioView {
    pub id: u64,
    pub label: String,
    /// The day of the move, in days since the Unix epoch, UTC.
    pub date: u32,
    /// The size of the move as a fraction of the price, applied down and up.
    pub price_move: DecimalValue,
    /// The relative rise of volatility that came with the move.
    pub volatility_shock: DecimalValue,
}

/// A stretch of the price history that always belongs to the historical-simulation window
/// (section 8.1), in days since the Unix epoch, both ends included.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct StressedPeriodView {
    pub id: u64,
    pub label: String,
    pub from_date: u32,
    pub to_date: u32,
}

/// A stressed period and how much of it the active price history holds.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct StressedPeriodCoverageView {
    pub period: StressedPeriodView,
    /// Daily points of the active price history dated within the period.
    pub history_points: u32,
}

/// The stress library of one underlying.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct UnderlyingStressLibraryView {
    pub underlying: String,
    /// In the order they were added, which is the order of the cases of a stressed loss.
    pub scenarios: Vec<StressScenarioView>,
    /// Oldest first.
    pub periods: Vec<StressedPeriodCoverageView>,
}

/// Which way a case of a stress scenario moves the price.
#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum StressDirectionView {
    Down,
    Up,
}

/// What a case of a stress scenario does to volatility.
#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum StressVolatilityView {
    Unchanged,
    Up,
}

/// The profit or loss of the positions on one underlying under one case of a stress scenario.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct StressCaseView {
    pub scenario_id: u64,
    pub direction: StressDirectionView,
    pub volatility: StressVolatilityView,
    /// In USD, negative for a loss.
    pub pnl_usd: SignedDecimalValue,
}

/// The positions on one underlying under every case of its stress scenarios.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct UnderlyingStressLossView {
    /// What the worst case loses, in USD; zero when every case gains.
    pub loss_usd: DecimalValue,
    /// Four cases per scenario, scenarios in the order of the library: down then up, each with
    /// volatility unchanged then up. Empty when every position has expired.
    pub cases: Vec<StressCaseView>,
    /// Series with a position that have expired: they settle against the fixing and add nothing
    /// to any case.
    pub expired: Vec<SeriesId>,
}

/// A stressed loss, or the reason there is none.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum UnderlyingStressResult {
    Ok(UnderlyingStressLossView),
    Err(StressError),
}

/// The answer of `get_stress_losses` for one underlying.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct UnderlyingStressView {
    pub underlying: String,
    pub stress: UnderlyingStressResult,
}

/// The stressed loss of the caller's positions in one balance domain.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct PortfolioStressView {
    pub time_ns: u64,
    /// One entry per underlying with a `Linear`, `Call` or `Put` position.
    pub underlyings: Vec<UnderlyingStressView>,
    /// The sum of the losses of the underlyings, in USD: positions on different underlyings
    /// never offset. Absent when an underlying has no answer; when every underlying answers and
    /// the sum does not fit, the query fails with `ArithmeticError` instead.
    pub loss_usd: Option<DecimalValue>,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum StressLossesResult {
    Ok(PortfolioStressView),
    Err(StressError),
}
impl_from_result!(StressLossesResult, PortfolioStressView, StressError);

/// The parameters of the default fund, as fractions.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct DefaultFundParamsView {
    /// Share of every fee paid to the fund while it is at or above its target.
    pub fee_share: DecimalValue,
    /// Share while it is below its target, or while the target has no answer.
    pub fee_share_below_target: DecimalValue,
    /// Size of the protocol tranche, as a fraction of the target.
    pub protocol_tranche_ratio: DecimalValue,
}

/// The default fund of one balance domain, in USD base units.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct DefaultFundView {
    pub domain: BalanceDomain,
    /// The account that holds the fund: the clearing canister itself.
    pub account: Principal,
    /// What the fund can pay: the equity of its account above what its positions reserve.
    pub balance_usd: u128,
    /// What the fund carries of losses nobody else could pay; fee income repays it first.
    pub deficit_usd: u128,
    /// The protocol tranche, consumed before the fund.
    pub protocol_tranche_usd: u128,
    /// The Cover 2 target of the fund plus the tranche. `None` while it has no answer: the fund
    /// then counts as below target.
    pub target_usd: Option<u128>,
    pub params: DefaultFundParamsView,
}
risk_result!(DefaultFundResult, DefaultFundView);

/// What one account paid of a shared loss. The account is named only to itself and to a
/// controller.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct LossShareView {
    pub account: Option<Principal>,
    pub usd: u128,
}

/// One pass of an account through the default waterfall, in USD base units. The steps add up:
/// `shortfall_usd = tranche_usd + fund_usd + sum(shared) + deficit_usd`.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct WaterfallRecordView {
    pub id: u64,
    pub time_ns: u64,
    /// The account that was covered, named only to itself and to a controller.
    pub account: Option<Principal>,
    pub domain: BalanceDomain,
    pub cause: WaterfallCause,
    /// The account's collateral, at its value after the haircut, taken by the fund's account.
    pub collateral_usd: u128,
    /// What was left to cover once the collateral was counted.
    pub shortfall_usd: u128,
    /// Paid by the protocol tranche.
    pub tranche_usd: u128,
    /// Paid by the default fund out of what it held.
    pub fund_usd: u128,
    /// Paid by the accounts that were profitable on the day.
    pub shared: Vec<LossShareView>,
    /// Carried by the default fund as a deficit.
    pub deficit_usd: u128,
}

/// Outcome of a contribution to the default fund.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum ContributeToDefaultFundResult {
    Ok,
    Err(ContributionError),
}
impl_from_result!(ContributeToDefaultFundResult, (), ContributionError);

/// The parameters of re-margining and liquidation; the ratios as fractions.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct LiquidationParamsView {
    pub mm_ratio: DecimalValue,
    pub heartbeat_interval_ns: u64,
    pub liquidation_fee: DecimalValue,
    pub liquidation_slippage: DecimalValue,
    pub liquidation_discount: DecimalValue,
    pub liquidation_step: DecimalValue,
    pub adl_price_adjustment: DecimalValue,
}

/// The Cover 2 requirement of one balance domain as the pass in progress and the last complete
/// one see it, in USD base units.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct DomainRequirementView {
    pub domain: BalanceDomain,
    /// The sum of the two largest uncovered losses of the last complete pass.
    pub requirement_usd: u128,
    /// Accounts in liquidation in the domain.
    pub accounts_in_liquidation: u32,
}

/// The liquidation engine: its parameters, what the last beat did and where each balance
/// domain stands. No account is named.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct LiquidationStatusView {
    pub params: LiquidationParamsView,
    /// What the last beat did; `None` before the first one.
    pub last_beat: Option<BeatReport>,
    /// Beats that came due while the one before was still running, and were skipped.
    pub skipped_beats: u64,
    /// Whether a pass over the accounts is under way.
    pub pass_in_progress: bool,
    pub domains: Vec<DomainRequirementView>,
}
risk_result!(LiquidationStatusResult, LiquidationStatusView);

/// The margin of the caller's account in one balance domain, on the current margin, in USD
/// base units.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct AccountMarginView {
    pub domain: BalanceDomain,
    /// Cash plus collateral after haircut.
    pub equity_usd: i128,
    /// Initial margin: what the account's positions and resting orders reserve.
    pub initial_margin_usd: u128,
    /// Maintenance margin: the equity below which the account is liquidated.
    pub maintenance_margin_usd: u128,
    /// Whether the account is in liquidation in the domain.
    pub in_liquidation: bool,
}
risk_result!(AccountMarginResult, AccountMarginView);
