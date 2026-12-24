use candid::{CandidType, Nat};
use serde::{Deserialize, Serialize};
use shared::types::{asset::errors::AssetError, AssetId};

use crate::{
    account::reassignment::ReassignmentConflict,
    types::{
        errors::{AmountOverflow, CommonError},
        payment::PendingReason,
        user::User,
    },
    utils::operation_guard::OperationInProgress,
};

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum WithdrawFundError {
    Common(CommonError),
    InsufficientFunds,
    TransferFailed(String),
    /// The insurance fund backs the default waterfall and is never withdrawn
    /// through an administrative path; only the waterfall draws on it.
    InsuranceFundLocked,
    /// Another call on the same withdrawal request is still in flight; retry
    /// once it has returned.
    OperationInProgress,
    /// The transfer was sent and its outcome is not known yet. The fund stays
    /// deducted until the ledger pays it or its history proves that it did
    /// not; the automatic resume, or the same request again, runs another
    /// pass.
    TransferUnresolved(PendingReason),
}

impl From<OperationInProgress> for WithdrawFundError {
    fn from(_: OperationInProgress) -> Self {
        Self::OperationInProgress
    }
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum CancelFundWithdrawalError {
    Common(CommonError),
    PlanNotFound,
    InvalidPlanStatus,
    /// The withdrawal is being executed right now; cancelling it could refund
    /// a transfer that is about to land.
    OperationInProgress,
    /// The ledger's history holds the transfer: the withdrawal was paid, in
    /// this block, and is now recorded as such.
    AlreadyPaid {
        block_index: Nat,
    },
    /// The transfer was sent and the ledger's history does not settle yet
    /// whether it happened, so nothing is given back to the fund. Cancel
    /// again later; the reason says what is missing.
    TransferUnresolved(PendingReason),
    /// The plan's asset is no longer listed, so its ledger cannot be asked.
    AssetNotFound,
}

impl From<AmountOverflow> for WithdrawFundError {
    fn from(overflow: AmountOverflow) -> Self {
        Self::Common(overflow.into())
    }
}

impl From<AmountOverflow> for CancelFundWithdrawalError {
    fn from(overflow: AmountOverflow) -> Self {
        Self::Common(overflow.into())
    }
}

impl From<OperationInProgress> for CancelFundWithdrawalError {
    fn from(_: OperationInProgress) -> Self {
        Self::OperationInProgress
    }
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum UpdateAssetPriceError {
    Common(CommonError),
    AssetNotFound,
    OracleNotConfigured,
    AssetMetricsNotInitialized,
    /// The asset is priced by a risk index (`get_index`), not by an oracle.
    PricedByIndex,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum RegisterIcrcAssetError {
    Common(CommonError),
    AssetAlreadyExists,
    VusdCannotBeCollateral,
    /// `allowed_balance_domains` was empty or could not be normalized.
    InvalidAllowedBalanceDomains,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum UpdateCollateralAllowedDomainsError {
    AssetNotFound,
    InvalidAllowedBalanceDomains,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum RefreshIcrcAssetMetadataError {
    Common(CommonError),
    AssetNotFound,
    NotAnIcrcAsset,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum ReassignAccountError {
    Common(CommonError),
    /// `old_owner` and `new_owner` are the same principal.
    SameOwner,
    /// `old_owner` has no clearing account to reassign.
    AccountNotFound,
    /// `new_owner` already has clearing state; this primitive reassigns, it never merges.
    TargetAccountNotEmpty,
    /// `old_owner` has resting limit orders; they must be cancelled first so the
    /// book's ownership assumptions are never mutated behind its back. A
    /// controller can cancel them with `admin_cancel_limit_orders` when the old
    /// principal can no longer sign.
    OpenOrdersExist,
    /// `old_owner` or `new_owner` has non-finalised deposit, withdrawal, settlement,
    /// or domain-migration plans that would act on the wrong owner mid-flight.
    InFlightPlansExist,
    /// `old_owner` has a position held by a transfer to another clearing that waits for its
    /// answer (the offer names the old principal), or a proof left by the earlier transfer flow.
    PendingPositionTransfersExist,
    /// One of the two principals is anonymous. Every account, position, deposit,
    /// and withdrawal API rejects the anonymous caller, so an account assigned to
    /// it would be permanently unreachable.
    AnonymousOwner,
    /// One of the two principals is the default fund's account, which belongs to the clearing
    /// canister and is never reassigned.
    DefaultFundAccount,
    /// Another reassignment touching one of the two principals has not finalised.
    /// Replay that one's `reassignment_id` to resume it.
    ReassignmentInProgress,
    /// The `reassignment_id` is already in use for `old_owner` with a different
    /// `new_owner`.
    ReassignmentIdReused,
    /// The account holds an asset whose custody this canister cannot move
    /// on-chain, so the funds would be stranded under the old principal.
    UnsupportedCustodyAsset {
        asset_id: AssetId,
    },
    /// A custody sweep did not settle. The re-key already happened and the plan
    /// is still pending: replay the same `reassignment_id` to resume the sweep.
    CustodyTransferFailed {
        asset_id: AssetId,
        error: AssetError,
    },
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum AdminCancelLimitOrdersError {
    Common(CommonError),
    /// `owner` is the anonymous principal, which can never hold orders.
    AnonymousOwner,
    /// A reassignment touching `owner` has not finalised; cancelling under a
    /// locked principal would act on an account that is mid-move.
    AccountUnderReassignment {
        /// The principal whose account is being reassigned.
        user: User,
    },
}

impl From<ReassignmentConflict> for AdminCancelLimitOrdersError {
    fn from(conflict: ReassignmentConflict) -> Self {
        Self::AccountUnderReassignment {
            user: conflict.user,
        }
    }
}
