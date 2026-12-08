use shared::types::{Asset, AssetId};

use crate::{assets::types::AssetAmount, types::account::AssetAccount};

/// Parameters for retrieving an asset balance.
pub struct AssetBalanceOfParams<'a> {
    /// The asset to check the balance for.
    pub asset: &'a Asset,
    /// The account to check the balance of.
    pub account: AssetAccount,
}

/// Parameters for a standard asset transfer.
pub struct AssetTransferParams<'a> {
    /// The asset to transfer.
    pub asset: &'a Asset,
    /// The identifier of the asset, used to read and self-heal the cached
    /// transfer fee (see [`crate::assets::icrc::IcrcHandler::transfer`]).
    pub asset_id: &'a AssetId,
    /// The source account.
    pub from: AssetAccount,
    /// The destination account.
    pub to: AssetAccount,
    /// The amount to transfer.
    pub amount: AssetAmount,
    /// Optional timestamp in nanoseconds for ledger idempotency.
    pub created_at_time_ns: Option<u64>,
    /// Optional memo, the same on every attempt of one plan.
    pub memo: Option<Vec<u8>>,
}

/// Parameters for an asset transfer from a spender's allowance.
pub struct AssetTransferFromParams<'a> {
    /// The asset to transfer.
    pub asset: &'a Asset,
    /// The account with the allowance (typically the canister).
    pub spender: AssetAccount,
    /// The source account (owner of the funds).
    pub from: AssetAccount,
    /// The destination account.
    pub to: AssetAccount,
    /// The amount to transfer.
    pub amount: AssetAmount,
    /// Optional timestamp in nanoseconds for ledger idempotency.
    pub created_at_time_ns: Option<u64>,
    /// Optional memo, the same on every attempt of one plan.
    pub memo: Option<Vec<u8>>,
}

/// The one transfer a plan asks a ledger for, as every attempt sends it and
/// as the ledger's history records it.
pub struct PlannedTransfer<'a> {
    /// The asset to transfer.
    pub asset: &'a Asset,
    /// The identifier of the asset, for the cached transfer fee.
    pub asset_id: &'a AssetId,
    /// The account whose allowance is spent, when the transfer is a
    /// `transfer_from`; `None` for a plain transfer.
    pub spender: Option<AssetAccount>,
    /// The source account.
    pub from: AssetAccount,
    /// The destination account.
    pub to: AssetAccount,
    /// The amount to transfer.
    pub amount: u128,
    /// The memo of the plan; `None` only for a plan first sent without one.
    pub memo: Option<Vec<u8>>,
    /// The `created_at_time` of the plan.
    pub created_at_time_ns: u64,
}
