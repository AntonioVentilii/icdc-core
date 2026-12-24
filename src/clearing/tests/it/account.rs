use candid::{Nat, Principal};
use clearing::{
    api::account::{
        errors::AccountStateError,
        params::{AggregateLeanParams, AggregateTotalEquityParams, GetPositionParams},
        results::{AggregateLean, GetAccountStateResult, PrincipalEquity},
    },
    types::{event::Event, margin::Position},
};
use shared::types::BalanceDomain;

use crate::utils::{
    assertions::{assert_ok_value, assert_unauthorized},
    balances::settlement_equity,
    pic_canister::PicCanisterTrait as _,
    test_environment::{test_user, TestSetup},
    trade_helper::TradeHelperTrait as _,
};

#[test]
fn get_account_state_query_no_account() {
    let env = TestSetup::default();
    let user = test_user(10);

    let result: GetAccountStateResult = assert_ok_value(
        env.clearing
            .query::<GetAccountStateResult, _>(user, "get_account_state_query", ()),
    );

    assert!(
        matches!(
            result,
            GetAccountStateResult::Err(AccountStateError::NoAccountStateFound)
        ),
        "got {result:?}"
    );
}

#[test]
fn get_account_state_query_rejects_anonymous() {
    let env = TestSetup::default();

    let result = env.clearing.query::<GetAccountStateResult, _>(
        Principal::anonymous(),
        "get_account_state_query",
        (),
    );

    assert_unauthorized(&result);
}

#[test]
fn get_positions_empty() {
    let env = TestSetup::default();
    let user = test_user(20);

    let positions: Vec<Position> = env
        .clearing
        .query::<Vec<Position>, _>(user, "get_positions", ())
        .expect("get_positions failed");

    assert!(positions.is_empty(), "New user should have no positions");
}

#[test]
fn get_position_returns_none() {
    let env = TestSetup::default();
    let user = test_user(30);

    let params = GetPositionParams {
        series_id: "nonexistent_series".to_owned().into(),
        outcome_id: None,
    };

    let position: Option<Position> = env
        .clearing
        .query::<Option<Position>, _>(user, "get_position", (params,))
        .unwrap();

    assert!(
        position.is_none(),
        "Position for nonexistent series should be None"
    );
}

#[test]
fn get_trade_history_empty() {
    let env = TestSetup::default();
    let user = test_user(40);

    let history: Vec<Event> = env
        .clearing
        .query::<Vec<Event>, _>(user, "get_trade_history", ())
        .expect("get_trade_history failed");

    assert!(history.is_empty(), "New user should have no trade history");
}

#[test]
fn aggregate_lean_empty_for_fresh_state() {
    let env = TestSetup::default();
    let user = test_user(50);

    let params = AggregateLeanParams {
        series_id: "some_series".to_owned().into(),
        principals: vec![test_user(51), test_user(52)],
    };

    let lean: AggregateLean = env
        .clearing
        .query::<AggregateLean, _>(user, "aggregate_lean", (params,))
        .expect("aggregate_lean failed");

    assert_eq!(lean.series_id.as_str(), "some_series");
    assert_eq!(lean.total, 0);
    assert!(
        lean.outcomes.is_empty(),
        "No supplied principal holds a position yet"
    );
}

#[test]
fn aggregate_lean_rejects_anonymous() {
    let env = TestSetup::default();

    let params = AggregateLeanParams {
        series_id: "some_series".to_owned().into(),
        principals: vec![],
    };

    let result =
        env.clearing
            .query::<AggregateLean, _>(Principal::anonymous(), "aggregate_lean", (params,));

    assert_unauthorized(&result);
}

fn total_equity(
    env: &TestSetup,
    caller: Principal,
    principals: Vec<Principal>,
) -> Result<Vec<PrincipalEquity>, String> {
    env.clearing.query::<Vec<PrincipalEquity>, _>(
        caller,
        "aggregate_total_equity",
        (AggregateTotalEquityParams {
            principals,
            balance_domain: BalanceDomain::Settlement,
        },),
    )
}

fn set_equity_readers(env: &TestSetup, readers: Vec<Principal>) {
    env.clearing
        .update::<(), _>(env.controller, "set_equity_readers", (readers,))
        .unwrap();
}

#[test]
fn aggregate_total_equity_is_readable_only_by_listed_readers() {
    let env = TestSetup::with_icp();
    let depositor = test_user(56);
    let without_account = test_user(61);
    let reader = test_user(62);
    env.deposit_collateral(depositor, "ICP", Nat::from(10_000_000_000_u128), None);
    env.pic.tick();

    assert_unauthorized(&total_equity(&env, reader, vec![depositor]));
    assert_unauthorized(&total_equity(&env, Principal::anonymous(), vec![depositor]));

    set_equity_readers(&env, vec![reader]);
    let listed: Vec<Principal> = env
        .clearing
        .query(env.controller, "get_equity_readers", ())
        .unwrap();
    assert_eq!(listed, vec![reader]);

    let GetAccountStateResult::Ok(owner_view) = settlement_equity(&env, depositor) else {
        panic!("the depositor has an account");
    };
    assert!(owner_view.total_equity_usd > 0);
    let expected = vec![
        PrincipalEquity {
            principal: depositor,
            total_equity_usd: owner_view.total_equity_usd,
        },
        PrincipalEquity {
            principal: without_account,
            total_equity_usd: 0,
        },
    ];
    assert_eq!(
        total_equity(&env, reader, vec![depositor, without_account]).unwrap(),
        expected
    );
    assert_eq!(
        total_equity(&env, env.controller, vec![depositor, without_account]).unwrap(),
        expected
    );

    set_equity_readers(&env, vec![]);
    assert_unauthorized(&total_equity(&env, reader, vec![depositor]));
}
