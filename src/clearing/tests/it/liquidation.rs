//! Re-margining and liquidation on the current margin (`docs/risk/margin-model.md`, sections
//! 10.3 to 10.5): a liquidation through the book and the default fund, an auto-deleveraging,
//! a liquidation over several beats, the open interest cap, and the cost of one beat.

use core::time::Duration;

use candid::{Nat, Principal};
use clearing::{
    api::{
        account::params::GetPositionParams,
        admin::params::UpdateAssetMetricsParams,
        risk::{
            params::{
                AddStressScenarioParams, BalanceDomainParams, ContributeToDefaultFundParams,
                MoneyMarketRate, SetLiquidationParamsParams, SignedDecimalValue,
            },
            results::{
                AccountMarginResult, AccountMarginView, ContributeToDefaultFundResult,
                DefaultFundResult, DefaultFundView, LiquidationStatusResult, LiquidationStatusView,
                RiskChangeResult, RiskChangeView, RiskIdResult,
            },
        },
        trade::{
            errors::TradeError, params::SubmitMatchedTradeParams, results::SubmitMatchedTradeResult,
        },
    },
    risk::liquidation::{BEAT_INSTRUCTION_BUDGET, LIQUIDATIONS_PER_BEAT, REMARGIN_BATCH},
    types::{
        event::{Event, EventType},
        margin::{AccountState, Position},
        trade::{Side, TradeId},
        user::User,
    },
};
use shared::types::{AssetMetrics, BalanceDomain, DecimalValue, Price, SeriesId};

use crate::{
    prices::{accepted, Prices},
    utils::{
        pic_canister::PicCanisterTrait as _,
        test_environment::{test_user, TestSetup},
        trade_helper::TradeHelperTrait as _,
    },
};

const DOMAIN: BalanceDomain = BalanceDomain::Settlement;
const ONE_ICP: u128 = 100_000_000;
/// One USD, in base units.
const USD: i128 = 10_000;

/// BTC with an index at 10 USD and no carry, so a forward is marked at 10 USD, and one stress
/// scenario of 40% either way. `alice` is long 100 contracts of a forward capped at 20 USD,
/// bought from `bob` at 10 USD: each reserves 1,000 USD. Alice holds 100 ICP, which at the
/// fixture's 15 USD less its 2% haircut count for 1,470 USD; bob holds ten times as much.
struct Scene<'a> {
    prices: Prices<'a>,
    forward: SeriesId,
    alice: Principal,
    bob: Principal,
}

impl<'a> Scene<'a> {
    fn new(env: &'a TestSetup) -> Self {
        env.setup_vusd();
        let prices = Prices::new(env, 10);
        assert!(matches!(
            prices.configure(),
            RiskChangeResult::Ok(RiskChangeView::Applied)
        ));
        prices.round();
        for currency in ["USD", "BTC"] {
            let set: RiskChangeResult = prices.risk.update(
                prices.admin,
                "set_money_market_rate",
                MoneyMarketRate {
                    currency: currency.to_owned(),
                    rate: SignedDecimalValue {
                        value: 0,
                        decimals: 2,
                    },
                },
            );
            assert!(matches!(set, RiskChangeResult::Ok(RiskChangeView::Applied)));
        }
        let added: RiskIdResult = prices.risk.update(
            prices.admin,
            "add_stress_scenario",
            AddStressScenarioParams {
                underlying: "btc".to_owned(),
                label: "BTC, 12 March 2020".to_owned(),
                date: 18_333,
                price_move: DecimalValue::new(40, 2),
                volatility_shock: DecimalValue::new(0, 2),
            },
        );
        assert!(matches!(added, RiskIdResult::Ok(_)));

        let (alice, bob) = (test_user(54), test_user(55));
        env.deposit_collateral(alice, "ICP", Nat::from(100 * ONE_ICP), Some(DOMAIN));
        env.deposit_collateral(bob, "ICP", Nat::from(1_000 * ONE_ICP), Some(DOMAIN));
        let forward = env.add_linear_series("BTC", 20_000_000, DOMAIN);
        let scene = Self {
            prices,
            forward,
            alice,
            bob,
        };
        assert!(accepted(&scene.trade("open", &scene.forward, alice, bob)));
        scene
    }

    fn env(&self) -> &TestSetup {
        self.prices.risk.env
    }

    /// A matched trade of 100 contracts at 10 USD.
    fn trade(
        &self,
        id: &str,
        series: &SeriesId,
        long: Principal,
        short: Principal,
    ) -> SubmitMatchedTradeResult {
        let env = self.env();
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
                    qty: 100,
                    price: Price::new(10_000_000, 6),
                    buyer_unblock_amount: None,
                    seller_unblock_amount: None,
                },),
            )
            .unwrap()
    }

    /// Prices ICP at `cents` hundredths of a dollar, keeping the fixture's 2% haircut.
    fn price_icp(&self, cents: u128) {
        let env = self.env();
        env.clearing
            .update::<(), _>(
                env.controller,
                "update_asset_metrics",
                (UpdateAssetMetricsParams {
                    asset_id: "ICP".to_owned(),
                    metrics: AssetMetrics {
                        price_usd: DecimalValue::new(cents, 2),
                        latest_transfer_fee: Some(10_000),
                        haircut_bps: 200,
                        insurance_fee_ratio: None,
                        protocol_fee_ratio: None,
                        last_updated_ns: None,
                    },
                },),
            )
            .unwrap();
    }

    /// Lets one beat of the heartbeat run: its interval passes, then enough rounds for its
    /// calls to the Exchange Rate Canister to come back.
    fn beat(&self) {
        let pic = &self.env().pic;
        pic.advance_time(Duration::from_secs(61));
        for _ in 0..15 {
            pic.tick();
        }
    }

    fn margin(&self, user: Principal) -> AccountMarginView {
        let margin: AccountMarginResult = self
            .env()
            .clearing
            .query(
                user,
                "get_account_margin",
                (BalanceDomainParams { domain: DOMAIN },),
            )
            .unwrap();
        match margin {
            AccountMarginResult::Ok(view) => view,
            AccountMarginResult::Err(error) => panic!("get_account_margin failed: {error:?}"),
        }
    }

    fn position(&self, user: Principal) -> i128 {
        let position: Option<Position> = self
            .env()
            .clearing
            .query(
                user,
                "get_position",
                (GetPositionParams {
                    series_id: self.forward.clone(),
                    outcome_id: None,
                },),
            )
            .unwrap();
        position.map_or(0, |held| held.net_qty)
    }

    fn fund(&self) -> DefaultFundView {
        let fund: DefaultFundResult = self
            .env()
            .clearing
            .query(
                Principal::anonymous(),
                "get_default_fund",
                (BalanceDomainParams { domain: DOMAIN },),
            )
            .unwrap();
        match fund {
            DefaultFundResult::Ok(view) => view,
            DefaultFundResult::Err(error) => panic!("get_default_fund failed: {error:?}"),
        }
    }

    fn status(&self) -> LiquidationStatusView {
        let status: LiquidationStatusResult = self
            .env()
            .clearing
            .query(Principal::anonymous(), "get_liquidation_status", ())
            .unwrap();
        match status {
            LiquidationStatusResult::Ok(view) => view,
            LiquidationStatusResult::Err(error) => panic!("status failed: {error:?}"),
        }
    }

    /// Has `user` contribute `usd` whole dollars to the default fund.
    fn contribute(&self, user: Principal, usd: i128) {
        let contributed: ContributeToDefaultFundResult = self
            .env()
            .clearing
            .update(
                user,
                "contribute_to_default_fund",
                (ContributeToDefaultFundParams {
                    domain: DOMAIN,
                    amount_usd: (usd * USD).unsigned_abs(),
                },),
            )
            .unwrap();
        assert!(
            matches!(contributed, ContributeToDefaultFundResult::Ok),
            "{contributed:?}"
        );
    }

    /// Sets the heartbeat interval to `seconds`, the other parameters as they are: a shorter
    /// interval applies at once.
    fn set_heartbeat(&self, seconds: u64) {
        let params = self.status().params;
        let set: RiskChangeResult = self.prices.risk.update(
            self.prices.admin,
            "set_liquidation_params",
            SetLiquidationParamsParams {
                mm_ratio: params.mm_ratio,
                heartbeat_interval_ns: seconds * 1_000_000_000,
                liquidation_fee: params.liquidation_fee,
                liquidation_slippage: params.liquidation_slippage,
                liquidation_discount: params.liquidation_discount,
                liquidation_step: params.liquidation_step,
                adl_price_adjustment: params.adl_price_adjustment,
            },
        );
        assert!(
            matches!(set, RiskChangeResult::Ok(RiskChangeView::Applied)),
            "{set:?}"
        );
    }

    /// When the last beat ran, in nanoseconds.
    fn last_beat_ns(&self) -> u64 {
        self.status().last_beat.expect("a beat ran").time_ns
    }

    /// The quantities of the `Liquidated` events `user` reads in its own history.
    fn liquidated(&self, user: Principal) -> Vec<i128> {
        let events: Vec<Event> = self
            .env()
            .clearing
            .query(user, "get_trade_history", ())
            .unwrap();
        events
            .into_iter()
            .filter(|event| matches!(event.event_type, EventType::Liquidated))
            .map(|event| event.qty)
            .collect()
    }
}

#[test]
fn a_liquidation_step_goes_to_the_book_then_to_the_default_fund() {
    let env = TestSetup::with_icp();
    let scene = Scene::new(&env);
    let carol = test_user(56);
    env.deposit_collateral(carol, "ICP", Nat::from(100 * ONE_ICP), Some(DOMAIN));
    // A bid for 4 contracts within 1% of the mark, and a fund of 100 USD.
    let bid = env.submit_limit_order(carol, "bid", scene.forward.clone(), Side::Buy, 4, 9_950_000);
    assert!(accepted(&bid));
    scene.contribute(scene.bob, 100);
    assert!(!scene.margin(scene.alice).in_liquidation);

    // ICP falls to 7.50 USD: alice's equity is 735 USD, below the 800 USD of maintenance.
    scene.price_icp(750);
    scene.beat();

    // The fewest contracts that restore maintenance at the mark: 735 >= 0.8 x (100 - q) x 10
    // from q = 9. Four go to the bid at 9.95, five to the fund at the mark less 2%, 9.80.
    assert_eq!(scene.position(scene.alice), 91);
    assert_eq!(scene.position(carol), 4);
    assert_eq!(scene.position(env.clearing.canister_id()), 5);
    assert_eq!(scene.liquidated(scene.alice), [-9]);
    // Each trade marks the whole position to its price: 100 x 0.05 then 96 x 0.15 USD, and
    // the fee is 0.5% of 9 x 10 USD: 5 + 14.40 + 0.45 USD in all.
    let margin = scene.margin(scene.alice);
    assert_eq!(margin.equity_usd, 735 * USD - 198_500);
    assert_eq!(margin.initial_margin_usd, 8_918_000);
    assert_eq!(margin.maintenance_margin_usd, 7_134_400);
    assert!(!margin.in_liquidation);
    // The fund holds 100 + 0.45 USD and reserves 5 x 9.80 USD for what it took over.
    assert_eq!(scene.fund().balance_usd, 1_004_500 - 490_000);
}

#[test]
fn what_neither_the_book_nor_the_fund_takes_is_deleveraged() {
    let env = TestSetup::with_icp();
    let scene = Scene::new(&env);

    scene.price_icp(750);
    scene.beat();

    // No bid, and a fund with nothing to carry a position: the 9 contracts close against the
    // short of the series at the mark less 0.1%, 9.99 USD.
    assert_eq!(scene.position(scene.alice), 91);
    assert_eq!(scene.position(scene.bob), -91);
    assert_eq!(scene.position(env.clearing.canister_id()), 0);
    let margin = scene.margin(scene.alice);
    // 100 x 0.01 USD of marking and the 0.45 USD fee.
    assert_eq!(margin.equity_usd, 735 * USD - 14_500);
    assert_eq!(margin.initial_margin_usd, 9_090_900);
    assert!(!margin.in_liquidation);
    assert_eq!(scene.fund().balance_usd, 4_500);
}

#[test]
fn a_liquidation_takes_a_step_a_beat_until_maintenance_is_restored() {
    let env = TestSetup::with_icp();
    let scene = Scene::new(&env);
    scene.contribute(scene.bob, 2_000);

    // ICP at 6 USD: 588 USD of equity against 800 USD of maintenance.
    scene.price_icp(600);
    scene.beat();

    // The first beat flags the account and closes a step, 20% of the position, with the fund
    // at 9.80: 20 USD of marking and 1 USD of fee. 567 USD against 0.8 x 784: still below.
    assert_eq!(scene.position(scene.alice), 80);
    let margin = scene.margin(scene.alice);
    assert_eq!(margin.equity_usd, 567 * USD);
    assert_eq!(margin.initial_margin_usd, (784 * USD).unsigned_abs());
    assert!(margin.in_liquidation);
    assert_eq!(scene.status().domains[1].accounts_in_liquidation, 1);
    // An account in liquidation places no order.
    let refused = env.submit_limit_order(
        scene.alice,
        "ask",
        scene.forward.clone(),
        Side::Sell,
        1,
        10_000_000,
    );
    assert!(
        matches!(
            refused,
            SubmitMatchedTradeResult::Err(TradeError::AccountInLiquidation { .. })
        ),
        "{refused:?}"
    );

    scene.beat();

    // The second closes the 8 contracts that restore it, and releases the account.
    assert_eq!(scene.position(scene.alice), 72);
    let margin = scene.margin(scene.alice);
    assert_eq!(margin.equity_usd, 567 * USD - 4_000);
    assert!(!margin.in_liquidation);
    assert_eq!(scene.liquidated(scene.alice), [-20, -8]);

    // A beat that finds nothing to do closes nothing, and the pass publishes the target:
    // every account covers its stressed loss.
    scene.beat();
    assert_eq!(scene.position(scene.alice), 72);
    assert_eq!(scene.fund().target_usd, Some(0));
    assert_eq!(scene.status().domains[1].accounts_in_liquidation, 0);
}

#[test]
fn the_open_interest_cap_refuses_a_trade_the_fund_cannot_stand_behind() {
    let env = TestSetup::with_icp();
    let scene = Scene::new(&env);
    // A forward capped at 11 USD: a short reserves 1 USD a contract, and the scenario of 40%
    // up loses 4 USD a contract.
    let tight = env.add_linear_series("BTC", 11_000_000, DOMAIN);
    let (erin, frank) = (test_user(57), test_user(58));
    env.deposit_collateral(erin, "ICP", Nat::from(10 * ONE_ICP), Some(DOMAIN));
    env.deposit_collateral(frank, "ICP", Nat::from(100 * ONE_ICP), Some(DOMAIN));

    // Erin's 10 ICP count for 147 USD: enough to reserve the 100 USD of the short, and 253 USD
    // short of the 400 USD it could lose. Nothing stands behind that.
    let refused = scene.trade("capped", &tight, frank, erin);
    assert!(
        matches!(
            refused,
            SubmitMatchedTradeResult::Err(TradeError::OpenInterestCapReached {
                requirement_usd: 2_530_000,
                resources_usd: 0,
            })
        ),
        "{refused:?}"
    );

    // With 253 USD in the fund the same trade is accepted.
    scene.contribute(scene.bob, 253);
    assert!(accepted(&scene.trade("capped", &tight, frank, erin)));

    // The next pass finds the requirement the trade left, and publishes it as the target.
    scene.beat();
    assert_eq!(scene.fund().target_usd, Some(2_530_000));
    assert_eq!(scene.status().domains[1].requirement_usd, 2_530_000);
}

#[test]
fn a_resting_order_the_open_interest_cap_refuses_takes_no_part_in_a_liquidation() {
    let env = TestSetup::with_icp();
    let scene = Scene::new(&env);
    // A forward capped at 11 USD: a short reserves 1 USD a contract, and the scenario of 40%
    // up loses 4 USD a contract.
    let tight = env.add_linear_series("BTC", 11_000_000, DOMAIN);
    let (grace, erin, frank) = (test_user(56), test_user(57), test_user(58));
    env.deposit_collateral(erin, "ICP", Nat::from(8 * ONE_ICP), Some(DOMAIN));
    env.deposit_collateral(frank, "ICP", Nat::from(200 * ONE_ICP), Some(DOMAIN));
    env.deposit_collateral(grace, "ICP", Nat::from(7 * ONE_ICP / 10), Some(DOMAIN));
    // Erin's 8 ICP count for 117.60 USD: 282.40 short of the 400 USD her short could lose,
    // which the 300 USD of the fund stand behind.
    scene.contribute(scene.bob, 300);
    assert!(accepted(&scene.trade("short", &tight, frank, erin)));
    // Grace offers 2 contracts at 10.05, within 1% of the mark.
    let ask = env.submit_limit_order(grace, "ask", tight.clone(), Side::Sell, 2, 10_050_000);
    assert!(accepted(&ask));

    // ICP falls to 10 USD: erin's equity is 78.40 USD, below the 80 USD of her maintenance;
    // grace holds 6.86 USD.
    scene.price_icp(1_000);
    scene.beat();

    // The step buys back the 2 contracts that restore erin's maintenance. Selling them would
    // leave grace 1.14 USD uncovered, and erin 313.60 on 98 contracts: 314.74 USD, more than the
    // 300 of the fund. The ask stays on the book, still reserving 1.90 USD, and the fund takes
    // the step over.
    let position = |user: Principal| -> i128 {
        let held: Option<Position> = env
            .clearing
            .query(
                user,
                "get_position",
                (GetPositionParams {
                    series_id: tight.clone(),
                    outcome_id: None,
                },),
            )
            .unwrap();
        held.map_or(0, |held| held.net_qty)
    };
    assert_eq!(position(erin), -98);
    assert_eq!(position(grace), 0);
    assert_eq!(position(env.clearing.canister_id()), -2);
    assert_eq!(scene.margin(grace).initial_margin_usd, 19_000);
}

/// One beat at the decided limits: a batch of 200 accounts re-margined, each with a position
/// to stress, and 20 liquidation steps, each taken over by the fund. The state is written where
/// an upgrade reads it, since 200 deposits would say nothing more.
#[test]
fn a_beat_at_its_limits_stays_within_its_instruction_budget() {
    let env = TestSetup::with_icp();
    let scene = Scene::new(&env);
    let fund = User(env.clearing.canister_id());
    let forward = scene.forward.clone();
    env.rewrite_clearing_state(|state| {
        let mut fund_account = AccountState::new(fund);
        fund_account.set_cash_balance_usd(DOMAIN, 10_000 * USD);
        state.accounts.insert(fund, fund_account);
        // Each account is long 10 contracts and reserves 100 USD. The first 20 hold 70 USD,
        // below the 80 USD of maintenance; the others hold 200 USD.
        for index in 0..REMARGIN_BATCH {
            let in_liquidation = index < LIQUIDATIONS_PER_BEAT;
            let id = u8::try_from(index % 200).unwrap();
            let user = User(Principal::from_slice(&[
                if in_liquidation { 1 } else { 2 },
                id,
                0,
            ]));
            let mut account = AccountState::new(user);
            account.set_cash_balance_usd(DOMAIN, if in_liquidation { 70 } else { 200 } * USD);
            account.set_reserved_margin_usd(DOMAIN, (100 * USD).unsigned_abs());
            state.accounts.insert(user, account);
            state.positions.push(Position {
                user,
                series_id: forward.clone(),
                outcome_id: None,
                net_qty: 10,
                reserved_margin_usd: (100 * USD).unsigned_abs(),
            });
        }
    });

    scene.beat();

    let beat = scene.status().last_beat.expect("a beat ran");
    assert_eq!(beat.remargined, u32::try_from(REMARGIN_BATCH).unwrap());
    assert_eq!(beat.steps, u32::try_from(LIQUIDATIONS_PER_BEAT).unwrap());
    // Every step closed 2 contracts with the fund.
    assert_eq!(
        scene.position(env.clearing.canister_id()),
        2 * i128::try_from(LIQUIDATIONS_PER_BEAT).unwrap()
    );
    println!(
        "instructions of one beat at its limits: {}",
        beat.instructions
    );
    assert!(
        beat.instructions < BEAT_INSTRUCTION_BUDGET,
        "{} instructions",
        beat.instructions
    );
}

#[test]
fn a_shorter_heartbeat_applies_at_once() {
    let env = TestSetup::with_icp();
    let scene = Scene::new(&env);
    scene.beat();
    let first = scene.last_beat_ns();

    // The next beat was armed a minute after the first; at 10 seconds it comes 10 seconds
    // after the change instead.
    scene.set_heartbeat(10);
    env.pic.advance_time(Duration::from_secs(11));
    for _ in 0..5 {
        env.pic.tick();
    }

    let second = scene.last_beat_ns();
    assert!(second > first, "no beat since {first}");
    assert!(second - first < 30_000_000_000, "{first} then {second}");
}
