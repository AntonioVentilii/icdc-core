use shared::types::{asset::errors::AssetError, Asset};

use crate::{
    assets::{
        asset::params::{
            AssetBalanceOfParams, AssetTransferFromParams, AssetTransferParams, PlannedTransfer,
        },
        evm, icrc,
        icrc::history::HistoryScan,
        types::AssetAmount,
    },
    memory::CONFIG,
};

/// What a handler answers when asked for the history of a network it cannot
/// read yet.
fn no_history_reader() -> AssetError {
    AssetError::LedgerHistoryUnsupported {
        reason: "no reader for the transfer history of an EVM network".to_owned(),
    }
}

/// A unified handler for different types of assets (e.g., ICRC-1, ICRC-2).
pub enum AssetHandler {
    /// Handler for ICRC compatible tokens.
    Icrc(icrc::IcrcHandler),
    /// Handler for EVM compatible tokens.
    Evm(evm::EvmHandler),
}

impl AssetHandler {
    /// Retrieves the balance of a specific account for the given asset.
    pub async fn balance_of(&self, params: AssetBalanceOfParams<'_>) -> Result<u128, AssetError> {
        match self {
            AssetHandler::Icrc(h) => h.balance_of(params).await,
            AssetHandler::Evm(h) => h.balance_of(params).await,
        }
    }

    /// Transfers a specified amount of the asset from one account to another.
    pub async fn transfer(&self, params: AssetTransferParams<'_>) -> Result<u128, AssetError> {
        match self {
            AssetHandler::Icrc(h) => h.transfer(params).await,
            AssetHandler::Evm(h) => h.transfer(params),
        }
    }

    /// Transfers a specified amount of the asset from a spender's allowance.
    pub async fn transfer_from(
        &self,
        params: AssetTransferFromParams<'_>,
    ) -> Result<u128, AssetError> {
        match self {
            AssetHandler::Icrc(h) => h.transfer_from(params).await,
            AssetHandler::Evm(h) => h.transfer_from(params),
        }
    }

    /// Sends `transfer` as its plan holds it: the same amount, accounts, memo
    /// and `created_at_time` on every attempt, so the ledger deduplicates a
    /// resend.
    pub async fn send(&self, transfer: &PlannedTransfer<'_>) -> Result<u128, AssetError> {
        let amount = AssetAmount::Fixed(transfer.amount);
        let created_at_time_ns = Some(transfer.created_at_time_ns);
        match &transfer.spender {
            Some(spender) => {
                self.transfer_from(AssetTransferFromParams {
                    asset: transfer.asset,
                    spender: spender.clone(),
                    from: transfer.from.clone(),
                    to: transfer.to.clone(),
                    amount,
                    created_at_time_ns,
                    memo: transfer.memo.clone(),
                })
                .await
            }
            None => {
                self.transfer(AssetTransferParams {
                    asset: transfer.asset,
                    asset_id: transfer.asset_id,
                    from: transfer.from.clone(),
                    to: transfer.to.clone(),
                    amount,
                    created_at_time_ns,
                    memo: transfer.memo.clone(),
                })
                .await
            }
        }
    }

    /// Searches the ledger's history for `transfer`, from block `from_block`
    /// on.
    pub async fn find(
        &self,
        transfer: &PlannedTransfer<'_>,
        from_block: u64,
    ) -> Result<HistoryScan, AssetError> {
        match self {
            AssetHandler::Icrc(h) => h.find(transfer, from_block).await,
            AssetHandler::Evm(_) => Err(no_history_reader()),
        }
    }

    /// Checks that a transfer of `asset` could be found in its ledger's
    /// history. A plan sends nothing on an asset that fails this: an answer
    /// lost on it could never be resolved.
    pub async fn ensure_history(&self, asset: &Asset) -> Result<(), AssetError> {
        match self {
            AssetHandler::Icrc(h) => h.ensure_history(asset).await,
            AssetHandler::Evm(_) => Err(no_history_reader()),
        }
    }

    /// Whether the ledger says `transfer` lies before its deduplication
    /// window and can no longer execute. Never sends the transfer itself.
    pub async fn probe_expired(&self, transfer: &PlannedTransfer<'_>) -> Result<bool, AssetError> {
        match self {
            AssetHandler::Icrc(h) => {
                h.probe_expired(transfer.asset, transfer.created_at_time_ns)
                    .await
            }
            AssetHandler::Evm(_) => Err(no_history_reader()),
        }
    }

    /// Retrieves the transfer fee for the given asset.
    pub async fn get_fee(&self, asset: &Asset) -> Result<u128, AssetError> {
        match self {
            AssetHandler::Icrc(h) => h.get_fee(asset).await,
            AssetHandler::Evm(h) => h.get_fee(asset),
        }
    }
}

/// Returns the appropriate [`AssetHandler`] for a given [`Asset`].
pub fn get_handler(asset: &Asset) -> Result<AssetHandler, AssetError> {
    match asset {
        Asset::Icrc(_) => Ok(AssetHandler::Icrc(icrc::IcrcHandler)),
        Asset::NativeEvm(_) | Asset::Erc20(_) => {
            let config = CONFIG.with(|c| c.borrow().clone());

            Ok(AssetHandler::Evm(evm::EvmHandler::new(
                config.evm_rpc,
                config.signer_canister,
            )))
        }
    }
}
