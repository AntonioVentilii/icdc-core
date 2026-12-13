use core::cell::RefCell;

use shared::{
    constants::USD_DECIMALS,
    types::{BalanceDomain, OutcomeId, PayoffType, Price, Series, SeriesId},
};

use crate::{
    api::trade::errors::TradeError,
    memory::{
        index_executed_trade, ACCOUNT_STATES, ASSET_METRICS, COLLATERAL_ASSETS, EVENTS,
        EXECUTED_TRADES, NEXT_EVENT_ID, POSITIONS,
    },
    payoffs::{get_required_margin, get_trade_premium, scale_price, RoundingMode},
    risk::{
        heartbeat::check_open_interest_cap, margin_engine_active,
        waterfall::is_default_fund_account,
    },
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
        amounts::{add_signed, apply_reserved_delta, signed, sub_signed},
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

/// Executes a trade: [`apply_trade`], behind the gates of [`check_trade_gates`] for both
/// parties. The gates run after the checks that answer a replayed trade and refuse a
/// self-trade, so both keep their answer.
pub(crate) fn execute_trade_impl(
    series: &Series,
    params: ExecuteTradeParams,
) -> Result<bool, TradeError> {
    let replay = EXECUTED_TRADES.with(|m| m.borrow().contains_key(&params.trade_id));
    if !replay && params.buyer != params.seller {
        let outcome_id = params.outcome_id.as_ref();
        let parties = [
            position_change(series, outcome_id, params.buyer, params.qty)?,
            position_change(
                series,
                outcome_id,
                params.seller,
                sub_signed(0, params.qty)?,
            )?,
        ];
        check_trade_gates(series, outcome_id, &parties, now_ns())?;
    }
    apply_trade(series, params)
}

/// `user`'s position on the series before a trade that adds `delta` to it, and after:
/// `(user, before, after)`, as [`check_trade_gates`] reads a party.
///
/// # Errors
/// [`CommonError::MathOverflow`] when the position after the trade does not fit.
pub(crate) fn position_change(
    series: &Series,
    outcome_id: Option<&OutcomeId>,
    user: User,
    delta: i128,
) -> Result<(User, i128, i128), TradeError> {
    let before = POSITIONS.with(|positions| {
        positions
            .borrow()
            .get(&(user, series.series_id.clone(), outcome_id.cloned()))
            .map_or(0, |p| p.net_qty)
    });
    Ok((user, before, add_signed(before, delta)?))
}

/// The gates a trade passes for `parties`, each with its position on the series before and
/// after the trade ([`position_change`]): no party is the default fund's account, which only
/// the clearing itself moves, nor has its position held by a position transfer
/// ([`ensure_position_free`]); then the gate on short options ([`check_short_option`]), the
/// deleveraging-only gate (`docs/risk/margin-model.md`, section 5.4) and the open interest cap
/// ([`check_open_interest_cap`]).
///
/// Every trade a party asks for passes them for both sides ([`execute_trade_impl`]). A
/// liquidation step passes them for the resting order it fills
/// (`crate::risk::heartbeat`), so a maker is held to what any fill of its order holds it to.
///
/// # Errors
/// The [`TradeError`] of the first gate that refuses.
pub(crate) fn check_trade_gates(
    series: &Series,
    outcome_id: Option<&OutcomeId>,
    parties: &[(User, i128, i128)],
    now: u64,
) -> Result<(), TradeError> {
    for (user, _, _) in parties {
        if is_default_fund_account(*user) {
            return Err(TradeError::DefaultFundAccount);
        }
        ensure_position_free(*user, &series.series_id, outcome_id)?;
    }
    let changes: Vec<(i128, i128)> = parties
        .iter()
        .map(|(_, before, after)| (*before, *after))
        .collect();
    check_short_option(series, &changes, margin_engine_active())?;
    check_deleveraging_only(series, &changes, now)?;
    check_open_interest_cap(series, parties, now)?;
    Ok(())
}

/// Checks that an account can carry the reserved margin a trade leaves it with.
///
/// The equity that counts is the one the account has **after** the trade: the
/// mutation takes the mark to market of the existing position out of the cash
/// balance. Checking the equity from before the trade would let an account
/// with a losing position add exposure against money it is about to lose.
pub(crate) fn ensure_post_trade_margin(
    user: User,
    required: u128,
    post_trade_equity: i128,
) -> Result<(), PostTradeMarginError> {
    if post_trade_equity < signed(required)? {
        return Err(PostTradeMarginError::InsufficientMargin {
            user,
            balance: post_trade_equity.max(0).unsigned_abs(),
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

    check_payoff_bound(series, price)
}

/// The bound of [`ensure_price_within_payoff_bound`] itself, whatever the balance domain of
/// the series: a limit order is held to it on a `Social` series too.
pub(crate) fn check_payoff_bound(series: &Series, price: &Price) -> Result<(), TradeError> {
    let asset_decimals = u32::from(USD_DECIMALS);
    // Ceil, as `get_required_margin` does for the entry price.
    let price_usd = scale_price(
        price.value(),
        asset_decimals,
        u32::from(price.decimals()),
        RoundingMode::Ceil,
    )?;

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
            )?;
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

/// What a party's side of a trade must satisfy to be accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LegCover {
    /// The party's equity after the trade covers its reserved margin after the trade: the rule
    /// of every trade a party asks for.
    PostTradeMargin,
    /// The trade only reduces the party's position, towards zero and never past it. This is
    /// the rule of a closure the clearing itself carries out (a liquidation step, an
    /// auto-deleveraging): it is accepted whatever the party's equity, since it lowers what the
    /// party reserves.
    Reducing,
}

/// One party's side of a trade.
struct Leg {
    user: User,
    cover: LegCover,
    /// What the trade adds to the party's position: positive for the buyer, negative for the
    /// seller.
    qty_delta: i128,
    /// The option premium that leaves the party's cash: positive for the buyer, negative for the
    /// seller, zero for every other payoff.
    premium_paid_usd: i128,
    /// The reservation of the order this trade fills, released with it.
    unblock_usd: u128,
}

/// What a trade leaves one party with: every figure the mutation writes, computed and checked
/// before anything is written.
struct LegOutcome {
    user: User,
    net_qty: i128,
    position_margin_usd: u128,
    cash_usd: i128,
    reserved_usd: u128,
}

/// Computes what `leg` leaves its party with and checks that the party can carry it. Nothing is
/// mutated.
///
/// # Errors
/// [`TradeError::InsufficientMargin`] when the party's equity after the trade does not cover its
/// reserved margin after the trade;
/// [`CommonError::MathOverflow`](crate::types::errors::CommonError) when a quantity or an amount
/// does not fit.
fn leg_outcome(
    series: &Series,
    series_id: &SeriesId,
    outcome_id: Option<&OutcomeId>,
    price: &Price,
    leg: &Leg,
) -> Result<LegOutcome, TradeError> {
    let outcome_id = outcome_id.cloned();
    let (old_qty, old_margin_usd) = POSITIONS.with(|positions| {
        positions
            .borrow()
            .get(&(leg.user, series_id.clone(), outcome_id.clone()))
            .map_or((0, 0), |p| (p.net_qty, p.reserved_margin_usd))
    });

    let net_qty = add_signed(old_qty, leg.qty_delta)?;
    let position_margin_usd = get_required_margin(series, price, net_qty, &outcome_id)?;
    let old_margin_at_price_usd = get_required_margin(series, price, old_qty, &outcome_id)?;

    // Mark-to-Market Cashflow Model:
    // We calculate the realized PnL of the existing position by comparing its
    // cost-basis (old_margin) to its value at the CURRENT trade price
    // (old_margin_at_price). An option reserves nothing at any price, so this
    // term is zero for it: its profit and loss is the premiums it paid and
    // received. `cash_delta` is what leaves the cash balance, so the premium is
    // added for the buyer and subtracted for the seller.
    let cash_delta = add_signed(
        sub_signed(signed(old_margin_usd)?, signed(old_margin_at_price_usd)?)?,
        leg.premium_paid_usd,
    )?;

    // Margin Delta: how much the TOTAL reserved margin of the account changes.
    // 1. The change in the position's margin requirement (new_margin - old_pos_margin)
    // 2. The release of the specific order's collateral (unblock_amount)
    let reserved_delta = sub_signed(
        sub_signed(signed(position_margin_usd)?, signed(old_margin_usd)?)?,
        signed(leg.unblock_usd)?,
    )?;

    let domain = series.balance_domain;
    let account = ACCOUNT_STATES
        .with(|accounts| accounts.borrow().get(&leg.user).cloned())
        .unwrap_or_else(|| AccountState::new(leg.user));
    let reserved_usd =
        apply_reserved_delta(account.get_reserved_margin_usd(domain), reserved_delta)?;

    match leg.cover {
        LegCover::Reducing => {
            let reduces = net_qty.unsigned_abs() < old_qty.unsigned_abs()
                && (net_qty == 0 || net_qty.signum() == old_qty.signum());
            if !reduces {
                return Err(TradeError::Common(CommonError::Internal(format!(
                    "a closure must reduce the position: {old_qty} to {net_qty}"
                ))));
            }
        }
        LegCover::PostTradeMargin if domain != BalanceDomain::Social => {
            let configs = COLLATERAL_ASSETS.with(|c| c.borrow().clone());
            let metrics = ASSET_METRICS.with(|m| m.borrow().clone());
            let equity = account.calculate_raw_equity_i128(domain, &configs, &metrics)?;
            ensure_post_trade_margin(leg.user, reserved_usd, sub_signed(equity, cash_delta)?)?;
        }
        LegCover::PostTradeMargin => {}
    }

    Ok(LegOutcome {
        user: leg.user,
        net_qty,
        position_margin_usd,
        cash_usd: sub_signed(account.get_cash_balance_usd(domain), cash_delta)?,
        reserved_usd,
    })
}

/// What closing `closed` contracts of `user`'s position at `price` would leave the account
/// with: its cash balance and its reserved margin in the series' balance domain. `closed` is
/// signed as the change of the position. Nothing is written.
///
/// # Errors
/// [`TradeError`] when the change does not reduce the position, or a figure does not fit.
pub(crate) fn preview_closing(
    series: &Series,
    outcome_id: Option<&OutcomeId>,
    price: &Price,
    user: User,
    closed: i128,
) -> Result<(i128, u128), TradeError> {
    let leg = Leg {
        user,
        cover: LegCover::Reducing,
        qty_delta: closed,
        premium_paid_usd: signed(get_trade_premium(series, price, closed)?)?
            .checked_mul(closed.signum())
            .ok_or(TradeError::Common(CommonError::MathOverflow))?,
        unblock_usd: 0,
    };
    let outcome = leg_outcome(series, &series.series_id, outcome_id, price, &leg)?;
    Ok((outcome.cash_usd, outcome.reserved_usd))
}

/// Internal implementation of trade execution.
///
/// 1. Calculates margin requirements and cash flows.
/// 2. Validates solvency for both parties.
/// 3. Atomically updates account balances and positions.
/// 4. Emits execution events.
fn apply_trade(series: &Series, params: ExecuteTradeParams) -> Result<bool, TradeError> {
    apply_trade_covered(
        series,
        params,
        LegCover::PostTradeMargin,
        LegCover::PostTradeMargin,
    )
}

/// [`apply_trade`] with the rule each side must satisfy named by the caller. A trade a party
/// asks for goes through [`execute_trade_impl`]; this is for the closures the clearing itself
/// carries out (`crate::risk::liquidation`), where the side being closed is
/// [`LegCover::Reducing`].
pub(crate) fn apply_trade_covered(
    series: &Series,
    params: ExecuteTradeParams,
    buyer_cover: LegCover,
    seller_cover: LegCover,
) -> Result<bool, TradeError> {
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

    // The premium of an option, paid by the buyer to the seller in this same
    // message: one figure, so the two cash balances move by the same amount.
    // Zero for every other payoff.
    let premium = signed(get_trade_premium(series, &price, qty)?)?;

    // Atomicity: Validation and Calculation Phase
    // No state and no memory is mutated during this phase. Both sides must be
    // able to carry their post-trade reserved margin, and every figure must
    // fit; a failure on either side rejects the whole trade and leaves the
    // system state exactly as it was.
    let outcomes = [
        Leg {
            user: buyer,
            cover: buyer_cover,
            qty_delta: qty,
            premium_paid_usd: premium,
            unblock_usd: buyer_unblock_amount.unwrap_or(0),
        },
        Leg {
            user: seller,
            cover: seller_cover,
            qty_delta: sub_signed(0, qty)?,
            premium_paid_usd: sub_signed(0, premium)?,
            unblock_usd: seller_unblock_amount.unwrap_or(0),
        },
    ]
    .iter()
    .map(|leg| leg_outcome(series, &series_id, outcome_id.as_ref(), &price, leg))
    .collect::<Result<Vec<_>, TradeError>>()?;

    // Mutation Phase: Apply all changes only after all validations pass.
    let domain = series.balance_domain;
    ACCOUNT_STATES.with(|accounts| {
        let mut accounts = accounts.borrow_mut();
        for outcome in &outcomes {
            let account = accounts
                .entry(outcome.user)
                .or_insert_with(|| AccountState::new(outcome.user));
            account.set_cash_balance_usd(domain, outcome.cash_usd);
            account.set_reserved_margin_usd(domain, outcome.reserved_usd);
        }
    });

    POSITIONS.with(|positions: &RefCell<PositionsMap>| {
        let mut positions = positions.borrow_mut();
        for outcome in &outcomes {
            positions.insert(
                (outcome.user, series_id.clone(), outcome_id.clone()),
                Position {
                    user: outcome.user,
                    series_id: series_id.clone(),
                    outcome_id: outcome_id.clone(),
                    net_qty: outcome.net_qty,
                    reserved_margin_usd: outcome.position_margin_usd,
                },
            );
        }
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
