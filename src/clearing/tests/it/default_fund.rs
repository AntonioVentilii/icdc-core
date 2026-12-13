//! The default fund and the default waterfall (`docs/risk/margin-model.md`, section 10.5): a
//! settlement that leaves an account with negative equity, a contribution, the fund's
//! parameters, a series nobody traded, the fund's account as a party, and the upgrade that
//! moves the insurance fund into it.

use core::mem;

use candid::{Nat, Principal};
use clearing::{
    api::{
        account::results::GetAccountStateResult,
        admin::{
            errors::ReassignAccountError,
            params::{ReassignAccountParams, UpdateAssetMetricsParams},
            results::{GetFundsResult, ReassignAccountResult},
        },
        risk::{
            params::{
                BalanceDomainParams, ContributeToDefaultFundParams, ListWaterfallRecordsParams,
                SetDefaultFundParamsParams,
            },
            results::{
                ContributeToDefaultFundResult, DefaultFundResult, DefaultFundView,
                RiskChangeResult, RiskChangeView, RiskUnitResult, WaterfallRecordView,
            },
        },
        settlement::{
            errors::SettlementError, params::SettleSeriesParams, results::SettleSeriesResult,
        },
        trade::{
            errors::TradeError, params::SubmitMatchedTradeParams, results::SubmitMatchedTradeResult,
        },
    },
    risk::{default_fund::WaterfallCause, waterfall::ContributionError},
    types::{
        errors::CommonError,
        event::{Event, EventType},
        plans::{PlanStatus, SettlementStatusView},
        trade::TradeId,
    },
};
use shared::types::{
    AssetMetrics, BalanceDomain, DecimalValue, Price, Series, SeriesId, SettlementInput,
};

use crate::{
    risk::Risk,
    utils::{
        balances::settlement_equity,
        constants::VUSD_ASSET_ID,
        pic_canister::PicCanisterTrait as _,
        test_environment::{test_user, TestSetup},
        trade_helper::TradeHelperTrait as _,
    },
};

const DOMAIN: BalanceDomain = BalanceDomain::Settlement;
const ONE_ICP: u128 = 100_000_000;

/// A binary series on which the loser bought 10 contracts at 0.60 USD from the winner: the long
/// reserves 6 USD and the short 4 USD. The loser holds 1 ICP, which at the fixture's 15 USD less
/// its 2% haircut counts for 14.70 USD.
struct Scene {
    env: TestSetup,
    loser: Principal,
    winner: Principal,
    series: SeriesId,
}

impl Scene {
    fn new() -> Self {
        let env = TestSetup::with_icp();
        env.setup_vusd();
        let (loser, winner) = (test_user(54), test_user(55));
        env.deposit_collateral(loser, "ICP", Nat::from(ONE_ICP), Some(DOMAIN));
        env.deposit_collateral(winner, "ICP", Nat::from(10 * ONE_ICP), Some(DOMAIN));
        let series = env.add_binary_series("BTC-USD", 1_000_000, DOMAIN);
        let scene = Self {
            env,
            loser,
            winner,
            series,
        };
        let traded = scene.matched_trade(loser, winner);
        assert!(
            matches!(traded, SubmitMatchedTradeResult::Ok(_)),
            "{traded:?}"
        );
        scene
    }

    fn matched_trade(&self, buyer: Principal, seller: Principal) -> SubmitMatchedTradeResult {
        self.env
            .clearing
            .update(
                self.env.controller,
                "submit_matched_trade",
                (SubmitMatchedTradeParams {
                    trade_id: TradeId::from(format!("trade-{buyer}-{seller}")),
                    series_id: self.series.clone(),
                    outcome_id: None,
                    buyer: buyer.into(),
                    seller: seller.into(),
                    qty: 10,
                    price: Price::new(600_000, 6),
                    buyer_unblock_amount: None,
                    seller_unblock_amount: None,
                },),
            )
            .unwrap()
    }

    /// Prices ICP at `usd` whole dollars, keeping the fixture's 2% haircut: at 2 USD the
    /// loser's ICP counts for 1.96 USD.
    fn price_icp(&self, usd: u128) {
        self.env
            .clearing
            .update::<(), _>(
                self.env.controller,
                "update_asset_metrics",
                (UpdateAssetMetricsParams {
                    asset_id: "ICP".to_owned(),
                    metrics: AssetMetrics {
                        price_usd: DecimalValue::new(usd, 0),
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

    fn settle(&self, series: &SeriesId, caller: Principal) -> SettleSeriesResult {
        let settled = self
            .env
            .clearing
            .update(
                caller,
                "settle_series",
                (SettleSeriesParams {
                    series_id: series.clone(),
                    settlement: SettlementInput::Price(Price::new(0, 6)),
                },),
            )
            .unwrap();
        self.env.pic.tick();
        settled
    }

    /// Settles the scene's series at zero: the long loses the 6 USD it reserved, and the short
    /// receives 10 USD, of which 4 USD are its own and 0.015 USD are fees (10 basis points for
    /// the fund's side and 5 for the protocol's, 0.0150 USD in all).
    fn settle_at_zero(&self) {
        let settled = self.settle(&self.series, self.env.controller);
        assert!(matches!(settled, SettleSeriesResult::Ok), "{settled:?}");
    }

    fn fund(&self) -> DefaultFundView {
        let fund: DefaultFundResult = self
            .env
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

    fn records(&self, reader: Principal) -> Vec<WaterfallRecordView> {
        self.env
            .clearing
            .query(
                reader,
                "list_waterfall_records",
                (ListWaterfallRecordsParams {
                    from_id: None,
                    limit: None,
                },),
            )
            .unwrap()
    }

    /// The cash and the ICP of `user` in the balance domain.
    fn account(&self, user: Principal) -> (i128, u128) {
        match settlement_equity(&self.env, user) {
            GetAccountStateResult::Ok(response) => (
                response.state.get_cash_balance_usd(DOMAIN),
                response.state.get_balance(DOMAIN, &"ICP".to_owned()),
            ),
            GetAccountStateResult::Err(error) => panic!("account state read failed: {error:?}"),
        }
    }

    fn contribute(&self, user: Principal, amount_usd: u128) -> ContributeToDefaultFundResult {
        self.env
            .clearing
            .update(
                user,
                "contribute_to_default_fund",
                (ContributeToDefaultFundParams {
                    domain: DOMAIN,
                    amount_usd,
                },),
            )
            .unwrap()
    }

    /// The quantities of the events of `kind` that `user` reads in its own history.
    fn history(&self, user: Principal, kind: &EventType) -> Vec<i128> {
        let events: Vec<Event> = self
            .env
            .clearing
            .query(user, "get_trade_history", ())
            .unwrap();
        events
            .into_iter()
            .filter(|event| mem::discriminant(&event.event_type) == mem::discriminant(kind))
            .map(|event| event.qty)
            .collect()
    }

    fn treasury(&self) -> u128 {
        let funds: GetFundsResult = self
            .env
            .clearing
            .query(self.env.controller, "get_funds", ())
            .unwrap();
        funds.treasury.get(VUSD_ASSET_ID).copied().unwrap_or(0)
    }
}

/// The scene with a fund that can pay, settled at zero after ICP fell to 2 USD: a third account
/// contributed 50 USD out of its 100 ICP, and the loser's equity, -6 + 1.96 = -4.04 USD, went
/// through the waterfall.
fn covered_by_the_fund() -> Scene {
    let scene = Scene::new();
    let backer = test_user(56);
    scene
        .env
        .deposit_collateral(backer, "ICP", Nat::from(100 * ONE_ICP), Some(DOMAIN));
    assert!(matches!(
        scene.contribute(backer, 500_000),
        ContributeToDefaultFundResult::Ok
    ));
    assert_eq!(scene.fund().balance_usd, 500_000);
    scene.price_icp(2);
    scene.settle_at_zero();
    scene
}

#[test]
fn a_settlement_with_a_negative_account_goes_through_the_waterfall() {
    let scene = covered_by_the_fund();

    // The series settled for the winner in full: 10 - 4 - 0.015 USD.
    assert_eq!(scene.account(scene.winner), (59_850, 10 * ONE_ICP));
    // The loser's equity was -6 + 1.96 = -4.04 USD: it ends flat, with no collateral.
    assert_eq!(scene.account(scene.loser), (0, 0));

    // The fees, with no target yet: half of 0.015 USD to the fund, half to the tranche. Then
    // the tranche pays its 0.0075 USD and the fund the other 4.0325 USD.
    let records = scene.records(scene.env.controller);
    assert_eq!(records.len(), 1, "{records:?}");
    let record = &records[0];
    assert_eq!(record.account, Some(scene.loser));
    assert_eq!(record.domain, DOMAIN);
    assert_eq!(
        record.cause,
        WaterfallCause::Settlement(scene.series.clone())
    );
    assert_eq!(
        (record.collateral_usd, record.shortfall_usd),
        (19_600, 40_400)
    );
    assert_eq!((record.tranche_usd, record.fund_usd), (75, 40_325));
    assert!(record.shared.is_empty());
    assert_eq!(record.deficit_usd, 0);

    // The fund holds the ICP it took, and its balance is what it had, plus its part of the
    // fees, less what it paid: 50 + 0.0075 - 4.0325 USD.
    let fund = scene.fund();
    assert_eq!(fund.account, scene.env.clearing.canister_id());
    assert_eq!(
        (
            fund.balance_usd,
            fund.deficit_usd,
            fund.protocol_tranche_usd
        ),
        (500_000 + 75 - 40_325, 0, 0)
    );
    assert_eq!(fund.target_usd, None);
    assert_eq!(scene.account(fund.account).1, ONE_ICP);
}

#[test]
fn the_figures_of_a_waterfall_are_public_and_its_accounts_are_not() {
    let scene = covered_by_the_fund();

    // The figures are public; the account is named to itself and to a controller only.
    let public = scene.records(test_user(57));
    assert_eq!(public[0].account, None);
    assert_eq!(public[0].shortfall_usd, 40_400);
    assert_eq!(scene.records(scene.loser)[0].account, Some(scene.loser));

    let status: Option<SettlementStatusView> = scene
        .env
        .clearing
        .query(
            scene.winner,
            "get_settlement_status",
            (scene.series.clone(),),
        )
        .unwrap();
    assert_eq!(status.unwrap().status, PlanStatus::Finalised);
}

#[test]
fn what_the_fund_cannot_pay_is_shared_by_the_accounts_profitable_on_the_day() {
    let scene = Scene::new();
    scene.price_icp(2);

    scene.settle_at_zero();

    // The fund holds only its half of this settlement's fees, 0.0075 USD, and the tranche the
    // other half. Of the 4.04 USD missing, the winner, the one account profitable on the day,
    // pays the 4.025 USD left.
    let records = scene.records(scene.winner);
    assert_eq!(records.len(), 1, "{records:?}");
    let record = &records[0];
    assert_eq!(record.shortfall_usd, 40_400);
    assert_eq!((record.tranche_usd, record.fund_usd), (75, 75));
    assert_eq!(record.shared.len(), 1);
    assert_eq!(record.shared[0].account, Some(scene.winner));
    assert_eq!(record.shared[0].usd, 40_250);
    assert_eq!(record.deficit_usd, 0);
    // Named to the winner for its own share, not for the account that was covered.
    assert_eq!(record.account, None);

    assert_eq!(scene.account(scene.winner), (59_850 - 40_250, 10 * ONE_ICP));
    // Each account reads its part in its own history.
    assert_eq!(
        scene.history(scene.winner, &EventType::LossShared),
        [-40_250]
    );
    assert_eq!(
        scene.history(scene.loser, &EventType::DefaultCovered),
        [40_400]
    );
    assert!(scene
        .history(scene.loser, &EventType::LossShared)
        .is_empty());
    assert_eq!(scene.account(scene.loser), (0, 0));
    // The fund paid everything it had and holds the ICP, worth what it paid for it.
    let fund = scene.fund();
    assert_eq!(
        (
            fund.balance_usd,
            fund.deficit_usd,
            fund.protocol_tranche_usd
        ),
        (0, 0, 0)
    );
    assert_eq!(scene.account(fund.account), (-19_600, ONE_ICP));
}

#[test]
fn an_account_that_stays_covered_settles_as_before_and_feeds_the_fund() {
    let scene = Scene::new();

    scene.settle_at_zero();

    // The loser's 6 USD are backed by its ICP: no waterfall.
    assert!(scene.records(scene.env.controller).is_empty());
    assert_eq!(scene.account(scene.loser), (-60_000, ONE_ICP));
    assert_eq!(scene.account(scene.winner), (59_850, 10 * ONE_ICP));
    let fund = scene.fund();
    assert_eq!((fund.balance_usd, fund.protocol_tranche_usd), (75, 75));
    assert_eq!(scene.treasury(), 0);
}

#[test]
fn a_contribution_moves_one_way_and_is_refused_beyond_free_equity() {
    let scene = Scene::new();
    // The winner's 10 ICP count for 147 USD, of which 4 USD are reserved.
    let free = 1_470_000 - 40_000;

    let too_much = scene.contribute(scene.winner, free + 1);
    assert!(
        matches!(
            too_much,
            ContributeToDefaultFundResult::Err(ContributionError::InsufficientExcessMargin {
                available,
                requested,
            }) if available == free && requested == free + 1
        ),
        "{too_much:?}"
    );
    assert!(matches!(
        scene.contribute(scene.winner, 0),
        ContributeToDefaultFundResult::Err(ContributionError::ZeroAmount)
    ));
    assert_eq!(scene.fund().balance_usd, 0);

    assert!(matches!(
        scene.contribute(scene.winner, free),
        ContributeToDefaultFundResult::Ok
    ));
    assert_eq!(scene.fund().balance_usd, free);
    assert_eq!(
        scene.account(scene.winner),
        (-free.cast_signed(), 10 * ONE_ICP)
    );
    assert!(matches!(
        scene.contribute(scene.winner, 1),
        ContributeToDefaultFundResult::Err(ContributionError::InsufficientExcessMargin { .. })
    ));
}

fn assert_unauthorized_settlement(result: &SettleSeriesResult) {
    assert!(
        matches!(
            result,
            SettleSeriesResult::Err(SettlementError::Common(CommonError::Unauthorized))
        ),
        "{result:?}"
    );
}

#[test]
fn a_series_nobody_traded_settles_with_no_position() {
    let scene = Scene::new();
    let untraded = scene.env.add_binary_series("ETH-USD", 1_000_000, DOMAIN);

    // A caller the registry does not authorize for the series is refused, and its call leaves
    // nothing behind: the clearing does not cache the series for it.
    let refused = scene.settle(&untraded, scene.winner);
    assert_unauthorized_settlement(&refused);
    let cached: Vec<Series> = scene
        .env
        .clearing
        .query(scene.winner, "list_series", ())
        .unwrap();
    assert!(
        cached.iter().all(|series| series.series_id != untraded),
        "the series was cached for a caller that may not settle it"
    );

    let settled = scene.settle(&untraded, scene.env.controller);
    assert!(matches!(settled, SettleSeriesResult::Ok), "{settled:?}");
    let status: Option<SettlementStatusView> = scene
        .env
        .clearing
        .query(scene.winner, "get_settlement_status", (untraded.clone(),))
        .unwrap();
    let status = status.expect("the series has a settlement");
    assert_eq!(
        (status.status, status.total_positions),
        (PlanStatus::Finalised, 0)
    );

    // Settled, so it does not trade here any more.
    let late = scene.env.clearing.update::<SubmitMatchedTradeResult, _>(
        scene.env.controller,
        "submit_matched_trade",
        (SubmitMatchedTradeParams {
            trade_id: TradeId::from("late".to_owned()),
            series_id: untraded,
            outcome_id: None,
            buyer: scene.loser.into(),
            seller: scene.winner.into(),
            qty: 1,
            price: Price::new(600_000, 6),
            buyer_unblock_amount: None,
            seller_unblock_amount: None,
        },),
    );
    assert!(
        matches!(
            late,
            Ok(SubmitMatchedTradeResult::Err(
                TradeError::SeriesAlreadySettled(_)
            ))
        ),
        "{late:?}"
    );

    // A series the registry does not know has an answer of its own, for a controller and for
    // any other caller.
    let unknown = SeriesId::from("no-such-series".to_owned());
    for caller in [scene.env.controller, scene.winner] {
        let refused = scene.settle(&unknown, caller);
        assert!(
            matches!(
                &refused,
                SettleSeriesResult::Err(SettlementError::SeriesNotFound(id)) if *id == unknown
            ),
            "{refused:?}"
        );
    }
}

#[test]
fn the_fund_s_parameters_rise_at_once_and_fall_through_the_timelock() {
    let scene = Scene::new();
    let risk = Risk { env: &scene.env };
    let admin = test_user(70);
    risk.make_admin(admin);
    let set = |share: u128, below: u128, tranche: u128| -> RiskChangeResult {
        risk.update(
            admin,
            "set_default_fund_params",
            SetDefaultFundParamsParams {
                fee_share: DecimalValue::new(share, 2),
                fee_share_below_target: DecimalValue::new(below, 2),
                protocol_tranche_ratio: DecimalValue::new(tranche, 2),
            },
        )
    };
    let shares = |fund: &DefaultFundView| {
        [
            &fund.params.fee_share,
            &fund.params.fee_share_below_target,
            &fund.params.protocol_tranche_ratio,
        ]
        .map(|share| share.value * 100 / 10_u128.pow(u32::from(share.decimals)))
    };
    assert_eq!(shares(&scene.fund()), [20, 50, 10]);

    // Only a risk administrator sets them.
    assert!(scene
        .env
        .clearing
        .update::<RiskChangeResult, _>(
            scene.env.controller,
            "set_default_fund_params",
            (SetDefaultFundParamsParams {
                fee_share: DecimalValue::new(30, 2),
                fee_share_below_target: DecimalValue::new(50, 2),
                protocol_tranche_ratio: DecimalValue::new(10, 2),
            },),
        )
        .is_err());
    assert!(matches!(set(4, 50, 10), RiskChangeResult::Err(_)));

    assert!(matches!(
        set(30, 60, 10),
        RiskChangeResult::Ok(RiskChangeView::Applied)
    ));
    assert_eq!(shares(&scene.fund()), [30, 60, 10]);

    let RiskChangeResult::Ok(RiskChangeView::Pending { action_id, .. }) = set(20, 60, 10) else {
        panic!("a lowering waits behind the timelock");
    };
    assert_eq!(shares(&scene.fund()), [30, 60, 10]);
    assert!(matches!(
        risk.execute(admin, action_id),
        RiskUnitResult::Err(_)
    ));
    risk.pass_timelock();
    assert!(matches!(risk.execute(admin, action_id), RiskUnitResult::Ok));
    assert_eq!(shares(&scene.fund()), [20, 60, 10]);

    // The share in force is the one a settlement uses. The heartbeat has published a target by
    // now, zero since every account covers its stressed loss, so the fund is at target: 20% of
    // 0.015 USD, and the protocol's part goes to the Treasury, the tranche having no size.
    scene.settle_at_zero();
    let fund = scene.fund();
    assert_eq!(fund.target_usd, Some(0));
    assert_eq!((fund.balance_usd, fund.protocol_tranche_usd), (30, 0));
    assert_eq!(scene.treasury(), 120);
}

#[test]
fn the_fund_s_account_is_no_party_to_a_trade_or_a_reassignment() {
    let scene = Scene::new();
    let fund_account = scene.env.clearing.canister_id();

    for (buyer, seller) in [(fund_account, scene.winner), (scene.winner, fund_account)] {
        let refused = scene.matched_trade(buyer, seller);
        assert!(
            matches!(
                refused,
                SubmitMatchedTradeResult::Err(TradeError::DefaultFundAccount)
            ),
            "{refused:?}"
        );
    }

    for (old_owner, new_owner) in [(fund_account, test_user(57)), (scene.winner, fund_account)] {
        let refused: ReassignAccountResult = scene
            .env
            .clearing
            .update(
                scene.env.controller,
                "admin_reassign_account",
                (ReassignAccountParams {
                    reassignment_id: format!("move-{old_owner}"),
                    old_owner,
                    new_owner,
                },),
            )
            .unwrap();
        assert!(
            matches!(
                refused,
                ReassignAccountResult::Err(ReassignAccountError::DefaultFundAccount)
            ),
            "{refused:?}"
        );
    }
}

#[test]
fn an_upgrade_moves_the_insurance_fund_to_the_fund_s_account() {
    let scene = Scene::new();
    scene.settle_at_zero();
    assert_eq!(scene.fund().balance_usd, 75);
    assert_eq!(scene.treasury(), 0);

    // A state as the earlier rule left it: 0.016 USD in the insurance fund, of which the one
    // settlement paid in 0.01 USD (10 basis points of the 10 USD the short received).
    scene.env.rewrite_clearing_state(|state| {
        state.insurance_fund = [(VUSD_ASSET_ID.to_owned(), 160)].into();
    });

    // What the settlement paid in joins the fund of its balance domain; the 0.006 USD no plan
    // accounts for join the Treasury.
    let fund = scene.fund();
    assert_eq!((fund.balance_usd, fund.protocol_tranche_usd), (175, 75));
    assert_eq!(scene.treasury(), 60);
    assert_eq!(scene.account(scene.winner), (59_850, 10 * ONE_ICP));

    // A later upgrade moves nothing again, and what the fund keeps survives it.
    scene.env.upgrade_clearing();
    let fund = scene.fund();
    assert_eq!((fund.balance_usd, fund.protocol_tranche_usd), (175, 75));
    assert_eq!(scene.treasury(), 60);
}
