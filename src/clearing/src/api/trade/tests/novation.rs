use candid::Principal;
use shared::types::{
    BalanceDomain, Description, PayoffType, PayoutUnit, Price, Resolution, Series, SeriesId,
    SettlementInput,
};

use crate::{
    api::{
        settlement::{api::prepare_settlement_impl, errors::SettlementError},
        trade::{
            errors::TradeError,
            tests::utils::{
                create_test_user, execute_trade_checked, settle_series_checked, setup_test_state,
                verify_cash_balance, verify_position_qty, verify_reserved_margin,
            },
        },
    },
    memory::{
        ACCOUNT_STATES, EVENTS, EXECUTED_TRADES, INCOMING_TRANSFERS, LIMIT_ORDERS,
        OUTGOING_TRANSFERS, POSITIONS, SETTLEMENT_PLANS, TRANSFER_LOCKS,
    },
    trade::{
        novation::{
            abort_transfer, accept_transfer, cancel_transfer, commit_transfer,
            has_position_in_transfer, kept_answer, known_transfer, pending_transfers,
            position_lock, prepare_transfer, rebuild_transfer_locks, series_lock, validate_legs,
            TransferRequest,
        },
        service::execute_trade_impl,
        types::ExecuteTradeParams,
    },
    types::{
        errors::AmountOverflow,
        event::EventType,
        margin::Position,
        novation::{
            OutgoingTransferStatus, PositionInTransfer, PositionTransferError,
            PositionTransferOffer, TransferAnswer, TransferLeg, TransferRejection,
            MAX_TRANSFER_LEGS, TRANSFER_ACCEPT_WINDOW_NS,
        },
        plans::{SettlementPlan, SettlementPlanParams},
        trade::{LimitOrder, OrderId, Side, TradeId, TransferId},
        user::User,
    },
};

const DOMAIN: BalanceDomain = BalanceDomain::Settlement;
/// What every account starts with: $100.00.
const FUNDS: u128 = 1_000_000;
/// One contract pays $1.00 at most.
const UNIT: u128 = 10_000;
const NOW: u64 = 1_000;

fn series(payoff_type: PayoffType) -> Series {
    Series {
        resolution: Resolution::new("Resolved per oracle at expiry"),
        series_id: SeriesId::from(format!("novation-{payoff_type:?}")),
        underlying: "BTC".to_owned(),
        expiry_ns: 2_000_000_000,
        start_ns: None,
        payoff_type,
        strike: Some(Price::new(50_000, 0)),
        settlement_cap: None,
        price_precision: 8,
        payout_unit: PayoutUnit::usd(),
        outcomes: None,
        oracle_source: "oracle".to_owned(),
        creator: Principal::anonymous(),
        created_at_ns: 0,
        title: "Novation".to_owned(),
        description: Description::plain("A series"),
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

/// A price in cents of a dollar.
fn cents(cents: u128) -> Price {
    Price::new(cents * 1_000_000, 8)
}

fn reset(users: &[User]) {
    setup_test_state(users.iter().map(|user| (*user, FUNDS)).collect());
    for clear in [
        || OUTGOING_TRANSFERS.with(|m| m.borrow_mut().clear()),
        || INCOMING_TRANSFERS.with(|m| m.borrow_mut().clear()),
        || TRANSFER_LOCKS.with(|m| m.borrow_mut().clear()),
        || EXECUTED_TRADES.with(|m| m.borrow_mut().clear()),
        || SETTLEMENT_PLANS.with(|m| m.borrow_mut().clear()),
        || EVENTS.with(|m| m.borrow_mut().clear()),
        || LIMIT_ORDERS.with(|m| m.borrow_mut().clear()),
    ] {
        clear();
    }
}

fn trade_params(
    id: &str,
    series: &Series,
    buyer: User,
    seller: User,
    qty: i128,
    price: Price,
) -> ExecuteTradeParams {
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
    }
}

fn trade(id: &str, series: &Series, buyer: User, seller: User, qty: i128, price: Price) {
    execute_trade_checked(series, trade_params(id, series, buyer, seller, qty, price));
}

fn id(text: &str) -> TransferId {
    TransferId::from(text.to_owned())
}

fn legs(legs: &[(User, i128)]) -> Vec<TransferLeg> {
    legs.iter()
        .map(|&(user, qty)| TransferLeg { user, qty })
        .collect()
}

fn destination() -> Principal {
    Principal::from_slice(&[200])
}

fn source() -> Principal {
    Principal::from_slice(&[100])
}

fn request(
    transfer: &str,
    series: &Series,
    price: Price,
    moved: &[(User, i128)],
) -> TransferRequest {
    TransferRequest {
        transfer_id: id(transfer),
        destination: destination(),
        series_id: series.series_id.clone(),
        outcome_id: None,
        valuation_price: price,
        legs: legs(moved),
    }
}

fn prepare(
    transfer: &str,
    series: &Series,
    price: Price,
    moved: &[(User, i128)],
) -> Result<(), PositionTransferError> {
    prepare_transfer(request(transfer, series, price, moved), series, NOW, false)
}

fn refusal(result: Result<(), PositionTransferError>) -> TransferRejection {
    match result {
        Err(PositionTransferError::Refused(reason)) => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn offer(
    transfer: &str,
    series: &Series,
    price: Price,
    moved: &[(User, i128)],
) -> PositionTransferOffer {
    PositionTransferOffer {
        transfer_id: id(transfer),
        series_id: series.series_id.clone(),
        outcome_id: None,
        valuation_price: price,
        legs: legs(moved),
        expires_at_ns: NOW + TRANSFER_ACCEPT_WINDOW_NS,
    }
}

fn accept(offer: &PositionTransferOffer, series: &Series) -> TransferAnswer {
    accept_transfer(source(), offer, Ok(series.clone()), NOW, false)
}

fn status(transfer: &str) -> OutgoingTransferStatus {
    OUTGOING_TRANSFERS.with(|m| m.borrow().get(&id(transfer)).expect("kept").status.clone())
}

fn total_cash(users: &[User]) -> i128 {
    ACCOUNT_STATES.with(|accounts| {
        let accounts = accounts.borrow();
        users
            .iter()
            .map(|user| {
                accounts
                    .get(user)
                    .map_or(0, |a| a.get_cash_balance_usd(DOMAIN))
            })
            .sum()
    })
}

/// The whole state a transfer can touch, to prove a step changed nothing.
fn snapshot() -> String {
    let positions = POSITIONS.with(|p| format!("{:?}", p.borrow()));
    let accounts = ACCOUNT_STATES.with(|a| format!("{:?}", a.borrow()));
    let events = EVENTS.with(|e| e.borrow().len());
    format!("{positions} {accounts} {events}")
}

#[test]
fn the_shape_of_the_legs_is_checked() {
    let (a, b, c) = (
        create_test_user(1),
        create_test_user(2),
        create_test_user(3),
    );

    assert_eq!(validate_legs(&[]), Err(TransferRejection::NoLegs));
    assert_eq!(
        validate_legs(&legs(&[(a, 5), (b, 0)])),
        Err(TransferRejection::ZeroQuantity { user: b })
    );
    assert_eq!(
        validate_legs(&legs(&[(a, 5), (b, -3), (a, -2)])),
        Err(TransferRejection::DuplicateAccount { user: a })
    );
    assert_eq!(
        validate_legs(&legs(&[(a, 5), (b, -3)])),
        Err(TransferRejection::NotFlat { net_qty: 2 })
    );
    assert_eq!(
        validate_legs(&legs(&[(a, 5)])),
        Err(TransferRejection::NotFlat { net_qty: 5 })
    );
    let many: Vec<(User, i128)> = (0..=MAX_TRANSFER_LEGS)
        .map(|i| (User(Principal::from_slice(&i.to_be_bytes())), 1))
        .collect();
    assert_eq!(
        validate_legs(&legs(&many)),
        Err(TransferRejection::TooManyLegs { max: 100 })
    );
    assert_eq!(validate_legs(&legs(&[(a, 5), (b, -3), (c, -2)])), Ok(()));
}

#[test]
fn preparing_holds_the_legs_and_changes_nothing_else() {
    let (long, short, other) = (
        create_test_user(1),
        create_test_user(2),
        create_test_user(3),
    );
    let series = series(PayoffType::Binary);
    reset(&[long, short, other]);
    trade("open", &series, long, short, 10, cents(30));
    let before = snapshot();

    prepare("t", &series, cents(50), &[(long, 10), (short, -10)]).expect("prepared");

    assert_eq!(snapshot(), before);
    assert_eq!(status("t"), OutgoingTransferStatus::Prepared);
    assert_eq!(pending_transfers(), vec![id("t")]);
    assert_eq!(position_lock(long, &series.series_id, None), Some(id("t")));
    assert_eq!(series_lock(&series.series_id), Some(id("t")));
    assert!(has_position_in_transfer(short));
    assert!(!has_position_in_transfer(other));

    // The held positions cannot trade, and the series cannot settle, until the answer is known.
    let held = execute_trade_impl(
        &series,
        trade_params("more", &series, other, long, 1, cents(40)),
    );
    assert!(
        matches!(&held, Err(TradeError::PositionInTransfer(p)) if p.user == long && p.transfer_id == id("t")),
        "{held:?}"
    );
    let settled = prepare_settlement_impl(
        &series,
        &series.series_id,
        &SettlementInput::Price(cents(100)),
        0,
        0,
    );
    assert!(
        matches!(&settled, Err(SettlementError::PositionTransferPending(t)) if *t == id("t")),
        "{settled:?}"
    );
    assert_eq!(snapshot(), before);
}

#[test]
fn a_transfer_its_positions_do_not_cover_is_refused_and_holds_nothing() {
    let (long, short, flat) = (
        create_test_user(1),
        create_test_user(2),
        create_test_user(3),
    );
    let series = series(PayoffType::Binary);
    reset(&[long, short, flat]);
    trade("open", &series, long, short, 10, cents(30));
    let before = snapshot();

    for (moved, expected) in [
        // More than the position.
        (
            vec![(long, 11), (short, -11)],
            TransferRejection::LegExceedsPosition {
                user: long,
                held: 10,
            },
        ),
        // The other sign.
        (
            vec![(short, 5), (long, -5)],
            TransferRejection::LegExceedsPosition {
                user: short,
                held: -10,
            },
        ),
        // No position.
        (
            vec![(long, 5), (flat, -5)],
            TransferRejection::LegExceedsPosition {
                user: flat,
                held: 0,
            },
        ),
        (
            vec![(long, 5), (short, -4)],
            TransferRejection::NotFlat { net_qty: 1 },
        ),
    ] {
        assert_eq!(refusal(prepare("t", &series, cents(50), &moved)), expected);
    }
    assert_eq!(
        refusal(prepare(
            "t",
            &series,
            cents(101),
            &[(long, 10), (short, -10)]
        )),
        TransferRejection::ValuationPriceOutOfBounds
    );

    assert_eq!(snapshot(), before);
    assert!(pending_transfers().is_empty());
    assert_eq!(series_lock(&series.series_id), None);
}

#[test]
fn a_position_is_held_by_one_transfer_at_a_time() {
    let (long, short, third) = (
        create_test_user(1),
        create_test_user(2),
        create_test_user(3),
    );
    let series = series(PayoffType::Binary);
    reset(&[long, short, third]);
    trade("open", &series, long, short, 10, cents(30));
    trade("open-2", &series, third, short, 5, cents(30));
    prepare("first", &series, cents(50), &[(long, 4), (short, -4)]).expect("prepared");

    assert_eq!(
        refusal(prepare(
            "second",
            &series,
            cents(50),
            &[(third, 5), (short, -5)]
        )),
        TransferRejection::PositionInTransfer(PositionInTransfer {
            user: short,
            transfer_id: id("first"),
        })
    );
    // The same holds on the clearing an offer arrives at.
    let arriving = offer("in", &series, cents(50), &[(third, 2), (long, -2)]);
    assert_eq!(
        accept(&arriving, &series),
        TransferAnswer::Rejected(TransferRejection::PositionInTransfer(PositionInTransfer {
            user: long,
            transfer_id: id("first"),
        }))
    );
}

#[test]
fn the_id_of_a_transfer_names_one_request() {
    let (long, short) = (create_test_user(1), create_test_user(2));
    let series = series(PayoffType::Binary);
    reset(&[long, short]);
    trade("open", &series, long, short, 10, cents(30));
    let moved = [(long, 10), (short, -10)];

    assert!(matches!(
        known_transfer(&request("t", &series, cents(50), &moved)),
        Ok(false)
    ));
    prepare("t", &series, cents(50), &moved).expect("prepared");

    assert!(matches!(
        known_transfer(&request("t", &series, cents(50), &moved)),
        Ok(true)
    ));
    for different in [
        request("t", &series, cents(51), &moved),
        request("t", &series, cents(50), &[(long, 9), (short, -9)]),
        TransferRequest {
            destination: source(),
            ..request("t", &series, cents(50), &moved)
        },
    ] {
        let reused = known_transfer(&different);
        assert!(
            matches!(&reused, Err(PositionTransferError::TransferIdReused(t)) if *t == id("t")),
            "{reused:?}"
        );
    }
}

/// Committing is a trade at the valuation price that closes the legs: the profit or loss up to
/// that price is realised, and the margin is released.
#[test]
fn committing_realises_the_legs_at_the_valuation_price_and_releases_their_margin() {
    let (long, short) = (create_test_user(1), create_test_user(2));
    let series = series(PayoffType::Binary);
    reset(&[long, short]);
    trade("open", &series, long, short, 10, cents(30));
    verify_reserved_margin(long, 3 * UNIT);
    verify_reserved_margin(short, 7 * UNIT);
    prepare("t", &series, cents(50), &[(long, 10), (short, -10)]).expect("prepared");

    commit_transfer(&id("t"), NOW + 1).expect("committed");

    assert_eq!(status("t"), OutgoingTransferStatus::Committed);
    // Bought at 0.30 and valued at 0.50: the long gains 10 x 0.20, the short loses it.
    verify_cash_balance(long, FUNDS + 2 * UNIT);
    verify_cash_balance(short, FUNDS - 2 * UNIT);
    for user in [long, short] {
        verify_reserved_margin(user, 0);
        verify_position_qty(user, &series.series_id, None, 0);
        assert_eq!(position_lock(user, &series.series_id, None), None);
    }
    assert!(POSITIONS.with(|p| p.borrow().is_empty()));
    let moved: Vec<(User, i128)> = EVENTS.with(|e| {
        e.borrow()
            .iter()
            .filter(|event| matches!(event.event_type, EventType::TransferredOut))
            .map(|event| (event.user, event.qty))
            .collect()
    });
    assert_eq!(moved, vec![(long, -10), (short, 10)]);

    // Committing again, or aborting afterwards, changes nothing.
    let after = snapshot();
    commit_transfer(&id("t"), NOW + 2).expect("committed");
    abort_transfer(&id("t"), TransferRejection::Cancelled, NOW + 3);
    assert_eq!(snapshot(), after);
    assert_eq!(status("t"), OutgoingTransferStatus::Committed);
}

#[test]
fn a_leg_may_move_part_of_a_position() {
    let (long, short) = (create_test_user(1), create_test_user(2));
    let series = series(PayoffType::Binary);
    reset(&[long, short]);
    trade("open", &series, long, short, 10, cents(30));
    prepare("t", &series, cents(50), &[(long, 4), (short, -4)]).expect("prepared");

    commit_transfer(&id("t"), NOW).expect("committed");

    // The whole position is valued at 0.50, as a trade at that price would do; what stays
    // reserves its margin at that price.
    verify_position_qty(long, &series.series_id, None, 6);
    verify_position_qty(short, &series.series_id, None, -6);
    verify_cash_balance(long, FUNDS + 2 * UNIT);
    verify_cash_balance(short, FUNDS - 2 * UNIT);
    verify_reserved_margin(long, 3 * UNIT);
    verify_reserved_margin(short, 3 * UNIT);

    // The book that stays still settles to zero.
    settle_series_checked(&series, &SettlementInput::Price(cents(100)));
    assert_eq!(total_cash(&[long, short]), 2 * FUNDS.cast_signed());
}

#[test]
fn aborting_frees_the_legs_as_they_were() {
    let (long, short, other) = (
        create_test_user(1),
        create_test_user(2),
        create_test_user(3),
    );
    let series = series(PayoffType::Binary);
    reset(&[long, short, other]);
    trade("open", &series, long, short, 10, cents(30));
    let before = snapshot();
    prepare("t", &series, cents(50), &[(long, 10), (short, -10)]).expect("prepared");
    let reason = TransferRejection::InsufficientMargin {
        user: short,
        balance: 1,
        required: 2,
    };

    abort_transfer(&id("t"), reason.clone(), NOW + 1);

    assert_eq!(status("t"), OutgoingTransferStatus::Aborted(reason.clone()));
    assert_eq!(snapshot(), before);
    assert!(pending_transfers().is_empty());
    assert_eq!(series_lock(&series.series_id), None);

    // Aborting again, or committing afterwards, changes nothing.
    abort_transfer(&id("t"), TransferRejection::Cancelled, NOW + 2);
    commit_transfer(&id("t"), NOW + 3).expect("committed");
    assert_eq!(status("t"), OutgoingTransferStatus::Aborted(reason));
    assert_eq!(snapshot(), before);

    // The positions trade again.
    trade("after", &series, other, long, 1, cents(40));
}

#[test]
fn accepting_puts_the_legs_in_the_book_with_their_margin() {
    let (long, short) = (create_test_user(1), create_test_user(2));
    let series = series(PayoffType::Binary);
    reset(&[long, short]);
    let arriving = offer("t", &series, cents(50), &[(long, 10), (short, -10)]);

    assert_eq!(accept(&arriving, &series), TransferAnswer::Accepted);

    verify_position_qty(long, &series.series_id, None, 10);
    verify_position_qty(short, &series.series_id, None, -10);
    verify_reserved_margin(long, 5 * UNIT);
    verify_reserved_margin(short, 5 * UNIT);
    verify_cash_balance(long, FUNDS);
    verify_cash_balance(short, FUNDS);
    let arrived = EVENTS.with(|e| {
        e.borrow()
            .iter()
            .filter(|event| matches!(event.event_type, EventType::TransferredIn))
            .count()
    });
    assert_eq!(arrived, 2);

    // The same offer again gets the same answer and adds nothing.
    let after = snapshot();
    assert_eq!(accept(&arriving, &series), TransferAnswer::Accepted);
    assert_eq!(snapshot(), after);
    // Withdrawing it afterwards does not undo it: the answer stays.
    assert_eq!(
        cancel_transfer(source(), &id("t"), NOW + 1),
        TransferAnswer::Accepted
    );
    assert_eq!(snapshot(), after);
}

/// A leg that joins a position already held is the side of a trade at the valuation price: the
/// position held is valued at that price first.
#[test]
fn an_arriving_leg_nets_with_the_position_held() {
    let (long, short, other) = (
        create_test_user(1),
        create_test_user(2),
        create_test_user(3),
    );
    let series = series(PayoffType::Binary);
    reset(&[long, short, other]);
    // On this clearing `long` is short 4 at 0.30 against `other`.
    trade("held", &series, other, long, 4, cents(30));

    let arriving = offer("t", &series, cents(50), &[(long, 10), (short, -10)]);
    assert_eq!(accept(&arriving, &series), TransferAnswer::Accepted);

    verify_position_qty(long, &series.series_id, None, 6);
    // Short 4 at 0.30, valued at 0.50, loses 4 x 0.20; long 6 at 0.50 reserves 3.00.
    verify_cash_balance(long, FUNDS - 8_000);
    verify_reserved_margin(long, 3 * UNIT);

    settle_series_checked(&series, &SettlementInput::Price(cents(0)));
    assert_eq!(total_cash(&[long, short, other]), 3 * FUNDS.cast_signed());
}

#[test]
fn an_offer_is_refused_whole_when_one_account_cannot_cover_its_margin() {
    let (long, short) = (create_test_user(1), create_test_user(2));
    let series = series(PayoffType::Binary);
    setup_test_state(vec![(long, FUNDS), (short, 4 * UNIT)]);
    let before = snapshot();
    let arriving = offer("t", &series, cents(50), &[(long, 10), (short, -10)]);
    let refused = TransferAnswer::Rejected(TransferRejection::InsufficientMargin {
        user: short,
        balance: 4 * UNIT,
        required: 5 * UNIT,
    });

    assert_eq!(accept(&arriving, &series), refused);
    assert_eq!(snapshot(), before);

    // The answer is kept: the same offer is not taken later, even with the money there.
    setup_test_state(vec![(long, FUNDS), (short, FUNDS)]);
    assert_eq!(accept(&arriving, &series), refused);
    assert!(POSITIONS.with(|p| p.borrow().is_empty()));
}

#[test]
fn an_offer_withdrawn_first_is_refused_when_it_arrives() {
    let (long, short) = (create_test_user(1), create_test_user(2));
    let series = series(PayoffType::Binary);
    reset(&[long, short]);
    let before = snapshot();
    let cancelled = TransferAnswer::Rejected(TransferRejection::Cancelled);

    assert_eq!(cancel_transfer(source(), &id("t"), NOW), cancelled);
    assert_eq!(cancel_transfer(source(), &id("t"), NOW + 1), cancelled);
    let late = offer("t", &series, cents(50), &[(long, 10), (short, -10)]);
    assert_eq!(accept(&late, &series), cancelled);
    assert_eq!(snapshot(), before);

    // Answers are kept per source: the same id offered by another clearing is another transfer.
    assert_eq!(
        accept_transfer(destination(), &late, Ok(series), NOW, false),
        TransferAnswer::Accepted
    );
}

#[test]
fn an_offer_past_its_deadline_or_on_a_closed_series_is_refused() {
    let (long, short) = (create_test_user(1), create_test_user(2));
    let series = series(PayoffType::Binary);
    reset(&[long, short]);
    let before = snapshot();

    let late = offer("late", &series, cents(50), &[(long, 10), (short, -10)]);
    assert_eq!(
        accept_transfer(
            source(),
            &late,
            Ok(series.clone()),
            late.expires_at_ns,
            false
        ),
        TransferAnswer::Rejected(TransferRejection::Expired {
            expires_at_ns: late.expires_at_ns,
        })
    );

    let closed = offer("closed", &series, cents(50), &[(long, 10), (short, -10)]);
    let expired = TransferRejection::SeriesExpired { expiry_ns: 7 };
    assert_eq!(
        accept_transfer(source(), &closed, Err(expired.clone()), NOW, false),
        TransferAnswer::Rejected(expired)
    );

    let unpriced = offer("unpriced", &series, cents(101), &[(long, 10), (short, -10)]);
    assert_eq!(
        accept(&unpriced, &series),
        TransferAnswer::Rejected(TransferRejection::ValuationPriceOutOfBounds)
    );
    let lopsided = offer("lopsided", &series, cents(50), &[(long, 10), (short, -9)]);
    assert_eq!(
        accept(&lopsided, &series),
        TransferAnswer::Rejected(TransferRejection::NotFlat { net_qty: 1 })
    );
    assert_eq!(snapshot(), before);
}

/// A short option needs the margin engine on the clearing it joins, so it is refused where the
/// transfer starts and where it arrives until the engine runs.
#[test]
fn a_short_option_leg_waits_for_the_margin_engine_at_both_ends() {
    let (long, short) = (create_test_user(1), create_test_user(2));
    for payoff_type in [PayoffType::Call, PayoffType::Put] {
        let series = series(payoff_type);
        reset(&[long, short]);
        for (user, net_qty) in [(long, 3), (short, -3)] {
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
        let moved = [(long, 3), (short, -3)];

        assert_eq!(
            refusal(prepare("t", &series, cents(50), &moved)),
            TransferRejection::ShortOptionRequiresMarginEngine
        );
        assert!(pending_transfers().is_empty());
        prepare_transfer(request("t", &series, cents(50), &moved), &series, NOW, true)
            .expect("prepared with the engine running");

        // The clearing the legs join holds none of them.
        reset(&[long, short]);
        let arriving = offer("in", &series, cents(50), &moved);
        assert_eq!(
            accept(&arriving, &series),
            TransferAnswer::Rejected(TransferRejection::ShortOptionRequiresMarginEngine)
        );
        let with_engine = offer("in-2", &series, cents(50), &moved);
        assert_eq!(
            accept_transfer(source(), &with_engine, Ok(series.clone()), NOW, true),
            TransferAnswer::Accepted
        );
        verify_position_qty(short, &series.series_id, None, -3);
        verify_reserved_margin(short, 0);
    }
}

#[test]
fn the_held_positions_are_rebuilt_from_the_transfers_still_prepared() {
    let (long, short, third) = (
        create_test_user(1),
        create_test_user(2),
        create_test_user(3),
    );
    let series = series(PayoffType::Binary);
    reset(&[long, short, third]);
    trade("open", &series, long, short, 10, cents(30));
    trade("open-2", &series, third, short, 5, cents(30));
    prepare("done", &series, cents(50), &[(long, 10), (short, -10)]).expect("prepared");
    commit_transfer(&id("done"), NOW).expect("committed");
    prepare("waiting", &series, cents(50), &[(third, 5), (short, -5)]).expect("prepared");
    let held = TRANSFER_LOCKS.with(|locks| locks.borrow().clone());
    assert_eq!(held.len(), 2);

    TRANSFER_LOCKS.with(|locks| locks.borrow_mut().clear());
    rebuild_transfer_locks();

    assert_eq!(TRANSFER_LOCKS.with(|locks| locks.borrow().clone()), held);
}

/// Whatever the valuation price and however the series resolves, each clearing pays out exactly
/// what it took in, and every account ends with what it would have had if nothing had moved.
#[test]
fn both_books_settle_to_zero_at_any_valuation_price() {
    // Not user 4: its principal is the anonymous one, which off-chain stands for the clearing
    // canister and so for the default fund's account.
    let users: Vec<User> = [1, 2, 3, 5].map(create_test_user).to_vec();
    let [a, b, c, d] = [users[0], users[1], users[2], users[3]];
    let series = series(PayoffType::Binary);
    let initial = 4 * FUNDS.cast_signed();

    for valuation in [0, 1, 30, 50, 80, 99, 100] {
        for resolved in [0, 100] {
            // Without a transfer.
            reset(&users);
            trade("ab", &series, a, b, 10, cents(30));
            trade("cd", &series, c, d, 10, cents(80));
            settle_series_checked(&series, &SettlementInput::Price(cents(resolved)));
            let expected: Vec<i128> = users.iter().map(|user| total_cash(&[*user])).collect();

            // The clearing the legs leave: `a` is long from 0.30, `d` short from 0.80.
            reset(&users);
            trade("ab", &series, a, b, 10, cents(30));
            trade("cd", &series, c, d, 10, cents(80));
            let moved = [(a, 10), (d, -10)];
            prepare("t", &series, cents(valuation), &moved).expect("prepared");
            commit_transfer(&id("t"), NOW).expect("committed");
            settle_series_checked(&series, &SettlementInput::Price(cents(resolved)));
            assert_eq!(
                total_cash(&users),
                initial,
                "source at {valuation}/{resolved}"
            );
            let at_source: Vec<i128> = users.iter().map(|user| total_cash(&[*user])).collect();

            // The clearing they join.
            reset(&users);
            assert_eq!(
                accept(&offer("t", &series, cents(valuation), &moved), &series),
                TransferAnswer::Accepted
            );
            settle_series_checked(&series, &SettlementInput::Price(cents(resolved)));
            assert_eq!(
                total_cash(&users),
                initial,
                "destination at {valuation}/{resolved}"
            );

            for (index, user) in users.iter().enumerate() {
                let gained = at_source[index] + total_cash(&[*user]) - 2 * FUNDS.cast_signed();
                assert_eq!(
                    gained,
                    expected[index] - FUNDS.cast_signed(),
                    "account {index} at {valuation}/{resolved}"
                );
            }
        }
    }
}

/// The series handed to either end was read before the calls that precede it. A settlement that
/// began meanwhile is seen in the message that prepares or accepts, and the transfer is refused.
#[test]
fn a_series_whose_settlement_began_meanwhile_is_refused_at_both_ends() {
    let (long, short) = (create_test_user(1), create_test_user(2));
    let series = series(PayoffType::Binary);
    reset(&[long, short]);
    trade("open", &series, long, short, 10, cents(30));
    let moved = [(long, 10), (short, -10)];
    let _plan = SettlementPlan::get_or_create(SettlementPlanParams {
        series_id: series.series_id.clone(),
        settlement: SettlementInput::Price(cents(100)),
        oracle_source: "oracle".to_owned(),
        fee: 0,
        insurance_fee: 0,
        positions: vec![],
        balance_domain: DOMAIN,
    });
    let before = snapshot();

    assert_eq!(
        refusal(prepare("t", &series, cents(50), &moved)),
        TransferRejection::SeriesAlreadySettled
    );
    assert!(pending_transfers().is_empty());
    assert_eq!(
        accept(&offer("in", &series, cents(50), &moved), &series),
        TransferAnswer::Rejected(TransferRejection::SeriesAlreadySettled)
    );
    assert_eq!(snapshot(), before);

    // Without the settlement the same transfer is prepared.
    SETTLEMENT_PLANS.with(|m| m.borrow_mut().clear());
    prepare("t", &series, cents(50), &moved).expect("prepared");
}

/// A leg does not leave while its account has an order resting on the series: the order could
/// not fill while the position is held, and would open a new position once the leg has left.
#[test]
fn a_leg_whose_account_has_a_resting_order_on_the_series_is_not_prepared() {
    let (long, short) = (create_test_user(1), create_test_user(2));
    let series = series(PayoffType::Binary);
    reset(&[long, short]);
    trade("open", &series, long, short, 10, cents(30));
    let moved = [(long, 10), (short, -10)];
    let order_id = OrderId::from("resting".to_owned());
    LIMIT_ORDERS.with(|m| {
        m.borrow_mut().insert(
            order_id.clone(),
            LimitOrder {
                order_id: order_id.clone(),
                creator: long,
                series_id: series.series_id.clone(),
                outcome_id: None,
                side: Side::Sell,
                qty: 10,
                price: cents(60),
                blocked_margin_usd: 0,
                balance_domain: DOMAIN,
                vetted_by_rules: None,
            },
        );
    });
    let before = snapshot();

    assert_eq!(
        refusal(prepare("t", &series, cents(50), &moved)),
        TransferRejection::RestingOrdersExist { user: long }
    );
    assert!(pending_transfers().is_empty());
    assert_eq!(series_lock(&series.series_id), None);
    assert_eq!(snapshot(), before);

    // An order on another series does not hold the leg back, and once the order on this one is
    // cancelled the transfer is prepared.
    LIMIT_ORDERS.with(|m| {
        let mut orders = m.borrow_mut();
        if let Some(order) = orders.get_mut(&order_id) {
            order.series_id = SeriesId::from("another".to_owned());
        }
    });
    prepare("t", &series, cents(50), &moved).expect("prepared");
}

/// The answer a clearing gave can be read back for the source it was given to, and only for it.
#[test]
fn the_answer_given_is_kept_for_its_source() {
    let (long, short) = (create_test_user(1), create_test_user(2));
    let series = series(PayoffType::Binary);
    reset(&[long, short]);
    assert_eq!(kept_answer(source(), &id("t")), None);

    let arriving = offer("t", &series, cents(50), &[(long, 10), (short, -10)]);
    assert_eq!(accept(&arriving, &series), TransferAnswer::Accepted);

    assert_eq!(
        kept_answer(source(), &id("t")),
        Some(TransferAnswer::Accepted)
    );
    assert_eq!(kept_answer(destination(), &id("t")), None);
    assert_eq!(kept_answer(source(), &id("other")), None);
}

fn set_cash(user: User, cash_usd: i128) {
    ACCOUNT_STATES.with(|accounts| {
        if let Some(account) = accounts.borrow_mut().get_mut(&user) {
            account.set_cash_balance_usd(DOMAIN, cash_usd);
        }
    });
}

/// The size of a leg is a quantity from a caller: it is bounded as the quantity of an order is.
#[test]
fn a_leg_larger_than_one_request_may_carry_is_refused() {
    let (long, short) = (create_test_user(1), create_test_user(2));
    let max = 10_i128.pow(18);

    assert_eq!(validate_legs(&legs(&[(long, max), (short, -max)])), Ok(()));
    assert_eq!(
        validate_legs(&legs(&[(long, max + 1), (short, -max - 1)])),
        Err(TransferRejection::QuantityExceedsMaximum { user: long, max })
    );
    assert_eq!(
        validate_legs(&legs(&[(long, 5), (short, i128::MIN)])),
        Err(TransferRejection::QuantityExceedsMaximum { user: short, max })
    );
}

/// A transfer whose commit would write a balance that does not fit is not prepared, and one
/// whose acceptance would is refused whole: no figure stands in for one that does not fit.
#[test]
fn a_balance_that_would_not_fit_refuses_the_transfer_at_both_ends() {
    let (long, short) = (create_test_user(1), create_test_user(2));
    let series = series(PayoffType::Binary);
    reset(&[long, short]);
    trade("open", &series, long, short, 10, cents(30));
    // Valued at 0.50 the long realises a profit and the short a loss.
    let moved = [(long, 10), (short, -10)];

    set_cash(short, i128::MIN);
    let before = snapshot();
    assert_eq!(
        refusal(prepare("t", &series, cents(50), &moved)),
        TransferRejection::MathOverflow
    );
    assert!(pending_transfers().is_empty());
    assert_eq!(snapshot(), before);

    // On the clearing the legs join, `short` holds a long that loses when valued at 0.30.
    reset(&[long, short]);
    trade("held", &series, short, long, 2, cents(50));
    set_cash(short, i128::MIN);
    let before = snapshot();
    assert_eq!(
        accept(
            &offer("in", &series, cents(30), &[(long, 10), (short, -10)]),
            &series
        ),
        TransferAnswer::Rejected(TransferRejection::MathOverflow)
    );
    assert_eq!(snapshot(), before);
}

/// The commit computes every balance before it writes any. When one does not fit on the accounts
/// as they are by then, nothing is written and the transfer stays prepared, so it commits once
/// the figure fits.
#[test]
fn a_commit_whose_balances_do_not_fit_writes_nothing_and_stays_prepared() {
    let (long, short) = (create_test_user(1), create_test_user(2));
    let series = series(PayoffType::Binary);
    reset(&[long, short]);
    trade("open", &series, long, short, 10, cents(30));
    prepare("t", &series, cents(50), &[(long, 10), (short, -10)]).expect("prepared");
    set_cash(short, i128::MIN);
    let before = snapshot();

    assert_eq!(commit_transfer(&id("t"), NOW + 1), Err(AmountOverflow));

    assert_eq!(snapshot(), before);
    assert_eq!(status("t"), OutgoingTransferStatus::Prepared);
    assert_eq!(position_lock(long, &series.series_id, None), Some(id("t")));

    set_cash(short, FUNDS.cast_signed());
    commit_transfer(&id("t"), NOW + 2).expect("committed");
    assert_eq!(status("t"), OutgoingTransferStatus::Committed);
    verify_cash_balance(long, FUNDS + 2 * UNIT);
    verify_cash_balance(short, FUNDS - 2 * UNIT);
}
