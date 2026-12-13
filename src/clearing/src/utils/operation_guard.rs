use shared::types::AssetId;

use crate::{
    memory::IN_FLIGHT_OPERATIONS,
    types::{trade::TransferId, user::User},
};

/// What an [`OperationGuard`] serialises: two calls holding the same key never
/// run interleaved across an await.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum OperationKey {
    /// A user's deposits and withdrawals of one collateral asset. Keyed on the
    /// asset rather than the request id, so two different requests cannot
    /// interleave and act on reads (equity, balances) made stale by the other.
    UserAsset {
        /// The account owner.
        user: User,
        /// The collateral asset moved.
        asset_id: AssetId,
    },
    /// One fund withdrawal plan, keyed by its controller-provided request id.
    FundWithdrawal {
        /// The request id of the plan.
        request_id: String,
    },
    /// One position transfer leaving this clearing, keyed by its id: two calls never drive the
    /// same transfer at once.
    PositionTransfer {
        /// The id of the transfer.
        transfer_id: TransferId,
    },
    /// The beat of the risk engine (`crate::risk::heartbeat`): a beat awaits the Exchange Rate
    /// Canister between its two messages, and the next one never starts while it does.
    Heartbeat,
}

/// Another call holding the same [`OperationKey`] is still in flight.
#[derive(Clone, Debug)]
pub struct OperationInProgress {
    /// The key that is already taken.
    pub key: OperationKey,
}

/// Holds an [`OperationKey`] for the lifetime of one call and releases it on
/// drop, including when the call returns early with an error or traps after an
/// await (the IC drops the suspended future during cleanup).
///
/// The taken keys are volatile state: an upgrade discards every in-flight call
/// together with the guards they hold.
#[must_use = "the key is released as soon as the guard is dropped"]
pub struct OperationGuard {
    key: OperationKey,
}

impl OperationGuard {
    /// Takes `key`, failing if another call already holds it.
    pub fn acquire(key: OperationKey) -> Result<Self, OperationInProgress> {
        IN_FLIGHT_OPERATIONS.with(|operations| {
            if operations.borrow_mut().insert(key.clone()) {
                Ok(Self { key })
            } else {
                Err(OperationInProgress { key })
            }
        })
    }
}

impl Drop for OperationGuard {
    fn drop(&mut self) {
        IN_FLIGHT_OPERATIONS.with(|operations| {
            operations.borrow_mut().remove(&self.key);
        });
    }
}

#[cfg(test)]
mod tests {
    use candid::Principal;

    use super::{OperationGuard, OperationKey};
    use crate::types::user::User;

    fn user_asset(user_byte: u8, asset_id: &str) -> OperationKey {
        OperationKey::UserAsset {
            user: User(Principal::from_slice(&[user_byte])),
            asset_id: asset_id.to_owned(),
        }
    }

    #[test]
    fn second_acquire_of_the_same_key_fails() {
        let _held = OperationGuard::acquire(user_asset(1, "ICP")).unwrap();

        let err = OperationGuard::acquire(user_asset(1, "ICP")).err().unwrap();
        assert_eq!(err.key, user_asset(1, "ICP"));
    }

    #[test]
    fn different_keys_do_not_block_each_other() {
        let _icp = OperationGuard::acquire(user_asset(2, "ICP")).unwrap();
        let _usdc = OperationGuard::acquire(user_asset(2, "ckUSDC")).unwrap();
        let _other_user = OperationGuard::acquire(user_asset(3, "ICP")).unwrap();
        let _fund = OperationGuard::acquire(OperationKey::FundWithdrawal {
            request_id: "r1".to_owned(),
        })
        .unwrap();
    }

    #[test]
    fn dropping_the_guard_releases_the_key() {
        let key = user_asset(4, "ICP");
        drop(OperationGuard::acquire(key.clone()).unwrap());

        let again = OperationGuard::acquire(key.clone());
        assert!(again.is_ok());
        drop(again);

        // Released twice over: acquiring and dropping is repeatable.
        assert!(OperationGuard::acquire(key).is_ok());
    }
}
