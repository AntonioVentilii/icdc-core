use candid::{Nat, Principal};
use clearing::{
    api::{
        account::{
            errors::AccountStateError, params::GetPositionParams, results::GetAccountStateResult,
        },
        admin::{
            errors::{AdminCancelLimitOrdersError, ReassignAccountError},
            params::{AdminCancelLimitOrdersParams, ReassignAccountParams},
            results::{AdminCancelLimitOrdersResult, ReassignAccountResult},
        },
        collateral::{
            errors::DepositCollateralError,
            params::{DepositCollateralParams, WithdrawCollateralParams},
            results::{DepositCollateralResult, WithdrawCollateralResult},
        },
        trade::{
            errors::TradeError,
            params::{FreezePositionForTransferParams, ListOrdersParams, SubmitMarketOrderParams},
            results::{FreezePositionForTransferResult, SubmitMatchedTradeResult},
        },
    },
    types::{
        margin::Position,
        trade::{LimitOrder, OrderId, Side, TradeId, TransferId},
        user::{DepositId, User, WithdrawalId},
    },
    utils::account::derive_user_subaccount_for_canister,
};
use icrc_ledger_types::icrc1::account::Account;
use shared::types::{BalanceDomain, SeriesId};

use crate::utils::{
    assertions::assert_unauthorized,
    balances::{ledger_balance, settlement_balance, settlement_equity},
    constants::ICP_FEE,
    test_environment::{test_user, TestSetup},
    trade_helper::TradeHelperTrait,
    PicCanisterTrait,
};

/// A principal with no ledger balances and no prior clearing state, standing in
/// for a freshly derived signing key that takes over an existing account.
fn fresh_owner(id: u8) -> Principal {
    Principal::from_slice(&[id, 7, 7])
}

fn reassign(
    env: &TestSetup,
    caller: Principal,
    reassignment_id: &str,
    old_owner: Principal,
    new_owner: Principal,
) -> Result<ReassignAccountResult, String> {
    env.clearing.update(
        caller,
        "admin_reassign_account",
        (ReassignAccountParams {
            reassignment_id: reassignment_id.to_owned(),
            old_owner,
            new_owner,
        },),
    )
}

fn cancel_orders(
    env: &TestSetup,
    caller: Principal,
    owner: Principal,
    series_id: Option<SeriesId>,
) -> Result<AdminCancelLimitOrdersResult, String> {
    env.clearing.update(
        caller,
        "admin_cancel_limit_orders",
        (AdminCancelLimitOrdersParams { owner, series_id },),
    )
}

fn resting_order_ids(env: &TestSetup) -> Vec<OrderId> {
    let orders: Vec<LimitOrder> = env
        .clearing
        .query(
            env.controller,
            "list_orders",
            (ListOrdersParams { series_id: None },),
        )
        .unwrap();

    orders.into_iter().map(|o| o.order_id).collect()
}

fn settlement_reserved_margin(env: &TestSetup, caller: Principal) -> u128 {
    match settlement_equity(env, caller) {
        GetAccountStateResult::Ok(resp) => resp
            .state
            .get_reserved_margin_usd(BalanceDomain::Settlement),
        GetAccountStateResult::Err(e) => panic!("account state read failed: {e:?}"),
    }
}

/// Funds `owner` and rests one unmatched buy on each of two fresh series,
/// returning the two series ids.
fn rest_orders_on_two_series(env: &TestSetup, owner: Principal, prefix: &str) -> [SeriesId; 2] {
    env.deposit_collateral(owner, "ICP", Nat::from(10_000_000_000_u128), None);
    env.pic.tick();

    [1, 2].map(|n| {
        let series_id = env.add_binary_series(
            &format!("{prefix}-{n}"),
            1_000_000,
            BalanceDomain::Settlement,
        );
        let res = env.submit_limit_order(
            owner,
            &format!("{prefix}_rest_{n}"),
            series_id.clone(),
            Side::Buy,
            1,
            500_000,
        );
        assert!(
            matches!(res, SubmitMatchedTradeResult::Ok(_)),
            "got {res:?}"
        );
        series_id
    })
}

/// Funds `bystander` and rests one unmatched buy on `series_id` under the
/// order id `reassign_resume_bystander`.
fn rest_bystander_order(env: &TestSetup, bystander: Principal, series_id: SeriesId) {
    env.deposit_collateral(bystander, "ICP", Nat::from(10_000_000_000_u128), None);
    env.pic.tick();

    let res = env.submit_limit_order(
        bystander,
        "reassign_resume_bystander",
        series_id,
        Side::Buy,
        1,
        500_000,
    );
    assert!(
        matches!(res, SubmitMatchedTradeResult::Ok(_)),
        "got {res:?}"
    );
}

/// Asserts that `admin_cancel_limit_orders` refuses every principal in `locked`
/// with `AccountUnderReassignment` and leaves the bystander's order and
/// reserved margin as they were.
fn assert_admin_cancel_rejected_while_locked(
    env: &TestSetup,
    locked: [Principal; 2],
    bystander: Principal,
) {
    let bystander_reserved = settlement_reserved_margin(env, bystander);

    for principal in locked {
        let res = cancel_orders(env, env.controller, principal, None).unwrap();
        assert!(
            matches!(
                res,
                AdminCancelLimitOrdersResult::Err(
                    AdminCancelLimitOrdersError::AccountUnderReassignment { user }
                ) if user == User::from(principal)
            ),
            "got {res:?}"
        );
    }

    assert_eq!(
        resting_order_ids(env),
        vec![OrderId::from("reassign_resume_bystander".to_owned())]
    );
    assert_eq!(
        settlement_reserved_margin(env, bystander),
        bystander_reserved
    );
}

fn get_position(env: &TestSetup, caller: Principal, series_id: SeriesId) -> Option<Position> {
    env.clearing
        .query(
            caller,
            "get_position",
            (GetPositionParams {
                series_id,
                outcome_id: None,
            },),
        )
        .unwrap()
}

/// The clearing canister's custody subaccount for `owner`, i.e. where that
/// principal's deposits physically sit on the ledger.
fn custody_account(env: &TestSetup, owner: Principal) -> Account {
    let clearing_id = env.clearing.canister_id();

    Account {
        owner: clearing_id,
        subaccount: Some(derive_user_subaccount_for_canister(clearing_id, owner)),
    }
}

/// Opens a position for `seller` by fully matching their resting sell against a
/// market order from `buyer`, so the seller ends up with a position and no
/// resting order.
fn open_matched_position(
    env: &TestSetup,
    seller: Principal,
    buyer: Principal,
    underlying: &str,
) -> SeriesId {
    let series_id = env.add_binary_series(underlying, 1_000_000, BalanceDomain::Settlement);
    let order_id = format!("{underlying}_sell");

    let res = env.submit_limit_order(seller, &order_id, series_id.clone(), Side::Sell, 1, 500_000);
    assert!(matches!(res, SubmitMatchedTradeResult::Ok(_)));

    let matched: SubmitMatchedTradeResult = env
        .clearing
        .update(
            buyer,
            "submit_market_order",
            (SubmitMarketOrderParams {
                trade_id: TradeId::from(format!("{underlying}_match")),
                matching_order_id: OrderId::from(order_id),
                qty: None,
            },),
        )
        .unwrap();
    assert!(matches!(matched, SubmitMatchedTradeResult::Ok(_)));
    env.pic.tick();

    series_id
}

#[test]
fn admin_reassign_account_rejects_non_controller() {
    let env = TestSetup::default();

    let res = reassign(&env, env.user, "reassign_1", test_user(54), fresh_owner(90));

    assert_unauthorized(&res);
}

#[test]
fn admin_reassign_account_rejects_anonymous_owner() {
    let env = TestSetup::with_icp();
    let user_a = test_user(54);

    env.deposit_collateral(user_a, "ICP", Nat::from(10_000_000_000_u128), None);
    env.pic.tick();

    let res = reassign(
        &env,
        env.controller,
        "reassign_anon",
        user_a,
        Principal::anonymous(),
    )
    .unwrap();
    assert!(
        matches!(
            res,
            ReassignAccountResult::Err(ReassignAccountError::AnonymousOwner)
        ),
        "got {res:?}"
    );

    // Nothing moved: an account assigned to the anonymous principal could never
    // be reached again through the caller-gated APIs.
    assert!(matches!(
        settlement_equity(&env, user_a),
        GetAccountStateResult::Ok(_)
    ));
}

#[test]
fn admin_reassign_account_moves_balances_and_positions() {
    let env = TestSetup::with_icp();
    let user_a = test_user(54);
    let user_b = test_user(55);
    let new_owner = fresh_owner(91);

    let deposit = Nat::from(10_000_000_000_u128); // 100 ICP
    env.deposit_collateral(user_a, "ICP", deposit.clone(), None);
    env.deposit_collateral(user_b, "ICP", deposit, None);
    env.pic.tick();

    let series_id = open_matched_position(&env, user_a, user_b, "REASSIGN");

    let equity_before = match settlement_equity(&env, user_a) {
        GetAccountStateResult::Ok(resp) => resp.total_equity_usd,
        GetAccountStateResult::Err(e) => panic!("old owner state read failed: {e:?}"),
    };
    assert!(equity_before > Nat::from(0_u64));
    assert!(get_position(&env, user_a, series_id.clone()).is_some());

    let res = reassign(&env, env.controller, "reassign_move", user_a, new_owner).unwrap();
    assert!(matches!(res, ReassignAccountResult::Ok), "got {res:?}");

    // The new owner holds the full account: same equity, same position.
    match settlement_equity(&env, new_owner) {
        GetAccountStateResult::Ok(resp) => assert_eq!(resp.total_equity_usd, equity_before),
        GetAccountStateResult::Err(e) => panic!("new owner state read failed: {e:?}"),
    }
    let position = get_position(&env, new_owner, series_id.clone()).expect("position must move");
    assert_eq!(position.net_qty, -1);

    // The old owner is fully drained: no account state, no positions.
    match settlement_equity(&env, user_a) {
        GetAccountStateResult::Err(AccountStateError::NoAccountStateFound) => {}
        other => panic!("expected NoAccountStateFound for old owner, got {other:?}"),
    }
    assert!(get_position(&env, user_a, series_id).is_none());
}

/// The point of the custody sweep: after a reassignment the tokens really are
/// under the new principal, and the new owner can take them off the ledger.
#[test]
fn admin_reassign_account_moves_custody_funds() {
    let env = TestSetup::with_icp();
    let user_a = test_user(54);
    let new_owner = fresh_owner(94);

    let deposit = 10_000_000_000_u128; // 100 ICP
    env.deposit_collateral(user_a, "ICP", Nat::from(deposit), None);
    env.pic.tick();

    let old_custody = custody_account(&env, user_a);
    let new_custody = custody_account(&env, new_owner);

    assert_eq!(ledger_balance(&env, "ICP", old_custody), deposit);
    assert_eq!(ledger_balance(&env, "ICP", new_custody), 0);

    let res = reassign(&env, env.controller, "reassign_custody", user_a, new_owner).unwrap();
    assert!(matches!(res, ReassignAccountResult::Ok), "got {res:?}");
    env.pic.tick();

    // The old subaccount is emptied and the funds land under the new principal,
    // one ledger fee lighter.
    assert_eq!(
        ledger_balance(&env, "ICP", old_custody),
        0,
        "the old custody subaccount must not be left stranded"
    );
    assert_eq!(
        ledger_balance(&env, "ICP", new_custody),
        deposit - ICP_FEE,
        "the new owner's custody subaccount must hold the moved funds"
    );

    // The new owner can actually withdraw what their subaccount holds: the
    // whole balance, less the fee the withdrawal transfer itself burns.
    let withdrawal = deposit - 2 * ICP_FEE;
    let res: WithdrawCollateralResult = env
        .clearing
        .update(
            new_owner,
            "withdraw_collateral",
            (WithdrawCollateralParams {
                amount: Nat::from(withdrawal),
                asset_id: "ICP".to_owned(),
                withdrawal_id: WithdrawalId("reassign_custody_withdrawal".to_owned()),
                domain: Some(BalanceDomain::Settlement),
            },),
        )
        .unwrap();
    assert!(matches!(res, WithdrawCollateralResult::Ok), "got {res:?}");
    env.pic.tick();

    assert_eq!(ledger_balance(&env, "ICP", new_custody), 0);
    assert_eq!(
        ledger_balance(
            &env,
            "ICP",
            Account {
                owner: new_owner,
                subaccount: None,
            }
        ),
        withdrawal,
        "the new owner received the withdrawn tokens"
    );
    assert_eq!(
        settlement_balance(&env, new_owner, "ICP"),
        deposit - withdrawal
    );
}

/// Replaying a reassignment is a no-op, and the plan is what makes it one: a
/// fresh id for an account that has already moved finds no source account.
#[test]
fn admin_reassign_account_replay_is_idempotent() {
    let env = TestSetup::with_icp();
    let user_a = test_user(54);
    let new_owner = fresh_owner(93);

    let deposit = 10_000_000_000_u128;
    env.deposit_collateral(user_a, "ICP", Nat::from(deposit), None);
    env.pic.tick();

    let res = reassign(&env, env.controller, "reassign_replay", user_a, new_owner).unwrap();
    assert!(matches!(res, ReassignAccountResult::Ok), "got {res:?}");
    env.pic.tick();

    let new_custody = custody_account(&env, new_owner);
    let custody_after_first = ledger_balance(&env, "ICP", new_custody);
    assert_eq!(custody_after_first, deposit - ICP_FEE);

    // Same id: resumes a finished reassignment, moves nothing.
    let res = reassign(&env, env.controller, "reassign_replay", user_a, new_owner).unwrap();
    assert!(matches!(res, ReassignAccountResult::Ok), "got {res:?}");
    env.pic.tick();

    assert_eq!(
        ledger_balance(&env, "ICP", new_custody),
        custody_after_first
    );
    assert_eq!(settlement_balance(&env, new_owner, "ICP"), deposit);

    // New id: there is no longer an account under the old principal to move.
    let res = reassign(&env, env.controller, "reassign_replay_2", user_a, new_owner).unwrap();
    assert!(
        matches!(
            res,
            ReassignAccountResult::Err(ReassignAccountError::AccountNotFound)
        ),
        "got {res:?}"
    );
}

#[test]
fn admin_reassign_account_rejects_open_orders() {
    let env = TestSetup::with_icp();
    let user_a = test_user(56);

    env.deposit_collateral(user_a, "ICP", Nat::from(10_000_000_000_u128), None);
    env.pic.tick();

    // A resting order with no counterparty stays on the book.
    let series_id = env.add_binary_series("REASSIGN-ORD", 1_000_000, BalanceDomain::Settlement);
    let res = env.submit_limit_order(user_a, "reassign_rest", series_id, Side::Buy, 1, 500_000);
    assert!(matches!(res, SubmitMatchedTradeResult::Ok(_)));

    let res = reassign(
        &env,
        env.controller,
        "reassign_orders",
        user_a,
        fresh_owner(92),
    )
    .unwrap();
    assert!(
        matches!(
            res,
            ReassignAccountResult::Err(ReassignAccountError::OpenOrdersExist)
        ),
        "got {res:?}"
    );

    // Nothing moved: the old owner still has their account.
    assert!(matches!(
        settlement_equity(&env, user_a),
        GetAccountStateResult::Ok(_)
    ));
}

#[test]
fn admin_reassign_account_rejects_frozen_position_transfers() {
    let env = TestSetup::with_icp();
    let user_a = test_user(54);
    let user_b = test_user(55);
    let new_owner = fresh_owner(95);

    let deposit = 10_000_000_000_u128;
    env.deposit_collateral(user_a, "ICP", Nat::from(deposit), None);
    env.deposit_collateral(user_b, "ICP", Nat::from(deposit), None);
    env.pic.tick();

    let series_id = open_matched_position(&env, user_a, user_b, "REASSIGN-FROZEN");

    let proof: FreezePositionForTransferResult = env
        .clearing
        .update(
            env.controller,
            "freeze_position_for_transfer",
            (FreezePositionForTransferParams {
                transfer_id: TransferId::from("reassign_frozen".to_owned()),
                user: User(user_a),
                series_id,
                outcome_id: None,
                valuation_price: None,
            },),
        )
        .unwrap();
    assert!(
        matches!(proof, FreezePositionForTransferResult::Ok(Some(_))),
        "the position must be frozen for the test"
    );

    let balance_before = settlement_balance(&env, user_a, "ICP");
    let old_custody = custody_account(&env, user_a);
    let new_custody = custody_account(&env, new_owner);

    let res = reassign(&env, env.controller, "reassign_frozen", user_a, new_owner).unwrap();
    assert!(
        matches!(
            res,
            ReassignAccountResult::Err(ReassignAccountError::PendingPositionTransfersExist)
        ),
        "got {res:?}"
    );

    // Both sides are exactly as they were: the proof is bound to the old
    // principal, so neither the maps nor the custody funds may move.
    assert_eq!(settlement_balance(&env, user_a, "ICP"), balance_before);
    assert_eq!(ledger_balance(&env, "ICP", old_custody), deposit);
    assert_eq!(ledger_balance(&env, "ICP", new_custody), 0);
    match settlement_equity(&env, new_owner) {
        GetAccountStateResult::Err(AccountStateError::NoAccountStateFound) => {}
        other => panic!("expected NoAccountStateFound for the new owner, got {other:?}"),
    }
}

#[test]
fn admin_reassign_account_rejects_occupied_target() {
    let env = TestSetup::with_icp();
    let user_a = test_user(57);
    let user_b = test_user(58);

    env.deposit_collateral(user_a, "ICP", Nat::from(10_000_000_000_u128), None);
    env.deposit_collateral(user_b, "ICP", Nat::from(10_000_000_000_u128), None);
    env.pic.tick();

    let res = reassign(&env, env.controller, "reassign_occupied", user_a, user_b).unwrap();
    assert!(
        matches!(
            res,
            ReassignAccountResult::Err(ReassignAccountError::TargetAccountNotEmpty)
        ),
        "got {res:?}"
    );

    // No implicit merge happened: both accounts still stand on their own.
    assert!(matches!(
        settlement_equity(&env, user_a),
        GetAccountStateResult::Ok(_)
    ));
    assert!(matches!(
        settlement_equity(&env, user_b),
        GetAccountStateResult::Ok(_)
    ));
}

/// The recovery path: a custody sweep that cannot settle leaves the
/// reassignment pending, both principals frozen, and the funds recoverable by
/// replaying the same id.
#[test]
fn admin_reassign_account_resumes_after_a_failed_custody_sweep() {
    let env = TestSetup::with_icp();
    let user_a = test_user(54);
    let new_owner = fresh_owner(96);

    let deposit = 10_000_000_000_u128;
    env.deposit_collateral(user_a, "ICP", Nat::from(deposit), None);
    env.pic.tick();

    let series_id = env.add_binary_series("REASSIGN-RESUME", 1_000_000, BalanceDomain::Settlement);

    // A locked principal can never hold resting orders (the reassignment
    // refuses them), so a bystander's order is what shows the rejected admin
    // cancellation below leaves the book alone.
    let bystander = test_user(55);
    rest_bystander_order(&env, bystander, series_id.clone());

    let icp_ledger = env
        .ledgers
        .get("ICP")
        .expect("ledger not found")
        .canister_id();

    // A ledger that cannot answer stands in for any failure of the sweep's
    // inter-canister calls.
    env.pic
        .stop_canister(icp_ledger, Some(env.controller))
        .expect("stopping the ICP ledger failed");

    let res = reassign(&env, env.controller, "reassign_resume", user_a, new_owner).unwrap();
    assert!(
        matches!(
            res,
            ReassignAccountResult::Err(ReassignAccountError::CustodyTransferFailed { .. })
        ),
        "got {res:?}"
    );

    // The re-key stands, and both principals stay frozen while the custody
    // funds are still sitting under the old principal.
    let res = env.submit_limit_order(
        new_owner,
        "reassign_resume_order",
        series_id.clone(),
        Side::Buy,
        1,
        500_000,
    );
    assert!(
        matches!(
            res,
            SubmitMatchedTradeResult::Err(TradeError::AccountUnderReassignment { .. })
        ),
        "got {res:?}"
    );

    // A deposit from the old principal is turned away too: it would land in the
    // subaccount the sweep is about to drain.
    let res: DepositCollateralResult = env
        .clearing
        .update(
            user_a,
            "deposit_collateral",
            (DepositCollateralParams {
                amount: Nat::from(100_000_000_u128),
                asset_id: "ICP".to_owned(),
                deposit_id: DepositId("reassign_resume_deposit".to_owned()),
                domain: Some(BalanceDomain::Settlement),
            },),
        )
        .unwrap();
    assert!(
        matches!(
            res,
            DepositCollateralResult::Err(DepositCollateralError::AccountUnderReassignment { .. })
        ),
        "got {res:?}"
    );

    // Nor can a controller cancel orders under either locked principal.
    assert_admin_cancel_rejected_while_locked(&env, [user_a, new_owner], bystander);

    env.pic
        .start_canister(icp_ledger, Some(env.controller))
        .expect("starting the ICP ledger failed");
    env.pic.tick();

    assert_eq!(
        ledger_balance(&env, "ICP", custody_account(&env, user_a)),
        deposit,
        "the funds are still recoverable from the old subaccount"
    );

    // Replaying the same id picks the plan up and finishes the move.
    let res = reassign(&env, env.controller, "reassign_resume", user_a, new_owner).unwrap();
    assert!(matches!(res, ReassignAccountResult::Ok), "got {res:?}");
    env.pic.tick();

    assert_eq!(
        ledger_balance(&env, "ICP", custody_account(&env, user_a)),
        0
    );
    assert_eq!(
        ledger_balance(&env, "ICP", custody_account(&env, new_owner)),
        deposit - ICP_FEE
    );
    assert_eq!(settlement_balance(&env, new_owner, "ICP"), deposit);

    // With the reassignment finalised the new owner is free to trade again.
    let res = env.submit_limit_order(
        new_owner,
        "reassign_resume_order",
        series_id,
        Side::Buy,
        1,
        500_000,
    );
    assert!(
        matches!(res, SubmitMatchedTradeResult::Ok(_)),
        "got {res:?}"
    );
}

#[test]
fn admin_cancel_limit_orders_rejects_non_controller() {
    let env = TestSetup::default();

    let res = cancel_orders(&env, env.user, test_user(54), None);

    assert_unauthorized(&res);
}

#[test]
fn admin_cancel_limit_orders_rejects_anonymous_owner() {
    let env = TestSetup::default();

    let res = cancel_orders(&env, env.controller, Principal::anonymous(), None).unwrap();

    assert!(
        matches!(
            res,
            AdminCancelLimitOrdersResult::Err(AdminCancelLimitOrdersError::AnonymousOwner)
        ),
        "got {res:?}"
    );
}

#[test]
fn admin_cancel_limit_orders_cancels_every_order_of_the_owner() {
    let env = TestSetup::with_icp();
    let owner = test_user(54);
    let other = test_user(55);

    let [series_id, _] = rest_orders_on_two_series(&env, owner, "ADMIN-CANCEL");
    env.deposit_collateral(other, "ICP", Nat::from(10_000_000_000_u128), None);
    env.pic.tick();
    let res = env.submit_limit_order(other, "other_rest", series_id, Side::Buy, 1, 500_000);
    assert!(
        matches!(res, SubmitMatchedTradeResult::Ok(_)),
        "got {res:?}"
    );

    assert!(settlement_reserved_margin(&env, owner) > 0);
    let other_reserved = settlement_reserved_margin(&env, other);

    let res = cancel_orders(&env, env.controller, owner, None).unwrap();
    assert!(
        matches!(res, AdminCancelLimitOrdersResult::Ok(2)),
        "got {res:?}"
    );

    assert_eq!(settlement_reserved_margin(&env, owner), 0);
    assert_eq!(settlement_reserved_margin(&env, other), other_reserved);
    assert_eq!(
        resting_order_ids(&env),
        vec![OrderId::from("other_rest".to_owned())]
    );

    let res = cancel_orders(&env, env.controller, owner, None).unwrap();
    assert!(
        matches!(res, AdminCancelLimitOrdersResult::Ok(0)),
        "got {res:?}"
    );
}

#[test]
fn admin_cancel_limit_orders_filters_by_series() {
    let env = TestSetup::with_icp();
    let owner = test_user(54);

    let [first, _] = rest_orders_on_two_series(&env, owner, "ADMIN-FILTER");
    let reserved_before = settlement_reserved_margin(&env, owner);

    let res = cancel_orders(&env, env.controller, owner, Some(first)).unwrap();
    assert!(
        matches!(res, AdminCancelLimitOrdersResult::Ok(1)),
        "got {res:?}"
    );

    assert_eq!(
        resting_order_ids(&env),
        vec![OrderId::from("ADMIN-FILTER_rest_2".to_owned())]
    );
    let reserved_after = settlement_reserved_margin(&env, owner);
    assert!(
        reserved_after > 0 && reserved_after < reserved_before,
        "reserved margin went from {reserved_before} to {reserved_after}"
    );
}

#[test]
fn admin_cancel_limit_orders_unblocks_reassignment() {
    let env = TestSetup::with_icp();
    let owner = test_user(54);
    let new_owner = fresh_owner(97);

    rest_orders_on_two_series(&env, owner, "ADMIN-UNBLOCK");

    let res = reassign(&env, env.controller, "reassign_unblock", owner, new_owner).unwrap();
    assert!(
        matches!(
            res,
            ReassignAccountResult::Err(ReassignAccountError::OpenOrdersExist)
        ),
        "got {res:?}"
    );

    let res = cancel_orders(&env, env.controller, owner, None).unwrap();
    assert!(
        matches!(res, AdminCancelLimitOrdersResult::Ok(2)),
        "got {res:?}"
    );

    let res = reassign(&env, env.controller, "reassign_unblock", owner, new_owner).unwrap();
    assert!(matches!(res, ReassignAccountResult::Ok), "got {res:?}");
    assert!(settlement_balance(&env, new_owner, "ICP") > 0);
}

/// A withdrawal that ends before its transfer, refused up front or by the
/// ledger, leaves no plan in flight: the account can be reassigned right
/// after, and its whole balance moves.
#[test]
fn a_refused_withdrawal_does_not_block_a_reassignment() {
    let env = TestSetup::with_icp();
    let old_owner = test_user(57);
    let new_owner = fresh_owner(97);
    let deposit = 1_000_000_000_u128; // 10 ICP
    env.deposit_collateral(old_owner, "ICP", Nat::from(deposit), None);
    env.pic.tick();

    let withdraw = |withdrawal_id: &str, amount: u128| -> WithdrawCollateralResult {
        env.clearing
            .update(
                old_owner,
                "withdraw_collateral",
                (WithdrawCollateralParams {
                    amount: Nat::from(amount),
                    asset_id: "ICP".to_owned(),
                    withdrawal_id: WithdrawalId(withdrawal_id.to_owned()),
                    domain: Some(BalanceDomain::Settlement),
                },),
            )
            .unwrap()
    };
    // Above the balance: refused before anything is reserved.
    let res = withdraw("above_balance", deposit + 1);
    assert!(
        matches!(res, WithdrawCollateralResult::Err(_)),
        "got {res:?}"
    );
    // The whole balance: the ledger refuses it, since the custody subaccount
    // cannot also pay the fee, and the reservation is given back.
    let res = withdraw("whole_balance", deposit);
    assert!(
        matches!(res, WithdrawCollateralResult::Err(_)),
        "got {res:?}"
    );
    assert_eq!(settlement_balance(&env, old_owner, "ICP"), deposit);

    let res = reassign(&env, env.controller, "after_refusals", old_owner, new_owner).unwrap();

    assert!(matches!(res, ReassignAccountResult::Ok), "got {res:?}");
    assert_eq!(settlement_balance(&env, new_owner, "ICP"), deposit);
}
