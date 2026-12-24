//! Balance reads shared by the integration tests.

use candid::{Nat, Principal};
use clearing::api::account::{params::GetAccountStateParams, results::GetAccountStateResult};
use icrc_ledger_types::icrc1::account::Account;
use shared::types::BalanceDomain;

use super::{test_environment::TestSetup, PicCanisterTrait};

/// `caller`'s account state in the Settlement domain.
pub fn settlement_equity(env: &TestSetup, caller: Principal) -> GetAccountStateResult {
    env.clearing
        .update(
            caller,
            "get_account_state",
            (GetAccountStateParams {
                refresh: None,
                domain: Some(BalanceDomain::Settlement),
            },),
        )
        .unwrap()
}

/// `caller`'s internal Settlement balance of `asset_id`.
pub fn settlement_balance(env: &TestSetup, caller: Principal, asset_id: &str) -> u128 {
    match settlement_equity(env, caller) {
        GetAccountStateResult::Ok(resp) => resp
            .state
            .get_balance(BalanceDomain::Settlement, &asset_id.to_owned()),
        GetAccountStateResult::Err(e) => panic!("account state read failed: {e:?}"),
    }
}

/// `caller`'s cash and reserved margin in the Settlement domain, in USD base units.
pub fn cash_and_reserved(env: &TestSetup, caller: Principal) -> (i128, u128) {
    match settlement_equity(env, caller) {
        GetAccountStateResult::Ok(response) => (
            response
                .state
                .get_cash_balance_usd(BalanceDomain::Settlement),
            response
                .state
                .get_reserved_margin_usd(BalanceDomain::Settlement),
        ),
        GetAccountStateResult::Err(e) => panic!("account state read failed: {e:?}"),
    }
}

/// The balance of `account` on the ledger of `asset_id`.
pub fn ledger_balance(env: &TestSetup, asset_id: &str, account: Account) -> u128 {
    let balance: Nat = env
        .ledgers
        .get(asset_id)
        .expect("ledger not found")
        .query(env.controller, "icrc1_balance_of", (account,))
        .expect("icrc1_balance_of failed");

    balance.0.try_into().expect("balance does not fit in u128")
}
