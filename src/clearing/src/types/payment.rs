use core::iter::once;

use candid::{CandidType, Nat};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use shared::types::asset::errors::AssetError;

/// Mechanism for ensuring idempotency in ledger payments.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum PaymentIdempotency {
    /// Uses the ICRC `created_at_time` field to prevent duplicate transfers.
    IcrcCreatedAtTimeNs(u64),
}
impl PaymentIdempotency {
    /// The `created_at_time` every transfer of the plan carries.
    #[must_use]
    pub fn created_at_time_ns(&self) -> u64 {
        match self {
            PaymentIdempotency::IcrcCreatedAtTimeNs(time) => *time,
        }
    }

    /// Converts the idempotency key to an optional timestamp in nanoseconds.
    #[must_use]
    pub fn to_created_at_time_ns(&self) -> Option<u64> {
        match self {
            PaymentIdempotency::IcrcCreatedAtTimeNs(time) => Some(*time),
        }
    }
}
impl From<u64> for PaymentIdempotency {
    fn from(value: u64) -> Self {
        PaymentIdempotency::IcrcCreatedAtTimeNs(value)
    }
}

/// Proof of successful payment on a ledger.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum PaymentReceipt {
    /// The block index in which the transfer was recorded.
    IcrcBlockIndex(Nat),
}
impl PaymentReceipt {
    #[must_use]
    pub fn block_index(&self) -> Nat {
        match self {
            PaymentReceipt::IcrcBlockIndex(index) => index.clone(),
        }
    }
}
impl From<Nat> for PaymentReceipt {
    fn from(value: Nat) -> Self {
        PaymentReceipt::IcrcBlockIndex(value)
    }
}

/// The memo of a plan's ledger transfer: the SHA-256 of the kind of plan and
/// the parts of its key, each prefixed by its length so two keys never share
/// a memo. It fits the 32 bytes every ICRC-1 ledger accepts, and it is the
/// same on every attempt, so the ledger deduplicates a resend and the transfer
/// can be found in the ledger's history.
#[must_use]
pub fn transfer_memo(kind: &str, parts: &[&[u8]]) -> Vec<u8> {
    let mut hasher = Sha256::new();
    for part in once(kind.as_bytes()).chain(parts.iter().copied()) {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part);
    }
    hasher.finalize().to_vec()
}

/// What a plan records about its ledger transfer, so that an attempt whose
/// outcome is unknown is resolved against the ledger's history.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TransferTrace {
    /// The memo every attempt carries. `None` on a plan whose first attempts
    /// were sent before memos existed: a resend must repeat them exactly.
    pub memo: Option<Vec<u8>>,
    /// The transfer is in no block below this index: the blocks below it
    /// either existed before the first attempt or have been searched.
    pub next_block: u64,
    /// The ledger has refused the transfer as too old, so it can no longer
    /// execute: once the history up to the tip has been searched without
    /// finding it, it is proven not to have happened.
    pub expired: bool,
    /// Why the transfer is still unresolved after the last pass, if it is.
    pub pending: Option<PendingReason>,
}

/// Why a plan's transfer is still unresolved.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum PendingReason {
    /// The transfer was sent and its outcome is unknown: the call failed in
    /// transit or its answer could not be read.
    OutcomeUnknown { error: AssetError },
    /// The ledger refused this attempt, but an earlier one is unresolved, so
    /// nothing is undone before the ledger's history settles it.
    RefusedWhileUnresolved { error: AssetError },
    /// This pass could not settle the outcome from the ledger: its history has no
    /// reader, a call to read it or to ask whether the transfer expired failed, or
    /// an answer made no sense. The next pass asks again.
    HistoryUnavailable { error: AssetError },
    /// The search of the ledger's history has not reached the tip yet; the
    /// next pass continues from `next_block`.
    Reconciling { next_block: u64, log_length: u64 },
    /// The ledger's history does not hold the transfer, and the ledger can
    /// still execute it. It is resolved once the ledger pays it or refuses it
    /// as too old.
    NotInHistoryYet,
}

/// How a ledger's history is read to find a transfer in it.
#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum LedgerHistory {
    /// The ICRC-3 block log (`icrc3_get_blocks`).
    Icrc3,
    /// The ICP ledger's block log (`query_blocks`).
    IcpQueryBlocks,
}
