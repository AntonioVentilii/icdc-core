use candid::Principal;
use shared::types::{
    BalanceDomain, Description, PayoffType, PayoutUnit, Price, Resolution, Series, SeriesId,
    SettlementInput,
};

use crate::{
    api::trade::{
        errors::TradeError,
        tests::utils::{
            create_test_user, execute_trade_checked, settle_series_checked, setup_test_state,
            verify_cash_balance, verify_position_qty, verify_reserved_margin,
        },
    },
    trade::{service::execute_trade_impl, types::ExecuteTradeParams},
    types::{trade::TradeId, user::User},
};

#[test]
fn binary_lifecycle_scenario() {
    let seller = create_test_user(1);
    let buyer = create_test_user(2);
    let series_id = SeriesId::from("binary_test".to_owned());

    let series = Series {
        resolution: Resolution::new("Resolved per oracle at expiry"),
        series_id: series_id.clone(),
        underlying: "BITCOIN_UP_50K".to_owned(),
        expiry_ns: 2_000_000_000,
        start_ns: None,
        payoff_type: PayoffType::Binary,
        strike: Some(Price::new(50_000, 0)),
        settlement_cap: None,
        price_precision: 8,
        payout_unit: PayoutUnit::usd(),
        outcomes: None,
        oracle_source: "oracle".to_owned(),
        creator: Principal::anonymous(),
        created_at_ns: 1_000_000_000,
        title: "Binary Test".to_owned(),
        description: Description::plain("Yes/No Market"),
        icon_url: None,
        banner_url: None,
        balance_domain: BalanceDomain::Settlement,
        trading_access: vec![],
        engine_id: None,
        forked_from: None,
        trading_rules: None,
        locale: None,
    };

    setup_test_state(vec![
        (seller, 200_000), // $20.00
        (buyer, 100_000),  // $10.00
    ]);

    let price = Price::new(30_000_000, 8); // $0.30
    let qty = 10;

    execute_trade_checked(
        &series,
        ExecuteTradeParams {
            trade_id: TradeId::from("trade_1".to_owned()),
            series_id: series_id.clone(),
            outcome_id: None,
            buyer,
            seller,
            qty: i128::from(qty),
            price,
            buyer_unblock_amount: None,
            seller_unblock_amount: None,
        },
    );

    // Verify State after Trade
    // In the new model, cash balance DOES NOT change on trade (only PnL is realized).
    // The margin is tracked in the reserved_margin field.
    verify_cash_balance(buyer, 100_000); // Original: 100_000, unchanged
    verify_cash_balance(seller, 200_000); // Original: 200_000, unchanged
    verify_position_qty(buyer, &series_id, None, 10);
    verify_position_qty(seller, &series_id, None, -10);

    // 3. Final Settlement: Result is "Yes" (Price = 1.0)
    // 1.0 USD with 8 decimals = 100,000,000
    settle_series_checked(&series, &SettlementInput::Price(Price::new(100_000_000, 8)));

    // Final Balances:
    // Buyer: 100k initial + (100k payoff - 30k margin) = 170k
    // Seller: 200k initial + (0k payoff - 70k margin) = 130k
    verify_cash_balance(buyer, 170_000);
    verify_cash_balance(seller, 130_000);
}

#[test]
fn binary_settle_no() {
    let seller = create_test_user(1);
    let buyer = create_test_user(2);
    let series_id = SeriesId::from("binary_test_no".to_owned());

    let series = Series {
        resolution: Resolution::new("Resolved per oracle at expiry"),
        series_id: series_id.clone(),
        underlying: "BITCOIN_UP_50K".to_owned(),
        expiry_ns: 2_000_000_000,
        start_ns: None,
        payoff_type: PayoffType::Binary,
        strike: Some(Price::new(50_000, 0)),
        settlement_cap: None,
        price_precision: 8,
        payout_unit: PayoutUnit::usd(),
        outcomes: None,
        oracle_source: "oracle".to_owned(),
        creator: Principal::anonymous(),
        created_at_ns: 1_000_000_000,
        title: "Binary Test NO".to_owned(),
        description: Description::plain("Yes/No Market - Result No"),
        icon_url: None,
        banner_url: None,
        balance_domain: BalanceDomain::Settlement,
        trading_access: vec![],
        engine_id: None,
        forked_from: None,
        trading_rules: None,
        locale: None,
    };

    setup_test_state(vec![(seller, 200_000), (buyer, 100_000)]);

    let price = Price::new(30_000_000, 8);
    let qty = 10;

    execute_trade_checked(
        &series,
        ExecuteTradeParams {
            trade_id: TradeId::from("trade_no".to_owned()),
            series_id: series_id.clone(),
            outcome_id: None,
            buyer,
            seller,
            qty: i128::from(qty),
            price,
            buyer_unblock_amount: None,
            seller_unblock_amount: None,
        },
    );

    // 0.0 USD with 8 decimals = 0
    settle_series_checked(&series, &SettlementInput::Price(Price::new(0, 8)));

    // Final Balances:
    // Buyer: 100k initial + (0 payoff - 30k margin) = 70k
    // Seller: 200k initial + (100k payoff - 70k margin) = 230k
    verify_cash_balance(buyer, 70_000);
    verify_cash_balance(seller, 230_000);
}

fn margin_check_series() -> Series {
    Series {
        resolution: Resolution::new("Resolved per oracle at expiry"),
        series_id: SeriesId::from("margin_check".to_owned()),
        underlying: "BITCOIN_UP_50K".to_owned(),
        expiry_ns: 2_000_000_000,
        start_ns: None,
        payoff_type: PayoffType::Binary,
        strike: None,
        settlement_cap: None,
        price_precision: 8,
        payout_unit: PayoutUnit::usd(),
        outcomes: None,
        oracle_source: "oracle".to_owned(),
        creator: Principal::anonymous(),
        created_at_ns: 1_000_000_000,
        title: "Margin check".to_owned(),
        description: Description::plain("Margin check"),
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

fn margin_check_trade(
    series: &Series,
    trade_id: &str,
    buyer: User,
    seller: User,
    qty: i128,
    price: Price,
) -> Result<bool, TradeError> {
    execute_trade_impl(
        series,
        ExecuteTradeParams {
            trade_id: TradeId::from(trade_id.to_owned()),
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
}

/// The margin check of a trade must use the equity the account will have
/// after the trade, because the same trade marks the existing position to the
/// trade price and realises that loss into cash. With $60 fully invested in
/// 100 longs at 0.60, a fall to 0.10 leaves $10 of equity: buying 400 more
/// (margin $50) has to be refused, and nothing may change.
#[test]
fn adding_to_a_losing_long_is_checked_against_post_trade_equity() {
    let buyer = create_test_user(1);
    let first_seller = create_test_user(2);
    let second_seller = create_test_user(3);
    let series = margin_check_series();
    setup_test_state(vec![
        (buyer, 600_000),
        (first_seller, 100_000_000),
        (second_seller, 100_000_000),
    ]);

    margin_check_trade(
        &series,
        "long_1",
        buyer,
        first_seller,
        100,
        Price::new(60, 2),
    )
    .expect("opening trade failed");
    verify_cash_balance(buyer, 600_000);
    verify_reserved_margin(buyer, 600_000);

    let result = margin_check_trade(
        &series,
        "long_2",
        buyer,
        second_seller,
        400,
        Price::new(10, 2),
    );
    assert!(
        matches!(
            &result,
            Err(TradeError::InsufficientMargin { user, balance, required })
                if *user == buyer && *balance == 100_000 && *required == 500_000
        ),
        "expected InsufficientMargin on the post-trade equity, got {result:?}"
    );

    // Atomicity: the rejected trade changed nothing on either side.
    verify_cash_balance(buyer, 600_000);
    verify_reserved_margin(buyer, 600_000);
    verify_position_qty(buyer, &series.series_id, None, 100);
    verify_cash_balance(second_seller, 100_000_000);
    verify_reserved_margin(second_seller, 0);
    verify_position_qty(second_seller, &series.series_id, None, 0);
}

/// The exact limit, for a long: $100 of equity, 100 longs at 0.60, price falls
/// to 0.50. The loss of $10 leaves $90, which carries 180 contracts at 0.50:
/// 80 more are accepted and leave the account exactly fully reserved, 81 are
/// not (the pre-trade equity of $100 would have carried 100 more).
#[test]
fn losing_long_can_add_exactly_what_post_trade_equity_covers() {
    let buyer = create_test_user(1);
    let seller = create_test_user(2);
    let series = margin_check_series();
    setup_test_state(vec![(buyer, 1_000_000), (seller, 100_000_000)]);

    margin_check_trade(&series, "limit_1", buyer, seller, 100, Price::new(60, 2))
        .expect("opening trade failed");

    let too_many = margin_check_trade(&series, "limit_2", buyer, seller, 81, Price::new(50, 2));
    assert!(
        matches!(
            &too_many,
            Err(TradeError::InsufficientMargin { user, balance, required })
                if *user == buyer && *balance == 900_000 && *required == 905_000
        ),
        "expected InsufficientMargin, got {too_many:?}"
    );
    verify_cash_balance(buyer, 1_000_000);
    verify_reserved_margin(buyer, 600_000);

    margin_check_trade(&series, "limit_3", buyer, seller, 80, Price::new(50, 2))
        .expect("a trade the post-trade equity covers must pass");
    verify_cash_balance(buyer, 900_000);
    verify_reserved_margin(buyer, 900_000);
    verify_position_qty(buyer, &series.series_id, None, 180);
}

/// The same rule on the sell side: $100 of equity, 100 shorts at 0.60 (margin
/// $40), price rises to 0.80. The loss of $20 leaves $80, which carries 400
/// shorts at 0.80: 300 more pass, 301 do not.
#[test]
fn adding_to_a_losing_short_is_checked_against_post_trade_equity() {
    let buyer = create_test_user(1);
    let seller = create_test_user(2);
    let series = margin_check_series();
    setup_test_state(vec![(buyer, 100_000_000), (seller, 1_000_000)]);

    margin_check_trade(&series, "short_1", buyer, seller, 100, Price::new(60, 2))
        .expect("opening trade failed");
    verify_reserved_margin(seller, 400_000);

    let too_many = margin_check_trade(&series, "short_2", buyer, seller, 301, Price::new(80, 2));
    assert!(
        matches!(
            &too_many,
            Err(TradeError::InsufficientMargin { user, balance, required })
                if *user == seller && *balance == 800_000 && *required == 802_000
        ),
        "expected InsufficientMargin, got {too_many:?}"
    );
    verify_cash_balance(seller, 1_000_000);
    verify_reserved_margin(seller, 400_000);

    margin_check_trade(&series, "short_3", buyer, seller, 300, Price::new(80, 2))
        .expect("a trade the post-trade equity covers must pass");
    verify_cash_balance(seller, 800_000);
    verify_reserved_margin(seller, 800_000);
    verify_position_qty(seller, &series.series_id, None, -400);
}

/// The other direction of the same rule: a gain realised by the trade counts.
/// $70 of equity, 100 longs at 0.60, price rises to 0.70. The gain of $10
/// brings equity to $80, which carries 114 contracts at 0.70: 14 more pass,
/// 15 do not.
#[test]
fn realised_gain_counts_towards_the_new_margin() {
    let buyer = create_test_user(1);
    let seller = create_test_user(2);
    let series = margin_check_series();
    setup_test_state(vec![(buyer, 700_000), (seller, 100_000_000)]);

    margin_check_trade(&series, "gain_1", buyer, seller, 100, Price::new(60, 2))
        .expect("opening trade failed");

    let too_many = margin_check_trade(&series, "gain_2", buyer, seller, 15, Price::new(70, 2));
    assert!(
        matches!(
            &too_many,
            Err(TradeError::InsufficientMargin { user, .. }) if *user == buyer
        ),
        "expected InsufficientMargin, got {too_many:?}"
    );

    margin_check_trade(&series, "gain_3", buyer, seller, 14, Price::new(70, 2))
        .expect("a trade the post-trade equity covers must pass");
    verify_cash_balance(buyer, 800_000);
    verify_reserved_margin(buyer, 798_000);
    verify_position_qty(buyer, &series.series_id, None, 114);
}
