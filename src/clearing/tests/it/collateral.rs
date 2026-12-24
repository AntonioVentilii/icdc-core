use core::time::Duration;

use candid::{decode_one, encode_one, Nat, Principal};
use clearing::{
    api::{
        account::{params::GetAccountStateParams, results::GetAccountStateResult},
        admin::{
            params::{
                ReassignAccountParams, UpdateCollateralAllowedDomainsParams,
                UpdateCollateralAssetParams,
            },
            results::{
                ReassignAccountResult, StalledWithdrawals, UpdateCollateralAllowedDomainsResult,
            },
        },
        collateral::{
            errors::{DepositCollateralError, WithdrawCollateralError},
            params::{DepositCollateralParams, WithdrawCollateralParams},
            results::{DepositCollateralResult, WithdrawCollateralResult},
        },
    },
    types::{
        payment::PendingReason,
        user::{DepositId, User, WithdrawalId},
    },
};
use icrc_ledger_types::{
    icrc1::{
        account::Account,
        transfer::{TransferArg, TransferError},
    },
    icrc2::approve::{ApproveArgs, ApproveError},
};
use shared::types::{
    asset::errors::AssetError, evm::NativeEvmAsset, Asset, BalanceDomain, CollateralAssetConfig,
    CollateralAssetInfo,
};

use crate::utils::{
    assertions::{assert_decimal_eq, assert_ok_value},
    balances::{ledger_balance, settlement_balance},
    constants::ICP_FEE,
    test_environment::{test_user, TestSetup},
    trade_helper::TradeHelperTrait,
    PicCanisterTrait,
};

#[test]
fn list_collateral_assets_returns_what_the_fixture_registers() {
    let env = TestSetup::with_all_ledgers();
    let user = test_user(50);

    let assets: Vec<CollateralAssetInfo> = assert_ok_value(
        env.clearing
            .query::<Vec<CollateralAssetInfo>, _>(user, "list_collateral_assets", ()),
    );

    assert_eq!(
        assets.len(),
        2,
        "ICP and ckUSDC should be registered via with_all_ledgers()"
    );
}

#[test]
fn list_collateral_assets_after_registration() {
    let env = TestSetup::with_all_ledgers();
    let user = test_user(51);

    let params = UpdateCollateralAssetParams {
        config: CollateralAssetConfig {
            asset_id: "ETH".to_owned(),
            asset: Asset::NativeEvm(NativeEvmAsset {
                chain_id: 1,
                decimals: 18,
            }),
            symbol: "ETH".to_owned(),
            decimals: 18,
            is_enabled: true,
            oracle_id: None,
            allowed_balance_domains: vec![BalanceDomain::Settlement, BalanceDomain::Playground],
        },
    };

    assert_ok_value(env.clearing.update::<(), _>(
        env.controller,
        "update_collateral_asset",
        (params,),
    ));

    let assets: Vec<CollateralAssetInfo> = assert_ok_value(
        env.clearing
            .query::<Vec<CollateralAssetInfo>, _>(user, "list_collateral_assets", ()),
    );

    assert_eq!(assets.len(), 3);
    assert!(assets.iter().any(|a| a.config.asset_id == "ETH"));
}

#[test]
fn list_collateral_assets_with_metrics() {
    let env = TestSetup::with_all_ledgers();
    let user = test_user(52);

    env.setup_evm_asset("ETH", "ETH", 18, 3_000_000_000, 6, 500);

    let assets: Vec<CollateralAssetInfo> = assert_ok_value(
        env.clearing
            .query::<Vec<CollateralAssetInfo>, _>(user, "list_collateral_assets", ()),
    );

    assert_eq!(assets.len(), 3);

    let metrics = assets[0].metrics.as_ref().expect("Metrics should be set");
    assert_decimal_eq(&metrics.price_usd, 3_000_000_000, 6);

    assert_eq!(metrics.haircut_bps, 500);
}

#[test]
fn deposit_collateral_unsupported_asset() {
    let env = TestSetup::default();
    let user = test_user(53);

    let params = DepositCollateralParams {
        deposit_id: DepositId("dep_1".to_owned()),
        domain: None,
        asset_id: "NONEXISTENT".to_owned(),
        amount: Nat::from(1_000_000_u64),
    };

    let result: DepositCollateralResult = assert_ok_value(
        env.clearing
            .update::<DepositCollateralResult, _>(user, "deposit_collateral", (params,)),
    );

    assert!(
        matches!(
            result,
            DepositCollateralResult::Err(DepositCollateralError::Asset(
                AssetError::UnsupportedAsset
            ))
        ),
        "got {result:?}"
    );
}

#[test]
fn deposit_collateral_rejects_disallowed_domain() {
    let env = TestSetup::with_icp();
    let user = test_user(54);

    let domains_upd: UpdateCollateralAllowedDomainsResult = env
        .clearing
        .update(
            env.controller,
            "update_collateral_allowed_domains",
            (UpdateCollateralAllowedDomainsParams {
                asset_id: "ICP".to_owned(),
                allowed_balance_domains: vec![BalanceDomain::Playground],
            },),
        )
        .unwrap();
    assert!(
        matches!(domains_upd, UpdateCollateralAllowedDomainsResult::Ok),
        "expected Ok, got {domains_upd:?}"
    );

    let icp_ledger = env.ledgers["ICP"].canister_id();
    let approve_params = ApproveArgs {
        from_subaccount: None,
        spender: env.clearing.canister_id().into(),
        amount: Nat::from(200_000_000_u64),
        expected_allowance: None,
        expires_at: None,
        fee: None,
        memo: None,
        created_at_time: None,
    };
    let approve_bytes = env
        .pic
        .update_call(
            icp_ledger,
            user,
            "icrc2_approve",
            encode_one(approve_params).unwrap(),
        )
        .expect("ICP approve failed");
    let approve_res: Result<Nat, ApproveError> = decode_one(&approve_bytes).unwrap();
    approve_res.expect("approve error");
    env.pic.tick();

    let params = DepositCollateralParams {
        deposit_id: DepositId("dep_bad_domain".to_owned()),
        domain: Some(BalanceDomain::Settlement),
        asset_id: "ICP".to_owned(),
        amount: Nat::from(1_000_000_u64),
    };
    let result: DepositCollateralResult = env
        .clearing
        .update::<DepositCollateralResult, _>(user, "deposit_collateral", (params,))
        .unwrap();

    match result {
        DepositCollateralResult::Err(DepositCollateralError::DomainNotAllowed {
            domain,
            asset_id,
        }) => {
            assert_eq!(domain, BalanceDomain::Settlement);
            assert_eq!(asset_id, "ICP");
        }
        other => panic!("Expected DomainNotAllowed, got {other:?}"),
    }
}

#[test]
fn deposit_and_domain_isolation() {
    let env = TestSetup::with_all_ledgers();
    let user = test_user(54);

    let icp_ledger = env.ledgers["ICP"].canister_id();

    // ICP is already registered by default, but we might want to update metrics if needed?
    // Actually, TestSetup::default() already sets metrics. So we can just remove this.

    // 1.5 Approve Clearing to spend user's tokens
    let approve_params = ApproveArgs {
        from_subaccount: None,
        spender: env.clearing.canister_id().into(),
        amount: Nat::from(2_000_000_000_u64), // enough for all deposits + fees
        expected_allowance: None,
        expires_at: None,
        fee: None,
        memo: None,
        created_at_time: None,
    };

    let icp_approve_bytes = env
        .pic
        .update_call(
            icp_ledger,
            user,
            "icrc2_approve",
            encode_one(approve_params.clone()).unwrap(),
        )
        .expect("ICP Approval call failed");
    let icp_approve_res: Result<Nat, ApproveError> =
        decode_one(&icp_approve_bytes).expect("Failed to decode ICP approval");
    icp_approve_res.expect("ICP Approval error");
    env.pic.tick();

    let ckusdc_ledger = env.ledgers["ckUSDC"].canister_id();
    let ckusdc_approve_bytes = env
        .pic
        .update_call(
            ckusdc_ledger,
            user,
            "icrc2_approve",
            encode_one(approve_params).unwrap(),
        )
        .expect("ckUSDC Approval call failed");
    let ckusdc_approve_res: Result<Nat, ApproveError> =
        decode_one(&ckusdc_approve_bytes).expect("Failed to decode ckUSDC approval");
    ckusdc_approve_res.expect("ckUSDC Approval error");
    env.pic.tick();

    // 2. Deposit ICP into Settlement
    let dep_1 = DepositCollateralParams {
        deposit_id: DepositId("DEP_ICP_SETTLE".to_owned()),
        asset_id: "ICP".to_owned(),
        amount: Nat::from(100_000_000_u64), // 1 ICP
        domain: Some(BalanceDomain::Settlement),
    };
    let res1 = env
        .clearing
        .update::<DepositCollateralResult, _>(user, "deposit_collateral", (dep_1,))
        .expect("Failed to call deposit_collateral");
    match res1 {
        DepositCollateralResult::Ok => {}
        DepositCollateralResult::Err(e) => panic!("Deposit 1 failed: {e:?}"),
    }
    env.pic.tick();

    // 3. Deposit ICP into Playground
    let dep_2 = DepositCollateralParams {
        deposit_id: DepositId("DEP_ICP_PLAY".to_owned()),
        asset_id: "ICP".to_owned(),
        amount: Nat::from(50_000_000_u64), // 0.5 ICP
        domain: Some(BalanceDomain::Playground),
    };
    let res2 = env
        .clearing
        .update::<DepositCollateralResult, _>(user, "deposit_collateral", (dep_2,))
        .expect("Failed to call deposit_collateral");
    match res2 {
        DepositCollateralResult::Ok => {}
        DepositCollateralResult::Err(e) => panic!("Deposit 2 failed: {e:?}"),
    }
    env.pic.tick();

    // 4. Deposit ckUSDC into Settlement
    env.deposit_collateral(
        user,
        "ckUSDC",
        Nat::from(10_000_000_u64), // 10 ckUSDC (decimal 6)
        Some(BalanceDomain::Settlement),
    );
    env.pic.tick();

    // 5. Verify Isolation
    let assets: Vec<CollateralAssetInfo> = assert_ok_value(
        env.clearing
            .query::<Vec<CollateralAssetInfo>, _>(user, "list_collateral_assets", ()),
    );
    assert!(!assets.is_empty());

    // Check Settlement balances
    let state_settle = env
        .clearing
        .update::<GetAccountStateResult, _>(
            user,
            "get_account_state",
            (GetAccountStateParams {
                refresh: None,
                domain: Some(BalanceDomain::Settlement),
            },),
        )
        .expect("Failed to call get_account_state");

    if let GetAccountStateResult::Ok(resp) = state_settle {
        let icp_bal = resp
            .state
            .get_balance(BalanceDomain::Settlement, &"ICP".to_owned());
        let ckusdc_bal = resp
            .state
            .get_balance(BalanceDomain::Settlement, &"ckUSDC".to_owned());
        assert_eq!(icp_bal, 100_000_000);
        assert_eq!(ckusdc_bal, 10_000_000);
    } else {
        panic!("Failed to get account state for Settlement: {state_settle:?}");
    }

    // Check Playground balances
    let state_play: GetAccountStateResult = assert_ok_value(env.clearing.update(
        user,
        "get_account_state",
        (GetAccountStateParams {
            refresh: None,
            domain: Some(BalanceDomain::Playground),
        },),
    ));

    if let GetAccountStateResult::Ok(resp) = state_play {
        let icp_bal = resp
            .state
            .get_balance(BalanceDomain::Playground, &"ICP".to_owned());
        let ckusdc_bal = resp
            .state
            .get_balance(BalanceDomain::Playground, &"ckUSDC".to_owned());
        assert_eq!(icp_bal, 50_000_000);
        assert_eq!(ckusdc_bal, 0); // ckUSDC should not be in Playground
    } else {
        panic!("Failed to get account state for Playground: {state_play:?}");
    }
}

fn wallet(owner: Principal) -> Account {
    Account {
        owner,
        subaccount: None,
    }
}

fn withdraw_icp(
    env: &TestSetup,
    user: Principal,
    withdrawal_id: &str,
    amount: u128,
) -> WithdrawCollateralResult {
    decode_one(
        &env.pic
            .update_call(
                env.clearing.canister_id(),
                user,
                "withdraw_collateral",
                withdraw_icp_args(withdrawal_id, amount),
            )
            .unwrap(),
    )
    .unwrap()
}

fn withdraw_icp_args(withdrawal_id: &str, amount: u128) -> Vec<u8> {
    encode_one(WithdrawCollateralParams {
        amount: Nat::from(amount),
        asset_id: "ICP".to_owned(),
        withdrawal_id: WithdrawalId(withdrawal_id.to_owned()),
        domain: Some(BalanceDomain::Settlement),
    })
    .unwrap()
}

/// Two withdrawals of the same asset with different ids, submitted in the same
/// round: whichever reaches the canister second finds the other suspended at
/// its ledger transfer, and is refused instead of interleaving with it. The
/// order of two messages in one round is the subnet's choice, not the
/// clearing's, so the test does not assume which of the two goes first.
#[test]
fn concurrent_withdrawals_of_the_same_asset_are_serialised() {
    let env = TestSetup::with_icp();
    let user = test_user(55);
    let deposit = 10_000_000_000_u128; // 100 ICP
    let withdrawal = 1_000_000_000_u128; // 10 ICP
    env.deposit_collateral(user, "ICP", Nat::from(deposit), None);
    env.pic.tick();

    let clearing = env.clearing.canister_id();
    let first = env
        .pic
        .submit_call(
            clearing,
            user,
            "withdraw_collateral",
            withdraw_icp_args("concurrent_1", withdrawal),
        )
        .unwrap();
    let second = env
        .pic
        .submit_call(
            clearing,
            user,
            "withdraw_collateral",
            withdraw_icp_args("concurrent_2", withdrawal),
        )
        .unwrap();

    let first: WithdrawCollateralResult = decode_one(&env.pic.await_call(first).unwrap()).unwrap();
    let second: WithdrawCollateralResult =
        decode_one(&env.pic.await_call(second).unwrap()).unwrap();

    let refused_id = match (&first, &second) {
        (
            WithdrawCollateralResult::Ok,
            WithdrawCollateralResult::Err(WithdrawCollateralError::OperationInProgress),
        ) => "concurrent_2",
        (
            WithdrawCollateralResult::Err(WithdrawCollateralError::OperationInProgress),
            WithdrawCollateralResult::Ok,
        ) => "concurrent_1",
        _ => panic!("expected one Ok and one OperationInProgress, got {first:?} and {second:?}"),
    };

    let after_first = ledger_balance(&env, "ICP", wallet(user));

    // The refused request left nothing behind: once the other call has
    // returned, the same id goes through on its own.
    let retried = withdraw_icp(&env, user, refused_id, withdrawal);
    assert!(
        matches!(retried, WithdrawCollateralResult::Ok),
        "got {retried:?}"
    );
    assert_eq!(
        ledger_balance(&env, "ICP", wallet(user)),
        after_first + withdrawal
    );
}

/// A withdrawal above the domain balance is refused before anything is
/// reserved, and leaves the balance untouched.
#[test]
fn withdrawal_above_the_balance_is_refused_up_front() {
    let env = TestSetup::with_icp();
    let user = test_user(56);
    let deposit = 1_000_000_000_u128; // 10 ICP
    env.deposit_collateral(user, "ICP", Nat::from(deposit), None);
    env.pic.tick();

    let res = withdraw_icp(&env, user, "too_much", deposit + 1);

    assert!(
        matches!(
            res,
            WithdrawCollateralResult::Err(WithdrawCollateralError::Asset(
                AssetError::InsufficientBalance { .. }
            ))
        ),
        "got {res:?}"
    );
    assert_eq!(settlement_balance(&env, user, "ICP"), deposit);
}

/// The ledger refuses the transfer (the custody subaccount cannot also pay
/// the fee on the whole balance): nothing moved, so the reservation goes back
/// at once and nothing is left for an operator to release.
#[test]
fn ledger_rejection_refunds_the_withdrawal() {
    let env = TestSetup::with_icp();
    let user = test_user(57);
    let deposit = 1_000_000_000_u128; // 10 ICP
    env.deposit_collateral(user, "ICP", Nat::from(deposit), None);
    env.pic.tick();
    let wallet_before = ledger_balance(&env, "ICP", wallet(user));

    let res = withdraw_icp(&env, user, "whole_balance", deposit);

    assert!(
        matches!(
            res,
            WithdrawCollateralResult::Err(WithdrawCollateralError::Asset(
                AssetError::LedgerRejected { .. }
            ))
        ),
        "got {res:?}"
    );
    assert_eq!(settlement_balance(&env, user, "ICP"), deposit);
    assert_eq!(ledger_balance(&env, "ICP", wallet(user)), wallet_before);

    // The same id starts from scratch: it is validated and refused again,
    // and the balance is still whole, not given back twice.
    let res = withdraw_icp(&env, user, "whole_balance", deposit);
    assert!(
        matches!(res, WithdrawCollateralResult::Err(_)),
        "got {res:?}"
    );
    assert_eq!(settlement_balance(&env, user, "ICP"), deposit);

    // The withdrawal ended with nothing sent, so its id is free again: what
    // the custody subaccount can pay goes through under it.
    let payable = deposit - ICP_FEE;
    let res = withdraw_icp(&env, user, "whole_balance", payable);
    assert!(matches!(res, WithdrawCollateralResult::Ok), "got {res:?}");
    assert_eq!(
        ledger_balance(&env, "ICP", wallet(user)),
        wallet_before + payable
    );

    // A paid withdrawal keeps its id bound to its asset and amount.
    let res = withdraw_icp(&env, user, "whole_balance", payable - 1);
    assert!(
        matches!(
            res,
            WithdrawCollateralResult::Err(WithdrawCollateralError::WithdrawalIdInUse { .. })
        ),
        "got {res:?}"
    );
    assert_eq!(
        ledger_balance(&env, "ICP", wallet(user)),
        wallet_before + payable
    );
}

/// The ledger cannot be reached, so the transfer's outcome is unknown: the
/// reservation stays (no refund that the transfer could duplicate), and the
/// same request pays out exactly once when the ledger is back.
#[test]
fn unreachable_ledger_keeps_the_reservation_until_the_retry_lands() {
    let env = TestSetup::with_icp();
    let user = test_user(58);
    let deposit = 1_000_000_000_u128; // 10 ICP
    let withdrawal = 100_000_000_u128; // 1 ICP
    env.deposit_collateral(user, "ICP", Nat::from(deposit), None);
    env.pic.tick();
    let wallet_before = ledger_balance(&env, "ICP", wallet(user));

    let icp_ledger = env.ledgers["ICP"].canister_id();
    env.pic
        .stop_canister(icp_ledger, Some(env.controller))
        .expect("stopping the ICP ledger failed");

    let res = withdraw_icp(&env, user, "unreachable", withdrawal);

    assert!(
        matches!(
            res,
            WithdrawCollateralResult::Err(WithdrawCollateralError::TransferUnresolved(
                PendingReason::OutcomeUnknown {
                    error: AssetError::CallError { .. }
                }
            ))
        ),
        "got {res:?}"
    );
    assert_eq!(settlement_balance(&env, user, "ICP"), deposit - withdrawal);

    env.pic
        .start_canister(icp_ledger, Some(env.controller))
        .expect("starting the ICP ledger failed");

    for _ in 0..2 {
        let res = withdraw_icp(&env, user, "unreachable", withdrawal);
        assert!(matches!(res, WithdrawCollateralResult::Ok), "got {res:?}");
    }
    assert_eq!(settlement_balance(&env, user, "ICP"), deposit - withdrawal);
    assert_eq!(
        ledger_balance(&env, "ICP", wallet(user)),
        wallet_before + withdrawal
    );
}

/// Lets `elapsed` pass so the withdrawal heartbeat sweeps, then lets the
/// staggered resend timers it armed fire and their ledger calls complete.
fn run_withdrawal_sweep(env: &TestSetup, elapsed: Duration) {
    env.pic.advance_time(elapsed);
    env.pic.tick();
    env.pic.advance_time(Duration::from_secs(1));
    for _ in 0..10 {
        env.pic.tick();
    }
}

/// After the ledger comes back, the heartbeat resends a withdrawal whose
/// transfer failed in transit: it pays out without its owner calling again.
#[test]
fn heartbeat_resends_a_withdrawal_whose_transfer_failed_in_transit() {
    let env = TestSetup::with_icp();
    let user = test_user(54);
    let deposit = 1_000_000_000_u128; // 10 ICP
    let withdrawal = 100_000_000_u128; // 1 ICP
    env.deposit_collateral(user, "ICP", Nat::from(deposit), None);
    env.pic.tick();
    let wallet_before = ledger_balance(&env, "ICP", wallet(user));

    let icp_ledger = env.ledgers["ICP"].canister_id();
    env.pic
        .stop_canister(icp_ledger, Some(env.controller))
        .expect("stopping the ICP ledger failed");
    let res = withdraw_icp(&env, user, "heartbeat", withdrawal);
    assert!(
        matches!(res, WithdrawCollateralResult::Err(_)),
        "got {res:?}"
    );
    env.pic
        .start_canister(icp_ledger, Some(env.controller))
        .expect("starting the ICP ledger failed");

    // Past the first backoff (5 minutes) and the heartbeat interval.
    run_withdrawal_sweep(&env, Duration::from_mins(6));

    assert_eq!(
        ledger_balance(&env, "ICP", wallet(user)),
        wallet_before + withdrawal
    );
    assert_eq!(settlement_balance(&env, user, "ICP"), deposit - withdrawal);

    // The owner's own retry now finds the plan finalised: nothing is paid twice.
    let res = withdraw_icp(&env, user, "heartbeat", withdrawal);
    assert!(matches!(res, WithdrawCollateralResult::Ok), "got {res:?}");
    assert_eq!(
        ledger_balance(&env, "ICP", wallet(user)),
        wallet_before + withdrawal
    );
}

/// A ledger that stays unreachable leaves the plan unresolved pass after pass;
/// the plan keeps its reservation and is listed for an operator.
#[test]
fn withdrawal_out_of_automatic_attempts_is_listed_as_stalled() {
    let env = TestSetup::with_icp();
    let user = test_user(55);
    let deposit = 1_000_000_000_u128; // 10 ICP
    let withdrawal = 100_000_000_u128; // 1 ICP
    env.deposit_collateral(user, "ICP", Nat::from(deposit), None);
    env.pic.tick();

    let icp_ledger = env.ledgers["ICP"].canister_id();
    env.pic
        .stop_canister(icp_ledger, Some(env.controller))
        .expect("stopping the ICP ledger failed");
    let res = withdraw_icp(&env, user, "stalled", withdrawal);
    assert!(
        matches!(res, WithdrawCollateralResult::Err(_)),
        "got {res:?}"
    );

    // Every backoff is at most four hours, so each sweep below runs one more
    // pass, more than it takes for the plan to be listed.
    for _ in 0..15 {
        run_withdrawal_sweep(&env, Duration::from_mins(4 * 60 + 1));
    }

    let stalled: StalledWithdrawals = env
        .clearing
        .query(env.controller, "list_stalled_withdrawals", ())
        .unwrap();
    let plan = stalled
        .collateral
        .iter()
        .find(|plan| plan.user == User(user))
        .expect("the withdrawal must be listed as stalled");
    assert_eq!(plan.reserved_amount, Some(withdrawal));
    assert!(stalled.funds.is_empty());
    assert_eq!(settlement_balance(&env, user, "ICP"), deposit - withdrawal);

    let res: Result<StalledWithdrawals, String> =
        env.clearing.query(user, "list_stalled_withdrawals", ());
    assert!(
        res.is_err(),
        "only controllers may list stalled withdrawals"
    );
}

/// A reservation made while its domain was allowed is still paid out after
/// the domain is taken off the asset: that check admits new reservations, it
/// does not hold back one already made.
#[test]
fn heartbeat_pays_out_a_reservation_whose_domain_was_disallowed_since() {
    let env = TestSetup::with_icp();
    let user = test_user(56);
    let deposit = 1_000_000_000_u128; // 10 ICP
    let withdrawal = 100_000_000_u128; // 1 ICP
    env.deposit_collateral(user, "ICP", Nat::from(deposit), None);
    env.pic.tick();
    let wallet_before = ledger_balance(&env, "ICP", wallet(user));

    let icp_ledger = env.ledgers["ICP"].canister_id();
    env.pic
        .stop_canister(icp_ledger, Some(env.controller))
        .expect("stopping the ICP ledger failed");
    let res = withdraw_icp(&env, user, "disallowed_since", withdrawal);
    assert!(
        matches!(res, WithdrawCollateralResult::Err(_)),
        "got {res:?}"
    );

    let res: UpdateCollateralAllowedDomainsResult = env
        .clearing
        .update(
            env.controller,
            "update_collateral_allowed_domains",
            (UpdateCollateralAllowedDomainsParams {
                asset_id: "ICP".to_owned(),
                allowed_balance_domains: vec![BalanceDomain::Playground],
            },),
        )
        .unwrap();
    assert!(
        matches!(res, UpdateCollateralAllowedDomainsResult::Ok),
        "got {res:?}"
    );
    env.pic
        .start_canister(icp_ledger, Some(env.controller))
        .expect("starting the ICP ledger failed");

    run_withdrawal_sweep(&env, Duration::from_mins(6));

    assert_eq!(
        ledger_balance(&env, "ICP", wallet(user)),
        wallet_before + withdrawal
    );
}

/// A withdrawal of `withdrawal` e8s of ICP by `user` whose transfer failed in
/// transit while the ledger was unreachable: the amount is reserved and the
/// outcome is unknown. The ledger is reachable again when this returns.
fn withdrawal_with_unknown_outcome(
    env: &TestSetup,
    user: Principal,
    withdrawal_id: &str,
    withdrawal: u128,
) {
    env.stop_ledger("ICP");
    let res = withdraw_icp(env, user, withdrawal_id, withdrawal);
    assert!(
        matches!(
            res,
            WithdrawCollateralResult::Err(WithdrawCollateralError::TransferUnresolved(
                PendingReason::OutcomeUnknown { .. }
            ))
        ),
        "got {res:?}"
    );
    env.start_ledger("ICP");
}

/// The transfer went through but its answer never reached the clearing. After
/// `elapsed`, a pass finds it in the ledger's history: the withdrawal is
/// recorded as paid, nothing is given back and nothing is sent a second time.
fn lost_answer_is_found_in_the_ledger_history(user_id: u8, elapsed: Duration) {
    let env = TestSetup::with_icp();
    let user = test_user(user_id);
    let deposit = 1_000_000_000_u128; // 10 ICP
    let withdrawal = 100_000_000_u128; // 1 ICP
    env.deposit_collateral(user, "ICP", Nat::from(deposit), None);
    env.pic.tick();
    let wallet_before = ledger_balance(&env, "ICP", wallet(user));

    withdrawal_with_unknown_outcome(&env, user, "lost_answer", withdrawal);
    let before_the_answer = env.remember_clearing();

    // The transfer lands...
    let res = withdraw_icp(&env, user, "lost_answer", withdrawal);
    assert!(matches!(res, WithdrawCollateralResult::Ok), "got {res:?}");
    assert_eq!(
        ledger_balance(&env, "ICP", wallet(user)),
        wallet_before + withdrawal
    );
    // ...and the clearing never learns it.
    env.forget_since(&before_the_answer);
    env.pic.advance_time(elapsed);

    for _ in 0..2 {
        let res = withdraw_icp(&env, user, "lost_answer", withdrawal);
        assert!(matches!(res, WithdrawCollateralResult::Ok), "got {res:?}");
    }
    assert_eq!(
        ledger_balance(&env, "ICP", wallet(user)),
        wallet_before + withdrawal,
        "the transfer must not be sent a second time"
    );
    assert_eq!(
        settlement_balance(&env, user, "ICP"),
        deposit - withdrawal,
        "a paid withdrawal must not be given back"
    );
}

/// Within the ledger's deduplication window, a retry of a withdrawal whose
/// answer was lost pays nothing more: the transfer is the same one, and the
/// ledger already holds it.
#[test]
fn a_retry_within_the_window_pays_once() {
    lost_answer_is_found_in_the_ledger_history(54, Duration::from_mins(10));
}

/// After the window, the ledger would refuse the same transfer as too old.
/// That is not taken for a failure: the history shows the transfer, so the
/// withdrawal is recorded as paid and nothing is given back.
#[test]
fn a_lost_answer_is_found_in_the_history_after_the_window() {
    lost_answer_is_found_in_the_ledger_history(55, Duration::from_hours(25));
}

/// The transfer never reached the ledger, and by the time the ledger is back
/// it refuses it as too old. The history, searched to the tip, does not hold
/// it: that proves it did not happen, so the heartbeat gives the reserved
/// amount back and ends the plan, with nobody calling.
#[test]
fn a_transfer_the_history_does_not_hold_is_given_back_after_the_window() {
    let env = TestSetup::with_icp();
    let user = test_user(56);
    let deposit = 1_000_000_000_u128; // 10 ICP
    let withdrawal = 100_000_000_u128; // 1 ICP
    env.deposit_collateral(user, "ICP", Nat::from(deposit), None);
    env.pic.tick();
    let wallet_before = ledger_balance(&env, "ICP", wallet(user));

    env.stop_ledger("ICP");
    let res = withdraw_icp(&env, user, "never_sent", withdrawal);
    assert!(
        matches!(
            res,
            WithdrawCollateralResult::Err(WithdrawCollateralError::TransferUnresolved(_))
        ),
        "got {res:?}"
    );
    assert_eq!(settlement_balance(&env, user, "ICP"), deposit - withdrawal);

    // The ledger stays away for longer than its deduplication window. Each
    // pass in between fails to read the history and changes nothing.
    for _ in 0..7 {
        run_withdrawal_sweep(&env, Duration::from_mins(4 * 60 + 1));
        assert_eq!(settlement_balance(&env, user, "ICP"), deposit - withdrawal);
    }
    env.start_ledger("ICP");

    run_withdrawal_sweep(&env, Duration::from_mins(4 * 60 + 1));

    assert_eq!(settlement_balance(&env, user, "ICP"), deposit);
    assert_eq!(ledger_balance(&env, "ICP", wallet(user)), wallet_before);
    let stalled: StalledWithdrawals = env
        .clearing
        .query(env.controller, "list_stalled_withdrawals", ())
        .unwrap();
    assert!(stalled.collateral.is_empty(), "the plan must be gone");

    // The id is free: the same request is a new withdrawal, paid once.
    let res = withdraw_icp(&env, user, "never_sent", withdrawal);
    assert!(matches!(res, WithdrawCollateralResult::Ok), "got {res:?}");
    assert_eq!(
        ledger_balance(&env, "ICP", wallet(user)),
        wallet_before + withdrawal
    );
    assert_eq!(settlement_balance(&env, user, "ICP"), deposit - withdrawal);
}

fn deposit_icp(
    env: &TestSetup,
    user: Principal,
    deposit_id: &str,
    amount: u128,
) -> DepositCollateralResult {
    env.clearing
        .update(
            user,
            "deposit_collateral",
            (DepositCollateralParams {
                amount: Nat::from(amount),
                asset_id: "ICP".to_owned(),
                deposit_id: DepositId(deposit_id.to_owned()),
                domain: Some(BalanceDomain::Settlement),
            },),
        )
        .unwrap()
}

fn approve_icp(env: &TestSetup, user: Principal, amount: u128) {
    let approved: Result<Nat, ApproveError> = env.ledgers["ICP"]
        .update(
            user,
            "icrc2_approve",
            (ApproveArgs {
                from_subaccount: None,
                spender: wallet(env.clearing.canister_id()),
                amount: Nat::from(amount),
                expected_allowance: None,
                expires_at: None,
                fee: None,
                memo: None,
                created_at_time: None,
            },),
        )
        .unwrap();
    approved.expect("approve failed");
}

/// A deposit whose answer was lost is credited once, from the ledger's
/// history, and a deposit the ledger refused leaves no plan behind: its id is
/// free for the next request.
#[test]
fn a_deposit_is_credited_once_from_the_ledger_history() {
    let env = TestSetup::with_icp();
    let user = test_user(57);
    let earlier = 100_000_000_u128; // 1 ICP
    let amount = 500_000_000_u128; // 5 ICP
    env.deposit_collateral(user, "ICP", Nat::from(earlier), None);
    env.pic.tick();
    // What is left of the helper's allowance is used up, so the next deposit
    // finds none.
    approve_icp(&env, user, 0);

    // No allowance: the ledger refuses, nothing moved, the plan ends.
    let res = deposit_icp(&env, user, "dep", amount);
    assert!(
        matches!(
            res,
            DepositCollateralResult::Err(DepositCollateralError::Asset(
                AssetError::LedgerRejected { .. }
            ))
        ),
        "got {res:?}"
    );
    approve_icp(&env, user, 10 * amount);

    env.stop_ledger("ICP");
    let res = deposit_icp(&env, user, "dep", amount);
    assert!(
        matches!(
            res,
            DepositCollateralResult::Err(DepositCollateralError::TransferUnresolved(
                PendingReason::OutcomeUnknown { .. }
            ))
        ),
        "got {res:?}"
    );
    env.start_ledger("ICP");
    let before_the_answer = env.remember_clearing();
    let wallet_before = ledger_balance(&env, "ICP", wallet(user));

    let res = deposit_icp(&env, user, "dep", amount);
    assert!(matches!(res, DepositCollateralResult::Ok), "got {res:?}");
    let wallet_after = ledger_balance(&env, "ICP", wallet(user));
    assert_eq!(wallet_after, wallet_before - amount - ICP_FEE);
    env.forget_since(&before_the_answer);
    assert_eq!(settlement_balance(&env, user, "ICP"), earlier);

    // An id names one deposit: another amount under it is refused.
    let res = deposit_icp(&env, user, "dep", amount + 1);
    assert!(
        matches!(
            res,
            DepositCollateralResult::Err(DepositCollateralError::DepositIdInUse { .. })
        ),
        "got {res:?}"
    );

    for _ in 0..2 {
        let res = deposit_icp(&env, user, "dep", amount);
        assert!(matches!(res, DepositCollateralResult::Ok), "got {res:?}");
    }
    assert_eq!(settlement_balance(&env, user, "ICP"), earlier + amount);
    assert_eq!(
        ledger_balance(&env, "ICP", wallet(user)),
        wallet_after,
        "the deposit must not be pulled a second time"
    );
}

/// What the check that never sends relies on (`probe_expired`): a ledger
/// calls a transfer created before its deduplication window too old whatever
/// the account holds, and one inside the window is refused for its balance.
/// So "too old" from an empty account is the ledger's word on the time alone.
#[test]
fn the_ledger_calls_an_old_transfer_too_old_whatever_the_balance() {
    let env = TestSetup::with_icp();
    let empty = Principal::from_slice(&[201, 7, 7]);
    let created_at_time = env.pic.get_time().as_nanos_since_unix_epoch();
    let send = || -> Result<Nat, TransferError> {
        env.ledgers["ICP"]
            .update(
                empty,
                "icrc1_transfer",
                (TransferArg {
                    from_subaccount: None,
                    to: wallet(test_user(54)),
                    amount: Nat::from(1_u8),
                    fee: None,
                    memo: None,
                    created_at_time: Some(created_at_time),
                },),
            )
            .unwrap()
    };

    let inside = send();
    assert!(
        matches!(inside, Err(TransferError::InsufficientFunds { .. })),
        "got {inside:?}"
    );

    env.pic.advance_time(Duration::from_hours(25));
    env.pic.tick();
    let outside = send();
    assert!(
        matches!(outside, Err(TransferError::TooOld)),
        "got {outside:?}"
    );
}

/// No transfer is asked for on an asset whose history the clearing cannot
/// read: a transfer whose answer were lost there could never be resolved. The
/// deposit is refused with an error that names the missing history, and it
/// leaves no plan behind: its owner's account can be reassigned right after.
#[test]
fn an_asset_without_a_readable_history_takes_no_transfer() {
    let env = TestSetup::with_icp();
    let user = test_user(58);
    env.deposit_collateral(user, "ICP", Nat::from(1_000_000_000_u128), None);
    env.setup_evm_asset("ETH", "ETH", 18, 3_000_000_000, 6, 500);

    for _ in 0..2 {
        let res: DepositCollateralResult = env
            .clearing
            .update(
                user,
                "deposit_collateral",
                (DepositCollateralParams {
                    amount: Nat::from(1_000_u64),
                    asset_id: "ETH".to_owned(),
                    deposit_id: DepositId("eth".to_owned()),
                    domain: Some(BalanceDomain::Settlement),
                },),
            )
            .unwrap();
        assert!(
            matches!(
                res,
                DepositCollateralResult::Err(DepositCollateralError::Asset(
                    AssetError::LedgerHistoryUnsupported { .. }
                ))
            ),
            "got {res:?}"
        );
    }

    let reassigned: ReassignAccountResult = env
        .clearing
        .update(
            env.controller,
            "admin_reassign_account",
            (ReassignAccountParams {
                reassignment_id: "after_refusal".to_owned(),
                old_owner: user,
                new_owner: Principal::from_slice(&[202, 7, 7]),
            },),
        )
        .unwrap();
    assert!(
        matches!(reassigned, ReassignAccountResult::Ok),
        "got {reassigned:?}"
    );
}
