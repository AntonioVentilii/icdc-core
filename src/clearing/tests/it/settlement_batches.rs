//! A settlement larger than one batch, which the timers carry on (`docs/ai/patterns.md`).

use core::time::Duration;

use candid::Nat;
use clearing::{
    api::{
        settlement::{params::SettleSeriesParams, results::SettleSeriesResult},
        trade::errors::TradeError,
    },
    types::plans::{PlanStatus, SettlementStatusView},
};
use shared::types::{BalanceDomain, OutcomeId, SettlementInput};

use crate::utils::{
    pic_canister::PicCanisterTrait as _,
    test_environment::{test_user, TestSetup},
    trade_helper::TradeHelperTrait as _,
};

/// A plan with more positions than one batch takes goes on by itself: the first answer is
/// `Processing`, and the timers finish it with no other call.
#[test]
fn a_settlement_over_one_batch_finishes_without_another_call() {
    let env = TestSetup::with_icp();
    let user = test_user(54);
    env.setup_vusd();
    env.deposit_collateral(
        user,
        "ICP",
        Nat::from(1_000_000_000_u128),
        Some(BalanceDomain::Settlement),
    );
    // A batch is 100 positions, and a complete set opens one per outcome.
    let names: Vec<String> = (0..101).map(|n| format!("o{n:03}")).collect();
    let outcomes: Vec<&str> = names.iter().map(String::as_str).collect();
    let series_id = env.add_categorical_series("BATCHES", &outcomes);
    let minted: Result<bool, TradeError> = env
        .clearing
        .update(user, "mint_complete_set", (series_id.clone(), 1_i128))
        .unwrap();
    assert!(matches!(minted, Ok(true)), "got {minted:?}");

    let answer: SettleSeriesResult = env
        .clearing
        .update(
            env.controller,
            "settle_series",
            (SettleSeriesParams {
                series_id: series_id.clone(),
                settlement: SettlementInput::Outcome(OutcomeId::from(names[0].clone())),
            },),
        )
        .unwrap();
    assert!(
        matches!(answer, SettleSeriesResult::Processing),
        "got {answer:?}"
    );

    let status = || -> SettlementStatusView {
        env.clearing
            .query::<Option<SettlementStatusView>, _>(
                user,
                "get_settlement_status",
                (series_id.clone(),),
            )
            .unwrap()
            .expect("the settlement has a plan")
    };
    let started = status();
    assert_eq!(started.total_positions, 101);
    assert_eq!(started.accounting_cursor, 100);
    for _ in 0..10 {
        env.pic.advance_time(Duration::from_secs(1));
        env.pic.tick();
    }

    let finished = status();
    assert_eq!(finished.accounting_cursor, 101);
    assert_eq!(finished.status, PlanStatus::Finalised);
}
