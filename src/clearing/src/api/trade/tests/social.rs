use candid::Principal;
use shared::types::{
    BalanceDomain, Description, NonMonetaryUnit, PayoffType, PayoutUnit, Price, Resolution, Series,
    SeriesId, SettlementInput, SocialReward,
};

use crate::{
    api::trade::tests::utils::{
        create_test_user, execute_trade_checked, settle_series_checked, setup_test_state,
        verify_cash_balance, verify_position_qty,
    },
    memory::{ACCOUNT_STATES, POSITIONS},
    trade::types::ExecuteTradeParams,
    types::{margin::PositionsMap, trade::TradeId},
    RefCell,
};

fn social_series(id: &str) -> Series {
    Series {
        resolution: Resolution::new("Resolved per oracle at expiry"),
        series_id: SeriesId::from(id.to_owned()),
        underlying: "PIZZA_CHALLENGE".to_owned(),
        expiry_ns: 2_000_000_000,
        start_ns: None,
        payoff_type: PayoffType::Binary,
        strike: None,
        settlement_cap: None,
        price_precision: 0,
        payout_unit: PayoutUnit::NonMonetary(NonMonetaryUnit::Social(SocialReward {
            title: "Pizza 🍕".to_owned(),
            description: Some("Betting a Pepperoni Pizza on whether I stop smoking".to_owned()),
            icon_url: Some("https://example.com/pizza.png".to_owned()),
        })),
        outcomes: None,
        oracle_source: "social_oracle".to_owned(),
        creator: Principal::anonymous(),
        created_at_ns: 1_000_000_000,
        title: "Stop Smoking Pizza Bet".to_owned(),
        description: Description::plain("Betting a pizza on whether I stop smoking"),
        icon_url: None,
        banner_url: None,
        balance_domain: BalanceDomain::Social,
        trading_access: vec![],
        engine_id: None,
        forked_from: None,
        trading_rules: None,
        locale: None,
    }
}

#[test]
fn social_trade_scenario() {
    let seller = create_test_user(1);
    let buyer = create_test_user(2);
    let series = social_series("social_pizza_bet");
    let series_id = series.series_id.clone();

    // SETUP: Users have ZERO balance
    setup_test_state(vec![(seller, 0), (buyer, 0)]);

    let price = Price::new(50, 0); // 50% probability
    let qty = 1;

    // TRADE: Should succeed even with 0 balance
    execute_trade_checked(
        &series,
        ExecuteTradeParams {
            trade_id: TradeId::from("trade_social_1".to_owned()),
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

    // VERIFY: reserved_margin_usd should be 0
    verify_position_qty(buyer, &series_id, None, 1);
    verify_position_qty(seller, &series_id, None, -1);

    // Check internal reservation (margin) is 0
    POSITIONS.with(|p: &RefCell<PositionsMap>| {
        let p = p.borrow();
        let b_pos = p.get(&(buyer, series_id.clone(), None)).unwrap();
        let s_pos = p.get(&(seller, series_id.clone(), None)).unwrap();
        assert_eq!(b_pos.reserved_margin_usd, 0);
        assert_eq!(s_pos.reserved_margin_usd, 0);
    });

    // SETTLEMENT: Result is "Yes" (Price = 1.0)
    settle_series_checked(&series, &SettlementInput::Price(Price::new(1, 0)));

    // VERIFY: Balances remain 0
    verify_cash_balance(buyer, 0);
    verify_cash_balance(seller, 0);

    // Ensure positions are cleared
    POSITIONS.with(|p: &RefCell<PositionsMap>| {
        let p = p.borrow();
        assert!(!p.contains_key(&(buyer, series_id.clone(), None)));
        assert!(!p.contains_key(&(seller, series_id, None)));
    });
}

/// A Social series must move no cash on either leg, whichever way it resolves.
/// The short's payout is derived as `1 - unit payoff`, so a unit payoff of zero
/// alone would hand every short contract a full unit.
#[test]
fn social_settlement_moves_no_cash_on_either_leg() {
    for (name, resolved) in [("social_yes", 1_u128), ("social_no", 0)] {
        let seller = create_test_user(1);
        let buyer = create_test_user(2);
        let series = social_series(name);
        let series_id = series.series_id.clone();

        setup_test_state(vec![(seller, 0), (buyer, 0)]);

        execute_trade_checked(
            &series,
            ExecuteTradeParams {
                trade_id: TradeId::from(format!("{name}_trade")),
                series_id: series_id.clone(),
                outcome_id: None,
                buyer,
                seller,
                qty: 3,
                price: Price::new(50, 2),
                buyer_unblock_amount: None,
                seller_unblock_amount: None,
            },
        );

        settle_series_checked(&series, &SettlementInput::Price(Price::new(resolved, 0)));

        ACCOUNT_STATES.with(|accounts| {
            let accounts = accounts.borrow();
            for user in [buyer, seller] {
                let account = accounts.get(&user).expect("account must exist");
                for domain in [BalanceDomain::Social, BalanceDomain::Settlement] {
                    assert_eq!(
                        account.get_cash_balance_usd(domain),
                        0,
                        "{name}: {user:?} must hold no cash in {domain:?}"
                    );
                    assert_eq!(account.get_reserved_margin_usd(domain), 0);
                }
            }
        });
    }
}
