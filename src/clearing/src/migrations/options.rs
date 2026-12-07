//! One-shot, quarantined stable-state migration: options move to the margin model.
//!
//! From the release that carries this module, the buyer of a `Call` or a `Put` pays the premium
//! when the trade executes and an option reserves nothing per position
//! (`docs/plans/margin-options-implementation.md`). A position opened before holds a reserve
//! sized by the earlier rule and no premium was paid for it, and a resting order blocks margin by
//! that rule too. [`move_options_to_margin_model`] closes those positions with no cashflow,
//! cancels those orders and releases what both held, and drops the proofs of option positions
//! frozen for a transfer (a frozen position is a position, held outside the book until another
//! clearing accepts it), once: a blob written from this release on
//! carries [`StableState::options_on_margin_model`] and is left as it is.
//!
//! # Retirement
//!
//! Delete this module, and the read of the marker in `memory::restore_state`, once every deployed
//! clearing canister has been upgraded past the release that introduced it. The marker field
//! stays in [`StableState`]. See `docs/ai/migrations.md` for the convention.

use core::mem::take;
use std::collections::BTreeMap;

use shared::types::{BalanceDomain, PayoffType, Series, SeriesId};

use crate::types::{margin::AccountState, state::StableState, user::User};

/// Closes the option positions, frozen ones included, and cancels the option orders of a state
/// written before options followed the margin model, releasing the margin they held. A state that
/// carries the marker is returned unchanged, so a second run changes nothing.
///
/// A position, a proof or an order whose series the state does not know is left alone: its
/// payoff cannot be told.
#[must_use]
pub fn move_options_to_margin_model(mut state: StableState) -> StableState {
    if state.options_on_margin_model == Some(true) {
        return state;
    }

    let (option_orders, other_orders) = take(&mut state.limit_orders)
        .into_iter()
        .partition(|(_, order)| is_option(&state.series, &order.series_id));
    state.limit_orders = other_orders;
    for order in BTreeMap::into_values(option_orders) {
        release(
            &mut state.accounts,
            order.creator,
            order.balance_domain,
            order.blocked_margin_usd,
        );
    }

    let (option_positions, other_positions) = take(&mut state.positions)
        .into_iter()
        .partition(|position| is_option(&state.series, &position.series_id));
    state.positions = other_positions;
    for position in Vec::into_iter(option_positions) {
        if let Some(series) = state.series.get(&position.series_id) {
            release(
                &mut state.accounts,
                position.user,
                series.balance_domain,
                position.reserved_margin_usd,
            );
        }
    }

    let series = &state.series;
    state
        .frozen_transfers
        .retain(|_, proof| !is_option(series, &proof.series_id));

    state.options_on_margin_model = Some(true);
    state
}

fn is_option(series: &BTreeMap<SeriesId, Series>, series_id: &SeriesId) -> bool {
    series
        .get(series_id)
        .is_some_and(|s| matches!(s.payoff_type, PayoffType::Call | PayoffType::Put))
}

fn release(
    accounts: &mut BTreeMap<User, AccountState>,
    user: User,
    domain: BalanceDomain,
    amount: u128,
) {
    if let Some(account) = accounts.get_mut(&user) {
        let reserved = account.get_reserved_margin_usd(domain);
        account.set_reserved_margin_usd(domain, reserved.saturating_sub(amount));
    }
}

#[cfg(test)]
mod tests {
    use candid::{encode_one, Principal};
    use shared::types::{Description, PayoutUnit, Price, Resolution};

    use super::*;
    use crate::{
        migrations::{into_current, tests::legacy_state},
        types::{
            margin::Position,
            state::PositionProof,
            trade::{LimitOrder, OrderId, Side, TransferId},
        },
    };

    const DOMAIN: BalanceDomain = BalanceDomain::Settlement;

    fn series(id: &str, payoff_type: PayoffType) -> Series {
        Series {
            resolution: Resolution::new("Resolved per oracle at expiry"),
            series_id: SeriesId::from(id.to_owned()),
            underlying: "BTC".to_owned(),
            expiry_ns: 2_000_000_000,
            start_ns: None,
            payoff_type,
            strike: Some(Price::new(100, 0)),
            settlement_cap: None,
            price_precision: 8,
            payout_unit: PayoutUnit::usd(),
            outcomes: None,
            oracle_source: "oracle".to_owned(),
            creator: Principal::anonymous(),
            created_at_ns: 0,
            title: id.to_owned(),
            description: Description::plain("A series"),
            icon_url: None,
            banner_url: None,
            balance_domain: DOMAIN,
            trading_access: vec![],
            engine_id: None,
            forked_from: None,
            trading_rules: None,
            locale: None,
        }
    }

    fn user(id: u8) -> User {
        User(Principal::from_slice(&[id]))
    }

    fn position(user: User, series_id: &str, net_qty: i128, reserved_margin_usd: u128) -> Position {
        Position {
            user,
            series_id: SeriesId::from(series_id.to_owned()),
            outcome_id: None,
            net_qty,
            reserved_margin_usd,
        }
    }

    fn order(id: &str, creator: User, series_id: &str, blocked_margin_usd: u128) -> LimitOrder {
        LimitOrder {
            order_id: OrderId::from(id.to_owned()),
            creator,
            series_id: SeriesId::from(series_id.to_owned()),
            outcome_id: None,
            side: Side::Buy,
            qty: 1,
            price: Price::new(5, 0),
            blocked_margin_usd,
            balance_domain: DOMAIN,
            vetted_by_rules: None,
        }
    }

    fn account(user: User, cash: i128, reserved: u128) -> AccountState {
        let mut account = AccountState::new(user);
        account.set_cash_balance_usd(DOMAIN, cash);
        account.set_reserved_margin_usd(DOMAIN, reserved);
        account
    }

    /// A state written before options followed the margin model: two accounts holding both legs
    /// of a call and of a put with reserves, a binary position each, resting orders on an option
    /// and on the binary series, and a position frozen for transfer on each of the two; plus a
    /// position on a series the state does not know.
    fn earlier_state() -> StableState {
        let (alice, bob) = (user(1), user(2));
        let mut state = into_current(legacy_state(BTreeMap::new()));
        for (id, payoff_type) in [
            ("call", PayoffType::Call),
            ("put", PayoffType::Put),
            ("binary", PayoffType::Binary),
        ] {
            state
                .series
                .insert(SeriesId::from(id.to_owned()), series(id, payoff_type));
        }
        state.positions = vec![
            position(alice, "call", 3, 150_000),
            position(bob, "call", -3, 150_000),
            position(alice, "put", -2, 2_000_000),
            position(bob, "put", 2, 40_000),
            position(alice, "binary", 10, 60_000),
            position(bob, "binary", -10, 40_000),
            position(bob, "gone", -1, 7),
        ];
        for (id, series_id, qty) in [("frozen-call", "call", -2), ("frozen-binary", "binary", 4)] {
            let transfer_id = TransferId::from(id.to_owned());
            state.frozen_transfers.insert(
                transfer_id.clone(),
                PositionProof {
                    transfer_id,
                    user: alice,
                    series_id: SeriesId::from(series_id.to_owned()),
                    outcome_id: None,
                    qty,
                    clearing_id: Principal::anonymous(),
                    signature: vec![],
                    valuation_price: None,
                },
            );
        }
        for resting in [
            order("option-order", alice, "put", 50_000),
            order("binary-order", bob, "binary", 3_000),
        ] {
            state.limit_orders.insert(resting.order_id.clone(), resting);
        }
        // Each account's reserve is the sum of what its positions and orders hold.
        state.accounts.insert(
            alice,
            account(alice, 5_000_000, 150_000 + 2_000_000 + 60_000 + 50_000),
        );
        state.accounts.insert(
            bob,
            account(bob, -12_345, 150_000 + 40_000 + 40_000 + 7 + 3_000),
        );
        state
    }

    #[test]
    fn option_positions_and_orders_are_closed_and_their_margin_released() {
        let (alice, bob) = (user(1), user(2));
        let state = move_options_to_margin_model(earlier_state());

        assert_eq!(state.options_on_margin_model, Some(true));
        // Only the positions that are not options are left, as they were.
        let left: Vec<(User, SeriesId, i128, u128)> = state
            .positions
            .iter()
            .map(|p| {
                (
                    p.user,
                    p.series_id.clone(),
                    p.net_qty,
                    p.reserved_margin_usd,
                )
            })
            .collect();
        assert_eq!(
            left,
            vec![
                (alice, SeriesId::from("binary".to_owned()), 10, 60_000),
                (bob, SeriesId::from("binary".to_owned()), -10, 40_000),
                (bob, SeriesId::from("gone".to_owned()), -1, 7),
            ]
        );
        let orders: Vec<&OrderId> = state.limit_orders.keys().collect();
        assert_eq!(orders, vec![&OrderId::from("binary-order".to_owned())]);
        // The proof of the frozen option is gone; the one of another payoff stays.
        let frozen: Vec<&TransferId> = state.frozen_transfers.keys().collect();
        assert_eq!(frozen, vec![&TransferId::from("frozen-binary".to_owned())]);
        // What is still reserved is what the remaining positions and orders hold.
        assert_eq!(
            state.accounts[&alice].get_reserved_margin_usd(DOMAIN),
            60_000
        );
        assert_eq!(
            state.accounts[&bob].get_reserved_margin_usd(DOMAIN),
            40_000 + 7 + 3_000
        );
        // No cash moves.
        assert_eq!(
            state.accounts[&alice].get_cash_balance_usd(DOMAIN),
            5_000_000
        );
        assert_eq!(state.accounts[&bob].get_cash_balance_usd(DOMAIN), -12_345);
    }

    #[test]
    fn a_second_run_changes_nothing() {
        let once = move_options_to_margin_model(earlier_state());
        let expected = encode_one(once.clone()).unwrap();

        let twice = move_options_to_margin_model(once);

        assert_eq!(encode_one(twice).unwrap(), expected);
    }

    /// A state that carries the marker holds options opened on the margin model: they stay.
    #[test]
    fn a_state_with_the_marker_keeps_its_options() {
        let mut state = earlier_state();
        state.options_on_margin_model = Some(true);
        let expected = encode_one(state.clone()).unwrap();

        let restored = move_options_to_margin_model(state);

        assert_eq!(encode_one(restored).unwrap(), expected);
    }
}
