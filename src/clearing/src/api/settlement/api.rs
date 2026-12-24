use core::{cell::RefCell, ops::Bound, time::Duration};
use std::collections::{BTreeMap, HashSet};

use candid::Principal;
use ic_cdk::api::{instruction_counter, is_controller, msg_caller};
use ic_cdk_macros::{query, update};
use ic_cdk_timers::{set_timer, set_timer_interval};
use shared::types::{Price, Series, SeriesId, SettlementInput};

use super::{
    errors::SettlementError,
    params::{
        BackfillSettlementEventsParams, ListSeriesSettlementStatusesParams,
        ListSettledSeriesParams, SettleSeriesParams,
    },
    results::{
        BackfillSettlementEventsResult, SeriesSettlementStatus, SettleSeriesResult,
        SettledSeriesPage,
    },
};
use crate::{
    guards::{caller_is_controller, caller_is_not_anonymous},
    memory::{
        index_settled_events, ACCOUNT_STATES, CONFIG, EVENTS, NEXT_EVENT_ID, POSITIONS,
        REGISTRY_CANISTER, SERIES, SETTLEMENT_PLANS,
    },
    payoffs::{fees::calculate_settlement_fee, get_settlement_value},
    risk::{
        default_fund::WaterfallCause,
        waterfall::{plan_fee_credit, resolve_default},
    },
    trade::{novation::series_lock, orders::cancel_resting_orders},
    types::{
        errors::CommonError,
        event::{Event, EventType},
        margin::PositionsMap,
        plans::{
            PlanStatus, SettlementPlan, SettlementPlanParams, SettlementPosition,
            SettlementStatusView,
        },
    },
    utils::{
        amounts::{add, add_signed, signed, sub_signed},
        registry,
        series::ensure_usd_payout,
        system::{canister_id, now_ns, RESUME_STAGGER_STEP},
    },
};

/// Settles a derivative series at a specific price.
///
/// This is a background operation consisting of:
/// 1. Creating or resuming a [`SettlementPlan`].
/// 2. Updating internal USD cash balances for all participants based on payoffs.
/// 3. Releasing margin requirements for the settled positions.
/// 4. Finalising the plan and removing the series data.
///
/// **Note on Chunking:** To avoid instruction limits, this method processes positions in batches
/// of 100 per call. If there are many positions, the method will return
/// [`SettleSeriesResult::Processing`]. The caller must repeatedly call `settle_series` with the
/// same parameters until it returns [`SettleSeriesResult::Ok`].
///
/// **Authorization:** Every call is gated to canister controllers or the designated oracle for
/// the series. Unauthorized callers are rejected even if a plan already exists.
#[update(guard = "caller_is_not_anonymous")]
pub async fn settle_series(params: SettleSeriesParams) -> SettleSeriesResult {
    match authorize_settlement(msg_caller(), &params.series_id).await {
        Ok(()) => settle_series_inner(params).await,
        Err(error) => SettleSeriesResult::Err(error),
    }
}

/// Authorizes `caller` to settle `series_id`, on every call: a controller, or a principal the
/// registry authorizes for the series' oracle source. Nothing is written before the caller is
/// authorized. A series nobody traded on this clearing (no cached copy, no settlement plan) is
/// read from the registry to learn its oracle source, and cached only once the caller is
/// authorized, so that it settles like any other, with no position.
///
/// # Errors
/// [`CommonError::Unauthorized`] for any other caller; [`SettlementError::SeriesNotFound`] when
/// neither the clearing nor the registry knows the series; [`CommonError::Internal`] for a
/// series that does not pay out in USD, or when the registry cannot be asked;
/// [`CommonError::RegistryNotSet`].
async fn authorize_settlement(
    caller: Principal,
    series_id: &SeriesId,
) -> Result<(), SettlementError> {
    // The series is removed when its plan is finalised, but the plan keeps its oracle source.
    let known_source = SERIES
        .with(|s| {
            s.borrow()
                .get(series_id)
                .map(|ser| ser.oracle_source.clone())
        })
        .or_else(|| {
            SETTLEMENT_PLANS.with(|m| m.borrow().get(series_id).map(|p| p.oracle_source.clone()))
        });
    let controller = is_controller(&caller);
    if controller && known_source.is_some() {
        return Ok(());
    }

    let registry_canister = REGISTRY_CANISTER.with(|r| *r.borrow());
    if registry_canister == Principal::anonymous() {
        return Err(SettlementError::Common(CommonError::RegistryNotSet));
    }
    let untraded = match &known_source {
        Some(_) => None,
        None => Some(
            registry::get_series(registry_canister, series_id.clone())
                .await
                .map_err(SettlementError::Common)?
                .ok_or_else(|| SettlementError::SeriesNotFound(series_id.clone()))?,
        ),
    };
    if !controller {
        let oracle_source = untraded
            .as_ref()
            .map(|series| series.oracle_source.clone())
            .or(known_source)
            .ok_or_else(|| SettlementError::SeriesNotFound(series_id.clone()))?;
        let authorized = registry::is_oracle_authorized(registry_canister, oracle_source, caller)
            .await
            .map_err(SettlementError::Common)?;
        if !authorized {
            return Err(SettlementError::Common(CommonError::Unauthorized));
        }
    }
    if let Some(series) = untraded {
        cache_untraded_series(series)?;
    }
    Ok(())
}

/// Caches a series read from the registry for a caller already authorized to settle it.
///
/// # Errors
/// [`CommonError::Internal`] when the series does not pay out in USD; nothing is cached.
fn cache_untraded_series(series: Series) -> Result<(), SettlementError> {
    ensure_usd_payout(&series).map_err(SettlementError::Common)?;
    // A call in between may have settled it; a settled series is not cached again.
    if !SETTLEMENT_PLANS.with(|m| m.borrow().contains_key(&series.series_id)) {
        SERIES.with(|s| {
            s.borrow_mut()
                .entry(series.series_id.clone())
                .or_insert(series);
        });
    }
    Ok(())
}

/// Returns the full settlement plan including per-position accounting details (admin only).
#[query(guard = "caller_is_controller")]
#[must_use]
pub fn get_settlement_plan(series_id: SeriesId) -> Option<SettlementPlan> {
    SETTLEMENT_PLANS.with(move |m| m.borrow().get(&series_id).cloned())
}

/// Returns the public settlement progress for a derivative series without exposing user positions.
#[query(guard = "caller_is_not_anonymous")]
#[must_use]
pub fn get_settlement_status(series_id: SeriesId) -> Option<SettlementStatusView> {
    SETTLEMENT_PLANS.with(move |m| m.borrow().get(&series_id).map(SettlementStatusView::from))
}

/// Returns each requested series' settlement status in one call: the batch form
/// of [`get_settlement_status`].
///
/// A resolution solver checks "is this market already settled?" for every due
/// market on each pass; done one id at a time that is N sequential canister
/// calls. This collapses them into one: each id is looked up in
/// `SETTLEMENT_PLANS` and returned with its [`SettlementStatusView`], or `None`
/// when no plan exists yet (the series is still open / not being settled).
/// Results are one per requested id, in request order, so the caller can zip them
/// back against its input; the `series_id` is echoed on each entry so a `None`
/// status is still attributable.
///
/// The work is `O(#series_ids)` map lookups, bounded by the request rather than by the
/// number of plans, so callers should pass the (already bounded) set they care
/// about, e.g. the registry's "due" candidates. Reads the same
/// `SETTLEMENT_PLANS` map as [`get_settlement_status`] and mirrors the
/// aggregate-read shape of
/// [`list_series_traded_volumes`](crate::api::trade::list_series_traded_volumes).
/// Guarded by `caller_is_not_anonymous`, matching the other settlement reads.
#[query(guard = "caller_is_not_anonymous")]
#[must_use]
pub fn list_series_settlement_statuses(
    params: ListSeriesSettlementStatusesParams,
) -> Vec<SeriesSettlementStatus> {
    let ListSeriesSettlementStatusesParams { series_ids } = params;

    SETTLEMENT_PLANS.with(|plans| {
        let plans = plans.borrow();

        series_ids
            .into_iter()
            .map(|series_id| {
                let status = plans.get(&series_id).map(SettlementStatusView::from);

                SeriesSettlementStatus { series_id, status }
            })
            .collect()
    })
}

/// Lists the ids of series that have been settled (resolved), with stable
/// cursor pagination.
///
/// A series appears here as soon as a [`SettlementPlan`] is opened for it (in
/// any [`PlanStatus`]), which is precisely when it stops being tradeable. This
/// is the authoritative resolution set: the clearing canister owns settlement
/// state, the registry does not. Front ends that build a "currently-tradeable"
/// candidate set call the registry's `list_series_with` with `tradeable_now`
/// for the series inside their trading window and subtract the ids returned here to drop the
/// resolved markets, instead of reconstructing resolution from the activity log.
///
/// Ids are returned in ascending order from `SETTLEMENT_PLANS` (a `BTreeMap`
/// keyed by `SeriesId`), so paging with the previous response's `next_cursor`
/// is stable as long as the underlying set is not mutated mid-traversal.
#[query(guard = "caller_is_not_anonymous")]
#[must_use]
pub fn list_settled_series(params: ListSettledSeriesParams) -> SettledSeriesPage {
    let ListSettledSeriesParams {
        balance_domain,
        start_after,
        limit,
    } = params;

    // Default to "all remaining" when no limit is supplied, and clamp to at
    // least 1 so a limit of 0 still makes forward progress (returns one id +
    // a cursor) instead of an empty page that strands a paging caller.
    // Mirrors the registry's pagination contract.
    let limit = usize::try_from(limit.unwrap_or(u64::MAX))
        .unwrap_or(usize::MAX)
        .max(1);

    SETTLEMENT_PLANS.with(|plans| {
        let plans = plans.borrow();

        let mut iter = match &start_after {
            Some(after) => plans.range((Bound::Excluded(after), Bound::Unbounded)),
            None => plans.range(..),
        }
        .filter(|(_, plan)| balance_domain.is_none_or(|d| plan.balance_domain == d))
        .map(|(series_id, _)| series_id);

        let mut items = Vec::new();
        for _ in 0..limit {
            match iter.next() {
                Some(id) => items.push(id.clone()),
                None => {
                    // Fewer than `limit` ids remain: this is the last page.
                    return SettledSeriesPage {
                        items,
                        next_cursor: None,
                    };
                }
            }
        }

        // A full page was produced. Emit a cursor only if at least one more id
        // exists. `start_after` is exclusive, so the cursor is the last id
        // returned (mirroring `backfill_settlement_events`); resuming with it
        // yields the next id without dropping or repeating any.
        let next_cursor = iter
            .next()
            .is_some()
            .then(|| items.last().cloned())
            .flatten();
        SettledSeriesPage { items, next_cursor }
    })
}

/// Admin function to manually resume a stuck settlement plan, e.g., if the timer was dropped during
/// upgrade.
#[update(guard = "caller_is_controller")]
pub async fn resume_settlement(series_id: SeriesId) -> SettleSeriesResult {
    let plan = SETTLEMENT_PLANS.with(|m| m.borrow().get(&series_id).cloned());
    if let Some(p) = plan {
        let params = SettleSeriesParams {
            series_id: p.series_id,
            settlement: p.settlement,
        };
        settle_series_inner(params).await
    } else {
        SettleSeriesResult::Err(SettlementError::Common(CommonError::Internal(
            "Plan not found".to_owned(),
        )))
    }
}

/// Returns resume parameters for every settlement plan that has not yet reached
/// [`PlanStatus::Finalised`].
///
/// Extracted from [`resume_pending_settlements`] so the selection logic is
/// unit-testable without the IC timer runtime.
pub(crate) fn pending_settlement_params() -> Vec<SettleSeriesParams> {
    SETTLEMENT_PLANS.with(|m| {
        m.borrow()
            .values()
            .filter(|plan| plan.status != PlanStatus::Finalised)
            .map(|plan| SettleSeriesParams {
                series_id: plan.series_id.clone(),
                settlement: plan.settlement.clone(),
            })
            .collect()
    })
}

/// Re-drives every settlement plan that is still in flight.
///
/// IC timers do not survive a canister upgrade, so a plan left in
/// `Planned`/`Executing` when the canister is upgraded keeps a consistent
/// (but no longer advancing) state. Calling this from `post_upgrade`
/// re-schedules background processing for each such plan so it catches up on
/// its own instead of waiting for a manual [`resume_settlement`].
///
/// Re-driving is safe: `settle_series_inner` is idempotent. The accounting
/// cursor advances atomically per message and a `Finalised` plan is a no-op,
/// so a redundant resume can never double-apply accounting.
pub(crate) fn resume_pending_settlements() {
    for (index, params) in pending_settlement_params().into_iter().enumerate() {
        let slot = u32::try_from(index).unwrap_or(u32::MAX).saturating_add(1);
        set_timer(RESUME_STAGGER_STEP * slot, async move {
            let _ = settle_series_inner(params).await;
        });
    }
}

/// How often the heartbeat sweeps for stalled settlement plans.
///
/// The 50ms self-resumption chain handles the common case within seconds, so
/// this interval only needs to be short enough that a settlement whose chain
/// broke (a trapping accounting chunk consumes the timer that would have
/// scheduled the next chunk) recovers promptly without burning cycles on
/// needless sweeps.
const SETTLEMENT_HEARTBEAT_INTERVAL: Duration = Duration::from_mins(5);

/// Arms a periodic sweep that re-drives any settlement plan stuck in
/// `Planned`/`Executing`.
///
/// The self-resumption chain in `settle_series_inner` only schedules the next
/// chunk when the current chunk succeeds; if a chunk traps, that scheduling is
/// rolled back with it and the chain stops, leaving the plan consistent but
/// not advancing. This heartbeat is the safety net that picks such plans back
/// up. Re-driving is idempotent (see [`resume_pending_settlements`]).
///
/// Must be armed from both `init` and `post_upgrade`, since interval timers do
/// not survive an upgrade.
pub(crate) fn start_settlement_heartbeat() {
    set_timer_interval(SETTLEMENT_HEARTBEAT_INTERVAL, || async {
        resume_pending_settlements();
    });
}

/// Internal settlement logic; the caller has already been authorized.
///
/// This function is also used by the timer-based self-resumption so that
/// background processing does not re-enter the IC update guard.
pub(crate) async fn settle_series_inner(params: SettleSeriesParams) -> SettleSeriesResult {
    let (insurance_fund_fee_ratio, protocol_fee_ratio) = CONFIG.with(|c| {
        let c = c.borrow();
        (c.insurance_fund_fee_ratio, c.protocol_fee_ratio)
    });

    let result: Result<SettleSeriesResult, SettlementError> = (async {
        let SettleSeriesParams {
            series_id,
            settlement,
        } = params;

        // ---------- Phase A: build or resume plan ----------
        let existing_plan = SETTLEMENT_PLANS.with(|m| m.borrow().get(&series_id).cloned());

        let mut plan = if let Some(existing) = existing_plan {
            if existing.status == PlanStatus::Finalised {
                return Ok(SettleSeriesResult::ok());
            }

            if existing.settlement != settlement {
                // A plan has already been locked on this series with a
                // different settlement input. Rather than flattening this into
                // `InvalidInput`, return the structured variant so the oracle
                // tooling can diff the two.
                return Err(SettlementError::InconsistentSettlement {
                    existing: Box::new(existing.settlement.clone()),
                    requested: Box::new(settlement),
                });
            }
            existing
        } else {
            // We need the full series object for prepare_settlement_impl
            let series = SERIES.with(|s| {
                s.borrow()
                    .get(&series_id)
                    .cloned()
                    .ok_or_else(|| SettlementError::SeriesNotFound(series_id.clone()))
            })?;

            prepare_settlement_impl(
                &series,
                &series_id,
                &settlement,
                insurance_fund_fee_ratio,
                protocol_fee_ratio,
            )?
        };

        if plan.status == PlanStatus::Finalised {
            return Ok(SettleSeriesResult::ok());
        }

        // ---------- Phase B: apply internal accounting updates ----------
        if !plan.accounting_applied {
            if plan.status == PlanStatus::Planned {
                plan.status = PlanStatus::Executing;
            }

            // The plan is stored with its cursor whatever the outcome: the positions already
            // applied are never applied again.
            let applied = apply_settlement_accounting_logic(&mut plan);
            SETTLEMENT_PLANS.with(|m| m.borrow_mut().insert(series_id.clone(), plan.clone()));
            applied?;
        }

        // ---------- Phase B1: the plan's fees, once its accounting is applied ----------
        // Shared after the accounting, which may itself have moved the default fund's cash,
        // and once: a plan that stops here is resumed with its fees still to share.
        if plan.accounting_applied && plan.fees_credited != Some(true) {
            plan_fee_credit(
                plan.balance_domain,
                add(plan.fee_usd, plan.insurance_fee_usd)?,
            )?
            .write();
            plan.fees_credited = Some(true);
            SETTLEMENT_PLANS.with(|m| m.borrow_mut().insert(series_id.clone(), plan.clone()));
        }

        // ---------- Phase B2: the accounts the settlement left in default ----------
        let defaults_resolved = plan.accounting_applied && {
            let resolved = resolve_settlement_defaults(&mut plan, now_ns());
            SETTLEMENT_PLANS.with(|m| m.borrow_mut().insert(series_id.clone(), plan.clone()));
            resolved?
        };

        // ---------- Phase C: finalise ----------
        if defaults_resolved {
            plan.status = PlanStatus::Finalised;
            SETTLEMENT_PLANS.with(|m| m.borrow_mut().insert(series_id.clone(), plan));

            // Clean up: remove the series from active series list
            SERIES.with(|s| s.borrow_mut().remove(&series_id));

            Ok(SettleSeriesResult::ok())
        } else {
            // Automatic self-resumption: schedule a timer to continue processing
            // in the background. Calls settle_series_inner directly to bypass the
            // IC update guard (the original caller was already authorized).
            let params_clone = SettleSeriesParams {
                series_id: series_id.clone(),
                settlement: settlement.clone(),
            };

            set_timer(Duration::from_millis(50), async move {
                let _ = settle_series_inner(params_clone).await;
            });

            Ok(SettleSeriesResult::processing())
        }
    })
    .await;

    match result {
        Ok(res) => res,
        Err(e) => SettleSeriesResult::Err(e),
    }
}

/// Core synchronous logic for building a settlement plan and removing positions.
///
/// This is extracted so that unit tests can check that it plans everything or changes nothing.
pub(crate) fn prepare_settlement_impl(
    ser: &Series,
    series_id: &SeriesId,
    settlement: &SettlementInput,
    insurance_fund_fee_ratio: u16,
    protocol_fee_ratio: u16,
) -> Result<SettlementPlan, SettlementError> {
    if let Some(transfer_id) = series_lock(series_id) {
        return Err(SettlementError::PositionTransferPending(transfer_id));
    }

    let mut total_insurance_fee: u128 = 0;
    let mut total_protocol_fee: u128 = 0;

    // Gather positions for settlement and compute payoffs/fees.
    let positions_to_settle = POSITIONS.with(
        |positions: &RefCell<PositionsMap>| -> Result<Vec<SettlementPosition>, SettlementError> {
            let positions = positions.borrow();

            let mut results = Vec::new();

            for ((user, sid, outcome_id), pos) in positions.iter() {
                if sid != series_id {
                    continue;
                }
                if !ACCOUNT_STATES.with(|accounts| accounts.borrow().contains_key(user)) {
                    return Err(SettlementError::PositionWithoutAccount(*user));
                }

                let value = get_settlement_value(ser, pos, settlement)?;

                // Fees are a share of what a position receives. A short option receives
                // nothing (its value is what it pays), so it is charged none.
                let received = value.max(0).unsigned_abs();
                let i_fee = calculate_settlement_fee(received, insurance_fund_fee_ratio)?;
                let p_fee = calculate_settlement_fee(received, protocol_fee_ratio)?;

                let cashflow = sub_signed(
                    sub_signed(value, signed(pos.reserved_margin_usd)?)?,
                    signed(add(i_fee, p_fee)?)?,
                )?;

                total_insurance_fee = add(total_insurance_fee, i_fee)?;
                total_protocol_fee = add(total_protocol_fee, p_fee)?;

                results.push(SettlementPosition {
                    user: *user,
                    outcome_id: outcome_id.clone(),
                    net_qty: pos.net_qty,
                    reserved_margin_usd: pos.reserved_margin_usd,
                    cashflow_usd: cashflow,
                });
            }
            Ok(results)
        },
    )?;

    // Every check passed: remove the positions and build the plan.
    POSITIONS.with(|positions: &RefCell<BTreeMap<_, _>>| {
        let mut positions = positions.borrow_mut();
        for pos in &positions_to_settle {
            positions.remove(&(pos.user, series_id.clone(), pos.outcome_id.clone()));
        }
    });

    // Cancel every open LIMIT order on this series and release the maker's
    // blocked margin back to their account. Leaving orders in the book after
    // settlement would let takers match them against a series that no longer
    // trades, and would leave collateral reserved forever.
    cancel_resting_orders(|o| &o.series_id == series_id);

    Ok(SettlementPlan::get_or_create(SettlementPlanParams {
        series_id: series_id.clone(),
        settlement: settlement.clone(),
        oracle_source: ser.oracle_source.clone(),
        fee: total_protocol_fee,
        insurance_fee: total_insurance_fee,
        positions: positions_to_settle,
        balance_domain: ser.balance_domain,
    }))
}

/// Applies the plan's cashflows to the accounts from its cursor on, a batch at a time, and
/// returns whether this call completed the plan.
///
/// # Errors
/// [`SettlementError::MathOverflow`] when a cash balance would not fit, and
/// [`SettlementError::PositionWithoutAccount`] when a position's account is not there. The
/// cursor stops at that position, with every earlier one applied once: the caller stores the
/// plan before it returns the error, and a later call resumes from there.
pub(crate) fn apply_settlement_accounting_logic(
    plan: &mut SettlementPlan,
) -> Result<bool, SettlementError> {
    // Settlement events emitted in this invocation; pushed once after the
    // accounting loop so we don't hold both ACCOUNT_STATES and EVENTS
    // borrows simultaneously.
    let mut emitted: Vec<Event> = Vec::new();

    // Price field on a Settled event records what the series resolved to.
    // For Price settlements we surface the actual settlement price; for
    // Outcome settlements there's no scalar, so encode 1.0 as a neutral
    // placeholder so consumers can still read `decimal` without special-casing.
    let settlement_price: Price = match &plan.settlement {
        SettlementInput::Price(p) => p.clone(),
        SettlementInput::Outcome(_) => Price::new(1, 0),
    };

    let outcome = ACCOUNT_STATES.with(|accounts| {
        let mut accounts = accounts.borrow_mut();

        while plan.accounting_cursor < plan.positions.len() {
            let idx = plan.accounting_cursor;
            let pos = &plan.positions[idx];

            let Some(account) = accounts.get_mut(&pos.user) else {
                return Err(SettlementError::PositionWithoutAccount(pos.user));
            };
            {
                let domain = plan.balance_domain;
                // 1. Update cash balance (PnL)
                let new_cash = add_signed(account.get_cash_balance_usd(domain), pos.cashflow_usd)?;
                account.set_cash_balance_usd(domain, new_cash);

                // 2. Release margin
                let current_reserved = account.get_reserved_margin_usd(domain);
                account.set_reserved_margin_usd(
                    domain,
                    current_reserved.saturating_sub(pos.reserved_margin_usd),
                );

                // 3. Record a per-user Settled event so the trade-history query can surface the
                //    settlement. `qty` carries the signed cashflow (positive = winner, negative =
                //    loser).
                let event_id = NEXT_EVENT_ID.with(|id| {
                    let mut id = id.borrow_mut();
                    let current = *id;
                    *id += 1;
                    current
                });
                emitted.push(Event {
                    event_id,
                    clearing_id: canister_id(),
                    series_id: plan.series_id.clone(),
                    user: pos.user,
                    qty: pos.cashflow_usd,
                    price: settlement_price.clone(),
                    event_type: EventType::Settled,
                    timestamp: now_ns(),
                });
            }

            plan.accounting_cursor += 1;

            // Batched execution: yield to avoid instruction limits.
            // In synchronous logic (tests), we can ignore the limit,
            // but we'll stick to 100 to keep it consistent with the production behavior.
            if plan.accounting_cursor.is_multiple_of(100) && instruction_counter() > 0 {
                break;
            }
        }
        Ok::<(), SettlementError>(())
    });

    if !emitted.is_empty() {
        index_settled_events(&emitted);
        EVENTS.with(|events| {
            events.borrow_mut().extend(emitted);
        });
    }

    outcome?;

    let newly_applied = plan.accounting_cursor == plan.positions.len() && !plan.accounting_applied;
    if newly_applied {
        plan.accounting_applied = true;
    }
    Ok(newly_applied)
}

/// Takes the accounts of a plan whose accounting is applied through the default waterfall
/// ([`resolve_default`]), a batch of positions at a time, and returns whether the pass is
/// complete. An account is looked at once, at its first position in the plan; one that still
/// holds a position in the balance domain is left for the settlement of that position.
///
/// # Errors
/// [`SettlementError::MathOverflow`] when a figure of a waterfall does not fit. The cursor stops
/// at that position, and the caller stores the plan before it returns the error.
pub(crate) fn resolve_settlement_defaults(
    plan: &mut SettlementPlan,
    now: u64,
) -> Result<bool, SettlementError> {
    let cause = WaterfallCause::Settlement(plan.series_id.clone());
    let mut cursor = plan.defaults_cursor.unwrap_or(0);
    while cursor < plan.positions.len() {
        let user = plan.positions[cursor].user;
        if plan.positions[..cursor].iter().all(|pos| pos.user != user) {
            resolve_default(user, plan.balance_domain, &cause, now)?;
        }
        cursor += 1;
        plan.defaults_cursor = Some(cursor);

        // Batched like the accounting, to stay within the instruction limit.
        if cursor.is_multiple_of(100) && instruction_counter() > 0 {
            break;
        }
    }
    Ok(cursor == plan.positions.len())
}

/// One-shot, idempotent backfill of `Settled` events for plans finalized
/// before per-user event emission was added to `apply_settlement_accounting_logic`.
///
/// Iterates `SETTLEMENT_PLANS` in sorted order starting after
/// `params.start_after`. For each `Finalised` plan it synthesizes one
/// `EventType::Settled` event per `SettlementPosition` whose `(user,
/// series_id)` pair has no pre-existing `Settled` event in `EVENTS`. The
/// synthesized event's `timestamp` is the plan's original
/// `idempotency_ns` so backfilled rows sort alongside the live events
/// that would have been written at settlement time.
///
/// Yields cooperatively when the instruction counter is high so a single
/// call cannot exhaust the update budget. Callers loop until the response
/// returns `next_cursor: None`.
#[update(guard = "caller_is_controller")]
#[must_use]
pub fn backfill_settlement_events(
    params: BackfillSettlementEventsParams,
) -> BackfillSettlementEventsResult {
    // Threshold below the 10B-per-message instruction limit. Same shape
    // as the `apply_settlement_accounting_logic` chunking pattern but
    // using a hard ceiling rather than batch-of-100, since per-plan work
    // varies with the number of positions.
    #[cfg(not(test))]
    const INSTRUCTION_BUDGET: u64 = 1_000_000_000;

    let BackfillSettlementEventsParams { start_after } = params;

    // Per-series dedup: any plan whose series already has at least one
    // Settled event in EVENTS is treated as already backfilled. A plan
    // is backfilled atomically (all positions or none), so this single
    // marker is sufficient and matches the live-emission contract,
    // which emits one event per `SettlementPosition`, including
    // multiple positions per user on the same series (e.g. hedged
    // YES + NO).
    let mut series_already_backfilled: HashSet<SeriesId> = EVENTS.with(|events| {
        events
            .borrow()
            .iter()
            .filter(|e| matches!(e.event_type, EventType::Settled))
            .map(|e| e.series_id.clone())
            .collect()
    });

    let mut result = BackfillSettlementEventsResult::default();
    let mut emitted: Vec<Event> = Vec::new();

    SETTLEMENT_PLANS.with(|plans| {
        let plans = plans.borrow();

        // Lower bound on the iteration: exclude `start_after` itself.
        let iter: Box<dyn Iterator<Item = (&SeriesId, &SettlementPlan)>> = match &start_after {
            None => Box::new(plans.iter()),
            Some(after) => {
                Box::new(plans.range::<SeriesId, _>((Bound::Excluded(after), Bound::Unbounded)))
            }
        };

        for (series_id, plan) in iter {
            if plan.status == PlanStatus::Finalised {
                result.plans_scanned += 1;

                if series_already_backfilled.contains(series_id) {
                    // Skip the whole plan: at least one position has already
                    // produced a Settled event for this series.
                    result.events_skipped += plan.positions.len() as u64;
                } else {
                    // Use the original settlement-initiation timestamp so
                    // backfilled rows have meaningful chronology rather than the
                    // backfill execution time.
                    let timestamp = plan
                        .idempotency_ns
                        .to_created_at_time_ns()
                        .unwrap_or_else(now_ns);

                    let price: Price = match &plan.settlement {
                        SettlementInput::Price(p) => p.clone(),
                        SettlementInput::Outcome(_) => Price::new(1, 0),
                    };

                    for pos in &plan.positions {
                        let event_id = NEXT_EVENT_ID.with(|id| {
                            let mut id = id.borrow_mut();
                            let current = *id;
                            *id += 1;
                            current
                        });
                        emitted.push(Event {
                            event_id,
                            clearing_id: canister_id(),
                            series_id: series_id.clone(),
                            user: pos.user,
                            qty: pos.cashflow_usd,
                            price: price.clone(),
                            event_type: EventType::Settled,
                            timestamp,
                        });
                        result.events_emitted += 1;
                    }

                    series_already_backfilled.insert(series_id.clone());
                }
            }

            // Cooperative yield after every visited plan (including
            // non-finalized and already-backfilled ones) so the per-call
            // instruction budget remains bounded even when the cursor
            // encounters long runs of plans that produce no events.
            // `instruction_counter()` panics when called outside a canister,
            // so unit tests skip the check entirely and process every plan in
            // one pass. The cursor uses exclusive `start_after` semantics, so
            // the next call resumes after `series_id`.
            #[cfg(not(test))]
            {
                let used = instruction_counter();
                if used > INSTRUCTION_BUDGET {
                    result.next_cursor = Some(series_id.clone());
                    return;
                }
            }
        }

        result.next_cursor = None;
    });

    if !emitted.is_empty() {
        index_settled_events(&emitted);
        EVENTS.with(|events| {
            events.borrow_mut().extend(emitted);
        });
    }

    result
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;
    use std::collections::BTreeMap;

    use candid::Principal;
    use shared::types::{
        BalanceDomain, Description, FiatUnit, PayoffType, PayoutUnit, Price, Resolution, Series,
        SeriesId, SettlementInput,
    };

    use crate::{
        api::settlement::{
            api::{
                apply_settlement_accounting_logic, cache_untraded_series,
                resolve_settlement_defaults,
            },
            errors::SettlementError,
            get_settlement_plan, list_series_settlement_statuses, list_settled_series,
            params::{ListSeriesSettlementStatusesParams, ListSettledSeriesParams},
            prepare_settlement_impl,
        },
        memory::{
            ACCOUNT_STATES, COLLATERAL_ASSETS, POSITIONS, RISK_STATE, SERIES, SETTLEMENT_PLANS,
        },
        risk::{
            default_fund::{LossShare, WaterfallCause},
            marks::tests::series as test_series,
            waterfall::{
                default_fund_account,
                tests::{cash, icp, list_icp, reset, set_account, set_tranche, tranche, ONE_ICP},
            },
        },
        types::{
            errors::CommonError,
            margin::AccountState,
            plans::{PlanStatus, SettlementPlan, SettlementPlanParams, SettlementPosition},
            user::User,
        },
        utils::series::ensure_usd_payout,
        Position,
    };

    /// A binary series with a long of 10 contracts bought at 0.60 USD by `loser` from `winner`:
    /// the long reserves 6 USD and the short 4 USD.
    fn binary_with_a_long_and_a_short(id: &str, loser: User, winner: User) -> Series {
        let series = test_series(id, PayoffType::Binary, None, 1);
        POSITIONS.with(|positions| {
            let mut positions = positions.borrow_mut();
            for (user, net_qty, reserved_margin_usd) in [(loser, 10, 60_000), (winner, -10, 40_000)]
            {
                positions.insert(
                    (user, series.series_id.clone(), None),
                    Position {
                        user,
                        series_id: series.series_id.clone(),
                        outcome_id: None,
                        net_qty,
                        reserved_margin_usd,
                    },
                );
            }
        });
        ACCOUNT_STATES.with(|accounts| {
            let mut accounts = accounts.borrow_mut();
            for (user, reserved) in [(loser, 60_000), (winner, 40_000)] {
                if let Some(account) = accounts.get_mut(&user) {
                    let held = account.get_reserved_margin_usd(BalanceDomain::Settlement);
                    account.set_reserved_margin_usd(BalanceDomain::Settlement, held + reserved);
                }
            }
        });
        series
    }

    /// Settles `series` at zero, with no fees, through the accounting and the pass over the
    /// accounts it left in default.
    fn settle_at_zero(series: &Series) -> SettlementPlan {
        let mut plan = prepare_settlement_impl(
            series,
            &series.series_id,
            &SettlementInput::Price(Price::new(0, 0)),
            0,
            0,
        )
        .expect("the series settles");
        assert!(apply_settlement_accounting_logic(&mut plan).unwrap());
        assert!(resolve_settlement_defaults(&mut plan, 0).unwrap());
        plan
    }

    #[test]
    fn a_settlement_that_leaves_an_account_negative_goes_through_the_waterfall() {
        reset();
        // The loser's collateral, one ICP, counted for 9 USD when it bought; at 3 USD less the
        // 10% haircut it counts for 2.70 USD.
        list_icp(3);
        let (loser, winner) = (
            User(Principal::from_slice(&[1])),
            User(Principal::from_slice(&[2])),
        );
        set_account(loser, 0, ONE_ICP);
        set_account(winner, 200_000, 0);
        set_account(default_fund_account(), 10_000, 0);
        set_tranche(5_000);
        let series = binary_with_a_long_and_a_short("lost", loser, winner);

        let plan = settle_at_zero(&series);

        // The series settles in full: the long loses the 6 USD it reserved, the short gains
        // them.
        assert_eq!(
            plan.positions
                .iter()
                .map(|p| p.cashflow_usd)
                .collect::<Vec<_>>(),
            [-60_000, 60_000]
        );
        // The loser's equity is -6 + 2.70 = -3.30 USD. The fund takes the ICP, the tranche
        // pays 0.50, the fund the 1 USD it holds, and the winner, the one account profitable
        // on the day, the 1.80 USD left.
        let records = RISK_STATE.with(|state| state.borrow().default_fund().records.clone());
        assert_eq!(records.len(), 1);
        let record = &records[0];
        assert_eq!(record.account, loser);
        assert_eq!(
            record.cause,
            WaterfallCause::Settlement(series.series_id.clone())
        );
        assert_eq!(
            (record.collateral_usd, record.shortfall_usd),
            (27_000, 33_000)
        );
        assert_eq!((record.tranche_usd, record.fund_usd), (5_000, 10_000));
        assert_eq!(
            record.shared,
            [LossShare {
                account: winner,
                usd: 18_000,
            }]
        );
        assert_eq!(record.deficit_usd, 0);

        assert_eq!((cash(loser), icp(loser)), (0, 0));
        assert_eq!(cash(winner), 200_000 + 60_000 - 18_000);
        assert_eq!(tranche(), 0);
        assert_eq!(icp(default_fund_account()), ONE_ICP);
        assert_eq!(cash(default_fund_account()), 10_000 - 27_000 - 10_000);
        // What the accounts and the tranche hold together is what they held before.
        assert_eq!(
            cash(loser) + cash(winner) + cash(default_fund_account()),
            200_000 + 10_000 + 5_000
        );

        // The pass again, from its start, finds nothing left to cover.
        let mut again = plan;
        again.defaults_cursor = None;
        assert!(resolve_settlement_defaults(&mut again, 0).unwrap());
        assert_eq!(cash(winner), 242_000);
        assert_eq!(
            RISK_STATE.with(|state| state.borrow().default_fund().records.len()),
            1
        );
    }

    #[test]
    fn an_account_that_still_holds_a_position_waits_for_its_last_settlement() {
        reset();
        list_icp(3);
        let (loser, winner) = (
            User(Principal::from_slice(&[1])),
            User(Principal::from_slice(&[2])),
        );
        set_account(loser, 0, ONE_ICP);
        set_account(winner, 200_000, 0);
        set_account(default_fund_account(), 500_000, 0);
        let first = binary_with_a_long_and_a_short("first", loser, winner);
        let second = binary_with_a_long_and_a_short("second", loser, winner);
        SERIES.with(|all| {
            all.borrow_mut()
                .insert(second.series_id.clone(), second.clone());
        });

        settle_at_zero(&first);

        // Negative, and left alone: it still holds the second series.
        assert_eq!((cash(loser), icp(loser)), (-60_000, ONE_ICP));
        assert!(RISK_STATE.with(|state| state.borrow().default_fund().records.is_empty()));

        settle_at_zero(&second);

        // -12 + 2.70 = -9.30 USD, all of it within what the fund holds.
        let records = RISK_STATE.with(|state| state.borrow().default_fund().records.clone());
        assert_eq!(records.len(), 1);
        assert_eq!(
            (records[0].shortfall_usd, records[0].fund_usd),
            (93_000, 93_000)
        );
        assert_eq!((cash(loser), icp(loser)), (0, 0));
        assert_eq!(cash(winner), 320_000);
        assert_eq!(cash(default_fund_account()), 500_000 - 27_000 - 93_000);
    }

    #[test]
    fn a_series_from_the_registry_is_cached_only_when_it_pays_out_in_usd_and_is_not_settled() {
        reset();
        let euro = Series {
            payout_unit: PayoutUnit::Fiat(FiatUnit::Eur),
            ..test_series("euro", PayoffType::Binary, None, 1)
        };
        assert!(matches!(
            cache_untraded_series(euro.clone()),
            Err(SettlementError::Common(CommonError::Internal(reason)))
                if reason.contains("Unsupported payout unit")
        ));
        assert!(SERIES.with(|all| all.borrow().is_empty()));
        // The same answer as the trade path gives.
        assert_eq!(
            format!("{:?}", ensure_usd_payout(&euro)),
            format!(
                "{:?}",
                cache_untraded_series(euro).map_err(|error| match error {
                    SettlementError::Common(common) => common,
                    other => panic!("{other:?}"),
                })
            )
        );

        let dollar = test_series("dollar", PayoffType::Binary, None, 1);
        cache_untraded_series(dollar.clone()).unwrap();
        assert!(SERIES.with(|all| all.borrow().contains_key(&dollar.series_id)));

        // A series settled in the meantime is not cached again.
        let settled = test_series("settled", PayoffType::Binary, None, 1);
        settle_at_zero(&settled);
        cache_untraded_series(settled.clone()).unwrap();
        assert!(!SERIES.with(|all| all.borrow().contains_key(&settled.series_id)));
    }

    #[test]
    fn a_position_without_an_account_stops_the_plan() {
        reset();
        let (holder, nobody) = (
            User(Principal::from_slice(&[1])),
            User(Principal::from_slice(&[2])),
        );
        set_account(holder, 100_000, 0);
        let series = binary_with_a_long_and_a_short("orphan", holder, nobody);

        // Before anything changes: no plan, both positions still there.
        let refused = prepare_settlement_impl(
            &series,
            &series.series_id,
            &SettlementInput::Price(Price::new(0, 0)),
            0,
            0,
        );
        assert!(matches!(
            refused,
            Err(SettlementError::PositionWithoutAccount(user)) if user == nobody
        ));
        assert_eq!(POSITIONS.with(|positions| positions.borrow().len()), 2);
        assert!(SETTLEMENT_PLANS.with(|plans| plans.borrow().is_empty()));

        // And during the accounting: the cursor stops on that position, with the one before
        // it applied once.
        set_account(nobody, 0, 0);
        let mut plan = prepare_settlement_impl(
            &series,
            &series.series_id,
            &SettlementInput::Price(Price::new(0, 0)),
            0,
            0,
        )
        .unwrap();
        ACCOUNT_STATES.with(|accounts| accounts.borrow_mut().remove(&nobody));
        assert!(matches!(
            apply_settlement_accounting_logic(&mut plan),
            Err(SettlementError::PositionWithoutAccount(user)) if user == nobody
        ));
        assert_eq!(plan.accounting_cursor, 1);
        assert!(!plan.accounting_applied);
        assert_eq!(cash(holder), 100_000 - 60_000);

        set_account(nobody, 0, 0);
        assert!(apply_settlement_accounting_logic(&mut plan).unwrap());
        assert_eq!(cash(holder), 40_000);
        assert_eq!(cash(nobody), 60_000);
    }

    #[test]
    fn an_account_under_water_does_not_stop_the_settlement() {
        let user_p = Principal::from_slice(&[3]);
        let user = User(user_p);
        let series_id = SeriesId::from("test_ser".to_owned());

        let series = Series {
            resolution: Resolution::new("Resolved per oracle at expiry"),
            series_id: series_id.clone(),
            underlying: "BTC".to_owned(),
            expiry_ns: 2_000_000_000,
            start_ns: None,
            payoff_type: PayoffType::Call,
            strike: Some(Price::new(100, 0)),
            settlement_cap: None,
            price_precision: 0,
            payout_unit: PayoutUnit::usd(),
            outcomes: None,
            balance_domain: BalanceDomain::Settlement,
            oracle_source: "oracle".to_owned(),
            creator: Principal::anonymous(),
            created_at_ns: 1_000_000_000,
            title: "Test".to_owned(),
            description: Description::plain("Test Description"),
            icon_url: None,
            banner_url: None,
            trading_access: vec![],
            engine_id: None,
            forked_from: None,
            trading_rules: None,
            locale: None,
        };

        // Settlement price 200 → Call payoff = 200 - 100 = 100 USD per unit.
        let settlement_price = Price::new(200, 0);

        POSITIONS.with(|pos| {
            let mut pos = pos.borrow_mut();
            pos.clear();
            pos.insert(
                (user, series_id.clone(), None),
                Position {
                    user,
                    series_id: series_id.clone(),
                    outcome_id: None,
                    net_qty: 1,
                    reserved_margin_usd: 100_000,
                },
            );
        });

        // The account is already under water from earlier losses: cash = -10 USD. The series
        // settles all the same, and the plan carries what the position receives.
        ACCOUNT_STATES.with(|acc| {
            let mut acc = acc.borrow_mut();
            acc.clear();
            let mut a = AccountState::new(user);
            a.set_cash_balance_usd(BalanceDomain::Settlement, -100_000); // -10 USD
            acc.insert(user, a);
        });

        COLLATERAL_ASSETS.with(|c| c.borrow_mut().clear());

        let result = prepare_settlement_impl(
            &series,
            &series_id,
            &SettlementInput::Price(settlement_price),
            0,
            0,
        );

        let plan = result.expect("the series settles");
        // 100 USD payoff less the 10 USD the position reserved.
        assert_eq!(plan.positions[0].cashflow_usd, 900_000);
        POSITIONS.with(|pos: &RefCell<BTreeMap<_, _>>| {
            assert!(!pos.borrow().contains_key(&(user, series_id.clone(), None)));
        });

        SETTLEMENT_PLANS.with(|m| m.borrow_mut().remove(&series_id));
        ACCOUNT_STATES.with(|acc| acc.borrow_mut().clear());
    }

    #[test]
    fn settle_series_normal_flow() {
        let user_p = Principal::from_slice(&[1]);
        let user = User(user_p);
        let series_id = SeriesId::from("test_ser".to_owned());

        let series = Series {
            resolution: Resolution::new("Resolved per oracle at expiry"),
            series_id: series_id.clone(),
            underlying: "BTC".to_owned(),
            expiry_ns: 2_000_000_000,
            start_ns: None,
            payoff_type: PayoffType::Call,
            strike: Some(Price::new(100, 0)),
            settlement_cap: None,
            price_precision: 0,
            payout_unit: PayoutUnit::usd(),
            outcomes: None,
            balance_domain: BalanceDomain::Settlement,
            oracle_source: "oracle".to_owned(),
            creator: Principal::anonymous(),
            created_at_ns: 1_000_000_000,
            title: "Test".to_owned(),
            description: Description::plain("Test Description"),
            icon_url: None,
            banner_url: None,
            trading_access: vec![],
            engine_id: None,
            forked_from: None,
            trading_rules: None,
            locale: None,
        };

        let settlement_price = Price::new(150, 0); // payoff 50 per unit

        POSITIONS.with(|pos| {
            let mut pos = pos.borrow_mut();
            pos.clear();
            pos.insert(
                (user, series_id.clone(), None),
                Position {
                    user,
                    series_id: series_id.clone(),
                    outcome_id: None,
                    net_qty: 1,
                    reserved_margin_usd: 100_000,
                },
            );
        });

        // Set total system equity to 1000 USD
        ACCOUNT_STATES.with(|acc| {
            let mut acc = acc.borrow_mut();
            acc.clear();
            let mut a = AccountState::new(user);
            a.set_cash_balance_usd(BalanceDomain::Settlement, 10_000_000);
            acc.insert(user, a);
        });

        let result = prepare_settlement_impl(
            &series,
            &series_id,
            &SettlementInput::Price(settlement_price),
            10,
            5,
        ); // 0.1% insurance, 0.05% protocol

        assert!(result.is_ok());
        let plan = result.unwrap();

        // payoff = 50. i_fee = 50 * 0.001 = 0.05. p_fee = 50 * 0.0005 = 0.025
        // fees are in USD base units (`USD_DECIMALS`).
        assert_eq!(plan.insurance_fee_usd, 500);
        assert_eq!(plan.fee_usd, 250);
        assert_eq!(
            plan.positions[0].cashflow_usd,
            500_000 - 100_000 - 500 - 250
        );

        // Verify position WAS REMOVED
        POSITIONS.with(|pos: &RefCell<BTreeMap<_, _>>| {
            assert!(!pos.borrow().contains_key(&(user, series_id, None)));
        });
    }

    #[test]
    fn get_settlement_plan_returns_active_plan() {
        let series_id = SeriesId::from("plan_query_test".to_owned());
        let price = Price::new(100, 0);

        // Insert a plan directly
        let _plan = SettlementPlan::get_or_create(SettlementPlanParams {
            series_id: series_id.clone(),
            settlement: SettlementInput::Price(price.clone()),
            oracle_source: "test_oracle".to_owned(),
            fee: 1000,
            insurance_fee: 500,
            positions: vec![],
            balance_domain: BalanceDomain::Settlement,
        });

        // Query it back
        let queried = get_settlement_plan(series_id.clone()).unwrap();
        assert_eq!(queried.series_id, series_id);
        if let SettlementInput::Price(p) = queried.settlement {
            assert_eq!(p, price);
        } else {
            panic!("Expected price settlement");
        }
        assert_eq!(queried.fee_usd, 1000);
        assert_eq!(queried.insurance_fee_usd, 500);
        assert_eq!(queried.status, PlanStatus::Planned);

        // Non-existent plan returns None
        let missing = get_settlement_plan(SeriesId::from("nonexistent".to_owned()));
        assert!(missing.is_none());

        // Cleanup
        SETTLEMENT_PLANS.with(|m| m.borrow_mut().remove(&series_id));
    }

    /// The batch settlement-status read returns one entry per requested id, in
    /// request order: `Some(status)` for series with a plan, `None` for series
    /// that are still open or unknown, collapsing N `get_settlement_status`
    /// calls into one.
    #[test]
    fn list_series_settlement_statuses_batches_lookups() {
        let settled = SeriesId::from("batch_settled".to_owned());
        let open = SeriesId::from("batch_open".to_owned());
        let unknown = SeriesId::from("batch_unknown".to_owned());

        SETTLEMENT_PLANS.with(|m| m.borrow_mut().clear());

        // Only `settled` has a plan.
        let _plan = SettlementPlan::get_or_create(SettlementPlanParams {
            series_id: settled.clone(),
            settlement: SettlementInput::Price(Price::new(100, 0)),
            oracle_source: "oracle".to_owned(),
            fee: 7,
            insurance_fee: 3,
            positions: vec![],
            balance_domain: BalanceDomain::Settlement,
        });

        // Request order deliberately interleaves the three cases; results must
        // come back aligned to the input.
        let result = list_series_settlement_statuses(ListSeriesSettlementStatusesParams {
            series_ids: vec![open.clone(), settled.clone(), unknown.clone()],
        });

        assert_eq!(result.len(), 3, "one entry per requested id");

        assert_eq!(result[0].series_id, open);
        assert!(result[0].status.is_none(), "open series has no plan");

        assert_eq!(result[1].series_id, settled);
        let status = result[1]
            .status
            .as_ref()
            .expect("settled series has a plan");
        assert_eq!(status.series_id, settled);
        assert_eq!(status.fee_usd, 7);
        assert_eq!(status.insurance_fee_usd, 3);
        assert_eq!(status.status, PlanStatus::Planned);

        assert_eq!(result[2].series_id, unknown);
        assert!(result[2].status.is_none(), "unknown series has no plan");

        // An empty request yields an empty response.
        let empty = list_series_settlement_statuses(ListSeriesSettlementStatusesParams {
            series_ids: vec![],
        });
        assert!(empty.is_empty());

        // Cleanup
        SETTLEMENT_PLANS.with(|m| m.borrow_mut().remove(&settled));
    }

    #[test]
    fn chunked_accounting_processes_in_batches_of_100() {
        let series_id = SeriesId::from("chunk_test".to_owned());
        let num_positions: u32 = 150;

        // Create 150 users with account states
        let users: Vec<User> = (0..num_positions)
            .map(|i| {
                let bytes = i.to_be_bytes();
                User(Principal::from_slice(&bytes))
            })
            .collect();

        ACCOUNT_STATES.with(|acc| {
            let mut acc = acc.borrow_mut();
            for user in &users {
                let mut a = AccountState::new(*user);
                a.set_cash_balance_usd(BalanceDomain::Settlement, 10_000); // 1 USD
                a.set_reserved_margin_usd(BalanceDomain::Settlement, 5_000); // 0.5 USD
                acc.insert(*user, a);
            }
        });

        // Build settlement positions
        let positions: Vec<SettlementPosition> = users
            .iter()
            .map(|u| SettlementPosition {
                user: *u,
                outcome_id: None,
                net_qty: 1,
                reserved_margin_usd: 5_000,
                cashflow_usd: 1_000, // +0.1 USD each
            })
            .collect();

        // Create a plan with 150 positions
        let mut plan = SettlementPlan::get_or_create(SettlementPlanParams {
            series_id: series_id.clone(),
            settlement: SettlementInput::Price(Price::new(100, 0)),
            oracle_source: "test".to_owned(),
            fee: 0,
            insurance_fee: 0,
            positions,
            balance_domain: BalanceDomain::Settlement,
        });

        assert_eq!(plan.accounting_cursor, 0);
        assert!(!plan.accounting_applied);

        // --- Simulate Phase B: first chunk (should process 100) ---
        plan.status = PlanStatus::Executing;
        ACCOUNT_STATES.with(|accounts| {
            let mut accounts = accounts.borrow_mut();
            while plan.accounting_cursor < plan.positions.len() {
                let idx = plan.accounting_cursor;
                let pos = &plan.positions[idx];
                if let Some(account) = accounts.get_mut(&pos.user) {
                    let domain = plan.balance_domain;
                    let curr_cash = account.get_cash_balance_usd(domain);
                    account.set_cash_balance_usd(domain, curr_cash + pos.cashflow_usd);

                    let curr_margin = account.get_reserved_margin_usd(domain);
                    account.set_reserved_margin_usd(
                        domain,
                        curr_margin.saturating_sub(pos.reserved_margin_usd),
                    );
                }
                plan.accounting_cursor += 1;
                if plan.accounting_cursor.is_multiple_of(100) {
                    break;
                }
            }
            if plan.accounting_cursor == plan.positions.len() {
                plan.accounting_applied = true;
            }
        });

        // After first chunk: cursor at 100, not yet complete
        assert_eq!(plan.accounting_cursor, 100);
        assert!(!plan.accounting_applied);

        // Verify first 100 users were updated
        ACCOUNT_STATES.with(|acc| {
            let acc = acc.borrow();
            let first_user = &users[0];
            let state = acc.get(first_user).unwrap();
            let domain = BalanceDomain::Settlement;
            assert_eq!(state.get_cash_balance_usd(domain), 11_000); // 1.0 + 0.1
            assert_eq!(state.get_reserved_margin_usd(domain), 0); // released

            // User 100 should NOT be updated yet
            let user_100 = &users[100];
            let state_100 = acc.get(user_100).unwrap();
            assert_eq!(state_100.get_cash_balance_usd(domain), 10_000); // unchanged
            assert_eq!(state_100.get_reserved_margin_usd(domain), 5_000); // unchanged
        });

        // --- Simulate Phase B: second chunk (should process remaining 50) ---
        ACCOUNT_STATES.with(|accounts| {
            let mut accounts = accounts.borrow_mut();
            while plan.accounting_cursor < plan.positions.len() {
                let idx = plan.accounting_cursor;
                let pos = &plan.positions[idx];
                if let Some(account) = accounts.get_mut(&pos.user) {
                    let domain = plan.balance_domain;
                    let curr_cash = account.get_cash_balance_usd(domain);
                    account.set_cash_balance_usd(domain, curr_cash + pos.cashflow_usd);

                    let curr_margin = account.get_reserved_margin_usd(domain);
                    account.set_reserved_margin_usd(
                        domain,
                        curr_margin.saturating_sub(pos.reserved_margin_usd),
                    );
                }
                plan.accounting_cursor += 1;
                if plan.accounting_cursor.is_multiple_of(100) {
                    break;
                }
            }
            if plan.accounting_cursor == plan.positions.len() {
                plan.accounting_applied = true;
            }
        });

        // After second chunk: cursor at 150, complete
        assert_eq!(plan.accounting_cursor, 150);
        assert!(plan.accounting_applied);

        // Verify user 100 is now updated
        ACCOUNT_STATES.with(|acc| {
            let acc = acc.borrow();
            let user_100 = &users[100];
            let state = acc.get(user_100).unwrap();
            let domain = BalanceDomain::Settlement;
            assert_eq!(state.get_cash_balance_usd(domain), 11_000); // now updated
            assert_eq!(state.get_reserved_margin_usd(domain), 0); // released
        });

        // Cleanup
        SETTLEMENT_PLANS.with(|m| m.borrow_mut().remove(&series_id));
        ACCOUNT_STATES.with(|acc| acc.borrow_mut().clear());
    }

    #[test]
    fn settlement_price_immutability() {
        let series_id = SeriesId::from("immutable_price_test".to_owned());

        // Create a plan with price 100
        let plan = SettlementPlan::get_or_create(SettlementPlanParams {
            series_id: series_id.clone(),
            settlement: SettlementInput::Price(Price::new(100, 0)),
            oracle_source: "oracle".to_owned(),
            fee: 0,
            insurance_fee: 0,
            positions: vec![],
            balance_domain: BalanceDomain::Settlement,
        });

        // The plan is locked with price 100
        if let SettlementInput::Price(p) = plan.settlement {
            assert_eq!(p, Price::new(100, 0));
        } else {
            panic!("Expected price settlement");
        }

        // A subsequent get_or_create with the same series_id returns the original plan
        // (price is locked, cannot be changed)
        let plan2 = SettlementPlan::get_or_create(SettlementPlanParams {
            series_id: series_id.clone(),
            settlement: SettlementInput::Price(Price::new(200, 0)), // different price
            oracle_source: "oracle".to_owned(),
            fee: 999,
            insurance_fee: 999,
            positions: vec![],
            balance_domain: BalanceDomain::Settlement,
        });

        // Plan is returned unchanged: the original price (100) is preserved
        if let SettlementInput::Price(p) = plan2.settlement {
            assert_eq!(p, Price::new(100, 0));
        } else {
            panic!("Expected price settlement");
        }
        assert_eq!(plan2.fee_usd, 0); // original fee, not 999

        // Cleanup
        SETTLEMENT_PLANS.with(|m| m.borrow_mut().remove(&series_id));
    }

    /// Fees are a share of what a position receives, and its cashflow is what is left.
    ///
    /// Scenario: gross payoff = 100 USD, fees = 2%, 10 USD reserved.
    #[test]
    fn a_plan_carries_the_fees_and_the_cashflow_net_of_them() {
        let user_p = Principal::from_slice(&[42]);
        let user = User(user_p);
        let series_id = SeriesId::from("net_payoff_test".to_owned());

        let series = Series {
            resolution: Resolution::new("Resolved per oracle at expiry"),
            series_id: series_id.clone(),
            underlying: "BTC".to_owned(),
            expiry_ns: 2_000_000_000,
            start_ns: None,
            payoff_type: PayoffType::Call,
            strike: Some(Price::new(100, 0)),
            settlement_cap: None,
            price_precision: 0,
            payout_unit: PayoutUnit::usd(),
            oracle_source: "oracle".to_owned(),
            creator: Principal::anonymous(),
            created_at_ns: 1_000_000_000,
            title: "Test".to_owned(),
            description: Description::plain("Net payoff solvency test"),
            outcomes: None,
            icon_url: None,
            banner_url: None,
            balance_domain: BalanceDomain::Settlement,
            trading_access: vec![],
            engine_id: None,
            forked_from: None,
            trading_rules: None,
            locale: None,
        };

        // Settlement price 200 → gross payoff = 200 - 100 = 100 USD (4-decimal units)
        let settlement_price = Price::new(200, 0);

        POSITIONS.with(|pos| {
            let mut pos = pos.borrow_mut();
            pos.clear();
            pos.insert(
                (user, series_id.clone(), None),
                Position {
                    user,
                    series_id: series_id.clone(),
                    outcome_id: None,
                    net_qty: 1,
                    reserved_margin_usd: 100_000,
                },
            );
        });

        ACCOUNT_STATES.with(|acc| {
            let mut acc = acc.borrow_mut();
            acc.clear();
            let mut a = AccountState::new(user);
            a.set_cash_balance_usd(BalanceDomain::Settlement, 999_000);
            acc.insert(user, a);
        });

        COLLATERAL_ASSETS.with(|c| c.borrow_mut().clear());

        // Fee ratios: insurance 100 bps (1%) + protocol 100 bps (1%) = 2% total
        // Gross payoff = 1_000_000. Fees = 20_000. Net = 980_000.
        let result = prepare_settlement_impl(
            &series,
            &series_id,
            &SettlementInput::Price(settlement_price),
            100,
            100,
        );

        let plan = result.expect("the series settles");
        // Verify fees and net cashflow
        assert_eq!(plan.insurance_fee_usd, 10_000); // 1% of 1_000_000
        assert_eq!(plan.fee_usd, 10_000); // 1% of 1_000_000
        assert_eq!(
            plan.positions[0].cashflow_usd,
            1_000_000 - 100_000 - 10_000 - 10_000 // Payoff - Margin - Fees = 880,000
        );

        // Cleanup
        SETTLEMENT_PLANS.with(|m| m.borrow_mut().remove(&series_id));
        ACCOUNT_STATES.with(|acc| acc.borrow_mut().clear());
    }

    #[test]
    fn inconsistent_settlement_variant_preserves_both_inputs() {
        use crate::api::settlement::errors::SettlementError;

        let original = SettlementInput::Price(Price::new(100, 0));
        let requested = SettlementInput::Outcome("YES".to_owned().into());

        let err = SettlementError::InconsistentSettlement {
            existing: Box::new(original.clone()),
            requested: Box::new(requested.clone()),
        };

        match err {
            SettlementError::InconsistentSettlement {
                existing,
                requested: req,
            } => {
                assert_eq!(*existing, original);
                assert_eq!(*req, requested);
            }
            other => panic!("expected InconsistentSettlement, got {other:?}"),
        }
    }

    /// `prepare_settlement_impl` must cancel every open limit order on the
    /// series being settled and refund the blocked margin to each maker, so
    /// that a settled series leaves no live book and no stuck collateral.
    #[test]
    fn prepare_settlement_cancels_open_limit_orders_and_refunds_margin() {
        use shared::types::OutcomeId;

        use crate::{
            memory::LIMIT_ORDERS,
            types::trade::{LimitOrder, OrderId, Side},
        };

        let maker_p = Principal::from_slice(&[7]);
        let maker = User(maker_p);
        let other_maker_p = Principal::from_slice(&[8]);
        let other_maker = User(other_maker_p);
        let series_id = SeriesId::from("cleanup_test".to_owned());
        let other_series_id = SeriesId::from("untouched_series".to_owned());

        let series = Series {
            resolution: Resolution::new("Resolved per oracle at expiry"),
            series_id: series_id.clone(),
            underlying: "BTC".to_owned(),
            expiry_ns: 2_000_000_000,
            start_ns: None,
            payoff_type: PayoffType::Call,
            strike: Some(Price::new(100, 0)),
            settlement_cap: None,
            price_precision: 0,
            payout_unit: PayoutUnit::usd(),
            outcomes: None,
            balance_domain: BalanceDomain::Settlement,
            oracle_source: "oracle".to_owned(),
            creator: Principal::anonymous(),
            created_at_ns: 1_000_000_000,
            title: "Test".to_owned(),
            description: Description::plain("Cleanup test"),
            icon_url: None,
            banner_url: None,
            trading_access: vec![],
            engine_id: None,
            forked_from: None,
            trading_rules: None,
            locale: None,
        };

        POSITIONS.with(|pos| pos.borrow_mut().clear());

        // Seed two orders on the series under settlement and one order on an
        // unrelated series that MUST be left alone.
        let order_ids = [
            (
                OrderId::from("o1".to_owned()),
                maker,
                series_id.clone(),
                40_000_u128,
            ),
            (
                OrderId::from("o2".to_owned()),
                maker,
                series_id.clone(),
                60_000_u128,
            ),
            (
                OrderId::from("o3".to_owned()),
                other_maker,
                other_series_id.clone(),
                25_000_u128,
            ),
        ];

        LIMIT_ORDERS.with(|orders| {
            let mut orders = orders.borrow_mut();
            orders.clear();
            for (id, creator, sid, blocked) in &order_ids {
                orders.insert(
                    id.clone(),
                    LimitOrder {
                        order_id: id.clone(),
                        creator: *creator,
                        series_id: sid.clone(),
                        outcome_id: None::<OutcomeId>,
                        side: Side::Buy,
                        qty: 1,
                        price: Price::new(50, 0),
                        blocked_margin_usd: *blocked,
                        balance_domain: BalanceDomain::Settlement,
                        vetted_by_rules: None,
                    },
                );
            }
        });

        ACCOUNT_STATES.with(|acc| {
            let mut acc = acc.borrow_mut();
            acc.clear();
            let mut a = AccountState::new(maker);
            a.set_cash_balance_usd(BalanceDomain::Settlement, 10_000_000);
            // Maker has 100_000 reserved for both orders (40_000 + 60_000).
            a.set_reserved_margin_usd(BalanceDomain::Settlement, 100_000);
            acc.insert(maker, a);

            let mut b = AccountState::new(other_maker);
            b.set_cash_balance_usd(BalanceDomain::Settlement, 10_000_000);
            b.set_reserved_margin_usd(BalanceDomain::Settlement, 25_000);
            acc.insert(other_maker, b);
        });

        let result = prepare_settlement_impl(
            &series,
            &series_id,
            &SettlementInput::Price(Price::new(150, 0)),
            0,
            0,
        );
        assert!(result.is_ok(), "settlement prep failed: {result:?}");

        // Both orders on the settled series are gone; the unrelated order stays.
        LIMIT_ORDERS.with(|orders| {
            let orders = orders.borrow();
            assert!(orders.get(&OrderId::from("o1".to_owned())).is_none());
            assert!(orders.get(&OrderId::from("o2".to_owned())).is_none());
            assert!(orders.get(&OrderId::from("o3".to_owned())).is_some());
        });

        // Maker's reserved margin is refunded (100_000 → 0). The other maker
        // on the untouched series keeps their reservation.
        ACCOUNT_STATES.with(|acc| {
            let acc = acc.borrow();
            assert_eq!(
                acc.get(&maker)
                    .unwrap()
                    .get_reserved_margin_usd(BalanceDomain::Settlement),
                0,
                "maker's margin should be fully released after cancellation"
            );
            assert_eq!(
                acc.get(&other_maker)
                    .unwrap()
                    .get_reserved_margin_usd(BalanceDomain::Settlement),
                25_000,
                "unrelated series' maker should not be touched"
            );
        });

        // Cleanup
        LIMIT_ORDERS.with(|orders| orders.borrow_mut().clear());
        ACCOUNT_STATES.with(|acc| acc.borrow_mut().clear());
        SETTLEMENT_PLANS.with(|m| m.borrow_mut().remove(&series_id));
    }

    /// Backfill emits one Settled event per finalized-plan position and is
    /// idempotent on re-run. Non-finalized plans are skipped. Synthesized
    /// timestamps reflect the plan's original `idempotency_ns`.
    #[test]
    fn backfill_settlement_events_emits_and_is_idempotent() {
        use crate::{
            api::settlement::{backfill_settlement_events, params::BackfillSettlementEventsParams},
            memory::EVENTS,
            types::event::EventType,
        };

        // Reset shared state to a known baseline so the test is hermetic.
        EVENTS.with(|e| e.borrow_mut().clear());
        SETTLEMENT_PLANS.with(|m| m.borrow_mut().clear());

        let series_finalised = SeriesId::from("backfill_finalised".to_owned());
        let series_executing = SeriesId::from("backfill_executing".to_owned());

        let users: Vec<User> = (0..3_u32)
            .map(|i| User(Principal::from_slice(&i.to_be_bytes())))
            .collect();

        let positions: Vec<SettlementPosition> = users
            .iter()
            .enumerate()
            .map(|(i, u)| SettlementPosition {
                user: *u,
                outcome_id: None,
                net_qty: 1,
                reserved_margin_usd: 1_000,
                // Mix of winners and losers so the test exercises the signed
                // qty semantic: first two positive, last one negative.
                cashflow_usd: if i < 2 { 5_000 } else { -3_000 },
            })
            .collect();

        // Two plans: one Finalised (should be backfilled), one Executing
        // (should be skipped: its events will be emitted naturally when
        // accounting completes).
        let finalised_plan = SettlementPlan {
            series_id: series_finalised.clone(),
            settlement: SettlementInput::Outcome("YES".to_owned().into()),
            oracle_source: "test".to_owned(),
            fee_usd: 0,
            insurance_fee_usd: 0,
            positions: positions.clone(),
            accounting_cursor: positions.len(),
            accounting_applied: true,
            status: PlanStatus::Finalised,
            idempotency_ns: 1_700_000_000_000_000_000_u64.into(),
            balance_domain: BalanceDomain::Settlement,
            defaults_cursor: None,
            fees_credited: None,
        };

        let executing_plan = SettlementPlan {
            series_id: series_executing.clone(),
            settlement: SettlementInput::Outcome("NO".to_owned().into()),
            oracle_source: "test".to_owned(),
            fee_usd: 0,
            insurance_fee_usd: 0,
            positions: positions.clone(),
            accounting_cursor: 0,
            accounting_applied: false,
            status: PlanStatus::Executing,
            idempotency_ns: 1_700_000_000_000_000_000_u64.into(),
            balance_domain: BalanceDomain::Settlement,
            defaults_cursor: None,
            fees_credited: None,
        };

        SETTLEMENT_PLANS.with(|m| {
            let mut m = m.borrow_mut();
            m.insert(series_finalised.clone(), finalised_plan);
            m.insert(series_executing.clone(), executing_plan);
        });

        let first = backfill_settlement_events(BackfillSettlementEventsParams::default());
        assert_eq!(first.plans_scanned, 1, "only the Finalised plan is visited");
        assert_eq!(
            first.events_emitted, 3,
            "one Settled event per SettlementPosition"
        );
        assert_eq!(first.events_skipped, 0);
        assert!(first.next_cursor.is_none(), "single chunk completes");

        // Verify the events actually landed in EVENTS with the right shape.
        let emitted: Vec<_> = EVENTS.with(|e| {
            e.borrow()
                .iter()
                .filter(|ev| {
                    matches!(ev.event_type, EventType::Settled) && ev.series_id == series_finalised
                })
                .cloned()
                .collect()
        });
        assert_eq!(emitted.len(), 3);
        assert!(emitted
            .iter()
            .all(|e| e.timestamp == 1_700_000_000_000_000_000));
        // Two winners, one loser; qty carries signed cashflow.
        let winners = emitted.iter().filter(|e| e.qty > 0).count();
        let losers = emitted.iter().filter(|e| e.qty < 0).count();
        assert_eq!(winners, 2);
        assert_eq!(losers, 1);

        // Idempotency: second invocation emits nothing and skips all 3.
        let second = backfill_settlement_events(BackfillSettlementEventsParams::default());
        assert_eq!(second.plans_scanned, 1);
        assert_eq!(second.events_emitted, 0);
        assert_eq!(second.events_skipped, 3);

        // Cleanup
        EVENTS.with(|e| e.borrow_mut().clear());
        SETTLEMENT_PLANS.with(|m| m.borrow_mut().clear());
    }

    /// Seeds an empty-positions settlement plan for `series_id` in `domain`, so
    /// the series is registered as settled/resolved.
    fn seed_settled(series_id: &str, domain: BalanceDomain) {
        let _ = SettlementPlan::get_or_create(SettlementPlanParams {
            series_id: SeriesId::from(series_id.to_owned()),
            settlement: SettlementInput::Price(Price::new(1, 0)),
            oracle_source: "oracle".to_owned(),
            fee: 0,
            insurance_fee: 0,
            positions: vec![],
            balance_domain: domain,
        });
    }

    #[test]
    fn list_settled_series_returns_ids_ascending_and_filters_by_domain() {
        SETTLEMENT_PLANS.with(|m| m.borrow_mut().clear());

        // Insert out of order to prove the BTreeMap yields ascending ids.
        seed_settled("s_c", BalanceDomain::Settlement);
        seed_settled("s_a", BalanceDomain::ViciXp);
        seed_settled("s_b", BalanceDomain::Settlement);

        // No filter → every settled id, ascending.
        let all = list_settled_series(ListSettledSeriesParams::default());
        assert_eq!(
            all.items,
            vec![
                SeriesId::from("s_a".to_owned()),
                SeriesId::from("s_b".to_owned()),
                SeriesId::from("s_c".to_owned()),
            ]
        );
        assert!(all.next_cursor.is_none());

        // Domain filter → only matching plans.
        let settlement_only = list_settled_series(ListSettledSeriesParams {
            balance_domain: Some(BalanceDomain::Settlement),
            ..Default::default()
        });
        assert_eq!(
            settlement_only.items,
            vec![
                SeriesId::from("s_b".to_owned()),
                SeriesId::from("s_c".to_owned()),
            ]
        );

        SETTLEMENT_PLANS.with(|m| m.borrow_mut().clear());
    }

    #[test]
    fn list_settled_series_paginates_stably() {
        SETTLEMENT_PLANS.with(|m| m.borrow_mut().clear());

        for id in ["s1", "s2", "s3", "s4", "s5"] {
            seed_settled(id, BalanceDomain::Settlement);
        }

        // First page of 2. `next_cursor` is the last id returned (exclusive
        // resume point), set because more ids remain.
        let page1 = list_settled_series(ListSettledSeriesParams {
            limit: Some(2),
            ..Default::default()
        });
        assert_eq!(
            page1.items,
            vec![
                SeriesId::from("s1".to_owned()),
                SeriesId::from("s2".to_owned()),
            ]
        );
        assert_eq!(page1.next_cursor, Some(SeriesId::from("s2".to_owned())));

        // Resume after the cursor → next page, with no id dropped or repeated.
        let page2 = list_settled_series(ListSettledSeriesParams {
            start_after: page1.next_cursor,
            limit: Some(2),
            ..Default::default()
        });
        assert_eq!(
            page2.items,
            vec![
                SeriesId::from("s3".to_owned()),
                SeriesId::from("s4".to_owned()),
            ]
        );
        assert_eq!(page2.next_cursor, Some(SeriesId::from("s4".to_owned())));

        // Final page → last id, no further cursor.
        let page3 = list_settled_series(ListSettledSeriesParams {
            start_after: page2.next_cursor,
            limit: Some(2),
            ..Default::default()
        });
        assert_eq!(page3.items, vec![SeriesId::from("s5".to_owned())]);
        assert!(page3.next_cursor.is_none());

        SETTLEMENT_PLANS.with(|m| m.borrow_mut().clear());
    }

    #[test]
    fn list_settled_series_empty_when_nothing_settled() {
        SETTLEMENT_PLANS.with(|m| m.borrow_mut().clear());

        let page = list_settled_series(ListSettledSeriesParams::default());
        assert!(page.items.is_empty());
        assert!(page.next_cursor.is_none());
    }

    #[test]
    fn list_settled_series_clamps_zero_limit_to_make_progress() {
        SETTLEMENT_PLANS.with(|m| m.borrow_mut().clear());
        for id in ["s1", "s2", "s3"] {
            seed_settled(id, BalanceDomain::Settlement);
        }

        // limit = 0 is clamped to 1: returns a single id plus a cursor rather
        // than an empty page that would strand the caller.
        let page = list_settled_series(ListSettledSeriesParams {
            limit: Some(0),
            ..Default::default()
        });
        assert_eq!(page.items, vec![SeriesId::from("s1".to_owned())]);
        assert_eq!(page.next_cursor, Some(SeriesId::from("s1".to_owned())));

        SETTLEMENT_PLANS.with(|m| m.borrow_mut().clear());
    }

    #[test]
    fn pending_settlement_params_selects_only_unfinalised_plans() {
        use crate::api::settlement::api::pending_settlement_params;

        SETTLEMENT_PLANS.with(|m| m.borrow_mut().clear());

        let plan = |id: &str, status: PlanStatus| SettlementPlan {
            series_id: SeriesId::from(id.to_owned()),
            settlement: SettlementInput::Price(Price::new(1, 0)),
            oracle_source: "oracle".to_owned(),
            fee_usd: 0,
            insurance_fee_usd: 0,
            positions: vec![],
            accounting_cursor: 0,
            accounting_applied: false,
            status,
            idempotency_ns: 1_700_000_000_000_000_000_u64.into(),
            balance_domain: BalanceDomain::Settlement,
            defaults_cursor: None,
            fees_credited: None,
        };

        SETTLEMENT_PLANS.with(|m| {
            let mut m = m.borrow_mut();
            m.insert(
                "planned".to_owned().into(),
                plan("planned", PlanStatus::Planned),
            );
            m.insert(
                "executing".to_owned().into(),
                plan("executing", PlanStatus::Executing),
            );
            m.insert(
                "finalised".to_owned().into(),
                plan("finalised", PlanStatus::Finalised),
            );
        });

        let mut ids: Vec<SeriesId> = pending_settlement_params()
            .into_iter()
            .map(|p| p.series_id)
            .collect();
        ids.sort();

        // Planned and Executing plans are re-driven; Finalised is skipped.
        assert_eq!(
            ids,
            vec![
                SeriesId::from("executing".to_owned()),
                SeriesId::from("planned".to_owned()),
            ]
        );

        SETTLEMENT_PLANS.with(|m| m.borrow_mut().clear());
    }
}
