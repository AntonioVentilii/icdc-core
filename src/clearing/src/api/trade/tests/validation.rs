use candid::Principal;
use shared::types::{
    BalanceDomain, Description, Outcome, OutcomeId, PayoffType, PayoutUnit, Price, Resolution,
    Series, SeriesId,
};

use crate::{
    api::trade::{api::validate_no_arbitrage, errors::TradeError, params::SubmitLimitOrderParams},
    memory::LIMIT_ORDERS,
    trade::service::ensure_price_within_payoff_bound,
    types::{
        trade::{LimitOrder, OrderId, Side},
        user::User,
    },
};

#[test]
fn categorical_arbitrage_validation() {
    let series_id = SeriesId::from("arb_test".to_owned());
    let outcome_yes = OutcomeId::from("Yes".to_owned());
    let outcome_no = OutcomeId::from("No".to_owned());

    let series = Series {
        resolution: Resolution::new("Resolved per oracle at expiry"),
        series_id: series_id.clone(),
        underlying: "ARB_TEST".to_owned(),
        expiry_ns: 2_000_000_000,
        start_ns: None,
        payoff_type: PayoffType::Categorical,
        strike: None,
        settlement_cap: None,
        price_precision: 6,
        payout_unit: PayoutUnit::usd(),
        outcomes: Some(vec![
            Outcome {
                id: outcome_yes.clone(),
                title: "Yes".to_owned(),
                description: None,
                icon_url: None,
            },
            Outcome {
                id: outcome_no.clone(),
                title: "No".to_owned(),
                description: None,
                icon_url: None,
            },
        ]),
        oracle_source: "oracle".to_owned(),
        creator: Principal::anonymous(),
        created_at_ns: 1_000_000_000,
        title: "Arbitrage Test".to_owned(),
        description: Description::plain("Test for arbitrage"),
        icon_url: None,
        banner_url: None,
        balance_domain: BalanceDomain::Settlement,
        trading_access: vec![],
        engine_id: None,
        forked_from: None,
        trading_rules: None,
        locale: None,
    };

    LIMIT_ORDERS.with(|m| m.borrow_mut().clear());

    // 1. Submit "Yes" order at $0.60 (Allowed)
    let params_yes = SubmitLimitOrderParams {
        order_id: OrderId::from("order_yes".to_owned()),
        series_id: series_id.clone(),
        outcome_id: Some(outcome_yes.clone()),
        side: Side::Buy,
        qty: 10,
        price: Price::new(600_000, 6),
    };

    assert!(validate_no_arbitrage(&series, &params_yes).is_ok());

    // Add it to memory
    LIMIT_ORDERS.with(|m| {
        m.borrow_mut().insert(
            params_yes.order_id.clone(),
            LimitOrder {
                order_id: params_yes.order_id,
                creator: User(Principal::anonymous()),
                series_id: series_id.clone(),
                outcome_id: Some(outcome_yes.clone()),
                side: Side::Buy,
                qty: 10,
                price: params_yes.price,
                blocked_margin_usd: 60_000,
                balance_domain: BalanceDomain::Settlement,
                vetted_by_rules: None,
            },
        );
    });

    // 2. Submit "No" order at $0.30 (Allowed, Sum = 0.90)
    let params_no_low = SubmitLimitOrderParams {
        order_id: OrderId::from("order_no_low".to_owned()),
        series_id: series_id.clone(),
        outcome_id: Some(outcome_no.clone()),
        side: Side::Buy,
        qty: 10,
        price: Price::new(300_000, 6),
    };
    assert!(validate_no_arbitrage(&series, &params_no_low).is_ok());

    // 3. Submit "No" order at $0.50 (Violation, Sum = 0.60 + 0.50 = 1.10)
    let params_no_high = SubmitLimitOrderParams {
        order_id: OrderId::from("order_no_high".to_owned()),
        series_id: series_id.clone(),
        outcome_id: Some(outcome_no.clone()),
        side: Side::Buy,
        qty: 10,
        price: Price::new(500_000, 6),
    };
    let result = validate_no_arbitrage(&series, &params_no_high);
    assert!(result.is_err());
    if let Err(TradeError::ArbitrageLimitExceeded { sum_usd, limit_usd }) = result {
        assert_eq!(sum_usd, 11_000);
        assert_eq!(limit_usd, 10_000);
    } else {
        panic!("Expected ArbitrageLimitExceeded error");
    }
}

#[test]
fn binary_arbitrage_validation() {
    let series_id = SeriesId::from("binary_arb".to_owned());
    let series = Series {
        resolution: Resolution::new("Resolved per oracle at expiry"),
        series_id: series_id.clone(),
        underlying: "BTC".to_owned(),
        expiry_ns: 2_000_000_000,
        start_ns: None,
        payoff_type: PayoffType::Binary,
        strike: Some(Price::new(50_000, 0)),
        settlement_cap: None,
        price_precision: 6,
        payout_unit: PayoutUnit::usd(),
        outcomes: None,
        oracle_source: "oracle".to_owned(),
        creator: Principal::anonymous(),
        created_at_ns: 1_000_000_000,
        title: "Binary Arb".to_owned(),
        description: Description::plain("Binary arb test"),
        icon_url: None,
        banner_url: None,
        balance_domain: BalanceDomain::Settlement,
        trading_access: vec![],
        engine_id: None,
        forked_from: None,
        trading_rules: None,
        locale: None,
    };

    // Price $1.10 (Violation)
    let params = SubmitLimitOrderParams {
        order_id: OrderId::from("order1".to_owned()),
        series_id: series_id.clone(),
        outcome_id: None,
        side: Side::Buy,
        qty: 10,
        price: Price::new(1_100_000, 6),
    };
    let result = validate_no_arbitrage(&series, &params);
    assert!(result.is_err());
}

/// A contract pays at most one unit, so an order priced above it is refused on
/// the sell side as well: there the short margin `unit - price` would be zero.
/// A price of exactly one unit stays legal on both sides.
#[test]
fn sell_orders_above_one_unit_are_rejected() {
    fn series_of(payoff_type: PayoffType, outcomes: Option<Vec<Outcome>>) -> Series {
        Series {
            resolution: Resolution::new("Resolved per oracle at expiry"),
            series_id: SeriesId::from("sell_bound".to_owned()),
            underlying: "BTC".to_owned(),
            expiry_ns: 2_000_000_000,
            start_ns: None,
            payoff_type,
            strike: None,
            settlement_cap: None,
            price_precision: 6,
            payout_unit: PayoutUnit::usd(),
            outcomes,
            oracle_source: "oracle".to_owned(),
            creator: Principal::anonymous(),
            created_at_ns: 1_000_000_000,
            title: "Sell bound".to_owned(),
            description: Description::plain("Sell bound test"),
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

    fn sell(
        series: &Series,
        outcome_id: Option<OutcomeId>,
        price: Price,
    ) -> Result<(), TradeError> {
        validate_no_arbitrage(
            series,
            &SubmitLimitOrderParams {
                order_id: OrderId::from("sell_bound_order".to_owned()),
                series_id: series.series_id.clone(),
                outcome_id,
                side: Side::Sell,
                qty: 10,
                price,
            },
        )
    }

    let binary = series_of(PayoffType::Binary, None);
    let above = sell(&binary, None, Price::new(1_000_001, 6));
    assert!(
        matches!(
            &above,
            Err(TradeError::ArbitrageLimitExceeded { sum_usd, limit_usd })
                if *sum_usd == 10_001 && *limit_usd == 10_000
        ),
        "expected ArbitrageLimitExceeded, got {above:?}"
    );
    assert!(sell(&binary, None, Price::new(1_000_000, 6)).is_ok());
    assert!(sell(&binary, None, Price::new(990_000, 6)).is_ok());

    let yes = OutcomeId::from("Yes".to_owned());
    let outcome = |id: &OutcomeId| Outcome {
        id: id.clone(),
        title: id.as_str().to_owned(),
        description: None,
        icon_url: None,
    };
    let no = OutcomeId::from("No".to_owned());
    let categorical = series_of(
        PayoffType::Categorical,
        Some(vec![outcome(&yes), outcome(&no)]),
    );
    let above = sell(&categorical, Some(yes.clone()), Price::new(11, 1));
    assert!(
        matches!(&above, Err(TradeError::ArbitrageLimitExceeded { .. })),
        "expected ArbitrageLimitExceeded, got {above:?}"
    );
    assert!(sell(&categorical, Some(yes), Price::new(1, 0)).is_ok());
}

#[test]
fn linear_order_price_cap_validation() {
    let series_id = SeriesId::from("linear_cap".to_owned());
    let series = Series {
        resolution: Resolution::new("Settles to oracle spot at expiry"),
        series_id: series_id.clone(),
        underlying: "USDBRL".to_owned(),
        expiry_ns: 2_000_000_000,
        start_ns: None,
        payoff_type: PayoffType::Linear,
        strike: None,
        settlement_cap: Some(Price::new(20_000_000, 6)), // $20.00 cap
        price_precision: 6,
        payout_unit: PayoutUnit::usd(),
        outcomes: None,
        oracle_source: "oracle".to_owned(),
        creator: Principal::anonymous(),
        created_at_ns: 1_000_000_000,
        title: "USD/BRL NDF".to_owned(),
        description: Description::plain("Linear cap test"),
        icon_url: None,
        banner_url: None,
        balance_domain: BalanceDomain::Settlement,
        trading_access: vec![],
        engine_id: None,
        forked_from: None,
        trading_rules: None,
        locale: None,
    };

    let order = |id: &str, side: Side, price_6dp: u128| SubmitLimitOrderParams {
        order_id: OrderId::from(id.to_owned()),
        series_id: series_id.clone(),
        outcome_id: None,
        side,
        qty: 5,
        price: Price::new(price_6dp, 6),
    };

    // Short within the band is accepted.
    assert!(validate_no_arbitrage(&series, &order("lin_sell_ok", Side::Sell, 8_000_000)).is_ok());

    // Short above the cap is rejected (would under-collateralize the short leg).
    assert!(matches!(
        validate_no_arbitrage(&series, &order("lin_sell_over", Side::Sell, 25_000_000)),
        Err(TradeError::PriceExceedsSettlementCap { .. })
    ));

    // Buy above the cap is likewise rejected: the cap is enforced on both sides.
    assert!(matches!(
        validate_no_arbitrage(&series, &order("lin_buy_over", Side::Buy, 25_000_000)),
        Err(TradeError::PriceExceedsSettlementCap { .. })
    ));
}

/// A series with no outcomes, for the checks that read only its payoff, cap and balance domain.
fn series_of(
    payoff_type: PayoffType,
    settlement_cap: Option<Price>,
    balance_domain: BalanceDomain,
) -> Series {
    Series {
        resolution: Resolution::new("Settles to oracle spot at expiry"),
        series_id: SeriesId::from("payoff_bound".to_owned()),
        underlying: "USDBRL".to_owned(),
        expiry_ns: 2_000_000_000,
        start_ns: None,
        payoff_type,
        strike: None,
        settlement_cap,
        price_precision: 6,
        payout_unit: PayoutUnit::usd(),
        outcomes: None,
        oracle_source: "oracle".to_owned(),
        creator: Principal::anonymous(),
        created_at_ns: 1_000_000_000,
        title: "Bound".to_owned(),
        description: Description::plain("Payoff bound test"),
        icon_url: None,
        banner_url: None,
        balance_domain,
        trading_access: vec![],
        engine_id: None,
        forked_from: None,
        trading_rules: None,
        locale: None,
    }
}

/// A trade priced above what one contract can pay (the cap of a `Linear`
/// series, one unit of a `Binary` or `Categorical` one) is refused; exactly
/// the bound passes. A `Social` series reserves no margin and is not bounded.
#[test]
fn trade_price_above_the_payoff_bound_is_rejected() {
    // Linear, cap $20.00.
    let linear = series_of(
        PayoffType::Linear,
        Some(Price::new(20_000_000, 6)),
        BalanceDomain::Settlement,
    );
    let above_cap = ensure_price_within_payoff_bound(&linear, &Price::new(25_000_000, 6));
    assert!(
        matches!(
            &above_cap,
            Err(TradeError::PriceExceedsSettlementCap { price_usd, cap_usd })
                if *price_usd == 250_000 && *cap_usd == 200_000
        ),
        "expected PriceExceedsSettlementCap, got {above_cap:?}"
    );
    assert!(ensure_price_within_payoff_bound(&linear, &Price::new(20_000_000, 6)).is_ok());
    // The entry is rounded up, so one micro above the cap is already over it.
    assert!(ensure_price_within_payoff_bound(&linear, &Price::new(20_000_001, 6)).is_err());

    // Binary and Categorical, one unit.
    for payoff_type in [PayoffType::Binary, PayoffType::Categorical] {
        let series = series_of(payoff_type, None, BalanceDomain::Settlement);
        let above_unit = ensure_price_within_payoff_bound(&series, &Price::new(1_000_001, 6));
        assert!(
            matches!(
                &above_unit,
                Err(TradeError::ArbitrageLimitExceeded { sum_usd, limit_usd })
                    if *sum_usd == 10_001 && *limit_usd == 10_000
            ),
            "expected ArbitrageLimitExceeded, got {above_unit:?}"
        );
        assert!(ensure_price_within_payoff_bound(&series, &Price::new(1_000_000, 6)).is_ok());
    }

    // Social: no margin at any price, so no bound.
    let social = series_of(PayoffType::Binary, None, BalanceDomain::Social);
    assert!(ensure_price_within_payoff_bound(&social, &Price::new(50, 0)).is_ok());
}

/// A limit order is held to the bound in every balance domain: unlike a matched trade, an order
/// above one unit is refused on a `Social` series too.
#[test]
fn order_price_above_the_payoff_bound_is_rejected_on_a_social_series() {
    let social = series_of(PayoffType::Binary, None, BalanceDomain::Social);
    let order = |side: Side, price_6dp: u128| SubmitLimitOrderParams {
        order_id: OrderId::from("social_bound".to_owned()),
        series_id: social.series_id.clone(),
        outcome_id: None,
        side,
        qty: 5,
        price: Price::new(price_6dp, 6),
    };

    for side in [Side::Buy, Side::Sell] {
        let above_unit = validate_no_arbitrage(&social, &order(side, 1_000_001));
        assert!(
            matches!(
                &above_unit,
                Err(TradeError::ArbitrageLimitExceeded { sum_usd, limit_usd })
                    if *sum_usd == 10_001 && *limit_usd == 10_000
            ),
            "expected ArbitrageLimitExceeded, got {above_unit:?}"
        );
        assert!(validate_no_arbitrage(&social, &order(side, 1_000_000)).is_ok());
    }
}
