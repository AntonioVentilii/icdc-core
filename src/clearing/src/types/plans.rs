use candid::{CandidType, Nat, Principal};
use serde::{Deserialize, Serialize};
use shared::{
    constants::{HOUR_NS, MINUTE_NS},
    types::{
        asset::errors::AssetError, Asset, AssetId, BalanceDomain, OutcomeId, SeriesId,
        SettlementInput,
    },
};

use crate::{
    api::admin::params::FundType,
    memory::{
        DEPOSIT_PLANS, FUND_WITHDRAWAL_PLANS, MIGRATION_PLANS, REASSIGNMENT_PLANS,
        SETTLEMENT_PLANS, WITHDRAWAL_PLANS,
    },
    types::{
        payment::{PaymentIdempotency, PaymentReceipt},
        trade::OrderId,
        user::{DepositId, User, WithdrawalId},
    },
    utils::system::now_ns,
};

/// The execution status of a background operation plan.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum PlanStatus {
    /// The plan is created but execution has not started.
    Planned,
    /// The plan is currently being executed.
    Executing,
    /// The plan has been successfully completed.
    Finalised,
}

/// Input parameters for creating a [`DepositPlan`].
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct DepositPlanParams {
    /// Unique identifier for the deposit.
    pub deposit_id: DepositId,
    /// The user making the deposit.
    pub user: User,
    /// The collateral asset being deposited.
    pub asset_id: AssetId,
    /// The amount being deposited.
    pub amount: Nat,
}

/// Input parameters for creating a [`WithdrawalPlan`].
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct WithdrawalPlanParams {
    /// Unique identifier for the withdrawal.
    pub withdrawal_id: WithdrawalId,
    /// The user making the withdrawal.
    pub user: User,
    /// The collateral asset being withdrawn.
    pub asset_id: AssetId,
    /// The amount being withdrawn.
    pub amount: Nat,
    /// The destination principal and optional subaccount.
    pub to_account: (Principal, Option<[u8; 32]>),
}

/// Input parameters for creating a [`SettlementPlan`].
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct SettlementPlanParams {
    /// The unique identifier of the derivative series being settled.
    pub series_id: SeriesId,
    /// The final settlement data from the oracle.
    pub settlement: SettlementInput,
    /// The oracle source identifier for authorization.
    pub oracle_source: String,
    /// The protocol fee applied to the settlement (in USD units).
    pub fee: u128,
    /// The insurance fee collected for this settlement session (in USD units).
    pub insurance_fee: u128,
    /// A list of positions involved in the settlement with their accounting data.
    pub positions: Vec<SettlementPosition>,
    /// The domain of the series being settled.
    pub balance_domain: BalanceDomain,
}

/// Snapshot of a single user's position and its settlement accounting.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct SettlementPosition {
    pub user: User,
    pub outcome_id: Option<OutcomeId>,
    pub net_qty: i128,
    pub reserved_margin_usd: u128,
    pub cashflow_usd: i128,
}

/// A plan for processing a collateral deposit in the background.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct DepositPlan {
    /// Unique identifier for the deposit.
    pub deposit_id: DepositId,
    /// The user making the deposit.
    pub user: User,
    /// The collateral asset being deposited.
    pub asset_id: AssetId,
    /// The amount being deposited.
    pub amount: Nat,
    /// Current execution status of the plan.
    pub status: PlanStatus,
    /// Idempotency key in nanoseconds for ledger transfers.
    pub idempotency_ns: PaymentIdempotency,
    /// Proof of successful transfer, if completed.
    pub receipt: Option<PaymentReceipt>,
}
impl DepositPlan {
    /// Retrieves an existing deposit plan or creates a new one if it doesn't exist.
    #[must_use]
    pub fn get_or_create(params: DepositPlanParams) -> Self {
        DEPOSIT_PLANS.with(|m| {
            let mut m = m.borrow_mut();

            let DepositPlanParams {
                deposit_id,
                user,
                asset_id,
                amount,
            } = params;

            let key = (user, deposit_id.clone());

            if let Some(existing) = m.get(&key) {
                return existing.clone();
            }

            let idempotency_ns = now_ns().into();

            let plan = DepositPlan {
                deposit_id,
                user,
                asset_id,
                amount,
                status: PlanStatus::Planned,
                idempotency_ns,
                receipt: None,
            };

            m.insert(key, plan.clone());
            plan
        })
    }
}

/// A plan for processing a collateral withdrawal in the background.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct WithdrawalPlan {
    /// Unique identifier for the withdrawal.
    pub withdrawal_id: WithdrawalId,
    /// The user making the withdrawal.
    pub user: User,
    /// The collateral asset being withdrawn.
    pub asset_id: AssetId,
    /// The amount being withdrawn.
    pub amount: Nat,
    /// The destination principal and optional subaccount.
    pub to_account: (Principal, Option<[u8; 32]>),
    /// Current execution status of the plan.
    pub status: PlanStatus,
    /// Idempotency key in nanoseconds for ledger transfers.
    pub idempotency_ns: PaymentIdempotency,
    /// Proof of successful transfer, if completed.
    pub receipt: Option<PaymentReceipt>,
    /// The amount successfully reserved for withdrawal (token units).
    pub reserved_amount: Option<u128>,
    /// Sum of internal cash (USD) reserved for withdrawal (internal units).
    pub reserved_cash_usd: Option<i128>,
    /// Transfer attempts not yet proven to have moved nothing: counted when an
    /// attempt starts, uncounted when the ledger refuses it. `None` on a plan
    /// saved before this field existed, whose history is unknown, so it is
    /// never refunded automatically.
    pub uncertain_attempts: Option<u32>,
    /// The balance domain `reserved_amount` was debited from, so a refund goes
    /// back there whatever domain a retry names. `None` on a plan saved before
    /// this field existed.
    pub reserved_domain: Option<BalanceDomain>,
    /// Attempts made so far and when the last one started, for the retry
    /// schedule of [`retry_decision`]. `None` until the first attempt.
    pub transfer_retry: Option<TransferRetry>,
    /// The asset (network and ledger) the transfer is paid in, pinned when
    /// the amount is reserved or deducted, so a resend reaches the ledger that
    /// can deduplicate an earlier attempt even if the asset's configuration
    /// changes. `None` before that, and on plans saved before this field existed.
    pub asset: Option<Asset>,
}
impl WithdrawalPlan {
    /// Retrieves an existing withdrawal plan or creates a new one if it doesn't exist.
    #[must_use]
    pub fn get_or_create(params: WithdrawalPlanParams) -> Self {
        WITHDRAWAL_PLANS.with(|m| {
            let mut m = m.borrow_mut();

            let WithdrawalPlanParams {
                withdrawal_id,
                user,
                asset_id,
                amount,
                to_account,
            } = params;

            let key = (user, withdrawal_id.clone());

            if let Some(existing) = m.get(&key) {
                return existing.clone();
            }

            let idempotency_ns = now_ns().into();

            let plan = WithdrawalPlan {
                withdrawal_id,
                user,
                asset_id,
                amount,
                to_account,
                status: PlanStatus::Planned,
                idempotency_ns,
                receipt: None,
                reserved_amount: None,
                reserved_cash_usd: None,
                uncertain_attempts: Some(0),
                reserved_domain: None,
                transfer_retry: None,
                asset: None,
            };

            m.insert(key, plan.clone());
            plan
        })
    }

    /// Counts a transfer attempt as uncertain before it is sent, so an attempt
    /// cut short by an upgrade stays counted.
    pub fn begin_transfer_attempt(&mut self) {
        begin_transfer_attempt(&mut self.uncertain_attempts, &mut self.transfer_retry);
    }

    /// Records the error of a failed attempt and returns whether no attempt of
    /// this plan can have moved funds, the only case in which a refund is safe.
    pub fn moved_nothing_after(&mut self, error: &AssetError) -> bool {
        moved_nothing_after(&mut self.uncertain_attempts, error)
    }

    /// Returns the plan to [`PlanStatus::Planned`] with a fresh idempotency
    /// key, after a refund. Call only when [`Self::moved_nothing_after`] holds:
    /// the new key would not deduplicate an earlier transfer.
    pub fn restart(&mut self) {
        self.status = PlanStatus::Planned;
        self.idempotency_ns = now_ns().into();
        self.reserved_amount = None;
        self.reserved_cash_usd = None;
        self.reserved_domain = None;
        self.uncertain_attempts = Some(0);
        self.transfer_retry = None;
        self.asset = None;
    }
}

/// A plan for processing a derivative series settlement in the background.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct SettlementPlan {
    /// The unique identifier of the derivative series.
    pub series_id: SeriesId,
    /// The final settlement data.
    pub settlement: SettlementInput,
    /// The oracle source identifier for authorization.
    pub oracle_source: String,
    /// The protocol fee (in USD units).
    pub fee_usd: u128,
    /// The insurance fee (in USD units).
    pub insurance_fee_usd: u128,
    /// Detailed position snapshots and accounting updates.
    pub positions: Vec<SettlementPosition>,
    /// Tracks progress through accounting updates.
    pub accounting_cursor: usize,
    /// Whether all accounting updates have been applied to account states.
    pub accounting_applied: bool,
    /// Current execution status of the plan.
    pub status: PlanStatus,
    /// Base idempotency key in nanoseconds.
    pub idempotency_ns: PaymentIdempotency,
    /// The domain of the series being settled.
    pub balance_domain: BalanceDomain,
}

impl SettlementPlan {
    /// Retrieves an existing settlement plan or creates a new one if it doesn't exist.
    #[must_use]
    pub fn get_or_create(params: SettlementPlanParams) -> Self {
        SETTLEMENT_PLANS.with(|m| {
            let mut m = m.borrow_mut();

            let SettlementPlanParams {
                series_id,
                settlement,
                oracle_source,
                fee: fee_usd,
                insurance_fee: insurance_fee_usd,
                positions,
                balance_domain,
            } = params;

            let key = series_id.clone();

            if let Some(existing) = m.get(&key) {
                return existing.clone();
            }

            let idempotency_ns = now_ns().into();

            let plan = SettlementPlan {
                series_id,
                settlement,
                oracle_source,
                fee_usd,
                insurance_fee_usd,
                positions,
                accounting_cursor: 0,
                accounting_applied: false,
                status: PlanStatus::Planned,
                idempotency_ns,
                balance_domain,
            };

            m.insert(key, plan.clone());
            plan
        })
    }
}

/// Input parameters for creating a [`FundWithdrawalPlan`].
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct FundWithdrawalPlanParams {
    /// Controller-provided unique identifier for this withdrawal request.
    pub request_id: String,
    /// Whether to withdraw from Insurance or Treasury.
    pub fund_type: FundType,
    /// The specific asset to withdraw.
    pub asset_id: AssetId,
    /// The amount to withdraw.
    pub amount: u128,
    /// The destination principal.
    pub to: Principal,
}

/// A plan for processing an admin fund withdrawal in the background.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct FundWithdrawalPlan {
    pub request_id: String,
    pub fund_type: FundType,
    pub asset_id: AssetId,
    pub amount: u128,
    pub to: Principal,
    pub status: PlanStatus,
    pub idempotency_ns: PaymentIdempotency,
    pub receipt: Option<PaymentReceipt>,
    /// Transfer attempts not yet proven to have moved nothing: counted when an
    /// attempt starts, uncounted when the ledger refuses it. `None` on a plan
    /// saved before this field existed, whose history is unknown, so it is
    /// never refunded automatically.
    pub uncertain_attempts: Option<u32>,
    /// Attempts made so far and when the last one started, for the retry
    /// schedule of [`retry_decision`]. `None` until the first attempt.
    pub transfer_retry: Option<TransferRetry>,
    /// The asset (network and ledger) the transfer is paid in, pinned when
    /// the amount is reserved or deducted, so a resend reaches the ledger that
    /// can deduplicate an earlier attempt even if the asset's configuration
    /// changes. `None` before that, and on plans saved before this field existed.
    pub asset: Option<Asset>,
}

impl FundWithdrawalPlan {
    /// Retrieves an existing fund withdrawal plan or creates a new one.
    #[must_use]
    pub fn get_or_create(params: FundWithdrawalPlanParams) -> Self {
        FUND_WITHDRAWAL_PLANS.with(|m| {
            let mut m = m.borrow_mut();

            if let Some(existing) = m.get(&params.request_id) {
                return existing.clone();
            }

            let idempotency_ns = now_ns().into();

            let plan = FundWithdrawalPlan {
                request_id: params.request_id.clone(),
                fund_type: params.fund_type,
                asset_id: params.asset_id,
                amount: params.amount,
                to: params.to,
                status: PlanStatus::Planned,
                idempotency_ns,
                receipt: None,
                uncertain_attempts: Some(0),
                transfer_retry: None,
                asset: None,
            };

            m.insert(params.request_id, plan.clone());
            plan
        })
    }

    /// See [`WithdrawalPlan::begin_transfer_attempt`].
    pub fn begin_transfer_attempt(&mut self) {
        begin_transfer_attempt(&mut self.uncertain_attempts, &mut self.transfer_retry);
    }

    /// See [`WithdrawalPlan::moved_nothing_after`].
    pub fn moved_nothing_after(&mut self, error: &AssetError) -> bool {
        moved_nothing_after(&mut self.uncertain_attempts, error)
    }

    /// Returns the plan to [`PlanStatus::Planned`] with a fresh idempotency
    /// key, after the fund was refunded. Same precondition as
    /// [`WithdrawalPlan::restart`].
    pub fn restart(&mut self) {
        self.status = PlanStatus::Planned;
        self.idempotency_ns = now_ns().into();
        self.uncertain_attempts = Some(0);
        self.transfer_retry = None;
        self.asset = None;
    }
}

/// Automatic transfer attempts a withdrawal plan gets before it is left to an
/// operator (see `list_stalled_withdrawals`). Calls by the owner still retry.
pub const MAX_AUTOMATIC_TRANSFER_ATTEMPTS: u32 = 10;

/// Wait after the first failed attempt; it doubles with each further attempt.
pub const TRANSFER_RETRY_BASE_DELAY_NS: u64 = 5 * MINUTE_NS;

/// The longest wait between two automatic attempts.
const TRANSFER_RETRY_MAX_DELAY_NS: u64 = 4 * HOUR_NS;

/// How many transfer attempts a withdrawal plan has made, and when the last
/// one started.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TransferRetry {
    /// Attempts started, by the owner or by the automatic resume.
    pub attempts: u32,
    /// Start of the last attempt, in nanoseconds since the epoch.
    pub last_attempt_ns: u64,
}

/// What the automatic resume does with a withdrawal plan whose transfer has
/// not landed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryDecision {
    /// Resend the transfer now.
    Due,
    /// Not yet: the backoff since the last attempt has not elapsed.
    Wait,
    /// The automatic attempts are used up; an operator has to look at it.
    GiveUp,
}

/// Exponential backoff with a ceiling and a cap on the number of attempts.
#[must_use]
pub fn retry_decision(retry: Option<&TransferRetry>, now: u64) -> RetryDecision {
    let Some(retry) = retry else {
        return RetryDecision::Due;
    };
    if retry.attempts >= MAX_AUTOMATIC_TRANSFER_ATTEMPTS {
        return RetryDecision::GiveUp;
    }

    let doublings = retry.attempts.saturating_sub(1);
    let delay = 2_u64
        .checked_pow(doublings)
        .and_then(|factor| factor.checked_mul(TRANSFER_RETRY_BASE_DELAY_NS))
        .map_or(TRANSFER_RETRY_MAX_DELAY_NS, |delay| {
            delay.min(TRANSFER_RETRY_MAX_DELAY_NS)
        });

    if now >= retry.last_attempt_ns.saturating_add(delay) {
        RetryDecision::Due
    } else {
        RetryDecision::Wait
    }
}

fn begin_transfer_attempt(
    uncertain_attempts: &mut Option<u32>,
    transfer_retry: &mut Option<TransferRetry>,
) {
    if let Some(count) = uncertain_attempts {
        *count = count.saturating_add(1);
    }
    let attempts = transfer_retry
        .as_ref()
        .map_or(0, |retry| retry.attempts)
        .saturating_add(1);
    *transfer_retry = Some(TransferRetry {
        attempts,
        last_attempt_ns: now_ns(),
    });
}

fn moved_nothing_after(uncertain_attempts: &mut Option<u32>, error: &AssetError) -> bool {
    if error.moved_nothing() {
        if let Some(count) = uncertain_attempts {
            *count = count.saturating_sub(1);
        }
    }
    *uncertain_attempts == Some(0)
}

/// Unique key for a migration plan.
pub type MigrationKey = (User, String);

/// Input parameters for creating a [`MigrationPlan`].
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct MigrationPlanParams {
    /// Caller-provided unique identifier for idempotency.
    pub migration_id: String,
    /// The user whose state is being migrated.
    pub user: User,
    /// The source domain.
    pub from_domain: BalanceDomain,
    /// The target domain.
    pub to_domain: BalanceDomain,
}

/// Snapshot of a position being migrated between domains.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct MigratedPosition {
    pub series_id: SeriesId,
    pub outcome_id: Option<OutcomeId>,
    pub net_qty: i128,
    pub reserved_margin_usd: u128,
}

/// Snapshot of an order being migrated between domains.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct MigratedOrder {
    pub order_id: OrderId,
    pub blocked_margin_usd: u128,
}

/// A plan for migrating a user's entire state from one domain to another.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct MigrationPlan {
    pub migration_id: String,
    pub user: User,
    pub from_domain: BalanceDomain,
    pub to_domain: BalanceDomain,
    pub status: PlanStatus,
    pub idempotency_ns: PaymentIdempotency,
    /// Snapshot of migrated positions for auditability.
    pub positions: Vec<MigratedPosition>,
    /// Snapshot of migrated orders for auditability.
    pub orders: Vec<MigratedOrder>,
    /// Snapshot of migrated balances (`asset_id` -> amount).
    pub balances: Vec<(AssetId, u128)>,
    /// Migrated cash balance (USD).
    pub cash_balance_usd: i128,
    /// Migrated reserved margin (USD).
    pub reserved_margin_usd: u128,
}

impl MigrationPlan {
    /// Retrieves an existing migration plan or creates a new one if it doesn't exist.
    #[must_use]
    pub fn get_or_create(params: MigrationPlanParams) -> Self {
        MIGRATION_PLANS.with(|m| {
            let mut m = m.borrow_mut();

            let key: MigrationKey = (params.user, params.migration_id.clone());

            if let Some(existing) = m.get(&key) {
                return existing.clone();
            }

            let idempotency_ns = now_ns().into();

            let plan = MigrationPlan {
                migration_id: params.migration_id,
                user: params.user,
                from_domain: params.from_domain,
                to_domain: params.to_domain,
                status: PlanStatus::Planned,
                idempotency_ns,
                positions: Vec::new(),
                orders: Vec::new(),
                balances: Vec::new(),
                cash_balance_usd: 0,
                reserved_margin_usd: 0,
            };

            m.insert(key, plan.clone());
            plan
        })
    }
}

/// Public settlement progress for a derivative series.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct SettlementStatusView {
    pub series_id: SeriesId,
    pub settlement: SettlementInput,
    pub oracle_source: String,
    pub fee_usd: u128,
    pub insurance_fee_usd: u128,
    pub accounting_cursor: usize,
    pub accounting_applied: bool,
    pub status: PlanStatus,
    pub total_positions: usize,
    pub balance_domain: BalanceDomain,
}

impl From<&SettlementPlan> for SettlementStatusView {
    fn from(plan: &SettlementPlan) -> Self {
        Self {
            series_id: plan.series_id.clone(),
            settlement: plan.settlement.clone(),
            oracle_source: plan.oracle_source.clone(),
            fee_usd: plan.fee_usd,
            insurance_fee_usd: plan.insurance_fee_usd,
            accounting_cursor: plan.accounting_cursor,
            accounting_applied: plan.accounting_applied,
            status: plan.status.clone(),
            total_positions: plan.positions.len(),
            balance_domain: plan.balance_domain,
        }
    }
}

/// Unique key for a reassignment plan: the principal being moved away from,
/// plus the controller-provided identifier of the reassignment.
pub type ReassignmentKey = (User, String);

/// Input parameters for creating a [`ReassignmentPlan`].
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct ReassignmentPlanParams {
    /// Controller-provided unique identifier for idempotency.
    pub reassignment_id: String,
    /// The principal the account is moved away from.
    pub old_owner: User,
    /// The principal the account is moved to.
    pub new_owner: User,
    /// The custody assets to drain from the old owner's subaccounts.
    pub asset_ids: Vec<AssetId>,
}

/// The state of the custody drain for one asset of a [`ReassignmentPlan`].
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct CustodySweep {
    /// The asset whose custody subaccount is being drained.
    pub asset_id: AssetId,
    /// Tokens moved to the new owner's subaccount, net of the ledger fee.
    /// `None` while the sweep is outstanding, `Some(0)` when the old subaccount
    /// held less than a fee's worth and nothing was worth moving.
    pub moved_amount: Option<u128>,
    /// Proof of the settled transfer; `None` when nothing was moved.
    pub receipt: Option<PaymentReceipt>,
}

/// A plan for moving a whole clearing account from one principal to another.
///
/// The internal re-key happens atomically when the plan is created; the plan
/// then tracks the on-ledger custody drain that follows it, so an interrupted
/// reassignment can be resumed by replaying the same `reassignment_id`.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct ReassignmentPlan {
    pub reassignment_id: String,
    pub old_owner: User,
    pub new_owner: User,
    pub status: PlanStatus,
    /// When the plan was created. Unlike the deposit and withdrawal plans this
    /// is **not** used as a ledger idempotency key: each sweep attempt re-reads
    /// the source subaccount and moves exactly what it finds, which is already
    /// proof against a lost response, and a plan resumed after the ledger's
    /// transaction window would fail forever on a stale `created_at_time`.
    pub created_ns: u64,
    /// One entry per custody asset, in the order they are drained.
    pub sweeps: Vec<CustodySweep>,
}

impl ReassignmentPlan {
    /// Retrieves an existing reassignment plan or creates a new one if it
    /// doesn't exist.
    #[must_use]
    pub fn get_or_create(params: ReassignmentPlanParams) -> Self {
        REASSIGNMENT_PLANS.with(|m| {
            let mut m = m.borrow_mut();

            let key: ReassignmentKey = (params.old_owner, params.reassignment_id.clone());

            if let Some(existing) = m.get(&key) {
                return existing.clone();
            }

            let plan = ReassignmentPlan {
                reassignment_id: params.reassignment_id,
                old_owner: params.old_owner,
                new_owner: params.new_owner,
                status: PlanStatus::Planned,
                created_ns: now_ns(),
                sweeps: params
                    .asset_ids
                    .into_iter()
                    .map(|asset_id| CustodySweep {
                        asset_id,
                        moved_amount: None,
                        receipt: None,
                    })
                    .collect(),
            };

            m.insert(key, plan.clone());
            plan
        })
    }
}

#[cfg(test)]
mod tests {
    use shared::constants::{HOUR_NS, MINUTE_NS};

    use super::{retry_decision, RetryDecision, TransferRetry, MAX_AUTOMATIC_TRANSFER_ATTEMPTS};

    fn after(attempts: u32, last_attempt_ns: u64) -> Option<TransferRetry> {
        Some(TransferRetry {
            attempts,
            last_attempt_ns,
        })
    }

    #[test]
    fn a_plan_that_never_tried_is_due() {
        assert_eq!(retry_decision(None, 0), RetryDecision::Due);
    }

    #[test]
    fn the_wait_doubles_with_each_attempt() {
        let start = 1_000 * HOUR_NS;
        for (attempts, wait) in [(1, 5 * MINUTE_NS), (2, 10 * MINUTE_NS), (3, 20 * MINUTE_NS)] {
            let retry = after(attempts, start);
            assert_eq!(
                retry_decision(retry.as_ref(), start + wait - 1),
                RetryDecision::Wait
            );
            assert_eq!(
                retry_decision(retry.as_ref(), start + wait),
                RetryDecision::Due
            );
        }
    }

    #[test]
    fn the_wait_never_exceeds_four_hours() {
        let start = 1_000 * HOUR_NS;
        let retry = after(MAX_AUTOMATIC_TRANSFER_ATTEMPTS - 1, start);
        assert_eq!(
            retry_decision(retry.as_ref(), start + 4 * HOUR_NS),
            RetryDecision::Due
        );
    }

    #[test]
    fn automatic_attempts_are_capped() {
        let retry = after(MAX_AUTOMATIC_TRANSFER_ATTEMPTS, 0);
        assert_eq!(
            retry_decision(retry.as_ref(), u64::MAX),
            RetryDecision::GiveUp
        );
    }
}
