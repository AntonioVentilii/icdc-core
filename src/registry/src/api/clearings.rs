//! The clearing canisters this registry knows. A clearing moves positions only to, and takes
//! them only from, a canister on this list: the Internet Computer tells it which canister is
//! calling, and this list says whether that canister is a clearing.

use candid::Principal;
use ic_cdk_macros::{query, update};

use crate::{guards::caller_is_controller, memory::CLEARING_STORE};

/// Lists `clearing` as a clearing canister. Listing one already listed changes nothing.
///
/// This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
pub fn add_clearing(clearing: Principal) {
    CLEARING_STORE.with(|store| store.borrow_mut().insert(clearing));
}

/// Takes `clearing` off the list of clearing canisters. Removing one not listed changes
/// nothing.
///
/// This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
pub fn remove_clearing(clearing: Principal) {
    CLEARING_STORE.with(|store| store.borrow_mut().remove(&clearing));
}

/// Whether `principal` is a listed clearing canister.
#[query]
#[must_use]
pub fn is_clearing(principal: Principal) -> bool {
    CLEARING_STORE.with(|store| store.borrow().contains(&principal))
}

/// The listed clearing canisters, in principal order.
#[query]
#[must_use]
pub fn list_clearings() -> Vec<Principal> {
    CLEARING_STORE.with(|store| store.borrow().iter().copied().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clearing_is_listed_once_and_removed() {
        let clearing = Principal::from_slice(&[7]);
        CLEARING_STORE.with(|store| store.borrow_mut().clear());
        assert!(!is_clearing(clearing));

        for _ in 0..2 {
            CLEARING_STORE.with(|store| store.borrow_mut().insert(clearing));
            assert!(is_clearing(clearing));
            assert_eq!(list_clearings(), vec![clearing]);
        }

        for _ in 0..2 {
            CLEARING_STORE.with(|store| store.borrow_mut().remove(&clearing));
            assert!(!is_clearing(clearing));
            assert!(list_clearings().is_empty());
        }
    }
}
