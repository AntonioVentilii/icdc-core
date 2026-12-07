use std::collections::BTreeMap;

use candid::Nat;
use shared::types::minter::{
    Config, MintParams, MintRequest, UpgradeArg, MAX_MINT_REQUEST_KEY_BYTES,
};

use crate::state::memory::{CONFIG, MINTS_IN_FLIGHT, MINT_REQUESTS};

pub mod memory;

pub fn read_config() -> Result<Config, String> {
    CONFIG.with(|c| {
        c.borrow()
            .clone()
            .ok_or_else(|| "Config not initialised".to_owned())
    })
}

pub fn set_config(config: Config) {
    CONFIG.with(|c| {
        *c.borrow_mut() = Some(config);
    });
}

/// Applies an upgrade argument on top of the restored config, overriding only
/// the fields that are set. Fields left as `None` keep their persisted value.
pub fn apply_upgrade(arg: UpgradeArg) {
    CONFIG.with(|c| {
        if let Some(config) = c.borrow_mut().as_mut() {
            if let Some(ledger_canister) = arg.ledger_canister {
                config.ledger_canister = ledger_canister;
            }
            if let Some(authorized_callers) = arg.authorized_callers {
                config.authorized_callers = authorized_callers;
            }
        }
    });
}

/// Finds the request `params` names, or records it with `now` as the
/// `created_at_time` of its transfer.
///
/// A key is bound to the recipient and the amount it was first seen with: a
/// call that repeats it with others is refused, since the ledger would take it
/// for a new transfer.
pub fn claim_mint_request(
    requests: &mut BTreeMap<String, MintRequest>,
    params: &MintParams,
    now: u64,
) -> Result<MintRequest, String> {
    let key = &params.request_key;
    if key.is_empty() || key.len() > MAX_MINT_REQUEST_KEY_BYTES {
        return Err(format!(
            "request_key must be between 1 and {MAX_MINT_REQUEST_KEY_BYTES} bytes"
        ));
    }

    let request = requests.entry(key.clone()).or_insert_with(|| MintRequest {
        to: params.to,
        amount: params.amount.clone(),
        created_at_time_ns: now,
        block_index: None,
    });
    if request.to != params.to || request.amount != params.amount {
        return Err(format!(
            "request_key {key} already names a mint with another recipient or amount"
        ));
    }
    Ok(request.clone())
}

/// Records the block the ledger put the mint of `key` in.
pub fn record_mint_block(key: &str, block_index: Nat) {
    MINT_REQUESTS.with(|requests| {
        if let Some(request) = requests.borrow_mut().get_mut(key) {
            request.block_index = Some(block_index);
        }
    });
}

/// Holds a request key while its mint awaits the ledger, so a second call on
/// the same key does not send alongside the first. Released on drop.
pub struct MintInFlight(String);

impl MintInFlight {
    pub fn acquire(key: &str) -> Result<Self, String> {
        if MINTS_IN_FLIGHT.with(|keys| keys.borrow_mut().insert(key.to_owned())) {
            Ok(Self(key.to_owned()))
        } else {
            Err(format!(
                "request_key {key}: a mint is in progress, retry once it has returned"
            ))
        }
    }
}

impl Drop for MintInFlight {
    fn drop(&mut self) {
        MINTS_IN_FLIGHT.with(|keys| keys.borrow_mut().remove(&self.0));
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use candid::{decode_args, encode_args, Nat, Principal};
    use shared::types::minter::{Config, MintParams, MintRequest};

    use super::{claim_mint_request, MintInFlight};

    fn params(key: &str, amount: u64) -> MintParams {
        MintParams {
            to: Principal::from_slice(&[1]),
            amount: Nat::from(amount),
            request_key: key.to_owned(),
        }
    }

    #[test]
    fn a_repeated_key_keeps_its_first_created_at_time() {
        let mut requests = BTreeMap::new();

        let first = claim_mint_request(&mut requests, &params("a", 5), 100).unwrap();
        let again = claim_mint_request(&mut requests, &params("a", 5), 900).unwrap();

        assert_eq!(first.created_at_time_ns, 100);
        assert_eq!(again, first);
        assert_eq!(requests.len(), 1);

        // Another key is another mint.
        let other = claim_mint_request(&mut requests, &params("b", 5), 900).unwrap();
        assert_eq!(other.created_at_time_ns, 900);
    }

    #[test]
    fn a_key_cannot_name_another_recipient_or_amount() {
        let mut requests = BTreeMap::new();
        claim_mint_request(&mut requests, &params("a", 5), 100).unwrap();

        assert!(claim_mint_request(&mut requests, &params("a", 6), 100).is_err());
        let mut elsewhere = params("a", 5);
        elsewhere.to = Principal::from_slice(&[2]);
        assert!(claim_mint_request(&mut requests, &elsewhere, 100).is_err());
        assert_eq!(requests["a"].amount, Nat::from(5_u64));
    }

    #[test]
    fn a_key_is_between_one_and_thirty_two_bytes() {
        let mut requests = BTreeMap::new();

        assert!(claim_mint_request(&mut requests, &params("", 5), 100).is_err());
        assert!(claim_mint_request(&mut requests, &params(&"k".repeat(33), 5), 100).is_err());
        assert!(requests.is_empty());
        assert!(claim_mint_request(&mut requests, &params(&"k".repeat(32), 5), 100).is_ok());
    }

    #[test]
    fn a_key_is_held_by_one_call_at_a_time() {
        let held = MintInFlight::acquire("a").unwrap();

        assert!(MintInFlight::acquire("a").is_err());
        assert!(MintInFlight::acquire("b").is_ok());

        drop(held);
        assert!(MintInFlight::acquire("a").is_ok());
    }

    /// State saved before requests were kept holds the config alone; it still
    /// restores, with no requests.
    #[test]
    fn state_saved_without_requests_restores() {
        let config = Config {
            ledger_canister: Principal::from_slice(&[3]),
            authorized_callers: vec![],
        };
        let saved = encode_args((Some(config.clone()),)).unwrap();

        let (restored, requests): (Option<Config>, Option<BTreeMap<String, MintRequest>>) =
            decode_args(&saved).unwrap();

        assert_eq!(
            restored.map(|config| config.ledger_canister),
            Some(config.ledger_canister)
        );
        assert!(requests.is_none());
    }
}
