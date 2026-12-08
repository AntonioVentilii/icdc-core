//! Amounts and quantities are checked end to end: a quantity over the bound and a trade whose
//! notional does not fit are refused with their own errors and change nothing, and a complete set
//! keeps the reserved margin of the account equal to the sum of its positions.

use candid::{Nat, Principal};
use clearing::{
    api::{
        account::results::GetAccountStateResult,
        trade::{
            errors::TradeError,
            params::{SubmitLimitOrderParams, SubmitMatchedTradeParams},
            results::SubmitMatchedTradeResult,
        },
    },
    types::{
        errors::CommonError,
        margin::Position,
        trade::{OrderId, Side, TradeId},
        user::User,
    },
};
use shared::types::{
    series::{AddSeriesParams, AddSeriesResult},
    BalanceDomain, Description, Outcome, OutcomeId, PayoffType, PayoutUnit, Price, Resolution,
    SeriesId,
};

use crate::utils::{
    balances::settlement_equity,
    pic_canister::PicCanisterTrait as _,
    test_environment::{test_user, TestSetup},
    trade_helper::TradeHelperTrait as _,
};

/// The largest quantity one request may carry (`MAX_ORDER_QTY`).
const MAX_QTY: i128 = 1_000_000_000_000_000_000;

/// A `Linear` series capped at `10^24` USD, so that prices whose notional does not fit a signed
/// amount are within its band.
const WIDE_CAP: u128 = 1_000_000_000_000_000_000_000_000_000_000;

fn funded(env: &TestSetup, id: u8) -> Principal {
    let user = test_user(id);
    env.deposit_collateral(
        user,
        "ICP",
        Nat::from(10_000_000_000_u128),
        Some(BalanceDomain::Settlement),
    );
    user
}

fn add_categorical_series(env: &TestSetup, outcomes: &[&str]) -> SeriesId {
    let result: AddSeriesResult = env
        .registry
        .update(
            env.controller,
            "add_series",
            (AddSeriesParams {
                resolution: Resolution::new("Resolved per oracle at expiry"),
                underlying: "SETS".to_owned(),
                balance_domain: BalanceDomain::Settlement,
                expiry_ns: 3_000_000_000_000_000_000,
                start_ns: None,
                payoff_type: PayoffType::Categorical,
                strike: None,
                settlement_cap: None,
                price_precision: 6,
                payout_unit: PayoutUnit::usd(),
                oracle_source: "Chainlink".to_owned(),
                title: "Complete sets".to_owned(),
                description: Description::plain("Test"),
                outcomes: Some(
                    outcomes
                        .iter()
                        .map(|outcome| Outcome {
                            id: OutcomeId::from((*outcome).to_owned()),
                            title: (*outcome).to_owned(),
                            description: None,
                            icon_url: None,
                        })
                        .collect(),
                ),
                icon_url: None,
                banner_url: None,
                trading_access: vec![],
                engine_id: None,
                locale: None,
            },),
        )
        .unwrap();
    match result {
        AddSeriesResult::Ok(id) => id,
        AddSeriesResult::Err(e) => panic!("add_series failed: {e:?}"),
    }
}

fn matched_trade(
    env: &TestSetup,
    trade_id: &str,
    series_id: &SeriesId,
    (buyer, seller): (Principal, Principal),
    qty: i128,
    price: u128,
) -> SubmitMatchedTradeResult {
    env.clearing
        .update(
            env.controller,
            "submit_matched_trade",
            (SubmitMatchedTradeParams {
                trade_id: TradeId::from(trade_id.to_owned()),
                series_id: series_id.clone(),
                outcome_id: None,
                buyer: User(buyer),
                seller: User(seller),
                qty,
                price: Price::new(price, 6),
                buyer_unblock_amount: None,
                seller_unblock_amount: None,
            },),
        )
        .unwrap()
}

fn complete_set(
    env: &TestSetup,
    user: Principal,
    method: &str,
    series_id: &SeriesId,
    qty: i128,
) -> Result<bool, TradeError> {
    env.clearing
        .update(user, method, (series_id.clone(), qty))
        .unwrap()
}

fn positions(env: &TestSetup, user: Principal) -> Vec<Position> {
    env.clearing.query(user, "get_positions", ()).unwrap()
}

/// `user`'s cash and reserved margin in the Settlement domain.
fn cash_and_reserved(env: &TestSetup, user: Principal) -> (i128, u128) {
    match settlement_equity(env, user) {
        GetAccountStateResult::Ok(response) => (
            response
                .state
                .get_cash_balance_usd(BalanceDomain::Settlement),
            response
                .state
                .get_reserved_margin_usd(BalanceDomain::Settlement),
        ),
        GetAccountStateResult::Err(e) => panic!("account state read failed: {e:?}"),
    }
}

/// The invariant of `docs/ai/domain.md`: the account reserves the sum of what its positions
/// reserve (it has no resting order here). Returns that sum.
fn assert_reserved_margin_is_the_sum_of_the_positions(env: &TestSetup, user: Principal) -> u128 {
    let of_positions: u128 = positions(env, user)
        .iter()
        .map(|position| position.reserved_margin_usd)
        .sum();
    assert_eq!(cash_and_reserved(env, user).1, of_positions);
    of_positions
}

fn exceeds_maximum(result: &SubmitMatchedTradeResult) -> bool {
    matches!(
        result,
        SubmitMatchedTradeResult::Err(TradeError::QuantityExceedsMaximum { max: MAX_QTY })
    )
}

fn overflows(result: &SubmitMatchedTradeResult) -> bool {
    matches!(
        result,
        SubmitMatchedTradeResult::Err(TradeError::Common(CommonError::MathOverflow))
    )
}

#[test]
fn a_quantity_over_the_maximum_is_refused_on_every_path() {
    let env = TestSetup::with_icp();
    env.setup_vusd();
    let (maker, taker) = (funded(&env, 54), funded(&env, 55));
    let binary = env.add_binary_series("QTY", 100_000_000, BalanceDomain::Settlement);
    let sets = add_categorical_series(&env, &["A", "B", "C"]);

    let order = env.submit_limit_order(
        maker,
        "over",
        binary.clone(),
        Side::Buy,
        MAX_QTY + 1,
        500_000,
    );
    assert!(exceeds_maximum(&order));
    assert!(exceeds_maximum(&matched_trade(
        &env,
        "over",
        &binary,
        (maker, taker),
        MAX_QTY + 1,
        500_000
    )));
    for method in ["mint_complete_set", "redeem_complete_set"] {
        assert!(matches!(
            complete_set(&env, maker, method, &sets, i128::MAX),
            Err(TradeError::QuantityExceedsMaximum { max: MAX_QTY })
        ));
    }

    for user in [maker, taker] {
        assert!(positions(&env, user).is_empty());
        assert_eq!(cash_and_reserved(&env, user), (0, 0));
    }

    // The maximum itself is a quantity like any other: it is refused for its margin, not for
    // its size.
    assert!(matches!(
        env.submit_limit_order(maker, "at", binary, Side::Buy, MAX_QTY, 500_000),
        SubmitMatchedTradeResult::Err(TradeError::InsufficientMargin { .. })
    ));
}

#[test]
fn a_trade_whose_notional_does_not_fit_is_refused_and_changes_nothing() {
    let env = TestSetup::with_icp();
    env.setup_vusd();
    let (buyer, seller) = (funded(&env, 54), funded(&env, 55));
    let series_id = env.add_linear_series("WIDE", WIDE_CAP, BalanceDomain::Settlement);

    // 10^18 contracts at 10^23 USD are 10^45 base units, past any 128-bit amount.
    let price = WIDE_CAP / 10;
    assert!(overflows(&matched_trade(
        &env,
        "too large",
        &series_id,
        (buyer, seller),
        MAX_QTY,
        price
    )));
    let order: SubmitMatchedTradeResult = env
        .clearing
        .update(
            buyer,
            "submit_limit_order",
            (SubmitLimitOrderParams {
                order_id: OrderId::from("too large".to_owned()),
                series_id: series_id.clone(),
                outcome_id: None,
                side: Side::Buy,
                qty: MAX_QTY,
                price: Price::new(price, 6),
            },),
        )
        .unwrap();
    assert!(overflows(&order));

    for user in [buyer, seller] {
        assert!(positions(&env, user).is_empty());
        assert_eq!(cash_and_reserved(&env, user), (0, 0));
    }

    // At a price and a quantity that fit, the same series is judged on margin: the seller cannot
    // reserve 2 x (cap - 3.00 USD).
    assert!(matches!(
        matched_trade(&env, "fits", &series_id, (buyer, seller), 2, 3_000_000),
        SubmitMatchedTradeResult::Err(TradeError::InsufficientMargin { user, .. })
            if user == User(seller)
    ));
}

#[test]
fn a_complete_set_keeps_reserved_margin_equal_to_the_sum_of_its_positions() {
    let env = TestSetup::with_icp();
    env.setup_vusd();
    let user = funded(&env, 54);
    // Three outcomes do not divide the 10,000 base units one set reserves.
    let series_id = add_categorical_series(&env, &["A", "B", "C"]);
    let set = |method: &str, qty: i128| complete_set(&env, user, method, &series_id, qty);

    assert!(matches!(set("mint_complete_set", 1), Ok(true)));
    assert_eq!(
        assert_reserved_margin_is_the_sum_of_the_positions(&env, user),
        10_000
    );
    let margins: Vec<u128> = positions(&env, user)
        .iter()
        .map(|position| position.reserved_margin_usd)
        .collect();
    assert_eq!(margins, vec![3_334, 3_333, 3_333]);

    assert!(matches!(set("mint_complete_set", 4), Ok(true)));
    assert_eq!(
        assert_reserved_margin_is_the_sum_of_the_positions(&env, user),
        50_000
    );

    assert!(matches!(set("redeem_complete_set", 2), Ok(true)));
    assert_reserved_margin_is_the_sum_of_the_positions(&env, user);

    assert!(matches!(set("redeem_complete_set", 3), Ok(true)));
    assert_eq!(
        assert_reserved_margin_is_the_sum_of_the_positions(&env, user),
        0
    );
    // Sets minted and redeemed at par cost nothing, and leave no quantity behind.
    assert_eq!(cash_and_reserved(&env, user), (0, 0));
    assert!(positions(&env, user)
        .iter()
        .all(|position| position.net_qty == 0));
}
