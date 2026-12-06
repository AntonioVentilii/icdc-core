use candid::Nat;
use ic_cdk::api::msg_caller;
use ic_cdk_macros::{query, update};
use ic_cdk_timers::set_timer;
use shared::{
    constants::{BPS_BASE, USD_DECIMALS},
    types::{
        asset::errors::AssetError, Asset, AssetId, AssetMetrics, BalanceDomain,
        CollateralAssetConfig, CollateralAssetInfo, SeriesId,
    },
};

use super::{
    errors::{DepositCollateralError, WithdrawCollateralError},
    params::{DepositCollateralParams, WithdrawCollateralParams},
    results::{DepositCollateralResult, WithdrawCollateralResult},
};
use crate::{
    account::reassignment::ReassignmentGuard,
    assets::{
        asset::{
            handler::get_handler,
            params::{AssetTransferFromParams, AssetTransferParams},
        },
        types::AssetAmount,
    },
    guards::caller_is_not_anonymous,
    memory::{
        ACCOUNT_STATES, ASSET_METRICS, COLLATERAL_ASSETS, DEPOSIT_PLANS, POSITIONS, RISK_STATE,
        SERIES, WITHDRAWAL_PLANS,
    },
    types::{
        account::AssetAccount,
        margin::AccountState,
        plans::{
            retry_decision, DepositPlan, DepositPlanParams, PlanStatus, RetryDecision,
            WithdrawalPlan, WithdrawalPlanParams,
        },
        user::{User, WithdrawalKey},
    },
    utils::{
        operation_guard::{OperationGuard, OperationKey},
        system::{now_ns, RESUME_STAGGER_STEP},
        vusd::is_internal_asset,
    },
};

/// Deposits collateral into the user's account state.
///
/// This is a multi-phase operation:
/// 1. Building a [`DepositPlan`] for idempotency.
/// 2. Executing the asynchronous ledger transfer (`transfer_from`).
/// 3. Finalising the internal collateral balances.
#[update(guard = "caller_is_not_anonymous")]
pub async fn deposit_collateral(params: DepositCollateralParams) -> DepositCollateralResult {
    let result: Result<(), DepositCollateralError> = (async {
        let user: User = msg_caller().into();

        // Acquired but never revalidated: the plan below is durable and is
        // created before the first await, and a reassignment rejects an owner
        // with a non-finalised deposit plan. Nothing can re-key the account
        // from here on.
        ReassignmentGuard::acquire(user)?;

        let DepositCollateralParams {
            amount,
            asset_id,
            deposit_id,
            domain,
        } = params;

        if is_internal_asset(&asset_id) {
            return Err(DepositCollateralError::Asset(AssetError::UnsupportedAsset));
        }

        let _operation = OperationGuard::acquire(OperationKey::UserAsset {
            user,
            asset_id: asset_id.clone(),
        })?;

        let config = COLLATERAL_ASSETS.with(|assets| {
            assets
                .borrow()
                .get(&asset_id)
                .cloned()
                .ok_or(DepositCollateralError::Asset(AssetError::UnsupportedAsset))
        })?;

        if !config.is_enabled {
            return Err(DepositCollateralError::Asset(AssetError::UnsupportedAsset));
        }

        let balance_domain = domain.unwrap_or(BalanceDomain::Settlement);
        if !config.allowed_balance_domains.contains(&balance_domain) {
            return Err(DepositCollateralError::DomainNotAllowed {
                domain: balance_domain,
                asset_id: asset_id.clone(),
            });
        }

        // ---------- Phase A: Build plan (no awaits) ----------
        let mut plan = DepositPlan::get_or_create(DepositPlanParams {
            deposit_id: deposit_id.clone(),
            user,
            asset_id: asset_id.clone(),
            amount: amount.clone(),
        });

        if plan.status == PlanStatus::Finalised {
            return Ok(());
        }

        let key = (user, deposit_id.clone());

        // ---------- Phase B: Execute transfer (async, resumable) ----------
        if plan.receipt.is_none() {
            plan.status = PlanStatus::Executing;

            DEPOSIT_PLANS.with(|m| m.borrow_mut().insert(key.clone(), plan.clone()));

            let handler = get_handler(&config.asset).map_err(DepositCollateralError::Asset)?;

            let amount_u128: u128 = amount
                .0
                .clone()
                .try_into()
                .map_err(|_| DepositCollateralError::MathOverflow)?;

            let res = handler
                .transfer_from(AssetTransferFromParams {
                    asset: &config.asset,
                    spender: AssetAccount::CanisterMain,
                    from: AssetAccount::external_principal(user.principal()),
                    to: AssetAccount::UserClearing(user),
                    amount: AssetAmount::Fixed(amount_u128),
                    created_at_time_ns: plan.idempotency_ns.to_created_at_time_ns(),
                })
                .await;

            match res {
                Ok(block_index) => {
                    plan.receipt = Some(Nat::from(block_index).into());
                }
                Err(e) => {
                    DEPOSIT_PLANS.with(|m| m.borrow_mut().insert(key.clone(), plan.clone()));

                    return Err(DepositCollateralError::Asset(e));
                }
            }

            DEPOSIT_PLANS.with(|m| m.borrow_mut().insert(key.clone(), plan.clone()));
        }

        // ---------- Phase C: Finalise (no awaits, idempotent) ----------
        if plan.receipt.is_some() && plan.status != PlanStatus::Finalised {
            let amount_u128: u128 = amount
                .0
                .clone()
                .try_into()
                .map_err(|_| DepositCollateralError::MathOverflow)?;

            ACCOUNT_STATES.with(|accounts| {
                let mut accounts = accounts.borrow_mut();
                let state = accounts
                    .entry(user)
                    .or_insert_with(|| AccountState::new(user));

                let current = state.get_balance(balance_domain, &asset_id);
                state.set_balance(balance_domain, asset_id.clone(), current + amount_u128);
            });

            plan.status = PlanStatus::Finalised;
            DEPOSIT_PLANS.with(|m| m.borrow_mut().insert(key.clone(), plan));
        }

        Ok(())
    })
    .await;

    result.into()
}

/// Withdraws collateral from the user's account state to an external address.
///
/// This implements the "Deterministic Withdrawal Policy":
/// 1. Calculate current account equity in USD.
/// 2. Verify equity >= `reserved_margin_usd` (risk check).
/// 3. If ok, proceed with asynchronous ledger transfer.
#[update(guard = "caller_is_not_anonymous")]
pub async fn withdraw_collateral(params: WithdrawCollateralParams) -> WithdrawCollateralResult {
    withdraw_collateral_for(msg_caller().into(), params)
        .await
        .into()
}

/// The body of [`withdraw_collateral`] for `user`, shared with the automatic
/// resume of withdrawal plans ([`resume_due_collateral_withdrawals`]).
async fn withdraw_collateral_for(
    user: User,
    params: WithdrawCollateralParams,
) -> Result<(), WithdrawCollateralError> {
    // Acquired but never revalidated: see `deposit_collateral`. The
    // withdrawal plan is created before the first await and blocks any
    // reassignment for the rest of the call.
    ReassignmentGuard::acquire(user)?;

    let WithdrawCollateralParams {
        amount,
        asset_id,
        withdrawal_id,
        domain,
    } = params;

    // Verify the asset is supported and enabled
    if is_internal_asset(&asset_id) {
        return Err(WithdrawCollateralError::Asset(AssetError::UnsupportedAsset));
    }

    // Held until the call returns: the equity check and the debit below
    // must not interleave with another deposit or withdrawal of this asset.
    let _operation = OperationGuard::acquire(OperationKey::UserAsset {
        user,
        asset_id: asset_id.clone(),
    })?;

    let key = (user, withdrawal_id.clone());

    // A plan that already holds a reservation is only resent. The checks that
    // admit a new reservation (asset listed and priced, domain allowed) do not
    // apply to it: failing them after a configuration change would keep the
    // reservation from ever being paid out or refunded.
    let holds_reservation = WITHDRAWAL_PLANS.with(|plans| {
        plans
            .borrow()
            .get(&key)
            .is_some_and(|plan| plan.reserved_amount.is_some())
    });
    let admission = if holds_reservation {
        None
    } else {
        let admission = admit_new_reservation(&asset_id, domain)?;
        ensure_not_exposed_to_a_stale_index(user, admission.balance_domain, now_ns())?;
        Some(admission)
    };

    // ---------- Phase A: Build plan (durable, no awaits) ----------
    let mut plan = WithdrawalPlan::get_or_create(WithdrawalPlanParams {
        withdrawal_id: withdrawal_id.clone(),
        user,
        asset_id: asset_id.clone(),
        amount: amount.clone(),
        to_account: (user.principal(), None),
    });

    // The stored plan decides what this id withdraws: every later phase
    // reads the request's asset and the plan's reservation together.
    ensure_withdrawal_retry_matches(&plan, &asset_id, &amount)?;

    if plan.status == PlanStatus::Finalised {
        return Ok(());
    }

    if plan.reserved_amount.is_none() {
        let ReservationAdmission {
            config,
            metric,
            balance_domain,
        } = match admission {
            Some(admission) => admission,
            None => admit_new_reservation(&asset_id, domain)?,
        };

        let amount_u128: u128 = amount
            .0
            .clone()
            .try_into()
            .map_err(|_| WithdrawCollateralError::MathOverflow)?;

        let price_value = metric.price_usd.value;
        let price_decimals = u32::from(metric.price_usd.decimals);
        let asset_decimals = u32::from(config.decimals);
        let target_decimals = u32::from(USD_DECIMALS);

        let withdrawal_value_usd_nat = {
            let haircut_multiplier =
                u128::from(BPS_BASE).saturating_sub(u128::from(metric.haircut_bps));

            let numerator =
                Nat::from(amount_u128) * Nat::from(price_value) * Nat::from(haircut_multiplier);

            let total_source_decimals = asset_decimals + price_decimals;

            if total_source_decimals >= target_decimals {
                let divisor = Nat::from(BPS_BASE)
                    * Nat::from(10_u128.pow(total_source_decimals - target_decimals));
                numerator / divisor
            } else {
                let multiplier = Nat::from(10_u128.pow(target_decimals - total_source_decimals));
                (numerator * multiplier) / Nat::from(BPS_BASE)
            }
        };

        let withdrawal_value_usd: u128 = withdrawal_value_usd_nat.0.try_into().unwrap_or(u128::MAX);

        let balance = ACCOUNT_STATES.with(|accounts| {
            accounts
                .borrow()
                .get(&user)
                .map_or(0, |state| state.get_balance(balance_domain, &asset_id))
        });
        if balance < amount_u128 {
            return Err(WithdrawCollateralError::Asset(
                AssetError::InsufficientBalance {
                    balance,
                    required: amount_u128,
                },
            ));
        }

        let (post_equity_usd, reserved_margin_usd, pre_equity_usd) =
            ACCOUNT_STATES.with(|accounts| {
                let accounts = accounts.borrow();
                let state = accounts.get(&user).ok_or(
                    WithdrawCollateralError::InsufficientExcessMargin {
                        available: 0,
                        requested: withdrawal_value_usd,
                    },
                )?;

                let configs = COLLATERAL_ASSETS.with(|c| c.borrow().clone());
                let metrics = ASSET_METRICS.with(|m| m.borrow().clone());

                let pre_equity = state.calculate_equity_usd(balance_domain, &configs, &metrics);

                let mut temp_state = state.clone();
                let current = temp_state.get_balance(balance_domain, &asset_id);
                temp_state.set_balance(
                    balance_domain,
                    asset_id.clone(),
                    current.saturating_sub(amount_u128),
                );

                let post_equity =
                    temp_state.calculate_equity_usd(balance_domain, &configs, &metrics);
                Ok::<(u128, u128, u128), WithdrawCollateralError>((
                    post_equity,
                    temp_state.get_reserved_margin_usd(balance_domain),
                    pre_equity,
                ))
            })?;

        if post_equity_usd < reserved_margin_usd {
            return Err(WithdrawCollateralError::InsufficientExcessMargin {
                available: pre_equity_usd.saturating_sub(reserved_margin_usd),
                requested: withdrawal_value_usd,
            });
        }

        let reserved_cash_usd: Option<i128> = None;

        // Debit internal balance
        ACCOUNT_STATES.with(|accounts| {
            let mut accounts = accounts.borrow_mut();
            if let Some(state) = accounts.get_mut(&user) {
                let current = state.get_balance(balance_domain, &asset_id);
                state.set_balance(
                    balance_domain,
                    asset_id.clone(),
                    current.saturating_sub(amount_u128),
                );
            }
        });

        plan.reserved_amount = Some(amount_u128);
        plan.reserved_domain = Some(balance_domain);
        plan.asset = Some(config.asset);
        plan.reserved_cash_usd = reserved_cash_usd;
        WITHDRAWAL_PLANS.with(|m| m.borrow_mut().insert(key.clone(), plan.clone()));
    }

    // ---------- Phase C: Execute ledger transfer ----------
    if plan.receipt.is_none() {
        plan.status = PlanStatus::Executing;
        WITHDRAWAL_PLANS.with(|m| m.borrow_mut().insert(key.clone(), plan.clone()));

        let asset = withdrawal_asset(&plan)?;
        let handler = get_handler(&asset).map_err(WithdrawCollateralError::Asset)?;

        #[expect(
            clippy::unwrap_used,
            reason = "baseline of the quality gate: return an error instead, see docs/ai/patterns.md"
        )]
        let amount_u128: u128 = plan.reserved_amount.unwrap();

        plan.begin_transfer_attempt();
        WITHDRAWAL_PLANS.with(|m| m.borrow_mut().insert(key.clone(), plan.clone()));

        let res = handler
            .transfer(AssetTransferParams {
                asset: &asset,
                asset_id: &asset_id,
                from: AssetAccount::UserClearing(user),
                to: AssetAccount::external_icrc(plan.to_account.0, plan.to_account.1),
                amount: AssetAmount::Fixed(amount_u128),
                created_at_time_ns: plan.idempotency_ns.to_created_at_time_ns(),
            })
            .await;

        match res {
            Ok(block_index) => {
                plan.receipt = Some(Nat::from(block_index).into());
            }
            Err(e) => {
                settle_failed_withdrawal_attempt(
                    &mut plan,
                    domain.unwrap_or(BalanceDomain::Settlement),
                    &e,
                );
                WITHDRAWAL_PLANS.with(|m| m.borrow_mut().insert(key.clone(), plan.clone()));
                return Err(WithdrawCollateralError::Asset(e));
            }
        }
        WITHDRAWAL_PLANS.with(|m| m.borrow_mut().insert(key.clone(), plan.clone()));
    }

    // ---------- Phase D: Finalise ----------
    if plan.receipt.is_some() && plan.status != PlanStatus::Finalised {
        plan.status = PlanStatus::Finalised;
        WITHDRAWAL_PLANS.with(|m| m.borrow_mut().insert(key.clone(), plan));
    }

    Ok(())
}

/// What a new reservation is checked against and priced with.
struct ReservationAdmission {
    config: CollateralAssetConfig,
    metric: AssetMetrics,
    balance_domain: BalanceDomain,
}

/// Rejects a new withdrawal from `domain` while the account depends there on a stale price index
/// (deleveraging-only mode, `docs/risk/margin-model.md` section 5.4): through collateral of that
/// domain the index prices, or through a position on a series of that domain on its underlying.
/// Domains are isolated (`docs/architecture/balance-domains.md`), so exposure in another domain
/// does not block it. A withdrawal that already holds a reservation is not checked: it is only
/// being paid out or refunded.
fn ensure_not_exposed_to_a_stale_index(
    user: User,
    domain: BalanceDomain,
    now: u64,
) -> Result<(), WithdrawCollateralError> {
    let stale = RISK_STATE.with(|risk| {
        let risk = risk.borrow();
        let from_collateral = ACCOUNT_STATES.with(|accounts| {
            accounts.borrow().get(&user).and_then(|account| {
                account
                    .balances
                    .get(&domain)?
                    .iter()
                    .filter(|(_, amount)| **amount > 0)
                    .find_map(|(asset_id, _)| risk.deleveraging_only_asset(asset_id, now))
            })
        });
        from_collateral.or_else(|| {
            POSITIONS.with(|positions| {
                SERIES.with(|series| {
                    let series = series.borrow();
                    positions
                        .borrow()
                        .range((user, SeriesId::from(String::new()), None)..)
                        .take_while(|((owner, _, _), _)| *owner == user)
                        .filter(|(_, position)| position.net_qty != 0)
                        .find_map(|((_, series_id, _), _)| {
                            series
                                .get(series_id)
                                .filter(|s| s.balance_domain == domain)
                                .and_then(|s| risk.deleveraging_only_series(s, now))
                        })
                })
            })
        })
    });
    match stale {
        Some(underlying) => Err(WithdrawCollateralError::DeleveragingOnly { underlying }),
        None => Ok(()),
    }
}

/// Admits a new reservation of `asset_id` in `domain` (Settlement when
/// `None`): the asset must be listed and priced, and allowed in that domain.
fn admit_new_reservation(
    asset_id: &AssetId,
    domain: Option<BalanceDomain>,
) -> Result<ReservationAdmission, WithdrawCollateralError> {
    let config = COLLATERAL_ASSETS.with(|assets| {
        assets
            .borrow()
            .get(asset_id)
            .cloned()
            .ok_or(WithdrawCollateralError::Asset(AssetError::UnsupportedAsset))
    })?;

    let metric = ASSET_METRICS.with(|metrics| {
        metrics
            .borrow()
            .get(asset_id)
            .cloned()
            .ok_or(WithdrawCollateralError::Asset(AssetError::UnsupportedAsset))
    })?;

    let balance_domain = domain.unwrap_or(BalanceDomain::Settlement);
    if !config.allowed_balance_domains.contains(&balance_domain) {
        return Err(WithdrawCollateralError::DomainNotAllowed {
            domain: balance_domain,
            asset_id: asset_id.clone(),
        });
    }

    Ok(ReservationAdmission {
        config,
        metric,
        balance_domain,
    })
}

/// The asset a reservation is paid out in: the one pinned when it was made,
/// so a resend reaches the ledger that can deduplicate the first attempt even
/// if the asset's configuration changed since. Plans reserved before the asset
/// was pinned fall back to the current configuration.
fn withdrawal_asset(plan: &WithdrawalPlan) -> Result<Asset, WithdrawCollateralError> {
    if let Some(asset) = &plan.asset {
        return Ok(asset.clone());
    }
    COLLATERAL_ASSETS.with(|assets| {
        assets
            .borrow()
            .get(&plan.asset_id)
            .map(|config| config.asset.clone())
            .ok_or(WithdrawCollateralError::Asset(AssetError::UnsupportedAsset))
    })
}

/// The keys of every withdrawal whose transfer has not landed and whose
/// backoff has elapsed at `now`.
///
/// A plan qualifies only while it holds a reservation and no receipt: that is
/// the one state in which resending is both needed and safe, since it reuses
/// the plan's idempotency key. A plan back in `Planned` after a refund waits
/// for its owner, who has to pass the margin check again.
pub(crate) fn withdrawals_due_for_retry(now: u64) -> Vec<WithdrawalKey> {
    WITHDRAWAL_PLANS.with(|plans| {
        plans
            .borrow()
            .iter()
            .filter(|(_, plan)| {
                is_awaiting_transfer(plan)
                    && retry_decision(plan.transfer_retry.as_ref(), now) == RetryDecision::Due
            })
            .map(|(key, _)| key.clone())
            .collect()
    })
}

/// The request that resends `plan`'s transfer, repeating its asset and amount
/// and naming the domain its reservation came from.
fn resend_params(plan: &WithdrawalPlan) -> WithdrawCollateralParams {
    WithdrawCollateralParams {
        amount: plan.amount.clone(),
        asset_id: plan.asset_id.clone(),
        withdrawal_id: plan.withdrawal_id.clone(),
        domain: plan.reserved_domain,
    }
}

/// The request that resends the plan at `key`, if it still awaits a transfer.
fn pending_resend(key: &WithdrawalKey) -> Option<WithdrawCollateralParams> {
    WITHDRAWAL_PLANS.with(|plans| {
        plans
            .borrow()
            .get(key)
            .filter(|plan| is_awaiting_transfer(plan))
            .map(resend_params)
    })
}

/// Resends the transfer of the plan at `key` if it still awaits one.
///
/// The check runs when the timer fires, not when the sweep chose the plan: an
/// owner's call in between may have paid it out or had it refunded and
/// restarted, and resending a restarted plan would reserve and send a new
/// withdrawal nobody asked for. Nothing awaits between the check and the
/// reservation checks of the shared body, so the two see the same plan.
async fn resend_withdrawal(key: WithdrawalKey) {
    if let Some(params) = pending_resend(&key) {
        // The outcome is already booked on the plan; a failure is retried on a
        // later sweep or left to an operator.
        let _ = withdraw_collateral_for(key.0, params).await;
    }
}

/// Withdrawal plans whose automatic attempts are used up while their transfer
/// has still not landed.
pub(crate) fn stalled_collateral_withdrawals(now: u64) -> Vec<WithdrawalPlan> {
    WITHDRAWAL_PLANS.with(|plans| {
        plans
            .borrow()
            .values()
            .filter(|plan| {
                is_awaiting_transfer(plan)
                    && retry_decision(plan.transfer_retry.as_ref(), now) == RetryDecision::GiveUp
            })
            .cloned()
            .collect()
    })
}

fn is_awaiting_transfer(plan: &WithdrawalPlan) -> bool {
    plan.status == PlanStatus::Executing && plan.receipt.is_none() && plan.reserved_amount.is_some()
}

/// Resends, one timer each, every withdrawal transfer that is due for retry.
pub(crate) fn resume_due_collateral_withdrawals(now: u64) {
    for (slot, key) in (1_u32..).zip(withdrawals_due_for_retry(now)) {
        set_timer(RESUME_STAGGER_STEP * slot, resend_withdrawal(key));
    }
}

/// Refuses a call that reuses `plan`'s withdrawal id for another asset or
/// amount. The domain may change, so a restarted plan can reserve elsewhere: a
/// refund follows the reservation, not the request.
fn ensure_withdrawal_retry_matches(
    plan: &WithdrawalPlan,
    asset_id: &AssetId,
    amount: &Nat,
) -> Result<(), WithdrawCollateralError> {
    if &plan.asset_id == asset_id && &plan.amount == amount {
        Ok(())
    } else {
        Err(WithdrawCollateralError::WithdrawalIdInUse {
            withdrawal_id: plan.withdrawal_id.clone(),
        })
    }
}

/// Books a failed withdrawal transfer on `plan`.
///
/// When the ledger refused it and no earlier attempt can have moved funds, the
/// reserved amount goes back to the balance it was debited from (the domain of
/// the request that reserved it, `balance_domain` only for a plan saved before
/// the domain was recorded) and the plan
/// restarts with a fresh idempotency key, so a retry is validated again from
/// scratch. Otherwise the outcome is unknown: the reservation stays and the plan
/// stays `Executing`, so a retry resends the same transfer and the ledger
/// deduplicates it if the first one landed.
fn settle_failed_withdrawal_attempt(
    plan: &mut WithdrawalPlan,
    balance_domain: BalanceDomain,
    error: &AssetError,
) {
    if !plan.moved_nothing_after(error) {
        return;
    }

    if let Some(tokens) = plan.reserved_amount {
        let balance_domain = plan.reserved_domain.unwrap_or(balance_domain);
        ACCOUNT_STATES.with(|accounts| {
            let mut accounts = accounts.borrow_mut();
            let state = accounts
                .entry(plan.user)
                .or_insert_with(|| AccountState::new(plan.user));
            let current = state.get_balance(balance_domain, &plan.asset_id);
            state.set_balance(
                balance_domain,
                plan.asset_id.clone(),
                current.saturating_add(tokens),
            );
        });
    }
    plan.restart();
}

/// Returns a list of all supported collateral assets with their metrics.
#[query(guard = "caller_is_not_anonymous")]
#[must_use]
pub fn list_collateral_assets() -> Vec<CollateralAssetInfo> {
    let configs = COLLATERAL_ASSETS.with(|c| c.borrow().clone());
    let metrics = ASSET_METRICS.with(|m| m.borrow().clone());

    configs
        .into_iter()
        .map(|(id, config)| CollateralAssetInfo {
            config,
            metrics: metrics.get(&id).cloned(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use candid::{Nat, Principal};
    use shared::{
        constants::{BPS_BASE, USD_DECIMALS},
        types::{asset::errors::AssetError, Asset, BalanceDomain, CollateralAssetConfig},
    };

    use super::{
        ensure_withdrawal_retry_matches, pending_resend, settle_failed_withdrawal_attempt,
        stalled_collateral_withdrawals, withdrawal_asset, withdrawals_due_for_retry,
        WithdrawCollateralError,
    };
    use crate::{
        memory::{ACCOUNT_STATES, COLLATERAL_ASSETS, WITHDRAWAL_PLANS},
        types::{
            margin::AccountState,
            plans::{
                PlanStatus, TransferRetry, WithdrawalPlan, WithdrawalPlanParams,
                MAX_AUTOMATIC_TRANSFER_ATTEMPTS,
            },
            user::{User, WithdrawalId, WithdrawalKey},
        },
    };

    const RESERVED: u128 = 500;

    fn rejected() -> AssetError {
        AssetError::LedgerRejected {
            method: "icrc1_transfer".to_owned(),
            reason: "InsufficientFunds".to_owned(),
        }
    }

    fn call_failed() -> AssetError {
        AssetError::CallError {
            method: "icrc1_transfer".to_owned(),
            code: 6,
            message: "deadline expired".to_owned(),
        }
    }

    fn balance(user: User, domain: BalanceDomain) -> u128 {
        ACCOUNT_STATES.with(|a| {
            a.borrow()
                .get(&user)
                .map_or(0, |state| state.get_balance(domain, &"ICP".to_owned()))
        })
    }

    /// A withdrawal that reserved `RESERVED` from the Settlement domain and has
    /// just sent its first transfer; the account has 1000 left there.
    fn in_flight_withdrawal(user_byte: u8) -> WithdrawalPlan {
        let user = User(Principal::from_slice(&[user_byte]));
        ACCOUNT_STATES.with(|a| {
            let mut state = AccountState::new(user);
            state.set_balance(BalanceDomain::Settlement, "ICP".to_owned(), 1000);
            a.borrow_mut().insert(user, state);
        });
        let mut plan = WithdrawalPlan::get_or_create(WithdrawalPlanParams {
            withdrawal_id: WithdrawalId(format!("w{user_byte}")),
            user,
            asset_id: "ICP".to_owned(),
            amount: Nat::from(RESERVED),
            to_account: (user.principal(), None),
        });
        plan.reserved_amount = Some(RESERVED);
        plan.reserved_domain = Some(BalanceDomain::Settlement);
        plan.status = PlanStatus::Executing;
        plan.begin_transfer_attempt();
        plan
    }

    #[test]
    fn rejected_withdrawal_refunds_the_reserved_domain_and_restarts() {
        let mut plan = in_flight_withdrawal(70);

        // The retry names another domain: the refund still goes where the
        // reservation came from.
        settle_failed_withdrawal_attempt(&mut plan, BalanceDomain::Playground, &rejected());

        assert_eq!(
            balance(plan.user, BalanceDomain::Settlement),
            1000 + RESERVED
        );
        assert_eq!(balance(plan.user, BalanceDomain::Playground), 0);
        assert_eq!(plan.status, PlanStatus::Planned);
        assert_eq!(plan.reserved_amount, None);
        assert_eq!(plan.reserved_domain, None);
        assert_eq!(plan.uncertain_attempts, Some(0));
    }

    #[test]
    fn withdrawal_with_unknown_outcome_keeps_the_reservation() {
        let mut plan = in_flight_withdrawal(71);

        settle_failed_withdrawal_attempt(&mut plan, BalanceDomain::Settlement, &call_failed());

        assert_eq!(balance(plan.user, BalanceDomain::Settlement), 1000);
        assert_eq!(plan.status, PlanStatus::Executing);
        assert_eq!(plan.reserved_amount, Some(RESERVED));
        assert_eq!(plan.uncertain_attempts, Some(1));

        // A refused retry does not prove the first attempt moved nothing.
        plan.begin_transfer_attempt();
        settle_failed_withdrawal_attempt(&mut plan, BalanceDomain::Settlement, &rejected());

        assert_eq!(balance(plan.user, BalanceDomain::Settlement), 1000);
        assert_eq!(plan.reserved_amount, Some(RESERVED));
        assert_eq!(plan.uncertain_attempts, Some(1));
    }

    #[test]
    fn a_retry_cannot_change_asset_or_amount() {
        let plan = in_flight_withdrawal(73);
        let asset = plan.asset_id.clone();

        assert!(ensure_withdrawal_retry_matches(&plan, &asset, &Nat::from(RESERVED)).is_ok());
        assert!(matches!(
            ensure_withdrawal_retry_matches(&plan, &"ckUSDC".to_owned(), &Nat::from(RESERVED)),
            Err(WithdrawCollateralError::WithdrawalIdInUse { .. })
        ));
        assert!(matches!(
            ensure_withdrawal_retry_matches(&plan, &asset, &Nat::from(RESERVED + 1)),
            Err(WithdrawCollateralError::WithdrawalIdInUse { .. })
        ));
    }

    #[test]
    fn refund_is_applied_once() {
        let mut plan = in_flight_withdrawal(72);

        settle_failed_withdrawal_attempt(&mut plan, BalanceDomain::Settlement, &rejected());
        settle_failed_withdrawal_attempt(&mut plan, BalanceDomain::Settlement, &rejected());

        assert_eq!(
            balance(plan.user, BalanceDomain::Settlement),
            1000 + RESERVED
        );
    }

    #[test]
    fn withdrawal_value_calculation_with_haircut() {
        let amount_u128 = 100_000_000_u128; // 1 ICP (8 decimals)
        let price_value = 10_000_000_u128; // $10 (6 decimals)
        let price_decimals = 6_u32;
        let asset_decimals = 8_u32;
        let target_decimals = u32::from(USD_DECIMALS);
        let haircut_bps = 1000_u16; // 10% haircut

        // Manual calculation:
        // Market value = (1e8 * 10e6) / 10^(8+6-6) = 1e14 / 1e8 = 1e6 ($1 USD, wait)
        // No, 1 ICP * $10 = $10 USD.
        // numerator = 1e8 * 10e6 = 1e15.
        // divisor = 10^(8+6-target) with target = `USD_DECIMALS`.

        // With 10% haircut, value is 9 USD in `USD_DECIMALS` base units.

        let haircut_multiplier = u128::from(BPS_BASE).saturating_sub(u128::from(haircut_bps));

        let numerator =
            Nat::from(amount_u128) * Nat::from(price_value) * Nat::from(haircut_multiplier);

        let total_source_decimals = asset_decimals + price_decimals;

        let value_usd_nat = if total_source_decimals >= target_decimals {
            let divisor = Nat::from(BPS_BASE)
                * Nat::from(10_u128.pow(total_source_decimals - target_decimals));
            numerator / divisor
        } else {
            let multiplier = Nat::from(10_u128.pow(target_decimals - total_source_decimals));
            (numerator * multiplier) / Nat::from(BPS_BASE)
        };

        let value_usd: u128 = value_usd_nat.0.try_into().unwrap();
        assert_eq!(value_usd, 90_000); // $9 USD
    }

    #[test]
    fn domain_isolation() {
        let user_p = Principal::from_slice(&[42]);
        let user = User(user_p);
        let asset_id = "ICP".to_owned();

        let mut state = AccountState::new(user);

        // Deposit to Settlement
        state.set_balance(BalanceDomain::Settlement, asset_id.clone(), 1000);
        assert_eq!(
            state.get_balance(BalanceDomain::Settlement, &asset_id),
            1000
        );
        assert_eq!(state.get_balance(BalanceDomain::Playground, &asset_id), 0);

        // Deposit to Playground
        state.set_balance(BalanceDomain::Playground, asset_id.clone(), 500);
        assert_eq!(
            state.get_balance(BalanceDomain::Settlement, &asset_id),
            1000
        );
        assert_eq!(state.get_balance(BalanceDomain::Playground, &asset_id), 500);

        // Withdraw from Settlement
        let current = state.get_balance(BalanceDomain::Settlement, &asset_id);
        state.set_balance(BalanceDomain::Settlement, asset_id.clone(), current - 200);
        assert_eq!(state.get_balance(BalanceDomain::Settlement, &asset_id), 800);
        assert_eq!(state.get_balance(BalanceDomain::Playground, &asset_id), 500);
    }

    fn key_of(plan: &WithdrawalPlan) -> WithdrawalKey {
        (plan.user, plan.withdrawal_id.clone())
    }

    fn store(plan: &WithdrawalPlan) {
        WITHDRAWAL_PLANS.with(|m| {
            m.borrow_mut()
                .insert((plan.user, plan.withdrawal_id.clone()), plan.clone());
        });
    }

    #[test]
    fn only_reserved_unpaid_withdrawals_are_resent() {
        let mut awaiting = in_flight_withdrawal(80);
        settle_failed_withdrawal_attempt(&mut awaiting, BalanceDomain::Settlement, &call_failed());
        store(&awaiting);

        let mut refunded = in_flight_withdrawal(81);
        settle_failed_withdrawal_attempt(&mut refunded, BalanceDomain::Settlement, &rejected());
        store(&refunded);

        let mut used_up = in_flight_withdrawal(82);
        used_up.transfer_retry = Some(TransferRetry {
            attempts: MAX_AUTOMATIC_TRANSFER_ATTEMPTS,
            last_attempt_ns: 0,
        });
        store(&used_up);

        let due = withdrawals_due_for_retry(u64::MAX);
        assert!(due.contains(&key_of(&awaiting)));
        assert!(
            !due.contains(&key_of(&refunded)),
            "a refunded plan waits for its owner"
        );
        assert!(!due.contains(&key_of(&used_up)));

        // The resend repeats the request and names the reserved domain.
        let params = pending_resend(&key_of(&awaiting)).unwrap();
        assert_eq!(params.domain, Some(BalanceDomain::Settlement));
        assert_eq!(params.amount, awaiting.amount);

        let stalled = stalled_collateral_withdrawals(u64::MAX);
        assert!(stalled.iter().any(|plan| plan.user == used_up.user));
        assert!(!stalled.iter().any(|plan| plan.user == awaiting.user));
    }

    #[test]
    fn a_resend_queued_before_a_refund_does_nothing() {
        // The sweep picks the plan, then the owner's own retry is refused by
        // the ledger and the plan restarts before the queued timer fires.
        let mut plan = in_flight_withdrawal(83);
        store(&plan);
        let key = key_of(&plan);
        assert!(withdrawals_due_for_retry(u64::MAX).contains(&key));

        settle_failed_withdrawal_attempt(&mut plan, BalanceDomain::Settlement, &rejected());
        store(&plan);

        assert!(pending_resend(&key).is_none());
    }

    #[test]
    fn a_reservation_pays_out_in_its_pinned_asset() {
        let mut plan = in_flight_withdrawal(84);
        let pinned = Asset::Icrc(Principal::from_slice(&[1]));
        plan.asset = Some(pinned.clone());
        COLLATERAL_ASSETS.with(|assets| {
            assets.borrow_mut().insert(
                "ICP".to_owned(),
                CollateralAssetConfig {
                    asset_id: "ICP".to_owned(),
                    asset: Asset::Icrc(Principal::from_slice(&[2])),
                    symbol: "ICP".to_owned(),
                    decimals: 8,
                    is_enabled: true,
                    oracle_id: None,
                    allowed_balance_domains: vec![BalanceDomain::Settlement],
                },
            );
        });

        assert_eq!(withdrawal_asset(&plan).unwrap(), pinned);

        // A plan reserved before the asset was pinned follows the configuration.
        plan.asset = None;
        assert_eq!(
            withdrawal_asset(&plan).unwrap(),
            Asset::Icrc(Principal::from_slice(&[2]))
        );
    }
}
