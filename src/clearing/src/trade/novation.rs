//! Position transfers between two clearings (novation): the state machine of each end, with no
//! call in it. The endpoints that carry an offer from one clearing to the other are in
//! `api/trade/transfers.rs`; the design is in
//! `docs/plans/position-novation-implementation.md`.
//!
//! A transfer moves legs of one series and outcome that net to zero, so the book they leave and
//! the book they join both still balance, and no clearing owes another anything. Every leg
//! leaves the source and enters the destination at one valuation price, exactly as a trade at
//! that price would close it on one clearing and open it on the other: the profit or loss up to
//! that price is realised where the position was, and the margin is reserved where it goes.
//!
//! The destination decides. It answers an offer once ([`accept_transfer`], [`cancel_transfer`])
//! and keeps the answer; the source holds the legs unchanged ([`prepare_transfer`]) until it has
//! read that answer, then lets them go ([`commit_transfer`]) or frees them ([`abort_transfer`]).

use std::collections::BTreeSet;

use candid::Principal;
use shared::types::{BalanceDomain, OutcomeId, Price, Series, SeriesId};

use crate::{
    memory::{
        ACCOUNT_STATES, ASSET_METRICS, COLLATERAL_ASSETS, EVENTS, INCOMING_TRANSFERS, LIMIT_ORDERS,
        NEXT_EVENT_ID, OUTGOING_TRANSFERS, POSITIONS, TRANSFER_LOCKS,
    },
    payoffs::get_required_margin,
    trade::{
        rules::{check_deleveraging_only, check_short_option},
        service::{ensure_post_trade_margin, ensure_price_within_payoff_bound},
    },
    types::{
        event::{Event, EventType},
        margin::{AccountState, Position, PositionKey},
        novation::{
            IncomingTransfer, LegChange, OutgoingTransfer, OutgoingTransferStatus,
            PositionInTransfer, PositionTransferError, PositionTransferOffer, TransferAnswer,
            TransferLeg, TransferRejection, MAX_TRANSFER_LEGS, TRANSFER_ACCEPT_WINDOW_NS,
        },
        trade::{PostTradeMarginError, TransferId},
        user::User,
    },
    utils::{series::assert_series_not_settled, system::canister_id},
};

/// What a controller asks the source clearing to move, before it becomes an offer.
pub(crate) struct TransferRequest {
    /// The transfer, unique on this clearing.
    pub transfer_id: TransferId,
    /// The clearing the legs go to.
    pub destination: Principal,
    /// The series of every leg.
    pub series_id: SeriesId,
    /// The outcome of every leg, for a categorical series.
    pub outcome_id: Option<OutcomeId>,
    /// The price the legs are valued at on both clearings.
    pub valuation_price: Price,
    /// The legs.
    pub legs: Vec<TransferLeg>,
}

/// The transfer that holds `user`'s position on this series and outcome, if one does.
pub(crate) fn position_lock(
    user: User,
    series_id: &SeriesId,
    outcome_id: Option<&OutcomeId>,
) -> Option<TransferId> {
    TRANSFER_LOCKS.with(|locks| {
        locks
            .borrow()
            .get(&(user, series_id.clone(), outcome_id.cloned()))
            .cloned()
    })
}

/// Refuses a change to a position that a transfer holds until its answer is known.
///
/// # Errors
/// [`PositionInTransfer`] naming the transfer.
pub(crate) fn ensure_position_free(
    user: User,
    series_id: &SeriesId,
    outcome_id: Option<&OutcomeId>,
) -> Result<(), PositionInTransfer> {
    match position_lock(user, series_id, outcome_id) {
        Some(transfer_id) => Err(PositionInTransfer { user, transfer_id }),
        None => Ok(()),
    }
}

/// A transfer that holds a position of `series_id`, if one does: the series cannot settle on
/// this clearing until that transfer has its answer.
pub(crate) fn series_lock(series_id: &SeriesId) -> Option<TransferId> {
    TRANSFER_LOCKS.with(|locks| {
        locks
            .borrow()
            .iter()
            .find(|((_, locked_series, _), _)| locked_series == series_id)
            .map(|(_, transfer_id)| transfer_id.clone())
    })
}

/// Whether a transfer holds any position of `user`.
pub(crate) fn has_position_in_transfer(user: User) -> bool {
    TRANSFER_LOCKS.with(|locks| locks.borrow().keys().any(|(holder, _, _)| *holder == user))
}

/// Rebuilds the held positions from the transfers still waiting for their answer.
/// [`TRANSFER_LOCKS`] is a projection of [`OUTGOING_TRANSFERS`] and is not saved.
pub(crate) fn rebuild_transfer_locks() {
    TRANSFER_LOCKS.with(|locks| {
        let mut locks = locks.borrow_mut();
        locks.clear();
        OUTGOING_TRANSFERS.with(|transfers| {
            for (transfer_id, transfer) in transfers.borrow().iter() {
                if transfer.status != OutgoingTransferStatus::Prepared {
                    continue;
                }
                for leg in &transfer.offer.legs {
                    locks.insert(leg_key(&transfer.offer, leg.user), transfer_id.clone());
                }
            }
        });
    });
}

/// The transfers still waiting for their answer, in id order.
pub(crate) fn pending_transfers() -> Vec<TransferId> {
    OUTGOING_TRANSFERS.with(|transfers| {
        transfers
            .borrow()
            .iter()
            .filter(|(_, transfer)| transfer.status == OutgoingTransferStatus::Prepared)
            .map(|(transfer_id, _)| transfer_id.clone())
            .collect()
    })
}

fn leg_key(offer: &PositionTransferOffer, user: User) -> PositionKey {
    (user, offer.series_id.clone(), offer.outcome_id.clone())
}

/// Checks the shape of a transfer's legs: some, not too many, each moving something, one per
/// account, and netting to zero.
///
/// # Errors
/// The [`TransferRejection`] of the first rule a leg breaks.
pub(crate) fn validate_legs(legs: &[TransferLeg]) -> Result<(), TransferRejection> {
    if legs.is_empty() {
        return Err(TransferRejection::NoLegs);
    }
    if legs.len() > MAX_TRANSFER_LEGS {
        return Err(TransferRejection::TooManyLegs {
            max: u32::try_from(MAX_TRANSFER_LEGS).unwrap_or(u32::MAX),
        });
    }
    let mut accounts = BTreeSet::new();
    let mut net_qty: i128 = 0;
    for leg in legs {
        if leg.qty == 0 {
            return Err(TransferRejection::ZeroQuantity { user: leg.user });
        }
        if !accounts.insert(leg.user) {
            return Err(TransferRejection::DuplicateAccount { user: leg.user });
        }
        net_qty = net_qty
            .checked_add(leg.qty)
            .ok_or_else(|| TransferRejection::Calculation("net quantity".to_owned()))?;
    }
    if net_qty != 0 {
        return Err(TransferRejection::NotFlat { net_qty });
    }
    Ok(())
}

/// Checks what both ends check before they look at the legs' positions: the shape of the legs,
/// the valuation price, and that the series has no settlement on this clearing. The series
/// handed to either end was read before the calls that precede it, so a settlement that began
/// during them is seen here, in the message that prepares or accepts.
fn ensure_offer_admissible(
    offer: &PositionTransferOffer,
    series: &Series,
) -> Result<(), TransferRejection> {
    validate_legs(&offer.legs)?;
    assert_series_not_settled(&offer.series_id)
        .map_err(|_| TransferRejection::SeriesAlreadySettled)?;
    ensure_price_within_payoff_bound(series, &offer.valuation_price)
        .map_err(|_| TransferRejection::ValuationPriceOutOfBounds)
}

/// Whether `user` has an order resting on the series and outcome of `offer`.
fn has_resting_order(offer: &PositionTransferOffer, user: User) -> bool {
    LIMIT_ORDERS.with(|orders| {
        orders.borrow().values().any(|order| {
            order.creator == user
                && order.series_id == offer.series_id
                && order.outcome_id == offer.outcome_id
        })
    })
}

/// What moving a position from `held` to `qty_after` at the valuation price does to its account,
/// by the rule of a trade at that price ([`apply_trade`](crate::trade::service)): the position
/// held before is valued at the price and the difference from what it reserved leaves the cash
/// balance, and the position held after reserves its margin at the price.
fn leg_change(
    series: &Series,
    offer: &PositionTransferOffer,
    user: User,
    held: Option<&Position>,
    qty_after: i128,
) -> Result<LegChange, TransferRejection> {
    let margin_at_price = |qty| {
        get_required_margin(series, &offer.valuation_price, qty, &offer.outcome_id)
            .map_err(|e| TransferRejection::Calculation(format!("{e:?}")))
    };
    let (qty_before, margin_before) = held.map_or((0, 0), |p| (p.net_qty, p.reserved_margin_usd));
    let overflow = || TransferRejection::Calculation("margin".to_owned());
    let cash_delta = i128::try_from(margin_before)
        .ok()
        .zip(i128::try_from(margin_at_price(qty_before)?).ok())
        .and_then(|(reserved, valued)| reserved.checked_sub(valued))
        .ok_or_else(overflow)?;
    Ok(LegChange {
        user,
        qty_before,
        qty_after,
        margin_before,
        margin_after: margin_at_price(qty_after)?,
        cash_delta,
    })
}

/// Applies computed leg changes to the positions and accounts, and records one event per leg,
/// carrying the signed change of its position.
fn apply_leg_changes(
    offer: &PositionTransferOffer,
    domain: BalanceDomain,
    changes: &[LegChange],
    event_type: &EventType,
    now: u64,
) {
    POSITIONS.with(|positions| {
        let mut positions = positions.borrow_mut();
        for change in changes {
            let key = leg_key(offer, change.user);
            if change.qty_after == 0 {
                positions.remove(&key);
                continue;
            }
            let position = positions.entry(key).or_insert_with(|| Position {
                user: change.user,
                series_id: offer.series_id.clone(),
                outcome_id: offer.outcome_id.clone(),
                net_qty: 0,
                reserved_margin_usd: 0,
            });
            position.net_qty = change.qty_after;
            position.reserved_margin_usd = change.margin_after;
        }
    });

    ACCOUNT_STATES.with(|accounts| {
        let mut accounts = accounts.borrow_mut();
        for change in changes {
            let account = accounts
                .entry(change.user)
                .or_insert_with(|| AccountState::new(change.user));
            let cash = account.get_cash_balance_usd(domain);
            account.set_cash_balance_usd(domain, cash.saturating_sub(change.cash_delta));
            let reserved = account.get_reserved_margin_usd(domain);
            account.set_reserved_margin_usd(
                domain,
                reserved
                    .saturating_sub(change.margin_before)
                    .saturating_add(change.margin_after),
            );
        }
    });

    let event_id = NEXT_EVENT_ID.with(|id| {
        let mut id = id.borrow_mut();
        let current = *id;
        *id += 1;
        current
    });
    EVENTS.with(|events| {
        let mut events = events.borrow_mut();
        for change in changes {
            events.push(Event {
                event_id,
                clearing_id: canister_id(),
                series_id: offer.series_id.clone(),
                user: change.user,
                qty: change.qty_after.saturating_sub(change.qty_before),
                price: offer.valuation_price.clone(),
                event_type: event_type.clone(),
                timestamp: now,
            });
        }
    });
}

/// Whether `request` is the transfer already kept under its id.
///
/// # Errors
/// [`PositionTransferError::TransferIdReused`] when the id is kept for a different transfer.
pub(crate) fn known_transfer(request: &TransferRequest) -> Result<bool, PositionTransferError> {
    OUTGOING_TRANSFERS.with(|transfers| {
        let transfers = transfers.borrow();
        let Some(kept) = transfers.get(&request.transfer_id) else {
            return Ok(false);
        };
        let same = kept.destination == request.destination
            && kept.offer.series_id == request.series_id
            && kept.offer.outcome_id == request.outcome_id
            && kept.offer.valuation_price == request.valuation_price
            && kept.offer.legs == request.legs;
        if same {
            Ok(true)
        } else {
            Err(PositionTransferError::TransferIdReused(
                request.transfer_id.clone(),
            ))
        }
    })
}

/// Prepares a transfer on the clearing its legs leave: checks it, computes what committing will
/// do, and holds every leg's position until the destination answers. Nothing else changes: the
/// positions stay in the book with their margin.
///
/// `series` is the series of the request, inside its trading window; `now` is the time of the
/// call; `margin_engine_active` is [`margin_engine_active`](crate::risk::margin_engine_active).
/// The caller has checked that the id is new ([`known_transfer`]).
///
/// # Errors
/// [`PositionTransferError::Refused`] with the rule the transfer breaks: the legs' shape
/// ([`validate_legs`]), a valuation price out of the payoff's bound, a leg its position does not
/// cover, a position another transfer holds, an order of a leg's account resting on the series
/// and outcome, a settlement of the series, or a short option leg while the margin engine is
/// not running (the destination would refuse it, so it is refused before anything is held).
pub(crate) fn prepare_transfer(
    request: TransferRequest,
    series: &Series,
    now: u64,
    margin_engine_active: bool,
) -> Result<(), PositionTransferError> {
    let TransferRequest {
        transfer_id,
        destination,
        series_id,
        outcome_id,
        valuation_price,
        legs,
    } = request;
    let offer = PositionTransferOffer {
        transfer_id: transfer_id.clone(),
        series_id,
        outcome_id,
        valuation_price,
        legs,
        expires_at_ns: now.saturating_add(TRANSFER_ACCEPT_WINDOW_NS),
    };
    let changes = outgoing_changes(&offer, series, margin_engine_active)
        .map_err(PositionTransferError::Refused)?;

    TRANSFER_LOCKS.with(|locks| {
        let mut locks = locks.borrow_mut();
        for leg in &offer.legs {
            locks.insert(leg_key(&offer, leg.user), transfer_id.clone());
        }
    });
    OUTGOING_TRANSFERS.with(|transfers| {
        transfers.borrow_mut().insert(
            transfer_id,
            OutgoingTransfer {
                destination,
                offer,
                balance_domain: series.balance_domain,
                changes,
                status: OutgoingTransferStatus::Prepared,
                prepared_at_ns: now,
                resolved_at_ns: None,
                last_error: None,
            },
        );
    });
    Ok(())
}

/// Validates an offer on the clearing its legs leave and computes what committing it does.
fn outgoing_changes(
    offer: &PositionTransferOffer,
    series: &Series,
    margin_engine_active: bool,
) -> Result<Vec<LegChange>, TransferRejection> {
    ensure_offer_admissible(offer, series)?;

    POSITIONS.with(|positions| {
        let positions = positions.borrow();
        offer
            .legs
            .iter()
            .map(|leg| {
                ensure_position_free(leg.user, &offer.series_id, offer.outcome_id.as_ref())
                    .map_err(TransferRejection::PositionInTransfer)?;
                // An order resting on a held position could not fill, and one that was placed
                // to shrink the position would open a new one once the leg has left.
                if has_resting_order(offer, leg.user) {
                    return Err(TransferRejection::RestingOrdersExist { user: leg.user });
                }
                let held = positions.get(&leg_key(offer, leg.user));
                let held_qty = held.map_or(0, |p| p.net_qty);
                let covered = (leg.qty > 0) == (held_qty > 0)
                    && leg.qty.unsigned_abs() <= held_qty.unsigned_abs();
                if !covered {
                    return Err(TransferRejection::LegExceedsPosition {
                        user: leg.user,
                        held: held_qty,
                    });
                }
                // The leg arrives on the other clearing as a position opened or grown there.
                check_short_option(series, &[(0, leg.qty)], margin_engine_active)
                    .map_err(|_| TransferRejection::ShortOptionRequiresMarginEngine)?;
                leg_change(series, offer, leg.user, held, held_qty - leg.qty)
            })
            .collect()
    })
}

/// Lets the legs of a prepared transfer go, once the destination has accepted them: each
/// position shrinks by its leg, its profit or loss up to the valuation price is realised into
/// cash and its margin is released. A transfer that is not waiting for its answer is left as it
/// is, so committing twice changes nothing the second time.
pub(crate) fn commit_transfer(transfer_id: &TransferId, now: u64) {
    let Some(transfer) = resolve(transfer_id, OutgoingTransferStatus::Committed, now) else {
        return;
    };
    apply_leg_changes(
        &transfer.offer,
        transfer.balance_domain,
        &transfer.changes,
        &EventType::TransferredOut,
        now,
    );
}

/// Frees the legs of a prepared transfer the destination turned down: the positions were never
/// changed, so they are again what they were. A transfer that is not waiting for its answer is
/// left as it is.
pub(crate) fn abort_transfer(transfer_id: &TransferId, reason: TransferRejection, now: u64) {
    resolve(transfer_id, OutgoingTransferStatus::Aborted(reason), now);
}

/// Moves a prepared transfer to its final status and releases the positions it held. Returns
/// the transfer, or `None` when it is unknown or already resolved.
fn resolve(
    transfer_id: &TransferId,
    status: OutgoingTransferStatus,
    now: u64,
) -> Option<OutgoingTransfer> {
    let transfer = OUTGOING_TRANSFERS.with(|transfers| {
        let mut transfers = transfers.borrow_mut();
        let transfer = transfers
            .get_mut(transfer_id)
            .filter(|transfer| transfer.status == OutgoingTransferStatus::Prepared)?;
        transfer.status = status;
        transfer.resolved_at_ns = Some(now);
        transfer.last_error = None;
        Some(transfer.clone())
    })?;
    TRANSFER_LOCKS.with(|locks| {
        let mut locks = locks.borrow_mut();
        for leg in &transfer.offer.legs {
            locks.remove(&leg_key(&transfer.offer, leg.user));
        }
    });
    Some(transfer)
}

/// Records why a call to the destination brought no answer; the transfer stays prepared.
pub(crate) fn record_unanswered(transfer_id: &TransferId, error: String) {
    OUTGOING_TRANSFERS.with(|transfers| {
        if let Some(transfer) = transfers
            .borrow_mut()
            .get_mut(transfer_id)
            .filter(|transfer| transfer.status == OutgoingTransferStatus::Prepared)
        {
            transfer.last_error = Some(error);
        }
    });
}

/// Answers an offer on the clearing its legs join, once: the answer already kept for this
/// source and transfer id is returned as it is, so a repeated offer changes nothing.
///
/// A new offer is accepted only whole. Every leg is applied as the side of a trade at the
/// valuation price, and every account must cover, with its equity after the transfer, the margin
/// it then reserves (the rule of a trade). When any check fails nothing is applied and the
/// refusal is kept as the answer.
///
/// `source` is the clearing that sent the offer; `series` is the series of the offer inside its
/// trading window on this clearing, or why the offer cannot be taken; `now` is the time of the
/// call; `margin_engine_active` is [`margin_engine_active`](crate::risk::margin_engine_active).
pub(crate) fn accept_transfer(
    source: Principal,
    offer: &PositionTransferOffer,
    series: Result<Series, TransferRejection>,
    now: u64,
    margin_engine_active: bool,
) -> TransferAnswer {
    answer_once(source, &offer.transfer_id, now, || {
        let series = series?;
        let changes = incoming_changes(offer, &series, now, margin_engine_active)?;
        apply_leg_changes(
            offer,
            series.balance_domain,
            &changes,
            &EventType::TransferredIn,
            now,
        );
        Ok(())
    })
}

/// Withdraws an offer on the clearing it was sent to: unless it was already answered, the
/// answer becomes [`TransferRejection::Cancelled`] and an offer that arrives later is refused.
/// Returns the answer kept, which is `Accepted` when the offer was accepted first.
pub(crate) fn cancel_transfer(
    source: Principal,
    transfer_id: &TransferId,
    now: u64,
) -> TransferAnswer {
    answer_once(source, transfer_id, now, || {
        Err(TransferRejection::Cancelled)
    })
}

/// The answer this clearing gave `source` for the transfer, if it gave one.
pub(crate) fn kept_answer(source: Principal, transfer_id: &TransferId) -> Option<TransferAnswer> {
    INCOMING_TRANSFERS.with(|m| {
        m.borrow()
            .get(&(source, transfer_id.clone()))
            .map(|kept| kept.answer.clone())
    })
}

/// Returns the answer kept for the transfer, or decides it now and keeps it.
fn answer_once(
    source: Principal,
    transfer_id: &TransferId,
    now: u64,
    decide: impl FnOnce() -> Result<(), TransferRejection>,
) -> TransferAnswer {
    if let Some(kept) = kept_answer(source, transfer_id) {
        return kept;
    }
    let answer = match decide() {
        Ok(()) => TransferAnswer::Accepted,
        Err(reason) => TransferAnswer::Rejected(reason),
    };
    INCOMING_TRANSFERS.with(|m| {
        m.borrow_mut().insert(
            (source, transfer_id.clone()),
            IncomingTransfer {
                answer: answer.clone(),
                answered_at_ns: now,
            },
        );
    });
    answer
}

/// Validates an offer on the clearing its legs join and computes what accepting it does.
fn incoming_changes(
    offer: &PositionTransferOffer,
    series: &Series,
    now: u64,
    margin_engine_active: bool,
) -> Result<Vec<LegChange>, TransferRejection> {
    if now >= offer.expires_at_ns {
        return Err(TransferRejection::Expired {
            expires_at_ns: offer.expires_at_ns,
        });
    }
    ensure_offer_admissible(offer, series)?;

    let changes: Vec<LegChange> = POSITIONS.with(|positions| {
        let positions = positions.borrow();
        offer
            .legs
            .iter()
            .map(|leg| {
                ensure_position_free(leg.user, &offer.series_id, offer.outcome_id.as_ref())
                    .map_err(TransferRejection::PositionInTransfer)?;
                let held = positions.get(&leg_key(offer, leg.user));
                let held_qty = held.map_or(0, |p| p.net_qty);
                let qty_after = held_qty
                    .checked_add(leg.qty)
                    .ok_or_else(|| TransferRejection::Calculation("quantity".to_owned()))?;
                let grown = [(held_qty, qty_after)];
                check_short_option(series, &grown, margin_engine_active)
                    .map_err(|_| TransferRejection::ShortOptionRequiresMarginEngine)?;
                check_deleveraging_only(series, &grown, now).map_err(|stale| {
                    TransferRejection::DeleveragingOnly {
                        underlying: stale.underlying,
                    }
                })?;
                leg_change(series, offer, leg.user, held, qty_after)
            })
            .collect::<Result<_, TransferRejection>>()
    })?;

    if series.balance_domain != BalanceDomain::Social {
        ensure_margin_covered(series.balance_domain, &changes)?;
    }
    Ok(changes)
}

/// Checks that every account covers the margin it reserves after the transfer with the equity
/// it has after it: [`ensure_post_trade_margin`], the rule of a trade.
fn ensure_margin_covered(
    domain: BalanceDomain,
    changes: &[LegChange],
) -> Result<(), TransferRejection> {
    let configs = COLLATERAL_ASSETS.with(|c| c.borrow().clone());
    let metrics = ASSET_METRICS.with(|m| m.borrow().clone());
    let overflow = || TransferRejection::Calculation("margin".to_owned());
    ACCOUNT_STATES.with(|accounts| {
        let accounts = accounts.borrow();
        for change in changes {
            let account = accounts
                .get(&change.user)
                .cloned()
                .unwrap_or_else(|| AccountState::new(change.user));
            let reserved_delta = i128::try_from(change.margin_after)
                .ok()
                .zip(i128::try_from(change.margin_before).ok())
                .and_then(|(after, before)| after.checked_sub(before))
                .ok_or_else(overflow)?;
            ensure_post_trade_margin(
                change.user,
                account.get_reserved_margin_usd(domain),
                reserved_delta,
                account.calculate_raw_equity_i128(domain, &configs, &metrics),
                change.cash_delta,
            )
            .map_err(|e| match e {
                PostTradeMarginError::InsufficientMargin {
                    user,
                    balance,
                    required,
                } => TransferRejection::InsufficientMargin {
                    user,
                    balance,
                    required,
                },
                PostTradeMarginError::MathOverflow => overflow(),
            })?;
        }
        Ok(())
    })
}
