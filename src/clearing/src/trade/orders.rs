use shared::types::Series;

use crate::{
    memory::{ACCOUNT_STATES, LIMIT_ORDERS},
    payoffs::{get_order_reserve, PayoffError},
    trade::rules::check_trading_rules,
    types::{
        errors::CommonError,
        trade::{LimitOrder, Side, TradingRuleViolation},
    },
    utils::amounts::sub_signed,
};

/// Removes every resting limit order `selects` matches and releases each
/// order's `blocked_margin_usd` from its creator's reserved margin in the
/// order's balance domain.
///
/// The removal and the release happen in one synchronous step, so no caller
/// can observe an order that is gone while its margin is still reserved, or
/// the reverse. Every cancellation path goes through here (fills take orders
/// off the book in the matching code instead), which keeps that bookkeeping in
/// one place.
///
/// Returns the removed orders; an empty vector when nothing matched.
pub(crate) fn cancel_resting_orders(selects: impl Fn(&LimitOrder) -> bool) -> Vec<LimitOrder> {
    let cancelled: Vec<LimitOrder> = LIMIT_ORDERS.with(|orders| {
        let mut orders = orders.borrow_mut();
        let order_ids: Vec<_> = orders
            .values()
            .filter(|order| selects(order))
            .map(|order| order.order_id.clone())
            .collect();

        order_ids
            .iter()
            .filter_map(|order_id| orders.remove(order_id))
            .collect()
    });

    if cancelled.is_empty() {
        return cancelled;
    }

    ACCOUNT_STATES.with(|accounts| {
        let mut accounts = accounts.borrow_mut();
        for order in &cancelled {
            if let Some(account) = accounts.get_mut(&order.creator) {
                let domain = order.balance_domain;
                let current = account.get_reserved_margin_usd(domain);
                account.set_reserved_margin_usd(
                    domain,
                    current.saturating_sub(order.blocked_margin_usd),
                );
            }
        }
    });

    cancelled
}

/// Checks a fill of `fill_qty` contracts of `order` against the series' trading rules for its
/// maker. An order admitted without the rules (it only reduced the maker's position then) may
/// open exposure now that the position has moved, so its fill is checked against the maker's
/// current position; an order that passed them when it was placed is not checked again.
///
/// # Errors
/// The [`TradingRuleViolation`] the fill commits; the order stays as it is.
pub(crate) fn check_maker_rules(
    series: &Series,
    order: &LimitOrder,
    fill_qty: i128,
) -> Result<(), TradingRuleViolation> {
    if order.vetted_by_rules != Some(true) {
        check_trading_rules(
            series,
            order.creator,
            order.outcome_id.as_ref(),
            order.side,
            fill_qty,
            &order.price,
        )?;
    }
    Ok(())
}

/// What a fill of `qty` contracts leaves of a resting order: computed by [`OrderFill::plan`]
/// before the trade, written by [`OrderFill::write_book`] after it.
pub(crate) struct OrderFill {
    remaining_qty: i128,
    remaining_blocked_usd: u128,
    /// The share of the order's reservation the fill releases.
    pub unblock_usd: u128,
}

impl OrderFill {
    /// Plans a fill of `fill_qty` contracts of `order`. Nothing is written.
    ///
    /// The remaining reservation is recomputed with the formula used when the order was
    /// placed, so `blocked - remaining` releases exactly the filled share and what is left of
    /// the order stays fully reserved.
    ///
    /// # Errors
    /// [`CommonError`] when a figure does not fit, or when the order and its series are out of
    /// step (the remaining reservation would exceed what the order blocks).
    pub(crate) fn plan(
        order: &LimitOrder,
        series: &Series,
        fill_qty: i128,
    ) -> Result<Self, CommonError> {
        let remaining_qty = sub_signed(order.qty, fill_qty)?;
        let remaining_blocked_usd = if remaining_qty == 0 {
            0
        } else {
            let margin_qty = if order.side == Side::Sell {
                sub_signed(0, remaining_qty)?
            } else {
                remaining_qty
            };
            get_order_reserve(series, &order.price, margin_qty, &order.outcome_id).map_err(
                |error| match error {
                    PayoffError::MathError(_) => CommonError::MathOverflow,
                    other => CommonError::Internal(format!("Payoff calculation failed: {other:?}")),
                },
            )?
        };
        let unblock_usd = order
            .blocked_margin_usd
            .checked_sub(remaining_blocked_usd)
            .ok_or_else(|| {
                CommonError::Internal(format!(
                    "Remaining blocked margin {remaining_blocked_usd} exceeds blocked margin {} \
                     for order {:?}",
                    order.blocked_margin_usd, order.order_id
                ))
            })?;
        Ok(Self {
            remaining_qty,
            remaining_blocked_usd,
            unblock_usd,
        })
    }

    /// Takes the filled share of `order` off the book, once the trade is applied.
    pub(crate) fn write_book(self, order: LimitOrder) {
        LIMIT_ORDERS.with(|orders| {
            let mut orders = orders.borrow_mut();
            if self.remaining_qty == 0 {
                orders.remove(&order.order_id);
            } else {
                orders.insert(
                    order.order_id.clone(),
                    LimitOrder {
                        qty: self.remaining_qty,
                        blocked_margin_usd: self.remaining_blocked_usd,
                        ..order
                    },
                );
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use candid::Principal;
    use shared::types::{BalanceDomain, Price, SeriesId};

    use super::cancel_resting_orders;
    use crate::{
        memory::{ACCOUNT_STATES, LIMIT_ORDERS},
        types::{
            margin::AccountState,
            trade::{LimitOrder, OrderId, Side},
            user::User,
        },
    };

    fn user(id: u8) -> User {
        Principal::from_slice(&[id; 29]).into()
    }

    fn order_id(id: &str) -> OrderId {
        OrderId::from(id.to_owned())
    }

    fn order(id: &str, creator: User, series_id: &str, blocked_margin_usd: u128) -> LimitOrder {
        LimitOrder {
            order_id: order_id(id),
            creator,
            series_id: SeriesId::from(series_id.to_owned()),
            outcome_id: None,
            side: Side::Buy,
            qty: 1,
            price: Price::new(1, 2),
            blocked_margin_usd,
            balance_domain: BalanceDomain::Settlement,
            vetted_by_rules: None,
        }
    }

    fn reserved_margin(user: User) -> u128 {
        ACCOUNT_STATES.with(|accounts| {
            accounts.borrow().get(&user).map_or(0, |account| {
                account.get_reserved_margin_usd(BalanceDomain::Settlement)
            })
        })
    }

    #[test]
    fn cancel_resting_orders_removes_matches_and_releases_their_margin() {
        let alice = user(1);
        let bob = user(2);

        ACCOUNT_STATES.with(|accounts| {
            let mut accounts = accounts.borrow_mut();
            accounts.clear();
            for (owner, reserved) in [(alice, 500), (bob, 70)] {
                let mut account = AccountState::new(owner);
                account.set_reserved_margin_usd(BalanceDomain::Settlement, reserved);
                accounts.insert(owner, account);
            }
        });
        LIMIT_ORDERS.with(|orders| {
            let mut orders = orders.borrow_mut();
            orders.clear();
            for o in [
                order("a1", alice, "s1", 100),
                order("a2", alice, "s2", 300),
                order("b1", bob, "s1", 70),
            ] {
                orders.insert(o.order_id.clone(), o);
            }
        });

        let cancelled = cancel_resting_orders(|o| o.creator == alice);

        let mut cancelled_ids: Vec<_> = cancelled.into_iter().map(|o| o.order_id).collect();
        cancelled_ids.sort();
        assert_eq!(cancelled_ids, vec![order_id("a1"), order_id("a2")]);
        // The 100 left over shows the release subtracts the orders' margin
        // rather than zeroing the account's reservation.
        assert_eq!(reserved_margin(alice), 100);
        assert_eq!(reserved_margin(bob), 70);
        let remaining: Vec<_> =
            LIMIT_ORDERS.with(|orders| orders.borrow().keys().cloned().collect());
        assert_eq!(remaining, vec![order_id("b1")]);

        assert!(cancel_resting_orders(|o| o.creator == alice).is_empty());
        assert_eq!(reserved_margin(alice), 100);

        LIMIT_ORDERS.with(|orders| orders.borrow_mut().clear());
        ACCOUNT_STATES.with(|accounts| accounts.borrow_mut().clear());
    }
}
