//! Endpoints of re-margining and liquidation (`docs/risk/margin-model.md`, sections 10.3 and
//! 10.4): the parameters, the public state of the engine, and the margin of the caller.

use ic_cdk::api::msg_caller;
use ic_cdk_macros::{query, update};

use super::{
    api::{change_view, decimal, fixed},
    errors::RiskError,
    params::{BalanceDomainParams, SetLiquidationParamsParams},
    results::{
        AccountMarginResult, AccountMarginView, DomainRequirementView, LiquidationParamsView,
        LiquidationStatusResult, LiquidationStatusView, RiskChangeResult,
    },
};
use crate::{
    guards::{caller_is_not_anonymous, caller_is_risk_admin},
    memory::RISK_STATE,
    risk::{
        default_fund::FUNDED_DOMAINS,
        heartbeat::{account_margin, follow_heartbeat_interval},
        liquidation::{requirement, LiquidationParams},
        state::RiskState,
    },
    types::user::User,
    utils::system::now_ns,
};

pub(super) fn liquidation_params_view(
    params: &LiquidationParams,
) -> Result<LiquidationParamsView, RiskError> {
    Ok(LiquidationParamsView {
        mm_ratio: decimal(params.mm_ratio)?,
        heartbeat_interval_ns: params.heartbeat_interval_ns,
        liquidation_fee: decimal(params.liquidation_fee)?,
        liquidation_slippage: decimal(params.liquidation_slippage)?,
        liquidation_discount: decimal(params.liquidation_discount)?,
        liquidation_step: decimal(params.liquidation_step)?,
        adl_price_adjustment: decimal(params.adl_price_adjustment)?,
    })
}

/// Sets the parameters of re-margining and liquidation. A higher maintenance margin or a
/// shorter heartbeat, with nothing else changed, applies at once, and a shorter heartbeat
/// re-arms the beat already waiting; any other change waits behind the timelock.
#[update(guard = "caller_is_risk_admin")]
#[must_use]
pub fn set_liquidation_params(params: SetLiquidationParamsParams) -> RiskChangeResult {
    let SetLiquidationParamsParams {
        mm_ratio,
        heartbeat_interval_ns,
        liquidation_fee,
        liquidation_slippage,
        liquidation_discount,
        liquidation_step,
        adl_price_adjustment,
    } = params;
    let parsed = || {
        Ok(LiquidationParams {
            mm_ratio: fixed("mm_ratio", &mm_ratio)?,
            heartbeat_interval_ns,
            liquidation_fee: fixed("liquidation_fee", &liquidation_fee)?,
            liquidation_slippage: fixed("liquidation_slippage", &liquidation_slippage)?,
            liquidation_discount: fixed("liquidation_discount", &liquidation_discount)?,
            liquidation_step: fixed("liquidation_step", &liquidation_step)?,
            adl_price_adjustment: fixed("adl_price_adjustment", &adl_price_adjustment)?,
        })
    };
    let interval_before_ns =
        RISK_STATE.with(|s| s.borrow().liquidation_params().heartbeat_interval_ns);
    let outcome = parsed().and_then(|params| {
        RISK_STATE.with(|s| {
            s.borrow_mut()
                .set_liquidation_params(params, msg_caller(), now_ns())
        })
    });
    follow_heartbeat_interval(interval_before_ns);
    outcome.map(change_view).into()
}

fn status_view(state: &RiskState) -> Result<LiquidationStatusView, RiskError> {
    let liquidation = state.liquidation();
    let domains = FUNDED_DOMAINS
        .into_iter()
        .map(|domain| {
            let largest = liquidation
                .largest_uncovered
                .get(&domain)
                .map_or(&[][..], Vec::as_slice);
            Ok(DomainRequirementView {
                domain,
                requirement_usd: requirement(largest)
                    .map_err(|_| RiskError::ArithmeticError("requirement".to_owned()))?,
                accounts_in_liquidation: u32::try_from(
                    liquidation
                        .flagged
                        .iter()
                        .filter(|(_, flagged)| *flagged == domain)
                        .count(),
                )
                .unwrap_or(u32::MAX),
            })
        })
        .collect::<Result<Vec<_>, RiskError>>()?;
    Ok(LiquidationStatusView {
        params: liquidation_params_view(&state.liquidation_params())?,
        last_beat: liquidation.last_beat,
        skipped_beats: liquidation.skipped_beats,
        pass_in_progress: liquidation.sweep.cursor.is_some(),
        domains,
    })
}

/// The liquidation engine: its parameters, what the last beat did, and per balance domain the
/// Cover 2 requirement of the last complete pass and the number of accounts in liquidation.
#[query]
#[must_use]
pub fn get_liquidation_status() -> LiquidationStatusResult {
    RISK_STATE.with(|s| status_view(&s.borrow())).into()
}

/// The margin of the caller's account in a balance domain: equity, initial and maintenance
/// margin, and whether it is in liquidation.
#[query(guard = "caller_is_not_anonymous")]
#[must_use]
pub fn get_account_margin(params: BalanceDomainParams) -> AccountMarginResult {
    let BalanceDomainParams { domain } = params;
    let user = User(msg_caller());
    account_margin(user, domain)
        .map(|margin| AccountMarginView {
            domain,
            equity_usd: margin.equity_usd,
            initial_margin_usd: margin.initial_usd,
            maintenance_margin_usd: margin.maintenance_usd,
            in_liquidation: RISK_STATE.with(|s| s.borrow().in_liquidation(user, domain)),
        })
        .map_err(|_| RiskError::ArithmeticError("the account's equity does not fit".to_owned()))
        .into()
}
