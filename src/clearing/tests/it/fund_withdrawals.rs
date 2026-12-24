//! Withdrawals of the Treasury (`withdraw_fund`, `cancel_fund_withdrawal`): paid once, given back
//! only when the ledger proves that nothing moved.

use core::time::Duration;

use candid::{Nat, Principal};
use clearing::api::admin::{
    errors::{CancelFundWithdrawalError, WithdrawFundError},
    params::{CancelFundWithdrawalParams, FundType, WithdrawFundParams},
    results::{CancelFundWithdrawalResult, GetFundsResult, WithdrawFundResult},
};
use icrc_ledger_types::icrc1::transfer::{TransferArg, TransferError};

use crate::utils::{
    assertions::{assert_ok_value, assert_unauthorized},
    balances::ledger_balance,
    test_environment::{test_user, TestSetup},
    PicCanisterTrait as _,
};

const ONE_ICP: u128 = 100_000_000;
const TREASURY: u128 = 5 * ONE_ICP;

/// A clearing whose Treasury holds ICP. Fees are booked in the internal unit, which no ledger pays
/// out, so no call fills it with an asset that can be withdrawn: the balance is written in the
/// saved state.
struct Funds {
    env: TestSetup,
    recipient: Principal,
}

impl Funds {
    /// `on_the_ledger` is what the main account of the clearing really holds.
    fn new(on_the_ledger: u128) -> Self {
        let env = TestSetup::with_icp();
        env.rewrite_clearing_state(|state| {
            state.treasury = [("ICP".to_owned(), TREASURY)].into();
        });
        // The controller is the minting account of the test ledger.
        let minted: Result<Nat, TransferError> = assert_ok_value(env.ledgers["ICP"].update(
            env.controller,
            "icrc1_transfer",
            (TransferArg {
                from_subaccount: None,
                to: env.clearing.canister_id().into(),
                fee: None,
                created_at_time: None,
                memo: None,
                amount: Nat::from(on_the_ledger),
            },),
        ));
        assert!(minted.is_ok(), "got {minted:?}");

        Self {
            env,
            recipient: test_user(95),
        }
    }

    fn withdraw(&self, request_id: &str, amount: u128) -> WithdrawFundResult {
        assert_ok_value(self.env.clearing.update(
            self.env.controller,
            "withdraw_fund",
            (WithdrawFundParams {
                request_id: request_id.to_owned(),
                fund_type: FundType::Treasury,
                asset_id: "ICP".to_owned(),
                amount,
                to: self.recipient,
            },),
        ))
    }

    fn cancel(&self, request_id: &str) -> CancelFundWithdrawalResult {
        assert_ok_value(self.env.clearing.update(
            self.env.controller,
            "cancel_fund_withdrawal",
            (CancelFundWithdrawalParams {
                request_id: request_id.to_owned(),
            },),
        ))
    }

    fn treasury(&self) -> u128 {
        let funds: GetFundsResult = assert_ok_value(self.env.clearing.query(
            self.env.controller,
            "get_funds",
            (),
        ));
        funds.treasury.get("ICP").copied().unwrap_or(0)
    }

    fn received(&self) -> u128 {
        ledger_balance(&self.env, "ICP", self.recipient.into())
    }
}

#[test]
fn a_treasury_withdrawal_is_paid_once() {
    let funds = Funds::new(TREASURY);

    let WithdrawFundResult::Ok(block) = funds.withdraw("payout", ONE_ICP) else {
        panic!("the withdrawal was refused");
    };
    let again = funds.withdraw("payout", ONE_ICP);

    assert!(
        matches!(&again, WithdrawFundResult::Ok(same) if *same == block),
        "got {again:?}"
    );
    assert_eq!(funds.received(), ONE_ICP);
    assert_eq!(funds.treasury(), TREASURY - ONE_ICP);
    let cancelled = funds.cancel("payout");
    assert!(
        matches!(
            cancelled,
            CancelFundWithdrawalResult::Err(CancelFundWithdrawalError::InvalidPlanStatus)
        ),
        "got {cancelled:?}"
    );
}

#[test]
fn a_withdrawal_the_ledger_refuses_goes_back_to_the_treasury() {
    let funds = Funds::new(ONE_ICP);

    let refused = funds.withdraw("too_much", 2 * ONE_ICP);

    assert!(
        matches!(
            refused,
            WithdrawFundResult::Err(WithdrawFundError::TransferFailed(_))
        ),
        "got {refused:?}"
    );
    assert_eq!(funds.received(), 0);
    assert_eq!(funds.treasury(), TREASURY);
}

/// While the outcome of the transfer is unknown the amount stays out of the Treasury and cannot be
/// cancelled back into it. Once the ledger calls the transfer too old and its history does not hold
/// it, the cancellation gives it back.
#[test]
fn an_unresolved_withdrawal_is_cancelled_only_once_the_ledger_proves_nothing_moved() {
    let funds = Funds::new(TREASURY);
    // Nothing is sent to a ledger the clearing has not learned to read the history of, so it pays
    // one withdrawal first.
    let paid = funds.withdraw("first", ONE_ICP);
    assert!(matches!(paid, WithdrawFundResult::Ok(_)), "got {paid:?}");
    let treasury = funds.treasury();
    funds.env.stop_ledger("ICP");
    let unresolved = funds.withdraw("in_transit", ONE_ICP);
    assert!(
        matches!(
            unresolved,
            WithdrawFundResult::Err(WithdrawFundError::TransferUnresolved(_))
        ),
        "got {unresolved:?}"
    );

    let early = funds.cancel("in_transit");
    assert!(
        matches!(
            early,
            CancelFundWithdrawalResult::Err(CancelFundWithdrawalError::TransferUnresolved(_))
        ),
        "got {early:?}"
    );
    assert_eq!(funds.treasury(), treasury - ONE_ICP);

    // Past the ledger's deduplication window. The time passes while the ledger is still stopped,
    // so no automatic pass can pay the withdrawal first.
    funds.env.pic.advance_time(Duration::from_hours(25));
    funds.env.start_ledger("ICP");
    let cancelled = funds.cancel("in_transit");

    assert!(
        matches!(cancelled, CancelFundWithdrawalResult::Ok),
        "got {cancelled:?}"
    );
    assert_eq!(funds.treasury(), treasury);
    assert_eq!(funds.received(), ONE_ICP);
}

#[test]
fn only_a_controller_withdraws_or_cancels() {
    let funds = Funds::new(TREASURY);
    let outsider = test_user(96);

    let withdrawn = funds.env.clearing.update::<WithdrawFundResult, _>(
        outsider,
        "withdraw_fund",
        (WithdrawFundParams {
            request_id: "outsider".to_owned(),
            fund_type: FundType::Treasury,
            asset_id: "ICP".to_owned(),
            amount: ONE_ICP,
            to: outsider,
        },),
    );
    let cancelled = funds.env.clearing.update::<CancelFundWithdrawalResult, _>(
        outsider,
        "cancel_fund_withdrawal",
        (CancelFundWithdrawalParams {
            request_id: "outsider".to_owned(),
        },),
    );

    assert_unauthorized(&withdrawn);
    assert_unauthorized(&cancelled);
    assert_eq!(funds.treasury(), TREASURY);
}
