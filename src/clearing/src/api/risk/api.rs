//! Risk endpoints: roles, bounded parameters, the timelock, price history and volatility (phase 1
//! of `docs/risk/margin-model.md`), price indices (phase 2), marks (phase 3) and the stress library
//! (phase 4). Every query is public, except the stressed loss of an account, which only its owner
//! reads; every update is authorized by its guard and audited.

use std::collections::BTreeMap;

use ic_cdk::api::{is_controller, msg_caller};
use ic_cdk_macros::{query, update};
use shared::types::{AssetId, BalanceDomain, DecimalValue, Series, SeriesId};

use super::{
    default_fund::default_fund_params_view,
    errors::{MarkError, RiskError, StressError},
    liquidation::liquidation_params_view,
    params::{
        AddCalendarEventsParams, AddStressScenarioParams, AddStressedPeriodParams,
        AppendHistoryChunkParams, BeginHistoryUploadParams, GetHistoryUploadPointsParams,
        GetMarksParams, GetPriceHistoryParams, GetStressLossesParams, HistoryUploadParams,
        ListRiskAuditParams, MoneyMarketRate, PendingActionParams, ProposeHistoryRemovalParams,
        RemoveCalendarEventParams, RiskAdminParams, SealHistoryUploadParams,
        SetGlobalRiskMultiplierParams, SetIndexParamsParams, SetMarkParamsParams,
        SetRiskMultiplierParams, SetStaleMultiplierParams, SetTimelockDurationParams,
        SetUnderlyingRiskParamsParams, SetXrcCanisterParams, SetXrcIndexIntervalParams,
        SignedDecimalValue, StressEntryParams, UnderlyingParams,
    },
    results::{
        CalendarEventView, CalendarEventsResult, HistoryUploadStatusView, HistoryUploadView,
        IndexParamsView, IndexResult, IndexStatusView, IndexValueView, IndexView, IndicesResult,
        MarkDetailView, MarkParamsView, MarkResult, MarkSettingsResult, MarkSettingsView,
        MarkSourceView, MarkView, MarksResult, PendingActionKindView, PendingActionView,
        PendingActionsResult, PortfolioStressView, PriceHistoryResult, PriceParamsResult,
        PriceParamsView, PricePointView, RiskAuditEntryView, RiskChangeResult, RiskChangeView,
        RiskCountResult, RiskGovernanceResult, RiskGovernanceView, RiskIdResult, RiskIdsResult,
        RiskUnitResult, SeriesMarkView, StressCaseView, StressDirectionView, StressLibraryResult,
        StressLossesResult, StressScenarioView, StressVolatilityView, StressedPeriodCoverageView,
        StressedPeriodView, UnderlyingMarkParamsView, UnderlyingRiskParamsResult,
        UnderlyingRiskParamsView, UnderlyingStressLibraryView, UnderlyingStressLossView,
        UnderlyingStressResult, UnderlyingStressView, VolatilityResult, VolatilityView,
    },
};
use crate::{
    guards::{
        caller_is_controller, caller_is_not_anonymous, caller_is_risk_admin,
        caller_is_risk_admin_or_controller,
    },
    memory::{LIMIT_ORDERS, POSITIONS, RISK_STATE, SERIES},
    risk::{
        fixed::{Fixed, DECIMALS},
        heartbeat::follow_heartbeat_interval,
        history::{PricePoint, UploadStatus},
        index::{IndexParams, IndexStatus, IndexValue, UnderlyingIndex},
        marks::{Mark, MarkDetail, MarkParams, MarkSource, Marker},
        params::canonical_underlying,
        state::{MultiplierCaller, NewEvent, RiskChangeOutcome, RiskState, UnderlyingParamsInput},
        stress::{
            CasePnl, Direction, NewStressScenario, NewStressedPeriod, PortfolioStress,
            StressScenario, StressedPeriod, Stresser, UnderlyingStress, VolatilityState,
        },
        timelock::TimelockedAction,
    },
    types::{
        margin::PositionsMap,
        trade::{LimitOrder, OrderId},
        user::User,
    },
    utils::system::now_ns,
};

const DEFAULT_HISTORY_LIMIT: u32 = 1_000;
const MAX_MARKS_PER_QUERY: usize = 100;
const MAX_HISTORY_LIMIT: u32 = 5_000;
const DEFAULT_AUDIT_LIMIT: u32 = 100;
const MAX_AUDIT_LIMIT: u32 = 1_000;

pub(super) fn fixed(parameter: &str, value: &DecimalValue) -> Result<Fixed, RiskError> {
    Fixed::from_decimal(value).map_err(|e| RiskError::InvalidParameter {
        parameter: parameter.to_owned(),
        reason: e.to_string(),
    })
}

fn underlying_input(
    lambda: &DecimalValue,
    weekend_weight: &DecimalValue,
    floor_ratio: &DecimalValue,
    mpor_days: u32,
    oracle_asset_id: Option<AssetId>,
) -> Result<UnderlyingParamsInput, RiskError> {
    Ok(UnderlyingParamsInput {
        lambda: fixed("lambda", lambda)?,
        weekend_weight: fixed("weekend_weight", weekend_weight)?,
        floor_ratio: fixed("floor_ratio", floor_ratio)?,
        mpor_days,
        oracle_asset_id,
    })
}

/// Risk figures are never negative. A negative value would mean a bug, so it is reported as an
/// error rather than shown as a plausible number.
pub(super) fn decimal(value: Fixed) -> Result<DecimalValue, RiskError> {
    value
        .to_decimal()
        .map_err(|e| RiskError::ArithmeticError(format!("{value}: {e}")))
}

fn signed(value: Fixed) -> SignedDecimalValue {
    SignedDecimalValue {
        value: value.raw(),
        decimals: DECIMALS,
    }
}

fn points_view(points: &[PricePoint], limit: usize) -> Result<Vec<PricePointView>, RiskError> {
    points
        .iter()
        .take(limit)
        .map(|p| {
            Ok(PricePointView {
                date: p.date,
                price: decimal(p.price)?,
            })
        })
        .collect()
}

fn page_limit(limit: Option<u32>) -> usize {
    limit
        .unwrap_or(DEFAULT_HISTORY_LIMIT)
        .min(MAX_HISTORY_LIMIT) as usize
}

pub(super) fn change_view(outcome: RiskChangeOutcome) -> RiskChangeView {
    match outcome {
        RiskChangeOutcome::Applied => RiskChangeView::Applied,
        RiskChangeOutcome::Pending {
            action_id,
            executable_at_ns,
        } => RiskChangeView::Pending {
            action_id,
            executable_at_ns,
        },
    }
}

/// The role of a caller that passed `caller_is_risk_admin_or_controller`.
fn multiplier_caller() -> MultiplierCaller {
    if caller_is_risk_admin().is_ok() {
        MultiplierCaller::RiskAdmin
    } else {
        MultiplierCaller::Controller
    }
}

// ----- Roles -----

/// Proposes granting the risk administrator role. Takes effect after the timelock. A canister
/// controller cannot be made a risk administrator.
#[update(guard = "caller_is_controller")]
#[must_use]
pub fn add_risk_admin(params: RiskAdminParams) -> RiskIdResult {
    let RiskAdminParams { principal } = params;
    let target_is_controller = is_controller(&principal);
    RISK_STATE
        .with(|s| {
            s.borrow_mut().propose_risk_admin(
                principal,
                target_is_controller,
                msg_caller(),
                now_ns(),
            )
        })
        .into()
}

/// Removes a risk administrator immediately.
#[update(guard = "caller_is_controller")]
#[must_use]
pub fn remove_risk_admin(params: RiskAdminParams) -> RiskUnitResult {
    let RiskAdminParams { principal } = params;
    RISK_STATE
        .with(|s| {
            s.borrow_mut()
                .remove_risk_admin(principal, msg_caller(), now_ns())
        })
        .into()
}

// ----- Parameters -----

/// Sets the parameters of an underlying other than its multiplier, within hard bounds. Creates the
/// underlying with `k = 1` if it does not exist.
#[update(guard = "caller_is_risk_admin")]
#[must_use]
pub fn set_underlying_risk_params(params: SetUnderlyingRiskParamsParams) -> RiskUnitResult {
    let SetUnderlyingRiskParamsParams {
        underlying,
        lambda,
        weekend_weight,
        floor_ratio,
        mpor_days,
        oracle_asset_id,
    } = params;
    underlying_input(
        &lambda,
        &weekend_weight,
        &floor_ratio,
        mpor_days,
        oracle_asset_id,
    )
    .and_then(|input| {
        RISK_STATE.with(|s| {
            s.borrow_mut()
                .set_underlying_params(&underlying, input, msg_caller(), now_ns())
        })
    })
    .into()
}

/// Raises an underlying's multiplier immediately, or proposes lowering it through the timelock. A
/// raise withdraws any pending lowering of the same multiplier. Controllers may raise (an emergency
/// brake) but only risk administrators may propose lowering.
#[update(guard = "caller_is_risk_admin_or_controller")]
#[must_use]
pub fn set_risk_multiplier(params: SetRiskMultiplierParams) -> RiskChangeResult {
    let SetRiskMultiplierParams { underlying, k } = params;
    let role = multiplier_caller();
    fixed("k", &k)
        .and_then(|k| {
            RISK_STATE.with(|s| {
                s.borrow_mut()
                    .set_k(&underlying, k, role, msg_caller(), now_ns())
            })
        })
        .map(change_view)
        .into()
}

/// Raises the global multiplier immediately, or proposes lowering it through the timelock. Same
/// roles as `set_risk_multiplier`.
#[update(guard = "caller_is_risk_admin_or_controller")]
#[must_use]
pub fn set_global_risk_multiplier(params: SetGlobalRiskMultiplierParams) -> RiskChangeResult {
    let SetGlobalRiskMultiplierParams { k } = params;
    let role = multiplier_caller();
    fixed("global_k", &k)
        .and_then(|k| {
            RISK_STATE.with(|s| s.borrow_mut().set_global_k(k, role, msg_caller(), now_ns()))
        })
        .map(change_view)
        .into()
}

/// Lengthens the timelock immediately up to twice its current value, or proposes any other change
/// (shortening, or lengthening beyond twice) through the timelock itself. Bounded to 24 hours to 7
/// days.
#[update(guard = "caller_is_risk_admin")]
#[must_use]
pub fn set_timelock_duration(params: SetTimelockDurationParams) -> RiskChangeResult {
    let SetTimelockDurationParams { duration_ns } = params;
    RISK_STATE
        .with(|s| {
            s.borrow_mut()
                .set_timelock_duration(duration_ns, msg_caller(), now_ns())
        })
        .map(change_view)
        .into()
}

// ----- Calendar -----

/// Adds scheduled events to an underlying's calendar. Returns their ids.
#[update(guard = "caller_is_risk_admin")]
#[must_use]
pub fn add_calendar_events(params: AddCalendarEventsParams) -> RiskIdsResult {
    let AddCalendarEventsParams { underlying, events } = params;
    let events: Result<Vec<NewEvent>, RiskError> = events
        .into_iter()
        .map(|e| {
            Ok(NewEvent {
                time_ns: e.time_ns,
                weight: fixed("weight", &e.weight)?,
                label: e.label,
            })
        })
        .collect();
    events
        .and_then(|events| {
            RISK_STATE.with(|s| {
                s.borrow_mut()
                    .add_calendar_events(&underlying, events, msg_caller(), now_ns())
            })
        })
        .into()
}

/// Removes one event from an underlying's calendar.
#[update(guard = "caller_is_risk_admin")]
#[must_use]
pub fn remove_calendar_event(params: RemoveCalendarEventParams) -> RiskUnitResult {
    let RemoveCalendarEventParams {
        underlying,
        event_id,
    } = params;
    RISK_STATE
        .with(|s| {
            s.borrow_mut()
                .remove_calendar_event(&underlying, event_id, msg_caller(), now_ns())
        })
        .into()
}

// ----- History backfill -----

/// Opens a history upload for an underlying, recording where the data comes from. Returns the
/// upload id.
#[update(guard = "caller_is_risk_admin")]
#[must_use]
pub fn begin_history_upload(params: BeginHistoryUploadParams) -> RiskIdResult {
    let BeginHistoryUploadParams {
        underlying,
        source,
        series_id,
    } = params;
    RISK_STATE
        .with(|s| {
            s.borrow_mut()
                .begin_upload(&underlying, source, series_id, msg_caller(), now_ns())
        })
        .into()
}

/// Appends a chunk of daily points to an open upload. Returns the upload's total point count.
#[update(guard = "caller_is_risk_admin")]
#[must_use]
pub fn append_history_chunk(params: AppendHistoryChunkParams) -> RiskCountResult {
    let AppendHistoryChunkParams { upload_id, points } = params;
    let points: Result<Vec<PricePoint>, RiskError> = points
        .iter()
        .map(|p| {
            Ok(PricePoint {
                date: p.date,
                price: fixed("price", &p.price)?,
            })
        })
        .collect();
    points
        .and_then(|points| {
            RISK_STATE.with(|s| {
                s.borrow_mut()
                    .append_chunk(upload_id, &points, msg_caller(), now_ns())
            })
        })
        .into()
}

/// Verifies the declared SHA-256 of an upload and proposes its activation through the timelock.
/// Returns the pending action id.
#[update(guard = "caller_is_risk_admin")]
#[must_use]
pub fn seal_history_upload(params: SealHistoryUploadParams) -> RiskIdResult {
    let SealHistoryUploadParams {
        upload_id,
        sha256_hex,
    } = params;
    RISK_STATE
        .with(|s| {
            s.borrow_mut()
                .seal_upload(upload_id, &sha256_hex, msg_caller(), now_ns())
        })
        .into()
}

/// Abandons an open or sealed upload (and its pending activation), freeing its slot.
#[update(guard = "caller_is_risk_admin_or_controller")]
#[must_use]
pub fn abandon_history_upload(params: HistoryUploadParams) -> RiskUnitResult {
    let HistoryUploadParams { upload_id } = params;
    RISK_STATE
        .with(|s| {
            s.borrow_mut()
                .abandon_upload(upload_id, msg_caller(), now_ns())
        })
        .into()
}

/// Proposes removing the active history points of an underlying in `from_date..=to_date`, for
/// example a bad print. Executes after the timelock, only if the range still holds the same points.
/// Returns the pending action id.
#[update(guard = "caller_is_risk_admin")]
#[must_use]
pub fn propose_history_removal(params: ProposeHistoryRemovalParams) -> RiskIdResult {
    let ProposeHistoryRemovalParams {
        underlying,
        from_date,
        to_date,
    } = params;
    RISK_STATE
        .with(|s| {
            s.borrow_mut().propose_history_removal(
                &underlying,
                from_date,
                to_date,
                msg_caller(),
                now_ns(),
            )
        })
        .into()
}

// ----- Timelock -----

/// Cancels a pending action. Cancelling an upload activation also cancels the upload.
#[update(guard = "caller_is_risk_admin_or_controller")]
#[must_use]
pub fn cancel_pending_action(params: PendingActionParams) -> RiskUnitResult {
    let PendingActionParams { action_id } = params;
    RISK_STATE
        .with(|s| {
            s.borrow_mut()
                .cancel_action(action_id, msg_caller(), now_ns())
        })
        .into()
}

/// Executes a pending action once its timelock has expired. Restricted to risk administrators and
/// controllers, so execution happens when the people who can still cancel are watching. The action
/// is re-validated against the current state.
#[update(guard = "caller_is_risk_admin_or_controller")]
#[must_use]
pub fn execute_pending_action(params: PendingActionParams) -> RiskUnitResult {
    let PendingActionParams { action_id } = params;
    let interval_before_ns =
        RISK_STATE.with(|s| s.borrow().liquidation_params().heartbeat_interval_ns);
    let executed = RISK_STATE.with(|s| {
        s.borrow_mut()
            .execute_action(action_id, &is_controller, msg_caller(), now_ns())
    });
    // A change of the liquidation parameters can shorten the heartbeat.
    follow_heartbeat_interval(interval_before_ns);
    executed.into()
}

// ----- Queries -----

/// Risk administrators and global parameters.
#[query]
#[must_use]
pub fn get_risk_governance() -> RiskGovernanceResult {
    RISK_STATE
        .with(|s| {
            let s = s.borrow();
            Ok(RiskGovernanceView {
                risk_admins: s.risk_admins.iter().copied().collect(),
                global_k: decimal(s.global.global_k)?,
                timelock_duration_ns: s.global.timelock_duration_ns,
            })
        })
        .into()
}

/// Parameters of every configured underlying.
#[query]
#[must_use]
pub fn list_underlying_risk_params() -> UnderlyingRiskParamsResult {
    RISK_STATE
        .with(|s| {
            s.borrow()
                .underlyings
                .iter()
                .map(|(underlying, p)| {
                    Ok(UnderlyingRiskParamsView {
                        underlying: underlying.clone(),
                        lambda: decimal(p.lambda)?,
                        weekend_weight: decimal(p.weekend_weight)?,
                        floor_ratio: decimal(p.floor_ratio)?,
                        mpor_days: p.mpor_days,
                        k: decimal(p.k)?,
                        oracle_asset_id: p.oracle_asset_id.clone(),
                    })
                })
                .collect::<Result<Vec<_>, RiskError>>()
        })
        .into()
}

/// Calendar events of an underlying, in chronological order.
#[query]
#[must_use]
pub fn list_calendar_events(params: UnderlyingParams) -> CalendarEventsResult {
    let UnderlyingParams { underlying } = params;
    RISK_STATE
        .with(|s| {
            s.borrow()
                .calendar_events(&underlying)?
                .iter()
                .map(|e| {
                    Ok(CalendarEventView {
                        id: e.id,
                        time_ns: e.time_ns,
                        weight: decimal(e.weight)?,
                        label: e.label.clone(),
                    })
                })
                .collect::<Result<Vec<_>, RiskError>>()
        })
        .into()
}

fn pending_kind_view(action: &TimelockedAction) -> Result<PendingActionKindView, RiskError> {
    Ok(match action {
        TimelockedAction::LowerRiskMultiplier {
            underlying,
            from,
            to,
        } => PendingActionKindView::LowerRiskMultiplier {
            underlying: underlying.clone(),
            from: decimal(*from)?,
            to: decimal(*to)?,
        },
        TimelockedAction::LowerGlobalRiskMultiplier { from, to } => {
            PendingActionKindView::LowerGlobalRiskMultiplier {
                from: decimal(*from)?,
                to: decimal(*to)?,
            }
        }
        TimelockedAction::ChangeTimelockDuration { from_ns, to_ns } => {
            PendingActionKindView::ChangeTimelockDuration {
                from_ns: *from_ns,
                to_ns: *to_ns,
            }
        }
        TimelockedAction::ActivateHistoryUpload { upload_id } => {
            PendingActionKindView::ActivateHistoryUpload {
                upload_id: *upload_id,
            }
        }
        TimelockedAction::RemoveHistoryPoints {
            underlying,
            from_date,
            to_date,
            expected_sha256,
        } => PendingActionKindView::RemoveHistoryPoints {
            underlying: underlying.clone(),
            from_date: *from_date,
            to_date: *to_date,
            expected_sha256: expected_sha256.clone(),
        },
        TimelockedAction::AddRiskAdmin { principal } => PendingActionKindView::AddRiskAdmin {
            principal: *principal,
        },
        TimelockedAction::ChangeIndexParams {
            underlying,
            from,
            to,
        } => PendingActionKindView::ChangeIndexParams {
            underlying: underlying.clone(),
            from: index_params_view(from)?,
            to: index_params_view(to)?,
        },
        TimelockedAction::ChangeXrcIndexInterval { from_ns, to_ns } => {
            PendingActionKindView::ChangeXrcIndexInterval {
                from_ns: *from_ns,
                to_ns: *to_ns,
            }
        }
        TimelockedAction::ChangeMoneyMarketRate { currency, from, to } => {
            PendingActionKindView::ChangeMoneyMarketRate {
                currency: currency.clone(),
                from: signed(*from),
                to: signed(*to),
            }
        }
        TimelockedAction::ChangeMarkParams {
            underlying,
            from,
            to,
        } => PendingActionKindView::ChangeMarkParams {
            underlying: underlying.clone(),
            from: mark_params_view(from)?,
            to: mark_params_view(to)?,
        },
        TimelockedAction::RemoveStressScenario {
            underlying,
            scenario,
        } => PendingActionKindView::RemoveStressScenario {
            underlying: underlying.clone(),
            scenario: stress_scenario_view(scenario)?,
        },
        TimelockedAction::RemoveStressedPeriod { underlying, period } => {
            PendingActionKindView::RemoveStressedPeriod {
                underlying: underlying.clone(),
                period: stressed_period_view(period),
            }
        }
        TimelockedAction::ChangeDefaultFundParams { from, to } => {
            PendingActionKindView::ChangeDefaultFundParams {
                from: default_fund_params_view(from)?,
                to: default_fund_params_view(to)?,
            }
        }
        TimelockedAction::ChangeLiquidationParams { from, to } => {
            PendingActionKindView::ChangeLiquidationParams {
                from: liquidation_params_view(from)?,
                to: liquidation_params_view(to)?,
            }
        }
    })
}

/// Every action waiting behind the timelock.
#[query]
#[must_use]
pub fn list_pending_actions() -> PendingActionsResult {
    RISK_STATE
        .with(|s| {
            s.borrow()
                .pending
                .values()
                .map(|p| {
                    Ok(PendingActionView {
                        id: p.id,
                        action: pending_kind_view(&p.action)?,
                        proposed_by: p.proposed_by,
                        proposed_at_ns: p.proposed_at_ns,
                        executable_at_ns: p.executable_at_ns,
                    })
                })
                .collect::<Result<Vec<_>, RiskError>>()
        })
        .into()
}

/// Metadata, provenance and hash of a history upload. Its points are paged by
/// `get_history_upload_points`.
#[query]
#[must_use]
pub fn get_history_upload(params: HistoryUploadParams) -> Option<HistoryUploadView> {
    let HistoryUploadParams { upload_id } = params;
    RISK_STATE.with(|s| {
        s.borrow()
            .uploads
            .get(&upload_id)
            .map(|u| HistoryUploadView {
                id: u.id,
                underlying: u.underlying.clone(),
                source: u.source.clone(),
                series_id: u.series_id.clone(),
                point_count: u.point_count,
                first_date: u.first_date,
                last_date: u.last_date,
                sha256: u.sha256.clone(),
                status: match u.status {
                    UploadStatus::Open => HistoryUploadStatusView::Open,
                    UploadStatus::Sealed { action_id } => {
                        HistoryUploadStatusView::Sealed { action_id }
                    }
                    UploadStatus::Activated { activated_at_ns } => {
                        HistoryUploadStatusView::Activated { activated_at_ns }
                    }
                    UploadStatus::Cancelled => HistoryUploadStatusView::Cancelled,
                },
                created_by: u.created_by,
                created_at_ns: u.created_at_ns,
            })
    })
}

/// A page of the points of an upload that is still open or sealed, so anyone can check the data
/// against the public source during the timelock. Activated and cancelled uploads hold no points.
#[query]
#[must_use]
pub fn get_history_upload_points(params: GetHistoryUploadPointsParams) -> PriceHistoryResult {
    let GetHistoryUploadPointsParams {
        upload_id,
        from_date,
        limit,
    } = params;
    RISK_STATE
        .with(|s| {
            let s = s.borrow();
            let upload = s
                .uploads
                .get(&upload_id)
                .ok_or(RiskError::UploadNotFound(upload_id))?;
            let from = from_date.unwrap_or(0);
            let start = upload.points.partition_point(|p| p.date < from);
            points_view(&upload.points[start..], page_limit(limit))
        })
        .into()
}

/// A page of a configured underlying's active daily price history. An underlying that is not
/// configured is an error, so it cannot be mistaken for one with no history yet.
#[query]
#[must_use]
pub fn get_price_history(params: GetPriceHistoryParams) -> PriceHistoryResult {
    let GetPriceHistoryParams {
        underlying,
        from_date,
        limit,
    } = params;
    RISK_STATE
        .with(|s| {
            let s = s.borrow();
            let points = s.price_history(&underlying, from_date.unwrap_or(0))?;
            points_view(points, page_limit(limit))
        })
        .into()
}

/// Current volatility of an underlying: EWMA, and once 250 returns exist long-run and floored, with
/// the volatility time over its MPOR and its effective multiplier. Not yet an input to margin.
#[query]
#[must_use]
pub fn get_volatility(params: UnderlyingParams) -> VolatilityResult {
    let UnderlyingParams { underlying: raw } = params;
    RISK_STATE
        .with(|s| s.borrow().volatility(&raw, now_ns()))
        .and_then(|reading| {
            let estimate = reading.estimate;
            Ok(VolatilityView {
                underlying: canonical_underlying(&raw)?,
                sigma_ewma: decimal(estimate.sigma_ewma)?,
                sigma_long_run: estimate.sigma_long_run.map(decimal).transpose()?,
                sigma_used: estimate.sigma_used.map(decimal).transpose()?,
                is_provisional: estimate.is_provisional,
                returns: u32::try_from(estimate.returns).unwrap_or(u32::MAX),
                last_date: reading.last_date,
                mpor_days: reading.mpor_days,
                mpor_volatility_time: decimal(reading.mpor_volatility_time)?,
                k_effective: decimal(reading.k_effective)?,
            })
        })
        .into()
}

/// A page of the public risk audit log, oldest first.
#[query]
#[must_use]
pub fn list_risk_audit(params: ListRiskAuditParams) -> Vec<RiskAuditEntryView> {
    let ListRiskAuditParams { from_seq, limit } = params;
    let limit = limit.unwrap_or(DEFAULT_AUDIT_LIMIT).min(MAX_AUDIT_LIMIT) as usize;
    let from = usize::try_from(from_seq.unwrap_or(0)).unwrap_or(usize::MAX);
    RISK_STATE.with(|s| {
        s.borrow()
            .audit
            .iter()
            .skip(from)
            .take(limit)
            .map(|e| RiskAuditEntryView {
                seq: e.seq,
                time_ns: e.time_ns,
                caller: e.caller,
                description: e.description.clone(),
            })
            .collect()
    })
}

// ----- Price indices -----

fn index_params_view(params: &IndexParams) -> Result<IndexParamsView, RiskError> {
    Ok(IndexParamsView {
        xrc_symbol: params.xrc_symbol.clone(),
        min_sources: params.min_sources,
        jump_limit: decimal(params.jump_limit)?,
        stale_after_ns: params.stale_after_ns,
    })
}

fn index_value_view(value: IndexValue) -> Result<IndexValueView, RiskError> {
    Ok(IndexValueView {
        price: decimal(value.price)?,
        observed_at_ns: value.observed_at_ns,
        sources: value.sources,
    })
}

fn index_view(
    underlying: &str,
    index: &UnderlyingIndex,
    now_ns: u64,
) -> Result<IndexView, RiskError> {
    Ok(IndexView {
        underlying: underlying.to_owned(),
        params: index_params_view(&index.params)?,
        status: match index.status(now_ns) {
            IndexStatus::Live => IndexStatusView::Live,
            IndexStatus::JumpPending => IndexStatusView::JumpPending,
            IndexStatus::Stale => IndexStatusView::Stale,
        },
        value: index.value.map(index_value_view).transpose()?,
        pending_jump: index.pending_jump.map(index_value_view).transpose()?,
        last_attempt: index.last_attempt.clone(),
    })
}

/// Configures the price index of an underlying, fed by the Exchange Rate Canister. The first
/// configuration and a change that only tightens it apply at once; a loosening, or a change of
/// symbol, waits behind the timelock.
#[update(guard = "caller_is_risk_admin")]
#[must_use]
pub fn set_index_params(params: SetIndexParamsParams) -> RiskChangeResult {
    let SetIndexParamsParams {
        underlying,
        xrc_symbol,
        min_sources,
        jump_limit,
        stale_after_ns,
    } = params;
    fixed("jump_limit", &jump_limit)
        .and_then(|jump_limit| {
            let params = IndexParams {
                xrc_symbol,
                min_sources,
                jump_limit,
                stale_after_ns,
            };
            RISK_STATE.with(|s| {
                s.borrow_mut()
                    .set_index_params(&underlying, params, msg_caller(), now_ns())
            })
        })
        .map(change_view)
        .into()
}

/// Shortens the time between index rounds at once, or proposes lengthening it through the
/// timelock. Bounded to 1 minute to 1 hour.
#[update(guard = "caller_is_risk_admin")]
#[must_use]
pub fn set_xrc_index_interval(params: SetXrcIndexIntervalParams) -> RiskChangeResult {
    let SetXrcIndexIntervalParams { interval_ns } = params;
    RISK_STATE
        .with(|s| {
            s.borrow_mut()
                .set_xrc_index_interval(interval_ns, msg_caller(), now_ns())
        })
        .map(change_view)
        .into()
}

/// Sets the IM multiplier applied while an index is stale, within the multiplier bounds. Not yet
/// an input to margin.
#[update(guard = "caller_is_risk_admin")]
#[must_use]
pub fn set_stale_multiplier(params: SetStaleMultiplierParams) -> RiskUnitResult {
    let SetStaleMultiplierParams { multiplier } = params;
    fixed("stale_multiplier", &multiplier)
        .and_then(|multiplier| {
            RISK_STATE.with(|s| {
                s.borrow_mut()
                    .set_stale_multiplier(multiplier, msg_caller(), now_ns())
            })
        })
        .into()
}

/// Points the indices at another Exchange Rate Canister, for a test or local deployment.
#[update(guard = "caller_is_controller")]
#[must_use]
pub fn set_xrc_canister(params: SetXrcCanisterParams) -> RiskUnitResult {
    let SetXrcCanisterParams { canister_id } = params;
    RISK_STATE
        .with(|s| {
            s.borrow_mut()
                .set_xrc_canister(canister_id, msg_caller(), now_ns())
        })
        .into()
}

/// The price index of an underlying: value, status, pending jump and last attempt.
#[query]
#[must_use]
pub fn get_index(params: UnderlyingParams) -> IndexResult {
    let UnderlyingParams { underlying: raw } = params;
    canonical_underlying(&raw)
        .and_then(|underlying| {
            RISK_STATE.with(|s| {
                let state = s.borrow();
                let prices = state.price_state();
                let index = prices
                    .indices
                    .get(&underlying)
                    .ok_or_else(|| RiskError::UnknownUnderlying(underlying.clone()))?;
                index_view(&underlying, index, now_ns()).map(Box::new)
            })
        })
        .into()
}

/// Every price index.
#[query]
#[must_use]
pub fn list_indices() -> IndicesResult {
    let now = now_ns();
    RISK_STATE
        .with(|s| {
            let state = s.borrow();
            let prices = state.price_state();
            prices
                .indices
                .iter()
                .map(|(underlying, index)| index_view(underlying, index, now))
                .collect::<Result<Vec<_>, RiskError>>()
        })
        .into()
}

/// The global parameters of the price indices.
#[query]
#[must_use]
pub fn get_price_params() -> PriceParamsResult {
    RISK_STATE
        .with(|s| {
            let state = s.borrow();
            let prices = state.price_state();
            Ok(PriceParamsView {
                xrc_canister: prices.xrc_canister,
                xrc_index_interval_ns: prices.xrc_index_interval_ns,
                stale_multiplier: decimal(prices.stale_multiplier)?,
            })
        })
        .into()
}

// ----- Marks -----

fn mark_params_view(params: &MarkParams) -> Result<MarkParamsView, RiskError> {
    Ok(MarkParamsView {
        mark_band: decimal(params.mark_band)?,
        iv_band: decimal(params.iv_band)?,
        impact_notional_usd: decimal(params.impact_notional)?,
        basis_time_constant_ns: params.basis_time_constant_ns,
    })
}

fn mark_view(mark: &Mark, now_ns: u64) -> Result<MarkView, RiskError> {
    Ok(MarkView {
        time_ns: now_ns,
        index: decimal(mark.index)?,
        index_stale: mark.index_stale,
        forward: decimal(mark.forward)?,
        mark: decimal(mark.mark)?,
        source: match mark.source {
            MarkSource::Model => MarkSourceView::Model,
            MarkSource::Book => MarkSourceView::Book,
            MarkSource::BookImplied => MarkSourceView::BookImplied,
        },
        impact_bid: mark.quotes.bid.map(decimal).transpose()?,
        impact_ask: mark.quotes.ask.map(decimal).transpose()?,
        detail: match mark.detail {
            MarkDetail::Linear {
                liquidation_mark,
                basis_average,
            } => MarkDetailView::Linear {
                liquidation_mark: decimal(liquidation_mark)?,
                basis_average: signed(basis_average),
            },
            MarkDetail::Option {
                volatility,
                volatility_time,
                discount,
            } => MarkDetailView::Option {
                volatility: decimal(volatility)?,
                volatility_time: decimal(volatility_time)?,
                discount: decimal(discount)?,
            },
        },
    })
}

/// The mark of each series of `series_ids`, in order, or the reason it has none. Fails as a
/// whole only when more than [`MAX_MARKS_PER_QUERY`] series are asked for.
fn get_marks_impl(
    state: &RiskState,
    series: &BTreeMap<SeriesId, Series>,
    orders: &BTreeMap<OrderId, LimitOrder>,
    series_ids: Vec<SeriesId>,
    now_ns: u64,
) -> Result<Vec<SeriesMarkView>, RiskError> {
    if series_ids.len() > MAX_MARKS_PER_QUERY {
        return Err(RiskError::LimitReached(format!(
            "at most {MAX_MARKS_PER_QUERY} series per call"
        )));
    }
    let mut marker = Marker::new(state, orders, now_ns);
    Ok(series_ids
        .into_iter()
        .map(|series_id| {
            let mark = series
                .get(&series_id)
                .ok_or(MarkError::UnknownSeries)
                .and_then(|series| marker.mark(series))
                .and_then(|mark| {
                    mark_view(&mark, now_ns)
                        .map_err(|e| MarkError::ArithmeticError(format!("{e:?}")))
                });
            SeriesMarkView {
                series_id,
                mark: match mark {
                    Ok(view) => MarkResult::Ok(Box::new(view)),
                    Err(error) => MarkResult::Err(error),
                },
            }
        })
        .collect())
}

/// Sets the annual simple money-market rate of a currency, which the forward of every series
/// quoted in or on it carries. The first rate of a currency applies at once; every later change
/// waits behind the timelock, whatever its sign. Bounded to -5% to 100%.
#[update(guard = "caller_is_risk_admin")]
#[must_use]
pub fn set_money_market_rate(params: MoneyMarketRate) -> RiskChangeResult {
    let MoneyMarketRate { currency, rate } = params;
    Fixed::from_scaled(rate.value, rate.decimals)
        .map_err(|e| RiskError::InvalidParameter {
            parameter: "rate".to_owned(),
            reason: e.to_string(),
        })
        .and_then(|rate| {
            RISK_STATE.with(|s| {
                s.borrow_mut()
                    .set_money_market_rate(&currency, rate, msg_caller(), now_ns())
            })
        })
        .map(change_view)
        .into()
}

/// Sets how the book of an underlying's series may move their marks. A change that only tightens
/// the parameters in force applies at once; any loosening waits behind the timelock.
#[update(guard = "caller_is_risk_admin")]
#[must_use]
pub fn set_mark_params(params: SetMarkParamsParams) -> RiskChangeResult {
    let SetMarkParamsParams {
        underlying,
        mark_band,
        iv_band,
        impact_notional_usd,
        basis_time_constant_ns,
    } = params;
    let parsed = || {
        Ok(MarkParams {
            mark_band: fixed("mark_band", &mark_band)?,
            iv_band: fixed("iv_band", &iv_band)?,
            impact_notional: fixed("impact_notional_usd", &impact_notional_usd)?,
            basis_time_constant_ns,
        })
    };
    parsed()
        .and_then(|params| {
            RISK_STATE.with(|s| {
                s.borrow_mut()
                    .set_mark_params(&underlying, params, msg_caller(), now_ns())
            })
        })
        .map(change_view)
        .into()
}

/// The mark of each series asked for, in order: its price for margin, profit and loss, and
/// liquidation, or the reason it has none. One series failing does not fail the others. Marks
/// are published and not yet consumed. At most 100 series per call.
#[query]
#[must_use]
pub fn get_marks(params: GetMarksParams) -> MarksResult {
    let GetMarksParams { series: series_ids } = params;
    RISK_STATE
        .with(|state| {
            SERIES.with(|series| {
                LIMIT_ORDERS.with(|orders| {
                    get_marks_impl(
                        &state.borrow(),
                        &series.borrow(),
                        &orders.borrow(),
                        series_ids,
                        now_ns(),
                    )
                })
            })
        })
        .into()
}

/// The money-market rate of every currency that has one and the mark parameters in force for
/// every underlying.
#[query]
#[must_use]
pub fn get_mark_params() -> MarkSettingsResult {
    RISK_STATE
        .with(|s| {
            let state = s.borrow();
            let rates = state
                .mark_state()
                .rates
                .iter()
                .map(|(currency, rate)| MoneyMarketRate {
                    currency: currency.clone(),
                    rate: signed(*rate),
                })
                .collect();
            let underlyings = state
                .underlyings
                .keys()
                .map(|underlying| {
                    Ok(UnderlyingMarkParamsView {
                        underlying: underlying.clone(),
                        params: mark_params_view(&state.mark_params(underlying))?,
                    })
                })
                .collect::<Result<Vec<_>, RiskError>>()?;
            Ok(MarkSettingsView { rates, underlyings })
        })
        .into()
}

// ----- Stress library -----

fn stress_scenario_view(scenario: &StressScenario) -> Result<StressScenarioView, RiskError> {
    Ok(StressScenarioView {
        id: scenario.id,
        label: scenario.label.clone(),
        date: scenario.date,
        price_move: decimal(scenario.price_move)?,
        volatility_shock: decimal(scenario.volatility_shock)?,
    })
}

fn stressed_period_view(period: &StressedPeriod) -> StressedPeriodView {
    StressedPeriodView {
        id: period.id,
        label: period.label.clone(),
        from_date: period.from_date,
        to_date: period.to_date,
    }
}

fn stress_library_view(
    state: &RiskState,
    underlying: &str,
) -> Result<UnderlyingStressLibraryView, RiskError> {
    Ok(UnderlyingStressLibraryView {
        underlying: underlying.to_owned(),
        scenarios: state
            .stress_scenarios(underlying)
            .iter()
            .map(stress_scenario_view)
            .collect::<Result<_, _>>()?,
        periods: state
            .stressed_periods(underlying)
            .iter()
            .map(|period| StressedPeriodCoverageView {
                period: stressed_period_view(period),
                history_points: u32::try_from(state.stressed_period_points(underlying, period))
                    .unwrap_or(u32::MAX),
            })
            .collect(),
    })
}

fn stress_case_view(case: &CasePnl) -> StressCaseView {
    StressCaseView {
        scenario_id: case.case.scenario_id,
        direction: match case.case.direction {
            Direction::Down => StressDirectionView::Down,
            Direction::Up => StressDirectionView::Up,
        },
        volatility: match case.case.volatility {
            VolatilityState::Unchanged => StressVolatilityView::Unchanged,
            VolatilityState::Up => StressVolatilityView::Up,
        },
        pnl_usd: signed(case.pnl),
    }
}

fn stress_decimal(value: Fixed) -> Result<DecimalValue, StressError> {
    value
        .to_decimal()
        .map_err(|e| StressError::ArithmeticError(format!("{value}: {e}")))
}

fn underlying_stress_view(
    stress: &UnderlyingStress,
) -> Result<UnderlyingStressLossView, StressError> {
    let loss = stress
        .loss()
        .map_err(|e| StressError::ArithmeticError(e.to_string()))?;
    Ok(UnderlyingStressLossView {
        loss_usd: stress_decimal(loss)?,
        cases: stress.cases.iter().map(stress_case_view).collect(),
        expired: stress.expired.clone(),
    })
}

/// The view of `stress`. The total is absent only when an underlying has no answer, which that
/// underlying's entry names; a total that cannot be computed from answered underlyings fails the
/// whole view with the arithmetic error.
fn portfolio_stress_view(
    stress: &PortfolioStress,
    now_ns: u64,
) -> Result<PortfolioStressView, StressError> {
    let underlyings: Vec<UnderlyingStressView> = stress
        .underlyings
        .iter()
        .map(|(underlying, stress)| UnderlyingStressView {
            underlying: underlying.clone(),
            stress: match stress.clone().and_then(|s| underlying_stress_view(&s)) {
                Ok(view) => UnderlyingStressResult::Ok(view),
                Err(error) => UnderlyingStressResult::Err(error),
            },
        })
        .collect();
    let answered = underlyings
        .iter()
        .all(|view| matches!(view.stress, UnderlyingStressResult::Ok(_)));
    let loss_usd = if answered {
        Some(stress.loss().and_then(stress_decimal)?)
    } else {
        None
    };
    Ok(PortfolioStressView {
        time_ns: now_ns,
        underlyings,
        loss_usd,
    })
}

/// The stressed loss of the positions `user` holds in `domain`, by underlying.
fn get_stress_losses_impl(
    state: &RiskState,
    series: &BTreeMap<SeriesId, Series>,
    orders: &BTreeMap<OrderId, LimitOrder>,
    positions: &PositionsMap,
    user: User,
    domain: BalanceDomain,
    now_ns: u64,
) -> Result<PortfolioStressView, StressError> {
    let holdings: Vec<(SeriesId, i128)> = positions
        .range((user, SeriesId::from(String::new()), None)..)
        .take_while(|((owner, _, _), _)| *owner == user)
        .map(|((_, series_id, _), position)| (series_id.clone(), position.net_qty))
        .collect();
    let stress = Stresser::new(state, orders, now_ns).portfolio(series, domain, &holdings)?;
    portfolio_stress_view(&stress, now_ns)
}

/// Adds a historical extreme to the stress scenarios of an underlying. It applies at once: one
/// more scenario can only raise a stressed loss. A scenario never changes; it leaves through
/// `propose_stress_scenario_removal`. Returns its id.
#[update(guard = "caller_is_risk_admin")]
#[must_use]
pub fn add_stress_scenario(params: AddStressScenarioParams) -> RiskIdResult {
    let AddStressScenarioParams {
        underlying,
        label,
        date,
        price_move,
        volatility_shock,
    } = params;
    let parsed = || {
        Ok(NewStressScenario {
            label,
            date,
            price_move: fixed("price_move", &price_move)?,
            volatility_shock: fixed("volatility_shock", &volatility_shock)?,
        })
    };
    parsed()
        .and_then(|scenario| {
            RISK_STATE.with(|s| {
                s.borrow_mut()
                    .add_stress_scenario(&underlying, scenario, msg_caller(), now_ns())
            })
        })
        .into()
}

/// Proposes taking a stress scenario out of an underlying's list. It waits behind the timelock,
/// since it can lower a stressed loss. Returns the id of the pending action.
#[update(guard = "caller_is_risk_admin")]
#[must_use]
pub fn propose_stress_scenario_removal(params: StressEntryParams) -> RiskIdResult {
    let StressEntryParams { underlying, id } = params;
    RISK_STATE
        .with(|s| {
            s.borrow_mut()
                .propose_stress_scenario_removal(&underlying, id, msg_caller(), now_ns())
        })
        .into()
}

/// Adds a stretch of the price history to the stressed periods of an underlying, which always
/// belong to the historical-simulation window. It applies at once. Periods of one underlying
/// never overlap. Returns its id.
#[update(guard = "caller_is_risk_admin")]
#[must_use]
pub fn add_stressed_period(params: AddStressedPeriodParams) -> RiskIdResult {
    let AddStressedPeriodParams {
        underlying,
        label,
        from_date,
        to_date,
    } = params;
    let period = NewStressedPeriod {
        label,
        from_date,
        to_date,
    };
    RISK_STATE
        .with(|s| {
            s.borrow_mut()
                .add_stressed_period(&underlying, period, msg_caller(), now_ns())
        })
        .into()
}

/// Proposes taking a stressed period out of an underlying's list. It waits behind the timelock.
/// Returns the id of the pending action.
#[update(guard = "caller_is_risk_admin")]
#[must_use]
pub fn propose_stressed_period_removal(params: StressEntryParams) -> RiskIdResult {
    let StressEntryParams { underlying, id } = params;
    RISK_STATE
        .with(|s| {
            s.borrow_mut()
                .propose_stressed_period_removal(&underlying, id, msg_caller(), now_ns())
        })
        .into()
}

/// The stress scenarios and the stressed periods of every underlying, with the number of daily
/// points the active price history holds in each period.
#[query]
#[must_use]
pub fn get_stress_library() -> StressLibraryResult {
    RISK_STATE
        .with(|s| {
            let state = s.borrow();
            state
                .underlyings
                .keys()
                .map(|underlying| stress_library_view(&state, underlying))
                .collect::<Result<Vec<_>, RiskError>>()
        })
        .into()
}

/// The stressed loss of the caller's own positions in one balance domain: for each underlying,
/// the profit or loss of its `Linear`, `Call` and `Put` positions under every case of its stress
/// scenarios, revalued from their marks, and the loss of the worst case. An underlying with a
/// position that cannot be revalued answers with the reason and the total is then absent.
/// Published and not yet consumed: it changes no margin and no balance.
#[query(guard = "caller_is_not_anonymous")]
#[must_use]
pub fn get_stress_losses(params: GetStressLossesParams) -> StressLossesResult {
    let GetStressLossesParams { domain } = params;
    RISK_STATE
        .with(|state| {
            SERIES.with(|series| {
                LIMIT_ORDERS.with(|orders| {
                    POSITIONS.with(|positions| {
                        get_stress_losses_impl(
                            &state.borrow(),
                            &series.borrow(),
                            &orders.borrow(),
                            &positions.borrow(),
                            msg_caller().into(),
                            domain,
                            now_ns(),
                        )
                    })
                })
            })
        })
        .into()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use candid::Principal;
    use shared::types::{BalanceDomain, DecimalValue, PayoffType, Series, SeriesId};

    use super::{
        get_marks_impl, get_stress_losses_impl, portfolio_stress_view, MAX_MARKS_PER_QUERY,
    };
    use crate::{
        api::risk::{
            errors::{MarkError, RiskError, StressError},
            results::{
                MarkResult, PortfolioStressView, StressDirectionView, StressVolatilityView,
                UnderlyingStressResult,
            },
        },
        risk::{
            fixed::{Fixed, DECIMALS, SCALE},
            marks::tests::{admin, percent, series, state, NOW},
            params::YEAR_NS,
            state::RiskState,
            stress::{
                CasePnl, Direction, NewStressScenario, PortfolioStress, StressCase,
                UnderlyingStress, VolatilityState,
            },
        },
        types::{
            margin::{Position, PositionsMap},
            user::User,
        },
    };

    fn ids(count: usize) -> Vec<SeriesId> {
        (0..count)
            .map(|i| SeriesId::from(format!("series-{i}")))
            .collect()
    }

    #[test]
    fn get_marks_answers_for_each_series_in_order_and_caps_the_request() {
        let state = RiskState::default();
        let (series, orders) = (BTreeMap::new(), BTreeMap::new());

        let marks = get_marks_impl(&state, &series, &orders, ids(MAX_MARKS_PER_QUERY), 0).unwrap();
        assert_eq!(marks.len(), MAX_MARKS_PER_QUERY);
        for (entry, id) in marks.iter().zip(ids(MAX_MARKS_PER_QUERY)) {
            assert_eq!(entry.series_id, id);
            assert!(matches!(
                entry.mark,
                MarkResult::Err(MarkError::UnknownSeries)
            ));
        }
        assert!(get_marks_impl(&state, &series, &orders, vec![], 0)
            .unwrap()
            .is_empty());
        assert!(matches!(
            get_marks_impl(&state, &series, &orders, ids(MAX_MARKS_PER_QUERY + 1), 0),
            Err(RiskError::LimitReached(_))
        ));
    }

    /// A one-year BTC forward, marked at 104,000, held long 3 by `holder` and short 3 by
    /// `other`, with one scenario of 40% either way.
    struct Stressed {
        state: RiskState,
        known: BTreeMap<SeriesId, Series>,
        positions: PositionsMap,
        scenario_id: u64,
    }

    fn holder() -> User {
        User(Principal::from_slice(&[7]))
    }

    fn other() -> User {
        User(Principal::from_slice(&[8]))
    }

    fn stressed() -> Stressed {
        let mut state = state();
        let scenario = NewStressScenario {
            label: "BTC, 12 March 2020".to_owned(),
            date: 18_333,
            price_move: percent(40),
            volatility_shock: percent(50),
        };
        let scenario_id = state
            .add_stress_scenario("BTC", scenario, admin(), NOW)
            .unwrap();
        let forward = series("forward", PayoffType::Linear, None, NOW + YEAR_NS);
        let positions = [(holder(), 3), (other(), -3)]
            .into_iter()
            .map(|(user, net_qty)| {
                (
                    (user, forward.series_id.clone(), None),
                    Position {
                        user,
                        series_id: forward.series_id.clone(),
                        outcome_id: None,
                        net_qty,
                        reserved_margin_usd: 0,
                    },
                )
            })
            .collect();
        Stressed {
            state,
            known: BTreeMap::from([(forward.series_id.clone(), forward)]),
            positions,
            scenario_id,
        }
    }

    impl Stressed {
        fn losses(
            &self,
            user: User,
            domain: BalanceDomain,
        ) -> Result<PortfolioStressView, StressError> {
            get_stress_losses_impl(
                &self.state,
                &self.known,
                &BTreeMap::new(),
                &self.positions,
                user,
                domain,
                NOW,
            )
        }
    }

    fn dollars(n: u128) -> DecimalValue {
        DecimalValue::new(n * u128::try_from(SCALE).unwrap(), DECIMALS)
    }

    #[test]
    fn get_stress_losses_answers_case_by_case_in_usd() {
        let stressed = stressed();
        // Long 3: 40% of 104,000 a contract when the price falls.
        let long = stressed
            .losses(holder(), BalanceDomain::Settlement)
            .unwrap();
        assert_eq!(long.time_ns, NOW);
        assert_eq!(long.loss_usd, Some(dollars(124_800)));
        assert_eq!(long.underlyings.len(), 1);
        assert_eq!(long.underlyings[0].underlying, "BTC");
        let UnderlyingStressResult::Ok(btc) = &long.underlyings[0].stress else {
            panic!("no stressed loss: {long:?}");
        };
        assert_eq!(btc.loss_usd, dollars(124_800));
        assert!(btc.expired.is_empty());
        let cases: Vec<_> = btc
            .cases
            .iter()
            .map(|case| {
                assert_eq!(case.scenario_id, stressed.scenario_id);
                (case.direction, case.volatility, case.pnl_usd.value)
            })
            .collect();
        let (down, up) = (StressDirectionView::Down, StressDirectionView::Up);
        let (unchanged, shocked) = (StressVolatilityView::Unchanged, StressVolatilityView::Up);
        assert_eq!(
            cases,
            [
                (down, unchanged, -124_800 * SCALE),
                (down, shocked, -124_800 * SCALE),
                (up, unchanged, 124_800 * SCALE),
                (up, shocked, 124_800 * SCALE),
            ]
        );
    }

    #[test]
    fn get_stress_losses_answers_for_the_positions_of_the_caller_only() {
        let mut stressed = stressed();
        // The other side of the trade loses the same when the price rises.
        let short = stressed.losses(other(), BalanceDomain::Settlement).unwrap();
        assert_eq!(short.loss_usd, Some(dollars(124_800)));
        // Nothing held, or nothing in the domain asked for: nothing to lose.
        let nobody = User(Principal::from_slice(&[9]));
        for (user, domain) in [
            (nobody, BalanceDomain::Settlement),
            (holder(), BalanceDomain::Playground),
        ] {
            let empty = stressed.losses(user, domain).unwrap();
            assert!(empty.underlyings.is_empty());
            assert_eq!(empty.loss_usd, Some(dollars(0)));
        }

        // Without a scenario the underlying says so and the total is absent.
        stressed.state.stress = None;
        let unanswered = stressed
            .losses(holder(), BalanceDomain::Settlement)
            .unwrap();
        assert_eq!(unanswered.loss_usd, None);
        assert!(matches!(
            &unanswered.underlyings[0].stress,
            UnderlyingStressResult::Err(StressError::NoScenarios(underlying)) if underlying == "BTC"
        ));

        // A position on a series the clearing does not know fails the whole answer.
        stressed.known.clear();
        assert!(matches!(
            stressed.losses(holder(), BalanceDomain::Settlement),
            Err(StressError::UnknownSeries(_))
        ));
    }

    fn stress_with_pnl(pnl: Fixed) -> UnderlyingStress {
        UnderlyingStress {
            cases: vec![CasePnl {
                case: StressCase {
                    scenario_id: 0,
                    direction: Direction::Down,
                    volatility: VolatilityState::Unchanged,
                },
                pnl,
            }],
            expired: Vec::new(),
        }
    }

    #[test]
    fn a_total_that_does_not_fit_fails_the_view_and_an_unanswered_underlying_leaves_it_absent() {
        let half = Fixed::from_raw(-(i128::MAX / 2) - 10);
        let overflowing = PortfolioStress {
            underlyings: BTreeMap::from([
                ("BTC".to_owned(), Ok(stress_with_pnl(half))),
                ("ETH".to_owned(), Ok(stress_with_pnl(half))),
            ]),
        };
        assert!(matches!(
            portfolio_stress_view(&overflowing, NOW),
            Err(StressError::ArithmeticError(_))
        ));

        let unanswered = PortfolioStress {
            underlyings: BTreeMap::from([
                ("BTC".to_owned(), Ok(stress_with_pnl(half))),
                (
                    "ETH".to_owned(),
                    Err(StressError::NoScenarios("ETH".to_owned())),
                ),
            ]),
        };
        let view = portfolio_stress_view(&unanswered, NOW).expect("a view");
        assert_eq!(view.loss_usd, None);
        assert!(matches!(
            view.underlyings[1].stress,
            UnderlyingStressResult::Err(StressError::NoScenarios(_))
        ));
    }
}
