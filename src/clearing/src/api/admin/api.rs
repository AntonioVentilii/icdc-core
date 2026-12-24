use core::time::Duration;
use std::collections::BTreeMap;

use candid::{Nat, Principal};
use ic_cdk::api::{is_controller, msg_caller, trap};
use ic_cdk_macros::{query, update};
use ic_cdk_timers::{set_timer, set_timer_interval};
use shared::types::{
    AllowedBalanceDomains, Asset, AssetId, AssetMetrics, BalanceDomain, CollateralAssetConfig,
    DecimalValue, DomainPolicy,
};

use super::{
    errors::{
        AdminCancelLimitOrdersError, CancelFundWithdrawalError, RefreshIcrcAssetMetadataError,
        RegisterIcrcAssetError, UpdateAssetPriceError, UpdateCollateralAllowedDomainsError,
        WithdrawFundError,
    },
    params::{
        AdminCancelLimitOrdersParams, CancelFundWithdrawalParams, FundType, ReassignAccountParams,
        RefreshIcrcAssetMetadataParams, RegisterIcrcAssetParams, UpdateAssetMetricsParams,
        UpdateAssetPriceParams, UpdateCollateralAllowedDomainsParams, UpdateCollateralAssetParams,
        UpdateDomainPolicyParams, WithdrawFundParams,
    },
    results::{
        AdminCancelLimitOrdersResult, CancelFundWithdrawalResult, GetFundsResult,
        ReassignAccountResult, RefreshIcrcAssetMetadataResult, RegisterIcrcAssetResult,
        StalledWithdrawals, UpdateAssetPriceResult, UpdateCollateralAllowedDomainsResult,
        WithdrawFundResult,
    },
};
use crate::{
    account::reassignment::{reassign_account, ReassignmentGuard},
    api::collateral::api::{resume_due_collateral_withdrawals, stalled_collateral_withdrawals},
    assets::{
        asset::handler::{get_handler, AssetHandler},
        reconcile::{drive_transfer, reconcile_transfer, TransferOutcome, TransferRoute},
    },
    guards::{caller_is_controller, caller_is_not_anonymous},
    memory::{
        ASSET_METRICS, COLLATERAL_ASSETS, CONFIG, DOMAIN_POLICIES, EQUITY_READERS,
        FUND_WITHDRAWAL_PLANS, REGISTRY_CANISTER, RISK_STATE, TREASURY,
    },
    trade::orders::cancel_resting_orders,
    types::{
        account::AssetAccount,
        errors::{AmountOverflow, CommonError},
        payment::PaymentReceipt,
        plans::{
            is_stalled, retry_decision, FundWithdrawalPlan, FundWithdrawalPlanParams, PlanStatus,
            RetryDecision, TransferPlan as _, TRANSFER_RETRY_BASE_DELAY_NS,
        },
        state::Config,
        user::User,
    },
    utils::{
        amounts::add,
        operation_guard::{OperationGuard, OperationKey},
        registry,
        system::{now_ns, RESUME_STAGGER_STEP},
        vusd::{is_internal_asset, is_internal_ledger},
    },
};

/// Returns the principal of the Series Registry canister.
#[query(guard = "caller_is_controller")]
#[must_use]
pub fn get_registry_canister() -> Principal {
    REGISTRY_CANISTER.with(|r| *r.borrow())
}

/// Sets the principal of the Series Registry canister.
///
/// This principal is used to discover and validate derivative series.
/// This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
pub fn set_registry_canister(registry: Principal) {
    REGISTRY_CANISTER.with(|r| {
        *r.borrow_mut() = registry;
    });
}

/// Returns the current global configuration of the Clearing canister.
#[query(guard = "caller_is_controller")]
#[must_use]
pub fn config() -> Config {
    CONFIG.with(|c| c.borrow().clone())
}

/// Updates the global configuration for the Clearing canister.
///
/// Immutable properties like `internal_ledger_id` and `version` are preserved from the existing
/// state. This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
pub fn update_config(config: Config) {
    CONFIG.with(|c| {
        let mut new_config = config;
        let current = c.borrow();
        new_config.internal_ledger = current.internal_ledger.clone();
        new_config.version = current.version;
        drop(current);
        *c.borrow_mut() = new_config;
    });
}

/// Returns the current balances of the Treasury. The default fund is read through
/// `get_default_fund`.
///
/// This method is gated to canister controllers.
#[query(guard = "caller_is_controller")]
#[must_use]
pub fn get_funds() -> GetFundsResult {
    GetFundsResult {
        treasury: TREASURY.with(|f| f.borrow().clone()),
    }
}

/// Withdraws assets from the Treasury to an external wallet.
///
/// The default fund, which took the place of the Insurance Fund, backs the default waterfall
/// and cannot be withdrawn: requests for it are rejected before any plan is created, and a plan
/// left over from before this rule can only be cancelled (which credits the Treasury).
///
/// This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
pub async fn withdraw_fund(params: WithdrawFundParams) -> WithdrawFundResult {
    withdraw_fund_inner(params).await.into()
}

/// The body of [`withdraw_fund`], shared with the automatic resume of fund
/// withdrawal plans ([`resume_due_withdrawals`]); the caller is authorised.
async fn withdraw_fund_inner(params: WithdrawFundParams) -> Result<Nat, WithdrawFundError> {
    let WithdrawFundParams {
        request_id,
        fund_type,
        asset_id,
        amount,
        to,
    } = params;

    ensure_fund_withdrawable(fund_type)?;

    let _operation = OperationGuard::acquire(OperationKey::FundWithdrawal {
        request_id: request_id.clone(),
    })?;

    // A deducted plan pays out in the asset pinned when it was deducted, so a
    // resend reaches the ledger that can deduplicate an earlier attempt even
    // if the asset's configuration changed since.
    let pinned_asset = FUND_WITHDRAWAL_PLANS.with(|plans| {
        plans
            .borrow()
            .get(&request_id)
            .and_then(|plan| plan.asset.clone())
    });
    let asset = match pinned_asset {
        Some(asset) => asset,
        None => COLLATERAL_ASSETS.with(|assets| {
            assets
                .borrow()
                .get(&asset_id)
                .map(|config| config.asset.clone())
                .ok_or(WithdrawFundError::TransferFailed(
                    "Unsupported asset".to_owned(),
                ))
        })?,
    };

    // ---------- Phase A: Build or resume plan ----------
    let mut plan = FundWithdrawalPlan::get_or_create(FundWithdrawalPlanParams {
        request_id: request_id.clone(),
        fund_type,
        asset_id: asset_id.clone(),
        amount,
        to,
    });

    // The stored plan, not the incoming request, decides what may be
    // withdrawn: a pre-upgrade insurance plan cannot be resumed under a
    // different fund type, and a retry cannot change asset, amount or
    // recipient of the plan it resumes.
    ensure_fund_withdrawable(plan.fund_type)?;
    ensure_retry_matches_plan(&plan, fund_type, &asset_id, amount, to)?;

    if plan.status == PlanStatus::Finalised {
        return plan
            .receipt
            .map(|r| r.block_index())
            .ok_or(WithdrawFundError::TransferFailed(
                "No receipt found".to_owned(),
            ));
    }

    // ---------- Phase B: Deduct fund balance (internal) ----------
    if plan.status == PlanStatus::Planned {
        // A plan that deducts nothing has asked the ledger for nothing: it
        // ends here.
        if let Err(e) = deduct_fund_balance_impl(&asset_id, amount, fund_type) {
            FUND_WITHDRAWAL_PLANS.with(|m| m.borrow_mut().remove(&request_id));
            return Err(e);
        }

        plan.asset = Some(asset.clone());
        plan.status = PlanStatus::Executing;
        plan.store();
    }

    // ---------- Phase C: Execute ledger transfer ----------
    if plan.receipt.is_none() {
        let route = fund_transfer_route(&asset, &asset_id, to, amount);
        match drive_transfer(&mut plan, &route).await {
            TransferOutcome::Executed(block) => {
                plan.receipt = Some(PaymentReceipt::IcrcBlockIndex(Nat::from(block)));
                plan.status = PlanStatus::Finalised;
            }
            TransferOutcome::NotExecuted(e) => {
                // A fund balance that does not fit the refund keeps the plan and its
                // deduction: a later call sends the transfer again.
                if refund_fund(&plan).is_err() {
                    plan.store();
                    return Err(WithdrawFundError::Common(CommonError::MathOverflow));
                }
                FUND_WITHDRAWAL_PLANS.with(|m| m.borrow_mut().remove(&request_id));
                return Err(WithdrawFundError::TransferFailed(format!("{e:?}")));
            }
            TransferOutcome::Pending(reason) => {
                return Err(WithdrawFundError::TransferUnresolved(reason));
            }
        }
        plan.store();
    }

    plan.receipt
        .map(|receipt| receipt.block_index())
        .ok_or(WithdrawFundError::TransferFailed(
            "No receipt found".to_owned(),
        ))
}

/// The transfer of a fund withdrawal: from the canister's main account to
/// the recipient the plan names.
fn fund_transfer_route<'a>(
    asset: &'a Asset,
    asset_id: &'a AssetId,
    to: Principal,
    amount: u128,
) -> TransferRoute<'a> {
    TransferRoute {
        asset,
        asset_id,
        spender: None,
        from: AssetAccount::CanisterMain,
        to: AssetAccount::external_principal(to),
        amount,
    }
}

/// The request ids of every Treasury withdrawal whose transfer has not
/// landed and whose backoff has elapsed at `now`.
pub(crate) fn fund_withdrawals_due_for_retry(now: u64) -> Vec<String> {
    FUND_WITHDRAWAL_PLANS.with(|plans| {
        plans
            .borrow()
            .values()
            .filter(|plan| {
                is_fund_awaiting_transfer(plan)
                    && retry_decision(plan.transfer_retry.as_ref(), now) == RetryDecision::Due
            })
            .map(|plan| plan.request_id.clone())
            .collect()
    })
}

/// Resends the transfer of the fund withdrawal `request_id` if it still awaits
/// one.
///
/// As for collateral, the check runs when the timer fires: a controller call
/// in between may have paid it out, ended it with the fund refunded, or
/// cancelled it, and resending then would deduct and send a withdrawal nobody
/// asked for. Nothing awaits between the check and the deduction phase of the
/// shared body.
async fn resend_fund_withdrawal(request_id: String) {
    let params = FUND_WITHDRAWAL_PLANS.with(|plans| {
        plans
            .borrow()
            .get(&request_id)
            .filter(|plan| is_fund_awaiting_transfer(plan))
            .map(|plan| WithdrawFundParams {
                request_id: plan.request_id.clone(),
                fund_type: plan.fund_type,
                asset_id: plan.asset_id.clone(),
                amount: plan.amount,
                to: plan.to,
            })
    });
    if let Some(params) = params {
        // The outcome is already booked on the plan; a failure is retried on a
        // later sweep or left to an operator.
        let _ = withdraw_fund_inner(params).await;
    }
}

/// Fund withdrawal plans whose transfer is still unresolved after so many
/// passes that an operator should look at them ([`is_stalled`]).
fn stalled_fund_withdrawals() -> Vec<FundWithdrawalPlan> {
    FUND_WITHDRAWAL_PLANS.with(|plans| {
        plans
            .borrow()
            .values()
            .filter(|plan| {
                is_fund_awaiting_transfer(plan) && is_stalled(plan.transfer_retry.as_ref())
            })
            .cloned()
            .collect()
    })
}

/// Deducted and not paid out. Insurance plans left from before the fund was
/// locked are excluded: `withdraw_fund` refuses them, only a cancel clears them.
fn is_fund_awaiting_transfer(plan: &FundWithdrawalPlan) -> bool {
    plan.status == PlanStatus::Executing
        && plan.receipt.is_none()
        && ensure_fund_withdrawable(plan.fund_type).is_ok()
}

/// Resends every withdrawal transfer, of collateral or of the Treasury, that
/// is due for retry, one staggered timer each.
///
/// Called from `post_upgrade`, since an upgrade drops the calls that were
/// awaiting a transfer, and by the heartbeat. A pass is safe: it first looks
/// the transfer up in the ledger's history, then resends it unchanged, so a
/// transfer that already landed comes back as a duplicate, and the operation
/// guard keeps a pass from running alongside an owner's call on the same plan.
pub(crate) fn resume_due_withdrawals() {
    let now = now_ns();
    resume_due_collateral_withdrawals(now);
    for (slot, request_id) in (1_u32..).zip(fund_withdrawals_due_for_retry(now)) {
        set_timer(
            RESUME_STAGGER_STEP * slot,
            resend_fund_withdrawal(request_id),
        );
    }
}

/// Arms the periodic sweep that resends due withdrawal transfers. Must be
/// armed from both `init` and `post_upgrade`: interval timers do not survive
/// an upgrade.
pub(crate) fn start_withdrawal_heartbeat() {
    set_timer_interval(
        Duration::from_nanos(TRANSFER_RETRY_BASE_DELAY_NS),
        || async {
            resume_due_withdrawals();
        },
    );
}

/// Withdrawal plans, of collateral and of the Treasury, whose transfer is
/// still unresolved after many passes. Each is still retried, and each says on
/// its trace why it is pending; an operator looks at the ledger it names.
///
/// This method is gated to canister controllers.
#[query(guard = "caller_is_controller")]
#[must_use]
pub fn list_stalled_withdrawals() -> StalledWithdrawals {
    StalledWithdrawals {
        collateral: stalled_collateral_withdrawals(),
        funds: stalled_fund_withdrawals(),
    }
}

/// Credits a deducted fund withdrawal back to the Treasury. A plan saved for the insurance fund
/// is credited there too: the default fund that took its place is kept per balance domain, and
/// such a plan does not say which domain it took from.
///
/// # Errors
/// [`AmountOverflow`] when the Treasury's balance with the refund does not fit; nothing is
/// credited.
fn refund_fund(plan: &FundWithdrawalPlan) -> Result<(), AmountOverflow> {
    TREASURY.with(|f| {
        let mut f = f.borrow_mut();
        let refunded = add(f.get(&plan.asset_id).copied().unwrap_or(0), plan.amount)?;
        f.insert(plan.asset_id.clone(), refunded);
        Ok(())
    })
}

/// Cancels a fund withdrawal that was not paid and gives its amount back to
/// the fund.
///
/// A plan that never sent a transfer is cancelled at once. One that did is
/// first looked up in the ledger's history, without sending anything: found,
/// it is recorded as paid and the cancel is refused with the block; proven
/// not to have happened (the ledger no longer accepts it and its history does
/// not hold it), the fund is refunded; otherwise the cancel is refused and
/// nothing changes.
///
/// This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
pub async fn cancel_fund_withdrawal(
    params: CancelFundWithdrawalParams,
) -> CancelFundWithdrawalResult {
    cancel_fund_withdrawal_inner(params.request_id).await.into()
}

async fn cancel_fund_withdrawal_inner(request_id: String) -> Result<(), CancelFundWithdrawalError> {
    // A `withdraw_fund` suspended at its transfer may still land it, so the
    // plan cannot be refunded until that call has returned.
    let _operation = OperationGuard::acquire(OperationKey::FundWithdrawal {
        request_id: request_id.clone(),
    })?;

    let Some(mut plan) = cancel_without_ledger(&request_id)? else {
        return Ok(());
    };

    let asset = match &plan.asset {
        Some(asset) => asset.clone(),
        None => COLLATERAL_ASSETS.with(|assets| {
            assets
                .borrow()
                .get(&plan.asset_id)
                .map(|config| config.asset.clone())
                .ok_or(CancelFundWithdrawalError::AssetNotFound)
        })?,
    };

    let asset_id = plan.asset_id.clone();
    let route = fund_transfer_route(&asset, &asset_id, plan.to, plan.amount);
    match reconcile_transfer(&mut plan, &route).await {
        TransferOutcome::Executed(block) => {
            let block_index = Nat::from(block);
            plan.receipt = Some(PaymentReceipt::IcrcBlockIndex(block_index.clone()));
            plan.status = PlanStatus::Finalised;
            plan.store();
            Err(CancelFundWithdrawalError::AlreadyPaid { block_index })
        }
        TransferOutcome::NotExecuted(_) => {
            // A refund that does not fit is refused, and the plan stays with its deduction.
            if let Err(overflow) = refund_fund(&plan) {
                plan.store();
                return Err(overflow.into());
            }
            FUND_WITHDRAWAL_PLANS.with(|m| m.borrow_mut().remove(&request_id));
            Ok(())
        }
        TransferOutcome::Pending(reason) => {
            Err(CancelFundWithdrawalError::TransferUnresolved(reason))
        }
    }
}

/// Cancels the plan `request_id` when that needs no look at the ledger, and
/// returns `None`; returns the plan when only the ledger's history can say
/// whether its transfer happened.
///
/// A `Planned` plan never deducted anything (deduction and the move to
/// `Executing` happen together), so it is dropped without a refund. An
/// `Executing` plan with no attempt left uncertain never reached the ledger,
/// so its deduction is refunded.
fn cancel_without_ledger(
    request_id: &String,
) -> Result<Option<FundWithdrawalPlan>, CancelFundWithdrawalError> {
    let mut plan = FUND_WITHDRAWAL_PLANS
        .with(|m| m.borrow().get(request_id).cloned())
        .ok_or(CancelFundWithdrawalError::PlanNotFound)?;

    if plan.receipt.is_some() || plan.status == PlanStatus::Finalised {
        return Err(CancelFundWithdrawalError::InvalidPlanStatus);
    }
    if plan.status == PlanStatus::Executing {
        if plan.transfer_state().is_unresolved() {
            return Ok(Some(plan));
        }
        // A refund that does not fit is refused, and the plan stays with its deduction.
        refund_fund(&plan)?;
    }
    FUND_WITHDRAWAL_PLANS.with(|m| m.borrow_mut().remove(request_id));
    Ok(None)
}

/// Adds or updates a collateral asset configuration.
///
/// This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
pub fn update_collateral_asset(params: UpdateCollateralAssetParams) {
    let config = params.config;

    // Enforce ICRC registration policy: ICRC assets MUST be registered via register_icrc_asset
    // to ensure metadata (symbol, decimals, fee) is fetched directly from the ledger.
    if matches!(config.asset, Asset::Icrc(_)) {
        trap(
            "ICRC assets must be registered via 'register_icrc_asset' to ensure metadata integrity",
        );
    }

    insert_collateral_asset_impl(config);
}

/// Adds or updates dynamic metrics for a collateral asset.
///
/// This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
pub fn update_asset_metrics(params: UpdateAssetMetricsParams) {
    insert_asset_metrics_impl(params.asset_id, params.metrics);
}

/// Automatically registers an ICRC asset by fetching its metadata from the ledger.
///
/// This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
pub async fn register_icrc_asset(params: RegisterIcrcAssetParams) -> RegisterIcrcAssetResult {
    let res: Result<(), RegisterIcrcAssetError> = (async {
        let RegisterIcrcAssetParams {
            asset_id,
            ledger_id,
            haircut_bps,
            oracle_id,
            is_enabled,
            allowed_balance_domains,
        } = params;

        let allowed_balance_domains = Vec::from(
            AllowedBalanceDomains::try_from(allowed_balance_domains)
                .map_err(|_| RegisterIcrcAssetError::InvalidAllowedBalanceDomains)?,
        );

        let asset = Asset::Icrc(ledger_id);

        if is_internal_ledger(&ledger_id) {
            return Err(RegisterIcrcAssetError::VusdCannotBeCollateral);
        }

        let exists = COLLATERAL_ASSETS.with(|assets| assets.borrow().contains_key(&asset_id))
            || is_internal_asset(&asset_id);

        if exists {
            return Err(RegisterIcrcAssetError::AssetAlreadyExists);
        }

        let handler = get_handler(&asset)
            .map_err(|e| RegisterIcrcAssetError::Common(CommonError::Internal(format!("{e:?}"))))?;

        let AssetHandler::Icrc(icrc_handler) = &handler else {
            return Err(RegisterIcrcAssetError::Common(CommonError::Internal(
                "Expected ICRC handler".to_owned(),
            )));
        };

        let metadata = icrc_handler
            .get_metadata(&asset)
            .await
            .map_err(|e| RegisterIcrcAssetError::Common(CommonError::Internal(format!("{e:?}"))))?;

        let config = CollateralAssetConfig {
            asset_id: asset_id.clone(),
            asset,
            symbol: metadata.symbol,
            decimals: metadata.decimals,
            is_enabled,
            oracle_id,
            allowed_balance_domains,
        };

        // If it exists, preserve the current price; otherwise start at 0
        let current_price = ASSET_METRICS.with(|m| {
            m.borrow()
                .get(&asset_id)
                .map(|metrics| metrics.price_usd.clone())
                .unwrap_or_default()
        });

        let metrics = AssetMetrics {
            price_usd: current_price,
            latest_transfer_fee: Some(metadata.fee),
            haircut_bps,
            insurance_fee_ratio: None,
            protocol_fee_ratio: None,
            last_updated_ns: Some(now_ns()),
        };

        upsert_asset_state_impl(config, metrics);

        Ok(())
    })
    .await;

    res.into()
}

fn upsert_asset_state_impl(config: CollateralAssetConfig, metrics: AssetMetrics) {
    let asset_id = config.asset_id.clone();

    insert_collateral_asset_impl(config);

    insert_asset_metrics_impl(asset_id, metrics);
}

/// Refreshes the metadata (decimals, fee, symbol) of an already registered ICRC asset.
///
/// This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
pub async fn refresh_icrc_asset_metadata(
    params: RefreshIcrcAssetMetadataParams,
) -> RefreshIcrcAssetMetadataResult {
    let res: Result<(), RefreshIcrcAssetMetadataError> = (async {
        let RefreshIcrcAssetMetadataParams { asset_id } = params;

        let mut config = COLLATERAL_ASSETS
            .with(|assets| assets.borrow().get(&asset_id).cloned())
            .ok_or(RefreshIcrcAssetMetadataError::AssetNotFound)?;

        if !matches!(config.asset, Asset::Icrc(_)) {
            return Err(RefreshIcrcAssetMetadataError::NotAnIcrcAsset);
        }

        let handler = get_handler(&config.asset).map_err(|e| {
            RefreshIcrcAssetMetadataError::Common(CommonError::Internal(format!("{e:?}")))
        })?;

        let AssetHandler::Icrc(icrc_handler) = &handler else {
            return Err(RefreshIcrcAssetMetadataError::Common(
                CommonError::Internal("Expected ICRC handler".to_owned()),
            ));
        };

        let metadata = icrc_handler
            .get_metadata(&config.asset)
            .await
            .map_err(|e| {
                RefreshIcrcAssetMetadataError::Common(CommonError::Internal(format!("{e:?}")))
            })?;

        config.symbol = metadata.symbol;
        config.decimals = metadata.decimals;

        insert_collateral_asset_impl(config);

        ASSET_METRICS.with(|m| {
            if let Some(metrics) = m.borrow_mut().get_mut(&asset_id) {
                metrics.latest_transfer_fee = Some(metadata.fee);
                metrics.last_updated_ns = Some(now_ns());
            }
        });

        Ok(())
    })
    .await;

    res.into()
}

fn insert_collateral_asset_impl(config: CollateralAssetConfig) {
    COLLATERAL_ASSETS.with(|assets| {
        assets.borrow_mut().insert(config.asset_id.clone(), config);
    });
}

fn insert_asset_metrics_impl(asset_id: AssetId, metrics: AssetMetrics) {
    ASSET_METRICS.with(|assets| {
        assets.borrow_mut().insert(asset_id, metrics);
    });
}

/// Updates the price of an asset.
///
/// This method can be called by canister controllers or authorized oracles. It is rejected for an
/// asset priced by a risk index (`get_index`) once that index has a value.
#[update(guard = "caller_is_not_anonymous")]
pub async fn update_asset_price(params: UpdateAssetPriceParams) -> UpdateAssetPriceResult {
    update_asset_price_impl(params).await.into()
}

async fn update_asset_price_impl(
    params: UpdateAssetPriceParams,
) -> Result<(), UpdateAssetPriceError> {
    let caller = msg_caller();

    let asset_config = COLLATERAL_ASSETS
        .with(|assets| assets.borrow().get(&params.asset_id).cloned())
        .ok_or(UpdateAssetPriceError::AssetNotFound)?;

    if RISK_STATE.with(|s| s.borrow().is_priced_by_index(&params.asset_id)) {
        return Err(UpdateAssetPriceError::PricedByIndex);
    }

    if !is_controller(&caller) {
        let oracle_id = asset_config
            .oracle_id
            .ok_or(UpdateAssetPriceError::OracleNotConfigured)?;
        let registry_canister = REGISTRY_CANISTER.with(|r| *r.borrow());
        if registry_canister == Principal::anonymous() {
            return Err(UpdateAssetPriceError::Common(CommonError::RegistryNotSet));
        }

        match registry::is_oracle_authorized(registry_canister, oracle_id, caller).await {
            Ok(true) => {}
            Ok(false) => {
                return Err(UpdateAssetPriceError::Common(CommonError::Unauthorized));
            }
            Err(e) => return Err(UpdateAssetPriceError::Common(e)),
        }
    }

    write_oracle_price(&params.asset_id, &params.price.decimal, now_ns())
}

/// Writes an oracle price, unless an index has started pricing the asset meanwhile: the
/// authorization above awaits the registry, and the index timer may have run during that call.
fn write_oracle_price(
    asset_id: &AssetId,
    price: &DecimalValue,
    now: u64,
) -> Result<(), UpdateAssetPriceError> {
    if RISK_STATE.with(|s| s.borrow().is_priced_by_index(asset_id)) {
        return Err(UpdateAssetPriceError::PricedByIndex);
    }
    ASSET_METRICS.with(|m| {
        let mut m = m.borrow_mut();
        if let Some(metrics) = m.get_mut(asset_id) {
            metrics.price_usd = price.clone();
            metrics.last_updated_ns = Some(now);
            Ok(())
        } else {
            Err(UpdateAssetPriceError::AssetMetricsNotInitialized)
        }
    })
}

/// Returns the current domain policies for all configured domains.
///
/// This method is gated to canister controllers.
#[query(guard = "caller_is_controller")]
#[must_use]
pub fn get_domain_policies() -> BTreeMap<BalanceDomain, DomainPolicy> {
    DOMAIN_POLICIES.with(|p| p.borrow().clone())
}

/// Adds or updates the policy for a specific balance domain.
///
/// This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
pub fn update_domain_policy(params: UpdateDomainPolicyParams) {
    DOMAIN_POLICIES.with(|p| {
        p.borrow_mut().insert(params.domain, params.policy);
    });
}

/// Returns the principals allowed to call `aggregate_total_equity`, besides the
/// controllers.
///
/// This method is gated to canister controllers.
#[query(guard = "caller_is_controller")]
#[must_use]
pub fn get_equity_readers() -> Vec<Principal> {
    EQUITY_READERS.with(|readers| readers.borrow().iter().copied().collect())
}

/// Replaces the principals allowed to call `aggregate_total_equity`, which reads
/// other principals' equity. An empty list leaves it to the controllers alone.
///
/// This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
pub fn set_equity_readers(readers: Vec<Principal>) {
    EQUITY_READERS.with(|stored| *stored.borrow_mut() = readers.into_iter().collect());
}

/// Updates which balance domains may hold this collateral asset (deposits and withdrawals).
///
/// This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
#[must_use]
pub fn update_collateral_allowed_domains(
    params: UpdateCollateralAllowedDomainsParams,
) -> UpdateCollateralAllowedDomainsResult {
    let res: Result<(), UpdateCollateralAllowedDomainsError> = (|| {
        let allowed_balance_domains = Vec::from(
            AllowedBalanceDomains::try_from(params.allowed_balance_domains)
                .map_err(|_| UpdateCollateralAllowedDomainsError::InvalidAllowedBalanceDomains)?,
        );

        COLLATERAL_ASSETS.with(|assets| {
            let mut assets = assets.borrow_mut();
            let config = assets
                .get_mut(&params.asset_id)
                .ok_or(UpdateCollateralAllowedDomainsError::AssetNotFound)?;
            config.allowed_balance_domains = allowed_balance_domains;
            Ok(())
        })
    })();

    res.into()
}

/// Reassigns the entire clearing account of `old_owner` to `new_owner`.
///
/// Moves the full [`AccountState`](crate::types::margin::AccountState) (collateral
/// balances across all assets and balance domains, internal cash balances (USD), and
/// reserved margins per domain), every open position keyed by the old principal, and
/// the on-ledger custody funds held in the old principal's derived subaccounts. The
/// generic use case is an account-ownership handover, e.g. a custodial key rotation
/// where an operator starts signing for the same logical account with a newly derived
/// principal.
///
/// The historical event log (and the leaderboard / accuracy projections derived
/// from it) is left untouched: it is an audit trail of what happened under the old
/// principal. Finalised plans likewise stay under their original keys as records.
///
/// See [`crate::account::reassignment`] for the guard rails, the ordering
/// guarantee, and how an interrupted reassignment is resumed.
///
/// This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
pub async fn admin_reassign_account(params: ReassignAccountParams) -> ReassignAccountResult {
    let ReassignAccountParams {
        reassignment_id,
        old_owner,
        new_owner,
    } = params;

    reassign_account(reassignment_id, old_owner.into(), new_owner.into())
        .await
        .into()
}

/// Cancels the resting limit orders of `owner`, on one series or on all of
/// them, and releases the margin they reserved.
///
/// The owner cancels its own orders with `cancel_limit_order`; this is the
/// path for when it cannot, for example an account being moved away from a
/// key nobody holds any more, whose orders would otherwise block
/// `admin_reassign_account` forever. It touches only the order book and the
/// reserved margin: balances and positions stay as they are.
///
/// Returns the number of orders cancelled. Running it again cancels nothing
/// and returns `0`.
///
/// # Errors
///
/// - `AnonymousOwner`: `owner` is the anonymous principal.
/// - `AccountUnderReassignment`: a reassignment touching `owner` has not finalised.
///
/// This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
#[must_use]
pub fn admin_cancel_limit_orders(
    params: AdminCancelLimitOrdersParams,
) -> AdminCancelLimitOrdersResult {
    admin_cancel_limit_orders_impl(params).into()
}

fn admin_cancel_limit_orders_impl(
    params: AdminCancelLimitOrdersParams,
) -> Result<u64, AdminCancelLimitOrdersError> {
    let AdminCancelLimitOrdersParams { owner, series_id } = params;

    if owner == Principal::anonymous() {
        return Err(AdminCancelLimitOrdersError::AnonymousOwner);
    }

    let owner: User = owner.into();
    ReassignmentGuard::acquire(owner)?;

    let cancelled = cancel_resting_orders(|order| {
        order.creator == owner
            && series_id
                .as_ref()
                .is_none_or(|series_id| &order.series_id == series_id)
    });

    Ok(cancelled.len() as u64)
}

/// Only the Treasury can be withdrawn; the default fund, which took the place of the Insurance
/// Fund, is drawn exclusively by the default waterfall.
pub(crate) fn ensure_fund_withdrawable(fund_type: FundType) -> Result<(), WithdrawFundError> {
    match fund_type {
        FundType::Treasury => Ok(()),
        FundType::Insurance => Err(WithdrawFundError::InsuranceFundLocked),
    }
}

pub(crate) fn ensure_retry_matches_plan(
    plan: &FundWithdrawalPlan,
    fund_type: FundType,
    asset_id: &AssetId,
    amount: u128,
    to: Principal,
) -> Result<(), WithdrawFundError> {
    if plan.fund_type == fund_type
        && &plan.asset_id == asset_id
        && plan.amount == amount
        && plan.to == to
    {
        Ok(())
    } else {
        Err(WithdrawFundError::TransferFailed(format!(
            "request_id {} is already used by a plan with different parameters",
            plan.request_id
        )))
    }
}

pub(crate) fn deduct_fund_balance_impl(
    asset_id: &AssetId,
    amount: u128,
    fund_type: FundType,
) -> Result<(), WithdrawFundError> {
    ensure_fund_withdrawable(fund_type)?;

    TREASURY.with(|f| {
        let mut f = f.borrow_mut();
        let current = f.get(asset_id).copied().unwrap_or(0);
        if current < amount {
            return Err(WithdrawFundError::InsufficientFunds);
        }
        f.insert(asset_id.clone(), current - amount);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use candid::{Nat, Principal};
    use shared::{
        constants::MINUTE_NS,
        types::{AssetId, AssetMetrics, DecimalValue},
    };

    use crate::{
        api::admin::{
            api::{
                cancel_without_ledger, deduct_fund_balance_impl, ensure_fund_withdrawable,
                ensure_retry_matches_plan, fund_withdrawals_due_for_retry, refund_fund,
                write_oracle_price,
            },
            errors::{CancelFundWithdrawalError, UpdateAssetPriceError, WithdrawFundError},
            params::FundType,
        },
        memory::{ASSET_METRICS, FUND_WITHDRAWAL_PLANS, RISK_STATE, TREASURY},
        risk::{
            fixed::Fixed,
            index::{IndexParams, IndexValue},
            state::{RiskState, UnderlyingParamsInput},
        },
        types::{
            payment::PaymentReceipt,
            plans::{FundWithdrawalPlan, PlanStatus},
        },
    };

    /// An oracle price that arrives after the index started pricing the asset (the index timer
    /// ran while the oracle's authorization was awaited) is refused and leaves the price as is.
    #[test]
    fn an_oracle_price_is_refused_once_an_index_prices_the_asset() {
        let indexed = AssetId::from("ckBTC".to_owned());
        let other = AssetId::from("ckETH".to_owned());
        let metrics = AssetMetrics {
            price_usd: DecimalValue::new(1, 0),
            haircut_bps: 0,
            latest_transfer_fee: None,
            insurance_fee_ratio: None,
            protocol_fee_ratio: None,
            last_updated_ns: None,
        };
        ASSET_METRICS.with(|m| {
            let mut m = m.borrow_mut();
            m.insert(indexed.clone(), metrics.clone());
            m.insert(other.clone(), metrics);
        });
        let admin = Principal::from_slice(&[1]);
        let mut state = RiskState::default();
        state
            .set_underlying_params(
                "BTC",
                UnderlyingParamsInput {
                    lambda: Fixed::from_raw(940_000_000_000),
                    weekend_weight: Fixed::ONE,
                    floor_ratio: Fixed::from_raw(750_000_000_000),
                    mpor_days: 5,
                    oracle_asset_id: Some(indexed.clone()),
                },
                admin,
                0,
            )
            .unwrap();
        state
            .set_index_params(
                "BTC",
                IndexParams {
                    xrc_symbol: "BTC".to_owned(),
                    min_sources: 1,
                    jump_limit: Fixed::from_raw(100_000_000_000),
                    stale_after_ns: 15 * MINUTE_NS,
                },
                admin,
                0,
            )
            .unwrap();
        state.record_index_rate(
            "BTC",
            0,
            Ok(IndexValue {
                price: Fixed::from_int(100_000),
                observed_at_ns: MINUTE_NS,
                sources: 5,
            }),
            admin,
            MINUTE_NS,
        );
        RISK_STATE.with(|s| *s.borrow_mut() = state);

        let price = DecimalValue::new(95_000, 0);
        assert!(matches!(
            write_oracle_price(&indexed, &price, MINUTE_NS),
            Err(UpdateAssetPriceError::PricedByIndex)
        ));
        assert!(write_oracle_price(&other, &price, MINUTE_NS).is_ok());
        ASSET_METRICS.with(|m| {
            let m = m.borrow();
            assert_eq!(m[&indexed].price_usd, DecimalValue::new(1, 0));
            assert_eq!(m[&other].price_usd, price);
        });
    }

    fn plan(request_id: &str, fund_type: FundType, status: PlanStatus) -> FundWithdrawalPlan {
        FundWithdrawalPlan {
            request_id: request_id.to_owned(),
            fund_type,
            asset_id: AssetId::from("vUSD".to_owned()),
            amount: 10_000,
            to: Principal::from_slice(&[7]),
            status,
            idempotency_ns: 0_u64.into(),
            receipt: None,
            uncertain_attempts: Some(0),
            transfer_retry: None,
            asset: None,
            trace: None,
        }
    }

    #[test]
    fn stored_insurance_plan_cannot_be_resumed_under_another_fund_type() {
        // A pre-upgrade insurance plan left `Executing`: a retry sent as
        // Treasury with the same request_id must not resume it.
        let stored = plan("legacy", FundType::Insurance, PlanStatus::Executing);

        assert!(matches!(
            ensure_fund_withdrawable(stored.fund_type),
            Err(WithdrawFundError::InsuranceFundLocked)
        ));
        assert!(ensure_retry_matches_plan(
            &stored,
            FundType::Treasury,
            &stored.asset_id,
            stored.amount,
            stored.to
        )
        .is_err());
    }

    #[test]
    fn retry_cannot_change_amount_or_recipient() {
        let stored = plan("t1", FundType::Treasury, PlanStatus::Executing);
        let asset = stored.asset_id.clone();

        assert!(
            ensure_retry_matches_plan(&stored, FundType::Treasury, &asset, 10_000, stored.to)
                .is_ok()
        );
        assert!(
            ensure_retry_matches_plan(&stored, FundType::Treasury, &asset, 99_000, stored.to)
                .is_err()
        );
        assert!(ensure_retry_matches_plan(
            &stored,
            FundType::Treasury,
            &asset,
            10_000,
            Principal::from_slice(&[8])
        )
        .is_err());
    }

    #[test]
    fn cancel_drops_stale_planned_insurance_plan_without_refund() {
        let asset_id = AssetId::from("vUSD".to_owned());
        TREASURY.with(|f| {
            let mut f = f.borrow_mut();
            f.clear();
            f.insert(asset_id.clone(), 100_000);
        });
        FUND_WITHDRAWAL_PLANS.with(|m| {
            m.borrow_mut().insert(
                "stale".to_owned(),
                plan("stale", FundType::Insurance, PlanStatus::Planned),
            );
        });

        let res = cancel_without_ledger(&"stale".to_owned());

        assert!(matches!(res, Ok(None)));
        assert!(FUND_WITHDRAWAL_PLANS.with(|m| !m.borrow().contains_key("stale")));
        // Nothing was deducted when the plan was created, so nothing is refunded.
        TREASURY.with(|f| {
            assert_eq!(f.borrow().get(&asset_id).copied().unwrap(), 100_000);
        });
    }

    #[test]
    fn cancel_refunds_a_deducted_plan_that_never_reached_the_ledger() {
        let asset_id = AssetId::from("vUSD".to_owned());
        TREASURY.with(|f| {
            let mut f = f.borrow_mut();
            f.clear();
            f.insert(asset_id.clone(), 0);
        });
        FUND_WITHDRAWAL_PLANS.with(|m| {
            m.borrow_mut().insert(
                "unsent".to_owned(),
                plan("unsent", FundType::Treasury, PlanStatus::Executing),
            );
        });

        assert!(matches!(
            cancel_without_ledger(&"unsent".to_owned()),
            Ok(None)
        ));
        assert!(FUND_WITHDRAWAL_PLANS.with(|m| !m.borrow().contains_key("unsent")));
        TREASURY.with(|f| assert_eq!(f.borrow().get(&asset_id).copied().unwrap(), 10_000));

        // The plan is gone: a second cancel finds nothing to refund.
        assert!(matches!(
            cancel_without_ledger(&"unsent".to_owned()),
            Err(CancelFundWithdrawalError::PlanNotFound)
        ));
        TREASURY.with(|f| assert_eq!(f.borrow().get(&asset_id).copied().unwrap(), 10_000));
    }

    #[test]
    fn cancel_leaves_a_sent_transfer_to_the_ledger_history() {
        let asset_id = AssetId::from("vUSD".to_owned());
        TREASURY.with(|f| {
            let mut f = f.borrow_mut();
            f.clear();
            f.insert(asset_id.clone(), 0);
        });
        for (request_id, uncertain_attempts) in [("sent", Some(1)), ("legacy-history", None)] {
            let mut sent = plan(request_id, FundType::Treasury, PlanStatus::Executing);
            sent.uncertain_attempts = uncertain_attempts;
            FUND_WITHDRAWAL_PLANS.with(|m| m.borrow_mut().insert(request_id.to_owned(), sent));

            // Nothing is refunded and the plan stays: only the ledger can say
            // whether the transfer happened.
            assert!(matches!(
                cancel_without_ledger(&request_id.to_owned()),
                Ok(Some(_))
            ));
            assert!(FUND_WITHDRAWAL_PLANS.with(|m| m.borrow().contains_key(request_id)));
            TREASURY.with(|f| assert_eq!(f.borrow().get(&asset_id).copied().unwrap(), 0));
        }
    }

    #[test]
    fn cancel_refuses_a_paid_withdrawal() {
        let mut paid = plan("paid", FundType::Treasury, PlanStatus::Finalised);
        paid.receipt = Some(PaymentReceipt::IcrcBlockIndex(Nat::from(3_u8)));
        FUND_WITHDRAWAL_PLANS.with(|m| m.borrow_mut().insert("paid".to_owned(), paid));

        assert!(matches!(
            cancel_without_ledger(&"paid".to_owned()),
            Err(CancelFundWithdrawalError::InvalidPlanStatus)
        ));
        assert!(FUND_WITHDRAWAL_PLANS.with(|m| m.borrow().contains_key("paid")));
    }

    #[test]
    fn withdraw_fund_resilience_on_transfer_failure() {
        let asset_id = AssetId::from("vUSD".to_owned());
        let amount = 10_000; // $1

        // Initialize treasury with $10
        TREASURY.with(|f| {
            let mut f = f.borrow_mut();
            f.clear();
            f.insert(asset_id.clone(), 100_000);
        });

        // Step 1: Deduct
        let deduct_res = deduct_fund_balance_impl(&asset_id, amount, FundType::Treasury);
        assert!(deduct_res.is_ok());

        TREASURY.with(|f| {
            assert_eq!(f.borrow().get(&asset_id).copied().unwrap(), 90_000);
        });

        // Step 2: In the new implementation we deliberately DO NOT rollback
        // upon transfer error. The internal fund deduction stands and Phase B
        // is not retried.
        TREASURY.with(|f| {
            assert_eq!(f.borrow().get(&asset_id).copied().unwrap(), 90_000);
        });
    }

    #[test]
    fn only_deducted_unpaid_treasury_withdrawals_are_resent() {
        FUND_WITHDRAWAL_PLANS.with(|m| {
            let mut m = m.borrow_mut();
            m.clear();
            for stored in [
                plan("awaiting", FundType::Treasury, PlanStatus::Executing),
                plan(
                    "legacy-insurance",
                    FundType::Insurance,
                    PlanStatus::Executing,
                ),
                plan("not-deducted", FundType::Treasury, PlanStatus::Planned),
            ] {
                m.insert(stored.request_id.clone(), stored);
            }
        });

        let due = fund_withdrawals_due_for_retry(0);

        assert_eq!(due, vec!["awaiting".to_owned()]);
    }

    #[test]
    fn insurance_fund_cannot_be_withdrawn() {
        let asset_id = AssetId::from("vUSD".to_owned());

        TREASURY.with(|f| {
            let mut f = f.borrow_mut();
            f.clear();
            f.insert(asset_id.clone(), 100_000);
        });

        assert!(matches!(
            ensure_fund_withdrawable(FundType::Insurance),
            Err(WithdrawFundError::InsuranceFundLocked)
        ));

        // The internal deduction path rejects it too, and takes nothing from the Treasury in
        // its place.
        assert!(matches!(
            deduct_fund_balance_impl(&asset_id, 10_000, FundType::Insurance),
            Err(WithdrawFundError::InsuranceFundLocked)
        ));
        TREASURY.with(|f| {
            assert_eq!(f.borrow().get(&asset_id).copied().unwrap(), 100_000);
        });
    }

    #[test]
    fn a_saved_insurance_plan_is_refunded_to_the_treasury() {
        let asset_id = AssetId::from("vUSD".to_owned());
        TREASURY.with(|f| {
            let mut f = f.borrow_mut();
            f.clear();
            f.insert(asset_id.clone(), 100_000);
        });
        let stored = plan("legacy", FundType::Insurance, PlanStatus::Executing);

        refund_fund(&stored).unwrap();

        TREASURY.with(|f| {
            assert_eq!(
                f.borrow().get(&asset_id).copied().unwrap(),
                100_000 + stored.amount
            );
        });
    }

    #[test]
    fn treasury_remains_withdrawable() {
        assert!(ensure_fund_withdrawable(FundType::Treasury).is_ok());
    }

    #[test]
    fn withdraw_fund_insufficient_funds() {
        let asset_id = AssetId::from("vUSD".to_owned());
        let amount = 1_000_000; // $100

        // Initialize treasury with $10
        TREASURY.with(|f| {
            let mut f = f.borrow_mut();
            f.clear();
            f.insert(asset_id.clone(), 100_000);
        });

        // Try to deduct $100
        let deduct_res = deduct_fund_balance_impl(&asset_id, amount, FundType::Treasury);
        assert!(matches!(
            deduct_res,
            Err(WithdrawFundError::InsufficientFunds)
        ));

        // Internal balance should remain untouched
        TREASURY.with(|f| {
            assert_eq!(f.borrow().get(&asset_id).copied().unwrap(), 100_000);
        });
    }
}
