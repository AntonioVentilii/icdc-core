use candid::{CandidType, Deserialize, Nat, Principal};
use icrc_ledger_types::icrc1::transfer::BlockIndex;
use serde::Serialize;

use crate::{
    constants::{DAY_NS, MINUTE_NS},
    impl_from_result,
};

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

/// How long the minter keeps a mint request, counted from the request's
/// `created_at_time`. A request older than this is refused, so a request
/// whose record is gone can never be accepted again; it is longer than the
/// deduplication window of the ledgers, which refuse such a transfer as too
/// old well before.
pub const MINT_REQUEST_RETENTION_NS: u64 = 7 * DAY_NS;

/// How far ahead of the minter's clock the `created_at_time` of a request may
/// lie.
pub const MINT_CREATED_AT_DRIFT_NS: u64 = MINUTE_NS;

/// A request to mint `amount` to `to`.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct MintParams {
    pub to: Principal,
    pub amount: Nat,
    /// The caller's name for this mint, unique per mint, between 1 and
    /// [`MAX_MINT_REQUEST_KEY_BYTES`] bytes.
    pub request_key: String,
    /// When the caller created the request, in nanoseconds since the epoch.
    /// The caller keeps it with the key and sends both again on a retry: the
    /// two are the memo and the `created_at_time` of the ledger transfer, so
    /// a retry is the same transfer and mints nothing more. It must lie
    /// within [`MINT_REQUEST_RETENTION_NS`] before the minter's clock.
    pub created_at_time_ns: u64,
}

/// What the minter keeps of a mint request, under its key, for
/// [`MINT_REQUEST_RETENTION_NS`].
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct MintRequest {
    pub to: Principal,
    pub amount: Nat,
    /// The `created_at_time` of the request, carried by every transfer of it.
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
