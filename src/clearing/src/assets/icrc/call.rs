//! Calls to a ledger, and what their failures are to the rest of the clearing.

use candid::{utils::ArgumentEncoder, CandidType, Principal};
use ic_cdk::call::{Call, CallFailed};
use serde::de::DeserializeOwned;
use shared::types::asset::errors::AssetError;

/// `AssetError::CallError.code` when the failure is not an IC reject (e.g. insufficient cycles).
const LEDGER_CALL_CODE_NON_REJECT: i32 = -1;
/// `AssetError::CallError.code` when the response bytes could not be decoded as Candid.
const LEDGER_CALL_CODE_CANDID_DECODE: i32 = -2;
/// `AssetError::CallError.code` when a ledger answered a history request with
/// something that cannot be a part of its block log.
pub(super) const LEDGER_CALL_CODE_MALFORMED_HISTORY: i32 = -3;
/// Used when `raw_reject_code` does not fit in `i32`.
const LEDGER_CALL_REJECT_CODE_OVERFLOW: i32 = i32::MAX;

fn map_ledger_call_failed(method: &str, err: CallFailed) -> AssetError {
    match err {
        CallFailed::CallRejected(r) => AssetError::CallError {
            method: method.to_owned(),
            code: i32::try_from(r.raw_reject_code()).unwrap_or(LEDGER_CALL_REJECT_CODE_OVERFLOW),
            message: r.reject_message().to_owned(),
        },
        e => AssetError::CallError {
            method: method.to_owned(),
            code: LEDGER_CALL_CODE_NON_REJECT,
            message: e.to_string(),
        },
    }
}

/// Calls `method` of a ledger, or of one of its archives, and decodes its one answer (bounded
/// wait).
///
/// # Errors
/// [`AssetError::CallError`] when the call fails or its answer does not decode. In both cases the
/// ledger may have executed the call.
pub(super) async fn call_ledger<A: ArgumentEncoder, T: CandidType + DeserializeOwned>(
    canister: Principal,
    method: &str,
    args: A,
) -> Result<T, AssetError> {
    let response = Call::bounded_wait(canister, method)
        .with_args(&args)
        .await
        .map_err(|e| map_ledger_call_failed(method, e))?;

    let (answer,) = response
        .candid_tuple::<(T,)>()
        .map_err(|e| AssetError::CallError {
            method: method.to_owned(),
            code: LEDGER_CALL_CODE_CANDID_DECODE,
            message: e.to_string(),
        })?;
    Ok(answer)
}
