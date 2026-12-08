//! `Call` and `Put` on the margin model (`docs/plans/margin-options-implementation.md`): the
//! premium paid at the trade, the gate on short positions, and settlement, each proven for both
//! parties of every trade and both legs of every contract.

use std::collections::BTreeMap;

use candid::Principal;
use shared::types::{
    BalanceDomain, Description, PayoffType, PayoutUnit, Price, Resolution, Series, SeriesId,
    SettlementInput,
};

use crate::{
    api::{
        settlement::api::{apply_settlement_accounting_logic, prepare_settlement_impl},
        trade::{
            freeze_position_for_transfer_impl, params::FreezePositionForTransferParams,
            submit_market_order_impl, tests::utils::*,
        },
    },
    memory::{
        ACCOUNT_STATES, EXECUTED_TRADES, FROZEN_TRANSFERS, LIMIT_ORDERS, POSITIONS, SERIES,
        SETTLEMENT_PLANS,
    },
    payoffs::get_order_reserve,
    trade::{
        orders::cancel_resting_orders,
        rules::check_short_option,
        service::{apply_trade_ungated, execute_trade_impl},
        types::ExecuteTradeParams,
    },
    types::{
        margin::Position,
        trade::{LimitOrder, OrderId, ShortOptionNeedsMarginEngine, Side, TradeId, TransferId},
        user::User,
    },
    TradeError,
};

const DOMAIN: BalanceDomain = BalanceDomain::Settlement;
const KINDS: [PayoffType; 2] = [PayoffType::Call, PayoffType::Put];
/// $100,000 in USD base units.
const FUNDS: u128 = 1_000_000_000;

/// An option struck at $100.
fn option_series(kind: PayoffType) -> Series {
    Series {
        resolution: Resolution::new("Resolved per oracle at expiry"),
        series_id: SeriesId::from(format!("option-{kind:?}")),
        underlying: "BTC".to_owned(),
        expiry_ns: 2_000_000_000,
        start_ns: None,
        payoff_type: kind,
        strike: Some(Price::new(100_0000_0000, 8)),
        settlement_cap: None,
        price_precision: 8,
        payout_unit: PayoutUnit::usd(),
        outcomes: None,
        oracle_source: "oracle".to_owned(),
        creator: Principal::anonymous(),
        created_at_ns: 1_000_000_000,
        title: "Option".to_owned(),
        description: Description::plain("An option"),
        icon_url: None,
        banner_url: None,
        balance_domain: DOMAIN,
        trading_access: vec![],
        engine_id: None,
        forked_from: None,
        trading_rules: None,
        locale: None,
    }
}

/// A price in dollars and ten-thousandths of a dollar, at the series' 8 decimals.
fn price(dollars: u128, ten_thousandths: u128) -> Price {
    Price::new(dollars * 1_0000_0000 + ten_thousandths * 1_0000, 8)
}

/// The same price in USD base units.
fn usd(dollars: i128, ten_thousandths: i128) -> i128 {
    dollars * 10_000 + ten_thousandths
}

fn reset(users: &[User]) {
    setup_test_state(users.iter().map(|user| (*user, FUNDS)).collect());
    LIMIT_ORDERS.with(|m| m.borrow_mut().clear());
    EXECUTED_TRADES.with(|m| m.borrow_mut().clear());
    SETTLEMENT_PLANS.with(|m| m.borrow_mut().clear());
}

/// Puts a position in the state as a trade would have left it: an option reserves nothing.
fn hold(user: User, series: &Series, net_qty: i128) {
    if net_qty == 0 {
        return;
    }
    POSITIONS.with(|p| {
        p.borrow_mut().insert(
            (user, series.series_id.clone(), None),
            Position {
                user,
                series_id: series.series_id.clone(),
                outcome_id: None,
                net_qty,
                reserved_margin_usd: 0,
            },
        );
    });
}

fn cash(user: User) -> i128 {
    ACCOUNT_STATES.with(|a| {
        a.borrow()
            .get(&user)
            .map_or(0, |account| account.get_cash_balance_usd(DOMAIN))
    })
}

fn reserved(user: User) -> u128 {
    ACCOUNT_STATES.with(|a| {
        a.borrow()
            .get(&user)
            .map_or(0, |account| account.get_reserved_margin_usd(DOMAIN))
    })
}

fn position(user: User, series: &Series) -> i128 {
    POSITIONS.with(|p| {
        p.borrow()
            .get(&(user, series.series_id.clone(), None))
            .map_or(0, |position| position.net_qty)
    })
}

fn trade(
    id: &str,
    series: &Series,
    buyer: User,
    seller: User,
    qty: i128,
    at: &Price,
) -> ExecuteTradeParams {
    ExecuteTradeParams {
        trade_id: TradeId::from(id.to_owned()),
        series_id: series.series_id.clone(),
        outcome_id: None,
        buyer,
        seller,
        qty,
        price: at.clone(),
        buyer_unblock_amount: None,
        seller_unblock_amount: None,
    }
}

/// Every shape of trade, as the positions `(buyer, seller)` hold before it and its quantity:
/// open, increase, reduce, close, a flip on each side, and a buyer covering a short against a
/// seller adding to one.
const SHAPES: [(i128, i128, i128); 8] = [
    (0, 0, 3),
    (3, -3, 2),
    (-5, 5, 2),
    (-5, 5, 5),
    (-2, 2, 5),
    (-4, -1, 2),
    (0, 5, 5),
    (-3, 5, 5),
];

/// On every trade the buyer pays the premium and the seller receives the same figure, whatever
/// the two held before and whatever the price was before; nothing is reserved on either side.
#[test]
fn every_trade_moves_the_premium_from_buyer_to_seller() {
    let buyer = create_test_user(1);
    let seller = create_test_user(2);
    for kind in KINDS {
        let series = option_series(kind);
        for (buyer_before, seller_before, qty) in SHAPES {
            for (at, price_usd) in [(price(3, 0), usd(3, 0)), (price(9, 5_000), usd(9, 5_000))] {
                reset(&[buyer, seller]);
                hold(buyer, &series, buyer_before);
                hold(seller, &series, seller_before);

                apply_trade_ungated(&series, trade("t", &series, buyer, seller, qty, &at))
                    .expect("the trade applies");

                let premium = qty * price_usd;
                let funds = FUNDS.cast_signed();
                assert_eq!(cash(buyer), funds - premium, "buyer pays");
                assert_eq!(cash(seller), funds + premium, "seller receives");
                assert_eq!(cash(buyer) + cash(seller), 2 * funds, "nothing created");
                assert_eq!(reserved(buyer), 0);
                assert_eq!(reserved(seller), 0);
                assert_eq!(position(buyer, &series), buyer_before + qty);
                assert_eq!(position(seller, &series), seller_before - qty);
            }
        }
    }
}

/// Bought at 5 and sold at 7 leaves 2 a contract in cash, and the reverse costs 2: the profit
/// and loss of an option is the premiums, for the long and for the short alike.
#[test]
fn a_round_trip_realises_the_difference_of_the_premiums() {
    let long = create_test_user(1);
    let short = create_test_user(2);
    for kind in KINDS {
        let series = option_series(kind);
        reset(&[long, short]);
        apply_trade_ungated(
            &series,
            trade("open", &series, long, short, 10, &price(5, 0)),
        )
        .expect("opens");
        apply_trade_ungated(
            &series,
            trade("close", &series, short, long, 10, &price(7, 0)),
        )
        .expect("closes");

        let funds = FUNDS.cast_signed();
        assert_eq!(cash(long), funds + 10 * usd(2, 0));
        assert_eq!(cash(short), funds - 10 * usd(2, 0));
        assert_eq!(position(long, &series), 0);
        assert_eq!(position(short, &series), 0);
        assert_eq!(reserved(long) + reserved(short), 0);
    }
}

/// A buyer whose equity does not cover the premium is refused, and neither account changes.
#[test]
fn a_buyer_without_the_premium_is_rejected_and_nothing_changes() {
    let buyer = create_test_user(1);
    let seller = create_test_user(2);
    for kind in KINDS {
        let series = option_series(kind);
        setup_test_state(vec![(buyer, 29_999), (seller, FUNDS)]);
        EXECUTED_TRADES.with(|m| m.borrow_mut().clear());
        hold(seller, &series, 1);

        // One contract at $3 costs 30,000 base units; the buyer holds one less.
        let result =
            execute_trade_impl(&series, trade("t", &series, buyer, seller, 1, &price(3, 0)));

        assert!(
            matches!(result, Err(TradeError::InsufficientMargin { user, required: 0, .. }) if user == buyer),
            "{result:?}"
        );
        assert_eq!(cash(buyer), 29_999);
        assert_eq!(cash(seller), FUNDS.cast_signed());
        assert_eq!(position(buyer, &series), 0);
        assert_eq!(position(seller, &series), 1);

        // With exactly the premium the trade goes through and leaves the buyer at zero.
        setup_test_state(vec![(buyer, 30_000), (seller, FUNDS)]);
        hold(seller, &series, 1);
        execute_trade_impl(&series, trade("t", &series, buyer, seller, 1, &price(3, 0)))
            .expect("the premium is covered");
        assert_eq!(cash(buyer), 0);
        assert_eq!(cash(seller), FUNDS.cast_signed() + 30_000);
    }
}

/// Margin the buyer has reserved elsewhere is not there to pay a premium with.
#[test]
fn a_premium_cannot_be_paid_out_of_reserved_margin() {
    let buyer = create_test_user(1);
    let seller = create_test_user(2);
    let series = option_series(PayoffType::Call);
    setup_test_state(vec![(buyer, 100_000), (seller, FUNDS)]);
    EXECUTED_TRADES.with(|m| m.borrow_mut().clear());
    ACCOUNT_STATES.with(|a| {
        a.borrow_mut()
            .get_mut(&buyer)
            .expect("the buyer's account")
            .set_reserved_margin_usd(DOMAIN, 80_000);
    });
    hold(seller, &series, 1);

    let result = execute_trade_impl(&series, trade("t", &series, buyer, seller, 1, &price(3, 0)));

    assert!(
        matches!(result, Err(TradeError::InsufficientMargin { user, required: 80_000, balance: 70_000 }) if user == buyer),
        "{result:?}"
    );
    assert_eq!(cash(buyer), 100_000);
    assert_eq!(reserved(buyer), 80_000);
}

/// Until the margin engine runs, a trade that leaves the seller more short than before is
/// refused with its own error and changes nothing; every other shape goes through.
#[test]
fn a_trade_that_grows_a_short_is_rejected_until_the_margin_engine_runs() {
    let buyer = create_test_user(1);
    let seller = create_test_user(2);
    for kind in KINDS {
        let series = option_series(kind);
        for (buyer_before, seller_before, qty) in SHAPES {
            reset(&[buyer, seller]);
            hold(buyer, &series, buyer_before);
            hold(seller, &series, seller_before);
            let seller_after = seller_before - qty;
            let grows_short = seller_after < 0 && seller_after < seller_before;

            let result = execute_trade_impl(
                &series,
                trade("t", &series, buyer, seller, qty, &price(3, 0)),
            );

            if grows_short {
                assert!(
                    matches!(&result, Err(TradeError::ShortOptionRequiresMarginEngine { series_id }) if *series_id == series.series_id),
                    "{result:?}"
                );
                assert_eq!(cash(buyer), FUNDS.cast_signed());
                assert_eq!(cash(seller), FUNDS.cast_signed());
                assert_eq!(position(buyer, &series), buyer_before);
                assert_eq!(position(seller, &series), seller_before);
                assert!(EXECUTED_TRADES.with(|m| m.borrow().is_empty()));
            } else {
                assert!(result.is_ok(), "{result:?}");
                assert_eq!(position(buyer, &series), buyer_before + qty);
                assert_eq!(position(seller, &series), seller_before - qty);
            }
        }
    }
}

#[test]
fn the_gate_reads_the_change_of_each_position() {
    let series = option_series(PayoffType::Put);
    let refused = Err(ShortOptionNeedsMarginEngine {
        series_id: series.series_id.clone(),
    });
    // Opening, adding to and flipping into a short.
    for change in [(0, -1), (-3, -4), (2, -1)] {
        assert_eq!(check_short_option(&series, &[change], false), refused);
        // With the engine running the same change passes.
        assert_eq!(check_short_option(&series, &[change], true), Ok(()));
    }
    // Reducing, closing and leaving a short, and anything on the long side.
    for change in [
        (-4, -3),
        (-4, 0),
        (-4, 2),
        (0, 5),
        (5, 0),
        (5, 2),
        (0, 0),
        (-4, -4),
    ] {
        assert_eq!(check_short_option(&series, &[change], false), Ok(()));
    }
    // One growing short among several changes is enough.
    assert_eq!(
        check_short_option(&series, &[(0, 5), (0, -5)], false),
        refused
    );
}

#[test]
fn the_gate_leaves_other_payoffs_and_social_series_alone() {
    for kind in [
        PayoffType::Binary,
        PayoffType::Categorical,
        PayoffType::Linear,
    ] {
        let series = option_series(kind);
        assert_eq!(check_short_option(&series, &[(0, -5)], false), Ok(()));
    }
    let mut social = option_series(PayoffType::Call);
    social.balance_domain = BalanceDomain::Social;
    assert_eq!(check_short_option(&social, &[(0, -5)], false), Ok(()));
}

fn freeze(series: &Series, user: User, transfer: &str) -> FreezePositionForTransferParams {
    FreezePositionForTransferParams {
        transfer_id: TransferId::from(transfer.to_owned()),
        user,
        series_id: series.series_id.clone(),
        outcome_id: None,
        valuation_price: None,
    }
}

/// A short option is not frozen for a transfer the other clearing would refuse: the position
/// stays where it is and no proof is issued. A long is frozen, and so is a short once the margin
/// engine runs.
#[test]
fn a_short_option_is_not_frozen_for_transfer_until_the_margin_engine_runs() {
    let holder = create_test_user(1);
    let clearing = Principal::anonymous();
    for kind in KINDS {
        let series = option_series(kind);
        reset(&[holder]);
        FROZEN_TRANSFERS.with(|m| m.borrow_mut().clear());
        SERIES.with(|s| {
            s.borrow_mut()
                .insert(series.series_id.clone(), series.clone());
        });

        hold(holder, &series, -3);
        let refused =
            freeze_position_for_transfer_impl(freeze(&series, holder, "short"), clearing, false);
        assert!(
            matches!(&refused, Err(TradeError::ShortOptionRequiresMarginEngine { series_id }) if *series_id == series.series_id),
            "{refused:?}"
        );
        assert_eq!(position(holder, &series), -3);
        assert!(FROZEN_TRANSFERS.with(|m| m.borrow().is_empty()));

        // With the engine running the same position is frozen, and a retry returns its proof.
        for _ in 0..2 {
            let proof =
                freeze_position_for_transfer_impl(freeze(&series, holder, "short"), clearing, true)
                    .expect("frozen")
                    .expect("a proof");
            assert_eq!(proof.qty, -3);
            assert_eq!(position(holder, &series), 0);
        }

        hold(holder, &series, 4);
        let proof =
            freeze_position_for_transfer_impl(freeze(&series, holder, "long"), clearing, false)
                .expect("a long is frozen")
                .expect("a proof");
        assert_eq!(proof.qty, 4);
        assert_eq!(position(holder, &series), 0);

        // Nothing held: nothing to freeze, and no error.
        let nothing =
            freeze_position_for_transfer_impl(freeze(&series, holder, "none"), clearing, false);
        assert!(matches!(nothing, Ok(None)), "{nothing:?}");
        SERIES.with(|s| s.borrow_mut().remove(&series.series_id));
    }
}

/// A short of another payoff is frozen as before.
#[test]
fn a_short_of_another_payoff_is_frozen_for_transfer() {
    let holder = create_test_user(1);
    let series = option_series(PayoffType::Binary);
    reset(&[holder]);
    FROZEN_TRANSFERS.with(|m| m.borrow_mut().clear());
    SERIES.with(|s| {
        s.borrow_mut()
            .insert(series.series_id.clone(), series.clone());
    });
    hold(holder, &series, -3);

    let proof = freeze_position_for_transfer_impl(
        freeze(&series, holder, "binary"),
        Principal::anonymous(),
        false,
    )
    .expect("frozen")
    .expect("a proof");

    assert_eq!(proof.qty, -3);
    assert_eq!(position(holder, &series), 0);
    SERIES.with(|s| s.borrow_mut().remove(&series.series_id));
}

/// A trade id that already executed is answered without moving the premium a second time.
#[test]
fn a_replayed_trade_moves_nothing_twice() {
    let buyer = create_test_user(1);
    let seller = create_test_user(2);
    let series = option_series(PayoffType::Call);
    reset(&[buyer, seller]);
    hold(seller, &series, 4);

    for _ in 0..2 {
        let result = execute_trade_impl(
            &series,
            trade("same", &series, buyer, seller, 4, &price(3, 0)),
        );
        assert!(matches!(result, Ok(true)));
        assert_eq!(cash(buyer), FUNDS.cast_signed() - 4 * usd(3, 0));
        assert_eq!(cash(seller), FUNDS.cast_signed() + 4 * usd(3, 0));
        assert_eq!(position(buyer, &series), 4);
        assert_eq!(position(seller, &series), 0);
    }
}

/// Rests an order for `maker` and blocks what `submit_limit_order` blocks for it.
fn rest(
    series: &Series,
    order_id: &OrderId,
    maker: User,
    side: Side,
    qty: i128,
    at: &Price,
) -> LimitOrder {
    let signed = if side == Side::Sell { -qty } else { qty };
    let blocked_margin_usd =
        get_order_reserve(series, at, signed, &None).expect("the reserve of the order");
    let order = LimitOrder {
        order_id: order_id.clone(),
        creator: maker,
        series_id: series.series_id.clone(),
        outcome_id: None,
        side,
        qty,
        price: at.clone(),
        blocked_margin_usd,
        balance_domain: DOMAIN,
        vetted_by_rules: None,
    };
    LIMIT_ORDERS.with(|m| m.borrow_mut().insert(order_id.clone(), order.clone()));
    ACCOUNT_STATES.with(|a| {
        let mut a = a.borrow_mut();
        let account = a.get_mut(&maker).expect("the maker's account");
        let held = account.get_reserved_margin_usd(DOMAIN);
        account.set_reserved_margin_usd(DOMAIN, held + blocked_margin_usd);
    });
    order
}

/// A resting buy blocks the premium; each fill releases the share it pays and pays it; nothing
/// is left blocked at the end.
#[test]
fn a_resting_buy_blocks_the_premium_and_pays_it_as_it_fills() {
    let maker = create_test_user(1);
    let taker = create_test_user(2);
    for kind in KINDS {
        let series = option_series(kind);
        let order_id = OrderId::from("buy".to_owned());
        reset(&[maker, taker]);
        hold(taker, &series, 10);
        let order = rest(&series, &order_id, maker, Side::Buy, 10, &price(3, 0));
        assert_eq!(order.blocked_margin_usd, 300_000);
        assert_eq!(reserved(maker), 300_000);

        let first = TradeId::from("fill-1".to_owned());
        submit_market_order_impl(taker, &order, &first, &series, Some(4)).expect("a partial fill");
        assert_eq!(reserved(maker), 180_000);
        assert_eq!(cash(maker), FUNDS.cast_signed() - 120_000);
        assert_eq!(cash(taker), FUNDS.cast_signed() + 120_000);
        assert_eq!(position(maker, &series), 4);
        assert_eq!(position(taker, &series), 6);
        let resting = LIMIT_ORDERS
            .with(|m| m.borrow().get(&order_id).cloned())
            .expect("rests");
        assert_eq!((resting.qty, resting.blocked_margin_usd), (6, 180_000));

        let second = TradeId::from("fill-2".to_owned());
        submit_market_order_impl(taker, &resting, &second, &series, None).expect("the rest");
        assert_eq!(reserved(maker), 0);
        assert_eq!(reserved(taker), 0);
        assert_eq!(cash(maker), FUNDS.cast_signed() - 300_000);
        assert_eq!(cash(taker), FUNDS.cast_signed() + 300_000);
        assert_eq!(position(maker, &series), 10);
        assert_eq!(position(taker, &series), 0);
        assert!(LIMIT_ORDERS.with(|m| m.borrow().is_empty()));
    }
}

/// A resting sell from a holder blocks nothing; the taker pays the premium at each fill.
#[test]
fn a_resting_sell_of_a_long_blocks_nothing_and_is_paid_as_it_fills() {
    let maker = create_test_user(1);
    let taker = create_test_user(2);
    for kind in KINDS {
        let series = option_series(kind);
        let order_id = OrderId::from("sell".to_owned());
        reset(&[maker, taker]);
        hold(maker, &series, 10);
        let order = rest(&series, &order_id, maker, Side::Sell, 10, &price(3, 0));
        assert_eq!(order.blocked_margin_usd, 0);

        let first = TradeId::from("fill-1".to_owned());
        submit_market_order_impl(taker, &order, &first, &series, Some(4)).expect("a partial fill");
        let resting = LIMIT_ORDERS
            .with(|m| m.borrow().get(&order_id).cloned())
            .expect("rests");
        let second = TradeId::from("fill-2".to_owned());
        submit_market_order_impl(taker, &resting, &second, &series, None).expect("the rest");

        assert_eq!(cash(maker), FUNDS.cast_signed() + 300_000);
        assert_eq!(cash(taker), FUNDS.cast_signed() - 300_000);
        assert_eq!(position(maker, &series), 0);
        assert_eq!(position(taker, &series), 10);
        assert_eq!(reserved(maker) + reserved(taker), 0);
        assert!(LIMIT_ORDERS.with(|m| m.borrow().is_empty()));
    }
}

/// A fill that would leave either party more short is refused and the order rests untouched:
/// a taker with nothing to sell into a buy, and a maker whose long is gone by the time its sell
/// fills.
#[test]
fn a_fill_that_grows_a_short_leaves_the_order_and_both_accounts_untouched() {
    let maker = create_test_user(1);
    let taker = create_test_user(2);
    let series = option_series(PayoffType::Put);
    let trade_id = TradeId::from("fill".to_owned());
    for (side, maker_holds) in [(Side::Buy, 0), (Side::Sell, 3)] {
        let order_id = OrderId::from("order".to_owned());
        reset(&[maker, taker]);
        hold(maker, &series, maker_holds);
        let order = rest(&series, &order_id, maker, side, 10, &price(3, 0));
        let blocked = reserved(maker);

        let result = submit_market_order_impl(taker, &order, &trade_id, &series, None);

        assert!(
            matches!(
                result,
                Err(TradeError::ShortOptionRequiresMarginEngine { .. })
            ),
            "{result:?}"
        );
        assert_eq!(reserved(maker), blocked);
        assert_eq!(cash(maker), FUNDS.cast_signed());
        assert_eq!(cash(taker), FUNDS.cast_signed());
        assert_eq!(position(maker, &series), maker_holds);
        assert_eq!(position(taker, &series), 0);
        let resting = LIMIT_ORDERS
            .with(|m| m.borrow().get(&order_id).cloned())
            .expect("rests");
        assert_eq!(resting.qty, 10);
    }
}

#[test]
fn cancelling_a_resting_buy_releases_the_premium_it_blocked() {
    let maker = create_test_user(1);
    let series = option_series(PayoffType::Call);
    let order_id = OrderId::from("buy".to_owned());
    reset(&[maker]);
    rest(&series, &order_id, maker, Side::Buy, 10, &price(3, 0));
    assert_eq!(reserved(maker), 300_000);

    let cancelled = cancel_resting_orders(|order| order.order_id == order_id);

    assert_eq!(cancelled.len(), 1);
    assert_eq!(reserved(maker), 0);
    assert_eq!(cash(maker), FUNDS.cast_signed());
}

/// Settles `series` at `fixing` with the two fee ratios and returns the fees charged.
fn settle(series: &Series, fixing: &Price, insurance_bps: u16, protocol_bps: u16) -> (u128, u128) {
    let mut plan = prepare_settlement_impl(
        series,
        &series.series_id,
        &SettlementInput::Price(fixing.clone()),
        insurance_bps,
        protocol_bps,
    )
    .expect("the settlement is prepared");
    apply_settlement_accounting_logic(&mut plan).unwrap();
    assert!(plan.accounting_applied);
    (plan.insurance_fee_usd, plan.fee_usd)
}

/// The payoff of one contract struck at $100, in USD base units.
fn payoff(series: &Series, fixing_usd: i128) -> i128 {
    let strike = usd(100, 0);
    match series.payoff_type {
        PayoffType::Call => (fixing_usd - strike).max(0),
        _ => (strike - fixing_usd).max(0),
    }
}

/// Both legs at settlement, through the settlement pipeline: in, at and out of the money, the
/// long is paid the payoff and the short pays it, with no fee.
#[test]
fn settlement_pays_the_long_out_of_the_short() {
    let long = create_test_user(1);
    let short = create_test_user(2);
    for kind in KINDS {
        let series = option_series(kind);
        for (fixing, fixing_usd) in [
            (price(40, 0), usd(40, 0)),
            (price(99, 9_999), usd(99, 9_999)),
            (price(100, 0), usd(100, 0)),
            (price(100, 1), usd(100, 1)),
            (price(250, 0), usd(250, 0)),
        ] {
            reset(&[long, short]);
            hold(long, &series, 7);
            hold(short, &series, -7);

            let fees = settle(&series, &fixing, 0, 0);

            let paid = 7 * payoff(&series, fixing_usd);
            assert_eq!(fees, (0, 0));
            assert_eq!(cash(long), FUNDS.cast_signed() + paid);
            assert_eq!(cash(short), FUNDS.cast_signed() - paid);
            assert_eq!(reserved(long) + reserved(short), 0);
            assert_eq!(position(long, &series), 0);
            assert_eq!(position(short, &series), 0);
        }
    }
}

/// Settlement fees are a share of what the long receives; the short, which receives nothing, is
/// charged none.
#[test]
fn settlement_fees_are_charged_on_the_payoff_of_the_long_only() {
    let long = create_test_user(1);
    let short = create_test_user(2);
    for (kind, fixing) in [
        (PayoffType::Call, price(150, 0)),
        (PayoffType::Put, price(50, 0)),
    ] {
        let series = option_series(kind);
        reset(&[long, short]);
        hold(long, &series, 2);
        hold(short, &series, -2);

        // 1% to the insurance fund and 2.5% to the protocol, of a payoff of $100.
        let fees = settle(&series, &fixing, 100, 250);

        assert_eq!(fees, (10_000, 25_000));
        assert_eq!(cash(long), FUNDS.cast_signed() + 1_000_000 - 35_000);
        assert_eq!(cash(short), FUNDS.cast_signed() - 1_000_000);
    }
    // Out of the money nobody receives anything, so nobody is charged.
    let series = option_series(PayoffType::Call);
    reset(&[long, short]);
    hold(long, &series, 2);
    hold(short, &series, -2);
    assert_eq!(settle(&series, &price(50, 0), 100, 250), (0, 0));
    assert_eq!(cash(long), FUNDS.cast_signed());
    assert_eq!(cash(short), FUNDS.cast_signed());
}

/// A deterministic sequence of pseudo-random numbers (a linear congruential generator).
struct Sequence(u64);

impl Sequence {
    fn next(&mut self, bound: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % bound
    }
}

/// Conservation, over many trades among several accounts and then settlement at a range of
/// fixings: every trade leaves the total cash and the total position unchanged and reserves
/// nothing, and settlement takes out of the accounts exactly the fees it charges.
#[test]
fn trades_and_settlement_conserve_cash() {
    let users: Vec<User> = (1..=4).map(create_test_user).collect();
    let total = FUNDS.cast_signed() * 4;
    let total_cash = |users: &[User]| users.iter().map(|user| cash(*user)).sum::<i128>();

    for kind in KINDS {
        let series = option_series(kind);
        for seed in 0..25_u64 {
            reset(&users);
            let mut random = Sequence(seed * 7 + 1);
            for n in 0..40 {
                let buyer = users[usize::try_from(random.next(4)).expect("an index")];
                let mut seller = users[usize::try_from(random.next(4)).expect("an index")];
                if seller == buyer {
                    seller = *users
                        .iter()
                        .find(|user| **user != buyer)
                        .expect("another user");
                }
                let qty = i128::from(random.next(5)) + 1;
                // From $0.00000001 to $20, with digits below `USD_DECIMALS`.
                let at = Price::new(u128::from(random.next(20_0000_0000)) + 1, 8);
                apply_trade_ungated(
                    &series,
                    trade(&format!("{seed}-{n}"), &series, buyer, seller, qty, &at),
                )
                .expect("the trade applies");

                assert_eq!(
                    total_cash(&users),
                    total,
                    "a trade moves cash, it creates none"
                );
                assert_eq!(
                    users
                        .iter()
                        .map(|user| position(*user, &series))
                        .sum::<i128>(),
                    0
                );
                assert!(users.iter().all(|user| reserved(*user) == 0));
            }

            let accounts = ACCOUNT_STATES.with(|a| a.borrow().clone());
            let positions = POSITIONS.with(|p| p.borrow().clone());
            let held: BTreeMap<User, i128> = users
                .iter()
                .map(|user| (*user, position(*user, &series)))
                .collect();
            let before: BTreeMap<User, i128> =
                users.iter().map(|user| (*user, cash(*user))).collect();

            for (fixing, fixing_usd) in [
                (price(0, 1), usd(0, 1)),
                (price(60, 0), usd(60, 0)),
                (price(99, 9_999), usd(99, 9_999)),
                (price(100, 0), usd(100, 0)),
                (price(100, 1), usd(100, 1)),
                (price(180, 0), usd(180, 0)),
            ] {
                for (insurance_bps, protocol_bps) in [(0, 0), (100, 250)] {
                    ACCOUNT_STATES.with(|a| a.borrow_mut().clone_from(&accounts));
                    POSITIONS.with(|p| p.borrow_mut().clone_from(&positions));
                    SETTLEMENT_PLANS.with(|m| m.borrow_mut().clear());

                    let (insurance_fee, protocol_fee) =
                        settle(&series, &fixing, insurance_bps, protocol_bps);

                    let fees = (insurance_fee + protocol_fee).cast_signed();
                    assert_eq!(total_cash(&users), total - fees, "only the fees leave");
                    let unit = payoff(&series, fixing_usd);
                    for user in &users {
                        let moved = cash(*user) - before[user];
                        let value = held[user] * unit;
                        if held[user] <= 0 {
                            assert_eq!(moved, value, "a short pays the payoff, no fee");
                        } else {
                            assert!(moved <= value && moved >= value - fees);
                        }
                        assert_eq!(reserved(*user), 0);
                        assert_eq!(position(*user, &series), 0);
                    }
                }
            }
        }
    }
}
