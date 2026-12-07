//! `Call` and `Put` end to end (`docs/plans/margin-options-implementation.md`).
//!
//! Until the margin engine runs, no call of the canister opens a short option. The tests that
//! need one write it where an upgrade reads it: they take the state the canister saved, add the
//! positions, and upgrade without running `pre_upgrade`, so `post_upgrade` restores what they
//! wrote. Only a test can do that: it takes writing a canister's stable memory.

use std::fs;

use candid::{de::IDLDeserialize, decode_one, encode_args, encode_one, CandidType, Nat, Principal};
use clearing::{
    api::{
        account::results::GetAccountStateResult,
        settlement::{params::SettleSeriesParams, results::SettleSeriesResult},
        trade::{
            errors::TradeError,
            params::{
                CancelLimitOrderParams, StartPositionTransferParams, SubmitMarketOrderParams,
                SubmitMatchedTradeParams,
            },
            results::{PositionTransferResult, SubmitMatchedTradeResult},
        },
    },
    types::{
        margin::Position,
        novation::{PositionTransferError, TransferLeg, TransferRejection},
        state::{PositionProof, StableState},
        trade::{LimitOrder, OrderId, Side, TradeId, TransferId},
    },
};
use pocket_ic::{common::rest::BlobCompression, CanisterInstallMode, ErrorCode, RejectResponse};
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use shared::types::{BalanceDomain, PayoffType, Price, SeriesId, SettlementInput};

use crate::utils::{
    balances::settlement_equity,
    pic_canister::{PicCanister, PicCanisterTrait as _},
    test_environment::{test_user, TestSetup},
    trade_helper::TradeHelperTrait as _,
};

const DOMAIN: BalanceDomain = BalanceDomain::Settlement;
/// $100 at the 6 decimals of the test series.
const STRIKE: u128 = 100_000_000;

/// Two funded accounts and a put and a call struck at $100.
struct Options {
    env: TestSetup,
    alice: Principal,
    bob: Principal,
    put: SeriesId,
    call: SeriesId,
}

impl Options {
    fn new() -> Self {
        let env = TestSetup::with_icp();
        env.setup_vusd();
        let (alice, bob) = (test_user(54), test_user(55));
        for user in [alice, bob] {
            env.deposit_collateral(user, "ICP", Nat::from(100_000_000_000_u128), Some(DOMAIN));
        }
        let put = env.add_option_series(PayoffType::Put, "BTC", STRIKE);
        let call = env.add_option_series(PayoffType::Call, "BTC", STRIKE);
        Self {
            env,
            alice,
            bob,
            put,
            call,
        }
    }

    /// `(cash, reserved margin)` of `user`, in USD base units.
    fn account(&self, user: Principal) -> (i128, u128) {
        match settlement_equity(&self.env, user) {
            GetAccountStateResult::Ok(response) => (
                response.state.get_cash_balance_usd(DOMAIN),
                response.state.get_reserved_margin_usd(DOMAIN),
            ),
            GetAccountStateResult::Err(e) => panic!("account state read failed: {e:?}"),
        }
    }

    fn position(&self, user: Principal, series: &SeriesId) -> i128 {
        let positions: Vec<Position> = self.env.clearing.query(user, "get_positions", ()).unwrap();
        positions
            .iter()
            .find(|position| position.series_id == *series)
            .map_or(0, |position| position.net_qty)
    }

    fn orders(&self) -> Vec<LimitOrder> {
        self.env
            .clearing
            .query(self.alice, "get_orders", ())
            .unwrap()
    }

    fn market_order(&self, taker: Principal, trade: &str, order: &str) -> SubmitMatchedTradeResult {
        self.env
            .clearing
            .update(
                taker,
                "submit_market_order",
                (SubmitMarketOrderParams {
                    trade_id: TradeId::from(trade.to_owned()),
                    matching_order_id: OrderId::from(order.to_owned()),
                    qty: None,
                },),
            )
            .unwrap()
    }

    /// A trade matched by a venue: `buyer` buys `qty` from `seller` at `price` dollars.
    fn matched_trade(
        &self,
        trade: &str,
        series: &SeriesId,
        buyer: Principal,
        seller: Principal,
        qty: i128,
        price: u128,
    ) -> SubmitMatchedTradeResult {
        self.env
            .clearing
            .update(
                self.env.controller,
                "submit_matched_trade",
                (SubmitMatchedTradeParams {
                    trade_id: TradeId::from(trade.to_owned()),
                    series_id: series.clone(),
                    outcome_id: None,
                    buyer: buyer.into(),
                    seller: seller.into(),
                    qty,
                    price: Price::new(price * 1_000_000, 6),
                    buyer_unblock_amount: None,
                    seller_unblock_amount: None,
                },),
            )
            .unwrap()
    }

    fn cancel(&self, user: Principal, order: &str) {
        let cancelled: SubmitMatchedTradeResult = self
            .env
            .clearing
            .update(
                user,
                "cancel_limit_order",
                (CancelLimitOrderParams {
                    order_id: OrderId::from(order.to_owned()),
                },),
            )
            .unwrap();
        assert!(matches!(cancelled, SubmitMatchedTradeResult::Ok(_)));
    }

    fn settle(&self, series: &SeriesId, fixing: u128) {
        let settled: SettleSeriesResult = self
            .env
            .clearing
            .update(
                self.env.controller,
                "settle_series",
                (SettleSeriesParams {
                    series_id: series.clone(),
                    settlement: SettlementInput::Price(Price::new(fixing * 1_000_000, 6)),
                },),
            )
            .unwrap();
        assert!(matches!(settled, SettleSeriesResult::Ok), "{settled:?}");
        self.env.pic.tick();
    }

    /// Makes the clearing learn both series, as the first order on each does.
    fn list_both_series(&self) {
        for (order, series) in [("list-put", &self.put), ("list-call", &self.call)] {
            let placed = self.env.submit_limit_order(
                self.alice,
                order,
                series.clone(),
                Side::Buy,
                1,
                1_000_000,
            );
            assert!(
                matches!(placed, SubmitMatchedTradeResult::Ok(_)),
                "{placed:?}"
            );
            self.cancel(self.alice, order);
        }
    }

    fn wasm() -> Vec<u8> {
        fs::read(PicCanister::cargo_wasm_path("clearing")).unwrap()
    }

    /// Installs code, waiting out the subnet's limit on installs in quick succession: how many
    /// rounds that takes is the subnet's choice, so it retries a round at a time, with a bound.
    fn install(&self, attempt: impl Fn() -> Result<(), RejectResponse>) {
        for _ in 0..200 {
            match attempt() {
                Ok(()) => return,
                Err(e) if e.error_code == ErrorCode::CanisterInstallCodeRateLimited => {
                    self.env.pic.tick();
                }
                Err(e) => panic!("install failed: {e:?}"),
            }
        }
        panic!("install still rate limited");
    }

    /// An ordinary upgrade: `pre_upgrade` saves the state, `post_upgrade` restores it.
    fn upgrade(&self) {
        self.install(|| {
            self.env.pic.upgrade_canister(
                self.env.clearing.canister_id(),
                Self::wasm(),
                encode_args(()).unwrap(),
                Some(self.env.controller),
            )
        });
    }

    /// Rewrites the state the canister saved and restores it: an upgrade saves it, `edit` changes
    /// it, and a second upgrade that skips `pre_upgrade` reads it back.
    fn rewrite_saved_state(&self, edit: impl FnOnce(&mut StableState)) {
        let pic = &self.env.pic;
        let clearing = self.env.clearing.canister_id();
        let controller = Some(self.env.controller);
        self.upgrade();

        let saved = pic.get_stable_memory(clearing);
        // The state is one Candid value at the start of stable memory; the rest of the last
        // page is padding, so the bytes are not checked to end with the value.
        let mut state: StableState = IDLDeserialize::new(&saved).unwrap().get_value().unwrap();
        edit(&mut state);
        pic.set_stable_memory(
            clearing,
            encode_args((state,)).unwrap(),
            BlobCompression::NoCompression,
        );

        let wasm = Self::wasm();
        pic.clear_chunk_store(clearing, controller).unwrap();
        let chunks = wasm
            .chunks(1 << 20)
            .map(|chunk| {
                pic.upload_chunk(clearing, controller, chunk.to_vec())
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let digest = Sha256::digest(&wasm).to_vec();
        self.install(|| {
            pic.install_chunked_canister(
                clearing,
                controller,
                upgrade_skipping_pre_upgrade(),
                clearing,
                chunks.clone(),
                digest.clone(),
                encode_args(()).unwrap(),
            )
        });
    }
}

/// The install mode of an upgrade that does not run `pre_upgrade`. `PocketIC` exports the mode
/// but not the record inside it, so it is built from its Candid form.
fn upgrade_skipping_pre_upgrade() -> CanisterInstallMode {
    #[derive(CandidType, Serialize)]
    struct Flags {
        skip_pre_upgrade: Option<bool>,
    }
    #[derive(CandidType, Serialize)]
    enum Mode {
        #[serde(rename = "upgrade")]
        Upgrade(Option<Flags>),
    }
    let mode = Mode::Upgrade(Some(Flags {
        skip_pre_upgrade: Some(true),
    }));
    decode_one(&encode_one(mode).unwrap()).unwrap()
}

fn option_position(user: Principal, series: &SeriesId, net_qty: i128, reserved: u128) -> Position {
    Position {
        user: user.into(),
        series_id: series.clone(),
        outcome_id: None,
        net_qty,
        reserved_margin_usd: reserved,
    }
}

fn refused(result: &SubmitMatchedTradeResult, series: &SeriesId) -> bool {
    matches!(
        result,
        SubmitMatchedTradeResult::Err(TradeError::ShortOptionRequiresMarginEngine { series_id })
            if series_id == series
    )
}

/// No call opens a short option while the margin engine is not running: a sell order, a market
/// sell into a resting buy and a matched trade are each refused with the error that says why, and
/// leave both accounts as they were. A buy order rests, blocks its premium and gives it back.
#[test]
fn no_call_opens_a_short_option_before_the_margin_engine() {
    let options = Options::new();
    let Options {
        env,
        alice,
        bob,
        put,
        call,
    } = &options;

    for (n, series) in [put, call].into_iter().enumerate() {
        let sell = env.submit_limit_order(
            *bob,
            &format!("sell-{n}"),
            series.clone(),
            Side::Sell,
            10,
            3_000_000,
        );
        assert!(refused(&sell, series), "{sell:?}");

        // Ten contracts at $3: the buy blocks a premium of $30.
        let buy_id = format!("buy-{n}");
        let buy = env.submit_limit_order(*alice, &buy_id, series.clone(), Side::Buy, 10, 3_000_000);
        assert!(matches!(buy, SubmitMatchedTradeResult::Ok(_)), "{buy:?}");
        assert_eq!(options.account(*alice), (0, 300_000));

        let market = options.market_order(*bob, &format!("market-{n}"), &buy_id);
        assert!(refused(&market, series), "{market:?}");
        let matched = options.matched_trade(&format!("matched-{n}"), series, *alice, *bob, 10, 3);
        assert!(refused(&matched, series), "{matched:?}");

        assert_eq!(options.account(*alice), (0, 300_000));
        assert_eq!(options.account(*bob), (0, 0));
        assert_eq!(options.position(*alice, series), 0);
        assert_eq!(options.position(*bob, series), 0);
        assert_eq!(options.orders().len(), 1);

        options.cancel(*alice, &buy_id);
        assert_eq!(options.account(*alice), (0, 0));
    }
}

/// Both legs, end to end: with a long and a short of each option in place, the short buys back
/// from the long through the book and through a matched trade, the premium moving from buyer to
/// seller each time, and the put settles in the money: the long is paid, less the fees, exactly
/// what the short pays.
#[test]
fn both_legs_of_an_option_trade_and_settle() {
    let options = Options::new();
    let Options {
        alice,
        bob,
        put,
        call,
        ..
    } = &options;
    options.list_both_series();
    options.rewrite_saved_state(|state| {
        state.positions.extend([
            option_position(*alice, put, 5, 0),
            option_position(*bob, put, -5, 0),
            option_position(*alice, call, 4, 0),
            option_position(*bob, call, -4, 0),
        ]);
    });
    assert_eq!(options.position(*alice, put), 5);
    assert_eq!(options.position(*bob, put), -5);
    assert_eq!(options.position(*alice, call), 4);
    assert_eq!(options.position(*bob, call), -4);

    a_short_option_is_not_transferred(&options);
    the_short_call_is_bought_back_through_the_book(&options);
    the_short_put_is_reduced_by_a_matched_trade(&options);
    the_put_settles_in_the_money(&options);
}

/// A transfer that carries the short put is refused before anything is held, so nothing is
/// offered that the other clearing would not accept.
fn a_short_option_is_not_transferred(options: &Options) {
    let Options {
        env,
        alice,
        bob,
        put,
        ..
    } = options;
    // Any listed canister will do as the destination: the transfer is refused before it is
    // offered.
    let destination = env.registry.canister_id();
    env.registry
        .update::<(), _>(env.controller, "add_clearing", (destination,))
        .unwrap();
    let started: PositionTransferResult = env
        .clearing
        .update(
            env.controller,
            "start_position_transfer",
            (StartPositionTransferParams {
                transfer_id: TransferId::from("short-put".to_owned()),
                destination,
                series_id: put.clone(),
                outcome_id: None,
                valuation_price: Price::new(7_000_000, 6),
                legs: vec![
                    TransferLeg {
                        user: (*alice).into(),
                        qty: 5,
                    },
                    TransferLeg {
                        user: (*bob).into(),
                        qty: -5,
                    },
                ],
            },),
        )
        .unwrap();
    assert!(
        matches!(
            &started,
            PositionTransferResult::Err(PositionTransferError::Refused(
                TransferRejection::ShortOptionRequiresMarginEngine
            ))
        ),
        "{started:?}"
    );
    assert_eq!(options.position(*bob, put), -5);
}

/// The short call rests a buy for all four at $2, blocking the premium of $8, and the long sells
/// into it: the call is closed on both sides.
fn the_short_call_is_bought_back_through_the_book(options: &Options) {
    let Options {
        env,
        alice,
        bob,
        call,
        ..
    } = options;
    let buy = env.submit_limit_order(*bob, "cover", call.clone(), Side::Buy, 4, 2_000_000);
    assert!(matches!(buy, SubmitMatchedTradeResult::Ok(_)), "{buy:?}");
    assert_eq!(options.account(*bob), (0, 80_000));
    let fill = options.market_order(*alice, "cover-fill", "cover");
    assert!(matches!(fill, SubmitMatchedTradeResult::Ok(_)), "{fill:?}");
    assert_eq!(options.account(*alice), (80_000, 0));
    assert_eq!(options.account(*bob), (-80_000, 0));
    assert_eq!(options.position(*alice, call), 0);
    assert_eq!(options.position(*bob, call), 0);
}

/// A venue matches the short put buying two back at $7. The same trade id again moves nothing
/// more, and the short may not grow again on the way.
fn the_short_put_is_reduced_by_a_matched_trade(options: &Options) {
    let Options {
        alice, bob, put, ..
    } = options;
    for _ in 0..2 {
        let matched = options.matched_trade("reduce", put, *bob, *alice, 2, 7);
        assert!(
            matches!(matched, SubmitMatchedTradeResult::Ok(_)),
            "{matched:?}"
        );
        assert_eq!(options.account(*alice), (80_000 + 140_000, 0));
        assert_eq!(options.account(*bob), (-80_000 - 140_000, 0));
        assert_eq!(options.position(*alice, put), 3);
        assert_eq!(options.position(*bob, put), -3);
    }

    let grow = options.matched_trade("grow", put, *alice, *bob, 1, 7);
    assert!(refused(&grow, put), "{grow:?}");
}

/// The put settles at $60: $40 a contract on three contracts. The long receives it less the
/// insurance fee (10 basis points) and the protocol fee (5); the short pays it, no fee. The
/// call, closed on both sides, settles with nothing to pay.
fn the_put_settles_in_the_money(options: &Options) {
    let Options {
        alice,
        bob,
        put,
        call,
        ..
    } = options;
    options.settle(put, 60);
    let payoff = 3 * 400_000;
    let fees = 1_200 + 600;
    assert_eq!(options.account(*alice), (220_000 + payoff - fees, 0));
    assert_eq!(options.account(*bob), (-220_000 - payoff, 0));
    assert_eq!(options.position(*alice, put), 0);
    assert_eq!(options.position(*bob, put), 0);

    options.settle(call, 150);
    assert_eq!(options.account(*alice), (220_000 + payoff - fees, 0));
    assert_eq!(options.account(*bob), (-220_000 - payoff, 0));
}

/// The upgrade to this release closes what options hold by the earlier rule, once: positions
/// are closed with no cashflow, the resting order is cancelled, and the margin both held comes
/// back. Other payoffs are not touched, and later upgrades change nothing.
#[test]
fn the_upgrade_closes_options_opened_by_the_earlier_rule() {
    let options = Options::new();
    let Options {
        env,
        alice,
        bob,
        put,
        ..
    } = &options;
    let binary = env.add_binary_series("ETH-USD", 1_000_000, DOMAIN);
    // A binary position on each side: the long reserves $6, the short $4.
    let matched: SubmitMatchedTradeResult = env
        .clearing
        .update(
            env.controller,
            "submit_matched_trade",
            (SubmitMatchedTradeParams {
                trade_id: TradeId::from("binary".to_owned()),
                series_id: binary.clone(),
                outcome_id: None,
                buyer: (*alice).into(),
                seller: (*bob).into(),
                qty: 10,
                price: Price::new(600_000, 6),
                buyer_unblock_amount: None,
                seller_unblock_amount: None,
            },),
        )
        .unwrap();
    assert!(
        matches!(matched, SubmitMatchedTradeResult::Ok(_)),
        "{matched:?}"
    );
    // A resting buy on the put, blocking $30.
    let buy = env.submit_limit_order(*alice, "resting", put.clone(), Side::Buy, 10, 3_000_000);
    assert!(matches!(buy, SubmitMatchedTradeResult::Ok(_)), "{buy:?}");
    assert_eq!(options.account(*alice), (0, 60_000 + 300_000));
    assert_eq!(options.account(*bob), (0, 40_000));

    // A state as the earlier release wrote it: both legs of the put hold a reserve, and nothing
    // marks the options as moved.
    options.rewrite_saved_state(|state| {
        state.positions.extend([
            option_position(*alice, put, 3, 90_000),
            option_position(*bob, put, -3, 3_000_000),
        ]);
        for (user, reserve) in [(*alice, 90_000), (*bob, 3_000_000)] {
            let account = state.accounts.get_mut(&user.into()).unwrap();
            let held = account.get_reserved_margin_usd(DOMAIN);
            account.set_reserved_margin_usd(DOMAIN, held + reserve);
        }
        // A short put frozen for a transfer before the upgrade.
        let transfer_id = TransferId::from("frozen".to_owned());
        state.frozen_transfers.insert(
            transfer_id.clone(),
            PositionProof {
                transfer_id,
                user: (*bob).into(),
                series_id: put.clone(),
                outcome_id: None,
                qty: -2,
                clearing_id: env.clearing.canister_id(),
                signature: vec![],
                valuation_price: None,
            },
        );
        state.options_on_margin_model = None;
    });
    // The proof is gone with the positions.
    options.rewrite_saved_state(|state| {
        assert!(
            state.frozen_transfers.is_empty(),
            "{:?}",
            state.frozen_transfers
        );
    });

    for _ in 0..2 {
        assert_eq!(options.position(*alice, put), 0);
        assert_eq!(options.position(*bob, put), 0);
        assert!(options.orders().is_empty());
        assert_eq!(options.account(*alice), (0, 60_000));
        assert_eq!(options.account(*bob), (0, 40_000));
        assert_eq!(options.position(*alice, &binary), 10);
        assert_eq!(options.position(*bob, &binary), -10);
        // A later upgrade finds the marker and leaves everything as it is.
        options.upgrade();
    }
}
