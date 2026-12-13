//! The heartbeat of the risk engine (`docs/risk/margin-model.md`, sections 10.3 to 10.5;
//! `docs/plans/margin-liquidation-implementation.md`, decisions 12 to 17): every beat re-margins
//! a batch of accounts, publishes the Cover 2 target when a pass over all of them completes, and
//! runs one liquidation step for the accounts furthest below their maintenance margin. The open
//! interest cap, which reads what the pass found, is here too.
//!
//! The rules are the pure functions of `crate::risk::liquidation`; this module applies them to
//! the accounts.

use core::{cmp::Reverse, mem, ops::Bound, time::Duration};
use std::collections::BTreeMap;

use ic_cdk_timers::{clear_timer, set_timer};
use shared::{
    constants::USD_DECIMALS,
    types::{BalanceDomain, OutcomeId, PayoffType, Price, Series, SeriesId},
};

use crate::{
    api::trade::errors::TradeError,
    memory::{
        ACCOUNT_STATES, ASSET_METRICS, COLLATERAL_ASSETS, EVENTS, HEARTBEAT_TIMER, LIMIT_ORDERS,
        NEXT_EVENT_ID, POSITIONS, RISK_STATE, SERIES,
    },
    payoffs::{get_required_margin, scale_price, RoundingMode},
    risk::{
        default_fund::{WaterfallCause, FUNDED_DOMAINS},
        fixed::{Fixed, SCALE},
        liquidation::{
            adl_allocation, engine_price, keep_largest, liquidation_fee, maintenance_margin,
            order_price, requirement, requirement_after, shifted, step_quantity, BeatReport,
            LiquidationParams, Opposite, Sweep, Uncovered, BEAT_INSTRUCTION_BUDGET,
            LIQUIDATIONS_PER_BEAT, REMARGIN_BATCH,
        },
        marks::{MarkDetail, Marker},
        state::RiskState,
        stress::Stresser,
        waterfall::{
            default_fund_account, fund_reading, is_default_fund_account, resolve_default,
            Resolution,
        },
        xrc::run_round,
    },
    trade::{
        novation::ensure_position_free,
        orders::{cancel_resting_orders, check_maker_rules, OrderFill},
        service::{
            apply_trade_covered, check_trade_gates, position_change, preview_closing, LegCover,
        },
        types::ExecuteTradeParams,
    },
    types::{
        errors::{AmountOverflow, CommonError},
        event::{Event, EventType},
        margin::{AccountState, PositionsMap},
        trade::{LimitOrder, OpenInterestCapReached, Side, TradeId},
        user::User,
    },
    utils::{
        amounts::{add, add_signed, notional, signed, sub_signed},
        operation_guard::{OperationGuard, OperationKey},
        series::{ensure_series_window, SeriesAccess},
        system::{canister_id, instructions_used, now_ns},
    },
};

/// The margin of an account in one balance domain, on the current margin, in USD base units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Margin {
    /// Cash plus collateral after haircut; negative when the account owes more than it holds.
    pub equity_usd: i128,
    /// Initial margin: what the account's positions and resting orders reserve.
    pub initial_usd: u128,
    /// Maintenance margin: `mm_ratio` of the initial margin.
    pub maintenance_usd: u128,
}

impl Margin {
    /// Whether the account is to be liquidated: it reserves something and its equity is below
    /// its maintenance margin.
    #[must_use]
    pub fn below_maintenance(&self) -> bool {
        self.initial_usd > 0
            && signed(self.maintenance_usd)
                .map_or(true, |maintenance| self.equity_usd < maintenance)
    }
}

fn margin_of(
    account: &AccountState,
    domain: BalanceDomain,
    params: &LiquidationParams,
) -> Result<Margin, AmountOverflow> {
    let configs = COLLATERAL_ASSETS.with(|c| c.borrow().clone());
    let metrics = ASSET_METRICS.with(|m| m.borrow().clone());
    let initial_usd = account.get_reserved_margin_usd(domain);
    Ok(Margin {
        equity_usd: account.calculate_raw_equity_i128(domain, &configs, &metrics)?,
        initial_usd,
        maintenance_usd: maintenance_margin(initial_usd, params.mm_ratio)?,
    })
}

/// The margin of `user` in `domain`; that of an empty account when it has none.
///
/// # Errors
/// [`AmountOverflow`] when the equity does not fit.
pub fn account_margin(user: User, domain: BalanceDomain) -> Result<Margin, AmountOverflow> {
    let account = ACCOUNT_STATES
        .with(|accounts| accounts.borrow().get(&user).cloned())
        .unwrap_or_else(|| AccountState::new(user));
    margin_of(&account, domain, &params())
}

fn params() -> LiquidationParams {
    RISK_STATE.with(|state| state.borrow().liquidation_params())
}

/// Refuses an order placed or cancelled by an account in liquidation in `domain`: until its
/// equity is back at its maintenance margin, only the clearing moves it.
///
/// # Errors
/// [`TradeError::AccountInLiquidation`].
pub(crate) fn ensure_not_in_liquidation(
    user: User,
    domain: BalanceDomain,
) -> Result<(), TradeError> {
    if RISK_STATE.with(|state| state.borrow().in_liquidation(user, domain)) {
        return Err(TradeError::AccountInLiquidation { domain });
    }
    Ok(())
}

/// The positions of `user` in `domain` that can lose more than was paid for them, as the stress
/// library reads them: `Linear` positions and short options. A long option is paid for and
/// owes nothing, `Binary` and `Categorical` positions reserve their largest loss. `replaced`
/// stands for one position as a trade would leave it.
fn stressed_holdings(
    positions: &PositionsMap,
    series: &BTreeMap<SeriesId, Series>,
    user: User,
    domain: BalanceDomain,
    replaced: Option<(&SeriesId, i128)>,
) -> Vec<(SeriesId, i128)> {
    let mut holdings: BTreeMap<SeriesId, i128> = positions
        .range((user, SeriesId::from(String::new()), None)..)
        .take_while(|((owner, _, _), _)| *owner == user)
        .map(|((_, series_id, _), position)| (series_id.clone(), position.net_qty))
        .collect();
    if let Some((series_id, net_qty)) = replaced {
        holdings.insert(series_id.clone(), net_qty);
    }
    holdings
        .into_iter()
        .filter(|(series_id, net_qty)| {
            series.get(series_id).is_some_and(|held| {
                held.balance_domain == domain
                    && match held.payoff_type {
                        PayoffType::Linear => *net_qty != 0,
                        PayoffType::Call | PayoffType::Put => *net_qty < 0,
                        PayoffType::Binary | PayoffType::Categorical => false,
                    }
            })
        })
        .collect()
}

/// What `holdings` could lose under the stress scenarios beyond `equity_usd`, in USD base units,
/// rounded up; `None` when the stressed loss has no answer or the figure does not fit. An
/// account with negative equity already owes that much, so its debt counts on top of its
/// stressed loss.
fn uncovered_loss(
    stresser: &mut Stresser<'_>,
    series: &BTreeMap<SeriesId, Series>,
    domain: BalanceDomain,
    holdings: &[(SeriesId, i128)],
    equity_usd: i128,
) -> Option<u128> {
    let loss_usd = if holdings.is_empty() {
        0
    } else {
        let loss = stresser
            .portfolio(series, domain, holdings)
            .ok()?
            .loss()
            .ok()?;
        let unit = SCALE.unsigned_abs() / 10_u128.pow(u32::from(USD_DECIMALS));
        u128::try_from(loss.raw()).ok()?.div_ceil(unit)
    };
    let uncovered = sub_signed(signed(loss_usd).ok()?, equity_usd).ok()?;
    Some(uncovered.max(0).unsigned_abs())
}

/// Runs `read` with a [`Stresser`] at `now`, the positions and the series.
fn with_stresser<T>(
    now: u64,
    read: impl FnOnce(&mut Stresser<'_>, &PositionsMap, &BTreeMap<SeriesId, Series>) -> T,
) -> T {
    RISK_STATE.with(|state| {
        LIMIT_ORDERS.with(|orders| {
            POSITIONS.with(|positions| {
                SERIES.with(|series| {
                    let state = state.borrow();
                    let mut stresser = Stresser::new(&state, &orders.borrow(), now);
                    read(&mut stresser, &positions.borrow(), &series.borrow())
                })
            })
        })
    })
}

/// One account in one balance domain, as a beat reads it.
struct Reading {
    user: User,
    domain: BalanceDomain,
    margin: Margin,
    uncovered_usd: Option<u128>,
}

fn flag(state: &mut RiskState, user: User, domain: BalanceDomain) -> bool {
    state.liquidation_mut().flagged.insert((user, domain))
}

fn unflag(user: User, domain: BalanceDomain) {
    RISK_STATE.with(|state| {
        let mut state = state.borrow_mut();
        if state.in_liquidation(user, domain) {
            state.liquidation_mut().flagged.remove(&(user, domain));
        }
    });
}

/// Re-margins the next [`REMARGIN_BATCH`] accounts of the pass and returns how many it read.
///
/// For each account and balance domain: an account that reserves something with equity below
/// its maintenance margin is flagged, and its resting orders in the domain are cancelled; one
/// that is back at it is released; one with negative equity and no position goes through the
/// default waterfall; and its uncovered stressed loss is kept when it is among the largest.
/// When the pass has read every account, the Cover 2 target of each balance domain is
/// published: the sum of the two largest uncovered losses, or no answer when an account's
/// stressed loss had none.
pub(crate) fn remargin_batch(now: u64) -> u32 {
    let fund = default_fund_account();
    let params = params();
    let cursor = RISK_STATE.with(|state| state.borrow().liquidation().sweep.cursor);
    let accounts: Vec<AccountState> = ACCOUNT_STATES.with(|accounts| {
        let from = cursor.map_or(Bound::Unbounded, Bound::Excluded);
        accounts
            .borrow()
            .range((from, Bound::Unbounded))
            .filter(|(user, _)| **user != fund)
            .take(REMARGIN_BATCH)
            .map(|(_, account)| account.clone())
            .collect()
    });

    let mut readings: Vec<Reading> = with_stresser(now, |stresser, positions, series| {
        let mut readings = Vec::with_capacity(accounts.len() * FUNDED_DOMAINS.len());
        for account in &accounts {
            for domain in FUNDED_DOMAINS {
                let Ok(margin) = margin_of(account, domain, &params) else {
                    continue;
                };
                let holdings = stressed_holdings(positions, series, account.user, domain, None);
                readings.push(Reading {
                    user: account.user,
                    domain,
                    margin,
                    uncovered_usd: uncovered_loss(
                        stresser,
                        series,
                        domain,
                        &holdings,
                        margin.equity_usd,
                    ),
                });
            }
        }
        readings
    });

    for reading in &mut readings {
        let Reading { user, domain, .. } = *reading;
        if reading.margin.below_maintenance() {
            if RISK_STATE.with(|state| flag(&mut state.borrow_mut(), user, domain)) {
                cancel_resting_orders(|order| {
                    order.creator == user && order.balance_domain == domain
                });
            }
        } else {
            unflag(user, domain);
        }
        if reading.margin.equity_usd < 0 {
            // An account that still holds a position is left to liquidation; a figure that
            // does not fit leaves it for the next pass. One the waterfall took ends flat, with
            // no debt left to count in the target.
            if let Ok(Resolution::Covered(_)) =
                resolve_default(user, domain, &WaterfallCause::Remargining, now)
            {
                reading.uncovered_usd = Some(0);
            }
        }
    }

    RISK_STATE.with(|state| {
        let mut state = state.borrow_mut();
        let sweep = &mut state.liquidation_mut().sweep;
        for reading in &readings {
            match reading.uncovered_usd {
                Some(usd) => keep_largest(
                    sweep.largest.entry(reading.domain).or_default(),
                    Uncovered {
                        account: reading.user,
                        usd,
                    },
                ),
                None => {
                    sweep.no_answer.insert(reading.domain);
                }
            }
        }
        sweep.cursor = accounts.last().map(|account| account.user);
        if accounts.len() < REMARGIN_BATCH {
            let Sweep {
                largest, no_answer, ..
            } = mem::take(sweep);
            for domain in FUNDED_DOMAINS {
                let target = largest
                    .get(&domain)
                    .map_or(Some(0), |kept| requirement(kept).ok())
                    .filter(|_| !no_answer.contains(&domain));
                state.publish_default_fund_target(domain, target);
            }
            state.liquidation_mut().largest_uncovered = largest;
        }
    });
    u32::try_from(accounts.len()).unwrap_or(u32::MAX)
}

/// A position a liquidation step may close: its series, what it holds and its liquidation
/// mark.
struct Candidate {
    series: Series,
    outcome_id: Option<OutcomeId>,
    net_qty: i128,
    reserved_usd: u128,
    mark: Fixed,
}

/// The positions of `user` in `domain` that the engine can close, the one that reserves most
/// first: those whose series has a liquidation mark and that no position transfer holds.
/// `Binary` and `Categorical` series have no mark.
fn candidates(user: User, domain: BalanceDomain, now: u64) -> Vec<Candidate> {
    let mut found: Vec<Candidate> = RISK_STATE.with(|state| {
        LIMIT_ORDERS.with(|orders| {
            POSITIONS.with(|positions| {
                SERIES.with(|series| {
                    let state = state.borrow();
                    let series = series.borrow();
                    let mut marker = Marker::new(&state, &orders.borrow(), now);
                    positions
                        .borrow()
                        .range((user, SeriesId::from(String::new()), None)..)
                        .take_while(|((owner, _, _), _)| *owner == user)
                        .filter(|(_, position)| position.net_qty != 0)
                        .filter_map(|((_, series_id, outcome_id), position)| {
                            let held = series
                                .get(series_id)
                                .filter(|held| held.balance_domain == domain)?;
                            ensure_position_free(user, series_id, outcome_id.as_ref()).ok()?;
                            let mark = marker.mark(held).ok()?;
                            Some(Candidate {
                                series: held.clone(),
                                outcome_id: outcome_id.clone(),
                                net_qty: position.net_qty,
                                reserved_usd: position.reserved_margin_usd,
                                mark: match mark.detail {
                                    MarkDetail::Linear {
                                        liquidation_mark, ..
                                    } => liquidation_mark,
                                    MarkDetail::Option { .. } => mark.mark,
                                },
                            })
                        })
                        .collect()
                })
            })
        })
    });
    found.sort_by_key(|candidate| Reverse(candidate.reserved_usd));
    found
}

/// What one liquidation step closed, in contracts, and the fee it charged.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StepReport {
    /// The series the step closed on; `None` when the account had nothing the engine can
    /// close, or was no longer below its maintenance margin.
    pub series_id: Option<SeriesId>,
    /// Closed against resting orders.
    pub book: u128,
    /// Taken over by the default fund.
    pub fund: u128,
    /// Closed against opposite positions by auto-deleveraging.
    pub deleveraged: u128,
    /// The liquidation fee, in USD base units.
    pub fee_usd: u128,
}

/// A step being carried out: who is closed, on what, and at which mark.
struct Step<'a> {
    user: User,
    target: &'a Candidate,
    params: &'a LiquidationParams,
    now: u64,
    /// Numbers the trades of the step, so each has its own id.
    trades: u32,
}

impl Step<'_> {
    /// Whether the account sells to close: it is long.
    fn sells(&self) -> bool {
        self.target.net_qty > 0
    }

    /// Closes `qty` contracts against `counterparty` at `price`.
    fn close(
        &mut self,
        counterparty: User,
        qty: u128,
        price: Price,
        counterparty_cover: LegCover,
        counterparty_unblock_usd: Option<u128>,
    ) -> Result<(), TradeError> {
        self.trades += 1;
        let series = &self.target.series;
        let trade_id = TradeId::from(format!(
            "liquidation:{}:{:?}:{}:{}",
            self.user.principal(),
            series.balance_domain,
            self.now,
            self.trades
        ));
        let (buyer, seller, covers, unblocks) = if self.sells() {
            (
                counterparty,
                self.user,
                (counterparty_cover, LegCover::Reducing),
                (counterparty_unblock_usd, None),
            )
        } else {
            (
                self.user,
                counterparty,
                (LegCover::Reducing, counterparty_cover),
                (None, counterparty_unblock_usd),
            )
        };
        apply_trade_covered(
            series,
            ExecuteTradeParams {
                trade_id,
                series_id: series.series_id.clone(),
                outcome_id: self.target.outcome_id.clone(),
                buyer,
                seller,
                qty: signed(qty)?,
                price,
                buyer_unblock_amount: unblocks.0,
                seller_unblock_amount: unblocks.1,
            },
            covers.0,
            covers.1,
        )
        .map(|_| ())
    }

    /// The resting orders that may take the step: on the other side, not the account's own nor
    /// the fund's, priced within `liquidation_slippage` of the mark, best price first.
    fn resting_orders(&self) -> Vec<LimitOrder> {
        let sells = self.sells();
        let Ok(limit) = shifted(self.target.mark, self.params.liquidation_slippage, !sells) else {
            return Vec::new();
        };
        let mut orders: Vec<(Fixed, LimitOrder)> = LIMIT_ORDERS.with(|orders| {
            orders
                .borrow()
                .values()
                .filter(|order| {
                    order.series_id == self.target.series.series_id
                        && order.outcome_id == self.target.outcome_id
                        && (order.side == Side::Buy) == sells
                        && order.creator != self.user
                        && !is_default_fund_account(order.creator)
                })
                .filter_map(|order| Some((order_price(&order.price).ok()?, order.clone())))
                .filter(|(price, _)| {
                    if sells {
                        *price >= limit
                    } else {
                        *price <= limit
                    }
                })
                .collect()
        });
        orders.sort_by(|(a, _), (b, _)| if sells { b.cmp(a) } else { a.cmp(b) });
        orders.into_iter().map(|(_, order)| order).collect()
    }

    /// Whether a fill of `fill` contracts of `order` passes the gates any fill of it passes: the
    /// series is open to new exposure, the maker's trading rules, and [`check_trade_gates`] for
    /// the maker and the account closed with it, the open interest cap included.
    fn fill_passes_gates(&self, order: &LimitOrder, fill: i128) -> Result<(), TradeError> {
        let series = &self.target.series;
        let outcome_id = self.target.outcome_id.as_ref();
        ensure_series_window(series, SeriesAccess::OpenExposure, self.now)?;
        check_maker_rules(series, order, fill)?;
        // The maker buys what the account sells, and sells what it buys.
        let (maker_delta, own_delta) = if self.sells() {
            (fill, sub_signed(0, fill)?)
        } else {
            (sub_signed(0, fill)?, fill)
        };
        let parties = [
            position_change(series, outcome_id, order.creator, maker_delta)?,
            position_change(series, outcome_id, self.user, own_delta)?,
        ];
        check_trade_gates(series, outcome_id, &parties, self.now)
    }

    /// Closes up to `qty` contracts against the book and returns what it closed. An order whose
    /// maker cannot carry the fill, or that a gate of any fill refuses
    /// ([`Self::fill_passes_gates`]), is passed over and stays on the book.
    fn through_the_book(&mut self, qty: u128) -> u128 {
        let mut closed = 0;
        for order in self.resting_orders() {
            let fill = (qty - closed).min(order.qty.unsigned_abs());
            if fill == 0 {
                break;
            }
            let Some(plan) = signed(fill).ok().and_then(|fill| {
                self.fill_passes_gates(&order, fill).ok()?;
                OrderFill::plan(&order, &self.target.series, fill).ok()
            }) else {
                continue;
            };
            let filled = self.close(
                order.creator,
                fill,
                order.price.clone(),
                LegCover::PostTradeMargin,
                Some(plan.unblock_usd),
            );
            if filled.is_ok() {
                plan.write_book(order);
                closed += fill;
            }
        }
        closed
    }

    /// The mark moved by `shift` against the account: down when it sells, up when it buys.
    fn price_against(&self, shift: Fixed) -> Result<Price, TradeError> {
        shifted(self.target.mark, shift, !self.sells())
            .and_then(engine_price)
            .map_err(|error| TradeError::Common(CommonError::Internal(error.to_string())))
    }

    /// Has the default fund's account take `qty` contracts over at the mark less
    /// `liquidation_discount`, when it can carry them. Returns what it took.
    fn taken_by_the_fund(&mut self, qty: u128) -> u128 {
        let taken = self
            .price_against(self.params.liquidation_discount)
            .and_then(|price| {
                self.close(
                    default_fund_account(),
                    qty,
                    price,
                    LegCover::PostTradeMargin,
                    None,
                )
            });
        if taken.is_ok() {
            qty
        } else {
            0
        }
    }

    /// The positions on the other side of the series, with their unrealised profit at `mark`.
    fn opposite_positions(&self, mark: &Price) -> Vec<Opposite> {
        let sells = self.sells();
        let series = &self.target.series;
        POSITIONS.with(|positions| {
            positions
                .borrow()
                .iter()
                .filter(|((owner, series_id, outcome_id), position)| {
                    *owner != self.user
                        && *series_id == series.series_id
                        && *outcome_id == self.target.outcome_id
                        && (position.net_qty < 0) == sells
                        && position.net_qty != 0
                        && ensure_position_free(*owner, series_id, outcome_id.as_ref()).is_ok()
                })
                .filter_map(|((owner, _, outcome_id), position)| {
                    let at_mark =
                        get_required_margin(series, mark, position.net_qty, outcome_id).ok()?;
                    Some(Opposite {
                        account: *owner,
                        size: position.net_qty.unsigned_abs(),
                        profit_usd: sub_signed(
                            signed(at_mark).ok()?,
                            signed(position.reserved_margin_usd).ok()?,
                        )
                        .ok()?,
                    })
                })
                .collect()
        })
    }

    /// Closes up to `qty` contracts against the opposite positions of the series
    /// ([`adl_allocation`]), at the mark moved by `adl_price_adjustment` in their favour.
    /// Returns what it closed.
    fn by_deleveraging(&mut self, qty: u128, mark: &Price) -> u128 {
        let Ok(price) = self.price_against(self.params.adl_price_adjustment) else {
            return 0;
        };
        let shares = adl_allocation(qty, &self.opposite_positions(mark)).unwrap_or_default();
        let mut closed = 0;
        for (account, share) in shares {
            if self
                .close(account, share, price.clone(), LegCover::Reducing, None)
                .is_ok()
            {
                closed += share;
            }
        }
        closed
    }
}

/// The fewest contracts, up to `step`, whose closure at `mark` brings the account back to its
/// maintenance margin; `step` when even that does not.
fn smallest_restoring(
    user: User,
    target: &Candidate,
    mark: &Price,
    params: &LiquidationParams,
    step: u128,
) -> u128 {
    let domain = target.series.balance_domain;
    let Ok(now) = account_margin(user, domain) else {
        return step;
    };
    let cash_now = ACCOUNT_STATES.with(|accounts| {
        accounts
            .borrow()
            .get(&user)
            .map_or(0, |account| account.get_cash_balance_usd(domain))
    });
    let restores = |qty: u128| -> bool {
        let Ok(closed) = signed(qty).map(|qty| if target.net_qty > 0 { -qty } else { qty }) else {
            return false;
        };
        preview_closing(
            &target.series,
            target.outcome_id.as_ref(),
            mark,
            user,
            closed,
        )
        .ok()
        .and_then(|(cash, reserved)| {
            let equity = add_signed(now.equity_usd, sub_signed(cash, cash_now).ok()?).ok()?;
            let maintenance = signed(maintenance_margin(reserved, params.mm_ratio).ok()?).ok()?;
            Some(equity >= maintenance)
        })
        .unwrap_or(false)
    };
    if !restores(step) {
        return step;
    }
    let (mut low, mut high) = (1, step);
    while low < high {
        let middle = low + (high - low) / 2;
        if restores(middle) {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    low
}

/// Moves the liquidation fee from the account to the default fund and returns it: `fee` of the
/// notional closed at the mark, never more than the equity the account has left.
fn charge_fee(
    user: User,
    domain: BalanceDomain,
    notional_usd: u128,
    params: &LiquidationParams,
) -> Result<u128, AmountOverflow> {
    let equity = account_margin(user, domain)?.equity_usd;
    let fee = liquidation_fee(notional_usd, params.liquidation_fee, equity)?;
    if fee == 0 {
        return Ok(0);
    }
    let fund = default_fund_account();
    let cash = |account: User| {
        ACCOUNT_STATES.with(|accounts| {
            accounts
                .borrow()
                .get(&account)
                .map_or(0, |state| state.get_cash_balance_usd(domain))
        })
    };
    let user_cash = sub_signed(cash(user), signed(fee)?)?;
    let fund_cash = add_signed(cash(fund), signed(fee)?)?;
    ACCOUNT_STATES.with(|accounts| {
        let mut accounts = accounts.borrow_mut();
        for (account, cash_usd) in [(user, user_cash), (fund, fund_cash)] {
            accounts
                .entry(account)
                .or_insert_with(|| AccountState::new(account))
                .set_cash_balance_usd(domain, cash_usd);
        }
    });
    Ok(fee)
}

fn record_liquidation(user: User, series_id: &SeriesId, qty: i128, price: Price, now: u64) {
    let event_id = NEXT_EVENT_ID.with(|id| {
        let mut id = id.borrow_mut();
        let current = *id;
        *id += 1;
        current
    });
    EVENTS.with(|events| {
        events.borrow_mut().push(Event {
            event_id,
            clearing_id: canister_id(),
            series_id: series_id.clone(),
            user,
            qty,
            price,
            event_type: EventType::Liquidated,
            timestamp: now,
        });
    });
}

/// Runs one liquidation step for `user` in `domain` (`docs/risk/margin-model.md`, section 10.4).
///
/// An account back at its maintenance margin is released. Otherwise the step closes part of
/// the position that reserves most among those with a liquidation mark: `liquidation_step` of
/// it, or the fewest contracts that bring equity back to the maintenance margin. It is offered
/// first to the resting orders within `liquidation_slippage` of the mark, then to the default
/// fund's account at the mark less `liquidation_discount`, and what neither takes is closed
/// against the opposite positions of the series. The liquidation fee goes to the default fund.
/// An account left with negative equity and no position goes through the default waterfall.
///
/// # Errors
/// [`TradeError`] when a figure does not fit. Each closure is one trade, applied whole or not
/// at all, so what was closed before the error stands.
pub(crate) fn liquidation_step(
    user: User,
    domain: BalanceDomain,
    now: u64,
) -> Result<StepReport, TradeError> {
    let params = params();
    let mut report = StepReport::default();
    let found = candidates(user, domain, now);
    if let Some(target) = found
        .first()
        .filter(|_| account_margin(user, domain).is_ok_and(|margin| margin.below_maintenance()))
    {
        let mark = engine_price(target.mark)
            .map_err(|error| TradeError::Common(CommonError::Internal(error.to_string())))?;
        let step = step_quantity(target.net_qty.unsigned_abs(), params.liquidation_step)?;
        let qty = smallest_restoring(user, target, &mark, &params, step);
        let mut step = Step {
            user,
            target,
            params: &params,
            now,
            trades: 0,
        };
        report.series_id = Some(target.series.series_id.clone());
        report.book = step.through_the_book(qty);
        if report.book < qty {
            report.fund = step.taken_by_the_fund(qty - report.book);
        }
        let left = qty - report.book - report.fund;
        if left > 0 {
            report.deleveraged = step.by_deleveraging(left, &mark);
        }
        let closed = add(add(report.book, report.fund)?, report.deleveraged)?;
        if closed > 0 {
            let mark_usd = scale_price(
                mark.value(),
                u32::from(USD_DECIMALS),
                u32::from(mark.decimals()),
                RoundingMode::Floor,
            )?;
            let closed_qty = signed(closed)?;
            report.fee_usd = charge_fee(user, domain, notional(closed_qty, mark_usd)?, &params)?;
            record_liquidation(
                user,
                &target.series.series_id,
                if target.net_qty > 0 {
                    -closed_qty
                } else {
                    closed_qty
                },
                mark,
                now,
            );
        }
    }

    let margin = account_margin(user, domain)?;
    if margin.equity_usd < 0 {
        let cause = report
            .series_id
            .clone()
            .map_or(WaterfallCause::Remargining, WaterfallCause::Liquidation);
        resolve_default(user, domain, &cause, now)?;
    }
    if !account_margin(user, domain)?.below_maintenance() {
        unflag(user, domain);
    }
    Ok(report)
}

/// Whether a beat whose message has used `used` instructions may start another liquidation
/// step: only below [`BEAT_INSTRUCTION_BUDGET`], so none starts at the budget itself.
fn may_start_step(used: u64) -> bool {
    used < BEAT_INSTRUCTION_BUDGET
}

/// Runs one liquidation step for at most [`LIQUIDATIONS_PER_BEAT`] accounts in liquidation,
/// the furthest below their maintenance margin first, and returns how many it ran. It starts
/// no new step once the message has used [`BEAT_INSTRUCTION_BUDGET`] instructions.
pub(crate) fn run_liquidations(now: u64) -> u32 {
    let flagged = RISK_STATE.with(|state| state.borrow().liquidation().flagged.clone());
    let mut below: Vec<(i128, User, BalanceDomain)> = flagged
        .into_iter()
        .filter_map(|(user, domain)| {
            let margin = account_margin(user, domain).ok()?;
            let missing =
                sub_signed(signed(margin.maintenance_usd).ok()?, margin.equity_usd).ok()?;
            Some((missing, user, domain))
        })
        .collect();
    below.sort_by_key(|entry| Reverse(*entry));
    let mut steps = 0;
    for (_, user, domain) in below.into_iter().take(LIQUIDATIONS_PER_BEAT) {
        if !may_start_step(instructions_used()) {
            break;
        }
        // A step that stops on a figure that does not fit leaves the account flagged for the
        // next beat.
        let _ = liquidation_step(user, domain, now);
        steps += 1;
    }
    steps
}

/// Takes [`OperationKey::Heartbeat`] for one beat, held until the returned guard is dropped.
/// `None` when the beat before still holds it: the beat that came due is skipped, and recorded
/// in [`LiquidationState::skipped_beats`](crate::risk::liquidation::LiquidationState).
fn begin_beat() -> Option<OperationGuard> {
    let Ok(running) = OperationGuard::acquire(OperationKey::Heartbeat) else {
        RISK_STATE.with(|state| {
            let mut state = state.borrow_mut();
            let liquidation = state.liquidation_mut();
            liquidation.skipped_beats = liquidation.skipped_beats.saturating_add(1);
        });
        return None;
    };
    Some(running)
}

/// One beat: re-margin a batch, then, when an account is in liquidation, ask the Exchange Rate
/// Canister for every index once more and run the liquidation steps on the marks that gives.
///
/// Two beats never run at once: a beat holds [`OperationKey::Heartbeat`] across its await, and
/// one that comes due while it is held is skipped and recorded ([`begin_beat`]). The key is
/// released when the beat ends, also when it traps after the await.
async fn beat() {
    let Some(_running) = begin_beat() else {
        return;
    };
    let time_ns = now_ns();
    let remargined = remargin_batch(time_ns);
    let mut instructions = instructions_used();
    let liquidating = RISK_STATE.with(|state| !state.borrow().liquidation().flagged.is_empty());
    let steps = if liquidating {
        run_round().await;
        let steps = run_liquidations(now_ns());
        instructions = instructions.saturating_add(instructions_used());
        steps
    } else {
        0
    };
    RISK_STATE.with(|state| {
        state.borrow_mut().liquidation_mut().last_beat = Some(BeatReport {
            time_ns,
            remargined,
            steps,
            instructions,
        });
    });
}

/// Schedules the next beat after the current interval. Called from `init` and `post_upgrade`,
/// since timers do not survive an upgrade, and by every beat for the next one. The next beat is
/// armed before the current one runs, so a beat that traps does not stop the heartbeat.
pub(crate) fn start_heartbeat() {
    let interval_ns = params().heartbeat_interval_ns;
    let due_ns = now_ns().saturating_add(interval_ns);
    let timer = set_timer(Duration::from_nanos(interval_ns), async {
        start_heartbeat();
        beat().await;
    });
    HEARTBEAT_TIMER.with(|armed| *armed.borrow_mut() = Some((timer, due_ns)));
}

/// Follows a change of the heartbeat interval from `before_ns`: when the interval in force is
/// shorter and the beat already armed would come later than one new interval from now, that
/// beat is cancelled and the next one armed at the new interval, so a shorter heartbeat
/// applies at once. A longer interval applies from the beat after the one already armed.
pub(crate) fn follow_heartbeat_interval(before_ns: u64) {
    let interval_ns = params().heartbeat_interval_ns;
    if interval_ns >= before_ns {
        return;
    }
    let sooner = now_ns().saturating_add(interval_ns);
    let armed = HEARTBEAT_TIMER.with(|armed| *armed.borrow());
    if let Some((timer, due_ns)) = armed {
        if due_ns <= sooner {
            return;
        }
        clear_timer(timer);
    }
    start_heartbeat();
}

/// The open interest cap (`docs/risk/margin-model.md`, section 10.5): refuses a trade that
/// would raise the Cover 2 requirement of the series' balance domain above what stands behind
/// it, the default fund plus the protocol tranche.
///
/// `parties` are the accounts of the trade with their position on the series before and after
/// it, on a `Linear`, `Call` or `Put` series. For each party whose position changes, its
/// uncovered stressed loss is computed with the position as it is and as the trade would leave
/// it, against the equity it has now. When it rises for any of them, the requirement is
/// recomputed from the largest uncovered losses of the last pass with the new figure of every
/// party, so a party whose figure falls no longer counts with its old one. A party whose
/// stressed loss has no answer is not shown to raise anything, and is left to the target,
/// which then has no answer either.
///
/// # Errors
/// [`OpenInterestCapReached`] with the requirement the trade would leave and the resources.
pub(crate) fn check_open_interest_cap(
    series: &Series,
    parties: &[(User, i128, i128)],
    now: u64,
) -> Result<(), OpenInterestCapReached> {
    let domain = series.balance_domain;
    let capped = matches!(
        series.payoff_type,
        PayoffType::Linear | PayoffType::Call | PayoffType::Put
    ) && FUNDED_DOMAINS.contains(&domain);
    if !capped {
        return Ok(());
    }
    let changes: Vec<(Uncovered, bool)> = parties
        .iter()
        .filter(|(_, before, after)| after != before)
        .filter_map(|(user, _, after)| {
            let equity = account_margin(*user, domain).ok()?.equity_usd;
            with_stresser(now, |stresser, positions, all| {
                let mut uncovered = |replaced| {
                    let holdings = stressed_holdings(positions, all, *user, domain, replaced);
                    uncovered_loss(stresser, all, domain, &holdings, equity)
                };
                let before = uncovered(None)?;
                let after = uncovered(Some((&series.series_id, *after)))?;
                Some((
                    Uncovered {
                        account: *user,
                        usd: after,
                    },
                    after > before,
                ))
            })
        })
        .collect();
    if !changes.iter().any(|(_, rises)| *rises) {
        return Ok(());
    }
    let changed: Vec<Uncovered> = changes.into_iter().map(|(change, _)| change).collect();
    let largest = RISK_STATE.with(|state| {
        state
            .borrow()
            .liquidation()
            .largest_uncovered
            .get(&domain)
            .cloned()
            .unwrap_or_default()
    });
    let reached = |requirement_usd, resources_usd| OpenInterestCapReached {
        requirement_usd,
        resources_usd,
    };
    let requirement_usd =
        requirement_after(&largest, &changed).map_err(|_| reached(u128::MAX, 0))?;
    let resources_usd = fund_reading(domain)
        .and_then(|fund| add(fund.balance_usd, fund.tranche_usd))
        .map_err(|_| reached(requirement_usd, 0))?;
    if requirement_usd > resources_usd {
        return Err(reached(requirement_usd, resources_usd));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use candid::Principal;
    use shared::types::{BalanceDomain, PayoffType, Price, Series};

    use super::{
        account_margin, begin_beat, check_open_interest_cap, ensure_not_in_liquidation,
        liquidation_step, may_start_step, remargin_batch, run_liquidations, StepReport,
    };
    use crate::{
        api::trade::errors::TradeError,
        memory::{ACCOUNT_STATES, EVENTS, LIMIT_ORDERS, POSITIONS, RISK_STATE, SERIES},
        risk::{
            default_fund::WaterfallCause,
            liquidation::{BEAT_INSTRUCTION_BUDGET, REMARGIN_BATCH},
            marks::tests::{admin, percent, series, state, NOW},
            stress::NewStressScenario,
            waterfall::{
                default_fund_account,
                tests::{cash, reset, set_account},
            },
        },
        trade::{service::execute_trade_impl, types::ExecuteTradeParams},
        types::{
            event::EventType,
            trade::{LimitOrder, OpenInterestCapReached, Side, TradeId},
            user::User,
        },
    };

    const DOMAIN: BalanceDomain = BalanceDomain::Settlement;
    /// One USD, in base units.
    const USD: i128 = 10_000;
    /// What one contract reserves at 100,000 USD, for a long and, under a cap of 200,000, for
    /// a short.
    const PER_CONTRACT: i128 = 100_000 * USD;
    /// An hour, in nanoseconds: four times what the fixture's index waits before it is stale.
    const HOUR: u64 = 3_600 * 1_000_000_000;

    fn user(id: u8) -> User {
        User(Principal::from_slice(&[id]))
    }

    /// A forward on BTC that expires an instant after the fixture's clock, so that its mark is
    /// the index, 100,000 USD, with a settlement cap of 200,000 USD.
    fn forward() -> Series {
        Series {
            settlement_cap: Some(Price::new(200_000, 0)),
            ..series("forward", PayoffType::Linear, None, NOW + 1)
        }
    }

    /// The marks fixture, the forward known to the clearing, and `alice` long 10 contracts
    /// bought from `bob` at 100,000 USD: each reserves 1,000,000 USD and holds as much in cash.
    fn scene() -> (Series, User, User) {
        reset();
        RISK_STATE.with(|s| *s.borrow_mut() = state());
        let forward = forward();
        SERIES.with(|all| {
            all.borrow_mut()
                .insert(forward.series_id.clone(), forward.clone());
        });
        let (alice, bob) = (user(1), user(2));
        set_account(alice, 10 * PER_CONTRACT, 0);
        set_account(bob, 10 * PER_CONTRACT, 0);
        trade(&forward, "open", alice, bob, 10);
        (forward, alice, bob)
    }

    fn trade(series: &Series, id: &str, buyer: User, seller: User, qty: i128) {
        execute_trade_impl(
            series,
            ExecuteTradeParams {
                trade_id: TradeId::from(id.to_owned()),
                series_id: series.series_id.clone(),
                outcome_id: None,
                buyer,
                seller,
                qty,
                price: Price::new(100_000, 0),
                buyer_unblock_amount: None,
                seller_unblock_amount: None,
            },
        )
        .unwrap();
    }

    fn set_cash(user: User, usd: i128) {
        ACCOUNT_STATES.with(|accounts| {
            accounts
                .borrow_mut()
                .get_mut(&user)
                .unwrap()
                .set_cash_balance_usd(DOMAIN, usd);
        });
    }

    fn position(user: User, series: &Series) -> (i128, u128) {
        POSITIONS.with(|positions| {
            positions
                .borrow()
                .get(&(user, series.series_id.clone(), None))
                .map_or((0, 0), |p| (p.net_qty, p.reserved_margin_usd))
        })
    }

    fn flagged(user: User) -> bool {
        RISK_STATE.with(|s| s.borrow().in_liquidation(user, DOMAIN))
    }

    fn rest(id: &str, creator: User, series: &Series, side: Side, qty: i128, price: u128) {
        let blocked_margin_usd = (qty * i128::try_from(price).unwrap() * USD).unsigned_abs();
        LIMIT_ORDERS.with(|orders| {
            orders.borrow_mut().insert(
                id.to_owned().into(),
                LimitOrder {
                    order_id: id.to_owned().into(),
                    creator,
                    series_id: series.series_id.clone(),
                    outcome_id: None,
                    side,
                    qty,
                    price: Price::new(price, 0),
                    blocked_margin_usd,
                    balance_domain: DOMAIN,
                    vetted_by_rules: Some(true),
                },
            );
        });
        ACCOUNT_STATES.with(|accounts| {
            let mut accounts = accounts.borrow_mut();
            let account = accounts.get_mut(&creator).unwrap();
            let reserved = account.get_reserved_margin_usd(DOMAIN);
            account.set_reserved_margin_usd(DOMAIN, reserved + blocked_margin_usd);
        });
    }

    #[test]
    fn margin_is_what_the_account_reserves_and_maintenance_four_fifths_of_it() {
        let (_, alice, _) = scene();
        let margin = account_margin(alice, DOMAIN).unwrap();
        assert_eq!(margin.equity_usd, 10 * PER_CONTRACT);
        assert_eq!(margin.initial_usd, (10 * PER_CONTRACT).unsigned_abs());
        assert_eq!(margin.maintenance_usd, (8 * PER_CONTRACT).unsigned_abs());
        assert!(!margin.below_maintenance());

        // Exactly at maintenance the account is not liquidated; a base unit below, it is.
        set_cash(alice, 8 * PER_CONTRACT);
        assert!(!account_margin(alice, DOMAIN).unwrap().below_maintenance());
        set_cash(alice, 8 * PER_CONTRACT - 1);
        assert!(account_margin(alice, DOMAIN).unwrap().below_maintenance());
        // An account that reserves nothing is never liquidated, whatever its equity.
        set_account(user(9), -5, 0);
        assert!(!account_margin(user(9), DOMAIN).unwrap().below_maintenance());
    }

    #[test]
    fn a_beat_flags_an_account_below_maintenance_and_cancels_its_orders() {
        let (forward, alice, bob) = scene();
        rest("alice-bid", alice, &forward, Side::Buy, 1, 90_000);
        rest("bob-bid", bob, &forward, Side::Buy, 1, 90_000);
        set_cash(alice, 7 * PER_CONTRACT);
        set_cash(bob, 12 * PER_CONTRACT);

        assert_eq!(remargin_batch(NOW), 2);

        assert!(flagged(alice));
        assert!(!flagged(bob));
        let left: Vec<User> =
            LIMIT_ORDERS.with(|orders| orders.borrow().values().map(|o| o.creator).collect());
        assert_eq!(left, [bob]);
        assert_eq!(
            account_margin(alice, DOMAIN).unwrap().initial_usd,
            (10 * PER_CONTRACT).unsigned_abs()
        );
        assert!(matches!(
            ensure_not_in_liquidation(alice, DOMAIN),
            Err(TradeError::AccountInLiquidation { domain: DOMAIN })
        ));
        assert!(ensure_not_in_liquidation(alice, BalanceDomain::Playground).is_ok());
        assert!(ensure_not_in_liquidation(bob, DOMAIN).is_ok());

        // Back above maintenance, the next beat releases it.
        set_cash(alice, 9 * PER_CONTRACT);
        remargin_batch(NOW);
        assert!(!flagged(alice));
    }

    #[test]
    fn a_step_goes_to_the_book_within_the_slippage_then_taken_by_the_fund() {
        let (forward, alice, _) = scene();
        let (carol, fund) = (user(3), default_fund_account());
        set_account(carol, 10 * PER_CONTRACT, 0);
        set_account(fund, 2 * PER_CONTRACT, 0);
        // One bid within 1% of the mark, one outside it.
        rest("near", carol, &forward, Side::Buy, 1, 99_500);
        rest("far", carol, &forward, Side::Buy, 5, 98_000);
        set_cash(alice, 7 * PER_CONTRACT);
        remargin_batch(NOW);

        let report = liquidation_step(alice, DOMAIN, NOW).unwrap();

        // 20% of 10 contracts, which is also the fewest that restore maintenance at the mark:
        // 7,000,000 >= 0.8 x (10 - q) x 1,000,000 from q = 2. One goes to the bid at 99,500, the
        // other to the fund at the mark less 2%, 98,000. The fee is 0.5% of 2 x 100,000 USD.
        assert_eq!(
            report,
            StepReport {
                series_id: Some(forward.series_id.clone()),
                book: 1,
                fund: 1,
                deleveraged: 0,
                fee_usd: 1_000 * USD.unsigned_abs(),
            }
        );
        // Every trade marks the whole position to its price: 10 x 500 USD at 99,500, then
        // 9 x 1,500 USD at 98,000, and the 8 contracts left reserve 98,000 USD each.
        assert_eq!(
            position(alice, &forward),
            (8, (8 * 98_000 * USD).unsigned_abs())
        );
        assert_eq!(
            cash(alice),
            7 * PER_CONTRACT - (5_000 + 13_500 + 1_000) * USD
        );
        assert_eq!(position(carol, &forward).0, 1);
        assert_eq!(position(fund, &forward), (1, (98_000 * USD).unsigned_abs()));
        assert_eq!(cash(fund), 2 * PER_CONTRACT + 1_000 * USD);
        // 6,805,000 of equity against a maintenance of 0.8 x 7,840,000: released.
        assert!(!flagged(alice));
    }

    #[test]
    fn a_step_leaves_the_far_order_resting_and_shows_in_the_history() {
        let (forward, alice, _) = scene();
        let carol = user(3);
        set_account(carol, 10 * PER_CONTRACT, 0);
        set_account(default_fund_account(), 2 * PER_CONTRACT, 0);
        rest("near", carol, &forward, Side::Buy, 3, 99_500);
        rest("far", carol, &forward, Side::Buy, 5, 98_000);
        set_cash(alice, 7 * PER_CONTRACT);
        remargin_batch(NOW);

        let report = liquidation_step(alice, DOMAIN, NOW).unwrap();

        // The near bid takes the whole step and keeps what it did not fill.
        assert_eq!((report.book, report.fund), (2, 0));
        let resting: Vec<(i128, u128)> = LIMIT_ORDERS.with(|orders| {
            orders
                .borrow()
                .values()
                .map(|o| (o.qty, o.blocked_margin_usd))
                .collect()
        });
        assert_eq!(
            resting,
            [
                (5, (5 * 98_000 * USD).unsigned_abs()),
                (1, (99_500 * USD).unsigned_abs())
            ]
        );
        let liquidated: Vec<(User, i128, Price)> = EVENTS.with(|events| {
            events
                .borrow()
                .iter()
                .filter(|e| matches!(e.event_type, EventType::Liquidated))
                .map(|e| (e.user, e.qty, e.price.clone()))
                .collect()
        });
        assert_eq!(liquidated, [(alice, -2, Price::new(10_000_000_000_000, 8))]);
    }

    #[test]
    fn what_neither_the_book_nor_the_fund_takes_is_closed_against_the_other_side() {
        let (forward, alice, bob) = scene();
        // No bid, and a fund that cannot carry a contract.
        set_account(default_fund_account(), 0, 0);
        set_cash(alice, 7 * PER_CONTRACT);
        remargin_batch(NOW);

        let report = liquidation_step(alice, DOMAIN, NOW).unwrap();

        assert_eq!((report.book, report.fund, report.deleveraged), (0, 0, 2));
        // At the mark less 0.1%, 99,900: the short buys back 2 contracts 100 USD below the
        // mark, and its 10 contracts are marked there, 1,000 USD in its favour.
        assert_eq!(position(alice, &forward).0, 8);
        assert_eq!(
            position(bob, &forward),
            (-8, (8 * 100_100 * USD).unsigned_abs())
        );
        assert_eq!(cash(bob), 10 * PER_CONTRACT + 1_000 * USD);
        assert_eq!(cash(alice), 7 * PER_CONTRACT - (1_000 + 1_000) * USD);
        assert_eq!(report.fee_usd, 1_000 * USD.unsigned_abs());
    }

    #[test]
    fn an_account_closed_out_with_negative_equity_goes_through_the_waterfall() {
        let (forward, alice, bob) = scene();
        trade(&forward, "reduce", bob, alice, 9);
        set_account(default_fund_account(), 3 * PER_CONTRACT, 0);
        // One contract left, and a debt as large as what it reserves.
        set_cash(alice, -PER_CONTRACT);
        remargin_batch(NOW);
        assert!(flagged(alice));

        let report = liquidation_step(alice, DOMAIN, NOW).unwrap();

        // The fund takes the contract at 98,000, a loss of 2,000 USD for the account, which
        // has no equity left to pay a fee from. Its debt of 102,000 USD is then the fund's.
        assert_eq!((report.fund, report.fee_usd), (1, 0));
        assert_eq!(position(alice, &forward), (0, 0));
        assert_eq!(cash(alice), 0);
        assert!(!flagged(alice));
        let records = RISK_STATE.with(|s| s.borrow().default_fund().records.clone());
        assert_eq!(records.len(), 1);
        assert_eq!(
            records[0].cause,
            WaterfallCause::Liquidation(forward.series_id.clone())
        );
        assert_eq!(records[0].shortfall_usd, (102_000 * USD).unsigned_abs());
        assert_eq!(records[0].fund_usd, (102_000 * USD).unsigned_abs());
    }

    #[test]
    fn a_position_without_a_mark_is_not_closed_and_the_account_stays_flagged() {
        let (forward, alice, _) = scene();
        // The index of the underlying is gone: the forward has no mark.
        RISK_STATE.with(|s| s.borrow_mut().prices = None);
        set_account(default_fund_account(), 2 * PER_CONTRACT, 0);
        set_cash(alice, 7 * PER_CONTRACT);
        remargin_batch(NOW);

        assert_eq!(
            liquidation_step(alice, DOMAIN, NOW).unwrap(),
            StepReport::default()
        );

        assert_eq!(position(alice, &forward).0, 10);
        assert!(flagged(alice));
        assert_eq!(run_liquidations(NOW), 1);
        assert_eq!(cash(alice), 7 * PER_CONTRACT);
    }

    #[test]
    fn a_resting_order_the_deleveraging_only_gate_refuses_is_passed_over() {
        let (forward, alice, _) = scene();
        // The forward now expires in two hours, and the step runs an hour from now: the index
        // has not moved since, so the underlying is in deleveraging-only mode.
        let later = NOW + HOUR;
        SERIES.with(|all| {
            all.borrow_mut().insert(
                forward.series_id.clone(),
                Series {
                    expiry_ns: NOW + 2 * HOUR,
                    ..forward.clone()
                },
            );
        });
        let carol = user(3);
        set_account(carol, 10 * PER_CONTRACT, 0);
        set_account(default_fund_account(), 2 * PER_CONTRACT, 0);
        rest("near", carol, &forward, Side::Buy, 1, 99_500);
        set_cash(alice, 7 * PER_CONTRACT);
        remargin_batch(later);

        let report = liquidation_step(alice, DOMAIN, later).unwrap();

        // Carol's bid would grow her position on a stale underlying, as no fill of it may: it
        // stays on the book, and the fund takes the whole step.
        assert_eq!((report.book, report.fund), (0, 2));
        assert_eq!(position(carol, &forward).0, 0);
        let resting: Vec<i128> =
            LIMIT_ORDERS.with(|orders| orders.borrow().values().map(|o| o.qty).collect());
        assert_eq!(resting, [1]);
    }

    /// A forward capped at 110,000 USD, where a short reserves 10,000 USD a contract and the
    /// scenario of 40% up loses 40,000. `dave` is long 10 contracts bought from `erin`, who holds
    /// 70,000 USD against the 80,000 of her maintenance margin and is flagged. `carol`, with
    /// 20,000 USD, offers 1 contract at 100,500, within 1% of the mark; the fund holds
    /// `fund_usd`.
    fn tight_scene(fund_usd: i128) -> (Series, User, User) {
        scene();
        let tight = Series {
            settlement_cap: Some(Price::new(110_000, 0)),
            ..series("tight", PayoffType::Linear, None, NOW + 1)
        };
        SERIES.with(|all| {
            all.borrow_mut()
                .insert(tight.series_id.clone(), tight.clone());
        });
        let (carol, dave, erin) = (user(3), user(5), user(6));
        set_account(dave, 10 * PER_CONTRACT, 0);
        set_account(erin, 100_000 * USD, 0);
        // Trade ids are remembered across scenes, so each scene opens under its own.
        trade(&tight, &format!("tight-{fund_usd}"), dave, erin, 10);
        with_scenario();
        set_cash(erin, 70_000 * USD);
        remargin_batch(NOW);
        assert!(flagged(erin));
        set_account(carol, 20_000 * USD, 0);
        rest("ask", carol, &tight, Side::Sell, 1, 100_500);
        set_account(default_fund_account(), fund_usd, 0);
        (tight, erin, carol)
    }

    #[test]
    fn a_resting_order_the_open_interest_cap_refuses_is_passed_over() {
        // The pass found erin 330,000 USD uncovered. Selling 1 contract leaves carol 20,000 USD
        // uncovered, and erin 290,000 once she buys it back: 310,000 with nothing behind it.
        let (tight, erin, carol) = tight_scene(0);

        let report = liquidation_step(erin, DOMAIN, NOW).unwrap();

        // The ask stays on the book; the fund cannot carry a short, so the 2 contracts of the
        // step are closed against dave.
        assert_eq!((report.book, report.fund, report.deleveraged), (0, 0, 2));
        assert_eq!(position(carol, &tight).0, 0);
        let resting: Vec<i128> =
            LIMIT_ORDERS.with(|orders| orders.borrow().values().map(|o| o.qty).collect());
        assert_eq!(resting, [1]);

        // With the fund standing behind the 310,000 USD, the same ask takes its contract.
        let (tight, erin, carol) = tight_scene(310_000 * USD);
        let report = liquidation_step(erin, DOMAIN, NOW).unwrap();
        assert_eq!((report.book, report.fund), (1, 1));
        assert_eq!(position(carol, &tight).0, -1);
    }

    #[test]
    fn a_beat_that_comes_due_while_one_runs_is_skipped_and_recorded() {
        reset();
        let skipped = || RISK_STATE.with(|s| s.borrow().liquidation().skipped_beats);
        let running = begin_beat().expect("no beat is running");

        assert!(begin_beat().is_none());
        assert!(begin_beat().is_none());
        assert_eq!(skipped(), 2);

        // Once the beat ends, the next one runs.
        drop(running);
        assert!(begin_beat().is_some());
        assert_eq!(skipped(), 2);
    }

    #[test]
    fn no_step_starts_at_the_instruction_budget() {
        assert!(may_start_step(0));
        assert!(may_start_step(BEAT_INSTRUCTION_BUDGET - 1));
        assert!(!may_start_step(BEAT_INSTRUCTION_BUDGET));
        assert!(!may_start_step(BEAT_INSTRUCTION_BUDGET + 1));
    }

    fn with_scenario() {
        RISK_STATE.with(|s| {
            s.borrow_mut()
                .add_stress_scenario(
                    "BTC",
                    NewStressScenario {
                        label: "BTC, 12 March 2020".to_owned(),
                        date: 18_333,
                        price_move: percent(40),
                        volatility_shock: percent(0),
                    },
                    admin(),
                    NOW,
                )
                .unwrap();
        });
    }

    fn target() -> Option<u128> {
        RISK_STATE.with(|s| s.borrow().default_fund_target(DOMAIN))
    }

    #[test]
    fn a_complete_pass_publishes_the_sum_of_the_two_largest_uncovered_losses() {
        let (forward, alice, bob) = scene();
        // No scenario yet: the stressed loss of both has no answer, and so has the target.
        remargin_batch(NOW);
        assert_eq!(target(), None);
        assert_eq!(
            RISK_STATE.with(|s| s.borrow().default_fund_target(BalanceDomain::Playground)),
            Some(0)
        );

        // 40% either way on 10 contracts at 100,000 USD loses 400,000 USD. Against equity of
        // 300,000 and 350,000 USD, 100,000 and 50,000 are uncovered; the two other accounts
        // cover their own.
        let (carol, dave) = (user(3), user(5));
        set_account(carol, 10 * PER_CONTRACT, 0);
        set_account(dave, 10 * PER_CONTRACT, 0);
        trade(&forward, "more", carol, dave, 1);
        with_scenario();
        set_cash(alice, 300_000 * USD);
        set_cash(bob, 350_000 * USD);

        remargin_batch(NOW);

        assert_eq!(target(), Some((150_000 * USD).unsigned_abs()));
        let pass = RISK_STATE.with(|s| s.borrow().liquidation().sweep.clone());
        assert_eq!(pass.cursor, None);
        assert!(pass.largest.is_empty());
    }

    #[test]
    fn a_pass_over_more_accounts_than_a_batch_takes_several_beats() {
        let (_, _, _) = scene();
        with_scenario();
        for id in 0..REMARGIN_BATCH {
            let bytes = u16::try_from(id).unwrap().to_be_bytes();
            set_account(User(Principal::from_slice(&[9, bytes[0], bytes[1]])), 5, 0);
        }

        // 202 accounts: the first beat reads a batch and publishes nothing.
        assert_eq!(remargin_batch(NOW), u32::try_from(REMARGIN_BATCH).unwrap());
        assert_eq!(target(), None);
        assert!(RISK_STATE.with(|s| s.borrow().liquidation().sweep.cursor.is_some()));

        assert_eq!(remargin_batch(NOW), 2);
        assert_eq!(target(), Some(0));
        assert!(RISK_STATE.with(|s| s.borrow().liquidation().sweep.cursor.is_none()));
        // The next beat starts a new pass from the first account.
        assert_eq!(remargin_batch(NOW), u32::try_from(REMARGIN_BATCH).unwrap());
    }

    #[test]
    fn a_flat_account_with_negative_equity_is_taken_by_the_waterfall_at_re_margining() {
        let (_, _, _) = scene();
        let debtor = user(7);
        set_account(debtor, -500 * USD, 0);
        set_account(default_fund_account(), 2_000 * USD, 0);

        remargin_batch(NOW);

        assert_eq!(cash(debtor), 0);
        assert_eq!(cash(default_fund_account()), 1_500 * USD);
        let records = RISK_STATE.with(|s| s.borrow().default_fund().records.clone());
        assert_eq!(records[0].cause, WaterfallCause::Remargining);
    }

    #[test]
    fn the_cap_refuses_a_trade_that_raises_the_requirement_above_the_resources() {
        let (forward, alice, bob) = scene();
        with_scenario();
        set_cash(alice, 300_000 * USD);
        let grows = [(alice, 10, 20), (bob, -10, -20)];

        // Alice's 10 contracts could lose 400,000 USD against 300,000 of equity, and 20 could
        // lose 800,000: 500,000 uncovered. Bob's equity covers his own. Nothing stands behind
        // it.
        assert_eq!(
            check_open_interest_cap(&forward, &grows, NOW),
            Err(OpenInterestCapReached {
                requirement_usd: (500_000 * USD).unsigned_abs(),
                resources_usd: 0,
            })
        );
        // With 500,000 USD in the fund, the same trade passes; a base unit less, it does not.
        set_account(default_fund_account(), 500_000 * USD, 0);
        assert_eq!(check_open_interest_cap(&forward, &grows, NOW), Ok(()));
        set_account(default_fund_account(), 500_000 * USD - 1, 0);
        assert!(check_open_interest_cap(&forward, &grows, NOW).is_err());
    }

    #[test]
    fn the_cap_leaves_alone_what_does_not_raise_the_requirement() {
        let (forward, alice, bob) = scene();
        with_scenario();
        set_cash(alice, 300_000 * USD);
        // A trade that reduces both positions.
        assert_eq!(
            check_open_interest_cap(&forward, &[(alice, 10, 4), (bob, -10, -4)], NOW),
            Ok(())
        );
        // A series that reserves its largest loss.
        let binary = series("binary", PayoffType::Binary, None, NOW + 1);
        assert_eq!(
            check_open_interest_cap(&binary, &[(alice, 0, 10), (bob, 0, -10)], NOW),
            Ok(())
        );
        // An account whose equity covers its stressed loss after the trade.
        set_cash(alice, 800_000 * USD);
        assert_eq!(
            check_open_interest_cap(&forward, &[(alice, 10, 20), (bob, -10, -20)], NOW),
            Ok(())
        );
    }

    #[test]
    fn an_account_under_water_counts_its_debt_on_top_of_its_stressed_loss() {
        let (forward, alice, bob) = scene();
        with_scenario();
        // Alice's 10 contracts could lose 400,000 USD and she already owes 100,000.
        set_cash(alice, -100_000 * USD);

        remargin_batch(NOW);

        // Bob covers his own; alice leaves 500,000 USD uncovered, not 400,000.
        assert_eq!(target(), Some((500_000 * USD).unsigned_abs()));
        // The cap reads the same figure: one more contract leaves her 540,000 uncovered.
        assert_eq!(
            check_open_interest_cap(&forward, &[(alice, 10, 11), (bob, -10, -11)], NOW),
            Err(OpenInterestCapReached {
                requirement_usd: (540_000 * USD).unsigned_abs(),
                resources_usd: 0,
            })
        );
    }

    #[test]
    fn the_cap_counts_a_party_whose_uncovered_loss_falls_at_its_new_figure() {
        let (forward, alice, bob) = scene();
        with_scenario();
        // The pass finds alice 100,000 USD uncovered and bob 50,000: a requirement of 150,000.
        set_cash(alice, 300_000 * USD);
        set_cash(bob, 350_000 * USD);
        remargin_batch(NOW);
        assert_eq!(target(), Some((150_000 * USD).unsigned_abs()));
        let dave = user(5);
        set_account(dave, 150_000 * USD, 0);
        // Alice sells 5 contracts to dave: her stressed loss of 200,000 is covered, and dave's
        // leaves 50,000 uncovered. Bob and dave make 100,000, not alice's old 100,000 and 50,000.
        let sells = [(dave, 0, 5), (alice, 10, 5)];
        set_account(default_fund_account(), 100_000 * USD, 0);
        assert_eq!(check_open_interest_cap(&forward, &sells, NOW), Ok(()));
        set_account(default_fund_account(), 100_000 * USD - 1, 0);
        assert_eq!(
            check_open_interest_cap(&forward, &sells, NOW),
            Err(OpenInterestCapReached {
                requirement_usd: (100_000 * USD).unsigned_abs(),
                resources_usd: (100_000 * USD - 1).unsigned_abs(),
            })
        );
    }
}
