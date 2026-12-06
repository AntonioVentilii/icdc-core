//! Marks of `Linear` and option series, on an index fed by DFINITY's mock of the Exchange Rate
//! Canister (phase 3 plan, sections 3 to 8).

use core::slice;
use std::fs;

use candid::{decode_one, encode_args, encode_one, Nat, Principal};
use clearing::{
    api::{
        risk::{
            errors::MarkError,
            params::{GetMarksParams, MoneyMarketRate, SetMarkParamsParams, SignedDecimalValue},
            results::{
                MarkDetailView, MarkResult, MarkSettingsResult, MarkSettingsView, MarkSourceView,
                MarkView, MarksResult, PendingActionKindView, PendingActionsResult,
                RiskChangeResult, RiskChangeView, RiskUnitResult,
            },
        },
        trade::results::SubmitMatchedTradeResult,
    },
    types::trade::Side,
};
use shared::types::{
    AddSeriesParams, AddSeriesResult, BalanceDomain, DecimalValue, Description, PayoffType,
    PayoutUnit, Price, Resolution, SeriesId,
};

use crate::{
    prices::Prices,
    utils::{
        pic_canister::PicCanister,
        test_environment::{test_user, TestSetup},
        trade_helper::TradeHelperTrait as _,
        PicCanisterTrait,
    },
};

const NS_PER_DAY: u64 = 86_400 * 1_000_000_000;
const YEAR_NS: u128 = 365 * 86_400 * 1_000_000_000;
/// `10^12`: the scale of every figure a mark carries.
const SCALE: u128 = 1_000_000_000_000;
/// The index of the tests: 10 USD per BTC, so prices fit the cap of the test `Linear` series.
const SPOT: u64 = 10;
/// Expiry of the series `add_linear_series` registers.
const LINEAR_EXPIRY_NS: u128 = 2_000_000_000_000_000_000;

fn percent(n: i128) -> SignedDecimalValue {
    SignedDecimalValue {
        value: n,
        decimals: 2,
    }
}

struct Marks<'a> {
    prices: Prices<'a>,
}

impl<'a> Marks<'a> {
    /// BTC with an index at 10 USD that has had its first value.
    fn new(env: &'a TestSetup) -> Self {
        let prices = Prices::new(env, SPOT);
        assert!(matches!(
            prices.configure(),
            RiskChangeResult::Ok(RiskChangeView::Applied)
        ));
        prices.round();
        Self { prices }
    }

    fn env(&self) -> &TestSetup {
        self.prices.risk.env
    }

    fn set_rate(
        &self,
        caller: Principal,
        currency: &str,
        rate: SignedDecimalValue,
    ) -> RiskChangeResult {
        self.prices.risk.update(
            caller,
            "set_money_market_rate",
            MoneyMarketRate {
                currency: currency.to_owned(),
                rate,
            },
        )
    }

    /// The default mark parameters with another impact notional.
    fn set_impact_notional(&self, dollars: u128) -> RiskChangeResult {
        self.prices.risk.update(
            self.prices.admin,
            "set_mark_params",
            SetMarkParamsParams {
                underlying: "BTC".to_owned(),
                mark_band: DecimalValue::new(1, 2),
                iv_band: DecimalValue::new(25, 2),
                impact_notional_usd: DecimalValue::new(dollars, 0),
                basis_time_constant_ns: 3_600 * 1_000_000_000,
            },
        )
    }

    /// Lets the timelock pass and executes a pending change, then brings the index back to life.
    fn execute_after_timelock(&self, changes: &[RiskChangeResult]) {
        self.prices.risk.pass_timelock();
        for change in changes {
            let RiskChangeResult::Ok(RiskChangeView::Pending { action_id, .. }) = change else {
                panic!("expected a pending change, got {change:?}");
            };
            assert!(matches!(
                self.prices.risk.execute(self.prices.admin, *action_id),
                RiskUnitResult::Ok
            ));
        }
        self.prices.round();
    }

    fn settings(&self) -> MarkSettingsView {
        let MarkSettingsResult::Ok(settings) = self
            .env()
            .clearing
            .query(self.env().user, "get_mark_params", ())
            .unwrap()
        else {
            panic!("get_mark_params failed");
        };
        settings
    }

    fn rate(&self, currency: &str) -> Option<SignedDecimalValue> {
        self.settings()
            .rates
            .into_iter()
            .find(|r| r.currency == currency)
            .map(|r| r.rate)
    }

    fn impact_notional(&self) -> DecimalValue {
        self.settings()
            .underlyings
            .into_iter()
            .find(|u| u.underlying == "BTC")
            .unwrap()
            .params
            .impact_notional_usd
    }

    fn marks(&self, series_ids: &[SeriesId]) -> Vec<MarkResult> {
        let MarksResult::Ok(marks) = self
            .env()
            .clearing
            .query(
                self.env().user,
                "get_marks",
                (GetMarksParams {
                    series: series_ids.to_vec(),
                },),
            )
            .unwrap()
        else {
            panic!("get_marks failed");
        };
        assert_eq!(
            marks
                .iter()
                .map(|m| m.series_id.clone())
                .collect::<Vec<_>>(),
            series_ids,
            "one entry per series, in order"
        );
        marks.into_iter().map(|m| m.mark).collect()
    }

    fn mark(&self, series_id: &SeriesId) -> MarkView {
        match self.marks(slice::from_ref(series_id)).remove(0) {
            MarkResult::Ok(mark) => *mark,
            MarkResult::Err(error) => panic!("no mark: {error:?}"),
        }
    }

    fn now_ns(&self) -> u128 {
        u128::from(self.env().pic.get_time().as_nanos_since_unix_epoch())
    }
}

fn accepted(result: &SubmitMatchedTradeResult) -> bool {
    matches!(result, SubmitMatchedTradeResult::Ok(_))
}

/// A price with 12 decimals as an order price with 6.
fn order_price(price: &DecimalValue) -> u128 {
    assert_eq!(price.decimals, 12);
    price.value / 1_000_000
}

fn linear_detail(mark: &MarkView) -> (u128, i128) {
    let MarkDetailView::Linear {
        liquidation_mark,
        basis_average,
    } = &mark.detail
    else {
        panic!("not a Linear mark: {mark:?}");
    };
    (liquidation_mark.value, basis_average.value)
}

fn fund(env: &TestSetup, users: &[Principal]) {
    for user in users {
        env.deposit_collateral(
            *user,
            "ICP",
            Nat::from(100_000_000_000_u128),
            Some(BalanceDomain::Settlement),
        );
    }
}

/// Rates: the first applies, a later change waits; an outsider sets nothing. Returns the pending
/// change of the USD rate from 4% to 5%.
fn rates_are_set_then_changed_through_the_timelock(marks: &Marks<'_>) -> RiskChangeResult {
    let admin = marks.prices.admin;
    let outsider = test_user(70);
    assert!(
        marks
            .env()
            .clearing
            .update::<RiskChangeResult, _>(
                outsider,
                "set_money_market_rate",
                (MoneyMarketRate {
                    currency: "USD".to_owned(),
                    rate: percent(4),
                },),
            )
            .is_err(),
        "only a risk administrator sets a rate"
    );
    assert!(matches!(
        marks.set_rate(admin, "usd", percent(4)),
        RiskChangeResult::Ok(RiskChangeView::Applied)
    ));
    assert!(matches!(
        marks.set_rate(admin, "BTC", percent(0)),
        RiskChangeResult::Ok(RiskChangeView::Applied)
    ));
    let change = marks.set_rate(admin, "USD", percent(5));
    assert!(matches!(
        change,
        RiskChangeResult::Ok(RiskChangeView::Pending { .. })
    ));
    assert_eq!(marks.rate("USD").unwrap().value, 40_000_000_000);

    let PendingActionsResult::Ok(pending) = marks
        .env()
        .clearing
        .query(marks.env().user, "list_pending_actions", ())
        .unwrap()
    else {
        panic!("list_pending_actions failed");
    };
    assert!(pending.iter().any(|p| matches!(
        &p.action,
        PendingActionKindView::ChangeMoneyMarketRate { currency, from, to }
            if currency == "USD" && from.value == 40_000_000_000 && to.value == 50_000_000_000
    )));
    change
}

/// The forward is the index carried at the difference of the rates over the time to expiry.
fn the_model_mark_carries_the_index(marks: &Marks<'_>, forward_series: &SeriesId) -> MarkView {
    let mark = marks.mark(forward_series);
    assert_eq!(mark.index, DecimalValue::new(u128::from(SPOT) * SCALE, 12));
    assert!(!mark.index_stale);
    // 10 x (1 + 5% x years), to a millionth of a dollar: the query's clock is the canister's.
    let years_scaled = (LINEAR_EXPIRY_NS - marks.now_ns()) * SCALE / YEAR_NS;
    let expected = u128::from(SPOT) * (SCALE + years_scaled * 5 / 100);
    assert!(
        mark.forward.value.abs_diff(expected) < 1_000_000,
        "forward {} against {expected}",
        mark.forward.value
    );
    assert_eq!(mark.mark, mark.forward);
    assert_eq!(mark.source, MarkSourceView::Model);
    assert_eq!(linear_detail(&mark), (mark.forward.value, 0));
    mark
}

/// Rates and parameters set through the timelock, a `Linear` mark that carries the index, moves
/// to the book inside the band and feeds the average of the basis over index rounds; all of it
/// survives an upgrade.
#[test]
fn a_linear_mark_follows_the_index_the_carry_and_the_book() {
    let env = TestSetup::with_icp();
    env.setup_vusd();
    let marks = Marks::new(&env);
    let (maker, taker) = (test_user(54), test_user(55));
    fund(&env, &[maker, taker]);

    let forward_series = env.add_linear_series("BTC", 20_000_000, BalanceDomain::Settlement);
    let unknown = SeriesId::from("no-such-series".to_owned());
    // The clearing learns a series from its first order: one far from the market, too small to
    // count as a quote.
    assert!(accepted(&env.submit_limit_order(
        maker,
        "register",
        forward_series.clone(),
        Side::Buy,
        1,
        1_000_000,
    )));
    assert!(matches!(
        marks.marks(slice::from_ref(&forward_series)).remove(0),
        MarkResult::Err(MarkError::RateNotSet(currency)) if currency == "USD"
    ));

    let rate_change = rates_are_set_then_changed_through_the_timelock(&marks);
    // Asking less size of the book is a loosening: it waits too.
    let params_change = marks.set_impact_notional(100);
    assert_eq!(marks.impact_notional().value, 10_000 * SCALE);
    marks.execute_after_timelock(&[rate_change, params_change]);
    assert_eq!(marks.rate("USD").unwrap().value, 50_000_000_000);
    assert_eq!(marks.impact_notional().value, 100 * SCALE);

    let model = the_model_mark_carries_the_index(&marks, &forward_series);
    let mixed = marks.marks(&[unknown, forward_series.clone()]);
    assert!(matches!(
        mixed[0],
        MarkResult::Err(MarkError::UnknownSeries)
    ));
    assert!(matches!(mixed[1], MarkResult::Ok(_)));

    let after_three =
        the_book_moves_the_mark_and_feeds_the_average(&marks, &forward_series, &model);
    marks_survive_an_upgrade(&marks, &forward_series, after_three);
}

/// A liquid book sets the mark inside the band at once and the average of the basis over index
/// rounds. Returns the average after three rounds.
fn the_book_moves_the_mark_and_feeds_the_average(
    marks: &Marks<'_>,
    forward_series: &SeriesId,
    model: &MarkView,
) -> i128 {
    let env = marks.env();
    let (maker, taker) = (test_user(54), test_user(55));
    // A book 0.5% above the model, 0.2% wide, with 10 units a side: over 100 USD each.
    let forward = order_price(&model.forward);
    let (bid, ask) = (forward * 1_004 / 1_000, forward * 1_006 / 1_000);
    assert!(accepted(&env.submit_limit_order(
        maker,
        "bid",
        forward_series.clone(),
        Side::Buy,
        10,
        bid
    )));
    assert!(accepted(&env.submit_limit_order(
        taker,
        "ask",
        forward_series.clone(),
        Side::Sell,
        10,
        ask
    )));
    let on_book = marks.mark(forward_series);
    assert_eq!(on_book.source, MarkSourceView::Book);
    assert_eq!(order_price(on_book.impact_bid.as_ref().unwrap()), bid);
    assert_eq!(order_price(on_book.impact_ask.as_ref().unwrap()), ask);
    assert!(order_price(&on_book.mark).abs_diff(u128::midpoint(bid, ask)) <= 1);
    assert_eq!(
        linear_detail(&on_book).1,
        0,
        "the first quote does not move the average at once"
    );

    // Index rounds carry the basis into the average, a little each minute.
    marks.prices.round();
    marks.prices.round();
    let (_, after_two) = linear_detail(&marks.mark(forward_series));
    marks.prices.round();
    let averaged = marks.mark(forward_series);
    let (liquidation_mark, after_three) = linear_detail(&averaged);
    assert!(after_two > 0 && after_three > after_two);
    assert!(after_three < 5_000_000_000, "below the 0.5% observed");
    assert!(liquidation_mark > averaged.forward.value && liquidation_mark < averaged.mark.value);

    after_three
}

/// Rates, parameters and the average survive an upgrade, and the timer it restarts keeps the
/// average moving.
fn marks_survive_an_upgrade(marks: &Marks<'_>, forward_series: &SeriesId, after_three: i128) {
    let env = marks.env();
    let wasm = fs::read(PicCanister::cargo_wasm_path("clearing")).unwrap();
    env.pic
        .upgrade_canister(
            env.clearing.canister_id(),
            wasm,
            encode_args(()).unwrap(),
            Some(env.controller),
        )
        .unwrap();
    assert_eq!(marks.rate("USD").unwrap().value, 50_000_000_000);
    assert_eq!(marks.rate("BTC").unwrap().value, 0);
    assert_eq!(marks.impact_notional().value, 100 * SCALE);
    let (_, after_upgrade) = linear_detail(&marks.mark(forward_series));
    assert_eq!(after_upgrade, after_three);
    // The timer the upgrade restarted keeps the average moving.
    marks.prices.round();
    assert!(linear_detail(&marks.mark(forward_series)).1 > after_three);
}

fn add_call(env: &TestSetup, strike_dollars: u128, expiry_ns: u64) -> SeriesId {
    let params = AddSeriesParams {
        resolution: Resolution::new("Settles to oracle spot at expiry"),
        underlying: "BTC".to_owned(),
        balance_domain: BalanceDomain::Settlement,
        expiry_ns,
        start_ns: None,
        payoff_type: PayoffType::Call,
        strike: Some(Price::new(strike_dollars * 1_000_000, 6)),
        settlement_cap: None,
        price_precision: 6,
        payout_unit: PayoutUnit::usd(),
        oracle_source: "Chainlink".to_owned(),
        title: "BTC Call".to_owned(),
        description: Description::plain("Test"),
        outcomes: None,
        icon_url: None,
        banner_url: None,
        trading_access: vec![],
        engine_id: None,
        locale: None,
    };
    let bytes = env
        .pic
        .update_call(
            env.registry.canister_id(),
            env.controller,
            "add_series",
            encode_one(params).unwrap(),
        )
        .unwrap();
    let AddSeriesResult::Ok(series_id) = decode_one(&bytes).unwrap() else {
        panic!("add_series failed");
    };
    env.pic.tick();
    series_id
}

/// A call has no mark while the volatility is provisional, and a Black-76 mark on the model
/// volatility once the history gives a floor.
#[test]
fn an_option_is_marked_on_the_model_volatility() {
    let env = TestSetup::with_icp();
    env.setup_vusd();
    let marks = Marks::new(&env);
    let admin = marks.prices.admin;
    let buyer = test_user(54);
    fund(&env, &[buyer]);
    for currency in ["USD", "BTC"] {
        assert!(matches!(
            marks.set_rate(admin, currency, percent(0)),
            RiskChangeResult::Ok(RiskChangeView::Applied)
        ));
    }

    let expiry_ns = env.pic.get_time().as_nanos_since_unix_epoch() + 40 * NS_PER_DAY;
    let call = add_call(&env, 10, expiry_ns);
    assert!(accepted(&env.submit_limit_order(
        buyer,
        "register",
        call.clone(),
        Side::Buy,
        1,
        10_000
    )));
    assert!(matches!(
        marks.marks(slice::from_ref(&call)).remove(0),
        MarkResult::Err(MarkError::VolatilityUnavailable(underlying)) if underlying == "BTC"
    ));

    // 300 days of history: more than the 250 returns the floor needs.
    marks.prices.risk.backfill_days(admin, 300);
    marks.prices.round();
    let mark = marks.mark(&call);
    assert_eq!(mark.source, MarkSourceView::Model);
    assert_eq!(
        mark.forward,
        DecimalValue::new(u128::from(SPOT) * SCALE, 12)
    );
    let MarkDetailView::Option {
        volatility,
        volatility_time,
        discount,
    } = &mark.detail
    else {
        panic!("not an option mark: {mark:?}");
    };
    assert_eq!(discount.value, SCALE, "no rate, no discount");
    // Alternating 1% moves: a daily volatility of about 1%.
    assert!(volatility.value.abs_diff(SCALE / 100) < SCALE / 1_000);
    // About 38 days are left, each of weight 1.
    assert!(volatility_time.value > 37 * SCALE && volatility_time.value < 38 * SCALE);
    // At the money, the value is about 0.4 x forward x volatility x sqrt(time): 0.245.
    assert!(
        mark.mark.value > 230_000_000_000 && mark.mark.value < 260_000_000_000,
        "call marked at {}",
        mark.mark.value
    );
}
