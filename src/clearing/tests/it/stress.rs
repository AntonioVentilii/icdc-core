//! The stress library: scenarios and stressed periods set by the risk administrator, and the
//! stressed loss of an account's positions (`docs/plans/margin-stress-implementation.md`).

use std::fs;

use candid::{encode_args, Nat, Principal};
use clearing::api::risk::{
    errors::{RiskError, StressError},
    params::{
        AddStressScenarioParams, AddStressedPeriodParams, GetStressLossesParams, MoneyMarketRate,
        SignedDecimalValue, StressEntryParams,
    },
    results::{
        PendingActionKindView, PendingActionsResult, PortfolioStressView, RiskChangeResult,
        RiskChangeView, RiskIdResult, RiskUnitResult, StressDirectionView, StressLibraryResult,
        StressLossesResult, StressVolatilityView, UnderlyingStressLibraryView,
        UnderlyingStressLossView, UnderlyingStressResult,
    },
};
use shared::types::{BalanceDomain, DecimalValue, SeriesId};

use crate::{
    prices::{accepted, trade, Prices},
    utils::{
        assertions::assert_unauthorized,
        pic_canister::PicCanister,
        test_environment::{test_user, TestSetup},
        trade_helper::TradeHelperTrait as _,
        PicCanisterTrait,
    },
};

const NS_PER_DAY: u64 = 86_400 * 1_000_000_000;
/// `10^12`: the scale of every figure a stressed loss carries.
const SCALE: u128 = 1_000_000_000_000;
/// The index of the tests: 10 USD per BTC, so prices fit the cap of the test `Linear` series.
const SPOT: u64 = 10;
/// 12 March 2020, in days since the Unix epoch.
const BLACK_THURSDAY: u32 = 18_333;
/// Days of synthetic history, which ends 60 days before the day it is loaded.
const HISTORY_DAYS: u32 = 40;

struct Stress<'a> {
    prices: Prices<'a>,
}

impl<'a> Stress<'a> {
    /// BTC with an index at 10 USD and no carry, so a forward is marked at 10 USD.
    fn new(env: &'a TestSetup) -> Self {
        let prices = Prices::new(env, SPOT);
        assert!(matches!(
            prices.configure(),
            RiskChangeResult::Ok(RiskChangeView::Applied)
        ));
        prices.round();
        for currency in ["USD", "BTC"] {
            assert!(matches!(
                prices.risk.update::<RiskChangeResult>(
                    prices.admin,
                    "set_money_market_rate",
                    MoneyMarketRate {
                        currency: currency.to_owned(),
                        rate: SignedDecimalValue {
                            value: 0,
                            decimals: 2,
                        },
                    },
                ),
                RiskChangeResult::Ok(RiskChangeView::Applied)
            ));
        }
        Self { prices }
    }

    fn env(&self) -> &TestSetup {
        self.prices.risk.env
    }

    fn today(&self) -> u32 {
        u32::try_from(self.env().pic.get_time().as_nanos_since_unix_epoch() / NS_PER_DAY).unwrap()
    }

    /// A scenario of `price_move` percent either way, with volatility half as much again.
    fn scenario(price_move: u128) -> AddStressScenarioParams {
        AddStressScenarioParams {
            underlying: "btc".to_owned(),
            label: "BTC, 12 March 2020".to_owned(),
            date: BLACK_THURSDAY,
            price_move: DecimalValue::new(price_move, 2),
            volatility_shock: DecimalValue::new(50, 2),
        }
    }

    fn add_scenario(&self, caller: Principal, price_move: u128) -> RiskIdResult {
        self.prices
            .risk
            .update(caller, "add_stress_scenario", Self::scenario(price_move))
    }

    fn add_period(&self, from_date: u32, to_date: u32) -> RiskIdResult {
        self.prices.risk.update(
            self.prices.admin,
            "add_stressed_period",
            AddStressedPeriodParams {
                underlying: "BTC".to_owned(),
                label: "A stressed week".to_owned(),
                from_date,
                to_date,
            },
        )
    }

    fn propose_removal(&self, method: &str, id: u64) -> RiskIdResult {
        self.prices.risk.update(
            self.prices.admin,
            method,
            StressEntryParams {
                underlying: "BTC".to_owned(),
                id,
            },
        )
    }

    /// The library of BTC, read by anyone.
    fn library(&self) -> UnderlyingStressLibraryView {
        let StressLibraryResult::Ok(library) = self
            .env()
            .clearing
            .query(Principal::anonymous(), "get_stress_library", ())
            .unwrap()
        else {
            panic!("get_stress_library failed");
        };
        library
            .into_iter()
            .find(|entry| entry.underlying == "BTC")
            .unwrap()
    }

    fn losses(&self, caller: Principal) -> PortfolioStressView {
        let StressLossesResult::Ok(losses) = self
            .env()
            .clearing
            .query(
                caller,
                "get_stress_losses",
                (GetStressLossesParams {
                    domain: BalanceDomain::Settlement,
                },),
            )
            .unwrap()
        else {
            panic!("get_stress_losses failed");
        };
        losses
    }

    fn pending_removals(&self) -> Vec<PendingActionKindView> {
        let PendingActionsResult::Ok(pending) = self
            .env()
            .clearing
            .query(self.env().user, "list_pending_actions", ())
            .unwrap()
        else {
            panic!("list_pending_actions failed");
        };
        pending
            .into_iter()
            .map(|p| p.action)
            .filter(|action| {
                matches!(
                    action,
                    PendingActionKindView::RemoveStressScenario { .. }
                        | PendingActionKindView::RemoveStressedPeriod { .. }
                )
            })
            .collect()
    }

    fn upgrade(&self) {
        let env = self.env();
        let wasm = fs::read(PicCanister::cargo_wasm_path("clearing")).unwrap();
        env.pic
            .upgrade_canister(
                env.clearing.canister_id(),
                wasm,
                encode_args(()).unwrap(),
                Some(env.controller),
            )
            .unwrap();
    }
}

fn id_of(result: RiskIdResult) -> u64 {
    match result {
        RiskIdResult::Ok(id) => id,
        RiskIdResult::Err(error) => panic!("expected an id, got {error:?}"),
    }
}

fn dollars(n: u128) -> DecimalValue {
    DecimalValue::new(n * SCALE, 12)
}

fn btc_losses(losses: &PortfolioStressView) -> &UnderlyingStressLossView {
    assert_eq!(losses.underlyings.len(), 1);
    assert_eq!(losses.underlyings[0].underlying, "BTC");
    match &losses.underlyings[0].stress {
        UnderlyingStressResult::Ok(stressed) => stressed,
        UnderlyingStressResult::Err(error) => panic!("no stressed loss: {error:?}"),
    }
}

fn has_no_scenarios(losses: &PortfolioStressView) -> bool {
    losses.loss_usd.is_none()
        && matches!(
            &losses.underlyings[..],
            [entry] if matches!(
                &entry.stress,
                UnderlyingStressResult::Err(StressError::NoScenarios(underlying)) if underlying == "BTC"
            )
        )
}

/// Opens 4 contracts of a BTC forward between `long` and `short`.
fn open_forward(env: &TestSetup, long: Principal, short: Principal) -> SeriesId {
    for user in [long, short] {
        env.deposit_collateral(
            user,
            "ICP",
            Nat::from(100_000_000_000_u128),
            Some(BalanceDomain::Settlement),
        );
    }
    let forward = env.add_linear_series("BTC", 20_000_000, BalanceDomain::Settlement);
    assert!(accepted(&trade(env, "open", &forward, long, short, 4)));
    forward
}

/// Only a risk administrator adds to the library, within the bounds; what is added applies at
/// once and anyone reads it.
fn the_library_is_set_by_the_risk_administrator(stress: &Stress<'_>) -> u64 {
    let env = stress.env();
    let outsider = test_user(70);
    for caller in [outsider, env.controller] {
        assert_unauthorized(&env.clearing.update::<RiskIdResult, _>(
            caller,
            "add_stress_scenario",
            (Stress::scenario(40),),
        ));
    }
    assert!(matches!(
        stress.add_scenario(stress.prices.admin, 96),
        RiskIdResult::Err(RiskError::OutOfBounds { parameter, .. }) if parameter == "price_move"
    ));
    assert!(stress.library().scenarios.is_empty());

    let scenario_id = id_of(stress.add_scenario(stress.prices.admin, 40));
    let library = stress.library();
    assert_eq!(library.scenarios.len(), 1);
    let scenario = &library.scenarios[0];
    assert_eq!(scenario.id, scenario_id);
    assert_eq!(scenario.label, "BTC, 12 March 2020");
    assert_eq!(scenario.date, BLACK_THURSDAY);
    assert_eq!(scenario.price_move, DecimalValue::new(40 * SCALE / 100, 12));
    assert_eq!(
        scenario.volatility_shock,
        DecimalValue::new(50 * SCALE / 100, 12)
    );
    scenario_id
}

/// A stressed period applies at once, cannot overlap another, and reports how much of it the
/// active history holds. Returns its id.
fn a_stressed_period_reports_its_history(stress: &Stress<'_>) -> u64 {
    let admin = stress.prices.admin;
    // The synthetic history ends 60 days before the day it is loaded.
    let first = stress.today() - HISTORY_DAYS - 60;
    let period_id = id_of(stress.add_period(first + 10, first + 14));
    assert!(matches!(
        stress.add_period(first + 14, first + 20),
        RiskIdResult::Err(RiskError::InvalidParameter { parameter, .. }) if parameter == "period"
    ));
    assert!(matches!(
        stress.add_period(stress.today(), stress.today() + 1),
        RiskIdResult::Err(RiskError::InvalidParameter { parameter, .. }) if parameter == "to_date"
    ));
    let library = stress.library();
    assert_eq!(library.periods.len(), 1);
    assert_eq!(library.periods[0].period.id, period_id);
    assert_eq!(library.periods[0].history_points, 0, "no history yet");

    stress.prices.risk.backfill_days(admin, HISTORY_DAYS);
    let covered = &stress.library().periods[0];
    assert_eq!(
        (covered.period.from_date, covered.period.to_date),
        (first + 10, first + 14)
    );
    assert_eq!(covered.history_points, 5);
    period_id
}

/// A removal waits behind the timelock, shows what leaves, and the entry counts until it runs.
fn entries_leave_through_the_timelock(
    stress: &Stress<'_>,
    scenario_id: u64,
    period_id: u64,
    holder: Principal,
) {
    let admin = stress.prices.admin;
    assert!(matches!(
        stress.propose_removal("propose_stress_scenario_removal", scenario_id + 100),
        RiskIdResult::Err(RiskError::StressEntryNotFound(_))
    ));
    assert_unauthorized(&stress.env().clearing.update::<RiskIdResult, _>(
        test_user(70),
        "propose_stress_scenario_removal",
        (StressEntryParams {
            underlying: "BTC".to_owned(),
            id: scenario_id,
        },),
    ));
    let scenario_removal =
        id_of(stress.propose_removal("propose_stress_scenario_removal", scenario_id));
    let period_removal =
        id_of(stress.propose_removal("propose_stressed_period_removal", period_id));
    let pending = stress.pending_removals();
    assert_eq!(pending.len(), 2);
    assert!(pending.iter().any(|action| matches!(
        action,
        PendingActionKindView::RemoveStressScenario { underlying, scenario }
            if underlying == "BTC" && scenario.id == scenario_id
    )));
    assert!(pending.iter().any(|action| matches!(
        action,
        PendingActionKindView::RemoveStressedPeriod { underlying, period }
            if underlying == "BTC" && period.id == period_id
    )));
    assert!(matches!(
        stress.prices.risk.execute(admin, scenario_removal),
        RiskUnitResult::Err(RiskError::TimelockNotExpired { .. })
    ));
    assert_eq!(
        stress.losses(holder).loss_usd,
        Some(dollars(16)),
        "the scenario counts while its removal waits"
    );

    stress.prices.risk.pass_timelock();
    for action in [scenario_removal, period_removal] {
        assert!(matches!(
            stress.prices.risk.execute(admin, action),
            RiskUnitResult::Ok
        ));
    }
    let library = stress.library();
    assert!(library.scenarios.is_empty() && library.periods.is_empty());
    assert!(stress.pending_removals().is_empty());
    assert!(
        has_no_scenarios(&stress.losses(holder)),
        "without a scenario the position has no stressed loss, not a loss of zero"
    );
}

/// The library is set and read through the endpoints, the stressed loss of an account follows
/// its positions and the scenarios, and all of it survives an upgrade.
#[test]
fn the_stress_library_gives_each_account_its_stressed_loss() {
    let env = TestSetup::with_icp();
    env.setup_vusd();
    let stress = Stress::new(&env);
    let (long, short, bystander) = (test_user(54), test_user(55), test_user(56));
    open_forward(&env, long, short);

    assert_unauthorized(&env.clearing.query::<StressLossesResult, _>(
        Principal::anonymous(),
        "get_stress_losses",
        (GetStressLossesParams {
            domain: BalanceDomain::Settlement,
        },),
    ));
    assert!(
        has_no_scenarios(&stress.losses(long)),
        "a position on an underlying without scenarios answers with the reason"
    );
    let nothing = stress.losses(bystander);
    assert!(nothing.underlyings.is_empty());
    assert_eq!(nothing.loss_usd, Some(dollars(0)));

    let scenario_id = the_library_is_set_by_the_risk_administrator(&stress);
    let period_id = a_stressed_period_reports_its_history(&stress);
    // The timelock of the backfill left the index stale; a round brings it back.
    stress.prices.round();

    // 4 contracts marked at 10 USD, 40% either way: 16 USD.
    let held = stress.losses(long);
    assert_eq!(held.loss_usd, Some(dollars(16)));
    let btc = btc_losses(&held);
    assert_eq!(btc.loss_usd, dollars(16));
    assert!(btc.expired.is_empty());
    let cases: Vec<_> = btc
        .cases
        .iter()
        .map(|case| {
            assert_eq!(case.scenario_id, scenario_id);
            assert_eq!(case.pnl_usd.decimals, 12);
            (case.direction, case.volatility, case.pnl_usd.value)
        })
        .collect();
    let sixteen = i128::try_from(16 * SCALE).unwrap();
    assert_eq!(
        cases,
        [
            (
                StressDirectionView::Down,
                StressVolatilityView::Unchanged,
                -sixteen
            ),
            (
                StressDirectionView::Down,
                StressVolatilityView::Up,
                -sixteen
            ),
            (
                StressDirectionView::Up,
                StressVolatilityView::Unchanged,
                sixteen
            ),
            (StressDirectionView::Up, StressVolatilityView::Up, sixteen),
        ]
    );
    // The seller loses the same when the price rises.
    let sold = stress.losses(short);
    assert_eq!(sold.loss_usd, Some(dollars(16)));
    assert_eq!(btc_losses(&sold).cases[2].pnl_usd.value, -sixteen);
    // The position sits in the Settlement domain only.
    let StressLossesResult::Ok(elsewhere) = env
        .clearing
        .query(
            long,
            "get_stress_losses",
            (GetStressLossesParams {
                domain: BalanceDomain::Playground,
            },),
        )
        .unwrap()
    else {
        panic!("get_stress_losses failed");
    };
    assert!(elsewhere.underlyings.is_empty());

    // A harsher scenario applies at once and sets the loss: 60% of 40 USD.
    let harsher = id_of(stress.add_scenario(stress.prices.admin, 60));
    let held = stress.losses(long);
    assert_eq!(held.loss_usd, Some(dollars(24)));
    assert_eq!(btc_losses(&held).cases.len(), 8);

    stress.upgrade();
    let library = stress.library();
    assert_eq!(
        library.scenarios.iter().map(|s| s.id).collect::<Vec<_>>(),
        [scenario_id, harsher]
    );
    assert_eq!(library.periods[0].period.id, period_id);
    assert_eq!(library.periods[0].history_points, 5);
    assert_eq!(stress.losses(long).loss_usd, Some(dollars(24)));

    // Without the harsher scenario the loss is back to 16 USD; then the rest leaves.
    let removal = id_of(stress.propose_removal("propose_stress_scenario_removal", harsher));
    stress.prices.risk.pass_timelock();
    assert!(matches!(
        stress.prices.risk.execute(stress.prices.admin, removal),
        RiskUnitResult::Ok
    ));
    entries_leave_through_the_timelock(&stress, scenario_id, period_id, long);
}
