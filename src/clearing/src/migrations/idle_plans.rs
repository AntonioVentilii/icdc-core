//! One-shot, quarantined stable-state migration: plans that never started are dropped.
//!
//! From the release that carries this module, a deposit, a withdrawal or a fund withdrawal that
//! ends before it asked the ledger for anything leaves no plan behind, and a plan whose transfer
//! is proven not to have happened is removed once what it held is released. A state written
//! before can hold plans in `Planned` that hold nothing: a request refused before its transfer,
//! or a withdrawal released and reset. Nothing resumes them, and a plan that is not finalised
//! keeps its owner's account from being reassigned. [`drop_plans_that_never_started`] removes
//! them. A second run finds none, so it changes nothing.
//!
//! # Retirement
//!
//! Delete this module, and its call in `memory::restore_state`, once every deployed clearing
//! canister has been upgraded past the release that introduced it. See `docs/ai/migrations.md`
//! for the convention.

use crate::types::{plans::PlanStatus, state::StableState};

/// Removes the plans of `state` that are `Planned` and hold nothing: no receipt, and for a
/// withdrawal no reservation. The fund of a fund withdrawal is deducted when its plan leaves
/// `Planned`, and a deposit sets nothing aside, so their status alone tells.
#[must_use]
pub fn drop_plans_that_never_started(mut state: StableState) -> StableState {
    state
        .deposit_plans
        .retain(|_, plan| plan.status != PlanStatus::Planned || plan.receipt.is_some());
    state.withdrawal_plans.retain(|_, plan| {
        plan.status != PlanStatus::Planned
            || plan.receipt.is_some()
            || plan.reserved_amount.is_some()
    });
    state
        .fund_withdrawal_plans
        .retain(|_, plan| plan.status != PlanStatus::Planned || plan.receipt.is_some());
    state
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use candid::{encode_one, Nat, Principal};

    use super::drop_plans_that_never_started;
    use crate::{
        api::admin::params::FundType,
        migrations::{into_current, tests::legacy_state},
        types::{
            plans::{DepositPlan, FundWithdrawalPlan, PlanStatus, WithdrawalPlan},
            state::StableState,
            user::{DepositId, User, WithdrawalId},
        },
    };

    fn user() -> User {
        User(Principal::from_slice(&[7]))
    }

    fn deposit(id: &str, status: PlanStatus) -> DepositPlan {
        DepositPlan {
            deposit_id: DepositId(id.to_owned()),
            user: user(),
            asset_id: "ICP".to_owned(),
            amount: Nat::from(5_u8),
            status,
            idempotency_ns: 1_u64.into(),
            receipt: None,
            uncertain_attempts: None,
            transfer_retry: None,
            trace: None,
        }
    }

    fn withdrawal(id: &str, status: PlanStatus, reserved_amount: Option<u128>) -> WithdrawalPlan {
        WithdrawalPlan {
            withdrawal_id: WithdrawalId(id.to_owned()),
            user: user(),
            asset_id: "ICP".to_owned(),
            amount: Nat::from(5_u8),
            to_account: (user().principal(), None),
            status,
            idempotency_ns: 1_u64.into(),
            receipt: None,
            reserved_amount,
            reserved_cash_usd: None,
            uncertain_attempts: Some(0),
            reserved_domain: None,
            transfer_retry: None,
            asset: None,
            trace: None,
        }
    }

    fn fund_withdrawal(id: &str, status: PlanStatus) -> FundWithdrawalPlan {
        FundWithdrawalPlan {
            request_id: id.to_owned(),
            fund_type: FundType::Treasury,
            asset_id: "ICP".to_owned(),
            amount: 5,
            to: user().principal(),
            status,
            idempotency_ns: 1_u64.into(),
            receipt: None,
            uncertain_attempts: Some(0),
            transfer_retry: None,
            asset: None,
            trace: None,
        }
    }

    /// One plan of each kind in every state a plan without a receipt can be saved in.
    fn earlier_state() -> StableState {
        let mut state = into_current(legacy_state(BTreeMap::new()));
        for status in [PlanStatus::Planned, PlanStatus::Executing] {
            let id = format!("{status:?}");
            state.deposit_plans.insert(
                (user(), DepositId(id.clone())),
                deposit(&id, status.clone()),
            );
            state.withdrawal_plans.insert(
                (user(), WithdrawalId(id.clone())),
                withdrawal(&id, status.clone(), None),
            );
            state
                .fund_withdrawal_plans
                .insert(id.clone(), fund_withdrawal(&id, status));
        }
        state.withdrawal_plans.insert(
            (user(), WithdrawalId("reserved".to_owned())),
            withdrawal("reserved", PlanStatus::Planned, Some(5)),
        );
        state
    }

    #[test]
    fn plans_that_never_started_are_dropped_and_the_others_kept() {
        let state = drop_plans_that_never_started(earlier_state());

        let executing = "Executing".to_owned();
        let deposits: Vec<&DepositId> = state.deposit_plans.keys().map(|(_, id)| id).collect();
        assert_eq!(deposits, vec![&DepositId(executing.clone())]);
        let withdrawals: Vec<&WithdrawalId> =
            state.withdrawal_plans.keys().map(|(_, id)| id).collect();
        assert_eq!(
            withdrawals,
            vec![
                &WithdrawalId(executing.clone()),
                &WithdrawalId("reserved".to_owned())
            ]
        );
        let funds: Vec<&String> = state.fund_withdrawal_plans.keys().collect();
        assert_eq!(funds, vec![&executing]);
    }

    #[test]
    fn a_second_run_changes_nothing() {
        let once = drop_plans_that_never_started(earlier_state());
        let expected = encode_one(once.clone()).unwrap();

        let twice = drop_plans_that_never_started(once);

        assert_eq!(encode_one(twice).unwrap(), expected);
    }
}
