//! The price index of an underlying, fed by DFINITY's mock of the Exchange Rate Canister (phase 2
//! plan, section 2.1).

use core::time::Duration;
use std::fs;

use candid::{encode_args, encode_one, CandidType, Nat, Principal};
use clearing::{
    api::{
        admin::{
            errors::UpdateAssetPriceError,
            params::{
                UpdateAssetMetricsParams, UpdateAssetPriceParams, UpdateCollateralAssetParams,
            },
            results::UpdateAssetPriceResult,
        },
        collateral::{
            errors::WithdrawCollateralError, params::WithdrawCollateralParams,
            results::WithdrawCollateralResult,
        },
        risk::{
            params::{
                GetPriceHistoryParams, SetIndexParamsParams, SetXrcCanisterParams,
                SetXrcIndexIntervalParams, UnderlyingParams,
            },
            results::{
                IndexResult, IndexStatusView, IndexView, PriceHistoryResult, RiskChangeResult,
                RiskChangeView, RiskUnitResult,
            },
        },
        trade::{
            errors::TradeError, params::SubmitMatchedTradeParams, results::SubmitMatchedTradeResult,
        },
    },
    types::{
        trade::{Side, TradeId},
        user::WithdrawalId,
    },
};
use ic_xrc_types::{Asset as XrcAsset, AssetClass, ExchangeRateError, ExchangeRateMetadata};
use shared::types::{
    evm::NativeEvmAsset, Asset, AssetMetrics, BalanceDomain, CollateralAssetConfig,
    CollateralAssetInfo, DecimalValue, Price, SeriesId,
};

use crate::{
    risk::{btc_params, Risk},
    utils::{
        pic_canister::{PicCanister, PicCanisterBuilder},
        test_environment::{test_user, TestSetup},
        trade_helper::TradeHelperTrait as _,
        PicCanisterTrait,
    },
};

const NS_PER_DAY: u64 = 86_400 * 1_000_000_000;
const MINUTE: Duration = Duration::from_secs(60);
const COLLATERAL: &str = "TBTC";

/// Init argument of the mock: the answer it gives to every request.
#[derive(CandidType)]
struct XrcMockInitPayload {
    response: MockResponse,
}

#[derive(CandidType)]
pub(crate) enum MockResponse {
    ExchangeRate(MockRate),
    Error(ExchangeRateError),
}

#[derive(CandidType)]
pub(crate) struct MockRate {
    base_asset: Option<XrcAsset>,
    quote_asset: Option<XrcAsset>,
    metadata: Option<ExchangeRateMetadata>,
    rate: u64,
}

/// A mock answer of `dollars` per BTC, from 7 exchanges, with 8 decimals.
pub(crate) fn btc_at(dollars: u64) -> MockResponse {
    MockResponse::ExchangeRate(MockRate {
        base_asset: Some(XrcAsset {
            symbol: "BTC".to_owned(),
            class: AssetClass::Cryptocurrency,
        }),
        quote_asset: Some(XrcAsset {
            symbol: "USD".to_owned(),
            class: AssetClass::FiatCurrency,
        }),
        metadata: Some(ExchangeRateMetadata {
            decimals: 8,
            base_asset_num_queried_sources: 9,
            base_asset_num_received_rates: 7,
            quote_asset_num_queried_sources: 0,
            quote_asset_num_received_rates: 0,
            standard_deviation: 0,
            forex_timestamp: None,
        }),
        rate: dollars * 100_000_000,
    })
}

fn xrc_mock_path() -> String {
    PicCanister::workspace_dir()
        .join("target/ic/xrc_mock.wasm")
        .to_string_lossy()
        .to_string()
}

pub(crate) struct Prices<'a> {
    pub(crate) risk: Risk<'a>,
    pub(crate) admin: Principal,
    xrc: PicCanister,
}

impl<'a> Prices<'a> {
    /// A risk administrator, BTC configured with a collateral asset, the mock answering `dollars`,
    /// and rounds every minute.
    pub(crate) fn new(env: &'a TestSetup, dollars: u64) -> Self {
        let risk = Risk { env };
        let admin = test_user(63);
        risk.make_admin(admin);

        let mut builder = PicCanisterBuilder::new("xrc_mock");
        builder.wasm_path = xrc_mock_path();
        builder.arg = encode_one(XrcMockInitPayload {
            response: btc_at(dollars),
        })
        .unwrap();
        let xrc = builder.deploy_to(&env.pic);

        let prices = Self { risk, admin, xrc };
        prices.add_collateral();
        let mut params = btc_params();
        params.oracle_asset_id = Some(COLLATERAL.to_owned());
        assert!(matches!(
            prices
                .risk
                .update::<RiskUnitResult>(admin, "set_underlying_risk_params", params),
            RiskUnitResult::Ok
        ));
        assert!(matches!(
            prices.risk.update::<RiskUnitResult>(
                env.controller,
                "set_xrc_canister",
                SetXrcCanisterParams {
                    canister_id: prices.xrc.canister_id(),
                },
            ),
            RiskUnitResult::Ok
        ));
        assert!(matches!(
            prices.risk.update::<RiskChangeResult>(
                admin,
                "set_xrc_index_interval",
                SetXrcIndexIntervalParams {
                    interval_ns: 60 * 1_000_000_000,
                },
            ),
            RiskChangeResult::Ok(RiskChangeView::Applied)
        ));
        // The round already scheduled with the default interval runs, and schedules the next one
        // with the new interval.
        env.pic.advance_time(5 * MINUTE);
        for _ in 0..6 {
            env.pic.tick();
        }
        prices
    }

    fn env(&self) -> &TestSetup {
        self.risk.env
    }

    /// A collateral asset with an oracle price, as `update_asset_price` maintains today.
    fn add_collateral(&self) {
        let env = self.env();
        env.clearing
            .update::<(), _>(
                env.controller,
                "update_collateral_asset",
                (UpdateCollateralAssetParams {
                    config: CollateralAssetConfig {
                        asset_id: COLLATERAL.to_owned(),
                        asset: Asset::NativeEvm(NativeEvmAsset {
                            chain_id: 1,
                            decimals: 8,
                        }),
                        symbol: COLLATERAL.to_owned(),
                        decimals: 8,
                        is_enabled: true,
                        oracle_id: None,
                        allowed_balance_domains: vec![BalanceDomain::Settlement],
                    },
                },),
            )
            .unwrap();
        env.clearing
            .update::<(), _>(
                env.controller,
                "update_asset_metrics",
                (UpdateAssetMetricsParams {
                    asset_id: COLLATERAL.to_owned(),
                    metrics: AssetMetrics {
                        price_usd: DecimalValue::new(90_000, 0),
                        haircut_bps: 0,
                        latest_transfer_fee: None,
                        insurance_fee_ratio: None,
                        protocol_fee_ratio: None,
                        last_updated_ns: None,
                    },
                },),
            )
            .unwrap();
    }

    pub(crate) fn configure(&self) -> RiskChangeResult {
        self.risk.update(
            self.admin,
            "set_index_params",
            SetIndexParamsParams {
                underlying: "btc".to_owned(),
                xrc_symbol: "BTC".to_owned(),
                min_sources: 3,
                jump_limit: DecimalValue::new(10, 2),
                stale_after_ns: 15 * 60 * 1_000_000_000,
            },
        )
    }

    /// Lets one round of the index timer run, with its call to the mock. How many ticks the timer,
    /// the call and its reply take is up to `PocketIC` (one on a freshly deployed instance, several
    /// on one started from a saved fixture), so this ticks until the round records its attempt.
    pub(crate) fn round(&self) {
        let pic = &self.env().pic;
        let attempt_at = || self.index().last_attempt.map(|attempt| attempt.at_ns);
        let before = attempt_at();
        pic.advance_time(MINUTE + Duration::from_secs(1));
        for _ in 0..6 {
            pic.tick();
        }
        for _ in 0..20 {
            if attempt_at() != before {
                return;
            }
            pic.tick();
        }
    }

    pub(crate) fn answer(&self, response: MockResponse) {
        let env = self.env();
        env.pic
            .reinstall_canister(
                self.xrc.canister_id(),
                fs::read(xrc_mock_path()).unwrap(),
                encode_one(XrcMockInitPayload { response }).unwrap(),
                None,
            )
            .unwrap();
    }

    fn index(&self) -> IndexView {
        let IndexResult::Ok(index) = self
            .env()
            .clearing
            .query(
                self.env().user,
                "get_index",
                (UnderlyingParams {
                    underlying: "BTC".to_owned(),
                },),
            )
            .unwrap()
        else {
            panic!("get_index failed");
        };
        *index
    }

    fn price(&self) -> Option<DecimalValue> {
        self.index().value.map(|v| v.price)
    }

    fn collateral_price(&self) -> DecimalValue {
        let assets: Vec<CollateralAssetInfo> = self
            .env()
            .clearing
            .query(self.env().user, "list_collateral_assets", ())
            .unwrap();
        assets
            .into_iter()
            .find(|a| a.config.asset_id == COLLATERAL)
            .and_then(|a| a.metrics)
            .unwrap()
            .price_usd
    }

    fn oracle_update(&self) -> UpdateAssetPriceResult {
        self.env()
            .clearing
            .update(
                self.env().controller,
                "update_asset_price",
                (UpdateAssetPriceParams {
                    asset_id: COLLATERAL.to_owned(),
                    price: Price::new(95_000, 0),
                },),
            )
            .unwrap()
    }
}

fn dollars(n: u128) -> DecimalValue {
    DecimalValue::new(n * 1_000_000_000_000, 12)
}

/// The index follows the Exchange Rate Canister and prices the collateral mapped to it; from its
/// first value the oracle path is closed for that asset.
#[test]
fn the_index_prices_the_collateral_mapped_to_it() {
    let env = TestSetup::default();
    let prices = Prices::new(&env, 100_000);

    assert!(matches!(prices.oracle_update(), UpdateAssetPriceResult::Ok));
    assert!(matches!(
        prices.configure(),
        RiskChangeResult::Ok(RiskChangeView::Applied)
    ));
    assert_eq!(prices.index().status, IndexStatusView::Stale);
    assert!(
        matches!(prices.oracle_update(), UpdateAssetPriceResult::Ok),
        "an index without a value prices nothing yet"
    );

    prices.round();
    let index = prices.index();
    assert_eq!(index.status, IndexStatusView::Live);
    assert_eq!(index.value.as_ref().map(|v| v.sources), Some(7));
    assert_eq!(prices.price(), Some(dollars(100_000)));
    assert_eq!(prices.collateral_price(), dollars(100_000));
    assert!(matches!(
        prices.oracle_update(),
        UpdateAssetPriceResult::Err(UpdateAssetPriceError::PricedByIndex)
    ));

    prices.answer(btc_at(102_000));
    prices.round();
    assert_eq!(prices.price(), Some(dollars(102_000)));
    assert_eq!(prices.collateral_price(), dollars(102_000));
}

/// A move beyond the jump limit waits for a later rate; a failing source leaves the index to go
/// stale.
#[test]
fn a_jump_waits_for_confirmation_and_a_silent_source_goes_stale() {
    let env = TestSetup::default();
    let prices = Prices::new(&env, 100_000);
    prices.configure();
    prices.round();

    prices.answer(btc_at(130_000));
    prices.round();
    let index = prices.index();
    assert_eq!(index.status, IndexStatusView::JumpPending);
    assert_eq!(prices.price(), Some(dollars(100_000)));
    assert_eq!(prices.collateral_price(), dollars(100_000));
    prices.round();
    assert_eq!(prices.index().status, IndexStatusView::Live);
    assert_eq!(prices.price(), Some(dollars(130_000)));

    prices.answer(MockResponse::Error(
        ExchangeRateError::CryptoBaseAssetNotFound,
    ));
    for _ in 0..16 {
        prices.round();
    }
    let index = prices.index();
    assert_eq!(index.status, IndexStatusView::Stale);
    assert_eq!(prices.price(), Some(dollars(130_000)));
    assert!(index.last_attempt.is_some());
}

/// The first value after 00:00 UTC closes the previous day in the history, once.
#[test]
fn the_index_closes_each_day_in_the_history() {
    let env = TestSetup::default();
    let prices = Prices::new(&env, 100_000);
    prices.configure();
    prices.round();

    let now = env.pic.get_time().as_nanos_since_unix_epoch();
    let next_midnight = (now / NS_PER_DAY + 1) * NS_PER_DAY;
    env.pic
        .advance_time(Duration::from_nanos(next_midnight - now));
    prices.round();
    prices.round();
    let PriceHistoryResult::Ok(points) = env
        .clearing
        .query(
            env.user,
            "get_price_history",
            (GetPriceHistoryParams {
                underlying: "BTC".to_owned(),
                from_date: None,
                limit: None,
            },),
        )
        .unwrap()
    else {
        panic!("get_price_history failed");
    };
    let closed: Vec<_> = points
        .iter()
        .filter(|p| u64::from(p.date) == next_midnight / NS_PER_DAY - 1)
        .collect();
    assert_eq!(closed.len(), 1, "the day that just ended is closed once");
    assert_eq!(closed[0].price, dollars(100_000));
    assert_eq!(points.last().map(|p| p.date), Some(closed[0].date));
}

/// The index and its timer survive an upgrade.
#[test]
fn the_index_survives_an_upgrade() {
    let env = TestSetup::default();
    let prices = Prices::new(&env, 100_000);
    prices.configure();
    prices.round();

    env.pic
        .upgrade_canister(
            env.clearing.canister_id(),
            fs::read(PicCanister::cargo_wasm_path("clearing")).unwrap(),
            encode_args(()).unwrap(),
            Some(env.controller),
        )
        .unwrap();
    assert_eq!(prices.price(), Some(dollars(100_000)));

    prices.answer(btc_at(101_000));
    prices.round();
    assert_eq!(
        prices.price(),
        Some(dollars(101_000)),
        "the timer runs again"
    );
}

/// A trade between `long` (buyer) and `short` (seller) at $5.00.
pub(crate) fn trade(
    env: &TestSetup,
    id: &str,
    series: &SeriesId,
    long: Principal,
    short: Principal,
    qty: i128,
) -> SubmitMatchedTradeResult {
    env.clearing
        .update(
            env.controller,
            "submit_matched_trade",
            (SubmitMatchedTradeParams {
                trade_id: TradeId::from(id.to_owned()),
                series_id: series.clone(),
                outcome_id: None,
                buyer: long.into(),
                seller: short.into(),
                qty,
                price: Price::new(5_000_000, 6),
                buyer_unblock_amount: None,
                seller_unblock_amount: None,
            },),
        )
        .unwrap()
}

fn withdraw(env: &TestSetup, user: Principal, id: &str) -> WithdrawCollateralResult {
    withdraw_from(env, user, id, BalanceDomain::Settlement)
}

fn withdraw_from(
    env: &TestSetup,
    user: Principal,
    id: &str,
    domain: BalanceDomain,
) -> WithdrawCollateralResult {
    env.clearing
        .update(
            user,
            "withdraw_collateral",
            (WithdrawCollateralParams {
                amount: Nat::from(100_000_000_u64),
                asset_id: "ICP".to_owned(),
                withdrawal_id: WithdrawalId(id.to_owned()),
                domain: Some(domain),
            },),
        )
        .unwrap()
}

fn deleveraging_only(result: &SubmitMatchedTradeResult) -> bool {
    matches!(
        result,
        SubmitMatchedTradeResult::Err(TradeError::DeleveragingOnly { underlying }) if underlying == "BTC"
    )
}

pub(crate) fn accepted(result: &SubmitMatchedTradeResult) -> bool {
    matches!(result, SubmitMatchedTradeResult::Ok(_))
}

/// The parties of the gate test: two sides of a BTC forward and an account without BTC exposure.
struct Parties {
    long: Principal,
    short: Principal,
    bystander: Principal,
}

/// Funds the parties and opens a BTC forward while the index is live, then lets the index go
/// stale. Returns the forward and a Binary series on BTC.
fn open_then_go_stale(
    env: &TestSetup,
    prices: &Prices<'_>,
    parties: &Parties,
) -> (SeriesId, SeriesId) {
    for user in [parties.long, parties.short, parties.bystander] {
        env.deposit_collateral(
            user,
            "ICP",
            Nat::from(100_000_000_000_u128),
            Some(BalanceDomain::Settlement),
        );
    }
    let btc = env.add_linear_series("BTC", 20_000_000, BalanceDomain::Settlement);
    let binary = env.add_binary_series("BTC", 100_000, BalanceDomain::Settlement);
    prices.configure();
    prices.round();
    assert!(accepted(&trade(
        env,
        "open",
        &btc,
        parties.long,
        parties.short,
        100
    )));

    prices.answer(MockResponse::Error(
        ExchangeRateError::CryptoBaseAssetNotFound,
    ));
    for _ in 0..16 {
        prices.round();
    }
    assert_eq!(prices.index().status, IndexStatusView::Stale);
    (btc, binary)
}

fn only_shrinking_trades_and_orders_pass(
    env: &TestSetup,
    parties: &Parties,
    btc: &SeriesId,
    binary: SeriesId,
) {
    let Parties {
        long,
        short,
        bystander,
    } = *parties;
    assert!(deleveraging_only(&trade(env, "grow", btc, long, short, 10)));
    let grow_order =
        env.submit_limit_order(long, "grow-order", btc.clone(), Side::Buy, 10, 5_000_000);
    assert!(deleveraging_only(&grow_order));
    assert!(accepted(&trade(env, "shrink", btc, short, long, 10)));
    let shrink_order =
        env.submit_limit_order(long, "shrink-order", btc.clone(), Side::Sell, 10, 5_000_000);
    assert!(accepted(&shrink_order));
    let binary_order =
        env.submit_limit_order(bystander, "binary-order", binary, Side::Buy, 1, 500_000);
    assert!(
        !deleveraging_only(&binary_order),
        "a binary series is never gated"
    );
}

fn only_unexposed_accounts_withdraw(env: &TestSetup, parties: &Parties) {
    let exposed = withdraw(env, parties.long, "w-stale");
    assert!(matches!(
        exposed,
        WithdrawCollateralResult::Err(WithdrawCollateralError::DeleveragingOnly { ref underlying }) if underlying == "BTC"
    ));
    let unexposed = withdraw(env, parties.bystander, "w-bystander");
    assert!(
        matches!(unexposed, WithdrawCollateralResult::Ok),
        "an account without BTC exposure withdraws"
    );
    env.deposit_collateral(
        parties.long,
        "ICP",
        Nat::from(1_000_000_000_u128),
        Some(BalanceDomain::Playground),
    );
    assert!(
        matches!(
            withdraw_from(env, parties.long, "w-playground", BalanceDomain::Playground),
            WithdrawCollateralResult::Ok
        ),
        "exposure in Settlement does not block a Playground withdrawal"
    );
}

/// While the BTC index is stale, trades and orders that grow a BTC position and withdrawals by
/// exposed accounts are rejected; reducing a position is still accepted. A fresh value lifts it.
#[test]
fn a_stale_index_only_lets_positions_shrink() {
    let env = TestSetup::with_icp();
    env.setup_vusd();
    let prices = Prices::new(&env, 100_000);
    let parties = Parties {
        long: test_user(54),
        short: test_user(55),
        bystander: test_user(56),
    };
    let (btc, binary) = open_then_go_stale(&env, &prices, &parties);
    only_shrinking_trades_and_orders_pass(&env, &parties, &btc, binary);
    only_unexposed_accounts_withdraw(&env, &parties);

    prices.answer(btc_at(100_000));
    prices.round();
    assert_eq!(prices.index().status, IndexStatusView::Live);
    assert!(accepted(&trade(
        &env,
        "grow-again",
        &btc,
        parties.long,
        parties.short,
        10
    )));
    assert!(matches!(
        withdraw(&env, parties.long, "w-fresh"),
        WithdrawCollateralResult::Ok
    ));
}
