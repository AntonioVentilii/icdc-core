//! Position transfers between two clearing canisters
//! (`docs/plans/position-novation-implementation.md`): the source prepares, offers the legs to
//! the destination with a direct call, and follows its answer.

use core::time::Duration;
use std::fs;

use candid::{encode_args, Nat, Principal};
use clearing::{
    api::{
        account::results::GetAccountStateResult,
        admin::{
            errors::ReassignAccountError, params::ReassignAccountParams,
            results::ReassignAccountResult,
        },
        settlement::{
            errors::SettlementError, params::SettleSeriesParams, results::SettleSeriesResult,
        },
        trade::{
            errors::TradeError,
            params::{StartPositionTransferParams, SubmitMatchedTradeParams},
            results::{
                AcceptPositionTransferResult, PositionTransferResult, PositionTransferView,
                SubmitMatchedTradeResult,
            },
        },
    },
    types::{
        margin::Position,
        novation::{
            OutgoingTransferStatus, PositionTransferError, PositionTransferOffer, TransferAnswer,
            TransferLeg, TransferRejection,
        },
        trade::{Side, TradeId, TransferId},
    },
};
use pocket_ic::ErrorCode;
use shared::types::{BalanceDomain, Price, SeriesId, SettlementInput};

use crate::utils::{
    assertions::assert_unauthorized,
    balances::settlement_equity,
    pic_canister::{PicCanister, PicCanisterTrait as _},
    test_environment::{test_user, TestSetup},
    trade_helper::TradeHelperTrait as _,
};

const DOMAIN: BalanceDomain = BalanceDomain::Settlement;
/// One contract of the binary series pays $1.00 at most, in USD base units.
const UNIT: u128 = 10_000;

/// Two clearings listed in one registry, and a binary series on which, on the source, `alice`
/// is long 10 from $0.60 against `bob`.
struct Clearings {
    source: TestSetup,
    destination: TestSetup,
    alice: Principal,
    bob: Principal,
    series: SeriesId,
}

impl Clearings {
    fn new() -> Self {
        let source = TestSetup::with_icp();
        let destination = source.second_clearing();
        for clearing in [&source, &destination] {
            source
                .registry
                .update::<(), _>(
                    source.controller,
                    "add_clearing",
                    (clearing.clearing.canister_id(),),
                )
                .unwrap();
        }
        let (alice, bob) = (test_user(54), test_user(55));
        for user in [alice, bob] {
            source.deposit_collateral(user, "ICP", Nat::from(100_000_000_000_u128), Some(DOMAIN));
        }
        let series = source.add_binary_series("BTC-NOVATION", 1_000_000, DOMAIN);
        let clearings = Self {
            source,
            destination,
            alice,
            bob,
            series,
        };
        let opened = clearings.trade("open", alice, bob, 10, 60);
        assert!(
            matches!(opened, SubmitMatchedTradeResult::Ok(_)),
            "{opened:?}"
        );
        clearings
    }

    /// Funds `user` on the destination, so it can carry margin there.
    fn fund_on_destination(&self, user: Principal) {
        self.destination.deposit_collateral(
            user,
            "ICP",
            Nat::from(100_000_000_000_u128),
            Some(DOMAIN),
        );
    }

    /// A trade matched on the source: `buyer` buys `qty` from `seller` at `cents`.
    fn trade(
        &self,
        trade: &str,
        buyer: Principal,
        seller: Principal,
        qty: i128,
        cents: u128,
    ) -> SubmitMatchedTradeResult {
        self.source
            .clearing
            .update(
                self.source.controller,
                "submit_matched_trade",
                (SubmitMatchedTradeParams {
                    trade_id: TradeId::from(trade.to_owned()),
                    series_id: self.series.clone(),
                    outcome_id: None,
                    buyer: buyer.into(),
                    seller: seller.into(),
                    qty,
                    price: Price::new(cents * 10_000, 6),
                    buyer_unblock_amount: None,
                    seller_unblock_amount: None,
                },),
            )
            .unwrap()
    }

    /// The whole position of both accounts, valued at $0.50.
    fn params(&self, transfer: &str) -> StartPositionTransferParams {
        StartPositionTransferParams {
            transfer_id: id(transfer),
            destination: self.destination.clearing.canister_id(),
            series_id: self.series.clone(),
            outcome_id: None,
            valuation_price: Price::new(500_000, 6),
            legs: vec![
                TransferLeg {
                    user: self.alice.into(),
                    qty: 10,
                },
                TransferLeg {
                    user: self.bob.into(),
                    qty: -10,
                },
            ],
        }
    }

    fn start(&self, params: StartPositionTransferParams) -> PositionTransferResult {
        self.source
            .clearing
            .update(self.source.controller, "start_position_transfer", (params,))
            .unwrap()
    }

    fn drive(&self, method: &str, transfer: &str) -> PositionTransferView {
        let result: PositionTransferResult = self
            .source
            .clearing
            .update(self.source.controller, method, (id(transfer),))
            .unwrap();
        view(result)
    }

    fn status(&self, transfer: &str) -> OutgoingTransferStatus {
        let result: PositionTransferResult = self
            .source
            .clearing
            .query(
                self.source.controller,
                "get_position_transfer",
                (id(transfer),),
            )
            .unwrap();
        view(result).status
    }

    fn pending(&self) -> Vec<PositionTransferView> {
        self.source
            .clearing
            .query(
                self.source.controller,
                "list_pending_position_transfers",
                (),
            )
            .unwrap()
    }

    fn position(&self, clearing: &TestSetup, user: Principal) -> i128 {
        let positions: Vec<Position> = clearing.clearing.query(user, "get_positions", ()).unwrap();
        positions
            .iter()
            .find(|position| position.series_id == self.series)
            .map_or(0, |position| position.net_qty)
    }

    /// Nothing of `transfer` has moved on the source, and the positions it holds do not trade,
    /// their series does not settle and their accounts are not reassigned.
    fn assert_held(&self, transfer: &str, round: u8) {
        // Nothing moved, and the positions are held.
        assert_eq!(account(&self.source, self.alice), (0, 6 * UNIT));
        assert_eq!(self.position(&self.source, self.alice), 10);
        let held = self.trade(&format!("held-{round}"), self.bob, self.alice, 1, 60);
        assert!(
            matches!(
                &held,
                SubmitMatchedTradeResult::Err(TradeError::PositionInTransfer(p))
                    if p.transfer_id == id(transfer)
            ),
            "{held:?}"
        );
        let order = self.source.submit_limit_order(
            self.alice,
            &format!("held-order-{round}"),
            self.series.clone(),
            Side::Sell,
            1,
            700_000,
        );
        assert!(
            matches!(
                &order,
                SubmitMatchedTradeResult::Err(TradeError::PositionInTransfer(p))
                    if p.transfer_id == id(transfer)
            ),
            "{order:?}"
        );
        let settled: SettleSeriesResult = self
            .source
            .clearing
            .update(
                self.source.controller,
                "settle_series",
                (SettleSeriesParams {
                    series_id: self.series.clone(),
                    settlement: SettlementInput::Price(Price::new(1_000_000, 6)),
                },),
            )
            .unwrap();
        assert!(
            matches!(
                &settled,
                SettleSeriesResult::Err(SettlementError::PositionTransferPending(t))
                    if *t == id(transfer)
            ),
            "{settled:?}"
        );
        let reassigned: ReassignAccountResult = self
            .source
            .clearing
            .update(
                self.source.controller,
                "admin_reassign_account",
                (ReassignAccountParams {
                    reassignment_id: format!("held-{round}"),
                    old_owner: self.alice,
                    new_owner: Principal::from_slice(&[96, 7, 7]),
                },),
            )
            .unwrap();
        assert!(
            matches!(
                reassigned,
                ReassignAccountResult::Err(ReassignAccountError::PendingPositionTransfersExist)
            ),
            "{reassigned:?}"
        );
    }

    /// The destination returns the answer it kept for `transfer` to the source even after the
    /// registry stopped listing the source, so the source can always read it; a new offer from
    /// it is not decided.
    fn the_kept_answer_outlives_the_listing(&self, transfer: &str) {
        let source_id = self.source.clearing.canister_id();
        let registry = &self.source.registry;
        registry
            .update::<(), _>(self.source.controller, "remove_clearing", (source_id,))
            .unwrap();
        let kept = match self
            .source
            .clearing
            .query(
                self.source.controller,
                "get_position_transfer",
                (id(transfer),),
            )
            .unwrap()
        {
            PositionTransferResult::Ok(view) => view.offer,
            PositionTransferResult::Err(e) => panic!("no transfer: {e:?}"),
        };
        let before = (
            account(&self.destination, self.alice),
            self.position(&self.destination, self.alice),
        );

        let offered: AcceptPositionTransferResult = self
            .destination
            .clearing
            .update(source_id, "accept_position_transfer", (kept.clone(),))
            .unwrap();
        assert!(
            matches!(
                offered,
                AcceptPositionTransferResult::Ok(TransferAnswer::Accepted)
            ),
            "{offered:?}"
        );
        let cancelled: AcceptPositionTransferResult = self
            .destination
            .clearing
            .update(source_id, "cancel_position_transfer", (id(transfer),))
            .unwrap();
        assert!(
            matches!(
                cancelled,
                AcceptPositionTransferResult::Ok(TransferAnswer::Accepted)
            ),
            "{cancelled:?}"
        );
        let new_offer = PositionTransferOffer {
            transfer_id: id("after-removal"),
            ..kept
        };
        let undecided: AcceptPositionTransferResult = self
            .destination
            .clearing
            .update(source_id, "accept_position_transfer", (new_offer,))
            .unwrap();
        assert!(
            matches!(
                &undecided,
                AcceptPositionTransferResult::Err(PositionTransferError::CallerNotAClearing { .. })
            ),
            "{undecided:?}"
        );
        assert_eq!(
            before,
            (
                account(&self.destination, self.alice),
                self.position(&self.destination, self.alice),
            )
        );
        registry
            .update::<(), _>(self.source.controller, "add_clearing", (source_id,))
            .unwrap();
    }

    fn stop_destination(&self) {
        self.source
            .pic
            .stop_canister(
                self.destination.clearing.canister_id(),
                Some(self.source.controller),
            )
            .unwrap();
    }

    fn start_destination(&self) {
        self.source
            .pic
            .start_canister(
                self.destination.clearing.canister_id(),
                Some(self.source.controller),
            )
            .unwrap();
    }

    /// Lets the source's timer ask the destination again, until the transfer leaves `Prepared`.
    /// How many rounds the timer and the calls take is the subnet's choice, so it ticks until
    /// the effect shows, with a bound.
    fn wait_for_answer(&self, transfer: &str) -> OutgoingTransferStatus {
        self.source.pic.advance_time(Duration::from_secs(61));
        for _ in 0..50 {
            self.source.pic.tick();
            let status = self.status(transfer);
            if status != OutgoingTransferStatus::Prepared {
                return status;
            }
        }
        panic!("the transfer is still prepared");
    }

    /// Upgrades the source, waiting out the subnet's limit on installs in quick succession.
    fn upgrade_source(&self) {
        let wasm = fs::read(PicCanister::cargo_wasm_path("clearing")).unwrap();
        for _ in 0..200 {
            match self.source.pic.upgrade_canister(
                self.source.clearing.canister_id(),
                wasm.clone(),
                encode_args(()).unwrap(),
                Some(self.source.controller),
            ) {
                Ok(()) => return,
                Err(e) if e.error_code == ErrorCode::CanisterInstallCodeRateLimited => {
                    self.source.pic.tick();
                }
                Err(e) => panic!("upgrade failed: {e:?}"),
            }
        }
        panic!("upgrade still rate limited");
    }
}

fn id(transfer: &str) -> TransferId {
    TransferId::from(transfer.to_owned())
}

fn view(result: PositionTransferResult) -> PositionTransferView {
    match result {
        PositionTransferResult::Ok(view) => *view,
        PositionTransferResult::Err(e) => panic!("no transfer: {e:?}"),
    }
}

/// `(cash, reserved margin)` of `user` on `clearing`, in USD base units.
fn account(clearing: &TestSetup, user: Principal) -> (i128, u128) {
    match settlement_equity(clearing, user) {
        GetAccountStateResult::Ok(response) => (
            response.state.get_cash_balance_usd(DOMAIN),
            response.state.get_reserved_margin_usd(DOMAIN),
        ),
        GetAccountStateResult::Err(e) => panic!("account state read failed: {e:?}"),
    }
}

/// The legs leave the source with their profit or loss realised and their margin released, and
/// are in the destination's book with their margin reserved there. Starting the same transfer
/// again changes nothing.
#[test]
fn a_transfer_moves_the_legs_and_their_margin() {
    let clearings = Clearings::new();
    let Clearings {
        source,
        destination,
        alice,
        bob,
        ..
    } = &clearings;
    for user in [*alice, *bob] {
        clearings.fund_on_destination(user);
    }
    assert_eq!(account(source, *alice), (0, 6 * UNIT));
    assert_eq!(account(source, *bob), (0, 4 * UNIT));

    for _ in 0..2 {
        let moved = view(clearings.start(clearings.params("move")));
        assert_eq!(moved.status, OutgoingTransferStatus::Committed);
        assert_eq!(moved.destination, destination.clearing.canister_id());

        // Bought at 0.60 and valued at 0.50: the long leaves a loss of $1.00 on the source.
        assert_eq!(account(source, *alice), (-UNIT.cast_signed(), 0));
        assert_eq!(account(source, *bob), (UNIT.cast_signed(), 0));
        assert_eq!(clearings.position(source, *alice), 0);
        assert_eq!(clearings.position(source, *bob), 0);

        assert_eq!(account(destination, *alice), (0, 5 * UNIT));
        assert_eq!(account(destination, *bob), (0, 5 * UNIT));
        assert_eq!(clearings.position(destination, *alice), 10);
        assert_eq!(clearings.position(destination, *bob), -10);
    }
    assert!(clearings.pending().is_empty());
    clearings.the_kept_answer_outlives_the_listing("move");

    // The same id for another transfer is refused.
    let mut other = clearings.params("move");
    other.valuation_price = Price::new(400_000, 6);
    let reused = clearings.start(other);
    assert!(
        matches!(
            &reused,
            PositionTransferResult::Err(PositionTransferError::TransferIdReused(_))
        ),
        "{reused:?}"
    );
}

/// The destination checks every account's equity against the margin it would hold there. One
/// account that cannot cover it refuses the whole transfer: the source frees the legs, which
/// are as they were and trade again.
#[test]
fn an_account_without_equity_on_the_destination_aborts_the_transfer() {
    let clearings = Clearings::new();
    let Clearings {
        source,
        destination,
        alice,
        bob,
        ..
    } = &clearings;
    clearings.fund_on_destination(*alice);

    for _ in 0..2 {
        let refused = view(clearings.start(clearings.params("unfunded")));
        assert_eq!(
            refused.status,
            OutgoingTransferStatus::Aborted(TransferRejection::InsufficientMargin {
                user: (*bob).into(),
                balance: 0,
                required: 5 * UNIT,
            })
        );
        assert_eq!(account(source, *alice), (0, 6 * UNIT));
        assert_eq!(account(source, *bob), (0, 4 * UNIT));
        assert_eq!(clearings.position(source, *alice), 10);
        assert_eq!(clearings.position(source, *bob), -10);
        assert_eq!(clearings.position(destination, *alice), 0);
        assert_eq!(account(destination, *alice).1, 0);
    }

    let reduced = clearings.trade("reduce", *bob, *alice, 4, 60);
    assert!(
        matches!(reduced, SubmitMatchedTradeResult::Ok(_)),
        "{reduced:?}"
    );
    assert_eq!(clearings.position(source, *alice), 6);
}

/// Only a controller starts a transfer, only towards a clearing the registry lists, and a
/// clearing answers an offer only when the registry lists the canister that sends it.
#[test]
fn only_a_controller_starts_a_transfer_and_only_a_listed_clearing_is_answered() {
    let clearings = Clearings::new();
    let Clearings {
        source,
        destination,
        alice,
        ..
    } = &clearings;

    let by_user: Result<PositionTransferResult, String> = source.clearing.update(
        *alice,
        "start_position_transfer",
        (clearings.params("by-user"),),
    );
    assert_unauthorized(&by_user);

    let mut unlisted = clearings.params("unlisted");
    unlisted.destination = source.minter.canister_id();
    let refused = clearings.start(unlisted);
    assert!(
        matches!(
            &refused,
            PositionTransferResult::Err(PositionTransferError::DestinationNotAClearing { destination })
                if *destination == source.minter.canister_id()
        ),
        "{refused:?}"
    );

    let mut to_self = clearings.params("to-self");
    to_self.destination = source.clearing.canister_id();
    let refused = clearings.start(to_self);
    assert!(
        matches!(
            &refused,
            PositionTransferResult::Err(PositionTransferError::DestinationIsSelf)
        ),
        "{refused:?}"
    );

    let mut one_leg = clearings.params("one-leg");
    one_leg.legs.truncate(1);
    let refused = clearings.start(one_leg);
    assert!(
        matches!(
            &refused,
            PositionTransferResult::Err(PositionTransferError::Refused(
                TransferRejection::NotFlat { net_qty: 10 }
            ))
        ),
        "{refused:?}"
    );
    // An account with an order resting on the series does not have its leg prepared.
    let resting = source.submit_limit_order(
        *alice,
        "resting",
        clearings.series.clone(),
        Side::Sell,
        1,
        700_000,
    );
    assert!(
        matches!(resting, SubmitMatchedTradeResult::Ok(_)),
        "{resting:?}"
    );
    let refused = clearings.start(clearings.params("with-order"));
    assert!(
        matches!(
            &refused,
            PositionTransferResult::Err(PositionTransferError::Refused(
                TransferRejection::RestingOrdersExist { user }
            )) if user.principal() == *alice
        ),
        "{refused:?}"
    );
    assert!(clearings.pending().is_empty());

    // An offer, or a cancellation, sent by anything but a listed clearing decides nothing.
    let params = clearings.params("by-hand");
    let offer = PositionTransferOffer {
        transfer_id: params.transfer_id,
        series_id: params.series_id,
        outcome_id: None,
        valuation_price: params.valuation_price,
        legs: params.legs,
        expires_at_ns: u64::MAX,
    };
    for caller in [*alice, source.controller] {
        let offered: AcceptPositionTransferResult = destination
            .clearing
            .update(caller, "accept_position_transfer", (offer.clone(),))
            .unwrap();
        assert!(
            matches!(
                &offered,
                AcceptPositionTransferResult::Err(PositionTransferError::CallerNotAClearing { .. })
            ),
            "{offered:?}"
        );
        let cancelled: AcceptPositionTransferResult = destination
            .clearing
            .update(caller, "cancel_position_transfer", (id("move"),))
            .unwrap();
        assert!(
            matches!(
                &cancelled,
                AcceptPositionTransferResult::Err(PositionTransferError::CallerNotAClearing { .. })
            ),
            "{cancelled:?}"
        );
    }
    assert_eq!(clearings.position(destination, *alice), 0);
}

/// While the destination cannot be reached the transfer stays prepared, across an upgrade of
/// the source too: the held positions do not trade, their series does not settle and their
/// accounts are not reassigned. Once the destination is back the source asks again on its own,
/// and the transfer commits.
#[test]
fn a_transfer_whose_answer_is_unknown_stays_prepared_until_the_destination_answers() {
    let clearings = Clearings::new();
    let Clearings {
        source,
        destination,
        alice,
        bob,
        ..
    } = &clearings;
    for user in [*alice, *bob] {
        clearings.fund_on_destination(user);
    }
    clearings.stop_destination();

    let waiting = view(clearings.start(clearings.params("waiting")));
    assert_eq!(waiting.status, OutgoingTransferStatus::Prepared);
    assert!(waiting.last_error.is_some());
    assert_eq!(clearings.pending().len(), 1);

    for round in 0..2 {
        clearings.assert_held("waiting", round);
        // Asking again by hand brings no answer either.
        assert_eq!(
            clearings
                .drive("resume_position_transfer", "waiting")
                .status,
            OutgoingTransferStatus::Prepared
        );
        // The second round runs on the state an upgrade restored.
        clearings.upgrade_source();
    }

    clearings.start_destination();
    assert_eq!(
        clearings.wait_for_answer("waiting"),
        OutgoingTransferStatus::Committed
    );
    assert_eq!(account(source, *alice), (-UNIT.cast_signed(), 0));
    assert_eq!(clearings.position(source, *alice), 0);
    assert_eq!(clearings.position(destination, *alice), 10);
    assert_eq!(clearings.position(destination, *bob), -10);
    assert_eq!(account(destination, *bob), (0, 5 * UNIT));
    assert!(clearings.pending().is_empty());
}

/// The controller withdraws a prepared transfer: the destination records that it will not take
/// it, and only then does the source free the legs. The same happens on its own once the offer's
/// deadline has passed.
#[test]
fn a_prepared_transfer_is_withdrawn_through_the_destination() {
    let clearings = Clearings::new();
    let Clearings {
        source,
        destination,
        alice,
        bob,
        ..
    } = &clearings;
    for user in [*alice, *bob] {
        clearings.fund_on_destination(user);
    }
    let cancelled = OutgoingTransferStatus::Aborted(TransferRejection::Cancelled);

    clearings.stop_destination();
    assert_eq!(
        view(clearings.start(clearings.params("withdrawn"))).status,
        OutgoingTransferStatus::Prepared
    );
    // The destination cannot record the withdrawal yet, so the legs stay held.
    assert_eq!(
        clearings
            .drive("abort_position_transfer", "withdrawn")
            .status,
        OutgoingTransferStatus::Prepared
    );
    clearings.start_destination();
    for _ in 0..2 {
        assert_eq!(
            clearings
                .drive("abort_position_transfer", "withdrawn")
                .status,
            cancelled
        );
    }
    // Asking for it again does not bring it back.
    assert_eq!(
        clearings
            .drive("resume_position_transfer", "withdrawn")
            .status,
        cancelled
    );
    assert_eq!(clearings.position(source, *alice), 10);
    assert_eq!(clearings.position(destination, *alice), 0);

    // Past its deadline an offer is withdrawn without anyone asking.
    clearings.stop_destination();
    assert_eq!(
        view(clearings.start(clearings.params("late"))).status,
        OutgoingTransferStatus::Prepared
    );
    source.pic.advance_time(Duration::from_mins(11));
    clearings.start_destination();
    assert_eq!(clearings.wait_for_answer("late"), cancelled);
    assert_eq!(account(source, *alice), (0, 6 * UNIT));
    assert_eq!(clearings.position(destination, *alice), 0);

    // The legs are free: a new transfer moves them.
    assert_eq!(
        view(clearings.start(clearings.params("again"))).status,
        OutgoingTransferStatus::Committed
    );
    assert_eq!(clearings.position(destination, *bob), -10);
}
