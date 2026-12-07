use candid::{CandidType, Deserialize, Nat, Principal};
use icrc_ledger_types::icrc1::transfer::BlockIndex;
use serde::Serialize;

use crate::impl_from_result;

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct Config {
    pub ledger_canister: Principal,
    pub authorized_callers: Vec<Principal>,
}

/// Argument supplied to the minter canister on install and upgrade.
///
/// Mirrors the ICRC ledger-suite `LedgerArg` convention: `Init` carries the
/// full configuration required on first install, while `Upgrade` carries only
/// the fields an operator wants to change. On upgrade the persisted [`Config`]
/// is restored from stable memory first, so `Upgrade(None)` keeps the existing
/// configuration untouched.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum MinterArg {
    Init(Config),
    Upgrade(Option<UpgradeArg>),
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug, Default)]
pub struct UpgradeArg {
    pub ledger_canister: Option<Principal>,
    pub authorized_callers: Option<Vec<Principal>>,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum ConfigResult {
    Ok(Config),
    Err(String),
}

impl_from_result!(ConfigResult, Config, String);

/// The longest request key a mint accepts, in bytes: the key travels as the
/// memo of the ledger transfer, and 32 bytes is what every ICRC-1 ledger
/// accepts.
pub const MAX_MINT_REQUEST_KEY_BYTES: usize = 32;

/// A request to mint `amount` to `to`.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct MintParams {
    pub to: Principal,
    pub amount: Nat,
    /// The caller's name for this mint, unique per mint, between 1 and
    /// [`MAX_MINT_REQUEST_KEY_BYTES`] bytes. A call that repeats a key repeats
    /// the same mint: it returns the block of the first one instead of minting
    /// again, and it must name the same `to` and `amount`.
    pub request_key: String,
}

/// What the minter keeps of a mint request, under its key.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct MintRequest {
    pub to: Principal,
    pub amount: Nat,
    /// The `created_at_time` every transfer of this request carries, set
    /// when the key was first seen, so the ledger deduplicates a resend.
    pub created_at_time_ns: u64,
    /// The block the ledger recorded the mint in, once known.
    pub block_index: Option<BlockIndex>,
}

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum MintResult {
    Ok(BlockIndex),
    Err(String),
}

impl_from_result!(MintResult, BlockIndex, String);
