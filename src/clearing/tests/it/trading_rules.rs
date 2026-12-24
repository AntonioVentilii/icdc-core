use candid::{Nat, Principal};
use clearing::{
    api::trade::{
        errors::TradeError,
        params::{SubmitMarketOrderParams, SubmitMatchedTradeParams},
        results::SubmitMatchedTradeResult,
    },
    types::{
        margin::Position,
        trade::{LimitOrder, OrderId, Side, TradeId},
        user::User,
    },
};
use shared::types::{
    engine::{
        Engine, EngineError, EngineId, EngineResult, EngineRole, SetEngineTradingRulesParams,
    },
    series::{AddSeriesParams, AddSeriesResult},
    BalanceDomain, DecimalValue, Description, OrderSizeRule, PayoffType, PayoutUnit, Price,
    Resolution, SeriesId, TradingRules, TradingRulesError,
};

use crate::utils::{
    pic_canister::PicCanisterTrait as _,
    test_environment::{test_user, TestSetup},
    trade_helper::{TradeHelperTrait as _, DEFAULT_TEST_EXPIRY_NS},
};

/// The rules engine `eng_0` sets: sizes 10 to 200 in steps of 10, share cost
/// floor 0.05.
fn eng_0_rules() -> TradingRules {
    TradingRules {
        order_size: Some(OrderSizeRule {
            min: 10,
            max: 200,
            step: 10,
        }),
        min_share_cost: Some(DecimalValue::new(5, 2)),
    }
}

fn set_rules(
    env: &TestSetup,
    caller: Principal,
    engine_id: &EngineId,
    trading_rules: Option<TradingRules>,
) -> EngineResult {
    env.registry
        .update(
            caller,
            "set_engine_trading_rules",
            (SetEngineTradingRulesParams {
                engine_id: engine_id.clone(),
                trading_rules,
            },),
        )
        .unwrap()
}

fn add_engine_series(env: &TestSetup, engine_id: &EngineId) -> SeriesId {
    let result: AddSeriesResult = env
        .registry
        .update(
            env.controller,
            "add_series",
            (AddSeriesParams {
                resolution: Resolution::new("Resolved per oracle at expiry"),
                underlying: "RULES".to_owned(),
                balance_domain: BalanceDomain::Settlement,
                expiry_ns: DEFAULT_TEST_EXPIRY_NS,
                start_ns: None,
                payoff_type: PayoffType::Binary,
                strike: None,
                settlement_cap: None,
                price_precision: 6,
                payout_unit: PayoutUnit::usd(),
                oracle_source: "Chainlink".to_owned(),
                title: "Rules Binary".to_owned(),
                description: Description::plain("Test"),
                outcomes: None,
                icon_url: None,
                banner_url: None,
                trading_access: vec![],
                engine_id: Some(engine_id.clone()),
                locale: None,
            },),
        )
        .unwrap();
    match result {
        AddSeriesResult::Ok(id) => id,
        AddSeriesResult::Err(e) => panic!("add_series failed: {e:?}"),
    }
}

fn is_size_refusal(result: &SubmitMatchedTradeResult) -> bool {
    matches!(
        result,
        SubmitMatchedTradeResult::Err(TradeError::OrderSizeOutOfBounds {
            min: 10,
            max: 200,
            step: 10
        })
    )
}

fn is_floor_refusal(result: &SubmitMatchedTradeResult) -> bool {
    matches!(
        result,
        SubmitMatchedTradeResult::Err(TradeError::ShareCostBelowFloor { min_share_cost })
            if *min_share_cost == DecimalValue::new(5, 2)
    )
}

fn market_order(
    env: &TestSetup,
    taker: Principal,
    trade_id: &str,
    order_id: &str,
    qty: Option<i128>,
) -> SubmitMatchedTradeResult {
    env.clearing
        .update(
            taker,
            "submit_market_order",
            (SubmitMarketOrderParams {
                trade_id: TradeId::from(trade_id.to_owned()),
                matching_order_id: OrderId::from(order_id.to_owned()),
                qty,
            },),
        )
        .unwrap()
}

fn net_qty(env: &TestSetup, user: Principal) -> i128 {
    let positions: Vec<Position> = env.clearing.query(user, "get_positions", ()).unwrap();
    positions.iter().map(|position| position.net_qty).sum()
}

#[test]
fn engine_trading_rules_are_set_by_admins_and_validated() {
    let env = TestSetup::default();
    let engine_id = env.register_engine("Rules Admin", vec![EngineRole::Creator]);

    let stranger = test_user(63);
    assert!(matches!(
        set_rules(&env, stranger, &engine_id, Some(eng_0_rules())),
        EngineResult::Err(EngineError::Unauthorized)
    ));

    let off_step = TradingRules {
        order_size: Some(OrderSizeRule {
            min: 15,
            max: 200,
            step: 10,
        }),
        min_share_cost: None,
    };
    assert!(matches!(
        set_rules(&env, env.controller, &engine_id, Some(off_step)),
        EngineResult::Err(EngineError::InvalidTradingRules(
            TradingRulesError::BoundOffStep
        ))
    ));

    assert!(matches!(
        set_rules(&env, env.controller, &engine_id, Some(eng_0_rules())),
        EngineResult::Ok
    ));
    let engine: Option<Engine> = env
        .registry
        .query(env.controller, "get_engine", (engine_id,))
        .unwrap();
    assert_eq!(engine.unwrap().trading_rules, Some(eng_0_rules()));
}

fn matched_trade(
    env: &TestSetup,
    trade_id: &str,
    series_id: &SeriesId,
    buyer: Principal,
    seller: Principal,
    qty: i128,
) -> SubmitMatchedTradeResult {
    env.clearing
        .update(
            env.controller,
            "submit_matched_trade",
            (SubmitMatchedTradeParams {
                trade_id: TradeId::from(trade_id.to_owned()),
                series_id: series_id.clone(),
                outcome_id: None,
                buyer: User(buyer),
                seller: User(seller),
                qty,
                price: Price::new(500_000, 6),
                buyer_unblock_amount: None,
                seller_unblock_amount: None,
            },),
        )
        .unwrap()
}

/// A funded maker and taker, and a series of an engine with the `eng_0` rules.
fn ruled_market() -> (TestSetup, Principal, Principal, SeriesId) {
    let env = TestSetup::with_icp();
    let maker = test_user(54);
    let taker = test_user(55);
    env.setup_vusd();
    let deposit = Nat::from(10_000_000_000_u128);
    env.deposit_collateral(
        maker,
        "ICP",
        deposit.clone(),
        Some(BalanceDomain::Settlement),
    );
    env.deposit_collateral(taker, "ICP", deposit, Some(BalanceDomain::Settlement));

    let engine_id = env.register_engine("Rules Trading", vec![EngineRole::Creator]);
    assert!(matches!(
        set_rules(&env, env.controller, &engine_id, Some(eng_0_rules())),
        EngineResult::Ok
    ));
    let series_id = add_engine_series(&env, &engine_id);
    (env, maker, taker, series_id)
}

#[test]
fn opening_orders_on_an_engine_series_follow_its_rules() {
    let (env, maker, taker, series_id) = ruled_market();

    let limit = |order_id: &str, qty: i128, price: u128| {
        env.submit_limit_order(maker, order_id, series_id.clone(), Side::Buy, qty, price)
    };
    // 10 shares at 0.50 commit 5, under the minimum of 10.
    assert!(is_size_refusal(&limit("below", 10, 500_000)));
    // 420 shares at 0.50 commit 210, over the maximum of 200.
    assert!(is_size_refusal(&limit("above", 420, 500_000)));
    // 30 shares at 0.50 commit 15, off the step of 10.
    assert!(is_size_refusal(&limit("off_step", 30, 500_000)));
    // A share at 0.04 would return 25 times its cost, over the floored 20.
    assert!(is_floor_refusal(&limit("long_shot", 250, 40_000)));
    // 20 shares at 0.50 commit 10.
    assert!(matches!(
        limit("maker", 20, 500_000),
        SubmitMatchedTradeResult::Ok(_)
    ));

    // The taker sells at the maker's price: 4 shares commit 2.
    assert!(is_size_refusal(&market_order(
        &env,
        taker,
        "small_fill",
        "maker",
        Some(4)
    )));
    assert!(matches!(
        market_order(&env, taker, "full_fill", "maker", None),
        SubmitMatchedTradeResult::Ok(_)
    ));
    assert_eq!(net_qty(&env, maker), 20);
    assert_eq!(net_qty(&env, taker), -20);
}

#[test]
fn matched_trades_check_only_the_sides_that_open_exposure() {
    let (env, maker, taker, series_id) = ruled_market();
    assert!(matches!(
        matched_trade(&env, "open", &series_id, maker, taker, 20),
        SubmitMatchedTradeResult::Ok(_)
    ));

    // Closing part of a position opens nothing, so its size is not checked: the
    // maker sells 4 of its 20 shares back to the taker, who buys back 4 of its
    // short.
    assert!(matches!(
        matched_trade(&env, "partial_close", &series_id, taker, maker, 4),
        SubmitMatchedTradeResult::Ok(_)
    ));
    assert_eq!(net_qty(&env, maker), 16);

    // A matched trade that adds to both positions is checked on both sides.
    assert!(is_size_refusal(&matched_trade(
        &env,
        "small_add",
        &series_id,
        maker,
        taker,
        4
    )));
    assert_eq!(net_qty(&env, maker), 16);
}

#[test]
fn a_resting_order_admitted_as_a_close_is_checked_when_it_would_open() {
    let (env, maker, taker, series_id) = ruled_market();
    assert!(matches!(
        matched_trade(&env, "open", &series_id, maker, taker, 20),
        SubmitMatchedTradeResult::Ok(_)
    ));

    // An exit order passes unchecked while it only reduces the maker's long:
    // selling at 0.97 costs the seller 0.03 a share, under the floor.
    assert!(matches!(
        env.submit_limit_order(maker, "exit", series_id.clone(), Side::Sell, 20, 970_000),
        SubmitMatchedTradeResult::Ok(_)
    ));
    // The maker closes the long elsewhere, so a fill of the resting exit order
    // would now open a short at that share cost.
    assert!(matches!(
        matched_trade(&env, "close_elsewhere", &series_id, taker, maker, 20),
        SubmitMatchedTradeResult::Ok(_)
    ));
    assert_eq!(net_qty(&env, maker), 0);
    assert_eq!(net_qty(&env, taker), 0);

    // The taker's side passes (10 shares at 0.97 commit 9.70, a call of 10);
    // the maker's does not, and the order stays on the book untouched.
    assert!(is_floor_refusal(&market_order(
        &env,
        taker,
        "exit_fill",
        "exit",
        Some(10)
    )));
    let orders: Vec<LimitOrder> = env.clearing.query(maker, "get_orders", ()).unwrap();
    let exit = orders
        .iter()
        .find(|order| order.order_id == OrderId::from("exit".to_owned()))
        .expect("the exit order is still resting");
    assert_eq!(exit.qty, 20);
    assert_eq!(net_qty(&env, maker), 0);
}
