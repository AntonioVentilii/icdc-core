pub mod guards;
pub mod state;
pub mod utils;

use std::collections::BTreeMap;

use candid::Nat;
use ic_cdk::{api::time, call::Call, export_candid, storage, trap};
use ic_cdk_macros::{init, post_upgrade, pre_upgrade, query, update};
use icrc_ledger_types::icrc1::transfer::{BlockIndex, Memo, TransferArg, TransferError};
use serde_bytes::ByteBuf;
use shared::types::minter::{Config, ConfigResult, MintParams, MintRequest, MintResult, MinterArg};

use crate::{
    guards::{caller_is_authorized, caller_is_controller, caller_is_not_anonymous},
    state::{
        apply_upgrade, claim_mint_request,
        memory::{CONFIG, MINT_REQUESTS},
        read_config, record_mint_block, set_config, MintInFlight,
    },
    utils::to_account,
};

#[init]
fn init(arg: MinterArg) {
    match arg {
        MinterArg::Init(config) => set_config(config),
        MinterArg::Upgrade(_) => {
            trap("cannot install minter with an Upgrade argument; expected Init")
        }
    }
}

#[pre_upgrade]
fn pre_upgrade() {
    let config = CONFIG.with(|c| return c.borrow().clone());
    let requests = MINT_REQUESTS.with(|r| return r.borrow().clone());

    #[expect(
        clippy::expect_used,
        reason = "baseline of the quality gate: trapping in an upgrade hook rolls the upgrade back, which is the intended failure"
    )]
    storage::stable_save((config, Some(requests))).expect("Failed to save state");
}

#[post_upgrade]
fn post_upgrade(arg: MinterArg) {
    #[expect(
        clippy::expect_used,
        reason = "baseline of the quality gate: trapping in an upgrade hook rolls the upgrade back, which is the intended failure"
    )]
    // The requests are optional so that state saved before they were kept,
    // which holds the config alone, still restores.
    let (config, requests): (Option<Config>, Option<BTreeMap<String, MintRequest>>) =
        storage::stable_restore().expect("Failed to restore state");

    if config.is_none() {
        trap("no persisted config restored on upgrade; refusing to upgrade into an unconfigured state");
    }
    CONFIG.with(|c| *c.borrow_mut() = config);
    MINT_REQUESTS.with(|r| *r.borrow_mut() = requests.unwrap_or_default());

    match arg {
        MinterArg::Upgrade(Some(upgrade)) => apply_upgrade(upgrade),
        MinterArg::Upgrade(None) => {}
        MinterArg::Init(_) => trap("cannot upgrade minter with an Init argument; expected Upgrade"),
    }
}

#[query(guard = "caller_is_not_anonymous")]
#[must_use]
pub fn config() -> ConfigResult {
    read_config().into()
}

#[update(guard = "caller_is_controller")]
pub fn update_config(config: Config) {
    set_config(config);
}

/// Mints `params.amount` to `params.to`, once per request.
///
/// The request's key is the memo of the ledger transfer and its
/// `created_at_time_ns` the transfer's `created_at_time`, so a call that
/// repeats both sends the same transfer and the ledger answers with the block
/// of the first one instead of minting again. Once that block is known it is
/// returned without asking the ledger.
///
/// An error leaves the request recorded: repeat the call with the same key
/// and time. The minter keeps a request for `MINT_REQUEST_RETENTION_NS` from
/// its `created_at_time_ns` and refuses one older than that, so a request
/// whose record is gone mints nothing. When the ledger refuses the transfer
/// as too old before any answer was recorded, the error says so: whether the
/// first attempt minted is read from the ledger, where the transfer carries
/// the key as its memo.
#[update(guard = "caller_is_authorized")]
pub async fn mint(params: MintParams) -> MintResult {
    mint_impl(params).await.into()
}

async fn mint_impl(params: MintParams) -> Result<BlockIndex, String> {
    let config = read_config()?;
    let key = params.request_key.clone();

    let request =
        MINT_REQUESTS.with(|r| claim_mint_request(&mut r.borrow_mut(), &params, time()))?;
    if let Some(block_index) = request.block_index {
        return Ok(block_index);
    }
    let _in_flight = MintInFlight::acquire(&key)?;

    let arg = TransferArg {
        from_subaccount: None,
        to: to_account(request.to),
        amount: request.amount,
        fee: None,
        memo: Some(Memo(ByteBuf::from(key.clone().into_bytes()))),
        created_at_time: Some(request.created_at_time_ns),
    };

    let response = Call::bounded_wait(config.ledger_canister, "icrc1_transfer")
        .with_args(&(arg,))
        .await
        .map_err(|e| format!("Ledger call failed: {e}"))?;

    let (res,) = response
        .candid_tuple::<(Result<BlockIndex, TransferError>,)>()
        .map_err(|e| format!("Ledger response decode failed: {e}"))?;

    let block_index = settle_mint(&key, res)?;
    record_mint_block(&key, block_index.clone());
    Ok(block_index)
}

/// The block of the mint of `key`, from the ledger's answer: a duplicate is
/// the first transfer, already minted.
fn settle_mint(key: &str, res: Result<Nat, TransferError>) -> Result<BlockIndex, String> {
    match res {
        Ok(block_index)
        | Err(TransferError::Duplicate {
            duplicate_of: block_index,
        }) => Ok(block_index),
        Err(TransferError::TooOld) => Err(format!(
            "request_key {key}: the ledger no longer accepts this transfer (created before its \
             deduplication window) and no answer to it was recorded. The key mints nothing \
             further; look on the ledger for a transfer with this key as its memo"
        )),
        Err(e) => Err(format!("Transfer error: {e:?}")),
    }
}

export_candid!();

#[cfg(test)]
mod tests {
    use candid::Nat;
    use icrc_ledger_types::icrc1::transfer::TransferError;

    use super::settle_mint;

    #[test]
    fn a_duplicate_is_the_first_mint() {
        assert_eq!(settle_mint("k", Ok(Nat::from(7_u8))), Ok(Nat::from(7_u8)));
        assert_eq!(
            settle_mint(
                "k",
                Err(TransferError::Duplicate {
                    duplicate_of: Nat::from(7_u8)
                })
            ),
            Ok(Nat::from(7_u8))
        );
    }

    #[test]
    fn too_old_names_the_key_and_mints_nothing() {
        let err = settle_mint("k-17", Err(TransferError::TooOld)).unwrap_err();
        assert!(err.contains("k-17"), "got {err}");

        let err = settle_mint("k", Err(TransferError::TemporarilyUnavailable)).unwrap_err();
        assert!(err.starts_with("Transfer error"), "got {err}");
    }
}
