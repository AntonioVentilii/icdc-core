use candid::{CandidType, Deserialize};
use serde::Serialize;

/// Errors related to Asset interactions.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum AssetError {
    /// Failed to transfer tokens/assets.
    TransferError(String),
    /// The ledger processed the transfer request and refused it, so this call
    /// moved nothing (an earlier attempt with other arguments may have).
    LedgerRejected {
        /// The ledger method that refused the request.
        method: String,
        /// The ledger's rejection, as it reported it.
        reason: String,
    },
    /// The ledger refused the transfer because its `created_at_time` lies
    /// before the ledger's deduplication window. This call moved nothing, and
    /// the ledger will refuse every later copy of the same transfer too.
    TransferExpired {
        /// The ledger method that refused the request.
        method: String,
    },
    /// The ledger offers no history this canister can read: neither the
    /// ICRC-3 block log (`icrc3_get_blocks`) nor the ICP ledger's
    /// `query_blocks`. A transfer on it could not be resolved if its answer
    /// were lost, so none is sent until the ledger offers one of the two.
    LedgerHistoryUnsupported {
        /// What the ledger was asked and what it answered.
        reason: String,
    },
    /// The asset variant is incompatible with the current handler.
    InvalidAssetForHandler,
    /// The specified asset is not supported.
    UnsupportedAsset,
    /// A cross-canister or RPC call failed.
    CallError {
        /// The name of the method that failed.
        method: String,
        /// The rejection code from the IC or error code from RPC.
        code: i32,
        /// The rejection/error message.
        message: String,
    },
    /// The account has insufficient funds for the operation.
    InsufficientBalance {
        /// The current balance of the account.
        balance: u128,
        /// The amount required for the operation.
        required: u128,
    },
    /// Overflow during internal balance calculations.
    MathOverflow,
    /// The asset identifier is invalid or incorrectly formatted.
    InvalidAssetId(String),
}

impl AssetError {
    /// Whether this error proves the call that returned it moved no funds.
    ///
    /// Only a decoded ledger rejection does. A failed or undecodable call may
    /// have executed the transfer, so every other error leaves the outcome
    /// unknown.
    #[must_use]
    pub fn moved_nothing(&self) -> bool {
        matches!(
            self,
            Self::LedgerRejected { .. } | Self::TransferExpired { .. }
        )
    }

    /// Whether the ledger said this transfer can no longer execute: no copy of
    /// it, sent earlier or later, will be accepted from now on.
    #[must_use]
    pub fn is_expired(&self) -> bool {
        matches!(self, Self::TransferExpired { .. })
    }
}
