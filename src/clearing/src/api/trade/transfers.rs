//! Endpoints of a position transfer between two clearings (novation). The controller starts a
//! transfer on the clearing the legs leave; that clearing offers it to the destination with a
//! direct call, and the destination, which reads the calling canister from the call itself,
//! answers once. The state machine of each end is `crate::trade::novation`; the design is
//! `docs/plans/position-novation-implementation.md`.

use candid::{utils::ArgumentEncoder, Principal};
use ic_cdk::{
    api::{canister_self, msg_caller},
    call::Call,
};
use ic_cdk_macros::{query, update};
use ic_cdk_timers::{set_timer, set_timer_interval};
use shared::types::{Series, SeriesId};

use super::{
    errors::TradeError,
    params::StartPositionTransferParams,
    results::{AcceptPositionTransferResult, PositionTransferResult, PositionTransferView},
};
use crate::{
    account::reassignment::{ReassignmentConflict, ReassignmentGuard},
    guards::{caller_is_controller, caller_is_not_anonymous},
    memory::{OUTGOING_TRANSFERS, REGISTRY_CANISTER},
    risk::margin_engine_active,
    trade::novation::{
        abort_transfer, accept_transfer, cancel_transfer, commit_transfer, kept_answer,
        known_transfer, pending_transfers, prepare_transfer, record_unanswered, TransferRequest,
    },
    types::{
        errors::CommonError,
        novation::{
            OutgoingTransferStatus, PositionTransferError, PositionTransferOffer, TransferAnswer,
            TransferLeg, TransferRejection, TRANSFER_RETRY_INTERVAL,
        },
        trade::TransferId,
    },
    utils::{
        operation_guard::{OperationGuard, OperationKey},
        registry::is_clearing,
        series::{ensure_series_registered, SeriesAccess},
        system::{now_ns, RESUME_STAGGER_STEP},
    },
};

/// What the source asks the destination when it drives a prepared transfer.
#[derive(Clone, Copy)]
enum Ask {
    /// Offer the legs, or cancel the offer once its deadline has passed.
    Offer,
    /// Cancel the offer now.
    Cancel,
}

/// Moves positions of one series and outcome from this clearing to another one.
///
/// The legs must net to zero, so the book they leave and the book they join both still
/// balance. Each leaves this clearing and enters the destination at `valuation_price`: the
/// account's profit or loss up to that price is realised here and its margin here is released,
/// and the destination reserves the margin of the position at that price, after checking that
/// the account's equity there covers it.
///
/// The call prepares the transfer (the legs' positions are held, unchanged), offers it to the
/// destination and follows its answer: `Committed` when the destination accepted, `Aborted`
/// with the reason when it refused. When the destination could not be reached the transfer
/// stays `Prepared` and this clearing asks again on a timer, and cancels the offer once its
/// deadline has passed. Calling again with the same parameters returns where the transfer
/// stands and, if it is still prepared, asks the destination again.
///
/// This method is gated to canister controllers.
///
/// # Errors
/// [`PositionTransferError::Refused`] with the rule the transfer breaks on this clearing
/// (nothing is held), [`PositionTransferError::DestinationIsSelf`],
/// [`PositionTransferError::DestinationNotAClearing`] when the registry does not list the
/// destination, [`PositionTransferError::TransferIdReused`] for an id used for a different
/// transfer, [`PositionTransferError::TransferInProgress`] while another call drives the same
/// transfer, and [`PositionTransferError::Registry`] when the registry could not be asked.
#[update(guard = "caller_is_controller")]
pub async fn start_position_transfer(
    params: StartPositionTransferParams,
) -> PositionTransferResult {
    start_position_transfer_inner(params).await.into()
}

async fn start_position_transfer_inner(
    params: StartPositionTransferParams,
) -> Result<PositionTransferView, PositionTransferError> {
    let StartPositionTransferParams {
        transfer_id,
        destination,
        series_id,
        outcome_id,
        valuation_price,
        legs,
    } = params;
    let _driving = hold_transfer(&transfer_id)?;
    let request = TransferRequest {
        transfer_id: transfer_id.clone(),
        destination,
        series_id,
        outcome_id,
        valuation_price,
        legs,
    };

    if !known_transfer(&request)? {
        if destination == canister_self() {
            return Err(PositionTransferError::DestinationIsSelf);
        }
        let reassignments = acquire_reassignment_guards(&request.legs);
        if !is_listed_clearing(destination).await? {
            return Err(PositionTransferError::DestinationNotAClearing { destination });
        }
        let series = series_for_transfer(&request.series_id)
            .await?
            .and_then(|series| revalidate(reassignments).map(|()| series))
            .map_err(PositionTransferError::Refused)?;
        prepare_transfer(request, &series, now_ns(), margin_engine_active())?;
    }

    drive(&transfer_id, Ask::Offer).await
}

/// Asks the destination again for the answer of a transfer that is still prepared, and follows
/// it. Past the offer's deadline the offer is cancelled instead. A transfer already committed or
/// aborted is returned as it stands.
///
/// This method is gated to canister controllers.
///
/// # Errors
/// [`PositionTransferError::TransferNotFound`], and
/// [`PositionTransferError::TransferInProgress`] while another call drives the same transfer.
#[update(guard = "caller_is_controller")]
pub async fn resume_position_transfer(transfer_id: TransferId) -> PositionTransferResult {
    drive_exclusively(transfer_id, Ask::Offer).await.into()
}

/// Asks the destination to cancel the offer of a transfer that is still prepared, and follows
/// its answer: `Aborted` (the legs are free again) unless the destination had already accepted,
/// in which case the transfer commits. The legs are never freed on this clearing's word alone:
/// while the destination cannot be reached the transfer stays `Prepared`.
///
/// This method is gated to canister controllers.
///
/// # Errors
/// [`PositionTransferError::TransferNotFound`], and
/// [`PositionTransferError::TransferInProgress`] while another call drives the same transfer.
#[update(guard = "caller_is_controller")]
pub async fn abort_position_transfer(transfer_id: TransferId) -> PositionTransferResult {
    drive_exclusively(transfer_id, Ask::Cancel).await.into()
}

/// Where a transfer whose legs leave this clearing stands.
///
/// This method is gated to canister controllers.
///
/// # Errors
/// [`PositionTransferError::TransferNotFound`].
#[query(guard = "caller_is_controller")]
#[must_use]
pub fn get_position_transfer(transfer_id: TransferId) -> PositionTransferResult {
    transfer_view(transfer_id).into()
}

/// The transfers leaving this clearing that still wait for the destination's answer, in id
/// order: each holds its legs' positions until it commits or aborts.
///
/// This method is gated to canister controllers.
#[query(guard = "caller_is_controller")]
#[must_use]
pub fn list_pending_position_transfers() -> Vec<PositionTransferView> {
    pending_transfers()
        .into_iter()
        .filter_map(|transfer_id| transfer_view(transfer_id).ok())
        .collect()
}

/// Answers a transfer offered by another clearing. Only a clearing the registry lists may call
/// it; the legs' source is the calling canister.
///
/// The offer is accepted whole or not at all. When it is accepted every leg is in this
/// clearing's book, valued at the offer's price, with its margin reserved; every account's
/// equity after the transfer covers the margin it then reserves, by the rule of a trade. The
/// answer is given once and kept: the same offer sent again gets the same answer and changes
/// nothing. An answer already kept is returned whatever the registry says now, so the clearing
/// that was answered can always read it; the registry is asked only to decide a new offer.
///
/// # Errors
/// Nothing is decided, and the caller may ask again, on
/// [`PositionTransferError::CallerNotAClearing`] and [`PositionTransferError::Registry`].
#[update(guard = "caller_is_not_anonymous")]
pub async fn accept_position_transfer(
    offer: PositionTransferOffer,
) -> AcceptPositionTransferResult {
    accept_position_transfer_inner(msg_caller(), offer)
        .await
        .into()
}

async fn accept_position_transfer_inner(
    source: Principal,
    offer: PositionTransferOffer,
) -> Result<TransferAnswer, PositionTransferError> {
    if let Some(kept) = kept_answer(source, &offer.transfer_id) {
        return Ok(kept);
    }
    ensure_caller_is_clearing(source).await?;
    let reassignments = acquire_reassignment_guards(&offer.legs);
    let series = series_for_transfer(&offer.series_id)
        .await?
        .and_then(|series| revalidate(reassignments).map(|()| series));
    Ok(accept_transfer(
        source,
        &offer,
        series,
        now_ns(),
        margin_engine_active(),
    ))
}

/// Withdraws an offer the calling clearing made, or reads its answer. Only a clearing the
/// registry lists may call it.
///
/// Unless the offer was already answered, its answer becomes
/// [`TransferRejection::Cancelled`]: the offer is refused if it arrives later. An offer already
/// accepted stays accepted, and the answer says so. An answer already kept is returned whatever
/// the registry says now.
///
/// # Errors
/// Nothing is decided on [`PositionTransferError::CallerNotAClearing`] and
/// [`PositionTransferError::Registry`].
#[update(guard = "caller_is_not_anonymous")]
pub async fn cancel_position_transfer(transfer_id: TransferId) -> AcceptPositionTransferResult {
    let source = msg_caller();
    if let Some(kept) = kept_answer(source, &transfer_id) {
        return AcceptPositionTransferResult::Ok(kept);
    }
    ensure_caller_is_clearing(source)
        .await
        .map(|()| cancel_transfer(source, &transfer_id, now_ns()))
        .into()
}

/// Asks the destination again about every transfer still prepared. Called after an upgrade and
/// on a timer, so a transfer whose call was lost does not wait for a person.
pub(crate) fn resume_pending_transfers() {
    for (slot, transfer_id) in (1_u32..).zip(pending_transfers()) {
        set_timer(RESUME_STAGGER_STEP * slot, async move {
            let _ = drive_exclusively(transfer_id, Ask::Offer).await;
        });
    }
}

/// Arms the periodic sweep of [`resume_pending_transfers`]. Must be armed from both `init` and
/// `post_upgrade`: interval timers do not survive an upgrade.
pub(crate) fn start_transfer_heartbeat() {
    set_timer_interval(TRANSFER_RETRY_INTERVAL, || async {
        resume_pending_transfers();
    });
}

fn hold_transfer(transfer_id: &TransferId) -> Result<OperationGuard, PositionTransferError> {
    OperationGuard::acquire(OperationKey::PositionTransfer {
        transfer_id: transfer_id.clone(),
    })
    .map_err(|_| PositionTransferError::TransferInProgress(transfer_id.clone()))
}

async fn drive_exclusively(
    transfer_id: TransferId,
    ask: Ask,
) -> Result<PositionTransferView, PositionTransferError> {
    let _driving = hold_transfer(&transfer_id)?;
    drive(&transfer_id, ask).await
}

/// Asks the destination about a prepared transfer and applies its answer: commit on
/// `Accepted`, abort on `Rejected`. Anything else (the call failed, or the destination decided
/// nothing) leaves the transfer prepared, with the reason recorded. The caller holds the
/// transfer's [`OperationGuard`].
async fn drive(
    transfer_id: &TransferId,
    ask: Ask,
) -> Result<PositionTransferView, PositionTransferError> {
    let prepared = OUTGOING_TRANSFERS.with(|transfers| {
        transfers
            .borrow()
            .get(transfer_id)
            .filter(|transfer| transfer.status == OutgoingTransferStatus::Prepared)
            .map(|transfer| (transfer.destination, transfer.offer.clone()))
    });
    if let Some((destination, offer)) = prepared {
        let answer = if matches!(ask, Ask::Cancel) || now_ns() >= offer.expires_at_ns {
            ask_destination(
                destination,
                "cancel_position_transfer",
                (transfer_id.clone(),),
            )
            .await
        } else {
            ask_destination(destination, "accept_position_transfer", (offer,)).await
        };
        match answer {
            Ok(TransferAnswer::Accepted) => {
                if commit_transfer(transfer_id, now_ns()).is_err() {
                    record_unanswered(
                        transfer_id,
                        "The destination accepted; a balance of the commit does not fit yet"
                            .to_owned(),
                    );
                }
            }
            Ok(TransferAnswer::Rejected(reason)) => abort_transfer(transfer_id, reason, now_ns()),
            Err(unanswered) => record_unanswered(transfer_id, unanswered),
        }
    }
    transfer_view(transfer_id.clone())
}

/// Calls one of the destination's two transfer endpoints (bounded wait). `Err` carries why no
/// answer came back: the call failed or its outcome is unknown, the reply did not decode, or
/// the destination decided nothing.
async fn ask_destination<A: ArgumentEncoder>(
    destination: Principal,
    method: &str,
    args: A,
) -> Result<TransferAnswer, String> {
    let response = Call::bounded_wait(destination, method)
        .with_args(&args)
        .await
        .map_err(|e| format!("Call to the destination failed: {e}"))?;
    let (result,) = response
        .candid_tuple::<(AcceptPositionTransferResult,)>()
        .map_err(|e| format!("The destination's reply did not decode: {e}"))?;
    match result {
        AcceptPositionTransferResult::Ok(answer) => Ok(answer),
        AcceptPositionTransferResult::Err(undecided) => {
            Err(format!("The destination decided nothing: {undecided:?}"))
        }
    }
}

fn transfer_view(transfer_id: TransferId) -> Result<PositionTransferView, PositionTransferError> {
    OUTGOING_TRANSFERS
        .with(|transfers| {
            transfers
                .borrow()
                .get(&transfer_id)
                .map(PositionTransferView::from)
        })
        .ok_or(PositionTransferError::TransferNotFound(transfer_id))
}

/// Whether the registry lists `principal` as a clearing canister.
async fn is_listed_clearing(principal: Principal) -> Result<bool, PositionTransferError> {
    let registry = REGISTRY_CANISTER.with(|r| *r.borrow());
    if registry == Principal::anonymous() {
        return Err(PositionTransferError::Common(CommonError::RegistryNotSet));
    }
    is_clearing(registry, principal)
        .await
        .map_err(|e| PositionTransferError::Registry(format!("{e:?}")))
}

async fn ensure_caller_is_clearing(caller: Principal) -> Result<(), PositionTransferError> {
    if is_listed_clearing(caller).await? {
        Ok(())
    } else {
        Err(PositionTransferError::CallerNotAClearing { caller })
    }
}

/// Snapshots the reassignment state of every leg's account, before anything about the accounts is
/// read; [`revalidate`] checks it again after the last await.
fn acquire_reassignment_guards(
    legs: &[TransferLeg],
) -> Result<Vec<ReassignmentGuard>, ReassignmentConflict> {
    legs.iter()
        .map(|leg| ReassignmentGuard::acquire(leg.user))
        .collect()
}

/// Checks, right before the mutation, that no leg's account was reassigned meanwhile.
fn revalidate(
    reassignments: Result<Vec<ReassignmentGuard>, ReassignmentConflict>,
) -> Result<(), TransferRejection> {
    reassignments
        .and_then(|guards| guards.iter().try_for_each(ReassignmentGuard::revalidate))
        .map_err(|conflict| TransferRejection::AccountUnderReassignment {
            user: conflict.user,
        })
}

/// The series of a transfer, inside its trading window on this clearing: a transfer opens
/// exposure on the clearing it joins, and is refused at its first step, on the clearing it
/// leaves, when the other would refuse it.
///
/// The outer error means nothing could be decided (the registry could not be asked); the inner
/// one is why the series does not admit the transfer.
async fn series_for_transfer(
    series_id: &SeriesId,
) -> Result<Result<Series, TransferRejection>, PositionTransferError> {
    let refusal = match ensure_series_registered(series_id, SeriesAccess::OpenExposure).await {
        Ok(series) => return Ok(Ok(series)),
        Err(TradeError::SeriesNotFound(_)) => TransferRejection::SeriesNotFound,
        Err(TradeError::SeriesAlreadySettled(_)) => TransferRejection::SeriesAlreadySettled,
        Err(TradeError::SeriesNotStarted { start_ns, .. }) => {
            TransferRejection::SeriesNotStarted { start_ns }
        }
        Err(TradeError::SeriesExpired { expiry_ns, .. }) => {
            TransferRejection::SeriesExpired { expiry_ns }
        }
        Err(TradeError::Common(common)) => return Err(PositionTransferError::Common(common)),
        Err(other) => return Err(PositionTransferError::Registry(format!("{other:?}"))),
    };
    Ok(Err(refusal))
}
