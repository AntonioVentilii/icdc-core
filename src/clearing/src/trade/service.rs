use core::cell::RefCell;

use shared::{
    constants::USD_DECIMALS,
    types::{BalanceDomain, PayoffType, Price, Series},
};

use crate::{
    api::trade::errors::TradeError,
    memory::{
        index_executed_trade, ACCOUNT_STATES, ASSET_METRICS, COLLATERAL_ASSETS, EVENTS,
        EXECUTED_TRADES, NEXT_EVENT_ID, POSITIONS,
    },
    payoffs::{get_required_margin, get_trade_premium, scale_price, RoundingMode},
    risk::margin_engine_active,
    trade::{
        novation::ensure_position_free,
        rules::{check_deleveraging_only, check_short_option, check_trading_rules},
        types::ExecuteTradeParams,
    },
    types::{
        errors::CommonError,
        event::{Event, EventType, SeriesTradePoint},
        margin::{AccountState, Position, PositionsMap},
        trade::{PostTradeMarginError, Side},
        user::User,
    },
    utils::{
        series::{ensure_series_registered, SeriesAccess},
        system::{canister_id, now_ns},
    },
};

/// Internal shared logic for executing a trade and updating positions/margin.
pub(crate) async fn internal_execute_trade(params: ExecuteTradeParams) -> Result<bool, TradeError> {
    let series_id = params.series_id.clone();

    let series = ensure_series_registered(&series_id, SeriesAccess::OpenExposure).await?;

    // A retry of a trade that already executed is answered by
    // `execute_trade_impl`; checking it against the positions it created would
    // refuse it.
    if !EXECUTED_TRADES.with(|m| m.borrow().contains_key(&params.trade_id)) {
        ensure_price_within_payoff_bound(&series, &params.price)?;
        for (user, side) in [(params.buyer, Side::Buy), (params.seller, Side::Sell)] {
            check_trading_rules(
                &series,
                user,
                params.outcome_id.as_ref(),
                side,
                params.qty,
                &params.price,
            )?;
        }
    }

    execute_trade_impl(&series, params)
}

/// Executes a trade: [`apply_trade`], behind the gate on short options
/// ([`check_short_option`]) and the deleveraging-only gate
/// (`docs/risk/margin-model.md`, section 5.4), and refused while a position
/// transfer holds either side's position ([`ensure_position_free`]). The gates
/// run after the checks that answer a replayed trade and refuse a self-trade,
/// so both keep their answer.
pub(crate) fn execute_trade_impl(
    series: &Series,
    params: ExecuteTradeParams,
) -> Result<bool, TradeError> {
    let replay = EXECUTED_TRADES.with(|m| m.borrow().contains_key(&params.trade_id));
    if !replay && params.buyer != params.seller {
        for user in [params.buyer, params.seller] {
            ensure_position_free(user, &params.series_id, params.outcome_id.as_ref())?;
        }
        let (buyer_before, seller_before) = POSITIONS.with(|positions| {
            let positions = positions.borrow();
            let net_qty = |user| {
                positions
                    .get(&(user, params.series_id.clone(), params.outcome_id.clone()))
                    .map_or(0, |p| p.net_qty)
            };
            (net_qty(params.buyer), net_qty(params.seller))
        });
        let changes = [
            (buyer_before, buyer_before.saturating_add(params.qty)),
            (seller_before, seller_before.saturating_sub(params.qty)),
        ];
        check_short_option(series, &changes, margin_engine_active())?;
        check_deleveraging_only(series, &changes, now_ns())?;
    }
    apply_trade(series, params)
}

/// Checks that an account can carry the reserved margin a trade leaves it with.
///
/// The equity that counts is the one the account has **after** the trade:
/// the mutation subtracts `cash_delta` (the mark to market of the existing
/// position) from the cash balance. Checking the equity from before the trade
/// would let an account with a losing position add exposure against money it
/// is about to lose.
pub(crate) fn ensure_post_trade_margin(
    user: User,
    reserved_usd: u128,
    reserved_delta: i128,
    pre_trade_equity: i128,
    cash_delta: i128,
) -> Result<(), PostTradeMarginError> {
    let required = if reserved_delta > 0 {
        reserved_usd + reserved_delta.cast_unsigned()
    } else {
        reserved_usd.saturating_sub(reserved_delta.unsigned_abs())
    };

    let post_trade_equity = pre_trade_equity
        .checked_sub(cash_delta)
        .ok_or(PostTradeMarginError::MathOverflow)?;

    if post_trade_equity < required.cast_signed() {
        return Err(PostTradeMarginError::InsufficientMargin {
            user,
            balance: post_trade_equity.max(0).cast_unsigned(),
            required,
        });
    }

    Ok(())
}

/// Rejects a trade priced above the most one contract of the series can pay.
///
/// The short leg reserves `bound - price` (one unit for `Binary` and
/// `Categorical`, the settlement cap for `Linear`), which saturates to zero
/// above the bound and would leave the short with nothing reserved against a
/// payout it can still owe. Limit orders are checked when they are placed
/// (`validate_no_arbitrage`), and a market order fills at its order's price;
/// this is the same bound for a matched trade submitted by a venue, which
/// reaches [`execute_trade_impl`] through [`internal_execute_trade`] only.
///
/// A `Social` series reserves no margin at any price and is not bounded.
pub(crate) fn ensure_price_within_payoff_bound(
    series: &Series,
    price: &Price,
) -> Result<(), TradeError> {
    if series.balance_domain == BalanceDomain::Social {
        return Ok(());
    }

    let asset_decimals = u32::from(USD_DECIMALS);
    // Ceil, as `get_required_margin` does for the entry price.
    let price_usd = scale_price(
        price.value(),
        asset_decimals,
        u32::from(price.decimals()),
        RoundingMode::Ceil,
    );

    match series.payoff_type {
        PayoffType::Binary | PayoffType::Categorical => {
            let limit_usd = 10_u128.pow(asset_decimals);
            if price_usd > limit_usd {
                return Err(TradeError::ArbitrageLimitExceeded {
                    sum_usd: price_usd,
                    limit_usd,
                });
            }
        }
        PayoffType::Linear => {
            let cap = series.settlement_cap.as_ref().ok_or_else(|| {
                TradeError::Common(CommonError::Internal(
                    "Linear series missing settlement_cap".to_owned(),
                ))
            })?;
            // Floor, as `get_required_margin` and the settlement clamp do.
            let cap_usd = scale_price(
                cap.value(),
                asset_decimals,
                u32::from(cap.decimals()),
                RoundingMode::Floor,
            );
            if price_usd > cap_usd {
                return Err(TradeError::PriceExceedsSettlementCap { price_usd, cap_usd });
            }
        }
        PayoffType::Call | PayoffType::Put => {}
    }

    Ok(())
}

/// [`apply_trade`] with no gate in front: the accounting of trades a gate does not let through
/// yet (a short option that grows) is proven before the gate opens.
#[cfg(test)]
pub(crate) fn apply_trade_ungated(
    series: &Series,
    params: ExecuteTradeParams,
) -> Result<bool, TradeError> {
    apply_trade(series, params)
}

/// Internal implementation of trade execution.
///
/// 1. Calculates margin requirements and cash flows.
/// 2. Validates solvency for both parties.
/// 3. Atomically updates account balances and positions.
/// 4. Emits execution events.
fn apply_trade(series: &Series, params: ExecuteTradeParams) -> Result<bool, TradeError> {
    if EXECUTED_TRADES.with(|m| m.borrow().contains_key(&params.trade_id)) {
        return Ok(true);
    }

    if params.buyer == params.seller {
        return Err(TradeError::SelfTradingNotAllowed);
    }

    let ExecuteTradeParams {
        trade_id,
        series_id,
        buyer,
        seller,
        qty,
        price,
        buyer_unblock_amount,
        seller_unblock_amount,
        outcome_id,
    } = params;

    let configs = COLLATERAL_ASSETS.with(|c| c.borrow().clone());
    let metrics = ASSET_METRICS.with(|m| m.borrow().clone());

    // The premium of an option, paid by the buyer to the seller in this same
    // message: one figure, so the two cash balances move by the same amount.
    // Zero for every other payoff.
    let premium = get_trade_premium(series, &price, qty)
        .map_err(|e| {
            TradeError::Common(CommonError::Internal(format!(
                "Payoff calculation failed: {e:?}"
            )))
        })?
        .cast_signed();

    let (
        buyer_cash_delta,
        seller_cash_delta,
        buyer_reserved_delta,
        seller_reserved_delta,
        new_buyer_margin_usd,
        new_seller_margin_usd,
    ): (i128, i128, i128, i128, u128, u128) =
        POSITIONS.with(|positions: &RefCell<PositionsMap>| {
            let positions = positions.borrow();

            let old_buyer_margin = positions
                .get(&(buyer, series_id.clone(), outcome_id.clone()))
                .map_or(0, |p| p.reserved_margin_usd);
            let old_seller_margin = positions
                .get(&(seller, series_id.clone(), outcome_id.clone()))
                .map_or(0, |p| p.reserved_margin_usd);

            let old_buyer_qty = positions
                .get(&(buyer, series_id.clone(), outcome_id.clone()))
                .map_or(0, |p| p.net_qty);
            let old_seller_qty = positions
                .get(&(seller, series_id.clone(), outcome_id.clone()))
                .map_or(0, |p| p.net_qty);

            let new_buyer_qty = old_buyer_qty + qty;
            let new_seller_qty = old_seller_qty - qty;

            let new_buyer_margin_usd =
                get_required_margin(series, &price, new_buyer_qty, &outcome_id).map_err(|e| {
                    TradeError::Common(CommonError::Internal(format!(
                        "Payoff calculation failed: {e:?}"
                    )))
                })?;
            let new_seller_margin_usd =
                get_required_margin(series, &price, new_seller_qty, &outcome_id).map_err(|e| {
                    TradeError::Common(CommonError::Internal(format!(
                        "Payoff calculation failed: {e:?}"
                    )))
                })?;

            let old_buyer_margin_at_price =
                get_required_margin(series, &price, old_buyer_qty, &outcome_id).map_err(|e| {
                    TradeError::Common(CommonError::Internal(format!(
                        "Payoff calculation failed: {e:?}"
                    )))
                })?;
            let old_seller_margin_at_price =
                get_required_margin(series, &price, old_seller_qty, &outcome_id).map_err(|e| {
                    TradeError::Common(CommonError::Internal(format!(
                        "Payoff calculation failed: {e:?}"
                    )))
                })?;

            // Mark-to-Market Cashflow Model:
            // We calculate the realized PnL of the existing position
            // by comparing its cost-basis (old_margin) to its value at
            // the CURRENT trade price (old_margin_at_price). An option
            // reserves nothing at any price, so this term is zero for it:
            // its profit and loss is the premiums it paid and received.
            // `cash_delta` is what leaves the cash balance, so the premium
            // is added for the buyer and subtracted for the seller.
            let buyer_cash_delta = (old_buyer_margin.cast_signed())
                - (old_buyer_margin_at_price.cast_signed())
                + premium;
            let seller_cash_delta = (old_seller_margin.cast_signed())
                - (old_seller_margin_at_price.cast_signed())
                - premium;

            // Margin Delta:
            // We calculate how much the TOTAL reserved margin in the account should change.
            // This must account for:
            // 1. The change in the position's margin requirement (new_margin - old_pos_margin)
            // 2. The release of the specific order's collateral (unblock_amount)
            let b_reserved_delta = (new_buyer_margin_usd.cast_signed())
                - (old_buyer_margin.cast_signed())
                - (buyer_unblock_amount.unwrap_or(0).cast_signed());
            let s_reserved_delta = (new_seller_margin_usd.cast_signed())
                - (old_seller_margin.cast_signed())
                - (seller_unblock_amount.unwrap_or(0).cast_signed());

            Ok::<_, TradeError>((
                buyer_cash_delta,
                seller_cash_delta,
                b_reserved_delta,
                s_reserved_delta,
                new_buyer_margin_usd,
                new_seller_margin_usd,
            ))
        })?;

    // Atomicity: Validation and Calculation Phase
    // No state and no memory is mutated during this phase.
    // If ANY check fails (InsufficientMargin, etc.), we return early with an Err,
    // leaving the system state exactly as it was.
    ACCOUNT_STATES.with(|accounts| {
        let accounts = accounts.borrow();
        let domain = series.balance_domain;

        if domain == BalanceDomain::Social {
            return Ok(());
        }

        // Both sides must be able to carry their post-trade reserved margin;
        // a failure on either rejects the whole trade.
        for (user, reserved_delta, cash_delta) in [
            (buyer, buyer_reserved_delta, buyer_cash_delta),
            (seller, seller_reserved_delta, seller_cash_delta),
        ] {
            let account = accounts
                .get(&user)
                .cloned()
                .unwrap_or_else(|| AccountState::new(user));
            let equity = account.calculate_raw_equity_i128(domain, &configs, &metrics);
            ensure_post_trade_margin(
                user,
                account.get_reserved_margin_usd(domain),
                reserved_delta,
                equity,
                cash_delta,
            )?;
        }

        Ok::<(), TradeError>(())
    })?;

    // Mutation Phase: Apply all changes only after all validations pass.
    ACCOUNT_STATES.with(|accounts| {
        let mut accounts = accounts.borrow_mut();
        let domain = series.balance_domain;

        // Update Buyer
        let buyer_acc = accounts
            .entry(buyer)
            .or_insert_with(|| AccountState::new(buyer));
        let buyer_cash = buyer_acc.get_cash_balance_usd(domain);
        buyer_acc.set_cash_balance_usd(domain, buyer_cash - buyer_cash_delta);

        // If buyer == seller, this is the same object. We must fetch again if we want to be safe,
        // but here we can just update it.
        let current_reserved = buyer_acc.get_reserved_margin_usd(domain);
        if buyer_reserved_delta > 0 {
            buyer_acc.set_reserved_margin_usd(
                domain,
                current_reserved + (buyer_reserved_delta.cast_unsigned()),
            );
        } else {
            buyer_acc.set_reserved_margin_usd(
                domain,
                current_reserved.saturating_sub(buyer_reserved_delta.unsigned_abs()),
            );
        }

        // Update Seller
        let seller_acc = accounts
            .entry(seller)
            .or_insert_with(|| AccountState::new(seller));
        let seller_cash = seller_acc.get_cash_balance_usd(domain);
        seller_acc.set_cash_balance_usd(domain, seller_cash - seller_cash_delta);

        let current_reserved = seller_acc.get_reserved_margin_usd(domain);
        if seller_reserved_delta > 0 {
            seller_acc.set_reserved_margin_usd(
                domain,
                current_reserved + (seller_reserved_delta.cast_unsigned()),
            );
        } else {
            seller_acc.set_reserved_margin_usd(
                domain,
                current_reserved.saturating_sub(seller_reserved_delta.unsigned_abs()),
            );
        }
    });

    POSITIONS.with(|positions: &RefCell<PositionsMap>| {
        let mut positions = positions.borrow_mut();

        let b_pos = positions
            .entry((buyer, series_id.clone(), outcome_id.clone()))
            .or_insert(Position {
                user: buyer,
                series_id: series_id.clone(),
                outcome_id: outcome_id.clone(),
                net_qty: 0,
                reserved_margin_usd: 0,
            });
        b_pos.net_qty += qty;
        b_pos.reserved_margin_usd = new_buyer_margin_usd;

        let s_pos = positions
            .entry((seller, series_id.clone(), outcome_id.clone()))
            .or_insert(Position {
                user: seller,
                series_id: series_id.clone(),
                outcome_id,
                net_qty: 0,
                reserved_margin_usd: 0,
            });
        s_pos.net_qty -= qty;
        s_pos.reserved_margin_usd = new_seller_margin_usd;
    });

    let event_id = NEXT_EVENT_ID.with(|id| {
        let mut id = id.borrow_mut();
        let current = *id;
        *id += 1;
        current
    });

    // Single timestamp for the trade so both counterparty rows (and the
    // price-history point derived from them) agree.
    let timestamp = now_ns();

    EVENTS.with(|events| {
        let mut events = events.borrow_mut();

        // Buyer Event
        events.push(Event {
            event_id,
            clearing_id: canister_id(),
            series_id: series_id.clone(),
            user: buyer,
            qty,
            price: price.clone(),
            event_type: EventType::Executed,
            timestamp,
        });

        // Seller Event (using same event_id or should it be different? Usually history shows the
        // interaction) We use the same event_id as it's the same trade, but now indexed for
        // both users.
        events.push(Event {
            event_id,
            clearing_id: canister_id(),
            series_id: series_id.clone(),
            user: seller,
            qty: -qty,
            price: price.clone(),
            event_type: EventType::Executed,
            timestamp,
        });
    });

    // Maintain the per-series price-history index incrementally (one point per
    // trade), keeping `list_series_trade_history` reads off the full event log.
    index_executed_trade(
        &series_id,
        SeriesTradePoint {
            event_id,
            price,
            qty,
            timestamp,
        },
    );

    EXECUTED_TRADES.with(|m| {
        m.borrow_mut().insert(trade_id, event_id);
    });

    Ok(true)
}

#[cfg(test)]
mod tests {
    use candid::Principal;
    use shared::types::{
        BalanceDomain, Description, PayoffType, PayoutUnit, Price, Resolution, Series, SeriesId,
    };

    use crate::{
        api::trade::errors::TradeError,
        memory::{ACCOUNT_STATES, SERIES},
        trade::{service::execute_trade_impl, types::ExecuteTradeParams},
        types::{margin::AccountState, trade::TradeId, user::User},
    };

    #[test]
    fn trade_atomicity_on_failure() {
        let buyer_p = Principal::from_slice(&[1]);
        let seller_p = Principal::from_slice(&[2]);
        let buyer = User(buyer_p);
        let seller = User(seller_p);
        let series_id = SeriesId::from("test".to_owned());

        let series = Series {
            resolution: Resolution::new("Resolved per oracle at expiry"),
            series_id: series_id.clone(),
            underlying: "BTC".to_owned(),
            expiry_ns: 2_000_000_000,
            start_ns: None,
            payoff_type: PayoffType::Linear,
            strike: None,
            settlement_cap: Some(Price::new(100_000_000_000, 8)),
            price_precision: 8,
            payout_unit: PayoutUnit::usd(),
            oracle_source: "oracle".to_owned(),
            creator: Principal::anonymous(),
            created_at_ns: 1_000_000_000,
            title: "Test".to_owned(),
            description: Description::plain("Test Description"),
            outcomes: None,
            icon_url: None,
            banner_url: None,
            balance_domain: BalanceDomain::Settlement,
            trading_access: vec![],
            engine_id: None,
            forked_from: None,
            trading_rules: None,
            locale: None,
        };

        // Initialize state
        SERIES.with(|s| s.borrow_mut().insert(series_id.clone(), series.clone()));

        ACCOUNT_STATES.with(|accounts| {
            let mut accounts = accounts.borrow_mut();
            accounts.clear();

            // Buyer has enough margin ($2000)
            let mut b_acc = AccountState::new(buyer);
            b_acc.set_cash_balance_usd(BalanceDomain::Settlement, 20_000_000);
            accounts.insert(buyer, b_acc);

            // Seller has NO margin
            let mut s_acc = AccountState::new(seller);
            s_acc.set_cash_balance_usd(BalanceDomain::Settlement, 0);
            accounts.insert(seller, s_acc);
        });

        let params = ExecuteTradeParams {
            trade_id: TradeId::from("trade_1".to_owned()),
            series_id: series_id.clone(),
            buyer,
            seller,
            qty: 1,                               // 1 unit
            price: Price::new(60_000_000_000, 8), // $600
            buyer_unblock_amount: None,
            seller_unblock_amount: None,
            outcome_id: None,
        };

        // Trade should fail for seller due to insufficient margin
        let result = execute_trade_impl(&series, params);
        assert!(result.is_err());

        if let Err(TradeError::InsufficientMargin { user, .. }) = result {
            assert_eq!(user, seller);
        } else {
            panic!("Expected InsufficientMargin for seller");
        }

        // Verify Buyer's balance was NOT decremented
        ACCOUNT_STATES.with(|accounts| {
            let accounts = accounts.borrow();
            let b_acc = accounts.get(&buyer).unwrap();
            assert_eq!(
                b_acc.get_cash_balance_usd(BalanceDomain::Settlement),
                20_000_000,
                "Buyer's cash should NOT be debited on seller failure"
            );
        });
    }

    #[test]
    fn self_trading() {
        let user_p = Principal::from_slice(&[1]);
        let user = User(user_p);
        let series_id = SeriesId::from("test".to_owned());

        let series = Series {
            resolution: Resolution::new("Resolved per oracle at expiry"),
            series_id: series_id.clone(),
            underlying: "BTC".to_owned(),
            expiry_ns: 2_000_000_000,
            start_ns: None,
            payoff_type: PayoffType::Call,
            strike: Some(Price::new(50_000_000_000, 8)),
            settlement_cap: None,
            price_precision: 8,
            payout_unit: PayoutUnit::usd(),
            oracle_source: "oracle".to_owned(),
            creator: Principal::anonymous(),
            created_at_ns: 1_000_000_000,
            title: "Test".to_owned(),
            description: Description::plain("Test Description"),
            outcomes: None,
            icon_url: None,
            banner_url: None,
            balance_domain: BalanceDomain::Settlement,
            trading_access: vec![],
            engine_id: None,
            forked_from: None,
            trading_rules: None,
            locale: None,
        };

        let params = ExecuteTradeParams {
            trade_id: TradeId::from("trade_self".to_owned()),
            series_id: series_id.clone(),
            buyer: user,
            seller: user,
            qty: 1,
            price: Price::new(60_000_000_000, 8),
            buyer_unblock_amount: None,
            seller_unblock_amount: None,
            outcome_id: None,
        };

        let result = execute_trade_impl(&series, params);
        assert!(matches!(result, Err(TradeError::SelfTradingNotAllowed)));
    }
}
