use core::time::Duration;

use candid::Principal;
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
use ic_cdk::api::{canister_self, instruction_counter, time};

/// Gap between the timers that re-drive several durable plans after an upgrade
/// or on a heartbeat, so a burst of callbacks does not spike work and cycles.
/// It matches the 50ms cadence of the settlement self-resumption chain.
pub const RESUME_STAGGER_STEP: Duration = Duration::from_millis(50);

/// Returns the current time in nanoseconds.
///
/// On the IC, this uses `ic_cdk::api::time()`.
/// Off-chain (for tests / host builds), it returns 0.
pub fn now_ns() -> u64 {
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        time()
    }

    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        0
    }
}

/// Returns the current canister ID.
///
/// On the IC, this uses `ic_cdk::api::canister_self()`.
/// Off-chain (for tests / host builds), it returns `Principal::anonymous()`.
pub fn canister_id() -> Principal {
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        canister_self()
    }

    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        Principal::anonymous()
    }
}

/// Returns the instructions the current message has used.
///
/// On the IC, this uses `ic_cdk::api::instruction_counter()`.
/// Off-chain (for tests / host builds), it returns 0.
pub fn instructions_used() -> u64 {
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        instruction_counter()
    }

    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        0
    }
}
