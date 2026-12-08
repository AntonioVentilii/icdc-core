use std::collections::BTreeMap;

use candid::Nat;
use shared::types::minter::{
    Config, MintParams, MintRequest, UpgradeArg, MAX_MINT_REQUEST_KEY_BYTES,
    MINT_CREATED_AT_DRIFT_NS, MINT_REQUEST_RETENTION_NS,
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

/// Finds the request `params` names, or records it, at the minter's time
/// `now`.
///
/// A request is accepted while its `created_at_time` lies within the
/// retention before `now` (and not ahead of it beyond the drift). Records
/// older than the retention are dropped here, and a request that old is
/// refused, so a request whose record is gone can never be accepted again. A
/// key is bound to the recipient, the amount and the `created_at_time` it was
/// first seen with: a call that repeats it with others is refused, since the
/// ledger would take it for a new transfer.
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
    let created = params.created_at_time_ns;
    if is_past_retention(created, now) {
        return Err(format!(
            "request_key {key}: created_at_time_ns is older than the minter keeps requests; a \
             ledger refuses a transfer that old, so the request mints nothing"
        ));
    }
    if created > now.saturating_add(MINT_CREATED_AT_DRIFT_NS) {
        return Err(format!(
            "request_key {key}: created_at_time_ns is ahead of the minter's clock"
        ));
    }

    requests.retain(|_, request| !is_past_retention(request.created_at_time_ns, now));
    let request = requests.entry(key.clone()).or_insert_with(|| MintRequest {
        to: params.to,
        amount: params.amount.clone(),
        created_at_time_ns: created,
        block_index: None,
    });
    if request.to != params.to
        || request.amount != params.amount
        || request.created_at_time_ns != created
    {
        return Err(format!(
            "request_key {key} already names a mint with another recipient, amount or \
             created_at_time_ns"
        ));
    }
    Ok(request.clone())
}

/// Whether a request created at `created_at_time_ns` is older, at `now`, than
/// the minter keeps requests.
fn is_past_retention(created_at_time_ns: u64, now: u64) -> bool {
    now.saturating_sub(created_at_time_ns) > MINT_REQUEST_RETENTION_NS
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
    use shared::types::minter::{
        Config, MintParams, MintRequest, MINT_CREATED_AT_DRIFT_NS, MINT_REQUEST_RETENTION_NS,
    };

    use super::{claim_mint_request, MintInFlight};

    const NOW: u64 = 100 * MINT_REQUEST_RETENTION_NS;

    fn params(key: &str, amount: u64, created_at_time_ns: u64) -> MintParams {
        MintParams {
            to: Principal::from_slice(&[1]),
            amount: Nat::from(amount),
            request_key: key.to_owned(),
            created_at_time_ns,
        }
    }

    #[test]
    fn a_repeated_request_is_the_same_request() {
        let mut requests = BTreeMap::new();

        let first = claim_mint_request(&mut requests, &params("a", 5, NOW), NOW).unwrap();
        let again = claim_mint_request(&mut requests, &params("a", 5, NOW), NOW + 900).unwrap();

        assert_eq!(first.created_at_time_ns, NOW);
        assert_eq!(again, first);
        assert_eq!(requests.len(), 1);

        // Another key is another mint.
        claim_mint_request(&mut requests, &params("b", 5, NOW), NOW + 900).unwrap();
        assert_eq!(requests.len(), 2);
    }

    #[test]
    fn a_key_cannot_name_another_recipient_amount_or_time() {
        let mut requests = BTreeMap::new();
        claim_mint_request(&mut requests, &params("a", 5, NOW), NOW).unwrap();

        assert!(claim_mint_request(&mut requests, &params("a", 6, NOW), NOW).is_err());
        assert!(claim_mint_request(&mut requests, &params("a", 5, NOW - 1), NOW).is_err());
        let mut elsewhere = params("a", 5, NOW);
        elsewhere.to = Principal::from_slice(&[2]);
        assert!(claim_mint_request(&mut requests, &elsewhere, NOW).is_err());
        assert_eq!(requests["a"].amount, Nat::from(5_u64));
    }

    #[test]
    fn a_key_is_between_one_and_thirty_two_bytes() {
        let mut requests = BTreeMap::new();

        assert!(claim_mint_request(&mut requests, &params("", 5, NOW), NOW).is_err());
        assert!(claim_mint_request(&mut requests, &params(&"k".repeat(33), 5, NOW), NOW).is_err());
        assert!(requests.is_empty());
        assert!(claim_mint_request(&mut requests, &params(&"k".repeat(32), 5, NOW), NOW).is_ok());
    }

    /// Records are kept for the retention and no longer, and a request is
    /// accepted exactly as long as its record would be kept: once the record
    /// is gone, the same request is refused instead of minting again.
    #[test]
    fn a_request_whose_record_was_dropped_is_refused() {
        let mut requests = BTreeMap::new();
        claim_mint_request(&mut requests, &params("old", 5, NOW), NOW).unwrap();
        let at_the_limit = NOW + MINT_REQUEST_RETENTION_NS;

        // Still kept, and still the same request, at the limit.
        claim_mint_request(&mut requests, &params("new", 5, at_the_limit), at_the_limit).unwrap();
        assert!(requests.contains_key("old"));
        assert!(claim_mint_request(&mut requests, &params("old", 5, NOW), at_the_limit).is_ok());

        // One nanosecond later the record goes, and the request with it.
        let past = at_the_limit + 1;
        claim_mint_request(&mut requests, &params("newer", 5, past), past).unwrap();
        assert!(!requests.contains_key("old"));
        assert!(claim_mint_request(&mut requests, &params("old", 5, NOW), past).is_err());
        assert!(!requests.contains_key("old"));
        assert_eq!(requests.len(), 2);
    }

    #[test]
    fn a_request_from_the_future_is_refused() {
        let mut requests = BTreeMap::new();
        let drift = MINT_CREATED_AT_DRIFT_NS;

        assert!(claim_mint_request(&mut requests, &params("a", 5, NOW + drift), NOW).is_ok());
        assert!(claim_mint_request(&mut requests, &params("b", 5, NOW + drift + 1), NOW).is_err());
        assert_eq!(requests.len(), 1);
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
