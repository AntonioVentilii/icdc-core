use candid::Principal;
use shared::types::{
    BalanceDomain, Description, Outcome, OutcomeId, PayoffType, PayoutUnit, Price, Resolution,
    Series, SeriesId, SettlementInput,
};

use crate::{
    api::trade::{
        api::{mint_complete_set_logic, redeem_complete_set_logic},
        tests::utils::{
            create_test_user, execute_trade_checked, settle_series_checked, setup_test_state,
            verify_cash_balance, verify_position_qty, verify_reserved_margin,
        },
    },
    memory::{ACCOUNT_STATES, EVENTS, POSITIONS, SETTLEMENT_LEADERBOARD},
    trade::types::ExecuteTradeParams,
    types::{
        event::{Event, EventType},
        leaderboard::LeaderboardWindow,
        trade::TradeId,
        user::User,
    },
};

#[test]
fn categorical_mint_redeem_complete_set() {
    let user = create_test_user(1);
    let series_id = SeriesId::from("cat_test".to_owned());
    let outcome_a = OutcomeId::from("A".to_owned());
    let outcome_b = OutcomeId::from("B".to_owned());

    let series = Series {
        resolution: Resolution::new("Resolved per oracle at expiry"),
        series_id: series_id.clone(),
        underlying: "ICP".to_owned(),
        expiry_ns: 2_000_000_000,
        start_ns: None,
        payoff_type: PayoffType::Categorical,
        strike: None,
        settlement_cap: None,
        price_precision: 8,
        payout_unit: PayoutUnit::usd(),
        outcomes: Some(vec![
            Outcome {
                id: outcome_a.clone(),
                title: "A".to_owned(),
                description: None,
                icon_url: None,
            },
            Outcome {
                id: outcome_b.clone(),
                title: "B".to_owned(),
                description: None,
                icon_url: None,
            },
        ]),
        oracle_source: "oracle".to_owned(),
        creator: Principal::anonymous(),
        created_at_ns: 1_000_000_000,
        title: "Cat Test".to_owned(),
        description: Description::plain("Categorical test"),
        icon_url: None,
        banner_url: None,
        balance_domain: BalanceDomain::Settlement,
        trading_access: vec![],
        engine_id: None,
        forked_from: None,
        trading_rules: None,
        locale: None,
    };

    setup_test_state(vec![(user, 100_000)]);

    mint_complete_set_logic(user, &series_id, &series, 5).expect("mint failed");
    verify_cash_balance(user, 100_000); // Cash stays same
    verify_position_qty(user, &series_id, Some(&outcome_a), 5);
    verify_position_qty(user, &series_id, Some(&outcome_b), 5);

    redeem_complete_set_logic(user, &series_id, &series, 2).expect("redeem failed");
    verify_cash_balance(user, 100_000); // Cash stays same
    verify_position_qty(user, &series_id, Some(&outcome_a), 3);
    verify_position_qty(user, &series_id, Some(&outcome_b), 3);
}

#[test]
fn categorical_lifecycle_scenario() {
    let seller = create_test_user(1);
    let buyer = create_test_user(2);
    let series_id = SeriesId::from("lifecycle_test".to_owned());
    let outcome_a = OutcomeId::from("A".to_owned());
    let outcome_b = OutcomeId::from("B".to_owned());
    let outcome_c = OutcomeId::from("C".to_owned());

    let series = Series {
        resolution: Resolution::new("Resolved per oracle at expiry"),
        series_id: series_id.clone(),
        underlying: "EVENT_2024".to_owned(),
        expiry_ns: 2_000_000_000,
        start_ns: None,
        payoff_type: PayoffType::Categorical,
        strike: None,
        settlement_cap: None,
        price_precision: 8,
        payout_unit: PayoutUnit::usd(),
        outcomes: Some(vec![
            Outcome {
                id: outcome_a.clone(),
                title: "A".to_owned(),
                description: None,
                icon_url: None,
            },
            Outcome {
                id: outcome_b.clone(),
                title: "B".to_owned(),
                description: None,
                icon_url: None,
            },
            Outcome {
                id: outcome_c.clone(),
                title: "C".to_owned(),
                description: None,
                icon_url: None,
            },
        ]),
        oracle_source: "oracle".to_owned(),
        creator: Principal::anonymous(),
        created_at_ns: 1_000_000_000,
        title: "Lifecycle Test".to_owned(),
        description: Description::plain("Full scenario test"),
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

    mint_complete_set_logic(seller, &series_id, &series, 10).expect("mint failed");
    verify_cash_balance(seller, 200_000); // Cash stays same

    execute_trade_checked(
        &series,
        ExecuteTradeParams {
            trade_id: TradeId::from("trade_1".to_owned()),
            series_id: series_id.clone(),
            outcome_id: Some(outcome_a.clone()),
            buyer,
            seller,
            qty: 10,
            price: Price::new(40_000_000, 8),
            buyer_unblock_amount: None,
            seller_unblock_amount: None,
        },
    );

    // The set reserves 100,000, split 33,334 on A (the first outcome takes what does not
    // divide by three) and 33,333 on B and on C. Selling A at 40,000 realises 6,666.
    verify_cash_balance(seller, 206_666);
    verify_cash_balance(buyer, 100_000); // Cash stays same

    verify_position_qty(seller, &series_id, Some(&outcome_a), 0);
    verify_position_qty(seller, &series_id, Some(&outcome_b), 10);
    verify_position_qty(seller, &series_id, Some(&outcome_c), 10);
    verify_position_qty(buyer, &series_id, Some(&outcome_a), 10);

    settle_series_checked(&series, &SettlementInput::Outcome(outcome_a.clone()));

    verify_cash_balance(buyer, 160_000); // 100k initial + (100k payoff - 40k margin)
                                         // 206,666 after the trade, less the 66,666 reserved on B and C, which pay nothing. The two
                                         // accounts started with 300,000 between them and end with 300,000.
    verify_cash_balance(seller, 140_000);

    verify_position_qty(buyer, &series_id, Some(&outcome_a), 0);
    verify_position_qty(seller, &series_id, Some(&outcome_b), 0);
    verify_position_qty(seller, &series_id, Some(&outcome_c), 0);
}

#[test]
fn categorical_short_settlement() {
    let seller = create_test_user(1);
    let buyer = create_test_user(2);
    let series_id = SeriesId::from("short_test".to_owned());
    let outcome_a = OutcomeId::from("A".to_owned());
    let outcome_b = OutcomeId::from("B".to_owned());

    let series = Series {
        resolution: Resolution::new("Resolved per oracle at expiry"),
        series_id: series_id.clone(),
        underlying: "EVENT".to_owned(),
        expiry_ns: 2_000_000_000,
        start_ns: None,
        payoff_type: PayoffType::Categorical,
        strike: None,
        settlement_cap: None,
        price_precision: 8,
        payout_unit: PayoutUnit::usd(),
        outcomes: Some(vec![
            Outcome {
                id: outcome_a.clone(),
                title: "A".to_owned(),
                description: None,
                icon_url: None,
            },
            Outcome {
                id: outcome_b.clone(),
                title: "B".to_owned(),
                description: None,
                icon_url: None,
            },
        ]),
        oracle_source: "oracle".to_owned(),
        creator: Principal::anonymous(),
        created_at_ns: 1_000_000_000,
        title: "Short Test".to_owned(),
        description: Description::plain("Short test"),
        icon_url: None,
        banner_url: None,
        balance_domain: BalanceDomain::Settlement,
        trading_access: vec![],
        engine_id: None,
        forked_from: None,
        trading_rules: None,
        locale: None,
    };

    setup_test_state(vec![(seller, 100_000), (buyer, 100_000)]);

    execute_trade_checked(
        &series,
        ExecuteTradeParams {
            trade_id: TradeId::from("short_trade".to_owned()),
            series_id: series_id.clone(),
            outcome_id: Some(outcome_a.clone()),
            buyer,
            seller,
            qty: 10,
            price: Price::new(40_000_000, 8),
            buyer_unblock_amount: None,
            seller_unblock_amount: None,
        },
    );

    // After trade, cash stays same
    verify_cash_balance(buyer, 100_000);
    verify_cash_balance(seller, 100_000);

    // Settle with Outcome B winning (so A loses)
    settle_series_checked(&series, &SettlementInput::Outcome(outcome_b.clone()));

    // Results:
    // Buyer (Long A): receives 0. Final = 100k - 40k = 60k.
    // Seller (Short A): receives 1.0 payoff. Final = 100k + (100k - 60k) = 140k.
    verify_cash_balance(buyer, 60_000);
    verify_cash_balance(seller, 140_000);
}

#[test]
fn categorical_short_loss() {
    let seller = create_test_user(1);
    let buyer = create_test_user(2);
    let series_id = SeriesId::from("short_loss_test".to_owned());
    let outcome_a = OutcomeId::from("A".to_owned());
    let outcome_b = OutcomeId::from("B".to_owned());

    let series = Series {
        resolution: Resolution::new("Resolved per oracle at expiry"),
        series_id: series_id.clone(),
        underlying: "EVENT".to_owned(),
        expiry_ns: 2_000_000_000,
        start_ns: None,
        payoff_type: PayoffType::Categorical,
        strike: None,
        settlement_cap: None,
        price_precision: 8,
        payout_unit: PayoutUnit::usd(),
        outcomes: Some(vec![
            Outcome {
                id: outcome_a.clone(),
                title: "A".to_owned(),
                description: None,
                icon_url: None,
            },
            Outcome {
                id: outcome_b.clone(),
                title: "B".to_owned(),
                description: None,
                icon_url: None,
            },
        ]),
        oracle_source: "oracle".to_owned(),
        creator: Principal::anonymous(),
        created_at_ns: 1_000_000_000,
        title: "Short Loss Test".to_owned(),
        description: Description::plain("Short loss test"),
        icon_url: None,
        banner_url: None,
        balance_domain: BalanceDomain::Settlement,
        trading_access: vec![],
        engine_id: None,
        forked_from: None,
        trading_rules: None,
        locale: None,
    };

    setup_test_state(vec![(seller, 100_000), (buyer, 100_000)]);

    execute_trade_checked(
        &series,
        ExecuteTradeParams {
            trade_id: TradeId::from("short_loss_trade".to_owned()),
            series_id: series_id.clone(),
            outcome_id: Some(outcome_a.clone()),
            buyer,
            seller,
            qty: 10,
            price: Price::new(40_000_000, 8),
            buyer_unblock_amount: None,
            seller_unblock_amount: None,
        },
    );

    // Settle with Outcome A winning
    settle_series_checked(&series, &SettlementInput::Outcome(outcome_a.clone()));

    // Results:
    // Buyer (Long A): receives 1.0 payoff. Final = 100k + (100k - 40k) = 160k.
    // Seller (Short A): receives 0. Final = 100k - 60k = 40k.
    verify_cash_balance(buyer, 160_000);
    verify_cash_balance(seller, 40_000);
}

fn three_outcome_series(id: &str) -> (Series, [OutcomeId; 3]) {
    let ids = ["A", "B", "C"].map(|name| OutcomeId::from(name.to_owned()));
    let series = Series {
        resolution: Resolution::new("Resolved per oracle at expiry"),
        series_id: SeriesId::from(id.to_owned()),
        underlying: "EVENT".to_owned(),
        expiry_ns: 2_000_000_000,
        start_ns: None,
        payoff_type: PayoffType::Categorical,
        strike: None,
        settlement_cap: None,
        price_precision: 8,
        payout_unit: PayoutUnit::usd(),
        outcomes: Some(
            ids.iter()
                .map(|id| Outcome {
                    id: id.clone(),
                    title: id.as_str().to_owned(),
                    description: None,
                    icon_url: None,
                })
                .collect(),
        ),
        oracle_source: "oracle".to_owned(),
        creator: Principal::anonymous(),
        created_at_ns: 1_000_000_000,
        title: "Three outcomes".to_owned(),
        description: Description::plain("Three outcomes"),
        icon_url: None,
        banner_url: None,
        balance_domain: BalanceDomain::Settlement,
        trading_access: vec![],
        engine_id: None,
        forked_from: None,
        trading_rules: None,
        locale: None,
    };
    (series, ids)
}

/// `buyer` buys `qty` of every outcome from `seller`, each at its own price.
fn buy_every_outcome(
    series: &Series,
    ids: &[OutcomeId; 3],
    buyer: User,
    seller: User,
    qty: i128,
    prices: [Price; 3],
) {
    for (outcome_id, price) in ids.iter().zip(prices) {
        execute_trade_checked(
            series,
            ExecuteTradeParams {
                trade_id: TradeId::from(format!(
                    "{}_{}",
                    series.series_id.as_str(),
                    outcome_id.as_str()
                )),
                series_id: series.series_id.clone(),
                outcome_id: Some(outcome_id.clone()),
                buyer,
                seller,
                qty,
                price,
                buyer_unblock_amount: None,
                seller_unblock_amount: None,
            },
        );
    }
}

fn cash_of(user: User) -> i128 {
    ACCOUNT_STATES.with(|accounts| {
        accounts.borrow().get(&user).map_or(0, |account| {
            account.get_cash_balance_usd(BalanceDomain::Settlement)
        })
    })
}

/// A set assembled on the book above par must realise its loss when it is
/// redeemed. The buyer pays 1.00 for each of three outcomes (3.00 a set, the
/// sellers reserve nothing at that price): redeeming ten sets returns their
/// value of 10 against a cost of 30, so the buyer is down 20, which is exactly
/// what the sellers collect at settlement. Releasing the margin without the
/// cash entry would leave the buyer whole and the sellers 20 richer, out of
/// nothing.
#[test]
fn redeeming_a_set_bought_above_par_realises_the_loss() {
    let buyer = create_test_user(1);
    let seller = create_test_user(2);
    let (series, ids) = three_outcome_series("above_par");
    setup_test_state(vec![(buyer, 1_000_000), (seller, 0)]);

    let one = || Price::new(1, 0);
    buy_every_outcome(&series, &ids, buyer, seller, 10, [one(), one(), one()]);
    verify_reserved_margin(buyer, 300_000);
    verify_reserved_margin(seller, 0);

    redeem_complete_set_logic(buyer, &series.series_id, &series, 10).expect("redeem failed");
    verify_cash_balance(buyer, 800_000);
    verify_reserved_margin(buyer, 0);
    for id in &ids {
        verify_position_qty(buyer, &series.series_id, Some(id), 0);
    }

    settle_series_checked(&series, &SettlementInput::Outcome(ids[0].clone()));
    verify_cash_balance(buyer, 800_000);
    verify_cash_balance(seller, 200_000);
    assert_eq!(
        cash_of(buyer) + cash_of(seller),
        1_000_000,
        "the series must be zero-sum across redemption and settlement"
    );
}

/// The mirror case: a set bought below par (0.30 an outcome, 0.90 a set)
/// realises its gain of 0.10 a set on redemption, and the sellers lose the
/// same amount at settlement.
#[test]
fn redeeming_a_set_bought_below_par_realises_the_gain() {
    let buyer = create_test_user(1);
    let seller = create_test_user(2);
    let (series, ids) = three_outcome_series("below_par");
    setup_test_state(vec![(buyer, 1_000_000), (seller, 1_000_000)]);

    let cheap = || Price::new(30, 2);
    buy_every_outcome(
        &series,
        &ids,
        buyer,
        seller,
        10,
        [cheap(), cheap(), cheap()],
    );
    verify_reserved_margin(buyer, 90_000);
    verify_reserved_margin(seller, 210_000);

    redeem_complete_set_logic(buyer, &series.series_id, &series, 10).expect("redeem failed");
    verify_cash_balance(buyer, 1_010_000);
    verify_reserved_margin(buyer, 0);

    settle_series_checked(&series, &SettlementInput::Outcome(ids[1].clone()));
    verify_cash_balance(seller, 990_000);
    verify_reserved_margin(seller, 0);
    assert_eq!(cash_of(buyer) + cash_of(seller), 2_000_000);
}

/// Redeeming part of a holding releases that share of each position's cost
/// and leaves the rest untouched: 4 of 10 sets bought at 0.40 an outcome
/// release 1.60 of margin per outcome and realise 4.00 - 4.80 = -0.80.
#[test]
fn partial_redemption_settles_the_redeemed_share_only() {
    let buyer = create_test_user(1);
    let seller = create_test_user(2);
    let (series, ids) = three_outcome_series("partial");
    setup_test_state(vec![(buyer, 1_000_000), (seller, 1_000_000)]);

    let price = || Price::new(40, 2);
    buy_every_outcome(
        &series,
        &ids,
        buyer,
        seller,
        10,
        [price(), price(), price()],
    );
    verify_reserved_margin(buyer, 120_000);

    redeem_complete_set_logic(buyer, &series.series_id, &series, 4).expect("redeem failed");
    verify_cash_balance(buyer, 992_000);
    verify_reserved_margin(buyer, 72_000);
    POSITIONS.with(|positions| {
        let positions = positions.borrow();
        for id in &ids {
            let position = positions
                .get(&(buyer, series.series_id.clone(), Some(id.clone())))
                .expect("position must remain");
            assert_eq!(position.net_qty, 6);
            assert_eq!(position.reserved_margin_usd, 24_000);
        }
    });
}

/// A holder missing one outcome has no set to redeem, and the refusal leaves
/// the two positions it does hold exactly as they were.
#[test]
fn redeeming_without_every_outcome_changes_nothing() {
    let buyer = create_test_user(1);
    let seller = create_test_user(2);
    let (series, ids) = three_outcome_series("incomplete");
    setup_test_state(vec![(buyer, 1_000_000), (seller, 1_000_000)]);

    for outcome_id in &ids[..2] {
        execute_trade_checked(
            &series,
            ExecuteTradeParams {
                trade_id: TradeId::from(format!("incomplete_{}", outcome_id.as_str())),
                series_id: series.series_id.clone(),
                outcome_id: Some(outcome_id.clone()),
                buyer,
                seller,
                qty: 10,
                price: Price::new(40, 2),
                buyer_unblock_amount: None,
                seller_unblock_amount: None,
            },
        );
    }

    let result = redeem_complete_set_logic(buyer, &series.series_id, &series, 10);
    assert!(result.is_err(), "expected a refusal, got {result:?}");
    verify_cash_balance(buyer, 1_000_000);
    verify_reserved_margin(buyer, 80_000);
    verify_position_qty(buyer, &series.series_id, Some(&ids[0]), 10);
    verify_position_qty(buyer, &series.series_id, Some(&ids[1]), 10);
}

fn redemptions_of(user: User) -> Vec<Event> {
    EVENTS.with(|events| {
        events
            .borrow()
            .iter()
            .filter(|e| e.user == user && matches!(e.event_type, EventType::Redeemed))
            .cloned()
            .collect()
    })
}

fn all_time_pnl(user: User) -> Option<(i128, u64)> {
    SETTLEMENT_LEADERBOARD.with(|index| {
        index
            .borrow()
            .get(&(LeaderboardWindow::AllTime, 0))
            .and_then(|period| period.get(&user))
            .map(|aggregate| (aggregate.realized_pnl, aggregate.settled_count))
    })
}

/// A redemption is recorded as one event that carries the cash it realised,
/// and that cash reaches the leaderboard as a settlement's does.
#[test]
fn a_redemption_is_recorded_with_the_cash_it_realised() {
    let buyer = create_test_user(1);
    let seller = create_test_user(2);
    let (series, ids) = three_outcome_series("redeemed_event");
    setup_test_state(vec![(buyer, 1_000_000), (seller, 1_000_000)]);
    let cheap = || Price::new(30, 2);
    buy_every_outcome(
        &series,
        &ids,
        buyer,
        seller,
        10,
        [cheap(), cheap(), cheap()],
    );

    redeem_complete_set_logic(buyer, &series.series_id, &series, 4).expect("redeem failed");

    let events = redemptions_of(buyer);
    assert_eq!(events.len(), 1, "one event per redemption");
    assert_eq!(events[0].series_id, series.series_id);
    assert_eq!(events[0].qty, 4_000, "four sets, 0.10 gained on each");
    assert_eq!(
        events[0].price,
        Price::new(10_000, 4),
        "a set is worth 1.00"
    );
    assert_eq!(all_time_pnl(buyer), Some((4_000, 1)));

    // The rest of the position redeems as a second event, and the two add up.
    redeem_complete_set_logic(buyer, &series.series_id, &series, 6).expect("redeem failed");
    assert_eq!(redemptions_of(buyer).len(), 2);
    assert_eq!(all_time_pnl(buyer), Some((10_000, 2)));
    assert!(redemptions_of(seller).is_empty());
}

/// A set minted at par realises nothing: the event is there, with no cash.
#[test]
fn a_redemption_at_par_is_recorded_with_no_cash() {
    let user = create_test_user(1);
    let (series, _) = three_outcome_series("redeemed_at_par");
    setup_test_state(vec![(user, 1_000_000)]);
    mint_complete_set_logic(user, &series.series_id, &series, 3).expect("mint failed");

    redeem_complete_set_logic(user, &series.series_id, &series, 3).expect("redeem failed");

    let events = redemptions_of(user);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].qty, 0);
    assert_eq!(all_time_pnl(user), Some((0, 1)));
}

/// A refused redemption leaves no event behind.
#[test]
fn a_refused_redemption_records_nothing() {
    let user = create_test_user(1);
    let (series, _) = three_outcome_series("redeemed_refused");
    setup_test_state(vec![(user, 1_000_000)]);

    let result = redeem_complete_set_logic(user, &series.series_id, &series, 1);

    assert!(result.is_err(), "expected a refusal, got {result:?}");
    assert!(redemptions_of(user).is_empty());
    assert_eq!(all_time_pnl(user), None);
}
