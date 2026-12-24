use core::cell::RefCell;
use std::collections::BTreeMap;

use candid::Nat;
use ic_cdk::api::{is_controller, msg_caller};
use ic_cdk_macros::query;
use serde_bytes::ByteBuf;
use shared::types::{Asset, AssetId, CollateralAssetConfig};

use crate::{
    guards::caller_is_controller,
    memory::{ACCOUNT_STATES, COLLATERAL_ASSETS, EVENTS, POSITIONS, SERIES},
    types::{
        event::EventType,
        http::{HeaderField, HttpRequest, HttpResponse},
        margin::AccountState,
        stats::Stats,
        user::User,
    },
};

/// Exports internal state as a structured `Stats` object.
///
/// This method is gated to canister controllers.
#[query(guard = "caller_is_controller")]
#[must_use]
pub fn stats() -> Stats {
    // --- POSITIONS & OPEN INTEREST ---
    let (total_open_interest, total_reserved_margin) = POSITIONS.with(|p| {
        let p = p.borrow();
        // A trade opens a long and a short, and a minted set only longs: the longs count each
        // contract once.
        let oi: u128 = p.values().map(|v| v.net_qty.max(0).unsigned_abs()).sum();
        let reserved: u128 = p.values().map(|v| v.reserved_margin_usd).sum();
        (oi, reserved)
    });

    // --- ACCOUNT STATES & BALANCES ---
    let (total_users, asset_balances_id) =
        ACCOUNT_STATES.with(|m: &RefCell<BTreeMap<User, AccountState>>| {
            let m = m.borrow();
            let mut balances: BTreeMap<AssetId, u128> = BTreeMap::new();
            for account in m.values() {
                for domain_balances in account.balances.values() {
                    for (asset_id, amount) in domain_balances {
                        *balances.entry(asset_id.clone()).or_insert(0_u128) += amount;
                    }
                }
            }
            (m.len() as u64, balances)
        });

    // --- Map AssetId back to Asset for Stats reporting ---
    let asset_balances = COLLATERAL_ASSETS.with(
        |configs: &RefCell<BTreeMap<AssetId, CollateralAssetConfig>>| {
            let configs = configs.borrow();
            let mut mapped = BTreeMap::new();
            for (id, amount) in asset_balances_id {
                if let Some(config) = configs.get(&id) {
                    *mapped.entry(config.asset.clone()).or_insert(0_u128) += amount;
                }
            }
            mapped
        },
    );

    // --- SERIES ---
    let total_series = SERIES.with(|s| s.borrow().len() as u64);

    // --- EVENTS & TRADES ---
    let (event_counts, trade_count) = EVENTS.with(|e| {
        let e = e.borrow();
        let mut counts = BTreeMap::new();
        let mut trades = 0;
        for event in e.iter() {
            let label = match event.event_type {
                EventType::OrderPlaced => "order_placed",
                EventType::Executed => {
                    // A trade writes one row per party; the buyer's stands for it.
                    if event.qty > 0 {
                        trades += 1;
                    }
                    "executed"
                }
                EventType::Settled => "settled",
                EventType::Liquidated => "liquidated",
                EventType::TransferredOut => "transferred_out",
                EventType::TransferredIn => "transferred_in",
                EventType::Redeemed => "redeemed",
                EventType::DefaultCovered => "default_covered",
                EventType::LossShared => "loss_shared",
            };
            *counts.entry(label.to_owned()).or_insert(0_u64) += 1;
        }
        (counts, trades)
    });

    let margin_balances_nat = asset_balances
        .into_iter()
        .map(|(k, v)| (k, Nat::from(v)))
        .collect();

    Stats {
        open_interest: Nat::from(total_open_interest),
        total_collateral_locked: Nat::from(total_reserved_margin),
        total_users,
        total_series,
        total_trades: trade_count,
        margin_balances: margin_balances_nat,
        event_counts,
    }
}

/// Exports internal state as Prometheus metrics.
///
/// This method is gated to canister controllers.
#[query(guard = "caller_is_controller")]
#[must_use]
pub fn metrics() -> String {
    let stats = stats();

    let mut metrics = String::new();

    metrics.push_str(
        "# HELP clearing_open_interest Open contracts across all series, each counted once.\n",
    );
    metrics.push_str("# TYPE clearing_open_interest gauge\n");
    // The inner integer: a `Nat` prints with `_` between the thousands, which Prometheus rejects.
    metrics.push_str(&format!(
        "clearing_open_interest {}\n",
        stats.open_interest.0
    ));

    metrics.push_str(
        "# HELP clearing_total_collateral_locked Total collateral locked in positions.\n",
    );
    metrics.push_str("# TYPE clearing_total_collateral_locked gauge\n");
    metrics.push_str(&format!(
        "clearing_total_collateral_locked {}\n",
        stats.total_collateral_locked.0
    ));

    metrics.push_str("# HELP clearing_users_total Total number of unique margin accounts.\n");
    metrics.push_str("# TYPE clearing_users_total gauge\n");
    metrics.push_str(&format!("clearing_users_total {}\n", stats.total_users));

    metrics.push_str("# HELP clearing_total_margin_balance Total collateral balance per asset in margin accounts.\n");
    metrics.push_str("# TYPE clearing_total_margin_balance gauge\n");
    for (asset, balance) in stats.margin_balances {
        let asset_str = match asset {
            Asset::Icrc(p) => p.to_text(),
            Asset::NativeEvm(asset) => asset.to_string(),
            Asset::Erc20(token) => token.to_string(),
        };
        metrics.push_str(&format!(
            "clearing_total_margin_balance{{asset=\"{asset_str}\"}} {}\n",
            balance.0
        ));
    }

    metrics
        .push_str("# HELP clearing_series_total Series this clearing knows and has not settled.\n");
    metrics.push_str("# TYPE clearing_series_total gauge\n");
    metrics.push_str(&format!("clearing_series_total {}\n", stats.total_series));

    metrics.push_str("# HELP clearing_trade_count_total Total number of executed trades.\n");
    metrics.push_str("# TYPE clearing_trade_count_total counter\n");
    metrics.push_str(&format!(
        "clearing_trade_count_total {}\n",
        stats.total_trades
    ));

    metrics.push_str("# HELP clearing_event_count_total Total number of events by type.\n");
    metrics.push_str("# TYPE clearing_event_count_total counter\n");
    for (label, count) in stats.event_counts {
        metrics.push_str(&format!(
            "clearing_event_count_total{{type=\"{label}\"}} {count}\n"
        ));
    }

    metrics
}

/// Handles incoming HTTP requests for Prometheus metrics.
///
/// This endpoint is restricted to canister controllers and serves metrics at `/metrics`.
#[query]
#[must_use]
pub fn http_request(HttpRequest { method, url, .. }: HttpRequest) -> HttpResponse {
    if method != "GET" || url != "/metrics" {
        return HttpResponse {
            status_code: 404,
            headers: vec![],
            body: ByteBuf::from("Not Found"),
        };
    }

    if !is_controller(&msg_caller()) {
        return HttpResponse {
            status_code: 403,
            headers: vec![],
            body: ByteBuf::from("Forbidden: Controller only"),
        };
    }

    let body = metrics();

    HttpResponse {
        status_code: 200,
        headers: vec![
            HeaderField(
                "Content-Type".to_owned(),
                "text/plain; version=0.0.4".to_owned(),
            ),
            HeaderField("Content-Length".to_owned(), body.len().to_string()),
        ],
        body: ByteBuf::from(body),
    }
}

#[cfg(test)]
mod tests {
    use candid::Principal;
    use shared::types::{Asset, BalanceDomain, CollateralAssetConfig, Price, SeriesId};

    use super::{metrics, stats};
    use crate::{
        memory::{ACCOUNT_STATES, COLLATERAL_ASSETS, EVENTS, POSITIONS},
        types::{
            event::{Event, EventType},
            margin::{AccountState, Position},
            user::User,
        },
    };

    const QTY: i128 = 1_500;

    fn user(id: u8) -> User {
        User(Principal::from_slice(&[id]))
    }

    /// One trade of `QTY` contracts, as the clearing records it: a row and a position per party.
    fn record_a_trade() {
        EVENTS.with(|events| events.borrow_mut().clear());
        POSITIONS.with(|positions| positions.borrow_mut().clear());
        let series_id = SeriesId::from("metrics".to_owned());
        for (event_id, (party, qty)) in (0_u64..).zip([(user(1), QTY), (user(2), -QTY)]) {
            EVENTS.with(|events| {
                events.borrow_mut().push(Event {
                    event_id,
                    clearing_id: Principal::anonymous(),
                    series_id: series_id.clone(),
                    user: party,
                    qty,
                    price: Price::new(5_000, 4),
                    event_type: EventType::Executed,
                    timestamp: 0,
                });
            });
            POSITIONS.with(|positions| {
                positions.borrow_mut().insert(
                    (party, series_id.clone(), None),
                    Position {
                        user: party,
                        series_id: series_id.clone(),
                        outcome_id: None,
                        net_qty: qty,
                        reserved_margin_usd: 7_500_000,
                    },
                );
            });
        }
    }

    #[test]
    fn a_trade_counts_once_and_its_two_rows_as_events() {
        record_a_trade();

        let stats = stats();

        assert_eq!(stats.total_trades, 1);
        assert_eq!(stats.event_counts.get("executed"), Some(&2));
    }

    #[test]
    fn figures_are_printed_without_separators() {
        record_a_trade();
        COLLATERAL_ASSETS.with(|assets| assets.borrow_mut().clear());
        ACCOUNT_STATES.with(|accounts| {
            let mut state = AccountState::new(user(1));
            state.set_cash_balance_usd(BalanceDomain::Settlement, 1);
            accounts.borrow_mut().insert(user(1), state);
        });

        let text = metrics();

        assert!(text.contains("clearing_open_interest 1500\n"), "{text}");
        assert!(
            text.contains("clearing_total_collateral_locked 15000000\n"),
            "{text}"
        );
        assert!(text.contains("clearing_trade_count_total 1\n"), "{text}");
    }

    /// Two ids on one ledger, as an asset listed twice for two sets of domains.
    #[test]
    fn balances_of_one_asset_under_two_ids_add_up() {
        let ledger = Principal::from_slice(&[7]);
        COLLATERAL_ASSETS.with(|assets| {
            let mut assets = assets.borrow_mut();
            assets.clear();
            for id in ["ONE", "TWO"] {
                assets.insert(
                    id.to_owned(),
                    CollateralAssetConfig {
                        asset_id: id.to_owned(),
                        asset: Asset::Icrc(ledger),
                        symbol: id.to_owned(),
                        decimals: 8,
                        is_enabled: true,
                        oracle_id: None,
                        allowed_balance_domains: vec![BalanceDomain::Settlement],
                    },
                );
            }
        });
        ACCOUNT_STATES.with(|accounts| {
            let mut state = AccountState::new(user(1));
            state.set_balance(BalanceDomain::Settlement, "ONE".to_owned(), 1_000_000);
            state.set_balance(BalanceDomain::Settlement, "TWO".to_owned(), 234_567);
            let mut accounts = accounts.borrow_mut();
            accounts.clear();
            accounts.insert(user(1), state);
        });

        let text = metrics();

        assert!(
            text.contains(&format!(
                "clearing_total_margin_balance{{asset=\"{ledger}\"}} 1234567\n"
            )),
            "{text}"
        );
    }
}
