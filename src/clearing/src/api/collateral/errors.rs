use candid::CandidType;
use serde::{Deserialize, Serialize};
use shared::types::{asset::errors::AssetError, AssetId, BalanceDomain};

use crate::{
    account::reassignment::ReassignmentConflict,
    types::{
        errors::AmountOverflow,
        payment::PendingReason,
        user::{DepositId, User, WithdrawalId},
    },
    utils::operation_guard::OperationInProgress,
};

/// Errors occurring during collateral deposit.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum DepositCollateralError {
    /// An error occurred while interacting with the asset.
    Asset(AssetError),
    /// Overflow during collateral calculation.
    MathOverflow,
    /// The asset is not permitted in this balance domain.
    DomainNotAllowed {
        domain: BalanceDomain,
        asset_id: AssetId,
    },
    /// The caller's account is being reassigned to another principal; deposits
    /// would land in a custody subaccount that is being drained.
    AccountUnderReassignment {
        /// The principal whose account is being reassigned.
        user: User,
    },
    /// Another deposit or withdrawal of the same asset by the caller is still
    /// in flight; retry once it has returned.
    OperationInProgress,
    /// The deposit id already names a deposit of another asset or amount; a
    /// retry must repeat the original request.
    DepositIdInUse {
        /// The reused deposit id.
        deposit_id: DepositId,
    },
    /// The transfer of this deposit was sent and its outcome is not known
    /// yet. Nothing is credited before the ledger's history shows it; repeat
    /// the same request to run another pass.
    TransferUnresolved(PendingReason),
}

impl From<ReassignmentConflict> for DepositCollateralError {
    fn from(conflict: ReassignmentConflict) -> Self {
        Self::AccountUnderReassignment {
            user: conflict.user,
        }
    }
}

impl From<OperationInProgress> for DepositCollateralError {
    fn from(_: OperationInProgress) -> Self {
        Self::OperationInProgress
    }
}

/// Errors occurring during collateral withdrawal.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum WithdrawCollateralError {
    /// An error occurred while interacting with the asset.
    Asset(AssetError),
    /// The user does not have enough excess margin to withdraw the requested amount.
    InsufficientExcessMargin {
        /// Current excess margin available for withdrawal.
        available: u128,
        /// The amount requested to be withdrawn.
        requested: u128,
    },
    /// Overflow during collateral calculation.
    MathOverflow,
    /// The asset is not permitted in this balance domain.
    DomainNotAllowed {
        domain: BalanceDomain,
        asset_id: AssetId,
    },
    /// The caller's account is being reassigned to another principal; its
    /// custody subaccount is mid-move and cannot pay out.
    AccountUnderReassignment {
        /// The principal whose account is being reassigned.
        user: User,
    },
    /// Another deposit or withdrawal of the same asset by the caller is still
    /// in flight; retry once it has returned.
    OperationInProgress,
    /// The withdrawal id already names a withdrawal of another asset or
    /// amount; a retry must repeat the original request.
    WithdrawalIdInUse {
        /// The reused withdrawal id.
        withdrawal_id: WithdrawalId,
    },
    /// In the balance domain it withdraws from, the account holds collateral priced by, or a
    /// position on a series of, an underlying whose price index is stale: its equity rests on a
    /// price nobody is confirming. Retry once the index is fresh.
    DeleveragingOnly {
        /// The underlying whose index is stale.
        underlying: String,
    },
    /// The transfer of this withdrawal was sent and its outcome is not known
    /// yet. The amount stays reserved until the ledger pays it or its history
    /// proves that it did not; the automatic resume, or the same request
    /// again, runs another pass.
    TransferUnresolved(PendingReason),
}

impl From<ReassignmentConflict> for WithdrawCollateralError {
    fn from(conflict: ReassignmentConflict) -> Self {
        Self::AccountUnderReassignment {
            user: conflict.user,
        }
    }
}

impl From<OperationInProgress> for WithdrawCollateralError {
    fn from(_: OperationInProgress) -> Self {
        Self::OperationInProgress
    }
}

/// Errors occurring during collateral blocking or unblocking.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum BlockingError {
    /// The user does not have enough available balance to block the requested amount.
    InsufficientAvailableBalance {
        /// Current available balance.
        available: u128,
        /// The amount requested to be blocked.
        requested: u128,
    },
    /// The user does not have enough reserved balance to unblock the requested amount.
    InsufficientReservedBalance {
        /// Current reserved balance.
        reserved: u128,
        /// The amount requested to be unblocked.
        requested: u128,
    },
    /// Overflow during calculation.
    MathOverflow,
}

impl From<AmountOverflow> for DepositCollateralError {
    fn from(_: AmountOverflow) -> Self {
        Self::MathOverflow
    }
}

impl From<AmountOverflow> for WithdrawCollateralError {
    fn from(_: AmountOverflow) -> Self {
        Self::MathOverflow
    }
}
