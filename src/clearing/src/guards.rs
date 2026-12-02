use candid::Principal;
use ic_cdk::api::{is_controller, msg_caller};
pub use shared::guards::{caller_is_controller, caller_is_not_anonymous};

use crate::memory::EQUITY_READERS;

/// Guard function to ensure the caller may read other principals' equity: a
/// canister controller or a principal on the controller-set equity readers list.
/// The anonymous principal never qualifies, even when listed or a controller.
pub fn caller_is_equity_reader() -> Result<(), String> {
    let caller = msg_caller();

    if caller == Principal::anonymous() {
        return Err("Caller is not an equity reader.".to_owned());
    }
    if is_controller(&caller) || EQUITY_READERS.with(|readers| readers.borrow().contains(&caller)) {
        Ok(())
    } else {
        Err("Caller is not an equity reader.".to_owned())
    }
}
