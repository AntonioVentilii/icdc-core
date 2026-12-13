extern crate candid;

use core::cell::RefCell;
use std::collections::BTreeMap;

use candid::Principal;
use ic_cdk::export_candid;
use ic_cdk_macros::{init, post_upgrade, pre_upgrade};
use shared::types::{BalanceDomain, CollateralAssetInfo, DomainPolicy, Series, SeriesId};

use crate::{
    api::{
        account::{
            params::{
                AggregateLeanParams, AggregateTotalEquityParams, GetAccountStateParams,
                GetPositionParams,
            },
            results::{AggregateLean, GetAccountStateResult, PrincipalEquity},
        },
        admin::{
            params::{
                AdminCancelLimitOrdersParams, CancelFundWithdrawalParams, ReassignAccountParams,
                RefreshIcrcAssetMetadataParams, RegisterIcrcAssetParams, UpdateAssetMetricsParams,
                UpdateAssetPriceParams, UpdateCollateralAllowedDomainsParams,
                UpdateCollateralAssetParams, UpdateDomainPolicyParams, WithdrawFundParams,
            },
            results::{
                AdminCancelLimitOrdersResult, CancelFundWithdrawalResult, GetFundsResult,
                ReassignAccountResult, RefreshIcrcAssetMetadataResult, RegisterIcrcAssetResult,
                StalledWithdrawals, UpdateAssetPriceResult, UpdateCollateralAllowedDomainsResult,
                WithdrawFundResult,
            },
        },
        collateral::{
            params::{DepositCollateralParams, WithdrawCollateralParams},
            results::{DepositCollateralResult, WithdrawCollateralResult},
        },
        leaderboard::{
            params::{AggregateSettlementAccuracyParams, ListLeaderboardParams},
            results::{LeaderboardPage, SettlementAccuracyEntry},
        },
        migration::{params::MigrateDomainParams, results::MigrateDomainResult},
        risk::{
            params::{
                AddCalendarEventsParams, AddStressScenarioParams, AddStressedPeriodParams,
                AppendHistoryChunkParams, BalanceDomainParams, BeginHistoryUploadParams,
                ContributeToDefaultFundParams, GetHistoryUploadPointsParams, GetMarksParams,
                GetPriceHistoryParams, GetStressLossesParams, HistoryUploadParams,
                ListRiskAuditParams, ListWaterfallRecordsParams, MoneyMarketRate,
                PendingActionParams, ProposeHistoryRemovalParams, RemoveCalendarEventParams,
                RiskAdminParams, SealHistoryUploadParams, SetDefaultFundParamsParams,
                SetGlobalRiskMultiplierParams, SetIndexParamsParams, SetLiquidationParamsParams,
                SetMarkParamsParams, SetRiskMultiplierParams, SetStaleMultiplierParams,
                SetTimelockDurationParams, SetUnderlyingRiskParamsParams, SetXrcCanisterParams,
                SetXrcIndexIntervalParams, StressEntryParams, UnderlyingParams,
            },
            results::{
                AccountMarginResult, CalendarEventsResult, ContributeToDefaultFundResult,
                DefaultFundResult, HistoryUploadView, IndexResult, IndicesResult,
                LiquidationStatusResult, MarkSettingsResult, MarksResult, PendingActionsResult,
                PriceHistoryResult, PriceParamsResult, RiskAuditEntryView, RiskChangeResult,
                RiskCountResult, RiskGovernanceResult, RiskIdResult, RiskIdsResult, RiskUnitResult,
                StressLibraryResult, StressLossesResult, UnderlyingRiskParamsResult,
                VolatilityResult, WaterfallRecordView,
            },
        },
        settlement::{
            params::{
                BackfillSettlementEventsParams, ListSeriesSettlementStatusesParams,
                ListSettledSeriesParams, SettleSeriesParams,
            },
            results::{
                BackfillSettlementEventsResult, SeriesSettlementStatus, SettleSeriesResult,
                SettledSeriesPage,
            },
        },
        trade::{
            errors::TradeError,
            params::{
                CancelLimitOrderParams, GetSeriesPriceHistoryParams, ListOrdersParams,
                ListSeriesTradeHistoryParams, ListSeriesTradedVolumesParams,
                StartPositionTransferParams, SubmitLimitOrderParams, SubmitMarketOrderParams,
                SubmitMatchedTradeParams,
            },
            results::{
                AcceptPositionTransferResult, PositionTransferResult, PositionTransferView,
                SeriesPriceHistory, SeriesTradeHistoryPage, SeriesTradedVolume,
                SubmitMatchedTradeResult,
            },
        },
    },
    memory::CONFIG,
    types::{
        event::Event,
        http::{HttpRequest, HttpResponse},
        margin::Position,
        novation::PositionTransferOffer,
        plans::{SettlementPlan, SettlementStatusView},
        state::Config,
        stats::Stats,
        trade::{LimitOrder, TransferId},
    },
};

pub mod account;
pub mod api;
pub mod assets;
pub mod guards;
pub mod memory;
pub mod migrations;
pub mod payoffs;
pub mod risk;
pub mod trade;
pub mod traits;
pub mod types;
pub mod utils;

#[init]
fn init(config: Config) {
    CONFIG.with(|c: &RefCell<Config>| {
        *c.borrow_mut() = config;
    });
    api::settlement::api::start_settlement_heartbeat();
    risk::xrc::start_index_timer();
    risk::heartbeat::start_heartbeat();
    api::admin::api::start_withdrawal_heartbeat();
    api::trade::transfers::start_transfer_heartbeat();
}

#[pre_upgrade]
fn pre_upgrade() {
    memory::save_state();
}

#[post_upgrade]
fn post_upgrade() {
    memory::restore_state();
    // IC timers do not survive an upgrade, so any settlement that was still in
    // flight would otherwise stall until a manual `resume_settlement`. Re-drive
    // them here so they catch up on their own.
    api::settlement::api::resume_pending_settlements();
    // Interval timers also do not survive an upgrade, so re-arm the heartbeat
    // that recovers any settlement whose self-resumption chain later breaks.
    api::settlement::api::start_settlement_heartbeat();
    risk::xrc::start_index_timer();
    risk::heartbeat::start_heartbeat();
    // The same holds for withdrawals whose transfer was in flight: resend them
    // now, and keep sweeping for the ones that fail again.
    api::admin::api::resume_due_withdrawals();
    api::admin::api::start_withdrawal_heartbeat();
    // And for position transfers that were waiting for the other clearing's answer: ask
    // again now, and keep asking.
    api::trade::transfers::resume_pending_transfers();
    api::trade::transfers::start_transfer_heartbeat();
}

export_candid!();
