# Position novation between clearings: implementation plan

Status: implemented in the pull request that carries this file; the numbered decisions are to confirm.

## 1. Goal

A position moves from one clearing canister to another in its final form: the two clearings talk to each other directly, the move either happens on both or on neither, the margin goes with the position, and the book of each clearing still balances afterwards.

[`docs/ai/domain.md`](../ai/domain.md) (section 5) sets the frame: ICDC is a Central Counterparty, positions are internal, and they change clearing only through a controlled novation flow. This plan builds that flow.

## 2. What a transfer is

A transfer moves **legs of one series and outcome that net to zero**. A leg is one account and a signed quantity, no larger than the position it leaves. Examples: a long and the short against it; a market maker's long with two shorts of other accounts; the whole book of a series, in transfers of at most 100 legs.

Every leg leaves the source and enters the destination at **one valuation price**, exactly as a trade at that price would close it on one clearing and open it on the other:

| Where       | What happens to each leg's account                                                                                                                                                                         |
| ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Source      | The position is valued at the price; the difference from what it reserved is realised into cash (the mark to market of a trade); the position shrinks by the leg and the margin it no longer needs is free |
| Destination | The position grows by the leg; it reserves its margin at the price; the account's equity after the transfer must cover the margin it then reserves, by the rule of a trade (`ensure_post_trade_margin`)    |

Two properties follow, and the unit tests prove both for every valuation price and both resolutions of a series:

- **Each clearing pays out what it took in.** The legs net to zero and share one price, so what the source realises and what the destination reserves both sum to the payout of the legs. Neither clearing owes the other anything, at the transfer or at settlement, and no collateral crosses from one vault to the other.
- **Each account ends with what it would have had if nothing had moved.** The valuation price only decides how much of an account's profit or loss is realised on the source and how much is carried to the destination.

## 3. The protocol

The source clearing coordinates. The destination decides, once.

```text
controller ──start_position_transfer──▶ SOURCE                         DESTINATION
                                        check, compute, hold the legs
                                        status: Prepared
                                        ──accept_position_transfer(offer)──▶ caller is a listed clearing?
                                                                             check everything, apply the legs
                                                                             keep the answer: Accepted
                                        ◀──────────── Accepted ─────────────
                                        realise, release margin, let the legs go
                                        status: Committed
```

States on the source: `Prepared`, then `Committed` or `Aborted(reason)`. On the destination an offer has one answer, kept for ever under (source canister, transfer id): `Accepted` or `Rejected(reason)`.

- **Prepared** holds the legs' positions where they are, unchanged, with their margin. A held position cannot trade, be minted into or redeemed from, be reassigned or change domain, and its series cannot settle on the source, until the answer is known (`PositionInTransfer`, `PositionTransferPending`).
- **The source frees or releases the legs only on the destination's kept answer.** `Accepted` commits; `Rejected` aborts, and the positions are again what they were, because they never changed.
- **A call whose outcome is unknown changes nothing.** If the call fails, times out, or the destination says it decided nothing (the registry could not be asked), the transfer stays `Prepared` and the source asks again: on a timer every 60 seconds, after an upgrade, or when the controller calls `resume_position_transfer`. Asking again is safe because the destination returns the answer it kept.
- **Timeout and abort.** An offer carries a deadline, 10 minutes after it was prepared; the destination refuses it from then on. Past the deadline, or when the controller calls `abort_position_transfer`, the source asks the destination to cancel: the destination records `Rejected(Cancelled)` unless it had already accepted, and answers with what it holds. A cancelled offer that arrives late is refused. The source never frees the legs on its own clock: an offer still in flight could then be accepted after the source had let the position trade again.
- **Upgrades.** Both records are saved state. The held positions are an index rebuilt from the prepared transfers. `post_upgrade` asks again for every prepared transfer.
- **Each end checks in the message that changes its state.** The series is read before the calls to the registry; that it has no settlement on this clearing is checked again, with no call in between, when the source prepares and when the destination accepts (`ensure_offer_admissible`).
- **Idempotent at both ends.** Starting a transfer twice with the same parameters returns where it stands; the same id with different parameters is refused. Committing or aborting twice changes nothing. An offer is answered once.

### Amounts

Every quantity and amount of a transfer follows the checked-amounts pattern ([`docs/ai/patterns.md`](../ai/patterns.md#amounts), [`checked-amounts-implementation.md`](checked-amounts-implementation.md)):

- The size of a leg is a quantity from a caller and starts at `check_quantity`: larger than `MAX_ORDER_QTY` is refused with `QuantityExceedsMaximum`. The net of the legs, each position after its leg, the cash a leg realises and the change of each reservation are computed with the helpers of `utils/amounts.rs`; a release of reserved margin stops at zero (`apply_reserved_delta`).
- Each end computes everything, then writes: `accounts_after` returns the cash balance and the reservation every leg leaves its account with, and `write_leg_changes` writes them. A figure that does not fit refuses the transfer with `TransferRejection::MathOverflow`: on the source before anything is held (what the commit would write is computed when the transfer is prepared), on the destination as its kept answer.
- The commit computes its balances again on the accounts as they are by then. If one does not fit, nothing is written, the transfer stays prepared with the reason recorded, and the commit runs again when the source next reads the destination's answer.

## 4. Decisions

**Decision 1 (to confirm): the clearings call each other; no signed proof.** The source calls the destination, and the Internet Computer gives the destination the principal of the calling canister, which it checks against the registry's list of clearings. Against a threshold signature over a proof carried by the controller: a signature costs cycles on every transfer and needs key derivation and a verification path that nothing else here uses; a carried proof can be withheld or presented late, so the source cannot know the outcome without a second channel anyway; and the direct call already brings back the answer the source needs to commit or abort. A listed clearing is trusted as the controller was by the flow this replaces: the destination checks margin, the shape of the legs and the series, but takes the source's word that the legs left its book. Runner-up: a threshold-signed `PositionProof`, the right tool only if the two clearings could not call each other.

**Decision 2 (to confirm): only legs that net to zero move.** The source's book balances after the legs leave because they balance among themselves, and so does the destination's. This fits the margin model: margin, the default fund and its Cover 2 target (`docs/risk/margin-model.md`, sections 7 and 10.5) are sized per clearing on its own accounts, and a transfer of flat legs leaves each clearing whole, with every position backed by collateral in its own vault. Runner-up: the destination becomes the counterparty on the source through an inter-clearing position (the interoperability link of central counterparties). It moves a single leg, but each clearing then holds exposure to the other that needs inter-clearing margin and collateral that crosses vaults at settlement, neither of which the margin model has; it would be its own design. Novating the counterparties' legs too is not possible in a book netted across many accounts: no leg has one counterparty.

**Decision 3 (to confirm): the destination's answer is the single decision.** The destination applies the legs in the message that accepts them, and the source follows. Runner-up: a prepare and a commit on the destination as well. It adds a message and a state in which the destination reserves margin for positions it does not hold, for the same safety.

**Decision 4 (to confirm): prepared legs stay in the book, held.** The source's book balances at every moment and the margin stays reserved until the commit. Runner-up: moving the legs aside while prepared (what freezing did), which unbalances the book for as long as the answer is unknown.

**Decision 5 (to confirm): the valuation price is given by the controller, bounded by the payoff.** It must lie within what one contract can pay (`ensure_price_within_payoff_bound`), so every leg stays fully collateralised at it. It cannot move value between accounts or clearings (section 2). Runner-up: the mark of the series. Marks are not consumed before phase 6 of the margin model and `Binary` and `Categorical` series have none; when margin reads marks, the transfer should take its price from the same place.

**Decision 6 (to confirm): a leg may move part of a position.** Any flat book can then be split into transfers of bounded size. Runner-up: whole positions only, which makes most books impossible to split.

**Decision 7 (to confirm): a transfer covers one outcome; complete sets are redeemed, not moved.** Legs net to zero within one outcome of a categorical series. A minted complete set has no counterparty: it is redeemed on the source and minted on the destination. Runner-up: legs across outcomes whose nets are equal, with one price per outcome.

**Decision 8 (to confirm): a transfer needs the series inside its trading window at both ends, and the source does not settle a series with a prepared transfer.** A transfer opens exposure on the destination, so it follows the rule of a trade there (`SeriesAccess::OpenExposure`), and the source refuses at its first step what the destination would refuse. The exemption that let a transfer be accepted after expiry existed because a frozen position could not come back; now it can. Runner-up: keep accepting after expiry.

**Decision 9 (to confirm): the registry lists the clearings.** A controller-managed set (`add_clearing`, `remove_clearing`, `is_clearing`, `list_clearings`). The source checks the destination against it before preparing; the destination checks the caller on every call. Runner-up: a peer list in each clearing, which would have to be kept in step by hand.

**Decision 10 (to confirm): limits.** At most 100 legs per transfer (`MAX_TRANSFER_LEGS`), a 10 minute window to accept (`TRANSFER_ACCEPT_WINDOW_NS`), a retry every 60 seconds with no cap (`TRANSFER_RETRY_INTERVAL`): a prepared transfer is listed by `list_pending_position_transfers` with the reason of its last unanswered call. Runner-up: a retry cap, which would leave a transfer that nobody drives.

**Decision 11 (to confirm): every leg leaves a record.** `EventType::TransferredOut` on the source and `TransferredIn` on the destination, one per leg, with the signed change of the position and the valuation price; both show in `get_trade_history`.

**Decision 12 (to confirm): what the earlier flow left in state.** `accepted_transfers` (which ids a clearing had accepted) is dropped: nothing reads it. Proofs still in `frozen_transfers` are kept as they are and nothing adds to the map: the margin of a frozen position was not recorded with its proof, and the source cannot know whether another clearing took it, so no automatic step can restore or release one exactly. An account named in one still cannot be reassigned. Runner-up: release, on upgrade, whatever an account reserves beyond its positions and orders.

**Decision 13 (to confirm): a leg does not leave while its account has an order resting on the series and outcome.** The transfer is refused with `RestingOrdersExist` and nothing is held; the orders are cancelled first (by their owner, or with `admin_cancel_limit_orders`). While a position is held no order can be placed on it either (`PositionInTransfer`). An order resting on a held position could not fill, and one placed to shrink the position would open a new one on the source after the leg has left. Runner-up: cancel the orders when the transfer is prepared, which changes something an abort would not put back.

**Decision 14 (to confirm): a kept answer is returned whatever the registry says now.** The destination asks the registry only to decide a new offer. A source that was answered can always read that answer and commit or abort, even if it has since left the list. Runner-up: ask the registry on every call, which would leave a prepared transfer without its answer.

## 5. What is refused today, and why

- **A short `Call` or `Put` leg**, at both ends, with `ShortOptionRequiresMarginEngine`, until the margin engine runs (`margin_engine_active`). A flat transfer of options has a short leg, so option positions do not move before phases 5 and 6. This gate blocks every option transfer; it is the same gate that stops a short from growing by a trade.
- **A leg that grows a position on a series in deleveraging-only mode**, on the destination.
- **A single leg, or legs that do not net to zero** (`NotFlat`): see decision 2.

## 6. Code

| Where                                                                            | What                                                                                                                                                                 |
| -------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `src/clearing/src/types/novation.rs`                                             | The offer, the answer, the reasons, the two saved records, the errors, the three constants                                                                           |
| `src/clearing/src/trade/novation.rs`                                             | The state machine of each end, with no call in it: `prepare_transfer`, `commit_transfer`, `abort_transfer`, `accept_transfer`, `cancel_transfer`, the held positions |
| `src/clearing/src/api/trade/transfers.rs`                                        | The endpoints, the call from source to destination, the timer                                                                                                        |
| `src/clearing/src/trade/service.rs`, `api/trade/api.rs`, `api/settlement/api.rs` | A held position does not trade, mint or redeem; its series does not settle                                                                                           |
| `src/clearing/src/account/reassignment.rs`, `api/migration/api.rs`               | An account with a held position is not reassigned and does not change domain                                                                                         |
| `src/clearing/src/memory.rs`, `types/state.rs`                                   | `OUTGOING_TRANSFERS`, `INCOMING_TRANSFERS` (saved, as two new optional fields), `TRANSFER_LOCKS` (rebuilt)                                                           |
| `src/registry/src/api/clearings.rs`, `memory.rs`                                 | The list of clearings, saved as a new optional field                                                                                                                 |
| `src/clearing/src/utils/registry.rs`                                             | `is_clearing`; the three yes or no calls to the registry now share one body (`ask_registry`)                                                                         |

### Candid

Clearing, breaking: `freeze_position_for_transfer` is replaced by `start_position_transfer`; `accept_position_transfer` takes a `PositionTransferOffer` from a listed clearing and returns its answer; new `cancel_position_transfer`, `resume_position_transfer`, `abort_position_transfer`, `get_position_transfer`, `list_pending_position_transfers`; new variants `TradeError::PositionInTransfer`, `SettlementError::PositionTransferPending`, `EventType::TransferredOut` and `TransferredIn`.

Registry, additive: `add_clearing`, `remove_clearing`, `is_clearing`, `list_clearings`.

### Saved state

No type changes shape. `StableState` gains `outgoing_transfers` and `incoming_transfers`, both optional; it no longer names `accepted_transfers`, which Candid skips in an older blob. The registry's state gains `clearings`, optional.

## 7. Tests

Unit (`src/clearing/src/api/trade/tests/novation.rs`): the shape of the legs; preparing holds and changes nothing; every refusal on the source leaves nothing held; one transfer per position; the id names one request; commit realises and releases, twice is once; a partial leg; abort frees, twice is once, commit after abort does nothing; accept applies with margin, twice is once; an arriving leg nets with a position held; an account that cannot cover its margin refuses the whole offer and the refusal is kept; cancel before accept, accept before cancel; deadline, closed series, price out of bounds; short options at both ends with the engine off and on; the held positions rebuilt; both books settle to zero and every account is whole, for seven valuation prices and both resolutions.

Integration (`src/clearing/tests/it/novation.rs`), two clearing canisters and one registry on PocketIC: a transfer commits and the margin moves; an account without equity on the destination aborts it and the position trades again on the source; only a controller starts one and only a listed clearing is answered; a destination that cannot be reached leaves the transfer prepared, the held position does not trade, settle or get reassigned, and the transfer commits on its own once the destination is back; an upgrade of the source in between; a prepared transfer withdrawn by the controller, and withdrawn on its own past the deadline, each through the destination; the legs then move with a new transfer.
