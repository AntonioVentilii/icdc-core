use candid::Principal;
use ic_cdk::api::{is_controller, msg_caller};

use crate::memory::EQUITY_READERS;

/// Guard function to ensure the caller is not anonymous.
pub fn caller_is_not_anonymous() -> Result<(), String> {
    if msg_caller() == Principal::anonymous() {
        Err("Update call error. RejectionCode: CanisterReject, Error: Anonymous caller not authorised.".to_owned())
    } else {
        Ok(())
    }
}

/// Guard function to ensure the caller is one of the canister controllers.
pub fn caller_is_controller() -> Result<(), String> {
    let caller = msg_caller();

    if is_controller(&caller) {
        Ok(())
    } else {
        Err("Caller is not a controller.".to_owned())
    }
}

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
