//! Amounts and quantities are computed with checked arithmetic: what does not fit is refused with
//! a typed error and changes nothing, and a complete set splits its margin exactly.

use candid::Principal;
use shared::types::{
    BalanceDomain, Description, Outcome, OutcomeId, PayoffType, PayoutUnit, Price, Resolution,
    Series, SeriesId, SettlementInput,
};

use super::utils::{create_test_user, setup_test_state, verify_cash_balance, verify_position_qty};
use crate::{
    api::{
        settlement::{
            api::{apply_settlement_accounting_logic, prepare_settlement_impl},
            errors::SettlementError,
        },
        trade::{
            api::{mint_complete_set_logic, redeem_complete_set_logic, submit_market_order_impl},
            errors::TradeError,
        },
    },
    memory::{ACCOUNT_STATES, EXECUTED_TRADES, LIMIT_ORDERS, POSITIONS, SETTLEMENT_PLANS},
    trade::{
        rules::{check_quantity, MAX_ORDER_QTY},
        service::execute_trade_impl,
        types::ExecuteTradeParams,
    },
    types::{
        errors::CommonError,
        margin::Position,
        trade::{LimitOrder, OrderId, QuantityOutOfRange, Side, TradeId},
        user::User,
    },
};

fn series(id: &str, payoff_type: PayoffType, outcomes: &[&str], cap: Option<Price>) -> Series {
    Series {
        resolution: Resolution::new("Resolved per oracle at expiry"),
        series_id: SeriesId::from(id.to_owned()),
        underlying: "TEST".to_owned(),
        expiry_ns: 2_000_000_000,
        start_ns: None,
        payoff_type,
        strike: None,
        settlement_cap: cap,
        price_precision: 4,
        payout_unit: PayoutUnit::usd(),
        outcomes: (!outcomes.is_empty()).then(|| {
            outcomes
                .iter()
                .map(|outcome| Outcome {
                    id: OutcomeId::from((*outcome).to_owned()),
                    title: (*outcome).to_owned(),
                    description: None,
                    icon_url: None,
                })
                .collect()
        }),
        oracle_source: "oracle".to_owned(),
        creator: Principal::anonymous(),
        created_at_ns: 1_000_000_000,
        title: "Checked amounts".to_owned(),
        description: Description::plain("Checked amounts"),
        icon_url: None,
        banner_url: None,
        balance_domain: BalanceDomain::Settlement,
        trading_access: vec![],
        engine_id: None,
        forked_from: None,
        trading_rules: None,
        locale: None,
    }
}

fn overflow<T>(result: &Result<T, TradeError>) -> bool {
    matches!(result, Err(TradeError::Common(CommonError::MathOverflow)))
}

/// The invariant of `docs/ai/domain.md`: what the account reserves in the domain is the sum of
/// what its positions reserve (the account has no resting order here).
fn assert_reserved_margin_is_the_sum_of_the_positions(user: User) {
    let positions: u128 = POSITIONS.with(|positions| {
        positions
            .borrow()
            .values()
            .filter(|position| position.user == user)
            .map(|position| position.reserved_margin_usd)
            .sum()
    });
    let account = ACCOUNT_STATES.with(|accounts| {
        accounts.borrow().get(&user).map_or(0, |account| {
            account.get_reserved_margin_usd(BalanceDomain::Settlement)
        })
    });
    assert_eq!(account, positions);
}

fn snapshot(user: User) -> (i128, u128, Vec<(i128, u128)>) {
    let (cash, reserved) = ACCOUNT_STATES.with(|accounts| {
        accounts.borrow().get(&user).map_or((0, 0), |account| {
            (
                account.get_cash_balance_usd(BalanceDomain::Settlement),
                account.get_reserved_margin_usd(BalanceDomain::Settlement),
            )
        })
    });
    let positions = POSITIONS.with(|positions| {
        positions
            .borrow()
            .values()
            .filter(|position| position.user == user)
            .map(|position| (position.net_qty, position.reserved_margin_usd))
            .collect()
    });
    (cash, reserved, positions)
}

#[test]
fn a_quantity_is_positive_and_at_most_the_maximum() {
    assert_eq!(check_quantity(1), Ok(()));
    assert_eq!(check_quantity(MAX_ORDER_QTY), Ok(()));
    assert_eq!(check_quantity(0), Err(QuantityOutOfRange::NotPositive));
    assert_eq!(check_quantity(-1), Err(QuantityOutOfRange::NotPositive));
    assert_eq!(
        check_quantity(i128::MIN),
        Err(QuantityOutOfRange::NotPositive)
    );
    for qty in [MAX_ORDER_QTY + 1, i128::MAX] {
        assert_eq!(
            check_quantity(qty),
            Err(QuantityOutOfRange::AboveMaximum { max: MAX_ORDER_QTY })
        );
    }
}

/// The derivation in the doc comment of `MAX_ORDER_QTY`: the largest quantity at a price of
/// `10^20` base units still has a notional that fits a signed amount.
#[test]
fn the_maximum_quantity_leaves_twenty_digits_for_the_price() {
    let price_base_units = 10_i128.pow(20);
    assert!(MAX_ORDER_QTY.checked_mul(price_base_units).is_some());
    assert!(MAX_ORDER_QTY.checked_mul(price_base_units * 10).is_none());
}

#[test]
fn a_complete_set_splits_its_margin_exactly_through_mint_and_redeem() {
    let user = create_test_user(1);
    for outcomes in [
        vec!["A", "B"],
        vec!["A", "B", "C"],
        vec!["A", "B", "C", "D", "E", "F", "G"],
    ] {
        let series = series("sets", PayoffType::Categorical, &outcomes, None);
        let id = series.series_id.clone();
        setup_test_state(vec![(user, 10_000_000)]);

        // Seven sets reserve 70,000, which three and seven outcomes do not divide.
        mint_complete_set_logic(user, &id, &series, 7).unwrap();
        assert_eq!(snapshot(user).1, 70_000);
        assert_reserved_margin_is_the_sum_of_the_positions(user);

        mint_complete_set_logic(user, &id, &series, 1).unwrap();
        assert_eq!(snapshot(user).1, 80_000);
        assert_reserved_margin_is_the_sum_of_the_positions(user);

        redeem_complete_set_logic(user, &id, &series, 3).unwrap();
        assert_reserved_margin_is_the_sum_of_the_positions(user);

        redeem_complete_set_logic(user, &id, &series, 5).unwrap();
        assert_reserved_margin_is_the_sum_of_the_positions(user);
        assert_eq!(snapshot(user).1, 0);
        // Sets minted and redeemed at par cost nothing.
        verify_cash_balance(user, 10_000_000);
        for outcome in &outcomes {
            verify_position_qty(user, &id, Some(&OutcomeId::from((*outcome).to_owned())), 0);
        }
    }
}

#[test]
fn a_set_over_the_maximum_quantity_is_refused_and_changes_nothing() {
    let user = create_test_user(1);
    let series = series("sets", PayoffType::Categorical, &["A", "B", "C"], None);
    let id = series.series_id.clone();
    setup_test_state(vec![(user, 10_000_000)]);
    mint_complete_set_logic(user, &id, &series, 2).unwrap();
    let before = snapshot(user);

    for qty in [MAX_ORDER_QTY + 1, i128::MAX] {
        for result in [
            mint_complete_set_logic(user, &id, &series, qty),
            redeem_complete_set_logic(user, &id, &series, qty),
        ] {
            assert!(matches!(
                result,
                Err(TradeError::QuantityExceedsMaximum { max }) if max == MAX_ORDER_QTY
            ));
        }
    }
    assert_eq!(snapshot(user), before);
}

#[test]
fn a_market_order_over_the_maximum_quantity_is_refused() {
    let (maker, taker) = (create_test_user(1), create_test_user(2));
    let series = series("binary", PayoffType::Binary, &[], None);
    setup_test_state(vec![(maker, 10_000_000), (taker, 10_000_000)]);
    let order = LimitOrder {
        order_id: OrderId::from("order".to_owned()),
        creator: maker,
        series_id: series.series_id.clone(),
        outcome_id: None,
        side: Side::Buy,
        qty: 10,
        price: Price::new(4_000, 4),
        blocked_margin_usd: 40_000,
        balance_domain: BalanceDomain::Settlement,
        vetted_by_rules: Some(false),
    };
    LIMIT_ORDERS.with(|orders| {
        orders
            .borrow_mut()
            .insert(order.order_id.clone(), order.clone());
    });

    let result = submit_market_order_impl(
        taker,
        &order,
        &TradeId::from("over".to_owned()),
        &series,
        Some(MAX_ORDER_QTY + 1),
    );

    assert!(matches!(
        result,
        Err(TradeError::QuantityExceedsMaximum { max }) if max == MAX_ORDER_QTY
    ));
    assert_eq!(
        LIMIT_ORDERS.with(|orders| orders.borrow()[&order.order_id].qty),
        10
    );
    LIMIT_ORDERS.with(|orders| orders.borrow_mut().clear());
}

/// A resting order may carry more than one request may (one placed before the bound existed):
/// taking all of it is refused, whichever way the fill quantity is derived, and it stays on the
/// book.
#[test]
fn a_fill_over_the_maximum_quantity_is_refused() {
    let (maker, taker) = (create_test_user(1), create_test_user(2));
    let series = series("binary", PayoffType::Binary, &[], None);
    setup_test_state(vec![(maker, 10_000_000), (taker, 10_000_000)]);
    let order = LimitOrder {
        order_id: OrderId::from("large".to_owned()),
        creator: maker,
        series_id: series.series_id.clone(),
        outcome_id: None,
        side: Side::Buy,
        qty: MAX_ORDER_QTY + 1,
        price: Price::new(4_000, 4),
        blocked_margin_usd: 0,
        balance_domain: BalanceDomain::Settlement,
        vetted_by_rules: Some(false),
    };
    LIMIT_ORDERS.with(|orders| {
        orders
            .borrow_mut()
            .insert(order.order_id.clone(), order.clone());
    });

    let result = submit_market_order_impl(
        taker,
        &order,
        &TradeId::from("whole".to_owned()),
        &series,
        None,
    );

    assert!(matches!(
        result,
        Err(TradeError::QuantityExceedsMaximum { max }) if max == MAX_ORDER_QTY
    ));
    assert_eq!(
        LIMIT_ORDERS.with(|orders| orders.borrow()[&order.order_id].qty),
        MAX_ORDER_QTY + 1
    );
    for user in [maker, taker] {
        assert_eq!(snapshot(user), (10_000_000, 0, vec![]));
    }
    LIMIT_ORDERS.with(|orders| orders.borrow_mut().clear());
}

/// A categorical series that lists no outcome has no complete set: neither minting nor
/// redeeming one reserves or pays anything.
#[test]
fn a_complete_set_of_no_outcomes_is_refused() {
    let user = create_test_user(1);
    let series = Series {
        outcomes: Some(vec![]),
        ..series("empty", PayoffType::Categorical, &[], None)
    };
    let id = series.series_id.clone();
    setup_test_state(vec![(user, 10_000_000)]);

    for result in [
        mint_complete_set_logic(user, &id, &series, 5),
        redeem_complete_set_logic(user, &id, &series, 5),
    ] {
        assert!(matches!(
            result,
            Err(TradeError::Common(CommonError::Internal(_)))
        ));
    }
    assert_eq!(snapshot(user), (10_000_000, 0, vec![]));
}

/// A `Linear` series with a cap of `10^18` USD admits prices whose notional, at an admitted
/// quantity, does not fit a signed amount.
#[test]
fn a_trade_whose_notional_does_not_fit_is_refused_and_changes_nothing() {
    let (buyer, seller) = (create_test_user(1), create_test_user(2));
    let series = series(
        "linear",
        PayoffType::Linear,
        &[],
        Some(Price::new(10_u128.pow(18), 0)),
    );
    let seller_cash = 10_u128.pow(23);
    setup_test_state(vec![(buyer, 10_000_000), (seller, seller_cash)]);
    let trade = |id: &str, qty: i128, price: Price| {
        execute_trade_impl(
            &series,
            ExecuteTradeParams {
                trade_id: TradeId::from(id.to_owned()),
                series_id: series.series_id.clone(),
                outcome_id: None,
                buyer,
                seller,
                qty,
                price,
                buyer_unblock_amount: None,
                seller_unblock_amount: None,
            },
        )
    };

    // 10^18 contracts at 10^17 USD: 10^39 base units.
    assert!(overflow(&trade(
        "too large",
        MAX_ORDER_QTY,
        Price::new(10_u128.pow(17), 0)
    )));
    // A price that does not scale to the USD decimals at all.
    assert!(overflow(&trade("unscalable", 1, Price::new(u128::MAX, 0))));
    // An amount to unblock that is not a signed amount.
    let unblock = execute_trade_impl(
        &series,
        ExecuteTradeParams {
            trade_id: TradeId::from("unblock".to_owned()),
            series_id: series.series_id.clone(),
            outcome_id: None,
            buyer,
            seller,
            qty: 1,
            price: Price::new(1, 0),
            buyer_unblock_amount: Some(u128::MAX),
            seller_unblock_amount: None,
        },
    );
    assert!(overflow(&unblock));

    assert_eq!(snapshot(buyer), (10_000_000, 0, vec![]));
    assert_eq!(snapshot(seller), (seller_cash.cast_signed(), 0, vec![]));
    assert!(EXECUTED_TRADES.with(|trades| trades.borrow().is_empty()));

    // The same trade at a price that fits goes through.
    trade("fits", 2, Price::new(3, 0)).unwrap();
    assert_eq!(snapshot(buyer), (10_000_000, 60_000, vec![(2, 60_000)]));
    EXECUTED_TRADES.with(|trades| trades.borrow_mut().clear());
}

/// A position that would pass the largest quantity an integer holds is refused: quantities add
/// up with checked arithmetic too.
#[test]
fn a_position_that_does_not_fit_is_refused() {
    let (buyer, seller) = (create_test_user(1), create_test_user(2));
    let series = series("social", PayoffType::Binary, &[], None);
    let series = Series {
        balance_domain: BalanceDomain::Social,
        ..series
    };
    setup_test_state(vec![]);
    POSITIONS.with(|positions| {
        positions.borrow_mut().insert(
            (buyer, series.series_id.clone(), None),
            Position {
                user: buyer,
                series_id: series.series_id.clone(),
                outcome_id: None,
                net_qty: i128::MAX,
                reserved_margin_usd: 0,
            },
        );
    });

    let result = execute_trade_impl(
        &series,
        ExecuteTradeParams {
            trade_id: TradeId::from("one more".to_owned()),
            series_id: series.series_id.clone(),
            outcome_id: None,
            buyer,
            seller,
            qty: 1,
            price: Price::new(5_000, 4),
            buyer_unblock_amount: None,
            seller_unblock_amount: None,
        },
    );

    assert!(overflow(&result));
    verify_position_qty(buyer, &series.series_id, None, i128::MAX);
    verify_position_qty(seller, &series.series_id, None, 0);
}

/// A cash balance that would not fit stops the accounting at that position with an error: the
/// positions before it are applied once, and a later call resumes from the cursor.
#[test]
fn settlement_accounting_stops_at_a_cash_balance_that_does_not_fit() {
    let (winner, loser) = (create_test_user(1), create_test_user(2));
    let series = series("binary", PayoffType::Binary, &[], None);
    setup_test_state(vec![(winner, 1_000_000), (loser, 1_000_000)]);
    execute_trade_impl(
        &series,
        ExecuteTradeParams {
            trade_id: TradeId::from("open".to_owned()),
            series_id: series.series_id.clone(),
            outcome_id: None,
            buyer: winner,
            seller: loser,
            qty: 10,
            price: Price::new(4_000, 4),
            buyer_unblock_amount: None,
            seller_unblock_amount: None,
        },
    )
    .unwrap();
    let mut plan = prepare_settlement_impl(
        &series,
        &series.series_id,
        &SettlementInput::Price(Price::new(10_000, 4)),
        0,
        0,
    )
    .unwrap();

    // Between the plan and its accounting, the second account's cash reaches the bottom of the
    // range, and its position settles at a loss.
    let second = plan.positions[1].user;
    ACCOUNT_STATES.with(|accounts| {
        accounts
            .borrow_mut()
            .get_mut(&second)
            .unwrap()
            .set_cash_balance_usd(BalanceDomain::Settlement, i128::MIN);
    });
    assert!(plan.positions[1].cashflow_usd < 0);
    let first_cash_before = snapshot(plan.positions[0].user).0;

    for _ in 0..2 {
        assert!(matches!(
            apply_settlement_accounting_logic(&mut plan),
            Err(SettlementError::MathOverflow)
        ));
        assert_eq!(plan.accounting_cursor, 1);
        assert!(!plan.accounting_applied);
        assert_eq!(
            snapshot(plan.positions[0].user).0,
            first_cash_before + plan.positions[0].cashflow_usd
        );
        assert_eq!(snapshot(second).0, i128::MIN);
    }

    EXECUTED_TRADES.with(|trades| trades.borrow_mut().clear());
    SETTLEMENT_PLANS.with(|plans| plans.borrow_mut().clear());
}
