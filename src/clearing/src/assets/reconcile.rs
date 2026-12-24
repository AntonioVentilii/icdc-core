//! Drives the one ledger transfer of a durable plan to a known outcome.
//!
//! Every attempt of a plan sends the same transfer: same accounts, amount,
//! memo and `created_at_time`, so the ledger deduplicates a resend. When an
//! attempt's outcome is unknown, the next pass first looks for the transfer in
//! the ledger's history, and only then sends it again. Nothing is undone on an
//! assumption: a transfer counts as not executed when the ledger refused the
//! only attempt, or when the ledger says it can no longer execute and its
//! history, searched to the tip, does not hold it.

use shared::types::{asset::errors::AssetError, Asset};

use crate::{
    assets::{
        asset::{
            handler::{get_handler, AssetHandler},
            params::PlannedTransfer,
        },
        icrc::handler::transfer_method,
    },
    memory::ledger_tip,
    types::{
        account::AssetAccount,
        payment::{PendingReason, TransferTrace},
        plans::{TransferPlan, TransferState},
    },
};

/// Where a plan's transfer stands after a pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferOutcome {
    /// The ledger holds the transfer in this block.
    Executed(u128),
    /// The transfer did not happen and no longer can under this plan: what
    /// was set aside for it may be released.
    NotExecuted(AssetError),
    /// Not known yet. The plan keeps what it set aside and a later pass
    /// continues; the reason is also recorded on the plan.
    Pending(PendingReason),
}

/// The accounts and amount of a plan's transfer; the memo and the
/// `created_at_time` come from the plan.
pub struct TransferRoute<'a> {
    /// The asset to transfer.
    pub asset: &'a Asset,
    /// The identifier of the asset, for the cached transfer fee.
    pub asset_id: &'a String,
    /// The account whose allowance is spent, for a `transfer_from`.
    pub spender: Option<AssetAccount>,
    /// The source account.
    pub from: AssetAccount,
    /// The destination account.
    pub to: AssetAccount,
    /// The amount to transfer.
    pub amount: u128,
}

/// The first block a search for a transfer of `asset` sent from now on has to
/// cover.
fn first_block_to_search(asset: &Asset) -> u64 {
    asset.as_icrc().map_or(0, ledger_tip)
}

/// Gives `plan` its trace on its first pass and returns the transfer every
/// attempt sends.
///
/// A plan that has never sent anything gets its memo and starts its search
/// where the ledger's log stood. A plan with attempts from before traces
/// existed sent them without a memo and at an unknown block, so it keeps no
/// memo and is searched from the start of the log.
fn planned_transfer<'a, P: TransferPlan>(
    plan: &mut P,
    route: &'a TransferRoute<'a>,
) -> PlannedTransfer<'a> {
    let memo = plan.memo();
    let created_at_time_ns = plan.created_at_time_ns();
    let state = plan.transfer_state();
    let unresolved = state.is_unresolved();
    let trace = state.trace.get_or_insert_with(|| TransferTrace {
        memo: (!unresolved).then_some(memo),
        next_block: if unresolved {
            0
        } else {
            first_block_to_search(route.asset)
        },
        expired: false,
        pending: None,
    });

    PlannedTransfer {
        asset: route.asset,
        asset_id: route.asset_id,
        spender: route.spender.clone(),
        from: route.from.clone(),
        to: route.to.clone(),
        amount: route.amount,
        memo: trace.memo.clone(),
        created_at_time_ns,
    }
}

fn update_trace<P: TransferPlan>(plan: &mut P, update: impl FnOnce(&mut TransferTrace)) {
    if let Some(trace) = plan.transfer_state().trace {
        update(trace);
    }
    plan.store();
}

fn pending<P: TransferPlan>(plan: &mut P, reason: PendingReason) -> TransferOutcome {
    update_trace(plan, |trace| trace.pending = Some(reason.clone()));
    TransferOutcome::Pending(reason)
}

/// Searches the ledger's history for the plan's transfer from where the last
/// pass stopped. `None` when the history, searched to the tip, does not hold
/// it and the ledger has not said that it can no longer execute.
async fn search_history<P: TransferPlan>(
    plan: &mut P,
    handler: &AssetHandler,
    transfer: &PlannedTransfer<'_>,
) -> Option<TransferOutcome> {
    let (next_block, expired) = plan
        .transfer_state()
        .trace
        .as_ref()
        .map_or((0, false), |trace| (trace.next_block, trace.expired));

    let scan = match handler.find(transfer, next_block).await {
        Ok(scan) => scan,
        Err(error) => {
            plan.transfer_state().count_pass();
            return Some(pending(plan, PendingReason::HistoryUnavailable { error }));
        }
    };
    update_trace(plan, |trace| trace.next_block = scan.next_block);

    if let Some(block) = scan.found {
        return Some(TransferOutcome::Executed(block));
    }
    if !scan.reached_tip() {
        return Some(pending(
            plan,
            PendingReason::Reconciling {
                next_block: scan.next_block,
                log_length: scan.log_length,
            },
        ));
    }
    // The tip was read after the ledger called the transfer too old, and a
    // ledger's clock does not go back: no later block can hold it.
    expired.then(|| {
        TransferOutcome::NotExecuted(AssetError::TransferExpired {
            method: transfer_method(transfer.spender.as_ref()).to_owned(),
        })
    })
}

/// Records that the ledger called the transfer too old, then searches the
/// history up to the tip as it stands after that answer.
async fn settle_expired<P: TransferPlan>(
    plan: &mut P,
    handler: &AssetHandler,
    transfer: &PlannedTransfer<'_>,
) -> TransferOutcome {
    update_trace(plan, |trace| trace.expired = true);
    search_history(plan, handler, transfer)
        .await
        .unwrap_or(TransferOutcome::Pending(PendingReason::NotInHistoryYet))
}

/// What a failed attempt means for the plan.
#[derive(Debug, PartialEq, Eq)]
enum FailedAttempt {
    /// The ledger refused the only attempt that could have moved funds.
    NotExecuted(AssetError),
    /// The ledger called the transfer too old while an earlier attempt is
    /// unresolved: its history decides.
    Expired,
    /// Not known yet.
    Pending(PendingReason),
}

/// Books the error of the attempt just sent on the plan's count of uncertain
/// attempts. An attempt the ledger refused is uncounted; the transfer is
/// proven not to have happened only when no other attempt is left counted.
fn book_failed_attempt(state: &mut TransferState<'_>, error: AssetError) -> FailedAttempt {
    if !error.moved_nothing() {
        return FailedAttempt::Pending(PendingReason::OutcomeUnknown { error });
    }
    state.attempt_refused();
    if !state.is_unresolved() {
        return FailedAttempt::NotExecuted(error);
    }
    if error.is_expired() {
        return FailedAttempt::Expired;
    }
    FailedAttempt::Pending(PendingReason::RefusedWhileUnresolved { error })
}

/// Sends the plan's transfer once and books the answer.
async fn send<P: TransferPlan>(
    plan: &mut P,
    handler: &AssetHandler,
    transfer: &PlannedTransfer<'_>,
) -> TransferOutcome {
    plan.transfer_state().begin_attempt();
    plan.store();

    let error = match handler.send(transfer).await {
        Ok(block) => return TransferOutcome::Executed(block),
        Err(error) => error,
    };
    match book_failed_attempt(&mut plan.transfer_state(), error) {
        FailedAttempt::NotExecuted(error) => TransferOutcome::NotExecuted(error),
        FailedAttempt::Expired => settle_expired(plan, handler, transfer).await,
        FailedAttempt::Pending(reason) => pending(plan, reason),
    }
}

fn cleared<P: TransferPlan>(plan: &mut P, outcome: TransferOutcome) -> TransferOutcome {
    if !matches!(outcome, TransferOutcome::Pending(_)) {
        if let Some(trace) = plan.transfer_state().trace {
            trace.pending = None;
        }
    }
    outcome
}

/// Runs one pass on the transfer of `plan`: resolves an earlier attempt whose
/// outcome is unknown against the ledger's history, then sends the transfer
/// if the ledger does not hold it yet.
///
/// The plan is stored before every await, so an upgrade in between finds
/// every attempt counted. The caller books the outcome: a receipt for
/// [`TransferOutcome::Executed`], a release for
/// [`TransferOutcome::NotExecuted`], nothing for [`TransferOutcome::Pending`].
pub async fn drive_transfer<P: TransferPlan>(
    plan: &mut P,
    route: &TransferRoute<'_>,
) -> TransferOutcome {
    let unresolved = plan.transfer_state().is_unresolved();
    let transfer = planned_transfer(plan, route);
    plan.store();

    let handler = match get_handler(route.asset) {
        Ok(handler) => handler,
        Err(error) if unresolved => {
            return pending(plan, PendingReason::HistoryUnavailable { error })
        }
        Err(error) => return TransferOutcome::NotExecuted(error),
    };

    if unresolved {
        if let Some(outcome) = search_history(plan, &handler, &transfer).await {
            return cleared(plan, outcome);
        }
    } else if let Err(error) = handler.ensure_history(route.asset).await {
        // Nothing has been sent: a ledger whose history cannot be read is
        // not asked for a transfer whose lost answer could never be resolved.
        return TransferOutcome::NotExecuted(error);
    }
    let outcome = send(plan, &handler, &transfer).await;
    cleared(plan, outcome)
}

/// Resolves the transfer of `plan` without ever sending it: for a plan that
/// is to be cancelled, not paid.
///
/// It searches the ledger's history; when the transfer is not there, it asks
/// the ledger whether the transfer can still execute
/// ([`AssetHandler::probe_expired`]) and, if not, searches again up to the
/// tip. While the ledger can still execute it the outcome stays
/// [`TransferOutcome::Pending`].
pub async fn reconcile_transfer<P: TransferPlan>(
    plan: &mut P,
    route: &TransferRoute<'_>,
) -> TransferOutcome {
    let transfer = planned_transfer(plan, route);
    plan.store();

    let handler = match get_handler(route.asset) {
        Ok(handler) => handler,
        Err(error) => return pending(plan, PendingReason::HistoryUnavailable { error }),
    };

    if let Some(outcome) = search_history(plan, &handler, &transfer).await {
        return cleared(plan, outcome);
    }
    let outcome = match handler.probe_expired(&transfer).await {
        Ok(true) => settle_expired(plan, &handler, &transfer).await,
        Ok(false) => pending(plan, PendingReason::NotInHistoryYet),
        Err(error) => pending(plan, PendingReason::HistoryUnavailable { error }),
    };
    cleared(plan, outcome)
}

#[cfg(test)]
mod tests {
    use candid::Principal;
    use shared::types::{asset::errors::AssetError, Asset};

    use super::{book_failed_attempt, planned_transfer, FailedAttempt, TransferRoute};
    use crate::{
        memory::note_ledger_block,
        types::{
            account::AssetAccount,
            payment::{PendingReason, TransferTrace},
            plans::{TransferPlan, TransferRetry, TransferState},
        },
    };

    #[derive(Default)]
    struct Plan {
        uncertain_attempts: Option<u32>,
        transfer_retry: Option<TransferRetry>,
        trace: Option<TransferTrace>,
    }

    impl TransferPlan for Plan {
        fn created_at_time_ns(&self) -> u64 {
            42
        }

        fn memo(&self) -> Vec<u8> {
            vec![1, 2, 3]
        }

        fn transfer_state(&mut self) -> TransferState<'_> {
            TransferState {
                uncertain_attempts: &mut self.uncertain_attempts,
                transfer_retry: &mut self.transfer_retry,
                trace: &mut self.trace,
            }
        }

        fn store(&self) {}
    }

    fn new_plan() -> Plan {
        Plan {
            uncertain_attempts: Some(0),
            ..Plan::default()
        }
    }

    fn rejected() -> AssetError {
        AssetError::LedgerRejected {
            method: "icrc1_transfer".to_owned(),
            reason: "InsufficientFunds".to_owned(),
        }
    }

    fn call_failed() -> AssetError {
        AssetError::CallError {
            method: "icrc1_transfer".to_owned(),
            code: 6,
            message: "deadline expired".to_owned(),
        }
    }

    fn too_old() -> AssetError {
        AssetError::TransferExpired {
            method: "icrc1_transfer".to_owned(),
        }
    }

    /// Sends one attempt of `plan` that fails with `error`.
    fn attempt(plan: &mut Plan, error: AssetError) -> FailedAttempt {
        plan.transfer_state().begin_attempt();
        book_failed_attempt(&mut plan.transfer_state(), error)
    }

    #[test]
    fn a_refused_first_attempt_did_not_execute() {
        let mut plan = new_plan();

        assert_eq!(
            attempt(&mut plan, rejected()),
            FailedAttempt::NotExecuted(rejected())
        );
        assert_eq!(plan.uncertain_attempts, Some(0));
    }

    #[test]
    fn an_attempt_that_failed_in_transit_stays_counted() {
        let mut plan = new_plan();

        assert_eq!(
            attempt(&mut plan, call_failed()),
            FailedAttempt::Pending(PendingReason::OutcomeUnknown {
                error: call_failed()
            })
        );
        assert_eq!(plan.uncertain_attempts, Some(1));
    }

    #[test]
    fn a_refusal_after_an_unknown_attempt_proves_nothing() {
        let mut plan = new_plan();
        attempt(&mut plan, call_failed());

        // The retry is refused, but the first attempt may still have landed.
        assert_eq!(
            attempt(&mut plan, rejected()),
            FailedAttempt::Pending(PendingReason::RefusedWhileUnresolved { error: rejected() })
        );
        assert_eq!(plan.uncertain_attempts, Some(1));
    }

    #[test]
    fn too_old_after_an_unknown_attempt_leaves_it_to_the_history() {
        let mut plan = new_plan();
        attempt(&mut plan, call_failed());

        assert_eq!(attempt(&mut plan, too_old()), FailedAttempt::Expired);
        assert_eq!(plan.uncertain_attempts, Some(1));
    }

    #[test]
    fn a_plan_without_attempt_history_is_never_released_on_a_refusal() {
        let mut plan = Plan::default();

        assert_eq!(
            attempt(&mut plan, rejected()),
            FailedAttempt::Pending(PendingReason::RefusedWhileUnresolved { error: rejected() })
        );
        assert_eq!(attempt(&mut plan, too_old()), FailedAttempt::Expired);
    }

    fn route<'a>(asset: &'a Asset, asset_id: &'a String) -> TransferRoute<'a> {
        TransferRoute {
            asset,
            asset_id,
            spender: None,
            from: AssetAccount::CanisterMain,
            to: AssetAccount::external_principal(Principal::from_slice(&[9])),
            amount: 500,
        }
    }

    #[test]
    fn a_new_plan_carries_its_memo_and_is_searched_from_the_ledger_tip() {
        let ledger = Principal::from_slice(&[201]);
        note_ledger_block(ledger, 40);
        note_ledger_block(ledger, 12);
        let (asset, asset_id) = (Asset::Icrc(ledger), "ICP".to_owned());
        let route = route(&asset, &asset_id);
        let mut plan = new_plan();

        let transfer = planned_transfer(&mut plan, &route);

        assert_eq!(transfer.memo, Some(vec![1, 2, 3]));
        assert_eq!(transfer.created_at_time_ns, 42);
        assert_eq!(plan.trace.as_ref().map(|trace| trace.next_block), Some(41));

        // Later passes send the same transfer, whatever the tip is by then.
        note_ledger_block(ledger, 90);
        plan.transfer_state().begin_attempt();
        let again = planned_transfer(&mut plan, &route);
        assert_eq!(again.memo, transfer.memo);
        assert_eq!(plan.trace.as_ref().map(|trace| trace.next_block), Some(41));
    }

    #[test]
    fn a_plan_sent_before_traces_keeps_no_memo_and_is_searched_from_the_start() {
        let ledger = Principal::from_slice(&[202]);
        note_ledger_block(ledger, 40);
        let (asset, asset_id) = (Asset::Icrc(ledger), "ICP".to_owned());
        let mut plan = new_plan();
        plan.transfer_state().begin_attempt();
        let route = route(&asset, &asset_id);

        let transfer = planned_transfer(&mut plan, &route);

        assert_eq!(transfer.memo, None);
        assert_eq!(plan.trace.as_ref().map(|trace| trace.next_block), Some(0));
    }
}
