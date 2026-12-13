//! Inter-canister helpers for the Series Registry.

use candid::{utils::ArgumentEncoder, Principal};
use ic_cdk::call::Call;
use shared::types::{Series, SeriesId};

use crate::types::errors::CommonError;

/// Calls a registry method that answers yes or no (bounded wait). Transport and Candid decode
/// failures are [`CommonError::Internal`].
async fn ask_registry<A: ArgumentEncoder>(
    registry: Principal,
    method: &str,
    args: A,
) -> Result<bool, CommonError> {
    let response = Call::bounded_wait(registry, method)
        .with_args(&args)
        .await
        .map_err(|e| CommonError::Internal(format!("Registry call failed: {e}")))?;

    let (answer,) = response
        .candid_tuple::<(bool,)>()
        .map_err(|e| CommonError::Internal(format!("Registry response decode failed: {e}")))?;

    Ok(answer)
}

/// Calls the registry `is_oracle_authorized` method (bounded wait).
///
/// Returns `Ok(true)` when the registry authorizes `principal` for `oracle_id`.
/// Transport and Candid decode failures are [`CommonError::Internal`].
pub(crate) async fn is_oracle_authorized(
    registry: Principal,
    oracle_id: String,
    principal: Principal,
) -> Result<bool, CommonError> {
    ask_registry(registry, "is_oracle_authorized", (oracle_id, principal)).await
}

/// Calls the registry's `is_trading_authorized` query via bounded inter-canister call.
///
/// Resolves the [`TradingAccess`](shared::types::TradingAccess) policies on the
/// given series and checks whether `principal` is authorized to trade:
/// controllers always pass, `Open` policies always pass, `Restricted`
/// policies require group membership.
///
/// # Arguments
///
/// * `registry`: the principal of the registry canister.
/// * `principal`: the trader whose authorization is being checked.
/// * `series_id`: the series the trader wants to trade on.
///
/// # Returns
///
/// * `Ok(true)`: the principal may trade this series.
/// * `Ok(false)`: the principal is not authorized.
/// * `Err(CommonError::Internal)`: transport or Candid decode failure.
pub(crate) async fn is_trading_authorized(
    registry: Principal,
    principal: Principal,
    series_id: SeriesId,
) -> Result<bool, CommonError> {
    ask_registry(registry, "is_trading_authorized", (principal, series_id)).await
}

/// Calls the registry's `is_clearing` query (bounded wait): whether `principal` is a clearing
/// canister the registry lists. Transport and Candid decode failures are
/// [`CommonError::Internal`].
pub(crate) async fn is_clearing(
    registry: Principal,
    principal: Principal,
) -> Result<bool, CommonError> {
    ask_registry(registry, "is_clearing", (principal,)).await
}

/// Calls the registry's `get_series` query (bounded wait): the series, or `None` when the
/// registry does not know it. Transport and Candid decode failures are
/// [`CommonError::Internal`].
pub(crate) async fn get_series(
    registry: Principal,
    series_id: SeriesId,
) -> Result<Option<Series>, CommonError> {
    let response = Call::bounded_wait(registry, "get_series")
        .with_args(&(series_id,))
        .await
        .map_err(|e| CommonError::Internal(format!("Registry call failed: {e}")))?;

    let (series,) = response
        .candid_tuple::<(Option<Series>,)>()
        .map_err(|e| CommonError::Internal(format!("Registry response decode failed: {e}")))?;

    Ok(series)
}
