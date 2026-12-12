//! One-shot, quarantined stable-state migration: the insurance fund becomes the default fund.
//!
//! Before the release that carries this module, settlement fees for the insurance fund were
//! kept in `StableState::insurance_fund`, one figure in the internal asset for every balance
//! domain. From it on, the default fund of a balance domain is the cash of an account the
//! clearing canister owns (`crate::risk::waterfall`), and settlement goes through the default
//! waterfall. [`move_insurance_fund_to_default_fund`] moves what the insurance fund holds:
//!
//! - in the internal asset, to the cash of the fund's account, to the balance domain of each
//!   settlement plan that paid it in (the `insurance_fee_usd` of the plans whose accounting is
//!   applied);
//! - whatever no plan accounts for, and any other asset, to the Treasury, which is not kept per
//!   balance domain.
//!
//! The field is saved empty from then on, so a second run moves nothing.
//!
//! # Retirement
//!
//! Delete this module, its call in `memory::restore_state` and `StableState::insurance_fund`
//! once every deployed clearing canister has been upgraded past the release that introduced it.
//! See `docs/ai/migrations.md` for the convention.

use core::mem;
use std::collections::BTreeMap;

use shared::types::BalanceDomain;

use crate::{
    types::{errors::AmountOverflow, margin::AccountState, state::StableState, user::User},
    utils::amounts::{add, add_signed, signed},
};

/// Moves the insurance fund of `state` to the default fund's account, `fund_account`, and to the
/// Treasury, as the module says.
///
/// # Errors
/// [`AmountOverflow`] when a balance with what it receives does not fit. The caller must not
/// keep the state then: nothing may be saved without the amounts.
pub fn move_insurance_fund_to_default_fund(
    mut state: StableState,
    fund_account: User,
) -> Result<StableState, AmountOverflow> {
    // Everything leaves the field here: `state.insurance_fund` stays empty, and what is not
    // credited to the fund's account below is credited to the Treasury.
    let mut to_treasury = mem::take(&mut state.insurance_fund);
    let internal = to_treasury
        .remove(&state.config.internal_ledger.asset_id)
        .unwrap_or(0);

    let mut paid_in: BTreeMap<BalanceDomain, u128> = BTreeMap::new();
    for plan in state.settlement_plans.values() {
        if plan.accounting_applied {
            let total = paid_in.entry(plan.balance_domain).or_default();
            *total = add(*total, plan.insurance_fee_usd)?;
        }
    }

    let mut left = internal;
    for (domain, paid) in paid_in {
        let moved = paid.min(left);
        if moved == 0 {
            continue;
        }
        left -= moved;
        let fund = state
            .accounts
            .entry(fund_account)
            .or_insert_with(|| AccountState::new(fund_account));
        fund.set_cash_balance_usd(
            domain,
            add_signed(fund.get_cash_balance_usd(domain), signed(moved)?)?,
        );
    }

    // What no plan accounts for joins the Treasury, with any other asset the field held.
    to_treasury.insert(state.config.internal_ledger.asset_id.clone(), left);
    for (asset_id, amount) in to_treasury {
        if amount > 0 {
            let balance = state.treasury.entry(asset_id).or_default();
            *balance = add(*balance, amount)?;
        }
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use candid::{encode_one, Principal};
    use shared::types::{BalanceDomain, Price, SettlementInput};

    use super::move_insurance_fund_to_default_fund;
    use crate::{
        migrations::{into_current, tests::legacy_state},
        types::{
            errors::AmountOverflow,
            plans::{PlanStatus, SettlementPlan},
            state::StableState,
            user::User,
        },
    };

    const VUSD: &str = "vUSD";

    fn fund_account() -> User {
        User(Principal::from_slice(&[42]))
    }

    fn plan(series_id: &str, domain: BalanceDomain, insurance_fee_usd: u128) -> SettlementPlan {
        SettlementPlan {
            series_id: series_id.to_owned().into(),
            settlement: SettlementInput::Price(Price::new(1, 0)),
            oracle_source: "oracle".to_owned(),
            fee_usd: 7,
            insurance_fee_usd,
            positions: vec![],
            accounting_cursor: 0,
            accounting_applied: true,
            status: PlanStatus::Finalised,
            idempotency_ns: 0.into(),
            balance_domain: domain,
            defaults_cursor: None,
            fees_credited: None,
        }
    }

    /// A state written before: 1,000 in the insurance fund, of which settlements paid in 600
    /// in `Settlement` (two plans) and 250 in `Playground`, and a plan that has not paid yet.
    fn state_before() -> StableState {
        let mut state = into_current(legacy_state(BTreeMap::new()));
        state.config.internal_ledger.asset_id = VUSD.to_owned();
        state.insurance_fund = [(VUSD.to_owned(), 1_000), ("ICP".to_owned(), 5)].into();
        state.treasury = [(VUSD.to_owned(), 30)].into();
        let mut unpaid = plan("unpaid", BalanceDomain::Settlement, 99);
        unpaid.accounting_applied = false;
        for plan in [
            plan("a", BalanceDomain::Settlement, 400),
            plan("b", BalanceDomain::Settlement, 200),
            plan("c", BalanceDomain::Playground, 250),
            unpaid,
        ] {
            state.settlement_plans.insert(plan.series_id.clone(), plan);
        }
        state
    }

    fn fund_cash(state: &StableState, domain: BalanceDomain) -> i128 {
        state
            .accounts
            .get(&fund_account())
            .map_or(0, |fund| fund.get_cash_balance_usd(domain))
    }

    #[test]
    fn the_insurance_fund_moves_to_the_fund_s_account_by_domain() {
        let state = move_insurance_fund_to_default_fund(state_before(), fund_account()).unwrap();

        assert_eq!(fund_cash(&state, BalanceDomain::Settlement), 600);
        assert_eq!(fund_cash(&state, BalanceDomain::Playground), 250);
        assert!(state.insurance_fund.is_empty());
        // The 150 no plan accounts for and the other asset join the Treasury.
        assert_eq!(state.treasury[VUSD], 180);
        assert_eq!(state.treasury["ICP"], 5);
        // Nothing of the 1,000 is left behind or lost: 600 + 250 + 150.
        assert_eq!(600 + 250 + (state.treasury[VUSD] - 30), 1_000);
    }

    #[test]
    fn what_the_plans_paid_in_is_capped_at_what_the_fund_holds() {
        let mut before = state_before();
        before.insurance_fund = [(VUSD.to_owned(), 300)].into();
        let state = move_insurance_fund_to_default_fund(before, fund_account()).unwrap();

        // Domains are served in their order: `Playground` first.
        assert_eq!(fund_cash(&state, BalanceDomain::Playground), 250);
        assert_eq!(fund_cash(&state, BalanceDomain::Settlement), 50);
        assert_eq!(state.treasury[VUSD], 30);
        assert!(state.insurance_fund.is_empty());
    }

    #[test]
    fn a_second_run_changes_nothing() {
        let once = move_insurance_fund_to_default_fund(state_before(), fund_account()).unwrap();
        let twice = move_insurance_fund_to_default_fund(once.clone(), fund_account()).unwrap();
        assert_eq!(encode_one(&twice).unwrap(), encode_one(&once).unwrap());
    }

    #[test]
    fn an_empty_insurance_fund_creates_no_account() {
        let mut before = state_before();
        before.insurance_fund.clear();
        let state = move_insurance_fund_to_default_fund(before, fund_account()).unwrap();
        assert!(!state.accounts.contains_key(&fund_account()));
        assert_eq!(state.treasury[VUSD], 30);
    }

    #[test]
    fn a_balance_that_does_not_fit_is_refused() {
        let mut before = state_before();
        before.treasury = [(VUSD.to_owned(), u128::MAX)].into();
        assert_eq!(
            move_insurance_fund_to_default_fund(before, fund_account()).err(),
            Some(AmountOverflow)
        );
    }
}
